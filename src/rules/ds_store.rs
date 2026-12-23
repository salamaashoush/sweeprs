use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::config::Config;
use crate::rules::CleanupRule;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};
use crate::scanner::project_index;
use crate::scanner::walker;

pub struct DsStoreRule;

impl CleanupRule for DsStoreRule {
    fn name(&self) -> &'static str {
        "DS_Store files"
    }

    fn category(&self) -> Category {
        Category::SystemJunk
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let files = ds_store_files();
        if files.is_empty() {
            return Vec::new();
        }
        vec![
            ScannedEntry::new(
                std::path::PathBuf::from(ENTRY),
                files.iter().map(|f| walker::file_size(f)).sum(),
                Category::SystemJunk,
                SafetyLevel::Safe,
                format!("{} .DS_Store files", files.len()),
            )
            .with_count(files.len()),
        ]
    }
}

/// The path the entry carries: it stands for many files in many places.
pub const ENTRY: &str = "ds-store:all";

/// Every `.DS_Store` in the user's document folders and projects.
fn ds_store_files() -> Vec<PathBuf> {
    let home = dirs::home_dir().unwrap_or_default();
    let mut places: Vec<(PathBuf, usize)> = ["Desktop", "Downloads", "Documents"]
        .iter()
        .map(|d| (home.join(d), 3))
        .collect();
    let index = project_index::current();
    places.extend(index.git_roots().iter().map(|root| (root.clone(), 2)));

    let mut files: Vec<PathBuf> = places
        .par_iter()
        .flat_map_iter(|(dir, depth)| {
            let mut found = Vec::new();
            collect(dir, *depth, &mut found);
            found
        })
        .collect();
    files.sort();
    files.dedup();
    files
}

/// Delete them. One git tracks is somebody's choice, and stays.
pub fn clean() -> u64 {
    let mut freed = 0;
    for file in ds_store_files() {
        if project_index::tracked_in(&file) {
            continue;
        }
        let size = walker::file_size(&file);
        if std::fs::remove_file(&file).is_ok() {
            freed += size;
        }
    }
    freed
}

fn collect(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        if kind.is_file() && name == ".DS_Store" {
            found.push(entry.path());
        } else if kind.is_dir()
            && depth > 0
            && !matches!(
                name.to_string_lossy().as_ref(),
                "node_modules" | "target" | ".git" | ".build" | "vendor" | ".venv"
            )
        {
            collect(&entry.path(), depth - 1, found);
        }
    }
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![Box::new(DsStoreRule)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_found_to_the_given_depth_and_not_in_dependencies() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for dir in ["", "a", "a/b", "node_modules/x"] {
            let dir = tmp.path().join(dir);
            std::fs::create_dir_all(&dir).expect("dir");
            std::fs::write(dir.join(".DS_Store"), b"x").expect("file");
        }
        let mut found = Vec::new();
        collect(tmp.path(), 1, &mut found);
        assert_eq!(found.len(), 2);
    }
}
