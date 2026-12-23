//! How large everything was at earlier scans.
//!
//! A size is written down when it changes, so a year of scans of things that
//! stay as they are costs one row each. What a thing weighed at some moment is
//! the last row at or before it.
//!
//! Not everything a scan does not list is gone. Docker may be off, or a
//! directory in use and kept back. Only a path that is no longer there counts as
//! nothing; anything else keeps its last known size until it is seen again.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use rusqlite::{Connection, params};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::scanner::entry::{Category, Comparison, SafetyLevel, ScanResult, ScannedEntry};
use crate::store;
use crate::virtual_entry;

/// What a scan is compared with when nothing else is asked for.
const COMPARE_WITH: Duration = Duration::from_hours(7 * 24);

/// Rows older than this go, except the last one of each thing.
const KEEP_FOR: Duration = Duration::from_hours(365 * 24);

/// Changes below both of these are not written down.
const LEAST_CHANGE: u64 = 1_048_576;
const LEAST_SHARE: u64 = 100;

const SCHEMA_VERSION: i64 = 1;

pub struct History {
    db: Connection,
}

impl History {
    pub fn open() -> Option<Self> {
        // Tests scan too, and theirs must not end up in the user's history.
        if cfg!(test) {
            return None;
        }
        Self::open_at(&dirs::data_dir()?.join("sweeprs").join("history.db")).ok()
    }

    fn open_at(path: &Path) -> rusqlite::Result<Self> {
        let db = store::open(path)?;
        if store::version(&db)? == 0 {
            db.execute_batch(&format!(
                "BEGIN IMMEDIATE;
                 CREATE TABLE IF NOT EXISTS observed (
                   path TEXT NOT NULL,
                   at INTEGER NOT NULL,
                   size INTEGER NOT NULL,
                   PRIMARY KEY (path, at)
                 ) WITHOUT ROWID;
                 CREATE TABLE IF NOT EXISTS watched (
                   category TEXT PRIMARY KEY,
                   since INTEGER NOT NULL
                 ) WITHOUT ROWID;
                 PRAGMA user_version = {SCHEMA_VERSION};
                 COMMIT;"
            ))?;
        }
        Ok(Self { db })
    }

    /// Fill in how much each entry of `result` grew since `since`, or since a
    /// week ago.
    pub fn compare(&self, result: &mut ScanResult, since: Option<SystemTime>) {
        let now = result.scanned_at.unwrap_or_else(SystemTime::now);
        let wanted = since.unwrap_or(now - COMPARE_WITH);
        let _ = self.compare_with(result, wanted);
    }

    fn compare_with(&self, result: &mut ScanResult, wanted: SystemTime) -> rusqlite::Result<()> {
        let watched: FxHashMap<String, i64> = self
            .db
            .prepare("SELECT category, since FROM watched")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let Some(first) = watched.values().copied().min() else {
            return Ok(());
        };
        // What is asked about may lie before the first scan there was.
        let at = store::seconds(wanted).max(first);
        let before: FxHashMap<String, u64> = self
            .db
            .prepare("SELECT path, size, MAX(at) FROM observed WHERE at <= ?1 GROUP BY path")?
            .query_map([at], |row| Ok((row.get(0)?, store::unsigned(row.get(1)?))))?
            .collect::<rusqlite::Result<_>>()?;

        let parts = holding_others(&result.entries);
        for entry in &mut result.entries {
            if !is_followed(entry) || parts.contains(&entry.path) {
                continue;
            }
            let known = before.get(entry.path.to_string_lossy().as_ref()).copied();
            // Something not seen then was not there, if anyone was looking.
            let looked = watched
                .get(entry.category.arg())
                .is_some_and(|since| *since <= at);
            entry.growth = known
                .or(looked.then_some(0))
                .map(|then| store::signed(entry.size) - store::signed(then));
        }
        result.compared_with = Some(Comparison {
            at: UNIX_EPOCH + Duration::from_secs(store::unsigned(at)),
            is_first_scan: at > store::seconds(wanted),
        });
        Ok(())
    }

    /// Write down what `result` found in `categories`, or in all of them.
    pub fn record(&mut self, result: &ScanResult, categories: Option<&[Category]>) {
        let _ = self.write(result, categories);
    }

    fn write(
        &mut self,
        result: &ScanResult,
        categories: Option<&[Category]>,
    ) -> rusqlite::Result<()> {
        let at = result.scanned_at.unwrap_or_else(SystemTime::now);
        let now = store::seconds(at);
        let tx = self.db.transaction()?;
        {
            let mut last: FxHashMap<String, u64> = tx
                .prepare("SELECT path, size, MAX(at) FROM observed GROUP BY path")?
                .query_map([], |row| Ok((row.get(0)?, store::unsigned(row.get(1)?))))?
                .collect::<rusqlite::Result<_>>()?;
            let mut insert =
                tx.prepare("INSERT OR REPLACE INTO observed (path, at, size) VALUES (?1, ?2, ?3)")?;
            let parts = holding_others(&result.entries);
            for entry in result.entries.iter().filter(|e| is_followed(e)) {
                let path = entry.path.to_string_lossy();
                if parts.contains(&entry.path) {
                    last.remove(path.as_ref());
                    continue;
                }
                let known = last.remove(path.as_ref());
                if known.is_none_or(|known| is_change(known, entry.size)) {
                    insert.execute(params![path, now, store::signed(entry.size)])?;
                }
            }
            for (path, size) in last {
                let place = PathBuf::from(&path);
                if size > 0
                    && !virtual_entry::is_virtual(&place)
                    && place.symlink_metadata().is_err_and(|e| is_gone(&e))
                {
                    insert.execute(params![path, now, 0])?;
                }
            }
            let mut watch = tx.prepare(
                "INSERT INTO watched (category, since) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
            )?;
            for category in categories.unwrap_or(Category::ALL) {
                watch.execute(params![category.arg(), now])?;
            }
            tx.execute(
                "DELETE FROM observed WHERE at < ?1 AND EXISTS (
                   SELECT 1 FROM observed AS later
                   WHERE later.path = observed.path AND later.at > observed.at
                     AND later.at < ?1)",
                [store::seconds(at - KEEP_FOR)],
            )?;
        }
        tx.commit()
    }
}

/// Whether an entry is the same thing from scan to scan. A process is not, and
/// an entry that reports a problem has no size to follow.
fn is_followed(entry: &ScannedEntry) -> bool {
    entry.safety != SafetyLevel::Error && !entry.path.to_string_lossy().starts_with("held-space:")
}

/// Entries listed with others inside them. Their size leaves out those others,
/// so it depends on what else a scan looked for and compares with nothing.
fn holding_others(entries: &[ScannedEntry]) -> FxHashSet<PathBuf> {
    let listed: FxHashSet<&Path> = entries.iter().map(|e| e.path.as_path()).collect();
    entries
        .iter()
        .flat_map(|e| e.path.ancestors().skip(1))
        .filter(|above| listed.contains(above))
        .map(Path::to_path_buf)
        .collect()
}

fn is_change(from: u64, to: u64) -> bool {
    let change = from.abs_diff(to);
    change >= LEAST_CHANGE && change >= from / LEAST_SHARE || (from == 0) != (to == 0)
}

/// Not there, as opposed to on a disk that is not plugged in or not to be read.
fn is_gone(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound
}

/// Read a moment in the past: `12h`, `3d`, `2w`, or a date such as `2026-12-01`.
pub fn parse_moment(text: &str, now: SystemTime) -> Result<SystemTime> {
    if let Ok(date) = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        let start = date
            .and_time(chrono::NaiveTime::MIN)
            .and_local_timezone(chrono::Local)
            .earliest();
        return match start.map(SystemTime::from) {
            Some(at) if at <= now => Ok(at),
            _ => bail!("{text} is not in the past"),
        };
    }
    let hours = text
        .strip_suffix('h')
        .map(|n| (n, 1))
        .or_else(|| text.strip_suffix('d').map(|n| (n, 24)))
        .or_else(|| text.strip_suffix('w').map(|n| (n, 7 * 24)));
    if let Some((number, unit)) = hours
        && let Ok(number) = number.parse::<u64>()
        && number > 0
        && let Some(at) = number
            .checked_mul(unit * 3600)
            .and_then(|secs| now.checked_sub(Duration::from_secs(secs)))
    {
        return Ok(at);
    }
    bail!("\"{text}\" is not a time like 12h, 3d or 2w, or a date like 2026-12-01")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1_048_576;
    const DAY: Duration = Duration::from_hours(24);

    struct Scans {
        tmp: tempfile::TempDir,
        history: History,
        start: SystemTime,
    }

    impl Scans {
        fn new() -> Self {
            let tmp = tempfile::tempdir().expect("tempdir");
            let history = History::open_at(&tmp.path().join("history.db")).expect("history");
            Self {
                tmp,
                history,
                start: UNIX_EPOCH + DAY * 20_000,
            }
        }

        /// A scan `day` days in that finds these names at these sizes.
        fn on(&self, day: u32, found: &[(&str, u64)]) -> ScanResult {
            let entries = found
                .iter()
                .map(|(name, size)| {
                    let path = if name.contains(':') {
                        PathBuf::from(name)
                    } else {
                        let path = self.tmp.path().join(name);
                        std::fs::create_dir_all(&path).expect("dir");
                        path
                    };
                    let safety = SafetyLevel::Safe;
                    ScannedEntry::new(path, *size, Category::BuildArtifact, safety, *name)
                })
                .collect();
            ScanResult {
                entries,
                scanned_at: Some(self.start + DAY * day),
                ..ScanResult::default()
            }
        }

        fn record(&mut self, day: u32, found: &[(&str, u64)]) {
            let result = self.on(day, found);
            self.history.record(&result, None);
        }

        fn growth(&self, day: u32, found: &[(&str, u64)], since: u32) -> Vec<Option<i64>> {
            let mut result = self.on(day, found);
            let since = self.start + DAY * since;
            self.history.compare(&mut result, Some(since));
            result.entries.iter().map(|e| e.growth).collect()
        }

        fn rows(&self) -> i64 {
            let count = "SELECT COUNT(*) FROM observed";
            self.history
                .db
                .query_row(count, [], |r| r.get(0))
                .expect("count")
        }
    }

    #[test]
    fn growth_is_against_what_was_there_at_the_time() {
        let mut scans = Scans::new();
        scans.record(1, &[("a", 100 * MIB)]);
        scans.record(3, &[("a", 300 * MIB), ("b", 50 * MIB)]);
        let now = [("a", 250 * MIB), ("b", 50 * MIB), ("c", 10 * MIB)];
        let mib = |n: i64| Some(n * MIB.cast_signed());
        assert_eq!(scans.growth(5, &now, 1), [mib(150), mib(50), mib(10)]);
        assert_eq!(scans.growth(5, &now, 4), [mib(-50), mib(0), mib(10)]);
    }

    #[test]
    fn what_stays_the_same_is_written_once() {
        let mut scans = Scans::new();
        for day in 1..30 {
            scans.record(day, &[("a", 100 * MIB + u64::from(day))]);
        }
        assert_eq!(scans.rows(), 1);
    }

    #[test]
    fn deleted_is_nothing_and_merely_unseen_is_not() {
        let mut scans = Scans::new();
        let all = [
            ("a", 100 * MIB),
            ("b", 100 * MIB),
            ("docker:Images", 100 * MIB),
        ];
        scans.record(1, &all);
        std::fs::remove_dir(scans.tmp.path().join("a")).expect("delete");
        // `b` is in use and Docker is off: neither is listed, both are there.
        scans.record(2, &[]);
        let mib = |n: i64| Some(n * MIB.cast_signed());
        assert_eq!(scans.growth(3, &all, 2), [mib(100), mib(0), mib(0)]);
    }

    #[test]
    fn what_a_scan_of_one_category_adds_is_not_taken_for_growth() {
        let mut scans = Scans::new();
        // Alone, the outer directory weighs all of it; beside its own part,
        // only the rest.
        scans.record(1, &[("tool", 500 * MIB)]);
        let both = [("tool", 100 * MIB), ("tool/downloads", 400 * MIB)];
        scans.record(2, &both);
        assert_eq!(scans.growth(3, &both, 1)[0], None);
        assert_eq!(scans.growth(3, &[("tool", 500 * MIB)], 2), [Some(0)]);
    }

    #[test]
    fn nothing_is_said_to_have_grown_before_anyone_looked() {
        let mut scans = Scans::new();
        assert_eq!(scans.growth(5, &[("a", MIB)], 1), [None]);

        let result = scans.on(3, &[]);
        let other = [Category::PackageCache];
        scans.history.record(&result, Some(&other));
        assert_eq!(scans.growth(5, &[("a", MIB)], 4), [None], "never scanned");

        let mut asked_too_far_back = scans.on(5, &[]);
        let since = Some(scans.start);
        scans.history.compare(&mut asked_too_far_back, since);
        let compared = asked_too_far_back.compared_with.expect("comparison");
        assert_eq!(compared.at, scans.start + DAY * 3);
        assert!(compared.is_first_scan);
    }

    #[test]
    fn moments_are_read_and_nonsense_is_not() {
        let now = UNIX_EPOCH + DAY * 20_000;
        assert_eq!(parse_moment("3d", now).expect("3d"), now - DAY * 3);
        assert_eq!(parse_moment("2w", now).expect("2w"), now - DAY * 14);
        assert!(parse_moment("2020-01-31", now).is_ok());
        for wrong in [
            "",
            "3",
            "d",
            "0d",
            "-3d",
            "yesterday",
            "2199-01-01",
            "99999999999999999d",
        ] {
            assert!(parse_moment(wrong, now).is_err(), "{wrong}");
        }
    }
}
