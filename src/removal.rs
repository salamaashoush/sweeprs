//! Removing a tree completely, or as much of it as can go.
//!
//! `remove_dir_all` stops at the first file it cannot delete and leaves the
//! rest: one locked file kept a hundred gigabytes of cache on disk. This keeps
//! going, and it can also leave in place the parts of a cache a running program
//! is using while the rest goes.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use rayon::prelude::*;

use crate::in_use::OpenFiles;
use crate::sys::{self, Kind};

/// Rounds of listing a directory that a running program keeps refilling.
const ATTEMPTS: usize = 3;

/// What a removal could not take.
#[derive(Default)]
pub struct Leftover {
    /// Files and directories that refused to go.
    pub failed: usize,
    pub first_error: Option<(PathBuf, io::Error)>,
    /// Directories left whole because a program has files in them open.
    pub in_use: usize,
}

struct Removal<'a> {
    device: u64,
    open: Option<&'a OpenFiles>,
    failed: AtomicUsize,
    in_use: AtomicUsize,
    first_error: Mutex<Option<(PathBuf, io::Error)>>,
}

/// Remove `path`. With `open`, parts of it that a program is using stay.
pub fn remove(path: &Path, open: Option<&OpenFiles>) -> io::Result<Leftover> {
    let stat = sys::stat(path)?;
    let is_dir = stat.kind == Kind::Dir;
    let open = open.filter(|open| open.held_under(path).is_some());
    // The standard library removes relative to open directory handles, which
    // nothing can redirect midway, so it goes first and does all of most trees.
    if open.is_none() {
        let removed = if is_dir {
            std::fs::remove_dir_all(path)
        } else {
            remove_leaf(path, &path.symlink_metadata()?)
        };
        if removed.is_ok() || !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return removed.map(|()| Leftover::default());
        }
    }

    let removal = Removal {
        device: stat.device,
        open,
        failed: AtomicUsize::new(0),
        in_use: AtomicUsize::new(0),
        first_error: Mutex::new(None),
    };
    removal.tree(path, true);
    Ok(Leftover {
        failed: removal.failed.into_inner(),
        in_use: removal.in_use.into_inner(),
        first_error: removal
            .first_error
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    })
}

impl Removal<'_> {
    fn fail(&self, path: &Path, error: io::Error) -> bool {
        if sys::is_in_use_error(&error) {
            self.in_use.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.failed.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut first) = self.first_error.lock() {
            first.get_or_insert_with(|| (path.to_path_buf(), error));
        }
        false
    }

    /// Remove `path` and everything below it; returns whether it is gone.
    fn tree(&self, path: &Path, is_root: bool) -> bool {
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return true,
            Err(e) => return self.fail(path, e),
        };
        let held = self
            .open
            .is_some_and(|open| open.held_under(path).is_some());
        sys::make_removable(path, &meta);
        let stat = match sys::stat(path) {
            Ok(stat) => stat,
            Err(e) => return self.fail(path, e),
        };
        if stat.kind != Kind::Dir {
            if held {
                self.in_use.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            return match remove_leaf(path, &meta) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => self.fail(path, e),
                _ => true,
            };
        }
        if stat.device != self.device {
            return self.fail(path, io::Error::other("another volume is mounted here"));
        }

        for attempt in 1.. {
            let children = match sys::read_dir(path) {
                Ok(children) => children,
                Err(e) => return self.fail(path, e),
            };
            // A directory with files of its own is one unit: a browser profile,
            // a tool version, one project's build. Taking the closed half of it
            // breaks the program holding the other half. Directories that only
            // hold directories are shelves, and each unit on them is judged
            // alone.
            if held && !is_root && children.iter().any(is_own_file) {
                self.in_use.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            let all_gone = children
                .par_iter()
                .map(|child| self.tree(&path.join(&child.name), false))
                .reduce(|| true, |a, b| a && b);
            if !all_gone {
                return false;
            }
            match std::fs::remove_dir(path) {
                Ok(()) => return true,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return true,
                Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty && attempt < ATTEMPTS => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(e) => return self.fail(path, e),
            }
        }
        unreachable!("the loop returns")
    }
}

fn is_own_file(entry: &sys::Entry) -> bool {
    entry.stat.kind != Kind::Dir && entry.name != ".DS_Store"
}

/// Remove a file or a link. Windows removes a link to a directory as one.
fn remove_leaf(path: &Path, meta: &std::fs::Metadata) -> io::Result<()> {
    if cfg!(windows) && meta.file_type().is_symlink() && path.is_dir() {
        return std::fs::remove_dir(path);
    }
    std::fs::remove_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &Path) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, b"x").expect("file");
    }

    #[test]
    fn a_whole_tree_goes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("cache");
        file(&root.join("a/b/c"));
        file(&root.join("d"));
        assert_eq!(remove(&root, None).expect("remove").failed, 0);
        assert!(!root.exists());
        assert!(remove(&root, None).is_err(), "nothing there to remove");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn one_item_that_cannot_go_does_not_keep_the_rest() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("cache");
        for i in 0..5 {
            file(&root.join(format!("d{i}/f")));
        }
        let locked = root.join("d2/f");
        let flags = |flag: &str| {
            std::process::Command::new("chflags")
                .arg(flag)
                .arg(&locked)
                .status()
                .is_ok_and(|s| s.success())
        };
        assert!(flags("uchg"));

        let left = remove(&root, None).expect("remove");
        assert!(flags("nouchg"));

        assert_eq!(left.failed, 1);
        assert_eq!(left.first_error.expect("error").0, locked);
        let remaining: Vec<_> = std::fs::read_dir(&root)
            .expect("root")
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(remaining, ["d2"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_tree_goes() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("gomod");
        file(&root.join("pkg/mod.go"));
        for dir in [root.join("pkg"), root.clone()] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).expect("chmod");
        }
        let left = remove(&root, None).expect("remove");
        assert_eq!(left.failed, 0);
        assert!(!root.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_unit_in_use_stays_whole_and_its_neighbours_go() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("cache");
        file(&root.join("index"));
        for unit in ["live", "idle"] {
            file(&root.join(format!("targets/v1/{unit}/info.json")));
            file(&root.join(format!("targets/v1/{unit}/debug/app")));
        }
        let _held = std::fs::File::open(root.join("targets/v1/live/debug/app")).expect("hold open");
        let open = OpenFiles::snapshot().expect("snapshot");

        let left = remove(&root, Some(&open)).expect("remove");

        assert_eq!((left.failed, left.in_use), (0, 1));
        assert!(root.join("targets/v1/live/info.json").exists());
        assert!(root.join("targets/v1/live/debug/app").exists());
        assert!(!root.join("targets/v1/idle").exists());
        assert!(!root.join("index").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_goes_and_its_target_stays() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let outside = tmp.path().join("outside");
        file(&outside.join("keep"));
        let root = tmp.path().join("cache");
        std::fs::create_dir(&root).expect("root");
        std::os::unix::fs::symlink(&outside, root.join("link")).expect("symlink");
        std::os::unix::fs::symlink(&outside, tmp.path().join("alias")).expect("symlink");

        remove(&root, None).expect("remove");
        remove(&tmp.path().join("alias"), None).expect("remove link");

        assert!(!root.exists());
        assert!(outside.join("keep").exists());
    }
}
