#![allow(unsafe_code)]

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{FileTypeExt, MetadataExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_SPARSE_FILE,
    GetCompressedFileSizeW, GetFileInformationByHandle, INVALID_FILE_SIZE,
};

use super::{Kind, Sharing, Stat};

/// NTFS allocates in clusters of this size on every volume below 16 TB.
const CLUSTER: u64 = 4096;
/// The number of names a file has is only told to a program that opens it. From
/// this size on, wrongly counting a hard link costs more than opening does.
const ASK_FOR_LINKS_FROM: u64 = 64 * 1024;

pub(super) fn stat_of(path: &Path, meta: &std::fs::Metadata) -> Stat {
    let file_type = meta.file_type();
    // Junctions and mounted folders count as links: deleting one must never
    // reach what it leads to.
    let kind = if file_type.is_symlink() || file_type.is_symlink_dir() {
        Kind::Link
    } else if file_type.is_dir() {
        Kind::Dir
    } else {
        Kind::File
    };
    let is_file = kind == Kind::File;
    Stat {
        kind,
        allocated: if is_file { allocated(path, meta) } else { 0 },
        sharing: if is_file && meta.file_size() >= ASK_FOR_LINKS_FROM {
            links(path)
        } else {
            Sharing::No
        },
        device: volume(path),
        // The creation time is when a file came to this place: copying and
        // unpacking keep the modification time but not this one.
        changed: file_time(meta.last_write_time()).max(file_time(meta.creation_time())),
        // The directories this program looks in belong to the user; one that
        // does not refuses the delete.
        mine: true,
    }
}

/// `FILETIME` counts 100 ns steps from 1601.
fn file_time(ticks: u64) -> SystemTime {
    const TICKS_TO_UNIX_EPOCH: u64 = 116_444_736_000_000_000;
    let ticks = ticks.saturating_sub(TICKS_TO_UNIX_EPOCH);
    UNIX_EPOCH + Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100)
}

fn allocated(path: &Path, meta: &std::fs::Metadata) -> u64 {
    // A VM disk is sparse and a compressed folder compressed; for anything else
    // the length says it without another call per file.
    if meta.file_attributes() & (FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_COMPRESSED) != 0
        && let Some(size) = compressed_size(path)
    {
        return size;
    }
    meta.file_size().next_multiple_of(CLUSTER)
}

fn compressed_size(path: &Path) -> Option<u64> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut high = 0u32;
    // SAFETY: `wide` ends in NUL and `high` outlives the call.
    let low = unsafe { GetCompressedFileSizeW(wide.as_ptr(), &raw mut high) };
    if low == INVALID_FILE_SIZE
        && io::Error::last_os_error()
            .raw_os_error()
            .is_some_and(|e| e != 0)
    {
        return None;
    }
    Some(u64::from(high) << 32 | u64::from(low))
}

fn links(path: &Path) -> Sharing {
    let Ok(file) = std::fs::File::open(path) else {
        return Sharing::No;
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open for as long as `file` lives, and `info` is a
    // plain struct the call fills.
    let answered = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) };
    if answered == 0 || info.nNumberOfLinks < 2 {
        return Sharing::No;
    }
    Sharing::Whole {
        id: u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
        count: info.nNumberOfLinks,
    }
}

/// Folders mounted from other volumes are links here, so a drive letter or a
/// share is all that tells volumes apart. `\\?\C:` and `c:` are one drive.
fn volume(path: &Path) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hasher = rustc_hash::FxHasher::default();
    if let Some(Component::Prefix(prefix)) = path.components().next() {
        match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                letter.to_ascii_lowercase().hash(&mut hasher);
            }
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                server.to_ascii_lowercase().hash(&mut hasher);
                share.to_ascii_lowercase().hash(&mut hasher);
            }
            _ => prefix.as_os_str().hash(&mut hasher),
        }
    }
    hasher.finish()
}

/// `\\?\C:\x` is what the system answers and `C:\x` is what everything else says.
pub(super) fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return path;
    };
    match prefix.kind() {
        Prefix::VerbatimDisk(letter) => {
            let mut plain = PathBuf::from(format!("{}:", char::from(letter)));
            plain.extend(components);
            plain
        }
        _ => path,
    }
}

pub fn is_superuser() -> bool {
    // Only an elevated program can read the system's own profile.
    std::env::var_os("SystemRoot").is_some_and(|root| {
        std::fs::read_dir(Path::new(&root).join(r"System32\config\systemprofile")).is_ok()
    })
}

/// Whether this user can delete `path`, going by whose part of the disk it is
/// in. Access lists decide for certain, and they are asked by deleting.
pub fn may_remove(path: &Path) -> bool {
    let system = [
        "SystemRoot",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
    ]
    .iter()
    .filter_map(std::env::var_os)
    .any(|root| path.starts_with(root));
    !system || is_superuser()
}

/// Windows refuses to delete a file marked read-only, which git's object files
/// and Go's module cache are.
#[allow(clippy::permissions_set_readonly_false)]
pub fn make_removable(path: &Path, meta: &std::fs::Metadata) {
    let mut permissions = meta.permissions();
    if permissions.readonly() {
        permissions.set_readonly(false);
        let _ = std::fs::set_permissions(path, permissions);
    }
}

/// Socket files are not told apart from others here, so none is called dead.
pub fn nothing_listens(_path: &Path) -> bool {
    false
}

pub fn detach(_command: &mut Command) {}

fn taskkill(args: &[&str]) -> io::Result<()> {
    let status = Command::new("taskkill")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("taskkill ended with {status}")))
    }
}

pub fn stop_group(child: &mut Child) {
    let _ = taskkill(&["/T", "/F", "/PID", &child.id().to_string()]);
    let _ = child.kill();
    let _ = child.wait();
}

pub fn request_quit(pid: u32) -> io::Result<()> {
    taskkill(&["/PID", &pid.to_string()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_paths_are_spelled_the_usual_way() {
        assert_eq!(
            without_verbatim_prefix(PathBuf::from(r"\\?\C:\Users\me")),
            PathBuf::from(r"C:\Users\me")
        );
        assert_eq!(
            without_verbatim_prefix(PathBuf::from(r"D:\work")),
            PathBuf::from(r"D:\work")
        );
    }

    #[test]
    fn one_drive_is_one_volume_however_it_is_spelled() {
        let plain = volume(Path::new(r"C:\Users"));
        assert_eq!(plain, volume(Path::new(r"\\?\c:\Users")));
        assert_ne!(plain, volume(Path::new(r"D:\Users")));
    }

    #[test]
    fn a_read_only_file_can_be_made_removable() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("object");
        std::fs::write(&path, b"x").expect("file");
        let mut permissions = path.metadata().expect("meta").permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&path, permissions).expect("readonly");
        make_removable(&path, &path.symlink_metadata().expect("meta"));
        std::fs::remove_file(&path).expect("removed");
    }
}
