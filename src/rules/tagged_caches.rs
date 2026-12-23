//! Build output and caches that tools marked themselves, outside projects.
//!
//! `CARGO_TARGET_DIR=~/.local/share/x/target` puts tens of gigabytes where no
//! rule about projects or known caches looks. Cargo, ccache, uv, Bazel, pytest
//! and others leave a `CACHEDIR.TAG` in such a directory to say that it can be
//! made again, wherever it is, so this looks for the tag.

use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::config::Config;
use crate::rules::{CleanupRule, temp};
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};
use crate::scanner::{project_index, walker};

const MAX_DEPTH: usize = 5;
const MIN_SIZE: u64 = 10 * 1_048_576;

/// Directories other rules cover, or that are too large and too personal to
/// walk in search of build output.
const NOT_WALKED: &[&str] = &[
    "Library",
    "Applications",
    "Desktop",
    "Documents",
    "Downloads",
    "Movies",
    "Music",
    "Pictures",
    "Public",
    ".Trash",
    ".cache",
    ".ssh",
    ".gnupg",
    ".colima",
    ".lima",
    ".rustup",
    ".git",
    "node_modules",
];

fn tagged_below(dir: &Path, depth: usize, skip: &[PathBuf]) -> Vec<PathBuf> {
    walker::subdirs(dir)
        .into_par_iter()
        .filter(|p| !NOT_WALKED.iter().any(|n| p.ends_with(n)) && !skip.contains(p))
        .flat_map(|sub| {
            if temp::is_tagged_cache(&sub) {
                vec![sub]
            } else if depth > 1 {
                tagged_below(&sub, depth - 1, skip)
            } else {
                Vec::new()
            }
        })
        .collect()
}

pub struct TaggedCachesRule;

impl CleanupRule for TaggedCachesRule {
    fn name(&self) -> &'static str {
        "Tagged build and cache directories"
    }

    fn category(&self) -> Category {
        Category::BuildArtifact
    }

    fn scan(&self, config: &Config) -> Vec<ScannedEntry> {
        let Some(home) = dirs::home_dir() else {
            return Vec::new();
        };
        let skip: Vec<PathBuf> = project_index::search_roots(&config.scan.project_roots)
            .iter()
            .map(|root| home.join(root.strip_prefix("~/").unwrap_or(root)))
            .collect();
        tagged_below(&home, MAX_DEPTH, &skip)
            .into_par_iter()
            .filter_map(|path| {
                let (size, count) = walker::dir_size_and_count(&path);
                (size >= MIN_SIZE).then(|| ScannedEntry {
                    description: format!(
                        "Marked as a cache by its tool, in {}",
                        path.parent().map_or_default(crate::util::tilde_path)
                    ),
                    path,
                    size,
                    category: Category::BuildArtifact,
                    // Away from its project, a target directory may be where
                    // somebody runs the finished program from.
                    safety: SafetyLevel::Caution,
                    item_count: Some(count),
                    growth: None,
                    owner: crate::owners::Owner::default(),
                    in_use: 0,
                })
            })
            .collect()
    }
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![Box::new(TaggedCachesRule)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_is_found_wherever_the_directory_is_and_a_lookalike_is_not() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let target = tmp.path().join(".local/share/dev/target-x");
        std::fs::create_dir_all(&target).expect("dir");
        std::fs::write(
            target.join("CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n# cargo\n",
        )
        .expect("tag");
        let fake = tmp.path().join("notes");
        std::fs::create_dir(&fake).expect("dir");
        std::fs::write(fake.join("CACHEDIR.TAG"), "just a file").expect("fake");
        let skipped = tmp.path().join("Workspace");
        std::fs::create_dir(&skipped).expect("dir");
        std::fs::copy(target.join("CACHEDIR.TAG"), skipped.join("CACHEDIR.TAG")).expect("copy");

        assert_eq!(tagged_below(tmp.path(), 5, &[skipped]), [target]);
    }
}
