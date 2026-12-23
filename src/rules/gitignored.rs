use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use rayon::prelude::*;
use rustc_hash::FxHashSet;

use crate::config::Config;
use crate::rules::CleanupRule;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};
use crate::scanner::project_index;
use crate::scanner::walker;

/// Directories already covered by other rules -- skip these to avoid duplicates.
static KNOWN_ARTIFACT_DIRS: LazyLock<FxHashSet<&'static str>> = LazyLock::new(|| {
    [
        "node_modules",
        "target",
        ".build",
        ".venv",
        "venv",
        ".tox",
        "vendor",
        "build",
        "_build",
        ".dart_tool",
    ]
    .into_iter()
    .collect()
});

/// Names that say "a tool made this", compared in lower case up to the first
/// separator: `build-release`, `cmake-build-debug` and `dist_web` all count.
const OUTPUT_NAMES: &[&str] = &[
    "build",
    "cmake",
    "dist",
    "out",
    "output",
    "obj",
    "bin",
    "coverage",
    "htmlcov",
    "tmp",
    "temp",
    "cache",
    "caches",
    "log",
    "logs",
    "target",
    "generated",
    "gen",
    "artifacts",
    "debug",
    "release",
];

/// Whole names of tools' own output directories.
const TOOL_DIRS: &[&str] = &[
    "test-results",
    "playwright-report",
    "storybook-static",
    ".cache",
    ".turbo",
    ".next",
    ".nuxt",
    ".output",
    ".parcel-cache",
    ".vite",
    ".wrangler",
    ".eslintcache",
    ".nyc_output",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".gradle",
    ".cxx",
    ".ferridriver",
    ".zig-cache",
    "zig-out",
    "DerivedData",
];

/// How sure it is that an ignored directory can be made again.
///
/// Ignored is not the same as disposable. People ignore their datasets, their
/// uploads, their secrets and their worktrees too, and for exactly those there
/// is no copy in git to go back to.
fn safety_of(dir: &Path) -> Option<SafetyLevel> {
    let name = dir.file_name()?.to_string_lossy();
    let checkout = find_checkout(dir, 3);
    if checkout == Some(Checkout::Worktree) {
        return None;
    }
    if crate::rules::temp::is_tagged_cache(dir) || is_cmake_build(dir) {
        return Some(SafetyLevel::Safe);
    }
    if checkout.is_some() {
        return None;
    }
    let lower = name.to_lowercase();
    let stem = lower
        .trim_start_matches('.')
        .split(['-', '_', '.'])
        .next()
        .unwrap_or_default();
    if OUTPUT_NAMES.contains(&stem) || TOOL_DIRS.contains(&name.as_ref()) {
        Some(SafetyLevel::Safe)
    } else {
        Some(SafetyLevel::Danger)
    }
}

/// Whether `CMake` configured a build here or, as with presets, one level down.
/// It clones dependencies into its build directory, so finding a repository in
/// one says nothing about anybody's work.
fn is_cmake_build(dir: &Path) -> bool {
    std::iter::once(dir.to_path_buf())
        .chain(walker::subdirs(dir))
        .any(|d| d.join("CMakeCache.txt").is_file())
}

#[derive(Debug, PartialEq, Eq)]
enum Checkout {
    Clone,
    /// Linked to a repository elsewhere, whose branches are worked on here.
    Worktree,
}

/// A repository or worktree checked out in `dir`; a worktree if there is one.
fn find_checkout(dir: &Path, depth: usize) -> Option<Checkout> {
    let dot_git = dir.join(".git");
    let here = if dot_git.is_dir() {
        Some(Checkout::Clone)
    } else {
        // A submodule's file leads to `.git/modules/<name>` instead.
        std::fs::read_to_string(&dot_git).ok().map(|link| {
            if link.contains("/worktrees/") {
                Checkout::Worktree
            } else {
                Checkout::Clone
            }
        })
    };
    if here == Some(Checkout::Worktree) || depth == 0 {
        return here;
    }
    let mut found = here;
    for sub in walker::subdirs(dir) {
        match find_checkout(&sub, depth - 1) {
            Some(Checkout::Worktree) => return Some(Checkout::Worktree),
            Some(Checkout::Clone) => found = Some(Checkout::Clone),
            None => {}
        }
    }
    found
}

/// Minimum size to report (1 MiB). Tiny ignored dirs are not worth listing.
const MIN_SIZE: u64 = 1_048_576;

pub struct GitignoredRule;

impl GitignoredRule {
    fn find_gitignored_dirs() -> Vec<(PathBuf, String)> {
        let index = project_index::current();
        let git_roots = index.git_roots();

        // Filter out git roots that are themselves inside a gitignored path
        // of an ancestor git root.  e.g. if `myproject/.gitignore` contains
        // `.tmp`, then `myproject/.tmp/subdir/` (which has its own `.git`)
        // should not be scanned -- the entire `.tmp/` subtree is already
        // considered disposable by the parent project.
        let filtered_roots: Vec<&PathBuf> = git_roots
            .iter()
            .filter(|root| !is_gitignored_by_ancestor(root, git_roots))
            .collect();

        filtered_roots
            .par_iter()
            .flat_map(|root| find_ignored_in_project(root))
            .collect()
    }
}

/// Check whether `root` falls under a gitignored path of any ancestor git root.
fn is_gitignored_by_ancestor(root: &Path, all_roots: &[PathBuf]) -> bool {
    for ancestor in all_roots {
        if ancestor == root || !root.starts_with(ancestor) {
            continue;
        }

        let gitignore_path = ancestor.join(".gitignore");
        if !gitignore_path.exists() {
            continue;
        }

        let mut builder = ignore::gitignore::GitignoreBuilder::new(ancestor);
        if builder.add(&gitignore_path).is_some() {
            continue;
        }
        let Ok(gitignore) = builder.build() else {
            continue;
        };

        // `matched_path_or_any_parents` checks root AND every intermediate
        // directory between `ancestor` and `root`, so if `.tmp/` is
        // ignored it will match even when root is `.tmp/subdir/`.
        if gitignore
            .matched_path_or_any_parents(root, true)
            .is_ignore()
        {
            return true;
        }
    }
    false
}

/// For a given project root, parse its `.gitignore` and find large ignored directories.
fn find_ignored_in_project(root: &Path) -> Vec<(PathBuf, String)> {
    let gitignore_path = root.join(".gitignore");
    if !gitignore_path.exists() {
        return Vec::new();
    }

    let mut builder = ignore::gitignore::GitignoreBuilder::new(root);
    if builder.add(&gitignore_path).is_some() {
        return Vec::new();
    }
    let Ok(gitignore) = builder.build() else {
        return Vec::new();
    };

    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };

    let project_name = root.file_name().map_or_else(
        || root.display().to_string(),
        |n| n.to_string_lossy().to_string(),
    );

    let mut found = Vec::new();

    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_dir() {
            continue;
        }

        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        // Skip dirs already handled by other rules
        if KNOWN_ARTIFACT_DIRS.contains(name_str.as_ref()) {
            continue;
        }

        // Skip .git itself (essential, never gitignored).
        // Other dot-dirs may be gitignored and worth reporting.
        if name_str.as_ref() == ".git" {
            continue;
        }

        let path = entry.path();

        // Check if this directory is gitignored
        let matched = gitignore.matched_path_or_any_parents(&path, true);
        if matched.is_ignore() {
            let label = format!("{name_str}/ (gitignored in {project_name})");
            found.push((path, label));
        }
    }

    found
}

impl CleanupRule for GitignoredRule {
    fn name(&self) -> &'static str {
        "Gitignored Artifacts"
    }

    fn category(&self) -> Category {
        Category::BuildArtifact
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let dirs = Self::find_gitignored_dirs();

        dirs.par_iter()
            .filter_map(|(path, description)| {
                let safety = safety_of(path)?;
                let (size, count) = walker::dir_size_and_count(path);
                if size >= MIN_SIZE && !project_index::tracked_in(path) {
                    Some(
                        ScannedEntry::new(
                            path.clone(),
                            size,
                            Category::BuildArtifact,
                            safety,
                            description.clone(),
                        )
                        .with_count(count),
                    )
                } else {
                    None
                }
            })
            .collect()
    }
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![Box::new(GitignoredRule)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignored_data_is_danger_and_ignored_output_is_safe() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let level = |name: &str| {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).expect("dir");
            safety_of(&dir)
        };
        for output in [
            "build-release",
            "Build",
            "dist",
            "test-results",
            "cmake-build-debug",
        ] {
            assert_eq!(level(output), Some(SafetyLevel::Safe), "{output}");
        }
        for own in ["data", "uploads", ".secrets", "notebooks", "managed"] {
            assert_eq!(level(own), Some(SafetyLevel::Danger), "{own}");
        }
    }

    #[test]
    fn ignored_checkouts_are_never_offered() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let worktrees = tmp.path().join("build");
        std::fs::create_dir_all(worktrees.join("feature")).expect("dir");
        std::fs::write(
            worktrees.join("feature/.git"),
            "gitdir: /work/app/.git/worktrees/feature\n",
        )
        .expect("git file");
        assert_eq!(safety_of(&worktrees), None);
        // Not even in what is a build directory otherwise.
        std::fs::write(worktrees.join("CMakeCache.txt"), "").expect("cache");
        assert_eq!(safety_of(&worktrees), None);

        let clones = tmp.path().join("tmp");
        std::fs::create_dir_all(clones.join("experiment/.git")).expect("dir");
        assert_eq!(safety_of(&clones), None);
    }

    #[test]
    fn dependencies_cmake_cloned_do_not_protect_a_build() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let build = tmp.path().join("Build");
        std::fs::create_dir_all(build.join("release/_deps/lib-src/.git")).expect("dir");
        std::fs::write(build.join("release/CMakeCache.txt"), "").expect("cache");
        assert_eq!(safety_of(&build), Some(SafetyLevel::Safe));
    }
}
