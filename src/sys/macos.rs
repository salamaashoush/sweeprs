//! Reading a directory with `getattrlistbulk`.
//!
//! This syscall returns names, types, sizes, times and owners for hundreds of
//! entries at once, avoiding the `lstat` per file that dominates scan time on
//! large trees (`node_modules` with 100k+ files). It also tells what no `stat`
//! does: which files are APFS clones, and of how many.

#![allow(non_camel_case_types)]
#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::OsString;
use std::io;
use std::os::raw::c_void;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use super::{Entry, Kind, Sharing, Stat};

// --- Constants from <sys/attr.h> ---
const ATTR_BIT_MAP_COUNT: u16 = 5;
const ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
const ATTR_CMN_NAME: u32 = 0x0000_0001;
const ATTR_CMN_DEVID: u32 = 0x0000_0002;
const ATTR_CMN_ERROR: u32 = 0x2000_0000;
const ATTR_CMN_OBJTYPE: u32 = 0x0000_0008;
const ATTR_CMN_MODTIME: u32 = 0x0000_0400;
const ATTR_CMN_CHGTIME: u32 = 0x0000_0800;
const ATTR_CMN_OWNERID: u32 = 0x0000_8000;
const ATTR_CMN_FILEID: u32 = 0x0200_0000;
const ATTR_FILE_LINKCOUNT: u32 = 0x0000_0001;
const ATTR_FILE_ALLOCSIZE: u32 = 0x0000_0004;
// Read through the fork slot when `FSOPT_ATTR_CMN_EXTENDED` is set.
/// The bytes of a file not shared with any APFS clone: what deleting it frees.
const ATTR_CMNEXT_PRIVATESIZE: u32 = 0x0000_0008;
/// Names the set of files that share all their blocks.
const ATTR_CMNEXT_CLONEID: u32 = 0x0000_0100;
/// How many files are in that set.
const ATTR_CMNEXT_CLONE_REFCNT: u32 = 0x0000_1000;
/// Per-file flags, among them whether the file shares blocks with a clone.
const ATTR_CMNEXT_EXT_FLAGS: u32 = 0x0000_0200;
const FSOPT_NOFOLLOW: u64 = 0x0000_0001;
const FSOPT_ATTR_CMN_EXTENDED: u64 = 0x0000_0020;
const EF_MAY_SHARE_BLOCKS: u64 = 0x0000_0001;
const EF_SHARES_ALL_BLOCKS: u64 = 0x0000_0040;

// --- Constants from <sys/vnode.h> ---
const VREG: u32 = 1;
const VDIR: u32 = 2;
const VLNK: u32 = 5;
const VSOCK: u32 = 6;

// errno value for APFS bug workaround
const ERANGE: i32 = 34;
const EINVAL: i32 = 22;
const ENOTSUP: i32 = 45;

/// Keeps clone ids and inode numbers, which are counted in one table, apart.
const CLONE_KEY: u64 = 1 << 63;

/// Cleared the first time a volume rejects the extended attribute group.
static EXTENDED_SUPPORTED: AtomicBool = AtomicBool::new(true);

// 256 KiB buffer -- large enough to batch hundreds of entries per syscall.
const BUF_SIZE: usize = 256 * 1024;

// --- FFI types ---

#[repr(C)]
struct AttrList {
    bitmapcount: u16,
    reserved: u16,
    commonattr: u32,
    volattr: u32,
    dirattr: u32,
    fileattr: u32,
    forkattr: u32,
}

#[allow(unsafe_code)]
unsafe extern "C" {
    fn getattrlist(
        path: *const std::os::raw::c_char,
        attr_list: *mut AttrList,
        attr_buf: *mut c_void,
        attr_buf_size: usize,
        options: u64,
    ) -> i32;
    fn getattrlistbulk(
        dirfd: i32,
        attr_list: *mut AttrList,
        attr_buf: *mut c_void,
        attr_buf_size: usize,
        options: u64,
    ) -> i32;
}

// Thread-local reusable buffer for `getattrlistbulk` syscalls.
// Avoids allocating a fresh 256 KiB buffer per directory in recursive scans.
thread_local! {
    static SCAN_BUF: RefCell<Vec<u8>> = RefCell::new(vec![0u8; BUF_SIZE]);
}

/// Everything in `dir`, or `None` where the volume does not support reading it
/// this way.
#[allow(unsafe_code)]
pub fn read_dir(dir: &Path) -> io::Result<Option<Vec<Entry>>> {
    let dir_file = std::fs::File::open(dir)?;
    let fd = dir_file.as_raw_fd();
    let uid = nix::unistd::getuid().as_raw();
    let mut entries = Vec::new();

    let mut al = AttrList {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: ATTR_CMN_RETURNED_ATTRS
            | ATTR_CMN_NAME
            | ATTR_CMN_DEVID
            | ATTR_CMN_ERROR
            | ATTR_CMN_OBJTYPE
            | ATTR_CMN_MODTIME
            | ATTR_CMN_CHGTIME
            | ATTR_CMN_OWNERID
            | ATTR_CMN_FILEID,
        volattr: 0,
        dirattr: 0,
        fileattr: ATTR_FILE_LINKCOUNT | ATTR_FILE_ALLOCSIZE,
        forkattr: 0,
    };
    let mut options = 0u64;
    if EXTENDED_SUPPORTED.load(Ordering::Relaxed) {
        al.forkattr = ATTR_CMNEXT_CLONEID | ATTR_CMNEXT_EXT_FLAGS | ATTR_CMNEXT_CLONE_REFCNT;
        options = FSOPT_ATTR_CMN_EXTENDED;
    }

    SCAN_BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        loop {
            // SAFETY: `fd` is open, `al` and `buf` outlive the call, and the
            // length passed is the buffer's own.
            let ret = unsafe {
                getattrlistbulk(
                    fd,
                    &raw mut al,
                    buf.as_mut_ptr().cast::<c_void>(),
                    buf.len(),
                    options,
                )
            };
            if ret == 0 {
                return Ok(Some(entries));
            }
            if ret < 0 {
                let err = io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(ERANGE) => continue,
                    Some(EINVAL) if options != 0 => {
                        EXTENDED_SUPPORTED.store(false, Ordering::Relaxed);
                        al.forkattr = 0;
                        options = 0;
                        continue;
                    }
                    Some(ENOTSUP | EINVAL) if entries.is_empty() => return Ok(None),
                    _ => return Err(err),
                }
            }

            let mut offset = 0usize;
            for _ in 0..ret {
                let Some(len) = buf
                    .get(offset..offset + 4)
                    .and_then(|b| b.try_into().ok())
                    .map(|b| u32::from_ne_bytes(b) as usize)
                    .filter(|len| *len > 0)
                else {
                    break;
                };
                let Some(record) = buf.get(offset..offset + len) else {
                    break;
                };
                entries.extend(parse_entry(record, uid));
                offset += len;
            }
        }
    })
}

/// Reads a record's attributes one after another. They come packed in the order
/// of their bits, each only if its bit is set in the returned mask.
struct Reader<'a> {
    record: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let bytes = self.record.get(self.at..self.at + N)?.try_into().ok()?;
        self.at += N;
        Some(bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_ne_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_ne_bytes)
    }

    fn time(&mut self) -> Option<SystemTime> {
        let secs = i64::from_ne_bytes(self.take()?);
        let nanos = i64::from_ne_bytes(self.take()?);
        Some(super::unix::time(secs, nanos))
    }

    /// An `attrreference_t`: where the bytes are, counted from itself.
    fn name(&mut self) -> Option<OsString> {
        let start = self.at;
        let offset = i32::from_ne_bytes(self.take()?);
        self.take::<4>()?;
        let bytes = self
            .record
            .get(start.checked_add_signed(offset as isize)?..)?;
        let end = memchr::memchr(0, bytes).unwrap_or(bytes.len());
        Some(OsString::from_vec(bytes[..end].to_vec()))
    }
}

fn parse_entry(record: &[u8], uid: u32) -> Option<Entry> {
    let mut r = Reader { record, at: 4 };
    // attribute_set_t: common, volume, directory, file and fork masks.
    let common = r.u32()?;
    r.at += 8;
    let file = r.u32()?;
    let fork = r.u32()?;

    let has = |mask: u32, bit: u32| mask & bit != 0;
    if has(common, ATTR_CMN_ERROR) && r.u32()? != 0 {
        return None;
    }
    let name = r.name().filter(|n| !n.is_empty())?;
    let device = u64::from(if has(common, ATTR_CMN_DEVID) {
        r.u32()?
    } else {
        0
    });
    let object_type = r.u32()?;
    let modified = r.time()?;
    let changed = r.time()?;
    let owner = r.u32()?;
    let inode = r.u64()?;
    let links = if has(file, ATTR_FILE_LINKCOUNT) {
        r.u32()?
    } else {
        1
    };
    let allocated = if has(file, ATTR_FILE_ALLOCSIZE) {
        r.u64()?
    } else {
        0
    };
    let clone_id = if has(fork, ATTR_CMNEXT_CLONEID) {
        r.u64()?
    } else {
        0
    };
    let flags = if has(fork, ATTR_CMNEXT_EXT_FLAGS) {
        r.u64()?
    } else {
        0
    };
    let clones = if has(fork, ATTR_CMNEXT_CLONE_REFCNT) {
        r.u32()?
    } else {
        0
    };

    let kind = match object_type {
        VREG => Kind::File,
        VDIR => Kind::Dir,
        VLNK => Kind::Link,
        VSOCK => Kind::Socket,
        _ => Kind::Endpoint,
    };
    let sharing = if kind != Kind::File {
        Sharing::No
    } else if links > 1 {
        Sharing::Whole {
            id: inode,
            count: links,
        }
    } else if flags & EF_SHARES_ALL_BLOCKS != 0 && clone_id != 0 && clones > 0 {
        // Clones that share everything are like hard links: the blocks go with
        // the last of them.
        Sharing::Whole {
            id: clone_id | CLONE_KEY,
            count: clones,
        }
    } else if flags & (EF_SHARES_ALL_BLOCKS | EF_MAY_SHARE_BLOCKS) != 0 {
        Sharing::Partly
    } else {
        Sharing::No
    };

    Some(Entry {
        name,
        stat: Stat {
            kind,
            allocated,
            sharing,
            device,
            changed: modified.max(changed),
            mine: owner == uid,
        },
    })
}

/// The bytes of `path` no APFS clone shares, asked of one file at a time.
///
/// Computing it reads the file's extent records, which costs seconds across a
/// million files, so it is only asked for files flagged as sharing blocks.
#[allow(unsafe_code)]
pub fn private_size(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut al = AttrList {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: ATTR_CMNEXT_PRIVATESIZE,
    };
    let mut buf = [0u8; 32];
    // SAFETY: `c_path` is NUL-terminated, `al` and `buf` outlive the call, and
    // the length passed is the buffer's own.
    let ret = unsafe {
        getattrlist(
            c_path.as_ptr(),
            &raw mut al,
            buf.as_mut_ptr().cast::<c_void>(),
            buf.len(),
            FSOPT_ATTR_CMN_EXTENDED | FSOPT_NOFOLLOW,
        )
    };
    if ret != 0 {
        return None;
    }
    // u32 length, then the requested off_t.
    let private = i64::from_ne_bytes(buf.get(4..12)?.try_into().ok()?);
    u64::try_from(private).ok()
}
