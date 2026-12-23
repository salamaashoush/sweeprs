//! Offer what is inside a shared directory, one item at a time.
//!
//! Temp, log and trash directories are themselves part of the system: other
//! users' files, live IPC endpoints and the directory's own permissions all
//! live there. Rules that clean them offer each item inside, never the root.

use std::path::Path;
use std::time::SystemTime;

use rayon::prelude::*;

use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};
use crate::scanner::walker;
use crate::sys::{self, Kind, Stat};

pub struct Contents<'a> {
    pub category: Category,
    pub safety: SafetyLevel,
    pub description: &'a str,
    /// Offer only items nothing inside has been changed since, and that
    /// nothing listens in; `None` takes everything.
    pub untouched_since: Option<SystemTime>,
}

impl Contents<'_> {
    pub fn push(&self, entries: &mut Vec<ScannedEntry>, dir: &Path) {
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            return;
        };
        let mut found: Vec<ScannedEntry> = read_dir
            .flatten()
            .filter_map(|item| {
                let path = item.path();
                let size = match self.untouched_since {
                    Some(since) => removable_size(&path, since)?,
                    None => Some(walker::dir_size(&path)).filter(|size| *size > 0)?,
                };
                Some(ScannedEntry::new(
                    path,
                    size,
                    self.category,
                    self.safety,
                    self.description.to_owned(),
                ))
            })
            .collect();
        name_repeat_producers(&mut found);
        entries.append(&mut found);
    }
}

/// Name the producer of items that share a stem.
///
/// Thousands of `tool-run-x8Kq2Z` directories are one tool that does not
/// clean up after itself; saying so is more useful than listing them.
pub fn name_repeat_producers(found: &mut [ScannedEntry]) {
    const REPEATS: usize = 3;
    let mut counts: rustc_hash::FxHashMap<String, usize> = rustc_hash::FxHashMap::default();
    for entry in found.iter() {
        if let Some(stem) = entry
            .path
            .file_name()
            .and_then(|n| random_suffix_stem(&n.to_string_lossy()))
        {
            *counts.entry(stem).or_default() += 1;
        }
    }
    for entry in found.iter_mut() {
        let Some(stem) = entry
            .path
            .file_name()
            .and_then(|n| random_suffix_stem(&n.to_string_lossy()))
        else {
            continue;
        };
        if let Some(&count) = counts.get(&stem)
            && count >= REPEATS
        {
            entry.description = format!("{}: {stem}* ({count} left behind)", entry.description);
        }
    }
}

/// The part of a name before a random-looking suffix, if it has one.
///
/// A suffix is random when it follows a separator, is at least six letters or
/// digits long, and mixes in a digit or both cases, which `mktemp` and
/// `tempfile` names do and words do not.
fn random_suffix_stem(name: &str) -> Option<String> {
    let cut = name.rfind(['-', '_', '.', ','])?;
    let (stem, suffix) = (&name[..cut], &name[cut + 1..]);
    let random = suffix.len() >= 6
        && suffix.chars().all(|c| c.is_ascii_alphanumeric())
        && (suffix.chars().any(|c| c.is_ascii_digit())
            || (suffix.chars().any(|c| c.is_ascii_uppercase())
                && suffix.chars().any(|c| c.is_ascii_lowercase())));
    (random && !stem.is_empty()).then(|| format!("{stem}{}", &name[cut..=cut]))
}

/// Allocated size of an item that is safe to remove, or `None` if it is not.
///
/// A directory's own modification time says nothing about the files inside it,
/// so every descendant is checked. A socket or FIFO anywhere in the tree means a
/// process may still be listening on it, however old it looks: a daemon's
/// socket directory keeps the timestamp of the day the daemon started. An item
/// owned by someone else cannot be removed whole, and a partial removal is
/// worse than none.
pub fn removable_size(path: &Path, untouched_since: SystemTime) -> Option<u64> {
    let size = idle_size(path, &sys::stat(path).ok()?, untouched_since)?;
    (size > 0).then_some(size)
}

fn idle_size(path: &Path, stat: &Stat, untouched_since: SystemTime) -> Option<u64> {
    if !stat.mine
        || matches!(stat.kind, Kind::Socket | Kind::Endpoint)
        || stat.changed >= untouched_since
    {
        return None;
    }
    if stat.kind != Kind::Dir {
        return Some(stat.allocated);
    }
    sys::read_dir(path)
        .ok()?
        .par_iter()
        .map(|child| idle_size(&path.join(&child.name), &child.stat, untouched_since))
        .try_reduce(|| 0, |a, b| Some(a + b))
        .map(|inside| inside + stat.allocated)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;

    fn age(path: &Path, when: SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .expect("open")
            .set_modified(when)
            .expect("set mtime");
    }

    fn scan(dir: &Path, untouched_since: Option<SystemTime>) -> Vec<PathBuf> {
        let contents = Contents {
            category: Category::SystemJunk,
            safety: SafetyLevel::Caution,
            description: "temp",
            untouched_since,
        };
        let mut entries = Vec::new();
        contents.push(&mut entries, dir);
        let mut paths: Vec<PathBuf> = entries.into_iter().map(|e| e.path).collect();
        paths.sort();
        paths
    }

    #[test]
    fn items_are_listed_one_by_one_and_never_the_directory_itself() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        std::fs::write(dir.join("a.log"), b"old").expect("file");
        std::fs::create_dir(dir.join("build")).expect("dir");
        std::fs::write(dir.join("build/out.o"), b"old").expect("nested");

        assert_eq!(scan(dir, None), vec![dir.join("a.log"), dir.join("build")]);
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_holding_a_socket_is_left_alone_however_old() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        std::fs::create_dir(dir.join("ipc")).expect("ipc dir");
        let _listener = std::os::unix::net::UnixListener::bind(dir.join("ipc/d")).expect("bind");
        std::fs::write(dir.join("ipc/lock"), b"1").expect("lock");

        assert_eq!(
            scan(dir, Some(SystemTime::now() + Duration::from_secs(60))),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    fn an_old_directory_with_a_recent_file_inside_is_not_offered() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        for name in ["idle", "live"] {
            std::fs::create_dir(dir.join(name)).expect("dir");
            std::fs::write(dir.join(name).join("log"), b"x").expect("file");
        }
        // Judged from an hour ahead, all of this is old but the one file
        // written since.
        let cutoff = SystemTime::now() + Duration::from_secs(3600);
        age(&dir.join("live/log"), cutoff + Duration::from_secs(1));

        assert_eq!(scan(dir, Some(cutoff)), vec![dir.join("idle")]);
    }

    #[test]
    fn random_suffixes_are_recognised_and_words_are_not() {
        assert_eq!(
            random_suffix_stem("ferridriver-integration-,3gAVce").as_deref(),
            Some("ferridriver-integration-,")
        );
        assert_eq!(random_suffix_stem(".tmpA83lWJ").as_deref(), None);
        assert_eq!(
            random_suffix_stem("tool-run_x8Kq2Z").as_deref(),
            Some("tool-run_")
        );
        assert_eq!(random_suffix_stem("com.apple.remotemanagement"), None);
        assert_eq!(random_suffix_stem("build-output"), None);
    }

    #[test]
    fn three_items_with_one_stem_name_their_producer() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for name in ["run-a1b2c3", "run-d4e5f6", "run-g7h8i9", "notes.txt"] {
            std::fs::write(tmp.path().join(name), b"x").expect("file");
        }
        let contents = Contents {
            category: Category::SystemJunk,
            safety: SafetyLevel::Caution,
            description: "User temp files",
            untouched_since: None,
        };
        let mut entries = Vec::new();
        contents.push(&mut entries, tmp.path());
        let mut descriptions: Vec<_> = entries.iter().map(|e| e.description.as_str()).collect();
        descriptions.sort_unstable();
        assert_eq!(
            descriptions,
            [
                "User temp files",
                "User temp files: run-* (3 left behind)",
                "User temp files: run-* (3 left behind)",
                "User temp files: run-* (3 left behind)",
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_item_owned_by_someone_else_is_left_alone() {
        if crate::sys::is_superuser() {
            return;
        }
        let later = SystemTime::now() + Duration::from_secs(60);
        assert_eq!(removable_size(Path::new("/usr/bin/env"), later), None);
    }
}
