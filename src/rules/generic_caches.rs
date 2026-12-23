//! Large directories in the cache roots that no other rule knows by name.

use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::config::Config;
use crate::rules::{CleanupRule, known_dirs};
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};
use crate::scanner::walker;

const MIN_SIZE: u64 = 10_000_000;

pub struct GenericCacheDirsRule;

impl CleanupRule for GenericCacheDirsRule {
    fn name(&self) -> &'static str {
        "Other cache directories"
    }

    fn category(&self) -> Category {
        Category::AppCache
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let system = dirs::cache_dir();
        let known = known_dirs::all_places();
        let candidates: Vec<(PathBuf, SafetyLevel)> = known_dirs::cache_roots()
            .into_iter()
            .flat_map(|root| {
                // Nothing promises that what lands in `~/.cache` beside the
                // system's own cache directory is disposable.
                let safety = if system.as_ref() == Some(&root) {
                    SafetyLevel::Safe
                } else {
                    SafetyLevel::Caution
                };
                unknown_in(&root, &known)
                    .into_iter()
                    .map(move |path| (path, safety))
            })
            .collect();

        candidates
            .into_par_iter()
            .filter_map(|(path, safety)| {
                let name = path.file_name()?.to_string_lossy();
                let description = format!("{name} cache");
                ScannedEntry::at_least(MIN_SIZE, path, Category::AppCache, safety, description)
            })
            .collect()
    }
}

/// The directories in `root` that `known` does not name. One that holds a known
/// directory is gone into, so its other contents are not lost.
fn unknown_in(root: &Path, known: &[PathBuf]) -> Vec<PathBuf> {
    walker::subdirs(root)
        .into_iter()
        // This program's own cache is what makes the next scan quick.
        .filter(|path| !known.contains(path) && !path.ends_with("sweeprs"))
        .flat_map(|path| {
            if known.iter().any(|k| k.starts_with(&path)) {
                unknown_in(&path, known)
            } else {
                vec![path]
            }
        })
        .collect()
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![Box::new(GenericCacheDirsRule)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_lies_beside_a_known_directory_is_still_found() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for dir in ["Google/Chrome", "Google/AndroidStudio", "pip", "mystery"] {
            std::fs::create_dir_all(tmp.path().join(dir)).expect("dir");
        }
        let known = [tmp.path().join("Google/Chrome"), tmp.path().join("pip")];
        let mut found = unknown_in(tmp.path(), &known);
        found.sort();
        assert_eq!(
            found,
            [
                tmp.path().join("Google/AndroidStudio"),
                tmp.path().join("mystery")
            ]
        );
    }
}
