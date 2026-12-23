//! Caches inside the data directories of Chromium browsers and Electron apps.
//!
//! Every program built on Chromium lays its profile out alike, whatever its
//! name, so this looks for that layout instead of keeping a list of programs.
//! Only directories Chromium fills again by itself are named here. `IndexedDB`,
//! `Local Storage`, `Session Storage` and `blob_storage` hold sign-ins, drafts
//! and offline data, and are nobody's cache.

use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::config::Config;
use crate::rules::CleanupRule;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};
use crate::scanner::walker;

const MIN_SIZE: u64 = 1_048_576;

/// Caches in a profile.
const PROFILE_CACHES: &[&str] = &[
    "Cache",
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "Service Worker/CacheStorage",
    "Service Worker/ScriptCache",
    "Application Cache",
];

/// Caches beside the profiles.
const SHARED_CACHES: &[&str] = &[
    "ShaderCache",
    "GrShaderCache",
    "GraphiteDawnCache",
    "GPUPersistentCache",
    "component_crx_cache",
    "extensions_crx_cache",
    "Crashpad/completed",
];

/// Models the browser downloads again when a feature asks for one.
const MODELS: &[&str] = &[
    "OptGuideOnDeviceModel",
    "OptGuideOnDeviceClassifierModel",
    "optimization_guide_model_store",
];

/// Chromium writes one of these into every user data directory or profile.
fn is_chromium_dir(dir: &Path) -> bool {
    ["Local State", "Preferences", "Code Cache", "GPUCache"]
        .iter()
        .any(|name| dir.join(name).exists())
}

/// User data directories up to three levels below `root`: `Slack`,
/// `Google/Chrome`, `Arc/User Data`.
fn data_dirs(root: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    for dir in walker::subdirs(root) {
        if is_chromium_dir(&dir) {
            found.push(dir);
        } else if depth > 1 {
            data_dirs(&dir, depth - 1, found);
        }
    }
}

/// The user data directory itself (Electron keeps one profile there), a
/// browser's profiles, and an app's named partitions.
fn profiles(data: &Path) -> Vec<PathBuf> {
    let mut profiles = vec![data.to_path_buf()];
    profiles.extend(walker::subdirs(data).into_iter().filter(|dir| {
        dir.file_name().is_some_and(|n| {
            let n = n.to_string_lossy();
            n == "Default" || n.starts_with("Profile ") || n == "Guest Profile"
        })
    }));
    profiles.extend(walker::subdirs(&data.join("Partitions")));
    profiles
}

fn caches_of(data: &Path) -> Vec<(PathBuf, SafetyLevel, &'static str)> {
    let mut caches = Vec::new();
    for profile in profiles(data) {
        caches.extend(
            PROFILE_CACHES
                .iter()
                .map(|name| (profile.join(name), SafetyLevel::Safe, *name)),
        );
    }
    caches.extend(
        SHARED_CACHES
            .iter()
            .map(|name| (data.join(name), SafetyLevel::Safe, *name)),
    );
    caches.extend(MODELS.iter().map(|name| {
        (
            data.join(name),
            SafetyLevel::Caution,
            "on-device model (downloaded again if used)",
        )
    }));
    caches.retain(|(path, ..)| path.symlink_metadata().is_ok_and(|m| m.is_dir()));
    caches
}

pub struct ChromiumCachesRule;

impl CleanupRule for ChromiumCachesRule {
    fn name(&self) -> &'static str {
        "Browser and Electron app caches"
    }

    fn category(&self) -> Category {
        Category::AppCache
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let mut roots = vec![
            home.join("Library/Application Support"),
            home.join(".config"),
        ];
        if cfg!(windows) {
            roots.extend(dirs::config_dir());
            roots.extend(dirs::data_local_dir());
        }
        let mut data = Vec::new();
        for root in roots {
            data_dirs(&root, 3, &mut data);
        }
        data.par_iter()
            .flat_map_iter(|dir| {
                let app = app_name(dir);
                caches_of(dir)
                    .into_iter()
                    .map(move |(path, safety, what)| (path, safety, format!("{app} {what}")))
            })
            .filter_map(|(path, safety, description)| {
                ScannedEntry::at_least(MIN_SIZE, path, Category::AppCache, safety, description)
            })
            .collect()
    }
}

fn app_name(data: &Path) -> String {
    let name = |p: &Path| {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    };
    match data.parent() {
        Some(parent) if name(data) == "User Data" => name(parent),
        _ => name(data),
    }
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![Box::new(ChromiumCachesRule)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_profile_of_every_app_is_found_and_no_user_data() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for dir in [
            "Acme/Browser/Profile 3/Code Cache",
            "Acme/Browser/Default/IndexedDB",
            "Acme/Browser/ShaderCache",
            "Chat/GPUCache",
            "Chat/Partitions/work/Cache",
            "Chat/Local Storage",
            "Notes/Cache",
        ] {
            std::fs::create_dir_all(tmp.path().join(dir)).expect("dir");
        }
        std::fs::write(tmp.path().join("Acme/Browser/Local State"), "{}").expect("state");

        let mut data = Vec::new();
        data_dirs(tmp.path(), 3, &mut data);
        let mut found: Vec<String> = data
            .iter()
            .flat_map(|d| caches_of(d))
            .map(|(p, ..)| {
                p.strip_prefix(tmp.path())
                    .expect("inside")
                    .display()
                    .to_string()
                    .replace('\\', "/")
            })
            .collect();
        found.sort();
        // `Notes` shows no sign of Chromium: its `Cache` may mean anything.
        assert_eq!(
            found,
            [
                "Acme/Browser/Profile 3/Code Cache",
                "Acme/Browser/ShaderCache",
                "Chat/GPUCache",
                "Chat/Partitions/work/Cache",
            ]
        );
    }
}
