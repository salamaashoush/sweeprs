use std::path::PathBuf;
use std::time::SystemTime;

use crate::config::Config;
use crate::rules::CleanupRule;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};

pub struct OldDownloadsRule;

impl CleanupRule for OldDownloadsRule {
    fn name(&self) -> &'static str {
        "Old Downloads"
    }

    fn category(&self) -> Category {
        Category::OldDownload
    }

    fn scan(&self, config: &Config) -> Vec<ScannedEntry> {
        old_downloads(config)
            .into_iter()
            .filter_map(|(path, days)| {
                let name = path.file_name()?.to_string_lossy();
                let description = format!("{name} ({days} days old)");
                ScannedEntry::measured(
                    path,
                    Category::OldDownload,
                    SafetyLevel::Caution,
                    description,
                )
            })
            .collect()
    }
}

/// Installers that have lain in Downloads for the configured time.
///
/// They are the downloads that can be had again, so unlike the rest they are
/// part of system junk, which a bare `clean` covers.
pub struct OldInstallersRule;

/// Extensions of what installs software and is not needed afterwards.
const INSTALLERS: &[&str] = if cfg!(target_os = "macos") {
    &["dmg", "pkg", "iso"]
} else if cfg!(windows) {
    &["msi", "msix", "msixbundle", "appx", "iso"]
} else {
    &["deb", "rpm", "appimage", "flatpakref", "snap", "iso"]
};

impl CleanupRule for OldInstallersRule {
    fn name(&self) -> &'static str {
        "Old installers"
    }

    fn category(&self) -> Category {
        Category::SystemJunk
    }

    fn scan(&self, config: &Config) -> Vec<ScannedEntry> {
        old_downloads(config)
            .into_iter()
            .filter(|(path, _)| {
                path.is_file()
                    && path
                        .extension()
                        .is_some_and(|e| INSTALLERS.iter().any(|i| e.eq_ignore_ascii_case(i)))
            })
            .filter_map(|(path, _)| {
                let name = path.file_name()?.to_string_lossy();
                let description = format!("Installer: {name}");
                ScannedEntry::measured(
                    path,
                    Category::SystemJunk,
                    SafetyLevel::Caution,
                    description,
                )
            })
            .collect()
    }
}

/// What is directly in Downloads and has been for the configured time, with its
/// age in days.
fn old_downloads(config: &Config) -> Vec<(PathBuf, u64)> {
    let Some(downloads) = dirs::download_dir() else {
        return Vec::new();
    };
    let now = SystemTime::now();
    std::fs::read_dir(downloads)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            // Browsers and archivers keep the time the server or the archive
            // gives; `changed` also knows when the file arrived here.
            let changed = crate::sys::stat(&entry.path()).ok()?.changed;
            let age = now.duration_since(changed).ok()?;
            let days = age.as_secs() / 86_400;
            (days >= config.categories.download_age_days).then(|| (entry.path(), days))
        })
        .collect()
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![Box::new(OldDownloadsRule), Box::new(OldInstallersRule)]
}
