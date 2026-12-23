use std::path::PathBuf;

use rayon::prelude::*;

use crate::config::Config;
use crate::rules::CleanupRule;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};
use crate::scanner::walker;

// ---------------------------------------------------------------------------
// Simple cache_rule! based rules
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Orphaned Containers -- sandboxed app data that persists after app removal
// ---------------------------------------------------------------------------

pub struct OrphanedContainersRule;

impl CleanupRule for OrphanedContainersRule {
    fn name(&self) -> &'static str {
        "Orphaned app containers"
    }

    fn category(&self) -> Category {
        Category::MacosSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let containers_dir = home.join("Library/Containers");

        if !containers_dir.exists() {
            return Vec::new();
        }

        // Build a set of installed app bundle IDs by scanning /Applications
        // and ~/Applications for .app bundles and reading their Info.plist.
        let installed_bundles = collect_installed_bundle_ids();

        let mut entries = Vec::new();
        let Ok(read_dir) = std::fs::read_dir(&containers_dir) else {
            return entries;
        };

        for entry_result in read_dir.flatten() {
            let path = entry_result.path();
            if !path.is_dir() {
                continue;
            }

            let dirname = match path.file_name() {
                Some(n) => n.to_string_lossy().into_owned(),
                None => continue,
            };

            // Skip Apple system containers (com.apple.*)
            if dirname.starts_with("com.apple.") {
                continue;
            }

            // Newer systems name some containers by UUID; which app one belongs
            // to is not in its name.
            if !dirname.contains('.') || belongs_to_installed(&dirname, &installed_bundles) {
                continue;
            }

            let size = walker::dir_size(&path);
            // Only report containers > 10 MiB to reduce noise
            if size < 10_000_000 {
                continue;
            }

            entries.push(ScannedEntry::new(
                path,
                size,
                Category::MacosSpecific,
                SafetyLevel::Danger,
                format!("Orphaned container: {dirname} (app not installed)"),
            ));
        }

        entries
    }
}

/// Whether a container is that of an installed app, or of one of its helpers
/// and extensions, whose identifiers continue the app's own.
fn belongs_to_installed(id: &str, installed: &rustc_hash::FxHashSet<String>) -> bool {
    id.match_indices('.')
        .map(|(at, _)| &id[..at])
        .chain(std::iter::once(id))
        .any(|prefix| installed.contains(prefix))
}

/// Caches of sandboxed apps, which keep them in their containers.
pub struct SandboxCachesRule;

impl CleanupRule for SandboxCachesRule {
    fn name(&self) -> &'static str {
        "Sandboxed app caches"
    }

    fn category(&self) -> Category {
        Category::AppCache
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        const MIN_SIZE: u64 = 10_000_000;
        let library = dirs::home_dir().unwrap_or_default().join("Library");
        [
            (library.join("Containers"), "Data/Library/Caches"),
            (library.join("Group Containers"), "Library/Caches"),
        ]
        .into_iter()
        .flat_map(|(root, caches)| {
            std::fs::read_dir(root)
                .into_iter()
                .flatten()
                .flatten()
                .map(move |e| {
                    (
                        e.path().join(caches),
                        e.file_name().to_string_lossy().into_owned(),
                    )
                })
        })
        .collect::<Vec<_>>()
        .into_par_iter()
        .filter_map(|(path, app)| {
            let size = walker::dir_size(&path);
            (size >= MIN_SIZE).then(|| {
                ScannedEntry::new(
                    path,
                    size,
                    Category::AppCache,
                    SafetyLevel::Safe,
                    format!("{app} cache"),
                )
            })
        })
        .collect()
    }
}

/// Collect bundle identifiers of all installed applications.
fn collect_installed_bundle_ids() -> rustc_hash::FxHashSet<String> {
    let mut bundles = rustc_hash::FxHashSet::default();

    let app_dirs = [
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications"),
        dirs::home_dir().unwrap_or_default().join("Applications"),
    ];

    for app_dir in &app_dirs {
        collect_bundles_from(app_dir, &mut bundles, 2);
    }

    bundles
}

fn collect_bundles_from(
    dir: &std::path::Path,
    bundles: &mut rustc_hash::FxHashSet<String>,
    depth: u8,
) {
    if depth == 0 || !dir.exists() {
        return;
    }

    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };

    for entry in read_dir.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        let name = path.file_name().unwrap_or_default().to_string_lossy();

        if name.ends_with(".app") {
            // Try to read the bundle ID from Info.plist
            let plist = path.join("Contents/Info.plist");
            if let Some(bundle_id) = read_bundle_id(&plist) {
                bundles.insert(bundle_id);
            }
        } else {
            // Recurse into subdirectories (e.g., /Applications/Utilities)
            collect_bundles_from(&path, bundles, depth - 1);
        }
    }
}

fn read_bundle_id(plist_path: &std::path::Path) -> Option<String> {
    if !plist_path.exists() {
        return None;
    }
    // Use /usr/libexec/PlistBuddy to read the CFBundleIdentifier
    let output = std::process::Command::new("/usr/libexec/PlistBuddy")
        .args([
            "-c",
            "Print :CFBundleIdentifier",
            &plist_path.to_string_lossy(),
        ])
        .output()
        .ok()?;

    if output.status.success() {
        let id = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !id.is_empty() {
            return Some(id);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// macOS Sonoma+ dynamic wallpapers / aerial screen savers
// ---------------------------------------------------------------------------

pub struct DynamicWallpaperRule;

impl CleanupRule for DynamicWallpaperRule {
    fn name(&self) -> &'static str {
        "Dynamic wallpapers & screen savers"
    }

    fn category(&self) -> Category {
        Category::MacosSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let mut entries = Vec::new();

        // Sonoma+ stores downloaded aerial wallpapers here
        let wallpaper_paths = [
            home.join("Library/Application Support/com.apple.wallpaper"),
            home.join("Library/Caches/com.apple.wallpaper"),
        ];

        for path in &wallpaper_paths {
            if path.exists() {
                let size = walker::dir_size(path);
                if size > 0 {
                    entries.push(ScannedEntry::new(
                        path.clone(),
                        size,
                        Category::MacosSpecific,
                        SafetyLevel::Safe,
                        "Dynamic wallpapers (re-downloadable)",
                    ));
                }
            }
        }

        entries
    }
}

// ---------------------------------------------------------------------------
// Final Cut Pro render files and proxy media
// ---------------------------------------------------------------------------

pub struct FinalCutProRule;

impl CleanupRule for FinalCutProRule {
    fn name(&self) -> &'static str {
        "Final Cut Pro cache"
    }

    fn category(&self) -> Category {
        Category::MacosSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let mut entries = Vec::new();

        let paths = [(
            home.join("Library/Caches/com.apple.FinalCut"),
            "Final Cut Pro cache",
        )];

        for (path, desc) in &paths {
            if path.exists() {
                let size = walker::dir_size(path);
                if size > 0 {
                    entries.push(ScannedEntry::new(
                        path.clone(),
                        size,
                        Category::MacosSpecific,
                        SafetyLevel::Caution,
                        desc.to_string(),
                    ));
                }
            }
        }

        entries
    }
}

// ---------------------------------------------------------------------------
// Printer drivers for printers no longer configured
// ---------------------------------------------------------------------------

pub struct PrinterDriversRule;

impl CleanupRule for PrinterDriversRule {
    fn name(&self) -> &'static str {
        "Printer drivers"
    }

    fn category(&self) -> Category {
        Category::SystemJunk
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let printers_dir = PathBuf::from("/Library/Printers");

        if !printers_dir.exists() {
            return Vec::new();
        }

        ScannedEntry::measured(
            printers_dir,
            Category::SystemJunk,
            SafetyLevel::Caution,
            "Printer drivers (/Library/Printers)",
        )
        .into_iter()
        .collect()
    }
}

// Note: Diagnostic reports are already covered by logs.rs (LogFilesRule + SystemLogsRule)
// which scan ~/Library/Logs and /Library/Logs as parent directories. No separate rule needed.

// ---------------------------------------------------------------------------
// Xcode additional caches not covered by existing rules
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// iMovie / Apple video editing render caches
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// pub fn rules()
// ---------------------------------------------------------------------------

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![
        // iMessage
        // System
        Box::new(PrinterDriversRule),
        // macOS-specific
        Box::new(OrphanedContainersRule),
        Box::new(SandboxCachesRule),
        Box::new(DynamicWallpaperRule),
        Box::new(FinalCutProRule),
        // Gaming
        // Dev caches
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_extension_of_an_installed_app_is_not_orphaned() {
        let installed = std::iter::once("com.acme.notes".to_owned()).collect();
        assert!(belongs_to_installed("com.acme.notes", &installed));
        assert!(belongs_to_installed(
            "com.acme.notes.share-extension",
            &installed
        ));
        assert!(!belongs_to_installed("com.acme.notes2", &installed));
        assert!(!belongs_to_installed("com.acme", &installed));
    }
}
