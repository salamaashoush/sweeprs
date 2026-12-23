//! What scans found out about directories, kept while it stays true.
//!
//! Within a scan each directory is looked at once, however many rules ask. From
//! one scan to the next a fact is used again only when the system's own change
//! log shows that nothing at or below the directory changed since. Where there
//! is no such log, or it cannot answer, every scan looks anew.
//!
//! Facts are about the disk alone. Whether a directory is in use, or idle for
//! long enough, is judged each time with the clock and the open files of now.
//!
//! Each saved fact carries the log position it is known to hold at. Scans that
//! run at the same time can then save in any order: a fact is only ever
//! compared with what happened after its own position.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::sys::{self, Change, Position};

/// Longer than this for one tree and looking at the disk is quicker than reading
/// the log.
const REPLAY_BUDGET: Duration = Duration::from_secs(15);

/// Apple calls its log advisory and asks for a full look now and then.
const MAX_AGE: Duration = Duration::from_hours(7 * 24);

/// Deleting a hard link or clone elsewhere changes what a directory would
/// free, and nothing in it changes.
const MAX_AGE_SHARED: Duration = Duration::from_hours(24);

const SCHEMA_VERSION: i64 = 2;

/// Something true of a directory for as long as nothing in it changes.
trait Fact: Copy + Serialize + DeserializeOwned {
    /// What rows of this fact are called in the store.
    const KIND: &'static str;

    fn max_age(&self) -> Duration {
        MAX_AGE
    }
}

/// What deleting a directory is worth.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Measured {
    /// Bytes that deleting the directory frees.
    pub size: u64,
    /// Entries directly in it.
    pub entries: usize,
    /// Whether it holds files that share blocks with others.
    pub shared: bool,
}

impl Fact for Measured {
    const KIND: &'static str = "measured";

    fn max_age(&self) -> Duration {
        if self.shared { MAX_AGE_SHARED } else { MAX_AGE }
    }
}

/// How a tree has been used, for judging whether it still is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    /// The last change to anything in it, and the first.
    pub newest: SystemTime,
    pub oldest: SystemTime,
    pub occupied: u64,
    pub shared: bool,
    /// It holds a socket, something of another user, or a directory that cannot
    /// be read, which no saved fact can speak for.
    pub special: bool,
}

impl Activity {
    /// Trees with fewer entries are quicker to go through than to remember.
    pub const WORTH_KEEPING: usize = 64;

    /// Take in what is known of something inside.
    pub fn add(&mut self, inside: &Self) {
        self.newest = self.newest.max(inside.newest);
        self.oldest = self.oldest.min(inside.oldest);
        self.occupied += inside.occupied;
        self.shared |= inside.shared;
        self.special |= inside.special;
    }
}

impl Fact for Activity {
    const KIND: &'static str = "activity";
}

#[derive(Clone, Copy)]
struct Saved<T> {
    fact: T,
    /// The event up to which the fact is known to hold.
    event: u64,
    taken: u64,
}

/// All facts of one kind.
struct Layer<T> {
    /// Saved ones that still hold.
    held: FxHashMap<PathBuf, Saved<T>>,
    /// Saved ones that no longer do.
    outdated: Vec<(PathBuf, u64)>,
    found: Mutex<FxHashMap<PathBuf, T>>,
}

impl<T: Fact> Layer<T> {
    fn sort(saved: Vec<(PathBuf, Saved<T>)>, unchanged: impl Fn(&Path, u64) -> bool) -> Self {
        let now = now();
        let (held, outdated): (Vec<_>, Vec<_>) = saved.into_iter().partition(|(path, saved)| {
            Duration::from_secs(now.saturating_sub(saved.taken)) < saved.fact.max_age()
                && unchanged(path, saved.event)
        });
        Self {
            held: held.into_iter().collect(),
            outdated: outdated.into_iter().map(|(p, s)| (p, s.event)).collect(),
            found: Mutex::default(),
        }
    }

    fn get(&self, path: &Path) -> Option<T> {
        self.held.get(path).map(|s| s.fact).or_else(|| {
            let found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
            found.get(path).copied()
        })
    }

    fn add(&self, path: PathBuf, fact: T) {
        self.found
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path, fact);
    }
}

/// What is known about the disk during one scan.
pub struct DiskMap {
    store: Option<PathBuf>,
    /// Where the log stood before anything was looked at.
    position: Option<Position>,
    measured: Layer<Measured>,
    activity: Layer<Activity>,
}

type Generation = OnceLock<Arc<DiskMap>>;

static CURRENT: RwLock<Option<Arc<Generation>>> = RwLock::new(None);

/// Start the map of a new scan. Nothing is read until one is needed.
pub fn begin() {
    *CURRENT.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::default());
}

/// The map of the scan that runs, if one does.
pub fn current() -> Option<Arc<DiskMap>> {
    let generation = CURRENT
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()?;
    Some(Arc::clone(generation.get_or_init(|| {
        let store = dirs::cache_dir()
            .filter(|_| !cfg!(test))
            .map(|dir| dir.join("sweeprs").join("disk.db"));
        Arc::new(DiskMap::open(store, &watched_roots()))
    })))
}

/// The trees rules look in, as far as they are on the home directory's volume.
fn watched_roots() -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir().and_then(|h| sys::canonicalize(&h).ok()) else {
        return Vec::new();
    };
    let volume = sys::stat(&home).map(|s| s.device).ok();
    let mut roots = vec![home];
    roots.extend(
        ["/tmp", "/var/tmp", "/var/folders"]
            .iter()
            .filter_map(|p| sys::canonicalize(Path::new(p)).ok())
            .filter(|p| sys::stat(p).ok().map(|s| s.device) == volume),
    );
    roots
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Changes in an order that finds those at or below a path at once.
struct Changes {
    dirs: std::collections::BTreeMap<PathBuf, u64>,
    /// Directories of which everything below may have changed.
    trees: Vec<(PathBuf, u64)>,
}

impl Changes {
    fn new(changes: Vec<Change>) -> Self {
        let mut dirs = std::collections::BTreeMap::new();
        let mut trees = Vec::new();
        for change in changes {
            if change.below {
                trees.push((change.dir.clone(), change.event));
            }
            let last = dirs.entry(change.dir).or_insert(change.event);
            *last = change.event.max(*last);
        }
        Self { dirs, trees }
    }

    /// Whether anything at or below `path` changed after `event`.
    fn touched(&self, path: &Path, event: u64) -> bool {
        self.dirs
            .range(path.to_path_buf()..)
            .take_while(|(dir, _)| dir.starts_with(path))
            .any(|(_, at)| *at > event)
            || self
                .trees
                .iter()
                .any(|(tree, at)| *at > event && path.starts_with(tree))
    }
}

impl DiskMap {
    #[cfg(test)]
    pub fn empty() -> Self {
        Self::open(None, &[])
    }

    /// Read what `store` has and drop what changed since. A store that cannot
    /// be read or whose changes cannot be told is as good as an empty one.
    fn open(store: Option<PathBuf>, roots: &[PathBuf]) -> Self {
        // Before anything is looked at: a change made while the scan runs then
        // comes after it, and the next scan sees it.
        let position = roots.first().and_then(|root| sys::change_position(root));
        let (measured, activity) = match (&store, &position) {
            (Some(store), Some(position)) => read(store, &position.volume).unwrap_or_default(),
            _ => Default::default(),
        };

        let root_of = |path: &Path| roots.iter().find(|root| path.starts_with(root));
        let events = || {
            let measured = measured.iter().map(|(p, s)| (p, s.event));
            measured.chain(activity.iter().map(|(p, s)| (p, s.event)))
        };
        // Each tree is asked about by itself: one the log cannot tell about
        // costs the facts in it and no others. And one after another: several
        // replays at once make the system drop detail from each.
        let changes: FxHashMap<&PathBuf, Changes> = roots
            .iter()
            .filter_map(|root| {
                let oldest = events()
                    .filter(|(path, _)| root_of(path) == Some(root))
                    .map(|(_, event)| event)
                    .min()?;
                let replayed = sys::changes_since(root, oldest, REPLAY_BUDGET)?;
                Some((root, Changes::new(replayed)))
            })
            .collect();
        let unchanged = |path: &Path, event: u64| {
            root_of(path)
                .and_then(|root| changes.get(root))
                .is_some_and(|c| !c.touched(path, event))
        };
        let map = Self {
            measured: Layer::sort(measured, unchanged),
            activity: Layer::sort(activity, unchanged),
            store,
            position,
        };
        if crate::rules::profiling_enabled() {
            eprintln!(
                "  disk map: {} facts still hold, {} do not",
                map.measured.held.len() + map.activity.held.len(),
                map.measured.outdated.len() + map.activity.outdated.len()
            );
        }
        map
    }

    /// What `path` measures, taken with `measure` unless it is known.
    pub fn measured(&self, path: &Path, measure: impl FnOnce() -> Measured) -> Measured {
        // The log names real paths, and one directory reached by two names is
        // still measured once.
        let path = sys::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.measured.get(&path).unwrap_or_else(|| {
            let measured = measure();
            self.measured.add(path, measured);
            measured
        })
    }

    /// How the tree at `path`, a real path, has been used, if that is known.
    pub fn activity(&self, path: &Path) -> Option<Activity> {
        self.activity.get(path)
    }

    pub fn add_activity(&self, path: &Path, activity: Activity) {
        self.activity.add(path.to_path_buf(), activity);
    }

    /// Save for the next scan. Failing to costs that scan time, nothing else.
    pub fn save(&self) {
        if let (Some(store), Some(position)) = (&self.store, &self.position) {
            let _ = self.write(store, position);
        }
    }

    fn write(&self, store: &Path, position: &Position) -> rusqlite::Result<()> {
        let mut db = connect(store)?;
        let tx = db.transaction()?;
        write_layer(&tx, position, &self.measured)?;
        write_layer(&tx, position, &self.activity)?;
        tx.commit()
    }
}

fn write_layer<T: Fact>(
    db: &Connection,
    position: &Position,
    layer: &Layer<T>,
) -> rusqlite::Result<()> {
    let Position { volume, event: at } = position;
    // Only rows still as this scan read them: another may have saved newer ones
    // meanwhile.
    let mut delete = db.prepare(
        "DELETE FROM facts WHERE volume = ?1 AND kind = ?2 AND path = ?3 AND event <= ?4",
    )?;
    for (path, event) in &layer.outdated {
        delete.execute(params![volume, T::KIND, text(path), signed(*event)])?;
    }
    let mut advance = db.prepare(
        "UPDATE facts SET event = ?5
         WHERE volume = ?1 AND kind = ?2 AND path = ?3 AND event = ?4",
    )?;
    for (path, saved) in &layer.held {
        advance.execute(params![
            volume,
            T::KIND,
            text(path),
            signed(saved.event),
            signed(*at)
        ])?;
    }
    let mut insert = db.prepare(
        "INSERT INTO facts (volume, kind, path, event, taken, fact)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (volume, kind, path) DO UPDATE SET
           event = excluded.event, taken = excluded.taken, fact = excluded.fact
         WHERE excluded.event >= facts.event",
    )?;
    let found = layer.found.lock().unwrap_or_else(PoisonError::into_inner);
    let now = signed(now());
    for (path, fact) in found.iter() {
        // A name that is not UTF-8 cannot be told from another like it.
        if let (Some(path), Ok(fact)) = (path.to_str(), serde_json::to_string(fact)) {
            insert.execute(params![volume, T::KIND, path, signed(*at), now, fact])?;
        }
    }
    Ok(())
}

fn text(path: &Path) -> std::borrow::Cow<'_, str> {
    path.to_string_lossy()
}

/// `SQLite` has signed integers only. No event id, size or time comes near the
/// top of the range.
fn signed(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn connect(store: &Path) -> rusqlite::Result<Connection> {
    if let Some(dir) = store.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let db = Connection::open(store)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.pragma_update(None, "synchronous", "NORMAL")?;
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version != SCHEMA_VERSION {
        // Everything in here can be measured again.
        db.execute_batch(&format!(
            "BEGIN IMMEDIATE;
             DROP TABLE IF EXISTS measured;
             DROP TABLE IF EXISTS facts;
             CREATE TABLE facts (
               volume TEXT NOT NULL,
               kind TEXT NOT NULL,
               path TEXT NOT NULL,
               event INTEGER NOT NULL,
               taken INTEGER NOT NULL,
               fact TEXT NOT NULL,
               PRIMARY KEY (volume, kind, path)
             ) WITHOUT ROWID;
             PRAGMA user_version = {SCHEMA_VERSION};
             COMMIT;"
        ))?;
    }
    Ok(db)
}

type Rows<T> = Vec<(PathBuf, Saved<T>)>;

fn read(store: &Path, volume: &str) -> rusqlite::Result<(Rows<Measured>, Rows<Activity>)> {
    let db = connect(store)?;
    Ok((read_layer(&db, volume)?, read_layer(&db, volume)?))
}

fn read_layer<T: Fact>(db: &Connection, volume: &str) -> rusqlite::Result<Rows<T>> {
    let mut query =
        db.prepare("SELECT path, event, taken, fact FROM facts WHERE volume = ?1 AND kind = ?2")?;
    let rows = query.query_map([volume, T::KIND], |row| {
        // One that does not parse is left out, and written over in time.
        let fact = serde_json::from_str(row.get_ref(3)?.as_str()?).ok();
        Ok(fact.zip(Some((
            PathBuf::from(row.get::<_, String>(0)?),
            unsigned(row.get(1)?),
            unsigned(row.get(2)?),
        ))))
    })?;
    rows.filter_map(Result::transpose)
        .map(|row| row.map(|(fact, (path, event, taken))| (path, Saved { fact, event, taken })))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(dir: &str, event: u64, below: bool) -> Change {
        Change {
            dir: PathBuf::from(dir),
            event,
            below,
        }
    }

    #[test]
    fn a_change_touches_what_is_above_it_and_nothing_beside_it() {
        let changes = Changes::new(vec![change("/w/app/target/debug", 10, false)]);
        assert!(changes.touched(Path::new("/w/app/target"), 5));
        assert!(changes.touched(Path::new("/w/app/target/debug"), 5));
        assert!(!changes.touched(Path::new("/w/app/target/debug/deps"), 5));
        assert!(!changes.touched(Path::new("/w/app/target-old"), 5));
        assert!(
            !changes.touched(Path::new("/w/app/target"), 10),
            "known by then"
        );
    }

    #[test]
    fn a_tree_the_log_lost_track_of_touches_everything_in_it() {
        let changes = Changes::new(vec![change("/w/app", 10, true)]);
        assert!(changes.touched(Path::new("/w/app/a/b/c"), 5));
        assert!(!changes.touched(Path::new("/w/lib"), 5));
    }

    #[test]
    fn the_latest_change_of_a_directory_counts() {
        let changes = Changes::new(vec![
            change("/w/app", 20, false),
            change("/w/app", 10, false),
        ]);
        assert!(changes.touched(Path::new("/w/app"), 15));
    }

    #[cfg(target_os = "macos")]
    mod with_a_real_log {
        use super::*;

        fn scan(root: &Path, dir: &str) -> (Measured, bool) {
            let map = DiskMap::open(Some(root.join("disk.db")), &[root.to_path_buf()]);
            let mut measured_anew = false;
            let path = root.join(dir);
            let result = map.measured(&path, || {
                measured_anew = true;
                crate::scanner::tree::measure(&path, false)
            });
            map.save();
            (result, measured_anew)
        }

        #[test]
        fn only_what_changed_is_measured_again() {
            let tmp = tempfile::tempdir().expect("tempdir");
            let root = tmp.path().canonicalize().expect("canonical");
            for dir in ["still", "busy/deep"] {
                std::fs::create_dir_all(root.join(dir)).expect("dir");
                std::fs::write(root.join(dir).join("f"), vec![1u8; 100_000]).expect("file");
            }
            // The log hears of a change a moment after it is made.
            std::thread::sleep(Duration::from_millis(1500));
            let before = scan(&root, "busy").0;
            assert!(scan(&root, "still").1);

            assert!(!scan(&root, "still").1, "nothing changed");

            // Growing a file in place moves no directory's time.
            let mut file = std::fs::File::options()
                .append(true)
                .open(root.join("busy/deep/f"))
                .expect("open");
            std::io::Write::write_all(&mut file, &vec![2u8; 500_000]).expect("write");
            drop(file);
            std::thread::sleep(Duration::from_millis(1500));

            let (after, anew) = scan(&root, "busy");
            assert!(anew);
            assert!(after.size > before.size);
            assert!(!scan(&root, "still").1, "its neighbour changed, it did not");
        }
    }
}
