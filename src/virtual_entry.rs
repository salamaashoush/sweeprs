//! Entries whose path is a command to run, not a file to delete.
//!
//! Docker images, Homebrew downloads and simulator runtimes are owned by a
//! daemon or a package manager: removing their backing directories leaves the
//! owner's registry pointing at things that no longer exist. Those entries
//! carry a `<prefix>:<argument>` marker instead of a real path, and cleaning
//! them means invoking the owning tool.
//!
//! Every consumer that deletes, archives or reveals an entry must route through
//! this module. A dispatch site that only knows some of the prefixes treats the
//! rest as relative paths, which silently does nothing.

use std::io;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::rules::{agent_sessions, brew, docker, empty_dirs, git_data, ide};
use crate::util;

const PREFIXES: &[&str] = &[
    "git-gc:",
    "docker:",
    "brew:",
    "journal:",
    "pacman:",
    "apt:",
    "dnf:",
    "simctl-runtime:",
    "simctl-device:",
    "empty-dirs:",
    "editor-history:",
    "agent-worktree:",
    "held-space:",
    "recycle-bin:",
    crate::rules::temp::SWEEP_PREFIX,
    "ds-store:",
    "tm-snapshots:",
    "nix:",
    crate::rules::llm::PREFIX,
];

pub fn is_virtual(path: &Path) -> bool {
    let path_str = path.display().to_string();
    PREFIXES.iter().any(|p| path_str.starts_with(p))
}

/// The path a command entry acts on, as in `git-gc:/work/app/.git`.
pub fn target(path: &Path) -> Option<PathBuf> {
    let text = path.to_string_lossy();
    PREFIXES
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix))
        .map(PathBuf::from)
        .filter(|target| target.is_absolute())
}

/// How an entry should be shown to the user.
///
/// A virtual entry's raw marker is an argument list, not a location -- the
/// unavailable-device sweep carries every UDID it will delete -- so show the
/// command it stands for instead.
pub fn display(path: &Path) -> String {
    if is_virtual(path) {
        label(&path.display().to_string())
    } else {
        util::tilde_path(path)
    }
}

/// The command the entry stands for, shown while it runs.
pub fn label(path_str: &str) -> String {
    if let Some(repo) = path_str.strip_prefix("git-gc:") {
        return format!("git gc {}", util::tilde_path(&PathBuf::from(repo)));
    }
    if let Some(kind) = path_str.strip_prefix("docker:") {
        return format!("docker prune {kind}");
    }
    if let Some(kind) = path_str.strip_prefix("brew:") {
        return format!("brew {kind}");
    }
    if let Some(id) = path_str.strip_prefix("simctl-runtime:") {
        return format!("xcrun simctl runtime delete {id}");
    }
    if let Some(udids) = path_str.strip_prefix("simctl-device:") {
        let count = udids.split(',').count();
        return if count == 1 {
            format!("xcrun simctl delete {udids}")
        } else {
            format!("xcrun simctl delete ({count} devices)")
        };
    }
    if let Some(worktree) = path_str.strip_prefix("agent-worktree:") {
        return format!(
            "git worktree remove {}",
            util::tilde_path(&PathBuf::from(worktree))
        );
    }
    if let Some(history) = path_str.strip_prefix("editor-history:") {
        return format!(
            "prune local file history in {}",
            util::tilde_path(&PathBuf::from(history))
        );
    }
    if let Some(root) = path_str.strip_prefix("empty-dirs:") {
        return format!(
            "remove empty directories in {}",
            util::tilde_path(&PathBuf::from(root))
        );
    }
    #[cfg(unix)]
    if let Some(label) = crate::rules::held_space::label(path_str) {
        return label;
    }
    #[cfg(windows)]
    if path_str.starts_with(crate::rules::windows::RECYCLE_BIN) {
        return "empty the Recycle Bin".to_owned();
    }
    if let Some(root) = path_str.strip_prefix(crate::rules::temp::SWEEP_PREFIX) {
        return format!("sweep small leftovers in {root}");
    }
    if path_str.starts_with("ds-store:") {
        return "remove .DS_Store files".to_owned();
    }
    if path_str.starts_with("tm-snapshots:") {
        return "tmutil deletelocalsnapshots".to_owned();
    }
    if let Some(model) = path_str.strip_prefix(crate::rules::llm::PREFIX) {
        return format!("ollama rm {model}");
    }
    if path_str.starts_with("nix:") {
        return "nix-collect-garbage".to_owned();
    }
    if path_str.starts_with("journal:") {
        return "journalctl --vacuum-size=100M".to_owned();
    }
    if path_str.starts_with("pacman:") {
        return "paccache -r -k 2".to_owned();
    }
    if path_str.starts_with("apt:") {
        return "apt clean".to_owned();
    }
    if path_str.starts_with("dnf:") {
        return "dnf clean all".to_owned();
    }
    path_str.to_owned()
}

/// Run the command an entry stands for.
///
/// The `Ok` payload is the number of bytes actually reclaimed, when the
/// underlying tool can be asked; `None` means only the scan-time estimate is
/// available.
pub fn clean(
    path_str: &str,
    config: &Config,
    open: Option<&crate::in_use::OpenFiles>,
) -> io::Result<Option<u64>> {
    if path_str.starts_with("docker:") {
        return docker::clean_docker_entry(path_str);
    }
    if path_str.starts_with("brew:") {
        return brew::clean_brew_entry(path_str);
    }
    if path_str.starts_with("simctl-runtime:") || path_str.starts_with("simctl-device:") {
        return crate::rules::simulator::clean_simulator_entry(path_str).map(|()| None);
    }
    if path_str.starts_with("git-gc:") {
        return git_data::clean_git_gc(path_str, config.git_gc_timeout());
    }
    if path_str.starts_with("empty-dirs:") {
        return empty_dirs::clean_empty_dirs(path_str);
    }
    if path_str.starts_with("editor-history:") {
        return ide::clean_editor_history(path_str, config);
    }
    if path_str.starts_with("agent-worktree:") {
        return agent_sessions::clean_agent_worktree(path_str);
    }
    if path_str.starts_with("ds-store:") || path_str.starts_with("tm-snapshots:") {
        return macos_clean(path_str);
    }
    if path_str.starts_with(crate::rules::llm::PREFIX) {
        return crate::rules::llm::clean_model(path_str).map(|()| None);
    }
    if path_str.starts_with("nix:") {
        return crate::rules::virtualization::clean_nix();
    }
    if path_str.starts_with(crate::rules::temp::SWEEP_PREFIX) {
        return crate::rules::temp::clean_sweep(path_str, config, open);
    }
    #[cfg(unix)]
    if path_str.starts_with(crate::rules::held_space::PREFIX) {
        return crate::rules::held_space::clean(path_str);
    }
    #[cfg(windows)]
    if path_str.starts_with(crate::rules::windows::RECYCLE_BIN) {
        return crate::rules::windows::empty_recycle_bin().map(|()| None);
    }
    if path_str.starts_with("journal:") {
        return linux_clean(LinuxCleanup::Journal).map(|()| None);
    }
    if path_str.starts_with("pacman:") {
        return linux_clean(LinuxCleanup::Pacman).map(|()| None);
    }
    if path_str.starts_with("apt:") {
        return linux_clean(LinuxCleanup::Apt).map(|()| None);
    }
    if path_str.starts_with("dnf:") {
        return linux_clean(LinuxCleanup::Dnf).map(|()| None);
    }

    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("not a virtual entry: {path_str}"),
    ))
}

#[cfg(target_os = "macos")]
fn macos_clean(path_str: &str) -> io::Result<Option<u64>> {
    if path_str.starts_with("ds-store:") {
        Ok(Some(crate::rules::ds_store::clean()))
    } else {
        crate::rules::macos::clean_snapshots(path_str).map(|()| None)
    }
}

#[cfg(not(target_os = "macos"))]
fn macos_clean(_path_str: &str) -> io::Result<Option<u64>> {
    Err(io::Error::other("not supported on this platform"))
}

#[derive(Clone, Copy)]
enum LinuxCleanup {
    Journal,
    Pacman,
    Apt,
    Dnf,
}

#[cfg(target_os = "linux")]
fn linux_clean(which: LinuxCleanup) -> io::Result<()> {
    match which {
        LinuxCleanup::Journal => crate::rules::linux::clean_journal(),
        LinuxCleanup::Pacman => crate::rules::linux::clean_pacman(),
        LinuxCleanup::Apt => crate::rules::linux::clean_apt(),
        LinuxCleanup::Dnf => crate::rules::linux::clean_dnf(),
    }
}

#[cfg(not(target_os = "linux"))]
fn linux_clean(_which: LinuxCleanup) -> io::Result<()> {
    Err(io::Error::other("not supported on this platform"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_every_prefix_it_can_clean() {
        for prefix in PREFIXES {
            let path = PathBuf::from(format!("{prefix}x"));
            assert!(is_virtual(&path), "{prefix} not recognised");
        }
    }

    #[test]
    fn real_paths_are_not_virtual() {
        assert!(!is_virtual(Path::new("/Users/me/.android/avd/Pixel_7.avd")));
        assert!(!is_virtual(Path::new("relative/cache")));
    }

    #[test]
    fn cleaning_a_real_path_is_rejected_rather_than_guessed() {
        assert!(clean("/Users/me/Library/Caches/foo", &Config::default(), None).is_err());
    }

    #[test]
    fn multi_device_delete_is_labelled_by_count() {
        assert_eq!(label("simctl-device:AAAA"), "xcrun simctl delete AAAA");
        assert_eq!(
            label("simctl-device:AAAA,BBBB,CCCC"),
            "xcrun simctl delete (3 devices)"
        );
    }
}
