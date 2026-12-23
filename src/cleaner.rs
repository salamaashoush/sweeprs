use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use indicatif::{ProgressBar, ProgressStyle};
use rayon::prelude::*;
use yansi::Paint;

use crate::config::Config;
use crate::guard;
use crate::in_use;
use crate::journal;
use crate::output::{self, Group};
use crate::owners::GroupBy;
use crate::rules::simulator;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};
use crate::util;
use crate::virtual_entry;

/// What to do with cleaned entries.
pub enum CleanAction {
    /// Delete entries permanently.
    Delete,
    /// Compress directories into .tar.zst (or .tar.gz) archives.
    /// If the path is Some, archives go there; otherwise next to the original.
    Archive(Option<PathBuf>),
}

pub struct CleanOptions {
    pub dry_run: bool,
    pub detail: output::Detail,
    pub group_by: GroupBy,
    pub skip_confirm: bool,
    /// Entries less safe than this are left out.
    pub max_safety: SafetyLevel,
    pub action: CleanAction,
    /// When the entries were found.
    pub seen_at: SystemTime,
    /// Rules that stand for a command rather than a path read their thresholds
    /// back out of the config at clean time.
    pub config: Config,
}

pub fn clean(entries: &[ScannedEntry], options: &CleanOptions) -> Result<()> {
    let filtered: Vec<&ScannedEntry> = entries
        .iter()
        .filter(|e| e.safety <= options.max_safety && e.safety != SafetyLevel::Error)
        .collect();

    if filtered.is_empty() {
        let held_back = held_back(entries, options.max_safety);
        if held_back.is_empty() {
            println!("{}", "Nothing to clean.".dim());
        } else {
            println!(
                "{}",
                format!("Nothing to clean. {}", held_back_note(&held_back)).dim()
            );
        }
        return Ok(());
    }

    let arrangement = output::Arrangement {
        by: options.group_by,
        ..output::Arrangement::default()
    };
    let groups = output::arrange(filtered.iter().copied(), arrangement);
    let total_size: u64 = filtered.iter().map(|e| e.size).sum();
    print_clean_summary(&groups, &filtered, entries, options);

    if options.dry_run {
        println!(
            "\n{} {}",
            "Dry run, nothing was deleted.".yellow(),
            format!("Add {} to delete.", "--force".bold()).dim()
        );
        return Ok(());
    }

    let (to_clean, clean_size) = if options.skip_confirm {
        (filtered, total_size)
    } else {
        let choice = interactive_confirm(&groups)?;
        if choice == Choice::Cancel {
            println!("{}", "Cancelled, nothing was deleted.".dim());
            return Ok(());
        }
        let to_clean = choice.select(&groups);
        let to_clean = confirm_danger(to_clean)?;
        let size = to_clean.iter().map(|e| e.size).sum();
        (to_clean, size)
    };

    if to_clean.is_empty() {
        println!("Nothing selected.");
        return Ok(());
    }

    let (archive, archive_dir) = match &options.action {
        CleanAction::Archive(dir) => (true, dir.as_deref()),
        CleanAction::Delete => (false, None),
    };
    let now = Circumstances::before(&to_clean, options.seen_at);
    if now.open.is_none() {
        // With somebody at the prompt a warning will do. Unattended, nobody is
        // there to see a program lose the files it is using.
        if options.skip_confirm {
            anyhow::bail!("Could not list open files, so nothing was deleted.");
        }
        println!(
            "{}",
            "Could not list open files; items in use will not be skipped.".yellow()
        );
    }
    delete_entries(
        &to_clean,
        clean_size,
        archive,
        archive_dir,
        &options.config,
        &now,
    );
    Ok(())
}

fn print_clean_summary(
    groups: &[Group<'_>],
    filtered: &[&ScannedEntry],
    all_entries: &[ScannedEntry],
    options: &CleanOptions,
) {
    let heading = if options.dry_run {
        "Would clean"
    } else {
        "To clean"
    };
    println!("\n{}", heading.bold());
    output::print_listing(
        groups,
        output::Listing {
            numbered: true,
            detail: options.detail,
        },
    );

    println!();
    output::rule();
    output::print_totals(filtered, (groups.len(), options.group_by), "");

    let held_back = held_back(all_entries, options.max_safety);
    if !held_back.is_empty() {
        println!("  {}", held_back_note(&held_back).dim());
    }
}

/// Entries a clean at `max_safety` leaves out.
fn held_back(entries: &[ScannedEntry], max_safety: SafetyLevel) -> Vec<&ScannedEntry> {
    entries
        .iter()
        .filter(|e| e.safety > max_safety && e.safety != SafetyLevel::Error)
        .collect()
}

fn held_back_note(held_back: &[&ScannedEntry]) -> String {
    let size: u64 = held_back.iter().map(|e| e.size).sum();
    let levels = if held_back.iter().any(|e| e.safety == SafetyLevel::Caution) {
        "caution/danger"
    } else {
        "danger"
    };
    format!(
        "Not included: {} {levels} {}, {}. Add {} to include them.",
        held_back.len(),
        if held_back.len() == 1 {
            "item"
        } else {
            "items"
        },
        util::human_size(size),
        "--all".bold()
    )
}

/// What the user chose at the confirmation prompt.
#[derive(Debug, PartialEq, Eq)]
enum Choice {
    Cancel,
    Everything,
    /// Every entry at this safety level or safer, in any category. A category
    /// is not uniformly one level (a Safe category can hold a Caution entry),
    /// so "safe only" has to be decided per entry.
    UpTo(SafetyLevel),
    /// Every entry of the listed groups with these numbers, from zero.
    Groups(std::collections::BTreeSet<usize>),
}

impl Choice {
    /// The entries of `groups` this choice takes.
    fn select<'a>(&self, groups: &[Group<'a>]) -> Vec<&'a ScannedEntry> {
        groups
            .iter()
            .enumerate()
            .flat_map(|(number, group)| group.entries.iter().map(move |e| (number, *e)))
            .filter(|(number, entry)| match self {
                Self::Cancel => false,
                Self::Everything => true,
                Self::UpTo(level) => entry.safety <= *level,
                Self::Groups(numbers) => numbers.contains(number),
            })
            .map(|(_, entry)| entry)
            .collect()
    }
}

/// Parse a prompt answer against the numbered groups.
///
/// Accepts `y`/`a`/`all`, `n`/`q` (or nothing), `s`/`safe`, `c`/`caution`,
/// and group numbers as a list and ranges (`1,3-5,7`).
fn parse_choice(input: &str, groups: &[Group<'_>]) -> Choice {
    let input = input.trim().to_lowercase();
    match input.as_str() {
        "" | "n" | "no" | "q" => return Choice::Cancel,
        "y" | "yes" | "a" | "all" => return Choice::Everything,
        "s" | "safe" => return Choice::UpTo(SafetyLevel::Safe),
        "c" | "caution" => return Choice::UpTo(SafetyLevel::Caution),
        _ => {}
    }

    let count = groups.len();
    let mut selected = std::collections::BTreeSet::new();
    for part in input.split(',').map(str::trim) {
        let range: Option<(usize, usize)> = match part.split_once('-') {
            Some((start, end)) => start.trim().parse().ok().zip(end.trim().parse().ok()),
            None => part.parse().ok().map(|n| (n, n)),
        };
        let Some((start, end)) = range else { continue };
        for number in start.max(1)..=end.min(count) {
            selected.insert(number - 1);
        }
    }

    if selected.is_empty() {
        Choice::Cancel
    } else {
        Choice::Groups(selected)
    }
}

fn ask(question: &str) -> Result<String> {
    print!("{question}{} ", "›".cyan().bold());
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().to_owned())
}

/// Ask which of the listed entries to clean.
fn interactive_confirm(groups: &[Group<'_>]) -> Result<Choice> {
    let choices = [
        ("y", "everything"),
        ("s", "safe only"),
        ("c", "safe + caution"),
        ("1,3 2-4", "by number"),
        ("n", "cancel"),
    ];
    println!(
        "\n{} {}",
        "Clean which?".bold(),
        choices
            .iter()
            .map(|(key, what)| format!("{} {}", key.bold(), what.dim()))
            .collect::<Vec<_>>()
            .join("   ")
    );
    let answer = ask("")?;
    let choice = parse_choice(&answer, groups);
    if choice == Choice::Cancel && !matches!(answer.as_str(), "" | "n" | "no" | "q") {
        println!("{}", "No valid selection.".yellow());
    }
    Ok(choice)
}

/// What has to be typed before anything without another copy is deleted.
pub const DANGER_WORD: &str = "delete";

/// Name every Danger entry among `chosen` and ask about them by themselves.
///
/// The listing sums small entries into one line, and a `y` answers for all of
/// it at once. Neither is enough for what cannot be had back.
fn confirm_danger(chosen: Vec<&ScannedEntry>) -> Result<Vec<&ScannedEntry>> {
    let (danger, rest): (Vec<&ScannedEntry>, Vec<&ScannedEntry>) = chosen
        .into_iter()
        .partition(|e| e.safety == SafetyLevel::Danger);
    if danger.is_empty() {
        return Ok(rest);
    }
    let size = util::human_size(danger.iter().map(|e| e.size).sum());
    println!(
        "\n{}",
        format!(
            "{} with no other copy, {size}:",
            output::plural(danger.len(), "item", "items")
        )
        .red()
        .bold()
    );
    for entry in &danger {
        println!(
            "  {:>10}  {}  {}",
            util::human_size(entry.size),
            virtual_entry::display(&entry.path),
            entry.description.dim()
        );
    }
    let question = format!(
        "Type {} to lose them for good, or press Enter to keep them ",
        DANGER_WORD.bold()
    );
    if ask(&question)? == DANGER_WORD {
        return Ok(rest.into_iter().chain(danger).collect());
    }
    println!("{}", "Danger items are kept.".dim());
    Ok(rest)
}

/// Local Time Machine snapshots of the root volume.
///
/// A snapshot keeps every block that existed when it was taken, so what a
/// clean deletes stays allocated until each snapshot that saw it expires.
fn local_snapshot_count() -> usize {
    if !cfg!(target_os = "macos") {
        return 0;
    }
    crate::scanner::cli_cache::get("tmutil_snapshots").map_or(0, |r| {
        r.stdout
            .lines()
            .filter(|l| l.contains("com.apple.TimeMachine."))
            .count()
    })
}

/// How cleaning one entry went.
#[derive(Default)]
pub struct Cleaned {
    pub freed: u64,
    /// Why some or all of it is still there, when nothing went wrong.
    pub kept: Option<String>,
    pub error: Option<String>,
}

impl Cleaned {
    fn kept(reason: impl Into<String>) -> Self {
        Self {
            kept: Some(reason.into()),
            ..Self::default()
        }
    }

    fn failed(error: impl Into<String>) -> Self {
        Self {
            error: Some(error.into()),
            ..Self::default()
        }
    }
}

/// Caches a program can lose part of while it runs. Anything else is one
/// thing: half a toolchain or half a `node_modules` is worse than none.
fn can_go_in_part(entry: &ScannedEntry) -> bool {
    entry.safety < SafetyLevel::Danger
        && matches!(
            entry.category,
            Category::PackageCache
                | Category::BrowserCache
                | Category::IdeCache
                | Category::AppCache
                | Category::AiTools
        )
}

/// What a clean knows of the machine as it starts.
#[derive(Default)]
pub struct Circumstances {
    open: Option<in_use::OpenFiles>,
    /// Entries that are not what was confirmed any more.
    changed: rustc_hash::FxHashSet<PathBuf>,
}

impl Circumstances {
    /// Look at everything before anything goes: deleting one entry changes the
    /// directory it was in, which may be another.
    pub fn before(entries: &[&ScannedEntry], seen_at: SystemTime) -> Self {
        let changed = entries
            .par_iter()
            .filter(|e| must_be_as_listed(e) && !virtual_entry::is_virtual(&e.path))
            .filter(|e| {
                crate::scanner::walker::newest_change(&e.path, None)
                    .is_some_and(|changed| changed > seen_at)
            })
            .map(|e| e.path.clone())
            .collect();
        Self {
            open: in_use::OpenFiles::snapshot(),
            changed,
        }
    }
}

/// Whether an entry stands for its contents as they were listed.
///
/// A cache, build output or an installed tool is the same thing however often
/// its files change. Everything else was offered because of what was in it or
/// because nothing had touched it, and a change makes that untrue.
fn must_be_as_listed(entry: &ScannedEntry) -> bool {
    entry.safety == SafetyLevel::Danger
        || matches!(
            entry.category,
            Category::SystemJunk
                | Category::AgentLeftovers
                | Category::AgentSession
                | Category::OldDownload
        )
}

/// Clean one entry, whatever kind it is, and record it.
///
/// `remove` deletes a path that nothing is using; the TUI passes one that
/// reports progress.
pub fn clean_entry(
    entry: &ScannedEntry,
    config: &Config,
    now: &Circumstances,
    remove: &dyn Fn(&Path) -> io::Result<()>,
) -> Cleaned {
    if entry.safety == SafetyLevel::Error {
        return Cleaned::kept("kept by its rule");
    }
    if virtual_entry::is_virtual(&entry.path) {
        let path = entry.path.display().to_string();
        return match virtual_entry::clean(&path, config, now.open.as_ref()) {
            Ok(freed) => {
                let freed = freed.unwrap_or(entry.size);
                journal::record(entry, freed);
                Cleaned {
                    freed,
                    ..Cleaned::default()
                }
            }
            Err(e) => Cleaned::failed(e.to_string()),
        };
    }
    if !crate::sys::may_remove(&entry.path) {
        return Cleaned::kept(if cfg!(windows) {
            "requires administrator rights"
        } else {
            "requires sudo"
        });
    }
    if entry.path.symlink_metadata().is_err() {
        return Cleaned::default();
    }
    if let Err(refusal) = guard::check(&entry.path) {
        return Cleaned::failed(refusal.to_string());
    }

    let open = now.open.as_ref();
    if now.changed.contains(&entry.path) {
        return Cleaned::kept("changed since it was listed");
    }

    let holder = open.and_then(|open| open.held_under(&entry.path));
    let mut parts_in_use = 0;
    let result = match &holder {
        Some(_) if can_go_in_part(entry) => {
            crate::removal::remove(&entry.path, open).and_then(|left| {
                parts_in_use = left.in_use;
                finish(left)
            })
        }
        Some(holder) => return Cleaned::kept(format!("in use by {}", holder.program)),
        None => {
            let temporary = matches!(
                entry.category,
                Category::SystemJunk | Category::AgentLeftovers | Category::AgentSession
            );
            if temporary && let Some(worker) = open.and_then(|o| o.working_under(&entry.path)) {
                return Cleaned::kept(format!("{} is running in it", worker.program));
            }
            remove(&entry.path)
        }
    };

    let freed = measure_freed(entry);
    if freed > 0 {
        journal::record(entry, freed);
    }
    let still_there = entry.path.symlink_metadata().is_ok();
    Cleaned {
        freed,
        kept: holder.filter(|_| result.is_ok() && still_there).map(|h| {
            format!(
                "{} in use by {}",
                output::plural(parts_in_use, "part", "parts"),
                h.program
            )
        }),
        error: result.err().map(|e| e.to_string()),
    }
}

/// Turn what a removal left behind into an error, unless a program holds it.
fn finish(left: crate::removal::Leftover) -> io::Result<()> {
    match left.first_error {
        None => Ok(()),
        Some((path, e)) => Err(io::Error::new(
            e.kind(),
            format!(
                "{} could not be removed; first {}: {e}",
                output::plural(left.failed, "item", "items"),
                util::tilde_path(&path)
            ),
        )),
    }
}

/// Entries inside another selected entry, then the rest. Cleaning both at once
/// would have two threads deleting the same files.
pub fn nested_first<'a>(
    entries: &[&'a ScannedEntry],
) -> (Vec<&'a ScannedEntry>, Vec<&'a ScannedEntry>) {
    let paths: rustc_hash::FxHashSet<&Path> = entries.iter().map(|e| e.path.as_path()).collect();
    entries.iter().partition(|e| {
        !virtual_entry::is_virtual(&e.path) && e.path.ancestors().skip(1).any(|p| paths.contains(p))
    })
}

fn free_space() -> Option<u64> {
    crate::platform::get_disk_usage(&sysinfo::Disks::new_with_refreshed_list())
        .map(|(_, available)| available)
}

#[allow(clippy::too_many_lines)]
fn delete_entries<'e>(
    entries: &[&'e ScannedEntry],
    total_size: u64,
    archive: bool,
    archive_dir: Option<&Path>,
    config: &Config,
    now: &Circumstances,
) {
    let free_before = free_space();

    let mut skipped: Vec<(&'e ScannedEntry, String)> = Vec::new();
    let (slow_entries, path_entries): (Vec<&'e ScannedEntry>, Vec<&'e ScannedEntry>) = entries
        .iter()
        .partition(|e| virtual_entry::is_virtual(&e.path));
    let slow_entries = if archive {
        // These stand for a command, not a directory: there is nothing to put
        // in a tarball. Running them anyway would delete the very data the user
        // asked to keep a copy of.
        skipped.extend(
            slow_entries
                .into_iter()
                .map(|e| (e, "cannot be archived".to_owned())),
        );
        Vec::new()
    } else {
        slow_entries
    };

    let started = Instant::now();
    let cleaned = AtomicU64::new(0);
    let gone = std::sync::atomic::AtomicUsize::new(0);
    let kept: Mutex<Vec<(&'e ScannedEntry, String)>> = Mutex::new(skipped);
    let errors: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());

    let action = if archive { "Archiving" } else { "Cleaning" };

    let slow_failures = run_slow_operations(&slow_entries, &cleaned, config, now);
    gone.fetch_add(slow_entries.len() - slow_failures, Ordering::Relaxed);

    // Phase 2: parallel filesystem deletions with progress bar
    if !path_entries.is_empty() {
        let bar = ProgressBar::new(path_entries.len() as u64);
        bar.set_style(
            ProgressStyle::with_template(&format!(
                "  {{spinner:.cyan}} {action} {{bar:30.cyan/dim}} {{pos}}/{{len}}  {{wide_msg:.dim}}"
            ))
            .expect("valid template")
            .progress_chars("━╸─"),
        );
        bar.enable_steady_tick(Duration::from_millis(120));

        let clean_one = |entry: &'e ScannedEntry| {
            bar.set_message(util::tilde_path(&entry.path));
            let outcome = clean_entry(entry, config, now, &|path| {
                if archive {
                    archive_path(path, archive_dir)
                } else {
                    delete_path(path)
                }
            });
            let total = cleaned.fetch_add(outcome.freed, Ordering::Relaxed) + outcome.freed;
            if outcome.freed > 0 || (outcome.kept.is_none() && outcome.error.is_none()) {
                gone.fetch_add(1, Ordering::Relaxed);
            }
            if let Some(reason) = outcome.kept {
                if let Ok(mut kept) = kept.lock() {
                    kept.push((entry, reason));
                }
            } else if let Some(error) = outcome.error
                && let Ok(mut errors) = errors.lock()
            {
                errors.push((entry.path.clone(), error));
            }
            bar.set_message(format!(
                "{} / {}",
                util::human_size(total),
                util::human_size(total_size),
            ));
            bar.inc(1);
        };
        let (nested, outer) = nested_first(&path_entries);
        nested.into_par_iter().for_each(clean_one);
        outer.into_par_iter().for_each(clean_one);

        bar.finish_and_clear();
    }

    let cleaned = cleaned.load(Ordering::Relaxed);
    let succeeded = gone.into_inner();
    let kept = kept
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let errors = errors
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let failed = errors.len() + slow_failures;

    for (entry, reason) in &kept {
        println!(
            "  {} {}  {}",
            "–".yellow(),
            virtual_entry::display(&entry.path),
            format!("kept, {reason}").dim()
        );
    }

    let verb = if archive { "Archived" } else { "Freed" };
    println!();
    output::rule();
    println!(
        "  {} {} from {} {}",
        verb.bold(),
        util::human_size(cleaned).green().bold(),
        output::plural(succeeded, "item", "items"),
        format!("· {:.1}s", started.elapsed().as_secs_f64()).dim(),
    );
    if !archive && cleaned > 0 {
        let snapshots = local_snapshot_count();
        if snapshots > 0 {
            println!(
                "  {}",
                format!(
                    "{} kept by {} local Time Machine snapshot{}: free space rises as {} expire{}.",
                    util::human_size(cleaned),
                    snapshots,
                    if snapshots == 1 { "" } else { "s" },
                    if snapshots == 1 { "it" } else { "they" },
                    if snapshots == 1 { "s" } else { "" },
                )
                .yellow()
            );
        }
    }
    // The sum above is what the deleted files occupied. What the disk says is
    // the answer: snapshots, clones and other programs all move it.
    if let (Some(before), Some(after)) = (free_before, free_space()) {
        println!(
            "  {}",
            format!(
                "Free space: {} before, {} now",
                util::human_size(before),
                util::human_size(after)
            )
            .dim()
        );
    }
    if let Some(log) = journal::path() {
        println!(
            "  {}",
            format!("Recorded in {}", util::tilde_path(&log)).dim()
        );
    }

    if !kept.is_empty() {
        println!(
            "  {} {} {}",
            "Kept".yellow(),
            output::plural(kept.len(), "item", "items"),
            "(listed above)".dim()
        );
    }

    if failed > 0 {
        // Slow operations report their failure as they run; only the
        // filesystem deletions, which ran behind a progress bar, are listed here.
        let where_listed = if errors.is_empty() {
            " (listed above)"
        } else {
            ":"
        };
        println!(
            "  {} {}{}",
            "Failed".red(),
            output::plural(failed, "item", "items"),
            where_listed.dim()
        );
        for (path, err) in &errors {
            println!(
                "    {} {}  {}",
                "✗".red(),
                virtual_entry::display(path),
                err.dim()
            );
        }
    }
}

/// Delete a real filesystem entry, together with whatever registers it.
///
/// An Android AVD is a `.avd` payload plus a sibling `.ini` the emulator
/// enumerates it from; removing only the payload leaves a device that lists but
/// cannot launch.
pub fn delete_path(path: &Path) -> io::Result<()> {
    guard::check(path)?;
    finish(crate::removal::remove(path, None)?)?;
    if simulator::is_avd_payload(path) {
        simulator::remove_avd_ini(path);
    }
    Ok(())
}

/// Run slow sequential operations (git gc, docker prune, brew cleanup) with per-item spinners.
///
/// These are external tools with no progress output of their own once their
/// stderr is piped, so the spinner carries the elapsed time: a repack that takes
/// four minutes has to look like work in progress, not like a hang.
fn run_slow_operations(
    entries: &[&ScannedEntry],
    cleaned: &AtomicU64,
    config: &Config,
    now: &Circumstances,
) -> usize {
    if entries.is_empty() {
        return 0;
    }
    println!();
    let mut failures = 0;
    for entry in entries {
        let path_str = entry.path.display().to_string();
        let display = virtual_entry::label(&path_str);

        let spinner = ProgressBar::new_spinner();
        spinner.set_style(
            ProgressStyle::with_template("  {spinner:.cyan} {wide_msg} {elapsed:.dim}")
                .expect("valid template")
                .tick_chars("⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏ "),
        );
        spinner.set_message(display.clone());
        spinner.enable_steady_tick(Duration::from_millis(80));

        let started = Instant::now();
        let outcome = clean_entry(entry, config, now, &delete_path);
        let elapsed = started.elapsed();

        spinner.finish_and_clear();

        if let Some(e) = outcome.error {
            failures += 1;
            println!("  {} {display}  {}", "✗".red(), e.dim());
        } else {
            cleaned.fetch_add(outcome.freed, Ordering::Relaxed);
            println!(
                "  {} {display}  {}",
                "✓".green(),
                format!(
                    "freed {} · {:.1}s",
                    util::human_size(outcome.freed),
                    elapsed.as_secs_f64()
                )
                .dim(),
            );
        }
    }
    failures
}

/// How many bytes went, from what is left of the entry.
fn measure_freed(entry: &ScannedEntry) -> u64 {
    if entry.path.symlink_metadata().is_err() {
        return entry.size;
    }
    entry
        .size
        .saturating_sub(crate::scanner::walker::dir_size_uncached(&entry.path))
}

/// Compress `path` into a .tar.zst (or .tar.gz) archive, then remove it.
///
/// The original goes only once the archive is written, closed and readable
/// again. An archive of the same name is never replaced.
fn archive_path(path: &Path, archive_dir: Option<&Path>) -> io::Result<()> {
    guard::check(path)?;
    let invalid = |what| io::Error::new(io::ErrorKind::InvalidInput, what);
    let name = path.file_name().ok_or_else(|| invalid("no file name"))?;
    let parent = path
        .parent()
        .ok_or_else(|| invalid("no parent directory"))?;
    let dest_dir = archive_dir.unwrap_or(parent);
    if dest_dir.starts_with(path) {
        return Err(invalid("the archive directory is inside what it archives"));
    }
    std::fs::create_dir_all(dest_dir)?;

    let has_zstd = Command::new("zstd")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let extension = if has_zstd { "tar.zst" } else { "tar.gz" };
    let name_text = name.to_string_lossy();
    let archive = (0..1000)
        .map(|n| match n {
            0 => dest_dir.join(format!("{name_text}.{extension}")),
            n => dest_dir.join(format!("{name_text}.{n}.{extension}")),
        })
        .find(|p| p.symlink_metadata().is_err())
        .ok_or_else(|| io::Error::other("too many archives of this name"))?;

    let written = write_archive(parent, name, &archive, has_zstd);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&archive);
        return Err(e);
    }
    delete_path(path)
}

fn write_archive(
    parent: &Path,
    name: &std::ffi::OsStr,
    archive: &Path,
    zstd: bool,
) -> io::Result<()> {
    let compressor = if zstd { "zstd" } else { "gzip" };
    let output = std::fs::File::create_new(archive)?;
    let mut tar = Command::new("tar")
        .arg("-cf")
        .arg("-")
        .arg("-C")
        .arg(parent)
        .arg("--")
        .arg(name)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let tar_output = tar
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("tar has no output"))?;
    let compressed = Command::new(compressor)
        .args(if zstd {
            &["-T0", "-3", "-c"][..]
        } else {
            &["-c"][..]
        })
        .stdin(tar_output)
        .stdout(output.try_clone()?)
        .stderr(Stdio::null())
        .status();
    // tar's own status is the one that says a file could not be read; the
    // compressor is content with whatever arrived.
    let packed = tar.wait()?;
    if !packed.success() {
        return Err(io::Error::other(format!(
            "tar failed ({packed}); original kept"
        )));
    }
    if !compressed?.success() {
        return Err(io::Error::other(format!(
            "{compressor} failed; original kept"
        )));
    }
    output.sync_all()?;
    let intact = Command::new(compressor)
        .args(["-t", "-q"])
        .arg(archive)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !intact.success() {
        return Err(io::Error::other(
            "the archive does not read back; original kept",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(category: Category, safety: SafetyLevel) -> ScannedEntry {
        ScannedEntry {
            path: PathBuf::from("/home/me/x"),
            size: 1,
            category,
            safety,
            description: String::new(),
            item_count: None,
            growth: None,
            owner: crate::owners::Owner::default(),
            in_use: 0,
        }
    }

    #[test]
    fn a_clean_removes_what_it_can_and_survives_what_it_cannot() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cache = tmp.path().join("cache");
        std::fs::create_dir(&cache).expect("cache");
        std::fs::write(cache.join("blob"), vec![0u8; 8192]).expect("blob");

        let mut removable = listed(Category::PackageCache, SafetyLevel::Safe);
        removable.path = cache.clone();
        removable.size = 8192;
        // Not a repository, so the gc fails and is reported, not fatal.
        let mut failing = listed(Category::BuildArtifact, SafetyLevel::Caution);
        failing.path = PathBuf::from(format!("git-gc:{}", tmp.path().join("nope").display()));
        let mut privileged = listed(Category::LogFile, SafetyLevel::Caution);
        privileged.path = PathBuf::from("/usr/lib/acme");

        delete_entries(
            &[&removable, &failing, &privileged],
            8192,
            false,
            None,
            &Config::default(),
            &Circumstances::default(),
        );

        assert!(!cache.exists());
    }

    fn group<'a>(title: &str, entries: &[&'a ScannedEntry]) -> Group<'a> {
        Group {
            title: title.to_owned(),
            entries: entries.to_vec(),
        }
    }

    fn chosen(answer: &str, groups: &[Group<'_>]) -> Vec<(Category, SafetyLevel)> {
        let entries = parse_choice(answer, groups).select(groups);
        entries.iter().map(|e| (e.category, e.safety)).collect()
    }

    #[test]
    fn safe_only_is_decided_per_entry_not_per_group() {
        use Category::{BuildArtifact, Simulator};
        use SafetyLevel::{Caution, Danger, Safe};

        let build = [listed(BuildArtifact, Safe), listed(BuildArtifact, Caution)];
        let sim = [listed(Simulator, Safe), listed(Simulator, Danger)];
        let groups = [
            group("Build", &[&build[0], &build[1]]),
            group("Simulators", &[&sim[0], &sim[1]]),
        ];
        assert_eq!(
            chosen("s", &groups),
            [(BuildArtifact, Safe), (Simulator, Safe)]
        );
        assert_eq!(
            chosen(" C ", &groups),
            [
                (BuildArtifact, Safe),
                (BuildArtifact, Caution),
                (Simulator, Safe)
            ]
        );
    }

    #[test]
    fn numbers_and_ranges_select_groups_and_ignore_what_is_out_of_range() {
        use Category::{BuildArtifact, Docker, Simulator};

        let entries = [BuildArtifact, Simulator, Docker].map(|c| listed(c, SafetyLevel::Safe));
        let groups = [
            group("one", &[&entries[0]]),
            group("two", &[&entries[1]]),
            group("three", &[&entries[2]]),
        ];
        let categories = |answer: &str| -> Vec<Category> {
            chosen(answer, &groups)
                .into_iter()
                .map(|(c, _)| c)
                .collect()
        };
        assert_eq!(categories("1, 3-9"), [BuildArtifact, Docker]);
        assert_eq!(categories("2"), [Simulator]);
        assert_eq!(parse_choice("0,42,x", &groups), Choice::Cancel);
        assert_eq!(parse_choice("", &groups), Choice::Cancel);
        assert_eq!(categories("all").len(), 3);
    }

    #[test]
    fn deleting_an_avd_payload_takes_its_registering_ini_too() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();

        std::fs::create_dir(dir.join("Pixel_7.avd")).expect("avd dir");
        std::fs::write(dir.join("Pixel_7.avd/userdata.img"), b"x").expect("payload");
        std::fs::write(dir.join("Pixel_7.ini"), "path=/somewhere\n").expect("ini");

        std::fs::create_dir(dir.join("Keep_Me.avd")).expect("other avd");
        std::fs::write(dir.join("Keep_Me.ini"), "path=/elsewhere\n").expect("other ini");

        delete_path(&dir.join("Pixel_7.avd")).expect("delete");

        assert!(!dir.join("Pixel_7.avd").exists());
        // An orphaned .ini makes the emulator list an AVD that cannot launch.
        assert!(!dir.join("Pixel_7.ini").exists());
        assert!(dir.join("Keep_Me.avd").exists());
        assert!(dir.join("Keep_Me.ini").exists());
    }

    #[test]
    fn an_archive_replaces_a_file_or_directory_only_once_it_reads_back() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("project");
        std::fs::create_dir(&dir).expect("dir");
        std::fs::write(dir.join("notes"), b"keep").expect("notes");
        let file = tmp.path().join("disk.img");
        std::fs::write(&file, b"image").expect("file");
        let store = tmp.path().join("archives");

        archive_path(&dir, Some(&store)).expect("archive dir");
        archive_path(&file, Some(&store)).expect("archive file");

        assert!(!dir.exists() && !file.exists());
        assert_eq!(std::fs::read_dir(&store).expect("store").count(), 2);

        // The same name again gets a name of its own.
        std::fs::write(&file, b"another").expect("file");
        archive_path(&file, Some(&store)).expect("archive again");
        assert_eq!(std::fs::read_dir(&store).expect("store").count(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn a_tree_tar_cannot_read_is_kept() {
        use std::os::unix::fs::PermissionsExt;

        if crate::sys::is_superuser() {
            return;
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("project");
        std::fs::create_dir(&dir).expect("dir");
        std::fs::write(dir.join("secret"), b"only copy").expect("file");
        std::fs::set_permissions(dir.join("secret"), std::fs::Permissions::from_mode(0o000))
            .expect("chmod");

        assert!(archive_path(&dir, None).is_err());
        assert!(dir.join("secret").exists());
        assert!(!tmp.path().join("project.tar.zst").exists());
        assert!(!tmp.path().join("project.tar.gz").exists());
    }

    #[test]
    fn what_changed_after_it_was_listed_is_kept_and_its_parts_do_not_count() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let scratch = |name: &str| {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(dir.join("build")).expect("dir");
            std::fs::write(dir.join("build/out"), vec![1u8; 8192]).expect("file");
            let mut entry = listed(Category::AgentLeftovers, SafetyLevel::Danger);
            entry.path = dir;
            entry
        };
        let (idle, written, cache) = (scratch("idle"), scratch("written"), scratch("cache"));
        let mut part = listed(Category::AgentLeftovers, SafetyLevel::Caution);
        part.path = idle.path.join("build");
        let cache = ScannedEntry {
            category: Category::AppCache,
            safety: SafetyLevel::Safe,
            ..cache
        };

        std::thread::sleep(Duration::from_millis(1100));
        let seen_at = SystemTime::now();
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(written.path.join("build/new"), b"work").expect("file");
        std::fs::write(cache.path.join("build/new"), b"more").expect("file");

        let entries = [&idle, &part, &written, &cache];
        let now = Circumstances::before(&entries, seen_at);
        delete_entries(&entries, 0, false, None, &Config::default(), &now);

        assert!(!idle.path.exists());
        assert!(written.path.join("build/new").exists());
        assert!(!cache.path.exists(), "a cache is one however full");
    }

    #[test]
    fn danger_is_left_out_unless_asked_for() {
        let danger = listed(Category::Trash, SafetyLevel::Danger);
        let caution = listed(Category::Docker, SafetyLevel::Caution);
        let entries = [danger, caution];
        assert_eq!(held_back(&entries, SafetyLevel::Caution).len(), 1);
        assert_eq!(held_back(&entries, SafetyLevel::Safe).len(), 2);
        assert!(held_back(&entries, SafetyLevel::Danger).is_empty());
    }

    #[test]
    fn a_selection_inside_another_is_cleaned_first() {
        let mut outer = listed(Category::PackageCache, SafetyLevel::Caution);
        outer.path = PathBuf::from("/c/tool");
        let mut inner = listed(Category::PackageCache, SafetyLevel::Safe);
        inner.path = PathBuf::from("/c/tool/downloads");
        let (nested, rest) = nested_first(&[&outer, &inner]);
        assert_eq!(nested[0].path, inner.path);
        assert_eq!(rest[0].path, outer.path);
    }

    #[test]
    fn deleting_a_plain_cache_dir_leaves_siblings_alone() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();

        std::fs::create_dir(dir.join("Cache")).expect("cache dir");
        std::fs::write(dir.join("Cache.ini"), "not an avd\n").expect("lookalike");

        delete_path(&dir.join("Cache")).expect("delete");

        assert!(!dir.join("Cache").exists());
        assert!(dir.join("Cache.ini").exists());
    }
}
