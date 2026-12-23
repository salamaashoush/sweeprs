//! Files a running process holds open.
//!
//! Deleting an open file unlinks its name but returns no space: the blocks stay
//! allocated until the last process closes it. A running program's own binary
//! and libraries behave the same way, and removing them breaks the program the
//! next time it loads a sibling file. A clean leaves both alone.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use crate::util;

/// Open paths and the program that holds each.
#[derive(Default)]
pub struct OpenFiles {
    files: BTreeMap<PathBuf, String>,
    working_dirs: BTreeMap<PathBuf, String>,
}

/// An open path and who holds it.
#[derive(Debug, PartialEq, Eq)]
pub struct Holder<'a> {
    pub path: &'a Path,
    pub program: &'a str,
}

impl OpenFiles {
    /// Every file open in a process this user can inspect, or `None` if the
    /// system would not say.
    ///
    /// Asked again when there is no answer: everything that must not be deleted
    /// under a running program depends on it.
    pub fn snapshot() -> Option<Self> {
        const ATTEMPTS: usize = 3;
        (0..ATTEMPTS).find_map(|attempt| {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(300));
            }
            collect()
        })
    }

    /// The last snapshot if it is seconds old, else a new one. Rules that run
    /// side by side ask for the same thing.
    pub fn recent() -> Option<Arc<Self>> {
        static LAST: Mutex<Option<(Instant, Arc<OpenFiles>)>> = Mutex::new(None);
        let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((taken, files)) = last.as_ref()
            && taken.elapsed() < Duration::from_secs(20)
        {
            return Some(Arc::clone(files));
        }
        let files = Arc::new(Self::snapshot()?);
        *last = Some((Instant::now(), Arc::clone(&files)));
        Some(files)
    }

    /// An open file at or below `path`, if there is one.
    pub fn held_under(&self, path: &Path) -> Option<Holder<'_>> {
        Self::find(&self.files, path)
    }

    /// A process whose working directory is at or below `path`. It holds no
    /// data open, but a program started in a scratch directory works there.
    pub fn working_under(&self, path: &Path) -> Option<Holder<'_>> {
        Self::find(&self.working_dirs, path)
    }

    /// The system reports resolved paths, so `/var/folders/...` is looked up as
    /// `/private/var/folders/...` too.
    fn find<'a>(held: &'a BTreeMap<PathBuf, String>, path: &Path) -> Option<Holder<'a>> {
        Self::first_under(held, path).or_else(|| {
            crate::sys::canonicalize(path)
                .ok()
                .and_then(|real| Self::first_under(held, &real))
        })
    }

    fn first_under<'a>(held: &'a BTreeMap<PathBuf, String>, path: &Path) -> Option<Holder<'a>> {
        // Paths order component by component, so everything below `path`
        // sorts directly after it.
        held.range(path.to_path_buf()..)
            .next()
            .filter(|(open, _)| open.starts_with(path))
            .map(|(path, program)| Holder { path, program })
    }

    fn add(&mut self, descriptor: &str, path: PathBuf, program: &str) {
        let held = if matches!(descriptor, "cwd" | "rtd") {
            &mut self.working_dirs
        } else {
            &mut self.files
        };
        held.entry(resolved(path))
            .or_insert_with(|| program.to_owned());
    }

    /// Whether exactly this file is open. `path` must have no symlinks in it;
    /// a walk over a million files cannot afford to resolve each one.
    pub fn holds(&self, path: &Path) -> bool {
        self.files.contains_key(path)
    }

    /// Whether a program has something at or below `path` open, or works there;
    /// `path` as above.
    pub fn touches(&self, path: &Path) -> bool {
        Self::first_under(&self.files, path).is_some()
            || Self::first_under(&self.working_dirs, path).is_some()
    }

    /// Whether a process works in exactly this directory; `path` as above.
    pub fn works_in(&self, path: &Path) -> bool {
        self.working_dirs.contains_key(path)
    }
}

/// macOS links `/tmp`, `/var` and `/etc` into `/private`, and a socket is
/// reported by whichever name its program used.
fn resolved(path: PathBuf) -> PathBuf {
    if cfg!(target_os = "macos") && ["/tmp", "/var", "/etc"].iter().any(|p| path.starts_with(p)) {
        return Path::new("/private").join(path.strip_prefix("/").unwrap_or(&path));
    }
    path
}

#[cfg(target_os = "macos")]
fn collect() -> Option<OpenFiles> {
    // lsof exits 1 when it could not read some process, which without root is
    // often; what it did list is still right.
    let util::CommandOutcome::Completed(output) = util::run_with_timeout(
        &["lsof", "-n", "-P", "-w", "-F", "cfn"],
        Duration::from_secs(60),
    ) else {
        return None;
    };
    let open = parse_lsof(&String::from_utf8_lossy(&output.stdout));
    // This process alone has files open, so an empty answer is a failure.
    (!open.files.is_empty()).then_some(open)
}

/// Parse `lsof -F cfn`: a `c` line names the program, an `f` line the
/// descriptor, the `n` line after it the file.
#[cfg(any(target_os = "macos", test))]
fn parse_lsof(output: &str) -> OpenFiles {
    let mut open = OpenFiles::default();
    let mut program = "";
    let mut descriptor = "";
    for line in output.lines() {
        if let Some(name) = line.strip_prefix('c') {
            program = name;
        } else if let Some(fd) = line.strip_prefix('f') {
            descriptor = fd;
        } else if let Some(name) = line.strip_prefix('n')
            && name.starts_with('/')
        {
            open.add(descriptor, PathBuf::from(name), program);
        }
    }
    open
}

#[cfg(target_os = "linux")]
fn collect() -> Option<OpenFiles> {
    let mut open = OpenFiles::default();
    for process in std::fs::read_dir("/proc").ok()?.flatten() {
        let pid_dir = process.path();
        if !process
            .file_name()
            .to_string_lossy()
            .bytes()
            .all(|b| b.is_ascii_digit())
        {
            continue;
        }
        let program = std::fs::read_to_string(pid_dir.join("comm")).unwrap_or_default();
        let program = program.trim();
        if let Ok(exe) = std::fs::read_link(pid_dir.join("exe")) {
            open.add("txt", exe, program);
        }
        if let Ok(cwd) = std::fs::read_link(pid_dir.join("cwd")) {
            open.add("cwd", cwd, program);
        }
        // Libraries and data files stay mapped after their descriptor closes.
        if let Ok(maps) = std::fs::read_to_string(pid_dir.join("maps")) {
            for path in maps.lines().filter_map(|l| l.find('/').map(|at| &l[at..])) {
                open.add("mem", PathBuf::from(path), program);
            }
        }
        let Ok(fds) = std::fs::read_dir(pid_dir.join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            if let Ok(target) = std::fs::read_link(fd.path())
                && target.is_absolute()
            {
                open.add("fd", target, program);
            }
        }
    }
    if let Ok(sockets) = std::fs::read_to_string("/proc/net/unix") {
        for path in sockets
            .lines()
            .filter_map(|l| l.find('/').map(|at| &l[at..]))
        {
            open.add("unix", PathBuf::from(path), "a socket");
        }
    }
    Some(open)
}

/// Windows does not say which files are open. It refuses to delete them, so
/// what has to be known beforehand is only which programs run from where.
#[cfg(windows)]
fn collect() -> Option<OpenFiles> {
    let mut open = OpenFiles::default();
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(
            sysinfo::ProcessRefreshKind::nothing()
                .with_exe(sysinfo::UpdateKind::Always)
                .with_cwd(sysinfo::UpdateKind::Always),
        ),
    );
    for process in system.processes().values() {
        let program = process.name().to_string_lossy();
        if let Some(exe) = process.exe() {
            open.add("txt", exe.to_path_buf(), &program);
        }
        if let Some(cwd) = process.cwd() {
            open.add("cwd", cwd.to_path_buf(), &program);
        }
    }
    (!open.files.is_empty()).then_some(open)
}

/// Whether nothing listens on the socket at `path` any more.
///
/// A crashed or killed program leaves its socket file behind, and connecting is
/// the only question the kernel answers for certain: refused means no listener.
/// A listener with a full queue also refuses, so `open` has to agree. launchd's
/// own sockets start a service when connected to and are never asked.
pub fn socket_is_dead(path: &Path, open: Option<&OpenFiles>) -> bool {
    if path.components().any(|c| {
        c.as_os_str()
            .to_string_lossy()
            .starts_with("com.apple.launchd")
    }) {
        return false;
    }
    let Some(open) = open else {
        return false;
    };
    open.held_under(path).is_none() && crate::sys::nothing_listens(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsof_output_keeps_open_files_and_ignores_working_directories() {
        let output = "p42\ncnode\nfcwd\nn/Users/sashoush/Workspace/proj/node_modules\nftxt\nn/Users/sashoush/.local/share/mise/installs/node/24.22.2/bin/node\nf3\nn/private/tmp/app/state.db\nf4\nn127.0.0.1:8080\n";
        let open = parse_lsof(output);
        assert_eq!(
            open.working_under(Path::new("/Users/sashoush/Workspace/proj"))
                .map(|h| h.program),
            Some("node")
        );
        assert_eq!(
            open.files.into_keys().collect::<Vec<_>>(),
            vec![
                PathBuf::from("/Users/sashoush/.local/share/mise/installs/node/24.22.2/bin/node"),
                PathBuf::from("/private/tmp/app/state.db"),
            ]
        );
    }

    #[test]
    fn a_tree_is_held_when_anything_inside_it_is_open() {
        let files = OpenFiles {
            working_dirs: BTreeMap::new(),
            files: [
                "/Users/sashoush/.local/share/mise/installs/node/24.22.2/bin/node",
                "/Users/sashoush/Library/Caches/app0/blob",
            ]
            .into_iter()
            .map(|p| (PathBuf::from(p), "node".to_owned()))
            .collect(),
        };
        assert!(
            files
                .held_under(Path::new(
                    "/Users/sashoush/.local/share/mise/installs/node/24.22.2"
                ))
                .is_some()
        );
        assert!(
            files
                .held_under(Path::new(
                    "/Users/sashoush/.local/share/mise/installs/node/24.22.1"
                ))
                .is_none()
        );
        assert!(
            files
                .held_under(Path::new("/Users/sashoush/Library/Caches/app"))
                .is_none()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_file_this_process_holds_open_is_found() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("held.db");
        let _held = std::fs::File::create(&path).expect("create");
        let files = OpenFiles::snapshot().expect("snapshot");
        assert!(
            files.held_under(tmp.path()).is_some(),
            "expected {} to be reported open",
            path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_is_dead_only_once_its_listener_is_gone() {
        let tmp = tempfile::tempdir_in("/tmp").expect("tempdir");
        let path = tmp.path().join("d.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        let open = OpenFiles::snapshot().expect("snapshot");
        assert!(!socket_is_dead(&path, Some(&open)));
        drop(listener);
        crate::sys::wait_until_silent(&path);
        assert!(socket_is_dead(&path, Some(&OpenFiles::default())));
        assert!(!socket_is_dead(&path, None), "unknown is not dead");
    }
}
