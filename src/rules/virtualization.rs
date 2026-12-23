use std::path::{Path, PathBuf};
use std::time::Duration;

use rayon::prelude::*;

use crate::config::Config;
use crate::rules::CleanupRule;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};
use crate::scanner::project_index;
use crate::scanner::walker;

/// Scan for Vagrant, Multipass, Nix, asdf, and SDKMAN data.
pub struct VagrantBoxesRule;
pub struct MultipassRule;
pub struct NixStoreRule;
pub struct AsdfInstallsRule;
pub struct SdkmanRule;

impl CleanupRule for VagrantBoxesRule {
    fn name(&self) -> &'static str {
        "Vagrant boxes"
    }

    fn category(&self) -> Category {
        Category::Docker
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let boxes_dir = home.join(".vagrant.d/boxes");

        if !boxes_dir.exists() {
            return Vec::new();
        }

        let mut entries = Vec::new();

        if let Ok(read_dir) = std::fs::read_dir(&boxes_dir) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }

                let name = entry.file_name();
                let name_str = name.to_string_lossy().to_string();

                entries.extend(ScannedEntry::measured(
                    path,
                    Category::Docker,
                    SafetyLevel::Caution,
                    format!("Vagrant box: {name_str}"),
                ));
            }
        }

        entries
    }
}

impl CleanupRule for MultipassRule {
    fn name(&self) -> &'static str {
        "Multipass VMs"
    }

    fn category(&self) -> Category {
        Category::Docker
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let multipass_dir = home.join(".multipass");

        if !multipass_dir.exists() {
            return Vec::new();
        }

        ScannedEntry::measured(
            multipass_dir,
            Category::Docker,
            SafetyLevel::Danger,
            "Multipass VM data",
        )
        .into_iter()
        .collect()
    }
}

impl CleanupRule for NixStoreRule {
    fn name(&self) -> &'static str {
        "Nix store"
    }

    fn category(&self) -> Category {
        Category::PackageCache
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        if !Path::new("/nix/store").exists() {
            return Vec::new();
        }
        // The store itself is where every installed package lives. What can go
        // is what no profile or build reaches, and only nix knows that.
        let Some(output) = crate::util::run_with_timeout(
            &["nix-store", "--gc", "--print-dead"],
            Duration::from_secs(60),
        )
        .success() else {
            return Vec::new();
        };
        let dead: Vec<PathBuf> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|l| l.starts_with("/nix/store/"))
            .map(PathBuf::from)
            .collect();
        let size: u64 = dead.par_iter().map(|p| walker::dir_size(p)).sum();
        if size == 0 {
            return Vec::new();
        }

        vec![
            ScannedEntry::new(
                PathBuf::from("nix:gc"),
                size,
                Category::PackageCache,
                SafetyLevel::Caution,
                format!("{} unreferenced Nix store paths", dead.len()),
            )
            .with_count(dead.len()),
        ]
    }
}

/// Collect Nix garbage. Old generations are kept: they are the way back from a
/// bad upgrade.
pub fn clean_nix() -> std::io::Result<Option<u64>> {
    crate::util::run_checked(&["nix-collect-garbage"], Duration::from_hours(1)).map(|_| None)
}

/// Versions nothing selects, under a tool's directory of versions.
fn unused_versions(
    versions_dir: &Path,
    selected: &rustc_hash::FxHashSet<String>,
    label: &str,
) -> Vec<ScannedEntry> {
    let Ok(read_dir) = std::fs::read_dir(versions_dir) else {
        return Vec::new();
    };
    read_dir
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let version = e.file_name().to_string_lossy().into_owned();
            if selected.contains(&version) {
                return None;
            }
            let path = e.path();
            ScannedEntry::measured(
                path,
                Category::Toolchain,
                SafetyLevel::Caution,
                format!("{label} {version}"),
            )
        })
        .collect()
}

/// `tool -> versions` named by asdf's `.tool-versions` files.
fn asdf_pins(files: &[PathBuf]) -> rustc_hash::FxHashMap<String, rustc_hash::FxHashSet<String>> {
    let mut pins: rustc_hash::FxHashMap<String, rustc_hash::FxHashSet<String>> =
        rustc_hash::FxHashMap::default();
    for file in files {
        let Ok(text) = std::fs::read_to_string(file) else {
            continue;
        };
        for line in text.lines() {
            let mut words = line
                .split('#')
                .next()
                .unwrap_or_default()
                .split_whitespace();
            if let Some(tool) = words.next() {
                pins.entry(tool.to_owned())
                    .or_default()
                    .extend(words.map(str::to_owned));
            }
        }
    }
    pins
}

impl CleanupRule for AsdfInstallsRule {
    fn name(&self) -> &'static str {
        "asdf installs"
    }

    fn category(&self) -> Category {
        Category::Toolchain
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let installs_dir = home.join(".asdf/installs");

        if !installs_dir.exists() {
            return Vec::new();
        }

        let mut files = vec![home.join(".tool-versions")];
        files.extend(project_index::current().files_named(".tool-versions"));
        let pins = asdf_pins(&files);

        let Ok(tools) = std::fs::read_dir(&installs_dir) else {
            return Vec::new();
        };
        tools
            .flatten()
            .filter_map(|tool| {
                let name = tool.file_name().to_string_lossy().into_owned();
                // A tool no file mentions may be used through a variable or a
                // shim this cannot see, so nothing of it is called unused.
                let selected = pins.get(&name)?;
                Some(unused_versions(
                    &tool.path(),
                    selected,
                    &format!("asdf {name}"),
                ))
            })
            .flatten()
            .collect()
    }
}

impl CleanupRule for SdkmanRule {
    fn name(&self) -> &'static str {
        "SDKMAN candidates"
    }

    fn category(&self) -> Category {
        Category::Toolchain
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let candidates_dir = home.join(".sdkman/candidates");

        if !candidates_dir.exists() {
            return Vec::new();
        }

        let Ok(candidates) = std::fs::read_dir(&candidates_dir) else {
            return Vec::new();
        };
        candidates
            .flatten()
            .filter_map(|candidate| {
                let name = candidate.file_name().to_string_lossy().into_owned();
                // `current` links to the version in use. Without it there is no
                // telling which one that is.
                let current = std::fs::read_link(candidate.path().join("current")).ok()?;
                let mut selected = rustc_hash::FxHashSet::default();
                selected.insert(current.file_name()?.to_string_lossy().into_owned());
                for file in project_index::current().files_named(".sdkmanrc") {
                    let text = std::fs::read_to_string(file).unwrap_or_default();
                    selected.extend(text.lines().filter_map(|line| {
                        let (tool, version) = line.split_once('=')?;
                        (tool.trim() == name).then(|| version.trim().to_owned())
                    }));
                }
                Some(unused_versions(
                    &candidate.path(),
                    &selected,
                    &format!("SDKMAN {name}"),
                ))
            })
            .flatten()
            .collect()
    }
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![
        Box::new(VagrantBoxesRule),
        Box::new(MultipassRule),
        Box::new(NixStoreRule),
        Box::new(AsdfInstallsRule),
        Box::new(SdkmanRule),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_selected_version_is_never_offered() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for version in ["21.0.1-tem", "17.0.9-tem"] {
            let dir = tmp.path().join(version);
            std::fs::create_dir(&dir).expect("dir");
            std::fs::write(dir.join("java"), vec![1u8; 8192]).expect("file");
        }
        std::os::unix::fs::symlink("21.0.1-tem", tmp.path().join("current")).expect("link");
        let selected = std::iter::once("21.0.1-tem".to_owned()).collect();
        let entries = unused_versions(tmp.path(), &selected, "SDKMAN java");
        assert_eq!(entries.len(), 1);
        assert!(entries[0].path.ends_with("17.0.9-tem"));
    }

    #[test]
    fn tool_versions_files_list_several_versions_per_tool() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let file = tmp.path().join(".tool-versions");
        std::fs::write(&file, "nodejs 24.1.0 22.9.0 # both\n# python 3.9\n").expect("file");
        let pins = asdf_pins(&[file]);
        assert_eq!(pins["nodejs"].len(), 2);
        assert!(!pins.contains_key("python"));
    }
}
