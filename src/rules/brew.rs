use crate::config::Config;
use crate::rules::CleanupRule;
use crate::scanner::cli_cache;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};
use crate::util::parse_decimal_size;

/// Detects reclaimable space from `brew cleanup -n` (outdated downloads,
/// old portable-ruby versions, stale cache files).
pub struct BrewCleanupRule;

/// Detects unneeded dependency formulae from `brew autoremove --dry-run`.
pub struct BrewAutoremoveRule;

impl CleanupRule for BrewCleanupRule {
    fn name(&self) -> &'static str {
        "Homebrew cleanup"
    }

    fn category(&self) -> Category {
        Category::PackageCache
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let raw = cli_cache::get_raw("brew_cleanup");
        let Some(result) = raw else {
            // brew not installed or CLI_CACHE didn't run
            return Vec::new();
        };
        if !result.success {
            let stderr = result.stderr.trim();
            let msg = if stderr.is_empty() {
                "brew cleanup failed (timed out or brew not working)"
            } else {
                "brew cleanup failed (check brew installation)"
            };
            return vec![ScannedEntry::new(
                std::path::PathBuf::from("brew:warning:cleanup"),
                0,
                Category::PackageCache,
                SafetyLevel::Error,
                msg.to_owned(),
            )];
        }

        // Last line of `brew cleanup -n` looks like:
        //   ==> This operation would free approximately 119.3MB of disk space.
        let size = parse_brew_free_size(&result.stdout);
        if size == 0 {
            return Vec::new();
        }

        let item_count = result
            .stdout
            .lines()
            .filter(|l| l.starts_with("Would remove"))
            .count();

        vec![
            ScannedEntry::new(
                std::path::PathBuf::from("brew:cleanup"),
                size,
                Category::PackageCache,
                SafetyLevel::Safe,
                format!("Homebrew outdated cache ({item_count} items, brew cleanup)"),
            )
            .with_count(item_count),
        ]
    }
}

impl CleanupRule for BrewAutoremoveRule {
    fn name(&self) -> &'static str {
        "Homebrew autoremove"
    }

    fn category(&self) -> Category {
        Category::PackageCache
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let raw = cli_cache::get_raw("brew_autoremove");
        let Some(result) = raw else {
            return Vec::new();
        };
        if !result.success {
            let stderr = result.stderr.trim();
            let msg = if stderr.is_empty() {
                "brew autoremove failed (timed out or brew not working)"
            } else {
                "brew autoremove failed (check brew installation)"
            };
            return vec![ScannedEntry::new(
                std::path::PathBuf::from("brew:warning:autoremove"),
                0,
                Category::PackageCache,
                SafetyLevel::Error,
                msg.to_owned(),
            )];
        }

        // Output format:
        //   ==> Would autoremove 36 unneeded formulae:
        //   package1
        //   package2
        //   ...
        let formulae: Vec<&str> = result
            .stdout
            .lines()
            .filter(|l| !l.starts_with("==>") && !l.is_empty())
            .collect();

        if formulae.is_empty() {
            return Vec::new();
        }

        // Sum up sizes of Cellar directories for each formula.
        let cellar_paths = [
            "/opt/homebrew/Cellar",              // macOS Apple Silicon
            "/usr/local/Cellar",                 // macOS Intel
            "/home/linuxbrew/.linuxbrew/Cellar", // Linuxbrew
        ];
        let cellar = cellar_paths
            .iter()
            .map(std::path::Path::new)
            .find(|p| p.exists())
            .unwrap_or(std::path::Path::new("/opt/homebrew/Cellar"));
        let mut total_size = 0u64;
        for pkg in &formulae {
            let pkg_dir = cellar.join(pkg.trim());
            if pkg_dir.exists() {
                total_size += crate::scanner::walker::dir_size(&pkg_dir);
            }
        }

        if total_size == 0 {
            return Vec::new();
        }

        vec![
            ScannedEntry::new(
                std::path::PathBuf::from("brew:autoremove"),
                total_size,
                Category::PackageCache,
                SafetyLevel::Safe,
                format!(
                    "Homebrew unneeded deps ({} formulae, brew autoremove)",
                    formulae.len()
                ),
            )
            .with_count(formulae.len()),
        ]
    }
}

/// Parse the "would free approximately X" line from `brew cleanup -n`.
fn parse_brew_free_size(stdout: &str) -> u64 {
    // ==> This operation would free approximately 119.3MB of disk space.
    for line in stdout.lines().rev() {
        if let Some(rest) = line.strip_prefix("==> This operation would free approximately ") {
            let size_str = rest.trim_end_matches(" of disk space.");
            return parse_decimal_size(size_str).unwrap_or(0);
        }
    }
    0
}

/// Run the appropriate brew command for a synthetic `brew:` entry.
pub fn clean_brew_entry(entry_path: &str) -> Result<Option<u64>, std::io::Error> {
    let type_key = entry_path.strip_prefix("brew:").unwrap_or(entry_path);

    let args: &[&str] = match type_key {
        "cleanup" => &["cleanup"],
        "autoremove" => &["autoremove"],
        _ => {
            return Err(std::io::Error::other(format!(
                "unknown brew type: {type_key}"
            )));
        }
    };

    let command: Vec<&str> = std::iter::once("brew")
        .chain(args.iter().copied())
        .collect();
    let output = crate::util::run_checked(&command, std::time::Duration::from_hours(1))?;

    // brew prints its own tally; prefer it over the dry-run estimate the scan used.
    Ok(parse_freed(&String::from_utf8_lossy(&output.stdout)))
}

/// Read `==> This operation has freed approximately 1.2GB of disk space.`
fn parse_freed(stdout: &str) -> Option<u64> {
    stdout.lines().rev().find_map(|line| {
        let rest = line.split_once("freed approximately")?.1;
        let amount = rest.split_whitespace().next()?;
        parse_decimal_size(amount).filter(|bytes| *bytes > 0)
    })
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![Box::new(BrewCleanupRule), Box::new(BrewAutoremoveRule)]
}
