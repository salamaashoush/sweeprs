use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rayon::prelude::*;

use super::disk_map::{Activity, DiskMap};
use crate::sys::{self, Kind, Sharing, Stat};

/// How long after a change a directory's time is sure to show the next one.
///
/// Times are kept in steps: two seconds on FAT, a clock tick of 16 ms on Windows.
/// A change in the same step as the last one leaves the time as it was.
pub const SETTLES_IN: Duration = Duration::from_secs(2);

/// Whether what was read of a directory with this modification time can be
/// recognised as outdated later.
pub fn is_settled(modified: SystemTime) -> bool {
    SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age >= SETTLES_IN)
}

/// The paths directly in `dir`, or none if it cannot be read.
pub fn children(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect()
}

/// The directories directly in `dir`. A link to one is not one.
pub fn subdirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect()
}

/// Space a single file actually occupies, in allocated blocks.
///
/// `metadata().len()` is the logical length, which for a sparse file -- a
/// simulator runtime `.dmg`, a VM disk image, an agent's SQLite store -- can be
/// many times what deleting it would return. `dir_size` already measures
/// allocated bytes, so using the logical length for files made the same scan
/// report two different things depending on whether the entry was a file or a
/// directory.
pub fn file_size(path: &Path) -> u64 {
    sys::stat(path).map_or(0, |s| s.allocated)
}

/// What deleting `path` would free, in allocated bytes.
pub fn dir_size(path: &Path) -> u64 {
    dir_size_and_count(path).0
}

/// Measure a directory without consulting or updating any cache.
///
/// Used after a delete, where the whole point is to see what is left on disk.
pub fn dir_size_uncached(path: &Path) -> u64 {
    super::tree::measure(path, false).size
}

/// What deleting `path` would free, and how many entries it holds directly.
pub fn dir_size_and_count(path: &Path) -> (u64, usize) {
    let measure = || super::tree::measure(path, true);
    let measured = match super::disk_map::current() {
        Some(map) => map.measured(path, measure),
        None => measure(),
    };
    (measured.size, measured.entries)
}

/// When anything at or below `path` last changed: written, renamed or put there.
///
/// A directory's own time only tracks its direct entries, so everything in it
/// counts. With a `map`, trees nothing changed in are read from it.
pub fn newest_change(path: &Path, map: Option<&DiskMap>) -> Option<SystemTime> {
    let stat = sys::stat(path).ok()?;
    if stat.kind != Kind::Dir {
        return Some(stat.changed);
    }
    Some(activity_of(path, &stat, map).newest)
}

fn activity_of(dir: &Path, stat: &Stat, map: Option<&DiskMap>) -> Activity {
    if let Some(known) = map.and_then(|map| map.activity(dir)) {
        return known;
    }
    let children = sys::read_dir(dir);
    let mut activity = Activity {
        newest: stat.changed,
        oldest: stat.changed,
        occupied: stat.allocated,
        shared: false,
        special: !stat.mine || children.is_err(),
    };
    let children = children.unwrap_or_default();
    let remembered = children.len() >= Activity::WORTH_KEEPING;
    let below: Vec<Activity> = children
        .into_par_iter()
        .map(|child| {
            if child.stat.kind == Kind::Dir {
                return activity_of(&dir.join(&child.name), &child.stat, map);
            }
            Activity {
                newest: child.stat.changed,
                oldest: child.stat.changed,
                occupied: child.stat.allocated,
                shared: child.stat.sharing != Sharing::No,
                special: !child.stat.mine
                    || matches!(child.stat.kind, Kind::Socket | Kind::Endpoint),
            }
        })
        .collect();
    for child in below {
        activity.add(&child);
    }
    if remembered && let Some(map) = map {
        map.add_activity(dir, activity);
    }
    activity
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_that_just_changed_is_not_settled() {
        let now = SystemTime::now();
        assert!(is_settled(now - SETTLES_IN));
        assert!(!is_settled(now + Duration::from_secs(60)), "just now");
    }

    #[test]
    fn a_change_deep_inside_is_the_newest_and_memory_agrees() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let deep = tmp.path().join("a/b");
        std::fs::create_dir_all(&deep).expect("dirs");
        for i in 0..Activity::WORTH_KEEPING {
            std::fs::write(deep.join(i.to_string()), b"x").expect("file");
        }
        let later = SystemTime::now() + std::time::Duration::from_secs(500);
        std::fs::File::options()
            .write(true)
            .open(deep.join("7"))
            .expect("open")
            .set_modified(later)
            .expect("mtime");
        let map = DiskMap::empty();
        for map in [None, Some(&map), Some(&map)] {
            assert_eq!(newest_change(tmp.path(), map), Some(later));
        }
        assert!(map.activity(&deep).is_some());
    }
}
