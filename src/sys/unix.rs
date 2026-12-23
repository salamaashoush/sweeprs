use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::{AccessFlags, Pid, access, getuid};

use super::{Kind, Sharing, Stat};

pub(super) fn time(secs: i64, nanos: i64) -> SystemTime {
    match (u64::try_from(secs), u32::try_from(nanos)) {
        (Ok(secs), Ok(nanos)) => UNIX_EPOCH + Duration::new(secs, nanos),
        _ => UNIX_EPOCH,
    }
}

pub(super) fn stat_of(meta: &std::fs::Metadata) -> Stat {
    let file_type = meta.file_type();
    let kind = if file_type.is_dir() {
        Kind::Dir
    } else if file_type.is_file() {
        Kind::File
    } else if file_type.is_symlink() {
        Kind::Link
    } else if file_type.is_socket() {
        Kind::Socket
    } else {
        Kind::Endpoint
    };
    Stat {
        kind,
        allocated: meta.blocks() * 512,
        sharing: if kind == Kind::File && meta.nlink() > 1 {
            Sharing::Whole {
                id: meta.ino(),
                count: u32::try_from(meta.nlink()).unwrap_or(u32::MAX),
            }
        } else {
            Sharing::No
        },
        device: meta.dev(),
        changed: time(meta.mtime(), meta.mtime_nsec()).max(time(meta.ctime(), meta.ctime_nsec())),
        mine: meta.uid() == getuid().as_raw(),
    }
}

pub fn is_superuser() -> bool {
    getuid().is_root()
}

/// Whether this user can delete `path`: it takes owning it and being able to
/// write to its parent. A name such as `/private/var/` says nothing on its own,
/// since every user's temp directory lives under it.
pub fn may_remove(path: &Path) -> bool {
    if is_superuser() {
        return true;
    }
    let parent_writable = path
        .parent()
        .is_some_and(|parent| access(parent, AccessFlags::W_OK).is_ok());
    // What is not there cannot be asked about its owner.
    let mine = path
        .symlink_metadata()
        .map_or(true, |m| m.uid() == getuid().as_raw());
    mine && parent_writable
}

/// Give the owner full access to a directory that is about to go.
///
/// Go's module cache is read-only by design. Unlinking needs access to the
/// parent directory only, so files are left alone, and only the owner's bits
/// are added: a daemon that finds its socket directory world-writable refuses
/// to use it.
pub fn make_removable(path: &Path, meta: &std::fs::Metadata) {
    let mode = meta.permissions().mode();
    if meta.is_dir() && mode & 0o700 != 0o700 {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | 0o700));
    }
}

/// Whether the kernel refuses a connection to the socket at `path`, which it
/// does once no program listens on it.
pub fn nothing_listens(path: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(path)
        .is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused)
}

/// Start a command in a process group of its own, so that `stop_group` reaches
/// the helpers it spawns (`git gc` runs `repack` and `pack-objects`).
pub fn detach(command: &mut Command) {
    std::os::unix::process::CommandExt::process_group(command, 0);
}

/// Stop a detached child and everything it started.
///
/// SIGTERM first: git removes its `gc.pid` and temp packs on SIGTERM, but a
/// SIGKILL leaves `gc.pid` behind and the repo reads as busy afterwards.
pub fn stop_group(child: &mut Child) {
    const GRACE: Duration = Duration::from_secs(3);

    let Ok(pid) = i32::try_from(child.id()) else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };
    let group = Pid::from_raw(pid);

    let _ = killpg(group, Signal::SIGTERM);
    let deadline = Instant::now() + GRACE;
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // The leader may be gone while its helpers are still running.
    let _ = killpg(group, Signal::SIGKILL);
    let _ = child.wait();
}

/// Ask a process to quit.
pub fn request_quit(pid: u32) -> io::Result<()> {
    let pid = i32::try_from(pid).map_err(|_| io::Error::other("pid out of range"))?;
    kill(Pid::from_raw(pid), Signal::SIGTERM).map_err(io::Error::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn your_own_temp_files_need_no_root_and_system_files_do() {
        if is_superuser() {
            return;
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let mine = tmp.path().join("leftover");
        std::fs::write(&mine, b"x").expect("file");
        assert!(may_remove(&mine));
        assert!(!may_remove(Path::new("/usr/bin")));
        assert!(!may_remove(Path::new("/usr/not-there")));
    }

    #[test]
    fn only_the_owners_bits_are_added_and_only_to_directories() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("ipc");
        let lock = dir.join("lock");
        std::fs::create_dir(&dir).expect("dir");
        std::fs::write(&lock, b"1").expect("file");
        for (path, mode) in [(&lock, 0o400), (&dir, 0o500)] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
            make_removable(path, &path.symlink_metadata().expect("meta"));
        }
        let mode = |p: &Path| p.metadata().expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&lock), 0o400);
    }
}
