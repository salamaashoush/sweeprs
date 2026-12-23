//! What changed on a volume since a position, from the log `fseventsd` keeps.
//!
//! macOS records every directory something changed in, whether or not a program
//! is listening, and replays that log from any position still in it. So a scan
//! can ask what happened since the last one without a process in between.
//!
//! The log is a hint about where to look, never a promise. Every way it can be
//! incomplete ends in `None`, which means: look yourself.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::null;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::{Change, Position};

type Ref = *const c_void;

const NO_DEFER: u32 = 0x0000_0002;
const MUST_SCAN_SUBDIRS: u32 = 0x0000_0001;
const EVENT_IDS_WRAPPED: u32 = 0x0000_0008;
const HISTORY_DONE: u32 = 0x0000_0010;
const UTF8: u32 = 0x0800_0100;

#[repr(C)]
struct Context {
    version: isize,
    info: *const c_void,
    retain: Ref,
    release: Ref,
    describe: Ref,
}

#[repr(C)]
struct ArrayCallbacks {
    _opaque: [u8; 0],
}

type Callback = extern "C" fn(
    stream: Ref,
    info: *const c_void,
    count: usize,
    paths: *const *const c_char,
    flags: *const u32,
    ids: *const u64,
);

// CoreServices brings CoreFoundation with it.
#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: ArrayCallbacks;
    fn CFRelease(object: Ref);
    fn CFStringCreateWithBytes(
        allocator: Ref,
        bytes: *const u8,
        len: isize,
        encoding: u32,
        external: u8,
    ) -> Ref;
    fn CFArrayCreate(
        allocator: Ref,
        values: *const Ref,
        count: isize,
        callbacks: *const ArrayCallbacks,
    ) -> Ref;
    fn CFUUIDCreateString(allocator: Ref, uuid: Ref) -> Ref;
    fn CFStringGetCString(string: Ref, buffer: *mut c_char, size: isize, encoding: u32) -> u8;

    fn FSEventsGetCurrentEventId() -> u64;
    fn FSEventsCopyUUIDForDevice(device: i32) -> Ref;
    fn FSEventStreamCreate(
        allocator: Ref,
        callback: Callback,
        context: *const Context,
        paths: Ref,
        since: u64,
        latency: f64,
        flags: u32,
    ) -> Ref;
    fn FSEventStreamSetDispatchQueue(stream: Ref, queue: Ref);
    fn FSEventStreamStart(stream: Ref) -> u8;
    fn FSEventStreamStop(stream: Ref);
    fn FSEventStreamInvalidate(stream: Ref);
    fn FSEventStreamRelease(stream: Ref);

    fn dispatch_queue_create(label: *const c_char, attributes: Ref) -> Ref;
    fn dispatch_sync_f(queue: Ref, context: *mut c_void, work: extern "C" fn(*mut c_void));
    fn dispatch_release(object: Ref);
}

/// A Core Foundation object, released when dropped.
struct Owned(Ref);

impl Owned {
    fn new(object: Ref) -> Option<Self> {
        (!object.is_null()).then_some(Self(object))
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: `new` admits only objects this code created and owns.
        unsafe { CFRelease(self.0) };
    }
}

/// Where the log of the volume `path` is on stands now. The volume is named by
/// the log's own id, which changes when the log is erased or starts over.
pub fn position(path: &Path) -> Option<Position> {
    let device = super::stat(path).ok()?.device;
    let device = i32::try_from(device).ok()?;
    let mut buffer = [0 as c_char; 64];
    // SAFETY: both objects are owned and checked for null, and the buffer's own
    // length bounds what is written to it.
    let written = unsafe {
        let uuid = Owned::new(FSEventsCopyUUIDForDevice(device))?;
        let text = Owned::new(CFUUIDCreateString(null(), uuid.0))?;
        CFStringGetCString(text.0, buffer.as_mut_ptr(), 64, UTF8)
    };
    if written == 0 {
        return None;
    }
    // SAFETY: the call above succeeded, so the buffer holds a C string.
    let volume = unsafe { CStr::from_ptr(buffer.as_ptr()) };
    Some(Position {
        volume: volume.to_str().ok()?.to_owned(),
        // SAFETY: takes nothing and cannot fail.
        event: unsafe { FSEventsGetCurrentEventId() },
    })
}

#[derive(Default)]
struct Log {
    changes: Vec<Change>,
    done: bool,
    broken: bool,
}

#[derive(Default)]
struct Collector {
    log: Mutex<Log>,
    finished: Condvar,
}

extern "C" fn collect(
    _stream: Ref,
    info: *const c_void,
    count: usize,
    paths: *const *const c_char,
    flags: *const u32,
    ids: *const u64,
) {
    // SAFETY: `info` is the collector `changes_since` keeps alive until the
    // queue has drained, and the system passes `count` valid elements in each
    // array.
    let (collector, paths, flags, ids) = unsafe {
        (
            &*info.cast::<Collector>(),
            std::slice::from_raw_parts(paths, count),
            std::slice::from_raw_parts(flags, count),
            std::slice::from_raw_parts(ids, count),
        )
    };
    let mut log = collector.log.lock().unwrap_or_else(PoisonError::into_inner);
    for ((path, flags), id) in paths.iter().zip(flags).zip(ids) {
        if flags & EVENT_IDS_WRAPPED != 0 {
            log.broken = true;
        }
        if flags & HISTORY_DONE != 0 {
            log.done = true;
            continue;
        }
        if log.done {
            continue;
        }
        // SAFETY: each path is a C string that outlives this call.
        let bytes = unsafe { CStr::from_ptr(*path) }.to_bytes();
        let trimmed = bytes.strip_suffix(b"/").unwrap_or(bytes);
        log.changes.push(Change {
            dir: PathBuf::from(std::ffi::OsString::from_vec(trimmed.to_vec())),
            event: *id,
            below: flags & MUST_SCAN_SUBDIRS != 0,
        });
    }
    if log.done || log.broken {
        collector.finished.notify_all();
    }
}

extern "C" fn nothing(_: *mut c_void) {}

/// Every directory at or below `root` something changed in after event `since`.
///
/// `None` when the log cannot answer in `budget`. A day of a busy machine takes
/// minutes to replay, longer than looking at the disk does.
pub fn changes_since(root: &Path, since: u64, budget: Duration) -> Option<Vec<Change>> {
    let deadline = Instant::now() + budget;
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        let changes = replay(root, since, left)?;
        // On a busy machine the system can hand events out faster than it finds
        // room for them, and then says no more than "somewhere below the root".
        // The log still has them, so asking again mostly brings the detail.
        if !changes.iter().any(|c| c.below && c.dir == root) {
            return Some(changes);
        }
    }
}

fn replay(root: &Path, since: u64, budget: Duration) -> Option<Vec<Change>> {
    // SAFETY: takes nothing and cannot fail.
    if unsafe { FSEventsGetCurrentEventId() } < since {
        return None;
    }
    let bytes = root.as_os_str().as_bytes();
    let len = isize::try_from(bytes.len()).ok()?;
    // SAFETY: pointer and length describe `bytes`, which is copied. The array
    // holds one live string, which it retains.
    let (_name, paths) = unsafe {
        let name = Owned::new(CFStringCreateWithBytes(
            null(),
            bytes.as_ptr(),
            len,
            UTF8,
            0,
        ))?;
        let paths = Owned::new(CFArrayCreate(
            null(),
            &raw const name.0,
            1,
            &raw const kCFTypeArrayCallBacks,
        ))?;
        (name, paths)
    };

    let collector = Collector::default();
    let context = Context {
        version: 0,
        info: (&raw const collector).cast(),
        retain: null(),
        release: null(),
        describe: null(),
    };
    let label = CString::new("sweeprs.changes").ok()?;
    // SAFETY: the stream is stopped and invalidated, and its queue drained,
    // before `collector` goes out of scope, so no callback outlives it.
    unsafe {
        let stream = FSEventStreamCreate(
            null(),
            collect,
            &raw const context,
            paths.0,
            since,
            0.0,
            NO_DEFER,
        );
        if stream.is_null() {
            return None;
        }
        let queue = dispatch_queue_create(label.as_ptr(), null());
        FSEventStreamSetDispatchQueue(stream, queue);
        if FSEventStreamStart(stream) != 0 {
            let log = collector.log.lock().unwrap_or_else(PoisonError::into_inner);
            drop(
                collector
                    .finished
                    .wait_timeout_while(log, budget, |log| !log.done && !log.broken),
            );
            FSEventStreamStop(stream);
        }
        FSEventStreamInvalidate(stream);
        FSEventStreamRelease(stream);
        dispatch_sync_f(queue, std::ptr::null_mut(), nothing);
        dispatch_release(queue);
    }

    let log = collector
        .log
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    (log.done && !log.broken).then_some(log.changes)
}
