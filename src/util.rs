use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use humansize::{BINARY, format_size};

pub fn human_size(bytes: u64) -> String {
    format_size(bytes, BINARY)
}

/// Parse the decimal sizes docker, brew and ollama print: `4.608GB`, `34.6MB`,
/// `12kB`, `0B`.
pub fn parse_decimal_size(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits = text.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let (number, unit) = text.split_at(digits);
    let multiplier = match unit.trim().to_ascii_uppercase().as_str() {
        "B" => 1u64,
        "KB" => 1_000,
        "MB" => 1_000_000,
        "GB" => 1_000_000_000,
        "TB" => 1_000_000_000_000,
        _ => return None,
    };
    let number: f64 = number.parse().ok()?;
    Some((number * multiplier as f64) as u64)
}

/// A rough, readable age: `42s`, `5m`, `3h`, `2d`.
pub fn human_duration(age: Duration) -> String {
    let secs = age.as_secs();
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        3600..86_400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// Replace the home directory prefix with `~` for display.
pub fn tilde_path(path: &Path) -> String {
    let s = path.display().to_string();
    if let Some(home) = dirs::home_dir() {
        let home_str = home.display().to_string();
        if let Some(rest) = s.strip_prefix(&home_str) {
            return format!("~{rest}");
        }
    }
    s
}

/// Write a file so that a reader never sees half of it, and an interrupted
/// write leaves the previous version in place.
pub fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("no parent directory"))?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    io::Write::write_all(&mut file, contents)?;
    file.persist(path)?;
    Ok(())
}

pub enum CommandOutcome {
    Completed(Output),
    TimedOut,
    NotSpawned(io::Error),
}

impl CommandOutcome {
    /// The output of a command that ran to completion with a zero exit status.
    pub fn success(self) -> Option<Output> {
        match self {
            Self::Completed(output) if output.status.success() => Some(output),
            _ => None,
        }
    }
}

/// `PATH` with the places tools are installed in added at its end.
///
/// launchd, cron and systemd start programs with a bare `PATH`: no Homebrew, no
/// `~/.local/bin`, sometimes no `/usr/sbin`, where `lsof` is. Without it nothing
/// would know which files are in use.
fn search_path() -> &'static std::ffi::OsStr {
    static PATH: LazyLock<std::ffi::OsString> = LazyLock::new(|| {
        let current = std::env::var_os("PATH").unwrap_or_default();
        let mut dirs: Vec<PathBuf> = std::env::split_paths(&current).collect();
        if cfg!(unix) {
            let usual = [
                "/usr/local/bin",
                "/opt/homebrew/bin",
                "/usr/bin",
                "/bin",
                "/usr/sbin",
                "/sbin",
            ];
            dirs.extend(usual.iter().map(PathBuf::from));
            if let Some(home) = dirs::home_dir() {
                dirs.push(home.join(".local/bin"));
                dirs.push(home.join(".cargo/bin"));
            }
        }
        std::env::join_paths(dirs).unwrap_or(current)
    });
    &PATH
}

/// Run a command, killing it if it outlives `timeout`.
///
/// `stdout` and `stderr` are drained on their own threads. Polling `try_wait`
/// without draining deadlocks as soon as a child fills the 64 KB pipe buffer,
/// which turns "this command is chatty" into "sweeprs hangs".
fn drain<R: io::Read + Send + 'static>(pipe: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = pipe {
            let _: io::Result<usize> = pipe.read_to_end(&mut buf);
        }
        buf
    })
}

pub fn run_with_timeout(args: &[&str], timeout: Duration) -> CommandOutcome {
    let mut command = Command::new(args[0]);
    command
        .args(&args[1..])
        .env("PATH", search_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::sys::detach(&mut command);

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return CommandOutcome::NotSpawned(e),
    };

    let stdout_reader = drain(child.stdout.take());
    let stderr_reader = drain(child.stderr.take());

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    crate::sys::stop_group(&mut child);
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                crate::sys::stop_group(&mut child);
                return CommandOutcome::NotSpawned(e);
            }
        }
    };

    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();

    match status {
        Some(status) => CommandOutcome::Completed(Output {
            status,
            stdout,
            stderr,
        }),
        None => CommandOutcome::TimedOut,
    }
}

/// Run a command to completion within `timeout`, turning a failure into an
/// error that carries the last thing the command said.
pub fn run_checked(args: &[&str], timeout: Duration) -> io::Result<Output> {
    match run_with_timeout(args, timeout) {
        CommandOutcome::Completed(output) if output.status.success() => Ok(output),
        CommandOutcome::Completed(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let said = stderr
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("no output")
                .trim();
            Err(io::Error::other(format!("{}: {said}", args.join(" "))))
        }
        CommandOutcome::TimedOut => Err(io::Error::other(format!(
            "{} did not finish in {}",
            args.join(" "),
            human_duration(timeout)
        ))),
        CommandOutcome::NotSpawned(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn system_tools_are_found_whatever_path_says() {
        let dirs: Vec<PathBuf> = std::env::split_paths(search_path()).collect();
        assert!(dirs.iter().any(|d| d.join("lsof").is_file()));
    }

    #[test]
    fn decimal_sizes_of_every_tool_are_read() {
        assert_eq!(parse_decimal_size("4.608GB"), Some(4_608_000_000));
        assert_eq!(parse_decimal_size("1.5TB"), Some(1_500_000_000_000));
        assert_eq!(parse_decimal_size("12kB"), Some(12_000));
        assert_eq!(parse_decimal_size("274 MB"), Some(274_000_000));
        assert_eq!(parse_decimal_size("0B"), Some(0));
        assert_eq!(parse_decimal_size("lots"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_timeout_is_not_held_up_by_a_grandchild_holding_the_pipes() {
        let started = Instant::now();
        let outcome = run_with_timeout(
            &["sh", "-c", "sleep 30 & sleep 30"],
            Duration::from_millis(200),
        );
        assert!(matches!(outcome, CommandOutcome::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_finishes_reports_its_output() {
        let output = run_with_timeout(&["sh", "-c", "echo hi"], Duration::from_secs(10))
            .success()
            .expect("sh ran");
        assert_eq!(output.stdout, b"hi\n");
    }
}
