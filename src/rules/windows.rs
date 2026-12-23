//! What only Windows accumulates.

use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::rules::CleanupRule;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};
use crate::scanner::walker;

pub const RECYCLE_BIN: &str = "recycle-bin:";

/// The Recycle Bin of every drive.
///
/// Its files are renamed and indexed, so it is emptied by the shell, which
/// keeps the index right, and not by deleting what is in it.
struct RecycleBinRule;

impl CleanupRule for RecycleBinRule {
    fn name(&self) -> &'static str {
        "Recycle Bin"
    }

    fn category(&self) -> Category {
        Category::Trash
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let size: u64 = sysinfo::Disks::new_with_refreshed_list()
            .iter()
            .flat_map(|disk| walker::subdirs(&disk.mount_point().join("$Recycle.Bin")))
            .map(|bin| walker::dir_size(&bin))
            .sum();
        if size == 0 {
            return Vec::new();
        }
        vec![ScannedEntry::new(
            PathBuf::from(format!("{RECYCLE_BIN}all")),
            size,
            Category::Trash,
            SafetyLevel::Danger,
            "Recycle Bin",
        )]
    }
}

pub fn empty_recycle_bin() -> std::io::Result<()> {
    crate::util::run_checked(
        &[
            "powershell",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Clear-RecycleBin -Force",
        ],
        std::time::Duration::from_mins(10),
    )
    .map(|_| ())
}

/// Disk images of WSL distributions and of Docker Desktop. Each is a whole
/// Linux installation with everything made in it.
struct WslDisksRule;

impl CleanupRule for WslDisksRule {
    fn name(&self) -> &'static str {
        "WSL disks"
    }

    fn category(&self) -> Category {
        Category::Docker
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let Some(local) = dirs::data_local_dir() else {
            return Vec::new();
        };
        let mut dirs: Vec<PathBuf> = walker::subdirs(&local.join("Packages"))
            .into_iter()
            .map(|package| package.join("LocalState"))
            .collect();
        dirs.extend(walker::subdirs(&local.join("wsl")));
        dirs.extend(walker::subdirs(&local.join(r"Docker\wsl")));
        dirs.iter()
            .flat_map(|dir| std::fs::read_dir(dir).into_iter().flatten().flatten())
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|e| e == "vhdx"))
            .filter_map(|path| {
                let owner = path.parent()?.display().to_string();
                ScannedEntry::measured(
                    path,
                    Category::Docker,
                    SafetyLevel::Danger,
                    format!("WSL disk in {owner} (a whole Linux installation)"),
                )
            })
            .collect()
    }
}

/// Update packages Windows has already installed.
struct WindowsUpdateRule;

impl CleanupRule for WindowsUpdateRule {
    fn name(&self) -> &'static str {
        "Windows Update downloads"
    }

    fn category(&self) -> Category {
        Category::SystemJunk
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let Some(root) = std::env::var_os("SystemRoot") else {
            return Vec::new();
        };
        walker::subdirs(&Path::new(&root).join(r"SoftwareDistribution\Download"))
            .into_iter()
            .filter_map(|path| {
                ScannedEntry::measured(
                    path,
                    Category::SystemJunk,
                    SafetyLevel::Caution,
                    "Windows Update download",
                )
            })
            .collect()
    }
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![
        Box::new(RecycleBinRule),
        Box::new(WslDisksRule),
        Box::new(WindowsUpdateRule),
    ]
}
