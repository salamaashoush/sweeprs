use std::path::Path;

use crate::config::Config;
use crate::rules::CleanupRule;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};
use crate::scanner::walker;
use crate::sys::Kind;

/// Podman, Lima and Colima data. A VM disk or container store holds every
/// volume created in it, so only their download caches are less than Danger.
pub struct PodmanRule;
pub struct LimaRule;
pub struct ColimaRule;

impl CleanupRule for PodmanRule {
    fn name(&self) -> &'static str {
        "Podman data"
    }

    fn category(&self) -> Category {
        Category::Docker
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let mut entries = Vec::new();

        // Podman stores container data in ~/.local/share/containers
        let containers_dir = home.join(".local/share/containers");
        if containers_dir.exists() {
            entries.extend(ScannedEntry::measured(
                containers_dir,
                Category::Docker,
                SafetyLevel::Danger,
                "Podman container data",
            ));
        }

        // Podman cache
        let cache_dir = home.join(".cache/containers");
        if cache_dir.exists() {
            entries.extend(ScannedEntry::measured(
                cache_dir,
                Category::Docker,
                SafetyLevel::Safe,
                "Podman cache",
            ));
        }

        entries
    }
}

impl CleanupRule for LimaRule {
    fn name(&self) -> &'static str {
        "Lima VMs"
    }

    fn category(&self) -> Category {
        Category::Docker
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let lima_dir = home.join(".lima");

        if !lima_dir.exists() {
            return Vec::new();
        }

        let colima_migrated = home.join(".colima").exists();
        let mut entries = Vec::new();

        if let Ok(read_dir) = std::fs::read_dir(&lima_dir) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }

                let name = entry.file_name();
                let name_str = name.to_string_lossy().to_string();

                // Skip _config and _cache dirs
                if name_str.starts_with('_') {
                    continue;
                }

                // Detect orphaned Colima data left in the old ~/.lima/colima/ location.
                // Colima moved its diffdisk from ~/.lima/colima/diffdisk to
                // ~/.colima/_lima/colima/diffdisk. The old file was never removed,
                // commonly 50+ GB of wasted space.
                if name_str == "colima" && colima_migrated {
                    let diffdisk = path.join("diffdisk");
                    if diffdisk.exists() {
                        let dd_size = walker::file_size(&diffdisk);
                        if dd_size > 0 {
                            entries.push(ScannedEntry::new(diffdisk,
dd_size,
Category::Docker,
SafetyLevel::Danger,
"Orphaned Colima diffdisk (old location, Colima migrated to ~/.colima)",
));
                        }
                    }

                    // Report the rest of the old colima dir (basedisk, etc.)
                    // Use shallow size to avoid walking into huge dirs
                    let rest_size = shallow_dir_size(&path, &["diffdisk"]);
                    if rest_size > 0 {
                        entries.push(ScannedEntry::new(
                            path,
                            rest_size,
                            Category::Docker,
                            SafetyLevel::Danger,
                            "Orphaned Colima VM dir (old ~/.lima/colima location)",
                        ));
                    }
                    continue;
                }

                // For regular Lima VMs, just report diffdisk + basedisk sizes
                // (avoids expensive recursive walk of VM internals)
                let size = vm_instance_size(&path);
                if size > 0 {
                    entries.push(ScannedEntry::new(
                        path,
                        size,
                        Category::Docker,
                        SafetyLevel::Danger,
                        format!("Lima VM: {name_str}"),
                    ));
                }
            }
        }

        entries
    }
}

impl CleanupRule for ColimaRule {
    fn name(&self) -> &'static str {
        "Colima data"
    }

    fn category(&self) -> Category {
        Category::Docker
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let colima_dir = home.join(".colima");

        if !colima_dir.exists() {
            return Vec::new();
        }

        let mut entries = Vec::new();
        let lima_dir = colima_dir.join("_lima");

        if lima_dir.exists() {
            // Scan active VM instances: ~/.colima/_lima/<instance>/
            // These contain the VM config, disk, serial logs, etc.
            Self::scan_instances(&lima_dir, &mut entries);

            // Scan shared disks: ~/.colima/_lima/_disks/<instance>/
            // Colima stores per-instance datadisks here (often 60GB+ each).
            // Stale instances leave orphaned datadisks behind.
            Self::scan_disks(&lima_dir, &mut entries);
        }

        entries
    }
}

impl ColimaRule {
    /// Scan VM instance directories under `~/.colima/_lima/<instance>/`.
    /// Each instance contains: disk, serial*.log, cidata.iso, ga.sock, ha.sock, etc.
    fn scan_instances(lima_dir: &Path, entries: &mut Vec<ScannedEntry>) {
        let Ok(read_dir) = std::fs::read_dir(lima_dir) else {
            return;
        };
        for entry in read_dir.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy().to_string();

            // Skip internal Lima dirs (_config, _disks, _networks, etc.)
            // _disks is handled separately in scan_disks()
            if name_str.starts_with('_') {
                continue;
            }

            let size = vm_instance_size(&path);
            if size > 0 {
                entries.push(ScannedEntry::new(
                    path,
                    size,
                    Category::Docker,
                    SafetyLevel::Danger,
                    format!("Colima VM: {name_str}"),
                ));
            }
        }
    }

    /// Scan shared disk storage under `~/.colima/_lima/_disks/`.
    /// Layout: `_disks/<instance-name>/datadisk`
    ///
    /// Each instance gets a `datadisk` file here (typically 60GB virtual, 1-10GB actual).
    /// When Colima instances are deleted, these datadisks can be left behind as orphans.
    /// Detects orphaned disks by checking if the corresponding instance dir still exists.
    fn scan_disks(lima_dir: &Path, entries: &mut Vec<ScannedEntry>) {
        let disks_dir = lima_dir.join("_disks");
        let Ok(read_dir) = std::fs::read_dir(&disks_dir) else {
            return;
        };

        for entry in read_dir.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy().to_string();

            // Check if the corresponding instance still exists
            let instance_dir = lima_dir.join(&name_str);
            let is_orphaned = !instance_dir.exists();

            // Sum all disk image files in this instance's disk dir
            let size = shallow_dir_size(&path, &[]);
            if size == 0 {
                continue;
            }

            if is_orphaned {
                entries.push(ScannedEntry::new(
                    path,
                    size,
                    Category::Docker,
                    // `colima delete` keeps this on purpose: the next
                    // `colima start` picks its images and volumes up again.
                    SafetyLevel::Danger,
                    format!("Colima disk without a VM: {name_str} (its images and volumes)"),
                ));
            } else {
                entries.push(ScannedEntry::new(
                    path,
                    size,
                    Category::Docker,
                    SafetyLevel::Danger,
                    format!("Colima disk: {name_str}"),
                ));
            }
        }
    }
}

/// Disk use of the files directly in a directory, except those named. A VM's
/// weight is in its few disk images, not in a tree.
fn shallow_dir_size(dir: &Path, exclude: &[&str]) -> u64 {
    crate::sys::read_dir(dir)
        .unwrap_or_default()
        .iter()
        .filter(|e| e.stat.kind == Kind::File && !exclude.iter().any(|x| e.name == *x))
        .map(|e| e.stat.allocated)
        .sum()
}

/// Estimate VM instance size by summing known large files.
/// Covers both old Colima format (diffdisk/basedisk) and new format (disk/datadisk).
/// Much faster than walking the entire directory tree.
fn vm_instance_size(instance_dir: &Path) -> u64 {
    let known_files = [
        "diffdisk",
        "basedisk",
        "cidata.iso", // old Colima / Lima format
        "disk",
        "datadisk", // new Colima format
    ];
    let mut total = 0u64;
    for name in &known_files {
        let p = instance_dir.join(name);
        if p.exists() {
            total += walker::file_size(&p);
        }
    }
    // If none of the known files exist, fall back to shallow scan
    if total == 0 {
        total = shallow_dir_size(instance_dir, &[]);
    }
    total
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![
        Box::new(PodmanRule),
        Box::new(LimaRule),
        Box::new(ColimaRule),
    ]
}
