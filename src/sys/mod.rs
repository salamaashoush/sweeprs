//! What the rest of the program asks of the operating system.
//!
//! Everything that differs between macOS, Linux and Windows about files,
//! permissions and processes is answered here, so rules and the cleaner read
//! the same everywhere.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_changes;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(any(target_os = "linux", all(test, unix)))]
pub use unix::is_superuser;
#[cfg(unix)]
pub use unix::{detach, make_removable, may_remove, nothing_listens, request_quit, stop_group};
#[cfg(windows)]
pub use windows::{detach, make_removable, may_remove, nothing_listens, request_quit, stop_group};

// Windows tells no sockets or pipes among files.
#[cfg_attr(windows, allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Link,
    Socket,
    /// A FIFO or device: something a program is on the other end of.
    Endpoint,
}

/// Whether other files keep this file's blocks alive when it is deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sharing {
    No,
    /// One of `count` names or clones, told apart by `id`. The blocks go with
    /// the last of them.
    Whole {
        id: u64,
        count: u32,
    },
    /// Some blocks are shared with a clone; `unshared` says how many are not.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Partly,
}

/// One path's facts, without following it if it is a link.
#[derive(Clone, Debug)]
pub struct Stat {
    pub kind: Kind,
    /// Bytes allocated on disk. A sparse file's length can be many times this.
    pub allocated: u64,
    pub sharing: Sharing,
    /// The volume it is on; equal for paths on the same one.
    pub device: u64,
    /// When it was last written, renamed or put here, whichever came last.
    /// Unpacking and copying keep old modification times.
    pub changed: SystemTime,
    /// Whether this user owns it.
    pub mine: bool,
}

pub struct Entry {
    pub name: OsString,
    pub stat: Stat,
}

pub fn stat(path: &Path) -> io::Result<Stat> {
    #[cfg(unix)]
    return Ok(unix::stat_of(&path.symlink_metadata()?));
    #[cfg(windows)]
    return Ok(windows::stat_of(path, &path.symlink_metadata()?));
}

/// Everything directly inside `dir`, with its facts.
///
/// An entry that vanishes while the directory is read is left out.
pub fn read_dir(dir: &Path) -> io::Result<Vec<Entry>> {
    #[cfg(target_os = "macos")]
    if let Some(entries) = macos::read_dir(dir)? {
        return Ok(entries);
    }
    Ok(std::fs::read_dir(dir)?
        .flatten()
        .filter_map(|entry| {
            // On Windows the listing already carries the metadata; elsewhere
            // this is one `lstat`.
            let meta = entry.metadata().ok()?;
            #[cfg(unix)]
            let stat = unix::stat_of(&meta);
            #[cfg(windows)]
            let stat = windows::stat_of(&entry.path(), &meta);
            Some(Entry {
                name: entry.file_name(),
                stat,
            })
        })
        .collect())
}

/// The bytes of a partly shared file that go when it is deleted.
pub fn unshared(path: &Path, allocated: u64) -> u64 {
    #[cfg(target_os = "macos")]
    return macos::private_size(path).map_or(allocated, |private| private.min(allocated));
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        allocated
    }
}

/// A place in a volume's change log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Position {
    /// The log's own name. A new log is a new name, and positions in the old
    /// one mean nothing in it.
    pub volume: String,
    pub event: u64,
}

/// A directory something was changed in.
#[derive(Clone, Debug)]
pub struct Change {
    pub dir: PathBuf,
    pub event: u64,
    /// The log lost detail here: anything below may have changed too.
    pub below: bool,
}

/// Where the change log of the volume `path` is on stands now, if it has one.
pub fn change_position(path: &Path) -> Option<Position> {
    #[cfg(target_os = "macos")]
    return macos_changes::position(path);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        None
    }
}

/// Every directory at or below `root` something changed in after `event`, or `None`
/// if the log cannot say within `budget`.
pub fn changes_since(root: &Path, event: u64, budget: std::time::Duration) -> Option<Vec<Change>> {
    #[cfg(target_os = "macos")]
    return macos_changes::changes_since(root, event, budget);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (root, event, budget);
        None
    }
}

/// The real path, in the form the rest of the system spells it.
pub fn canonicalize(path: &Path) -> io::Result<PathBuf> {
    let real = path.canonicalize()?;
    #[cfg(windows)]
    return Ok(windows::without_verbatim_prefix(real));
    #[cfg(not(windows))]
    Ok(real)
}

/// Whether deleting failed because a program has the file open. Only Windows
/// refuses that.
pub fn is_in_use_error(error: &io::Error) -> bool {
    // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION.
    cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33))
}

/// Wait until nothing listens on the socket at `path`.
///
/// A test that starts a process passes on every open socket of the others for
/// the moment before the new program begins.
#[cfg(all(test, unix))]
pub fn wait_until_silent(path: &Path) {
    for _ in 0..400 {
        if nothing_listens(path) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_lists_every_entry_with_its_kind_and_size() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(tmp.path().join("sub")).expect("sub");
        std::fs::write(tmp.path().join("file"), vec![1u8; 100_000]).expect("file");
        let mut entries = read_dir(tmp.path()).expect("read");
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].stat.kind, Kind::File);
        assert!(entries[0].stat.allocated >= 100_000);
        assert!(entries[0].stat.mine);
        assert_eq!(entries[1].stat.kind, Kind::Dir);
        assert_eq!(entries[0].stat.device, entries[1].stat.device);
    }

    #[test]
    fn listing_and_asking_one_by_one_agree() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(tmp.path().join("file"), vec![1u8; 10_000]).expect("file");
        std::fs::hard_link(tmp.path().join("file"), tmp.path().join("name-two")).expect("link");
        for entry in read_dir(tmp.path()).expect("read") {
            let alone = stat(&tmp.path().join(&entry.name)).expect("stat");
            assert_eq!(entry.stat.kind, alone.kind);
            assert_eq!(entry.stat.allocated, alone.allocated);
            assert_eq!(entry.stat.sharing, alone.sharing);
            let apart = entry
                .stat
                .changed
                .duration_since(alone.changed)
                .unwrap_or_else(|e| e.duration());
            assert!(apart.as_secs() < 2);
        }
    }

    #[test]
    fn unpacking_an_old_file_counts_as_a_change() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("from-archive");
        std::fs::write(&path, b"x").expect("file");
        let long_ago = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open")
            .set_modified(long_ago)
            .expect("mtime");
        assert!(stat(&path).expect("stat").changed > long_ago);
    }
}
