use std::sync::{Arc, LazyLock, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use rustc_hash::FxHashMap;

use crate::util;

/// Maximum time to wait for a command that only reads local state.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

/// `docker system df` sizes every volume and layer, and `brew` and `simctl`
/// start slowly on a cold cache. Each takes well over ten seconds on a full
/// machine, which is the machine that needs cleaning; giving up on them hides
/// everything they would have reported. They run beside the rules.
const SLOW_COMMAND_TIMEOUT: Duration = Duration::from_secs(90);

fn timeout_for(command: &str) -> Duration {
    match command {
        "docker" | "brew" | "xcrun" | "mise" => SLOW_COMMAND_TIMEOUT,
        _ => COMMAND_TIMEOUT,
    }
}

/// Result of a prefetched CLI command.
#[derive(Debug, Clone)]
pub struct CliResult {
    /// False when the program is not installed at all.
    installed: bool,
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Every CLI command a rule reads, each in its own slot.
///
/// `prefetch` starts them all at once at the beginning of a scan. A rule that
/// asks for one waits for that command alone: one slow command (`xcrun simctl`
/// takes most of a second) holds up only the rules that read it.
static CLI_CACHE: LazyLock<RwLock<Arc<Slots>>> = LazyLock::new(|| RwLock::new(new_slots()));

type Slots = FxHashMap<&'static str, Slot>;

fn new_slots() -> Arc<Slots> {
    Arc::new(
        commands()
            .into_iter()
            .map(|(key, args)| {
                (
                    key,
                    Slot {
                        args,
                        result: OnceLock::new(),
                    },
                )
            })
            .collect(),
    )
}

fn slots() -> Arc<Slots> {
    Arc::clone(&CLI_CACHE.read().unwrap_or_else(PoisonError::into_inner))
}

/// Forget what the last scan's commands answered. Without this a long-lived
/// process keeps offering images and downloads it already pruned.
pub fn reset() {
    *CLI_CACHE.write().unwrap_or_else(PoisonError::into_inner) = new_slots();
}

struct Slot {
    args: &'static [&'static str],
    result: OnceLock<Arc<CliResult>>,
}

impl Slot {
    fn result(&self) -> Arc<CliResult> {
        Arc::clone(self.result.get_or_init(|| Arc::new(run(self.args))))
    }
}

fn commands() -> Vec<(&'static str, &'static [&'static str])> {
    #[cfg_attr(windows, allow(unused_mut))]
    let mut commands: Vec<(&str, &[&str])> = vec![
        (
            "rustup_active_toolchain",
            &["rustup", "show", "active-toolchain"],
        ),
        ("rustup_toolchain_list", &["rustup", "toolchain", "list"]),
        ("node_version", &["node", "--version"]),
        ("python3_version", &["python3", "--version"]),
        ("ruby_version", &["ruby", "--version"]),
        ("java_version", &["java", "--version"]),
        ("docker_system_df", &["docker", "system", "df"]),
        ("ollama_list", &["ollama", "list"]),
        ("mise_prunable", &["mise", "ls", "--prunable", "--json"]),
    ];

    #[cfg(target_os = "macos")]
    commands.extend_from_slice(&[
        ("tmutil_snapshots", &["tmutil", "listlocalsnapshots", "/"]),
        ("brew_cleanup", &["brew", "cleanup", "-n"]),
        ("brew_autoremove", &["brew", "autoremove", "--dry-run"]),
        ("diskutil_apfs_list", &["diskutil", "apfs", "list"]),
        ("diskutil_info_root", &["diskutil", "info", "-plist", "/"]),
        (
            "simctl_runtime_list",
            &["xcrun", "simctl", "runtime", "list"],
        ),
        (
            "simctl_devices_json",
            &["xcrun", "simctl", "list", "devices", "-j"],
        ),
    ]);

    #[cfg(target_os = "linux")]
    commands.extend_from_slice(&[
        ("journalctl_disk_usage", &["journalctl", "--disk-usage"]),
        ("uname_r", &["uname", "-r"]),
    ]);

    commands
}

fn run(args: &[&str]) -> CliResult {
    match util::run_with_timeout(args, timeout_for(args[0])) {
        util::CommandOutcome::Completed(output) => CliResult {
            installed: true,
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        },
        util::CommandOutcome::TimedOut => CliResult {
            installed: true,
            success: false,
            stdout: String::new(),
            stderr: format!("{} did not answer in time", args[0]),
        },
        util::CommandOutcome::NotSpawned(_) => CliResult {
            installed: false,
            success: false,
            stdout: String::new(),
            stderr: String::new(),
        },
    }
}

/// Run every command concurrently; returns once all have finished.
pub fn prefetch() {
    let slots = slots();
    std::thread::scope(|s| {
        for slot in slots.values() {
            s.spawn(|| {
                slot.result();
            });
        }
    });
}

/// Get a CLI result by key, running the command if nothing has yet. Returns
/// `None` if the command failed or the key is unknown.
pub fn get(key: &str) -> Option<Arc<CliResult>> {
    get_raw(key).filter(|r| r.success)
}

/// Get the raw result regardless of success status. `None` when the program is
/// not installed, which is not worth a warning.
pub fn get_raw(key: &str) -> Option<Arc<CliResult>> {
    slots().get(key).map(Slot::result).filter(|r| r.installed)
}
