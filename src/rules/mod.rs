pub mod agent_leftovers;
pub mod agent_sessions;
pub mod ai_tools;
pub mod brew;
pub mod build;
pub mod chromium;
pub mod conda;
pub mod containers;
pub mod contents;
pub mod core_dumps;
pub mod docker;
pub mod downloads;
#[cfg(target_os = "macos")]
pub mod ds_store;
pub mod duplicates;
pub mod empty_dirs;
pub mod generic_caches;
pub mod git_data;
pub mod gitignored;
#[cfg(unix)]
pub mod held_space;
pub mod ide;
pub mod known_dirs;
pub mod large_files;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod llm;
pub mod logs;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "macos")]
pub mod macos_extra;
pub mod mobile;
pub mod orphan_detection;
pub mod project_caches;
pub mod pycache;
pub mod simulator;
pub mod stale_project;
#[cfg(target_os = "macos")]
pub mod system;
pub mod tagged_caches;
pub mod temp;
pub mod test_artifacts;
pub mod toolchain;
pub mod trash;
pub mod virtualization;
#[cfg(windows)]
pub mod windows;

use std::path::PathBuf;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;

use crate::config::Config;
use crate::scanner::entry::{Category, DiskInfo, SafetyLevel, ScanResult, ScannedEntry};

pub enum ScanUpdate {
    Started {
        rules_total: usize,
    },
    RuleComplete {
        rule_name: &'static str,
        entries: Vec<ScannedEntry>,
    },
    Finished {
        duration_secs: f64,
        disk_info: Option<DiskInfo>,
    },
}

pub struct ScanProgress {
    pub rules_done: AtomicUsize,
    pub rules_total: AtomicUsize,
    pub bytes_found: AtomicU64,
    pub items_found: AtomicUsize,
    pub current_rule: std::sync::Mutex<String>,
    /// 0 = warming caches, 1 = scanning rules, 2 = collecting disk info
    pub phase: AtomicUsize,
}

impl ScanProgress {
    pub fn new() -> Self {
        Self {
            rules_done: AtomicUsize::new(0),
            rules_total: AtomicUsize::new(0),
            bytes_found: AtomicU64::new(0),
            items_found: AtomicUsize::new(0),
            current_rule: std::sync::Mutex::new(String::new()),
            phase: AtomicUsize::new(0),
        }
    }
}

pub trait CleanupRule: Send + Sync {
    #[allow(dead_code)]
    fn name(&self) -> &'static str;
    fn category(&self) -> Category;
    fn scan(&self, config: &Config) -> Vec<ScannedEntry>;
}

static RULES: LazyLock<Vec<Box<dyn CleanupRule>>> = LazyLock::new(|| {
    let mut rules: Vec<Box<dyn CleanupRule>> = Vec::new();
    rules.extend(known_dirs::rules());
    rules.extend(brew::rules());
    rules.extend(build::rules());
    rules.extend(git_data::rules());
    rules.extend(gitignored::rules());
    rules.extend(ide::rules());
    rules.extend(toolchain::rules());
    rules.extend(docker::rules());
    rules.extend(logs::rules());
    rules.extend(trash::rules());
    rules.extend(downloads::rules());
    rules.extend(large_files::rules());
    rules.extend(duplicates::rules());
    #[cfg(target_os = "macos")]
    rules.extend(macos::rules());
    #[cfg(target_os = "macos")]
    rules.extend(macos_extra::rules());
    #[cfg(target_os = "linux")]
    rules.extend(linux::rules());
    #[cfg(target_os = "macos")]
    rules.extend(system::rules());
    rules.extend(temp::rules());
    rules.extend(mobile::rules());
    rules.extend(conda::rules());
    rules.extend(pycache::rules());
    rules.extend(containers::rules());
    rules.extend(llm::rules());
    rules.extend(test_artifacts::rules());
    rules.extend(project_caches::rules());
    rules.extend(core_dumps::rules());
    rules.extend(chromium::rules());
    rules.extend(tagged_caches::rules());
    rules.extend(virtualization::rules());
    rules.extend(simulator::rules());
    rules.extend(ai_tools::rules());
    rules.extend(agent_sessions::rules());
    rules.push(Box::new(agent_leftovers::AgentLeftoversRule));
    #[cfg(unix)]
    rules.push(Box::new(held_space::HeldSpaceRule));
    #[cfg(windows)]
    rules.extend(windows::rules());
    rules.extend(generic_caches::rules());
    rules.extend(orphan_detection::rules());
    #[cfg(target_os = "macos")]
    rules.extend(ds_store::rules());
    rules.extend(empty_dirs::rules());
    rules.extend(stale_project::rules());
    rules
});

/// Categories whose rules read the project index.
const PROJECT_INDEX_CATEGORIES: &[Category] = &[
    Category::Toolchain,
    Category::BuildArtifact,
    Category::InstalledDeps,
    Category::StaleProject,
    Category::AgentSession,
    Category::SystemJunk,
];

/// Categories whose rules read a command's output.
const CLI_CACHE_CATEGORIES: &[Category] = &[
    Category::Docker,
    Category::Toolchain,
    Category::PackageCache,
    Category::Simulator,
    Category::LlmModels,
];

/// Run `scan` while the shared caches warm up beside it.
///
/// Everything the last scan remembered about the machine is dropped first.
/// Rules that need neither cache start at once instead of waiting for the
/// slowest prefetched command; a rule that needs one blocks until it is ready.
fn with_warm_caches<T: Send>(
    (need_cli, need_project): (bool, bool),
    config: &Config,
    scan: impl FnOnce() -> T + Send,
) -> T {
    crate::scanner::disk_map::begin();
    crate::scanner::cli_cache::reset();
    crate::scanner::project_index::reset(&config.scan.project_roots);

    std::thread::scope(|s| {
        if need_cli {
            s.spawn(|| {
                timed_phase("CLI prefetch", crate::scanner::cli_cache::prefetch);
            });
        }
        if need_project {
            s.spawn(|| {
                timed_phase("project index", crate::scanner::project_index::current);
            });
        }
        let result = scan();
        crate::scanner::tree::persist();
        if let Some(map) = crate::scanner::disk_map::current() {
            timed_phase("save disk map", || map.save());
        }
        result
    })
}

fn caches_needed_for(categories: &[Category]) -> (bool, bool) {
    (
        categories.iter().any(|c| CLI_CACHE_CATEGORIES.contains(c)),
        categories
            .iter()
            .any(|c| PROJECT_INDEX_CATEGORIES.contains(c)),
    )
}

/// Run one rule. A rule that panics loses its own results, not the scan's.
fn scan_rule(rule: &dyn CleanupRule, config: &Config) -> Vec<ScannedEntry> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rule.scan(config))).unwrap_or_default()
}

/// Collapse entries that overlap on disk so the reported total is the space a
/// clean would actually return.
///
/// Rules are written independently and several of them legitimately look at
/// overlapping roots -- `~/.gradle/caches` is both a package cache and build
/// output, a gitignored `dist/` is also a stale-project build dir. Counting both
/// inflates the headline figure by whatever the overlap is worth.
///
/// An entry nested inside another is dropped, because cleaning the outer one
/// removes it too. The exception is an outer entry that is *less* safe than the
/// inner one: there, dropping the inner entry would push the user towards the
/// riskier action to reclaim the same bytes, so both are kept and the inner size
/// is deducted from the outer.
///
/// An `Error` entry on a real path is a rule refusing to let that path go (an
/// agent worktree holding unpushed work). It is never absorbed, and any other
/// entry at that path or above it is dropped, since cleaning it would delete
/// what the refusal protects.
pub fn deduplicate_entries(mut entries: Vec<ScannedEntry>) -> Vec<ScannedEntry> {
    let refused: Vec<PathBuf> = entries
        .iter()
        .filter(|e| e.safety == SafetyLevel::Error && !crate::virtual_entry::is_virtual(&e.path))
        .map(|e| e.path.clone())
        .collect();
    if !refused.is_empty() {
        entries.retain(|e| {
            e.safety == SafetyLevel::Error || !refused.iter().any(|kept| kept.starts_with(&e.path))
        });
    }

    entries.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.safety.cmp(&b.safety))
            .then_with(|| b.size.cmp(&a.size))
    });
    // Equal paths are adjacent and sorted safest-first, so the survivor is the
    // one that lets the user reclaim those bytes at the lowest risk. It inherits
    // what the other rule had to say -- "Stale: signer (412 days)" is the reason
    // to act on a `target/` that would otherwise read as routine build output.
    entries.dedup_by(|later, earlier| {
        if later.path != earlier.path {
            return false;
        }
        if !earlier.description.contains(later.description.as_str()) {
            earlier.description = format!("{} | {}", earlier.description, later.description);
        }
        true
    });

    let mut kept: Vec<ScannedEntry> = Vec::with_capacity(entries.len());
    // Indices into `kept` forming the chain of ancestors of the current entry.
    let mut ancestors: Vec<usize> = Vec::new();

    for entry in entries {
        if entry.safety == SafetyLevel::Error || crate::virtual_entry::is_virtual(&entry.path) {
            kept.push(entry);
            continue;
        }

        while ancestors
            .last()
            .is_some_and(|&i| !entry.path.starts_with(&kept[i].path))
        {
            ancestors.pop();
        }

        if let Some(&parent) = ancestors.last() {
            if kept[parent].safety <= entry.safety {
                // Deleting the outer entry deletes this one too, so it cannot
                // stay safer than what it holds. Large files and duplicates
                // are Danger for want of knowing better, which the rule that
                // offers the directory around them does.
                if entry.safety == SafetyLevel::Danger
                    && !matches!(entry.category, Category::LargeFile | Category::Duplicate)
                {
                    kept[parent].safety = SafetyLevel::Danger;
                }
                continue;
            }
            kept[parent].size = kept[parent].size.saturating_sub(entry.size);
        }

        ancestors.push(kept.len());
        kept.push(entry);
    }

    kept
}

/// Deduplicate a rule sweep and total up what is left.
fn finalize(entries: Vec<ScannedEntry>, config: &Config) -> ScanResult {
    let entries = deduplicate_entries(drop_protected(entries, config));
    let total_size = entries.iter().map(|e| e.size).sum();
    ScanResult {
        entries,
        total_size,
        disk_info: None,
        scan_duration_secs: None,
        scanned_at: None,
        compared_with: None,
    }
}

/// Drop entries the cleaner would refuse, so a scan never offers what a clean
/// cannot do, and everything the user excluded, for every caller alike.
///
/// A pattern that does not parse excludes nothing; `Config::load` rejects one
/// before a scan gets here.
fn drop_protected(mut entries: Vec<ScannedEntry>, config: &Config) -> Vec<ScannedEntry> {
    let excludes =
        crate::filter::PathExcludes::new(&config.general.global_excludes).unwrap_or_default();
    entries.retain(|entry| {
        if excludes.covers(&entry.path) {
            return false;
        }
        if crate::virtual_entry::is_virtual(&entry.path) {
            return true;
        }
        match crate::guard::check(&entry.path) {
            Ok(()) => true,
            Err(refusal) => {
                if profiling_enabled() {
                    eprintln!("dropped ({}): {refusal}", entry.description);
                }
                false
            }
        }
    });
    entries
}

/// Set `SWEEPRS_PROFILE=1` to print how long each rule took, slowest first.
///
/// Scan time is dominated by a handful of rules walking dense trees, and which
/// ones those are depends entirely on what the machine has on it.
pub fn profiling_enabled() -> bool {
    std::env::var_os("SWEEPRS_PROFILE").is_some_and(|v| v != "0")
}

/// Run one scan phase, reporting its time under `SWEEPRS_PROFILE`.
///
/// The cache warm-up before the rules and the disk summary after them are part
/// of what the user waits for, so a profile of the rules alone misplaces the time.
pub fn timed_phase<T>(label: &str, phase: impl FnOnce() -> T) -> T {
    if !profiling_enabled() {
        return phase();
    }
    let start = std::time::Instant::now();
    let value = phase();
    eprintln!("  {:>8.2}s  phase: {label}", start.elapsed().as_secs_f64());
    value
}

fn run_rules(
    rules: &[&dyn CleanupRule],
    config: &Config,
    progress: &ScanProgress,
) -> Vec<ScannedEntry> {
    use rayon::prelude::*;

    let profile = profiling_enabled();
    let timings: std::sync::Mutex<Vec<(std::time::Duration, &'static str, usize)>> =
        std::sync::Mutex::new(Vec::new());

    let entries: Vec<ScannedEntry> = rules
        .par_iter()
        .flat_map(|rule| {
            if let Ok(mut name) = progress.current_rule.lock() {
                *name = rule.name().to_string();
            }

            let started = std::time::Instant::now();
            let found = scan_rule(*rule, config);
            if profile && let Ok(mut timings) = timings.lock() {
                timings.push((started.elapsed(), rule.name(), found.len()));
            }

            let rule_bytes: u64 = found.iter().map(|e| e.size).sum();
            progress
                .bytes_found
                .fetch_add(rule_bytes, Ordering::Relaxed);
            progress
                .items_found
                .fetch_add(found.len(), Ordering::Relaxed);
            progress.rules_done.fetch_add(1, Ordering::Release);
            found
        })
        .collect();

    if profile && let Ok(mut timings) = timings.lock() {
        timings.sort_by_key(|(elapsed, _, _)| std::cmp::Reverse(*elapsed));
        eprintln!("rule timings (slowest first):");
        for (elapsed, name, count) in timings.iter() {
            eprintln!("  {:>8.2}s  {name} ({count} items)", elapsed.as_secs_f64());
        }
    }

    entries
}

/// The rules of `categories`, or of every enabled category.
fn rules_for(categories: Option<&[Category]>, config: &Config) -> Vec<&'static dyn CleanupRule> {
    RULES
        .iter()
        .map(Box::as_ref)
        .filter(|rule| match categories {
            Some(named) => named.contains(&rule.category()),
            None => config.is_category_enabled(rule.category()),
        })
        .collect()
}

pub fn scan(
    categories: Option<&[Category]>,
    config: &Config,
    progress: &ScanProgress,
) -> ScanResult {
    let rules = rules_for(categories, config);
    progress.rules_total.store(rules.len(), Ordering::Release);
    progress.phase.store(1, Ordering::Release);
    let needed = categories.map_or((true, true), caches_needed_for);
    with_warm_caches(needed, config, || {
        finalize(run_rules(&rules, config, progress), config)
    })
}

/// Scan everything enabled, reporting each rule's findings as it finishes.
/// Overlaps are for the receiver to resolve once all have.
pub fn scan_streaming(config: &Config, tx: &mpsc::Sender<ScanUpdate>) {
    use rayon::prelude::*;

    let rules = rules_for(None, config);
    let _ = tx.send(ScanUpdate::Started {
        rules_total: rules.len(),
    });
    with_warm_caches((true, true), config, || {
        rules.par_iter().for_each_with(tx.clone(), |tx, rule| {
            let _ = tx.send(ScanUpdate::RuleComplete {
                rule_name: rule.name(),
                entries: drop_protected(scan_rule(*rule, config), config),
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, size: u64, safety: SafetyLevel) -> ScannedEntry {
        ScannedEntry::new(
            PathBuf::from(path),
            size,
            Category::PackageCache,
            safety,
            path.to_owned(),
        )
    }

    fn paths(entries: &[ScannedEntry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| e.path.display().to_string())
            .collect()
    }

    #[test]
    fn a_nested_entry_is_not_counted_twice() {
        let kept = deduplicate_entries(vec![
            entry("/home/me/.gradle/caches", 900, SafetyLevel::Safe),
            entry("/home/me/.gradle/caches/modules-2", 400, SafetyLevel::Safe),
        ]);
        assert_eq!(paths(&kept), ["/home/me/.gradle/caches"]);
        assert_eq!(kept.iter().map(|e| e.size).sum::<u64>(), 900);
    }

    #[test]
    fn the_same_path_from_two_rules_survives_at_its_safest() {
        let kept = deduplicate_entries(vec![
            entry("/home/me/proj/dist", 100, SafetyLevel::Caution),
            entry("/home/me/proj/dist", 100, SafetyLevel::Safe),
        ]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].safety, SafetyLevel::Safe);
    }

    #[test]
    fn a_safe_child_of_a_riskier_parent_stays_reachable() {
        // Deleting the whole toolchain dir is Caution; its download cache is not.
        // Collapsing them would make the user take the risky action for those bytes.
        let kept = deduplicate_entries(vec![
            entry("/home/me/.mise", 1000, SafetyLevel::Caution),
            entry("/home/me/.mise/downloads", 250, SafetyLevel::Safe),
        ]);
        assert_eq!(paths(&kept), ["/home/me/.mise", "/home/me/.mise/downloads"]);
        assert_eq!(kept.iter().map(|e| e.size).sum::<u64>(), 1000);
    }

    #[test]
    fn a_safe_directory_holding_something_irreplaceable_is_not_safe() {
        let mut session = entry("/cache/tool/sessions", 40, SafetyLevel::Danger);
        session.category = Category::AgentSession;
        let mut video = entry("/cache/other/big.mov", 40, SafetyLevel::Danger);
        video.category = Category::LargeFile;
        let kept = deduplicate_entries(vec![
            entry("/cache/tool", 100, SafetyLevel::Safe),
            session,
            entry("/cache/other", 100, SafetyLevel::Safe),
            video,
        ]);
        assert_eq!(paths(&kept), ["/cache/other", "/cache/tool"]);
        assert_eq!(kept[0].safety, SafetyLevel::Safe);
        assert_eq!(kept[1].safety, SafetyLevel::Danger);
    }

    struct PanickingRule;

    impl CleanupRule for PanickingRule {
        fn name(&self) -> &'static str {
            "panics"
        }
        fn category(&self) -> Category {
            Category::AppCache
        }
        fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
            panic!("a rule met something it did not expect")
        }
    }

    #[test]
    fn a_panicking_rule_does_not_take_the_scan_with_it() {
        assert!(scan_rule(&PanickingRule, &Config::default()).is_empty());
    }

    #[test]
    fn a_sibling_sharing_a_name_prefix_is_left_alone() {
        let kept = deduplicate_entries(vec![
            entry("/home/me/cache", 10, SafetyLevel::Safe),
            entry("/home/me/cache-old", 20, SafetyLevel::Safe),
        ]);
        assert_eq!(kept.len(), 2);
    }

    #[test]
    fn deeply_nested_entries_collapse_into_the_outermost() {
        let kept = deduplicate_entries(vec![
            entry("/a", 100, SafetyLevel::Safe),
            entry("/a/b", 50, SafetyLevel::Safe),
            entry("/a/b/c", 25, SafetyLevel::Safe),
            entry("/z", 5, SafetyLevel::Safe),
        ]);
        assert_eq!(paths(&kept), ["/a", "/z"]);
    }

    #[test]
    fn virtual_entries_never_absorb_or_get_absorbed() {
        let kept = deduplicate_entries(vec![
            entry("git-gc:/home/me/proj", 100, SafetyLevel::Caution),
            entry("git-gc:/home/me/proj/nested", 50, SafetyLevel::Caution),
        ]);
        assert_eq!(kept.len(), 2);
    }

    #[test]
    fn a_refusal_is_never_absorbed_and_vetoes_what_would_delete_it() {
        let kept = deduplicate_entries(vec![
            entry("/home/me/.cursor/worktrees", 900, SafetyLevel::Safe),
            entry("/home/me/.cursor/worktrees/app/wip", 0, SafetyLevel::Error),
            entry(
                "/home/me/.cursor/worktrees/app/wip",
                500,
                SafetyLevel::Caution,
            ),
            entry("/home/me/.cursor/worktrees-old", 10, SafetyLevel::Safe),
        ]);
        assert_eq!(
            paths(&kept),
            [
                "/home/me/.cursor/worktrees/app/wip",
                "/home/me/.cursor/worktrees-old"
            ]
        );
        assert_eq!(kept[0].safety, SafetyLevel::Error);
    }
}
