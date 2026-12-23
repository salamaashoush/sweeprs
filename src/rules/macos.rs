use crate::config::Config;
use crate::platform;
use crate::rules::CleanupRule;
use crate::scanner::cli_cache;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};
use crate::scanner::walker;

pub const SNAPSHOT_PREFIX: &str = "tm-snapshots:";

pub struct TimeMachineSnapshotsRule;

impl CleanupRule for TimeMachineSnapshotsRule {
    fn name(&self) -> &'static str {
        "Time Machine local snapshots"
    }

    fn category(&self) -> Category {
        Category::MacosSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let raw = cli_cache::get_raw("tmutil_snapshots");
        let Some(result) = raw else {
            return Vec::new();
        };
        if !result.success {
            let stderr = result.stderr.trim();
            let msg =
                if stderr.contains("requires root") || stderr.contains("Operation not permitted") {
                    "tmutil failed (requires root privileges)"
                } else if stderr.is_empty() {
                    "tmutil failed (timed out or not available)"
                } else {
                    "tmutil failed (check Time Machine configuration)"
                };
            return vec![ScannedEntry::new(
                std::path::PathBuf::from("tm-snapshots:warning"),
                0,
                Category::MacosSpecific,
                SafetyLevel::Error,
                msg.to_owned(),
            )];
        }

        let dates = snapshot_dates(&result.stdout);
        if dates.is_empty() {
            return Vec::new();
        }

        vec![
            ScannedEntry::new(
                std::path::PathBuf::from(format!("{SNAPSHOT_PREFIX}{}", dates.join(","))),
                platform::parse_snapshot_bytes(),
                Category::MacosSpecific,
                SafetyLevel::Caution,
                format!("{} local Time Machine snapshot(s)", dates.len()),
            )
            .with_count(dates.len()),
        ]
    }
}

/// The dates of the Time Machine snapshots `tmutil listlocalsnapshots` names,
/// as in `com.apple.TimeMachine.2026-12-23-101500.local`. Other snapshots
/// belong to a system update in progress or to a backup program.
fn snapshot_dates(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("com.apple.TimeMachine.")?;
            let date = rest.split('.').next()?;
            (date.len() == 17 && date.bytes().all(|b| b.is_ascii_digit() || b == b'-'))
                .then(|| date.to_owned())
        })
        .collect()
}

/// Delete the snapshots a `tm-snapshots:` entry names.
pub fn clean_snapshots(path_str: &str) -> std::io::Result<()> {
    let dates = path_str.strip_prefix(SNAPSHOT_PREFIX).unwrap_or(path_str);
    let mut failure = None;
    for date in dates.split(',') {
        let outcome = crate::util::run_with_timeout(
            &["tmutil", "deletelocalsnapshots", date],
            std::time::Duration::from_secs(120),
        );
        if outcome.success().is_none() {
            failure = Some(std::io::Error::other(format!(
                "tmutil could not delete snapshot {date}; try `sudo tmutil deletelocalsnapshots {date}`"
            )));
        }
    }
    failure.map_or(Ok(()), Err)
}

pub struct XcodeArchivesRule;

impl CleanupRule for XcodeArchivesRule {
    fn name(&self) -> &'static str {
        "Xcode Archives"
    }

    fn category(&self) -> Category {
        Category::MacosSpecific
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let archives_dir = home.join("Library/Developer/Xcode/Archives");

        if !archives_dir.exists() {
            return Vec::new();
        }

        let (size, count) = walker::dir_size_and_count(&archives_dir);
        if size == 0 {
            return Vec::new();
        }

        vec![
            ScannedEntry::new(
                archives_dir,
                size,
                Category::MacosSpecific,
                // The only symbols a released build's crash logs can be read with.
                SafetyLevel::Danger,
                "Xcode Archives",
            )
            .with_count(count),
        ]
    }
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![
        Box::new(TimeMachineSnapshotsRule),
        Box::new(XcodeArchivesRule),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_time_machine_snapshots_are_offered() {
        let out = "Snapshots for disk /:\ncom.apple.TimeMachine.2026-12-23-101500.local\ncom.apple.os.update-ABCDEF\ncom.vendor.backup.2026\n";
        assert_eq!(snapshot_dates(out), ["2026-12-23-101500"]);
    }
}
