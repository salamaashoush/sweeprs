use std::path::PathBuf;

use crate::config::Config;
use crate::rules::CleanupRule;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};
use crate::scanner::walker;

// --- Simple cache_rule! rules for XDG and system caches ---

// --- systemd journal ---

pub struct SystemdJournalRule;

impl CleanupRule for SystemdJournalRule {
    fn name(&self) -> &'static str {
        "systemd journal logs"
    }

    fn category(&self) -> Category {
        Category::LinuxSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let journal_dir = PathBuf::from("/var/log/journal");

        if !journal_dir.exists() || !journal_dir.is_dir() {
            return Vec::new();
        }

        let size = if let Some(result) = crate::scanner::cli_cache::get("journalctl_disk_usage") {
            parse_journal_size(&result.stdout).unwrap_or_else(|| walker::dir_size(&journal_dir))
        } else {
            walker::dir_size(&journal_dir)
        };

        if size == 0 {
            return Vec::new();
        }

        // Use synthetic path so cleaner routes to journalctl --vacuum-size
        vec![ScannedEntry::new(
            PathBuf::from("journal:vacuum"),
            size,
            Category::LinuxSpecific,
            SafetyLevel::Caution,
            "systemd journal logs",
        )]
    }
}

/// Clean systemd journal via journalctl --vacuum-size.
pub fn clean_journal() -> std::io::Result<()> {
    sudo(&["journalctl", "--vacuum-size=100M"])
}

/// Parse "Archived and active journals take up 1.2G in the file system." from journalctl output.
fn parse_journal_size(output: &str) -> Option<u64> {
    // Look for pattern like "take up 1.2G" or "take up 512.0M"
    let take_up_idx = output.find("take up ")?;
    let after = &output[take_up_idx + 8..];
    let end = after.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let num_str = &after[..end];
    let num: f64 = num_str.parse().ok()?;

    let suffix = after[end..].trim_start().chars().next()?;
    let multiplier = match suffix {
        'B' => 1u64,
        'K' => 1024,
        'M' => 1024 * 1024,
        'G' => 1024 * 1024 * 1024,
        'T' => 1024 * 1024 * 1024 * 1024,
        _ => return None,
    };

    Some((num * multiplier as f64) as u64)
}

// --- Package manager caches ---

pub struct AptCacheRule;

impl CleanupRule for AptCacheRule {
    fn name(&self) -> &'static str {
        "APT package cache"
    }

    fn category(&self) -> Category {
        Category::LinuxSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let cache_dir = PathBuf::from("/var/cache/apt/archives");
        if !cache_dir.exists() || !cache_dir.is_dir() {
            return Vec::new();
        }
        let (size, count) = walker::dir_size_and_count(&cache_dir);
        if size == 0 {
            return Vec::new();
        }
        vec![
            ScannedEntry::new(
                PathBuf::from("apt:clean"),
                size,
                Category::LinuxSpecific,
                SafetyLevel::Safe,
                format!("APT package cache ({count} packages)"),
            )
            .with_count(count),
        ]
    }
}

/// Clean APT cache via `apt clean`.
pub fn clean_apt() -> std::io::Result<()> {
    sudo(&["apt-get", "clean"])
}

pub struct DnfCacheRule;

impl CleanupRule for DnfCacheRule {
    fn name(&self) -> &'static str {
        "DNF package cache"
    }

    fn category(&self) -> Category {
        Category::LinuxSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let cache_dir = PathBuf::from("/var/cache/dnf");
        if !cache_dir.exists() || !cache_dir.is_dir() {
            return Vec::new();
        }
        let (size, count) = walker::dir_size_and_count(&cache_dir);
        if size == 0 {
            return Vec::new();
        }
        vec![
            ScannedEntry::new(
                PathBuf::from("dnf:clean"),
                size,
                Category::LinuxSpecific,
                SafetyLevel::Safe,
                format!("DNF package cache ({count} packages)"),
            )
            .with_count(count),
        ]
    }
}

/// Clean DNF cache via `dnf clean all`.
pub fn clean_dnf() -> std::io::Result<()> {
    sudo(&["dnf", "clean", "all"])
}

pub struct PacmanCacheRule;

impl CleanupRule for PacmanCacheRule {
    fn name(&self) -> &'static str {
        "Pacman package cache"
    }

    fn category(&self) -> Category {
        Category::LinuxSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let cache_dir = PathBuf::from("/var/cache/pacman/pkg");

        if !cache_dir.exists() || !cache_dir.is_dir() {
            return Vec::new();
        }

        let (size, count) = walker::dir_size_and_count(&cache_dir);
        if size == 0 {
            return Vec::new();
        }

        // Use synthetic path so cleaner routes to paccache
        vec![
            ScannedEntry::new(
                PathBuf::from("pacman:clean"),
                size,
                Category::LinuxSpecific,
                SafetyLevel::Safe,
                format!("Pacman package cache ({count} packages)"),
            )
            .with_count(count),
        ]
    }
}

/// Clean pacman cache via paccache (keeps last 2 versions).
pub fn clean_pacman() -> std::io::Result<()> {
    // `paccache` is in pacman-contrib. Without it, `-Sc` drops the packages of
    // programs no longer installed.
    sudo(&["paccache", "-r", "-k", "2"]).or_else(|_| sudo(&["pacman", "-Sc", "--noconfirm"]))
}

/// Run a command as root, without asking for a password.
///
/// The question would come up under a progress display, or with nobody there
/// to answer it, and the clean would wait forever.
fn sudo(args: &[&str]) -> std::io::Result<()> {
    let command: Vec<&str> = if crate::sys::is_superuser() {
        args.to_vec()
    } else {
        ["sudo", "-n"].iter().chain(args).copied().collect()
    };
    crate::util::run_checked(&command, std::time::Duration::from_mins(10))
        .map(|_| ())
        .map_err(|e| {
            if e.to_string().contains("password is required") {
                std::io::Error::other(format!(
                    "needs root: run `sudo -v` first, or `sudo {}`",
                    args.join(" ")
                ))
            } else {
                e
            }
        })
}

pub struct ZyppCacheRule;

impl CleanupRule for ZyppCacheRule {
    fn name(&self) -> &'static str {
        "Zypper package cache"
    }

    fn category(&self) -> Category {
        Category::LinuxSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let cache_dir = PathBuf::from("/var/cache/zypp");
        scan_system_dir(
            &cache_dir,
            "Zypper package cache",
            Category::LinuxSpecific,
            SafetyLevel::Safe,
        )
    }
}

// --- Snap ---

pub struct SnapCacheRule;

impl CleanupRule for SnapCacheRule {
    fn name(&self) -> &'static str {
        "Snap cache and old revisions"
    }

    fn category(&self) -> Category {
        Category::LinuxSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let mut entries = Vec::new();

        // Snap download cache
        let snap_cache = PathBuf::from("/var/lib/snapd/cache");
        if snap_cache.exists() && std::fs::read_dir(&snap_cache).is_ok() {
            entries.extend(ScannedEntry::measured(
                snap_cache,
                Category::LinuxSpecific,
                SafetyLevel::Safe,
                "Snap download cache",
            ));
        }

        // Disabled snap revisions in /snap/*/
        // Each snap keeps old revisions that are disabled but still take space.
        let snap_dir = PathBuf::from("/snap");
        if snap_dir.exists()
            && let Ok(snaps) = std::fs::read_dir(&snap_dir)
        {
            for snap_entry in snaps.flatten() {
                let snap_path = snap_entry.path();
                if !snap_path.is_dir() {
                    continue;
                }
                let snap_name = snap_entry.file_name().to_string_lossy().to_string();
                if snap_name == "bin" || snap_name.starts_with('.') {
                    continue;
                }

                // Find the "current" symlink target revision number
                let current_link = snap_path.join("current");
                let current_rev = current_link
                    .read_link()
                    .ok()
                    .and_then(|t| t.file_name().map(|f| f.to_string_lossy().to_string()));

                if let Ok(revisions) = std::fs::read_dir(&snap_path) {
                    for rev_entry in revisions.flatten() {
                        let rev_name = rev_entry.file_name().to_string_lossy().to_string();
                        // Skip non-numeric dirs (like "current" symlink)
                        if !rev_name.chars().all(|c| c.is_ascii_digit()) {
                            continue;
                        }
                        // Skip the current active revision
                        if current_rev.as_deref() == Some(&rev_name) {
                            continue;
                        }

                        let rev_path = rev_entry.path();
                        entries.extend(ScannedEntry::measured(
                            rev_path,
                            Category::LinuxSpecific,
                            SafetyLevel::Caution,
                            format!("Snap old revision: {snap_name} rev {rev_name}"),
                        ));
                    }
                }
            }
        }

        entries
    }
}

// --- Flatpak ---

pub struct FlatpakCacheRule;

impl CleanupRule for FlatpakCacheRule {
    fn name(&self) -> &'static str {
        "Flatpak app caches"
    }

    fn category(&self) -> Category {
        Category::LinuxSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let flatpak_apps = home.join(".var/app");

        if !flatpak_apps.exists() {
            return Vec::new();
        }

        let mut entries = Vec::new();

        if let Ok(apps) = std::fs::read_dir(&flatpak_apps) {
            for app_entry in apps.flatten() {
                let cache_dir = app_entry.path().join("cache");
                if !cache_dir.exists() || !cache_dir.is_dir() {
                    continue;
                }

                let size = walker::dir_size(&cache_dir);
                if size > 0 {
                    let app_name = app_entry.file_name().to_string_lossy().to_string();
                    entries.push(ScannedEntry::new(
                        cache_dir,
                        size,
                        Category::LinuxSpecific,
                        SafetyLevel::Safe,
                        format!("Flatpak cache: {app_name}"),
                    ));
                }
            }
        }

        entries
    }
}

// --- Old kernels ---

pub struct OldKernelsRule;

impl CleanupRule for OldKernelsRule {
    fn name(&self) -> &'static str {
        "Old kernel modules"
    }

    fn category(&self) -> Category {
        Category::LinuxSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let modules_dir = PathBuf::from("/usr/lib/modules");
        if !modules_dir.exists() {
            return Vec::new();
        }

        // Get the running kernel version from CLI cache or fallback
        let running_kernel = crate::scanner::cli_cache::get("uname_r")
            .map_or_else(String::new, |r| r.stdout.trim().to_owned());

        if running_kernel.is_empty() {
            return Vec::new(); // Can't determine running kernel, skip to be safe
        }

        let mut entries = Vec::new();

        if let Ok(read_dir) = std::fs::read_dir(&modules_dir) {
            for entry in read_dir.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                let path = entry.path();

                if !path.is_dir() || name == running_kernel {
                    continue;
                }

                entries.extend(ScannedEntry::measured(
                    path,
                    Category::LinuxSpecific,
                    SafetyLevel::Danger,
                    format!("Old kernel modules: {name}"),
                ));
            }
        }

        // Also check /boot for old vmlinuz/initramfs files
        let boot_dir = PathBuf::from("/boot");
        if boot_dir.exists()
            && let Ok(read_dir) = std::fs::read_dir(&boot_dir)
        {
            for entry in read_dir.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                let path = entry.path();

                if !path.is_file() {
                    continue;
                }

                // Match vmlinuz-*, initramfs-*, initrd.img-*, System.map-*, config-*
                let is_kernel_file = name.starts_with("vmlinuz-")
                    || name.starts_with("initramfs-")
                    || name.starts_with("initrd.img-")
                    || name.starts_with("System.map-")
                    || name.starts_with("config-");

                if !is_kernel_file {
                    continue;
                }

                // Check if this file belongs to the running kernel
                if name.contains(&running_kernel) {
                    continue;
                }

                if let Ok(meta) = path.metadata() {
                    let size = meta.len();
                    if size > 0 {
                        entries.push(ScannedEntry::new(
                            path,
                            size,
                            Category::LinuxSpecific,
                            SafetyLevel::Danger,
                            format!("Old kernel file: {name}"),
                        ));
                    }
                }
            }
        }

        entries
    }
}

// --- Coredumpctl ---

pub struct SystemdCoredumpRule;

impl CleanupRule for SystemdCoredumpRule {
    fn name(&self) -> &'static str {
        "systemd coredumps"
    }

    fn category(&self) -> Category {
        Category::LinuxSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let coredump_dir = PathBuf::from("/var/lib/systemd/coredump");

        if !coredump_dir.exists() || std::fs::read_dir(&coredump_dir).is_err() {
            return Vec::new();
        }

        let (size, count) = walker::dir_size_and_count(&coredump_dir);
        if size == 0 {
            return Vec::new();
        }

        vec![
            ScannedEntry::new(
                coredump_dir,
                size,
                Category::LinuxSpecific,
                SafetyLevel::Safe,
                format!("systemd coredumps ({count} files)"),
            )
            .with_count(count),
        ]
    }
}

// --- Helper ---

fn scan_system_dir(
    dir: &PathBuf,
    description: &str,
    category: Category,
    safety: SafetyLevel,
) -> Vec<ScannedEntry> {
    if !dir.exists() || !dir.is_dir() {
        return Vec::new();
    }

    // Check if we can actually read the directory
    if std::fs::read_dir(dir).is_err() {
        return Vec::new();
    }

    let (size, count) = walker::dir_size_and_count(dir);
    if size == 0 {
        return Vec::new();
    }

    vec![
        ScannedEntry::new(
            dir.clone(),
            size,
            category,
            safety,
            format!("{description} ({count} items)"),
        )
        .with_count(count),
    ]
}

// --- Steam on Linux ---

pub struct SteamCompatDataRule;

impl CleanupRule for SteamCompatDataRule {
    fn name(&self) -> &'static str {
        "Steam Proton compatdata"
    }

    fn category(&self) -> Category {
        Category::LinuxSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let compat_dir = home.join(".local/share/Steam/steamapps/compatdata");

        if !compat_dir.exists() {
            return Vec::new();
        }

        let mut entries = Vec::new();

        if let Ok(read_dir) = std::fs::read_dir(&compat_dir) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }

                let name = entry.file_name().to_string_lossy().to_string();
                let size = walker::dir_size(&path);
                if size > 50_000_000 {
                    // Only report prefixes > 50 MiB
                    entries.push(ScannedEntry::new(
                        path,
                        size,
                        Category::LinuxSpecific,
                        SafetyLevel::Danger,
                        format!("Proton prefix: app {name}"),
                    ));
                }
            }
        }

        entries
    }
}

// --- AUR helper caches ---

// --- Playwright/Electron cached browsers ---

// --- GPU shader caches ---

// --- Wine ---
// A prefix is a whole Windows disk: installed programs, their settings, and
// the saves of games that do not sync them.

pub struct WinePrefixRule;

impl CleanupRule for WinePrefixRule {
    fn name(&self) -> &'static str {
        "Wine prefixes"
    }

    fn category(&self) -> Category {
        Category::LinuxSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let mut entries = Vec::new();

        // Default wine prefix
        let wine_dir = home.join(".wine");
        if wine_dir.exists() {
            entries.extend(ScannedEntry::measured(
                wine_dir,
                Category::LinuxSpecific,
                SafetyLevel::Danger,
                "Wine default prefix",
            ));
        }

        // Bottles (Flatpak wine manager)
        let bottles_dir = home.join(".local/share/bottles");
        if bottles_dir.exists() {
            let size = walker::dir_size(&bottles_dir);
            if size > 0 {
                let (_, count) = walker::dir_size_and_count(&bottles_dir);
                entries.push(
                    ScannedEntry::new(
                        bottles_dir,
                        size,
                        Category::LinuxSpecific,
                        SafetyLevel::Danger,
                        format!("Bottles wine prefixes ({count} items)"),
                    )
                    .with_count(count),
                );
            }
        }

        // Lutris
        let lutris_dir = home.join(".local/share/lutris");
        if lutris_dir.exists() {
            entries.extend(ScannedEntry::measured(
                lutris_dir,
                Category::LinuxSpecific,
                SafetyLevel::Danger,
                "Lutris gaming data",
            ));
        }

        entries
    }
}

// --- Registration ---

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![
        Box::new(SystemdJournalRule),
        Box::new(AptCacheRule),
        Box::new(DnfCacheRule),
        Box::new(PacmanCacheRule),
        Box::new(ZyppCacheRule),
        Box::new(SnapCacheRule),
        Box::new(FlatpakCacheRule),
        Box::new(OldKernelsRule),
        Box::new(SystemdCoredumpRule),
        Box::new(SteamCompatDataRule),
        Box::new(WinePrefixRule),
    ]
}
