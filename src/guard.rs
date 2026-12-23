//! The last check before anything is removed from disk.
//!
//! Rules decide what is reclaimable; this decides what may never be removed,
//! whatever a rule says. A rule once handed the cleaner `/private/tmp` itself,
//! and nothing between the rule and `remove_dir_all` noticed.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::sys::{self, Kind};

const SYSTEM_ROOTS: &[&str] = &[
    "/Applications",
    "/Library",
    "/Library/Logs",
    "/System",
    "/Users",
    "/Volumes",
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/home",
    "/lib",
    "/lib64",
    "/media",
    "/mnt",
    "/nix",
    "/opt",
    "/private",
    "/private/etc",
    "/private/tmp",
    "/private/var",
    "/private/var/folders",
    "/private/var/log",
    "/private/var/tmp",
    "/proc",
    "/root",
    "/run",
    "/sbin",
    "/srv",
    "/sys",
    "/tmp",
    "/usr",
    "/usr/local",
    "/var",
    "/var/cache",
    "/var/folders",
    "/var/lib",
    "/var/log",
    "/var/tmp",
];

const HOME_ROOTS: &[&str] = &[
    ".Trash",
    ".cache",
    ".config",
    ".gnupg",
    ".local",
    ".local/share",
    ".local/share/Trash",
    ".local/state",
    ".ssh",
    "Applications",
    "Desktop",
    "Documents",
    "Downloads",
    "AppData",
    "AppData/Local",
    "AppData/Local/Packages",
    "AppData/Local/Programs",
    "AppData/Local/Temp",
    "AppData/LocalLow",
    "AppData/Roaming",
    "Library",
    "Library/Application Support",
    "Library/Caches",
    "Library/Containers",
    "Library/Group Containers",
    "Library/Logs",
    "Library/Mobile Documents",
    "Library/Preferences",
    "Movies",
    "OneDrive",
    "Videos",
    "Music",
    "Pictures",
    "Public",
];

const ENV_ROOTS: &[&str] = &[
    "TMPDIR",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "XDG_STATE_HOME",
];

/// Windows spells its own places through these variables.
const SYSTEM_ENV_ROOTS: &[&str] = &[
    "SystemRoot",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramData",
    "PUBLIC",
    "APPDATA",
    "LOCALAPPDATA",
    "TEMP",
    "TMP",
];

/// How paths are compared: macOS and Windows treat `Library` and `library` as
/// one directory.
fn spelled(path: &Path) -> PathBuf {
    if cfg!(any(windows, target_os = "macos")) {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    } else {
        path.to_path_buf()
    }
}

fn protected_roots(home: Option<&Path>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if cfg!(unix) {
        roots.extend(SYSTEM_ROOTS.iter().map(PathBuf::from));
    }
    if let Some(home) = home {
        roots.push(home.to_path_buf());
        roots.extend(HOME_ROOTS.iter().map(|rel| home.join(rel)));
    }
    roots.extend(
        ENV_ROOTS
            .iter()
            .chain(if cfg!(windows) { SYSTEM_ENV_ROOTS } else { &[] })
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute()),
    );
    roots.extend(
        [
            dirs::cache_dir(),
            dirs::config_dir(),
            dirs::config_local_dir(),
            dirs::data_dir(),
            dirs::data_local_dir(),
        ]
        .into_iter()
        .flatten(),
    );
    let resolved: Vec<PathBuf> = roots
        .iter()
        .filter_map(|r| sys::canonicalize(r).ok())
        .collect();
    roots.extend(resolved);
    roots.iter().map(|r| spelled(r)).collect()
}

/// The protected directories, worked out once: a scan asks about thousands of
/// paths, and neither the environment nor the system's layout changes under it.
fn known_roots() -> &'static [PathBuf] {
    static ROOTS: LazyLock<Vec<PathBuf>> =
        LazyLock::new(|| protected_roots(dirs::home_dir().as_deref()));
    &ROOTS
}

/// Where removing `path` actually lands: its parent resolved, its own name kept.
///
/// Removing a symlink removes the link, not its target, so only the parent is
/// resolved. `/tmp/x` on macOS is `/private/tmp/x`.
fn real_location(path: &Path) -> Option<PathBuf> {
    let parent = sys::canonicalize(path.parent()?).ok()?;
    Some(parent.join(path.file_name()?))
}

/// A per-user temp, cache or state root under `/var/folders/<xx>/<id>/`.
fn is_var_folders_root(path: &Path) -> bool {
    ["/private/var/folders", "/var/folders"]
        .iter()
        .filter_map(|base| path.strip_prefix(base).ok())
        .any(|rest| rest.components().count() <= 3)
}

fn is_home_dir(path: &Path) -> bool {
    path.parent().is_some_and(|p| {
        p == Path::new("/users")
            || p == Path::new("/Users")
            || p == Path::new("/home")
            || (cfg!(windows)
                && p.file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("users"))
                && p.parent().is_some_and(|root| root.parent().is_none()))
    })
}

/// Whether another volume is mounted at `path`, which then has a different
/// device than the directory it is in.
fn is_mount_point(path: &Path) -> bool {
    let device = |p: &Path| sys::stat(p).ok().map(|s| (s.kind, s.device));
    let parent = path.parent().and_then(|p| sys::canonicalize(p).ok());
    match (device(path), parent.as_deref().and_then(device)) {
        (Some((Kind::Dir, own)), Some((_, around))) => own != around,
        _ => false,
    }
}

/// A volume mounted somewhere inside `path`. Deleting through it would empty
/// the other disk.
fn mount_below(path: &Path) -> Option<PathBuf> {
    static MOUNTS: Mutex<Option<(Instant, Vec<PathBuf>)>> = Mutex::new(None);
    let mut known = MOUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    if known
        .as_ref()
        .is_none_or(|(read, _)| read.elapsed() > Duration::from_secs(10))
    {
        *known = Some((Instant::now(), read_mounts()));
    }
    let (_, mounts) = known.as_ref()?;
    mounts.iter().find(|m| m.starts_with(path)).cloned()
}

/// `mount` prints `<device> on <path> (<options>)` on macOS and
/// `<device> on <path> type <fs> (<options>)` on Linux. On Windows a mounted
/// folder is a link, which is never followed.
fn read_mounts() -> Vec<PathBuf> {
    if cfg!(windows) {
        return Vec::new();
    }
    crate::util::run_with_timeout(&["mount"], Duration::from_secs(10))
        .success()
        .map_or_else(Vec::new, |output| {
            parse_mounts(&String::from_utf8_lossy(&output.stdout))
        })
}

fn parse_mounts(output: &str) -> Vec<PathBuf> {
    output
        .lines()
        .filter_map(|line| {
            let (_, rest) = line.split_once(" on ")?;
            let end = rest.rfind(" type ").or_else(|| rest.rfind(" ("))?;
            Some(PathBuf::from(&rest[..end]))
        })
        .collect()
}

fn refusal(path: &Path, reason: &str) -> io::Error {
    io::Error::other(format!("refusing to delete {}: {reason}", path.display()))
}

/// Refuse to remove `path` if it is, or contains, something no rule may delete.
pub fn check(path: &Path) -> io::Result<()> {
    check_against(path, known_roots())
}

fn check_against(path: &Path, roots: &[PathBuf]) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(refusal(path, "not an absolute path"));
    }
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(refusal(path, "contains `..`"));
    }
    if path.parent().is_none() {
        return Err(refusal(path, "the root of a disk"));
    }
    let candidates: Vec<PathBuf> = std::iter::once(path.to_path_buf())
        .chain(real_location(path))
        .collect();
    for candidate in &candidates {
        let named = spelled(candidate);
        if let Some(root) = roots.iter().find(|root| root.starts_with(&named)) {
            return Err(if *root == named {
                refusal(path, "a protected directory")
            } else {
                refusal(path, &format!("contains the protected {}", root.display()))
            });
        }
        if is_var_folders_root(candidate) {
            return Err(refusal(path, "a per-user temp or cache root"));
        }
        if is_home_dir(candidate) {
            return Err(refusal(path, "a home directory"));
        }
    }
    if is_mount_point(path) {
        return Err(refusal(path, "a mount point"));
    }
    if let Some(mount) = candidates.iter().find_map(|p| mount_below(p)) {
        return Err(refusal(
            path,
            &format!("another volume is mounted at {}", mount.display()),
        ));
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn check_with_home(path: &Path, home: &Path) -> io::Result<()> {
        check_against(path, &protected_roots(Some(home)))
    }

    fn refused(path: &str, home: &Path) -> bool {
        check_with_home(Path::new(path), home).is_err()
    }

    #[test]
    fn system_and_temp_roots_are_refused() {
        let home = Path::new("/Users/sashoush");
        for path in [
            "/",
            "/tmp",
            "/private/tmp",
            "/var/tmp",
            "/var/log",
            "/usr",
            "/private/var/folders/0c/mg2sx8hd5x17_yctc6cc3v440000gn/T",
            "/var/folders/0c/mg2sx8hd5x17_yctc6cc3v440000gn",
            "/private/var/folders/0c",
        ] {
            assert!(refused(path, home), "{path} should be refused");
        }
    }

    #[test]
    fn home_and_its_standard_folders_are_refused() {
        let home = Path::new("/Users/sashoush");
        for path in [
            "/Users/sashoush",
            "/Users/someone-else",
            "/home/sashoush",
            "/Users/sashoush/Library",
            "/Users/sashoush/Library/Caches",
            "/Users/sashoush/Downloads",
            "/Users/sashoush/.Trash",
            "/Users/sashoush/.cache",
            "/Users/sashoush/.local/share",
        ] {
            assert!(refused(path, home), "{path} should be refused");
        }
    }

    #[test]
    fn what_rules_actually_offer_is_allowed() {
        let home = Path::new("/Users/sashoush");
        for path in [
            "/Users/sashoush/Library/Caches/Google/Chrome",
            "/Users/sashoush/.cache/mise",
            "/Users/sashoush/.local/share/mise/installs/node/24.22.2",
            "/Users/sashoush/Downloads/installer.dmg",
            "/Users/sashoush/.Trash/old.zip",
            "/private/var/folders/0c/mg2sx8hd5x17_yctc6cc3v440000gn/T/leftover",
            "/private/tmp/build-output",
        ] {
            assert!(!refused(path, home), "{path} should be allowed");
        }
    }

    #[test]
    fn mounts_are_read_on_both_systems() {
        let out = "/dev/disk3s5 on /System/Volumes/Data (apfs, local)\n/dev/disk9 on /private/tmp/my image (hfs)\n/dev/sda1 on /mnt/data type ext4 (rw)\n";
        assert_eq!(
            parse_mounts(out),
            [
                PathBuf::from("/System/Volumes/Data"),
                PathBuf::from("/private/tmp/my image"),
                PathBuf::from("/mnt/data"),
            ]
        );
    }

    #[test]
    fn relative_and_dot_dot_paths_are_refused() {
        let home = Path::new("/Users/sashoush");
        assert!(refused("Library/Caches/x", home));
        assert!(refused("/Users/sashoush/Library/Caches/x/../..", home));
    }

    #[test]
    fn a_symlinked_parent_is_judged_by_where_it_points() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let protected = tmp.path().join("home");
        std::fs::create_dir_all(protected.join("Library")).expect("home");
        let link = tmp.path().join("alias");
        std::os::unix::fs::symlink(&protected, &link).expect("symlink");

        assert!(check_with_home(&link.join("Library"), &protected).is_err());
        std::fs::create_dir(protected.join("Library/Junk")).expect("junk");
        assert!(check_with_home(&link.join("Library/Junk"), &protected).is_ok());
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn system_and_profile_directories_are_refused() {
        let home = dirs::home_dir().expect("home");
        for path in [
            PathBuf::from(r"C:\"),
            PathBuf::from(r"C:\Windows"),
            PathBuf::from(r"c:\windows"),
            PathBuf::from(r"C:\Users"),
            PathBuf::from(r"C:\Users\someone-else"),
            home.clone(),
            home.join("AppData"),
            home.join(r"AppData\Local"),
            home.join("Documents"),
        ] {
            assert!(
                check(&path).is_err(),
                "{} should be refused",
                path.display()
            );
        }
        assert!(check(&home.join(r"AppData\Local\npm-cache\_cacache")).is_ok());
    }
}
