use std::path::PathBuf;

use crate::config::Config;
use crate::rules::CleanupRule;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};

// -- macOS-only cache_rule! rules --

// -- Custom rules --

pub struct FontCacheRule;

impl CleanupRule for FontCacheRule {
    fn name(&self) -> &'static str {
        "Font caches"
    }

    fn category(&self) -> Category {
        Category::SystemJunk
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let mut entries = Vec::new();
        let var_folders = PathBuf::from("/private/var/folders");

        if !var_folders.exists() {
            return entries;
        }

        if let Ok(top_dirs) = std::fs::read_dir(&var_folders) {
            for top in top_dirs.flatten() {
                if !top.path().is_dir() {
                    continue;
                }
                if let Ok(sub_dirs) = std::fs::read_dir(top.path()) {
                    for sub in sub_dirs.flatten() {
                        let c_dir = sub.path().join("C");
                        if !c_dir.exists() || !c_dir.is_dir() {
                            continue;
                        }
                        if let Ok(c_entries) = std::fs::read_dir(&c_dir) {
                            for c_entry in c_entries.flatten() {
                                let name = c_entry.file_name();
                                let name_str = name.to_string_lossy();
                                if name_str.contains("com.apple.FontRegistry") {
                                    let path = c_entry.path();
                                    if path.is_dir() {
                                        entries.extend(ScannedEntry::measured(
                                            path,
                                            Category::SystemJunk,
                                            SafetyLevel::Safe,
                                            "Font cache",
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        entries
    }
}

pub struct SpotlightIndexRule;

impl CleanupRule for SpotlightIndexRule {
    fn name(&self) -> &'static str {
        "Spotlight index"
    }

    fn category(&self) -> Category {
        Category::SystemJunk
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let spotlight_dir = PathBuf::from("/.Spotlight-V100");

        if !spotlight_dir.exists() {
            return Vec::new();
        }

        ScannedEntry::measured(
            spotlight_dir,
            Category::SystemJunk,
            SafetyLevel::Caution,
            "Spotlight index (requires sudo to delete)",
        )
        .into_iter()
        .collect()
    }
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![Box::new(FontCacheRule), Box::new(SpotlightIndexRule)]
}
