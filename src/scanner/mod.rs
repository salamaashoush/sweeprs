pub mod cli_cache;
pub mod disk_map;
pub mod entry;
pub mod project_index;
pub mod tree;
pub mod walker;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread;
use std::time::{Instant, SystemTime};

use anyhow::Result;
use indicatif::{ProgressBar, ProgressStyle};

use crate::config::Config;
use crate::history::History;
use crate::platform;
pub use crate::rules::ScanUpdate;
use crate::rules::{self, ScanProgress};
use crate::util;

use entry::{Category, ScanResult};

/// Spawn a background thread that updates a spinner with scan progress.
/// Returns a `JoinHandle` that should be joined after scanning completes.
fn spawn_progress_ticker(
    progress: Arc<ScanProgress>,
    spinner: ProgressBar,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        loop {
            let phase = progress.phase.load(Ordering::Acquire);
            let done = progress.rules_done.load(Ordering::Relaxed);
            let total = progress.rules_total.load(Ordering::Relaxed);
            let bytes = progress.bytes_found.load(Ordering::Relaxed);
            let items = progress.items_found.load(Ordering::Relaxed);

            match phase {
                0 => {
                    spinner.set_message("Preparing: docker, brew, rustup, project index");
                }
                _ => {
                    if total > 0 {
                        let current = progress.current_rule.lock().map_or_default(|n| n.clone());
                        spinner.set_message(format!(
                            "Scanning {done}/{total} rules · {items} found · {} · {current}",
                            util::human_size(bytes),
                        ));
                    }
                }
            }

            if phase >= 1 && done >= total {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(80));
        }
    })
}

fn new_scan_spinner() -> ProgressBar {
    let spinner = ProgressBar::new_spinner();
    spinner.set_style(
        ProgressStyle::with_template("{spinner:.cyan} {wide_msg} {elapsed:.dim}")
            .expect("valid template")
            .tick_chars("⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏"),
    );
    spinner.set_message("Starting scan...");
    spinner.enable_steady_tick(std::time::Duration::from_millis(80));
    spinner
}

/// Configure rayon's global thread pool from the user's `scan.threads` setting.
/// If non-zero, limits the thread pool to that many threads.
/// Must be called before any rayon parallel iteration.
fn configure_thread_pool(config: &Config) {
    let threads = config.scan.threads;
    if threads > 0 {
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build_global();
    }
}

/// Run `scan` while the disk summary is read beside it.
///
/// The full summary walks `/Applications` and the iCloud folders, as long as
/// many rules take; it shares nothing with them, so it need not wait for them.
fn with_disk_info<T: Send>(
    full: bool,
    scan: impl FnOnce() -> T + Send,
) -> (T, Result<entry::DiskInfo>) {
    thread::scope(|s| {
        let disk = s.spawn(move || {
            crate::rules::timed_phase("disk summary", || {
                if full {
                    platform::get_disk_info()
                } else {
                    platform::get_disk_info_fast()
                }
            })
        });
        let value = scan();
        let disk_info = disk
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("disk summary panicked")));
        (value, disk_info)
    })
}

/// Tell whose everything in `result` is and how it differs from earlier scans,
/// and keep it for later ones.
pub fn conclude(
    result: &mut ScanResult,
    categories: Option<&[Category]>,
    since: Option<SystemTime>,
) {
    crate::rules::timed_phase("owners", || crate::owners::assign(&mut result.entries));
    if let Some(mut history) = History::open() {
        history.compare(result, since);
        history.record(result, categories);
    }
}

/// Scan `categories`, or everything enabled when there are none named.
///
/// The disk summary comes with its slow parts (iCloud, installed apps) only for
/// a full scan. A machine whose disk cannot be read is still scanned.
///
/// Growth is told since `since`, and the result becomes part of the history.
pub fn scan(
    config: &Config,
    categories: Option<&[Category]>,
    since: Option<SystemTime>,
    show_progress: bool,
) -> ScanResult {
    configure_thread_pool(config);
    let progress = Arc::new(ScanProgress::new());
    let display = show_progress.then(|| {
        let spinner = new_scan_spinner();
        let ticker = spawn_progress_ticker(Arc::clone(&progress), spinner.clone());
        (spinner, ticker)
    });

    let scanned_at = SystemTime::now();
    let start = Instant::now();
    let (mut result, disk_info) = with_disk_info(categories.is_none(), || {
        rules::scan(categories, config, &progress)
    });
    result.scan_duration_secs = Some(start.elapsed().as_secs_f64());
    result.disk_info = disk_info.ok();
    result.scanned_at = Some(scanned_at);
    conclude(&mut result, categories, since);

    if let Some((spinner, ticker)) = display {
        let _ = ticker.join();
        spinner.finish_and_clear();
    }
    result
}

pub fn scan_all_streaming(config: &Config, tx: &mpsc::Sender<ScanUpdate>) {
    configure_thread_pool(config);
    let start = Instant::now();
    let ((), disk_info) = with_disk_info(true, || rules::scan_streaming(config, tx));
    let disk_info = disk_info.ok();
    let _ = tx.send(ScanUpdate::Finished {
        duration_secs: start.elapsed().as_secs_f64(),
        disk_info,
    });
}
