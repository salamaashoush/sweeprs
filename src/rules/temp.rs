//! What programs left behind in temporary directories.
//!
//! Coding agents and test suites use `/tmp` and `$TMPDIR` as a workbench: build
//! directories, cloned repositories, browser profiles, logs. None of it is
//! cleaned up, and each tool lays its corner out in its own way and changes that
//! between versions, so this does not look for layouts. It walks the temporary
//! directories and judges every directory by what is in it:
//!
//! - nothing changed for `temp_age_hours`, nothing listens on a socket in it, no
//!   program has it open: it is offered whole;
//! - otherwise its parts are judged one by one, so a session that is still
//!   running does not hide yesterday's builds in its scratch directory;
//! - a project is one thing: of a checkout in use, only build output and
//!   installed dependencies are offered;
//! - build output (`CACHEDIR.TAG`, `target`, `node_modules`) can be made again,
//!   so an hour's quiet is enough;
//! - scratch quiet for an hour but not yet for a day is listed as Danger: it is
//!   there to be seen, and only goes when picked by hand.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use rayon::prelude::*;

use crate::config::Config;
use crate::in_use::{self, OpenFiles};
use crate::rules::{CleanupRule, contents};
use crate::scanner::disk_map::{self, Activity, DiskMap};
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};
use crate::scanner::walker;
use crate::sys::{self, Kind, Sharing, Stat};
use crate::util;

const REBUILDABLE_AGE: Duration = Duration::from_hours(1);
/// How far into a directory in use its parts are judged.
const MAX_DEPTH: usize = 8;
/// A directory in use is worth naming from this size on.
const MIN_ACTIVE: u64 = 1 << 30;
/// Below this, leftovers are swept together instead of listed.
const MIN_LISTED: u64 = 1_048_576;

pub const SWEEP_PREFIX: &str = "temp-sweep:";

/// Files that make the directory they are in a project.
const PROJECT_FILES: &[&str] = &[
    ".git",
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "setup.py",
    "go.mod",
    "Package.swift",
    "CMakeLists.txt",
    "Makefile",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "Gemfile",
    "composer.json",
    "deno.json",
];

/// `(directory, file beside it)` pairs that mark output a tool makes again.
const REBUILDABLE: &[(&str, &str)] = &[
    ("node_modules", "package.json"),
    ("target", "Cargo.toml"),
    ("target", "pom.xml"),
    (".build", "Package.swift"),
    (".venv", "pyproject.toml"),
    (".venv", "requirements.txt"),
    (".next", "package.json"),
    ("build", "build.gradle"),
    ("build", "build.gradle.kts"),
];

const CACHEDIR_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// Whether a tool marked `dir` as a cache, per <https://bford.info/cachedir/>.
pub fn is_tagged_cache(dir: &Path) -> bool {
    use std::io::Read;

    let mut head = [0u8; CACHEDIR_SIGNATURE.len()];
    std::fs::File::open(dir.join("CACHEDIR.TAG"))
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok_and(|()| head == *CACHEDIR_SIGNATURE)
}

fn is_rebuildable(dir: &Path) -> bool {
    let (Some(name), Some(parent)) = (dir.file_name(), dir.parent()) else {
        return false;
    };
    REBUILDABLE
        .iter()
        .any(|(output, beside)| name == *output && parent.join(beside).is_file())
        || is_tagged_cache(dir)
}

struct Offer {
    path: PathBuf,
    idle: Duration,
    rebuildable: bool,
    /// Bytes its files occupy, whether or not other files share them.
    occupied: u64,
    /// Of those, bytes in parts that are offered by themselves.
    offered: u64,
    /// Some of those bytes stay while files elsewhere share them.
    shared: bool,
    level: SafetyLevel,
}

/// What a walk found out about one path.
struct Survey {
    activity: Activity,
    entries: usize,
    /// Something in here is in use, or cannot be judged.
    blocked: bool,
    offers: Vec<Offer>,
}

pub struct Surveyor<'a> {
    now: SystemTime,
    temp_age: Duration,
    open: Option<&'a OpenFiles>,
    /// Roots judged on their own, not as part of the one around them.
    apart: Vec<PathBuf>,
    map: Option<Arc<DiskMap>>,
}

impl<'a> Surveyor<'a> {
    pub fn new(temp_age: Duration, open: Option<&'a OpenFiles>) -> Self {
        Self {
            now: SystemTime::now(),
            temp_age,
            open,
            apart: Vec::new(),
            map: None,
        }
    }

    fn idle(&self, newest: SystemTime) -> Duration {
        self.now.duration_since(newest).unwrap_or_default()
    }

    fn blocked(&self, occupied: u64) -> Survey {
        Survey {
            activity: Activity {
                newest: self.now,
                oldest: self.now,
                occupied,
                shared: false,
                special: true,
            },
            entries: 1,
            blocked: true,
            offers: Vec::new(),
        }
    }

    /// Judge `path`, whose facts are `stat`, and what is in it.
    fn survey(&self, path: &Path, stat: &Stat, depth: usize) -> Survey {
        let unusable = match stat.kind {
            Kind::Endpoint => true,
            Kind::Socket => !in_use::socket_is_dead(path, self.open),
            _ => false,
        };
        if unusable || !stat.mine || self.apart.iter().any(|root| root == path) {
            return self.blocked(stat.allocated);
        }
        let own = Survey {
            activity: Activity {
                newest: stat.changed,
                oldest: stat.changed,
                occupied: stat.allocated,
                shared: stat.sharing != Sharing::No,
                special: stat.kind == Kind::Socket,
            },
            entries: 1,
            blocked: stat.kind == Kind::File && self.is_open(path),
            offers: Vec::new(),
        };
        if stat.kind == Kind::Dir {
            self.survey_dir(path, depth, own)
        } else {
            self.offer_whole(path, own, false, depth)
        }
    }

    fn is_open(&self, path: &Path) -> bool {
        self.open.is_some_and(|o| o.holds(path))
    }

    fn survey_dir(&self, dir: &Path, depth: usize, mut own: Survey) -> Survey {
        let known = self.map.as_ref().and_then(|map| map.activity(dir));
        if let Some(activity) = known
            && let Some(settled) = self.settle(dir, depth, &activity)
        {
            return settled;
        }
        let Ok(children) = sys::read_dir(dir) else {
            own.blocked = true;
            own.activity.special = true;
            return own;
        };
        let rebuildable = is_rebuildable(dir);
        let surveyed: Vec<Survey> = children
            .par_iter()
            .map(|child| self.survey(&dir.join(&child.name), &child.stat, depth + 1))
            .collect();

        // A socket with a listener, right here: this is a program's own
        // directory, and what lies beside the socket belongs to it.
        let served = children.iter().zip(&surveyed).any(|(child, s)| {
            s.blocked && matches!(child.stat.kind, Kind::Socket | Kind::Endpoint)
        });
        let project = !rebuildable
            && children
                .iter()
                .any(|c| PROJECT_FILES.iter().any(|p| c.name == *p));
        for child in surveyed {
            own.activity.add(&child.activity);
            own.entries += child.entries;
            own.blocked |= child.blocked;
            own.offers.extend(child.offers);
        }
        if known.is_none()
            && (own.entries >= Activity::WORTH_KEEPING || depth == 0)
            && let Some(map) = &self.map
        {
            map.add_activity(dir, own.activity);
        }
        if served || rebuildable {
            own.offers.clear();
        } else if project {
            own.offers
                .retain(|o| o.rebuildable && o.level != SafetyLevel::Error);
        }
        // A shell or server started here works here, however quiet it is.
        if self.open.is_some_and(|o| o.works_in(dir)) {
            own.blocked = true;
        }
        let own = self.offer_whole(dir, own, rebuildable, depth);
        self.name_if_huge(dir, own, rebuildable, depth)
    }

    /// Judge a tree by what is known of it, when that is enough to tell what
    /// going through it would.
    fn settle(&self, dir: &Path, depth: usize, activity: &Activity) -> Option<Survey> {
        if activity.special || self.open.is_some_and(|o| o.touches(dir)) {
            return None;
        }
        let own = Survey {
            activity: *activity,
            entries: Activity::WORTH_KEEPING,
            blocked: false,
            offers: Vec::new(),
        };
        let idle = self.idle(activity.newest);
        if idle >= REBUILDABLE_AGE.min(self.temp_age) {
            let rebuildable = is_rebuildable(dir);
            if rebuildable || idle >= self.temp_age {
                return Some(self.offer_whole(dir, own, rebuildable, depth));
            }
        }
        // All of it changed within the hour, so no part is quiet for one.
        if self.idle(activity.oldest) < REBUILDABLE_AGE {
            return Some(self.name_if_huge(dir, own, false, depth));
        }
        None
    }

    fn name_if_huge(&self, dir: &Path, mut own: Survey, rebuildable: bool, depth: usize) -> Survey {
        // Too busy to offer, too big to pass over in silence.
        let accounted: u64 = own.offers.iter().map(|o| o.occupied).sum();
        if depth > 0 && own.activity.occupied >= MIN_ACTIVE && accounted < own.activity.occupied / 2
        {
            own.offers.push(Offer {
                path: dir.to_path_buf(),
                idle: self.idle(own.activity.newest),
                rebuildable,
                occupied: own.activity.occupied,
                offered: accounted,
                shared: own.activity.shared,
                level: SafetyLevel::Error,
            });
        }
        own
    }

    /// Replace the offers inside `path` with `path` itself when all of it can go.
    fn offer_whole(&self, path: &Path, mut own: Survey, rebuildable: bool, depth: usize) -> Survey {
        if own.blocked || depth > MAX_DEPTH {
            return own;
        }
        let idle = self.idle(own.activity.newest);
        let gate = if rebuildable {
            REBUILDABLE_AGE.min(self.temp_age)
        } else {
            self.temp_age
        };
        let level = if idle >= gate {
            own.offers.clear();
            SafetyLevel::Caution
        } else if idle >= REBUILDABLE_AGE {
            own.offers.retain(|o| o.level == SafetyLevel::Caution);
            SafetyLevel::Danger
        } else {
            return own;
        };
        own.offers.push(Offer {
            path: path.to_path_buf(),
            idle,
            rebuildable,
            occupied: own.activity.occupied,
            offered: 0,
            shared: own.activity.shared,
            level,
        });
        own
    }

    fn offers_in(&self, root: &Root) -> Vec<Offer> {
        let Ok(items) = sys::read_dir(&root.path) else {
            return Vec::new();
        };
        items
            .par_iter()
            .flat_map_iter(|item| {
                let path = root.path.join(&item.name);
                if root.uniform {
                    self.copy_offer(path, &item.stat).into_iter().collect()
                } else {
                    self.survey(&path, &item.stat, 0).offers
                }
            })
            .collect()
    }

    /// A copy of an application is written once, so its own age is the age of
    /// all of it, and the program running from it has it open.
    fn copy_offer(&self, path: PathBuf, stat: &Stat) -> Option<Offer> {
        let idle = self.idle(stat.changed);
        let running = self.open.is_some_and(|o| o.held_under(&path).is_some());
        (stat.mine && idle >= self.temp_age && !running).then_some(Offer {
            path,
            idle,
            rebuildable: false,
            occupied: 0,
            offered: 0,
            shared: true,
            level: SafetyLevel::Caution,
        })
    }
}

fn describe(offer: &Offer, size: u64, root: &str) -> String {
    let what = if offer.rebuildable {
        "Build output"
    } else {
        "Left"
    };
    let shared = if offer.occupied > MIN_LISTED * 100 && size < offer.occupied / 2 {
        format!(
            "; {} more is shared with copies elsewhere",
            util::human_size(offer.occupied - size)
        )
    } else {
        String::new()
    };
    format!(
        "{what} in {root}, idle {}{shared}",
        util::human_duration(offer.idle)
    )
}

/// The offers under `root`: each sizeable one, and one entry for all the rest.
fn entries_in(surveyor: &Surveyor<'_>, root: &Root) -> Vec<ScannedEntry> {
    let entry = |path, size, safety, description, item_count| ScannedEntry {
        path,
        size,
        category: root.category,
        safety,
        description,
        item_count,
        growth: None,
        owner: crate::owners::Owner::default(),
        in_use: 0,
    };
    let sized: Vec<(Offer, u64)> = surveyor
        .offers_in(root)
        .into_par_iter()
        .map(|offer| {
            // The walk that found it already counted it, unless other files
            // share its blocks, which takes a look at all of them together.
            let size = match (root.uniform, offer.shared) {
                (true, _) => 0,
                (false, true) => walker::dir_size(&offer.path),
                (false, false) => offer.occupied,
            };
            (offer, size)
        })
        .collect();

    let mut entries = Vec::new();
    let (mut swept, mut swept_size) = (0usize, 0u64);
    let mut swept_copies = Vec::new();
    for (offer, size) in sized {
        if offer.level == SafetyLevel::Error {
            let description = format!(
                "In use: {} in {}, last changed {} ago",
                util::human_size(offer.occupied),
                root.label,
                util::human_duration(offer.idle)
            );
            let mut kept = entry(offer.path, 0, offer.level, description, None);
            kept.in_use = offer.occupied - offer.offered;
            entries.push(kept);
        } else if offer.occupied >= MIN_LISTED && !root.uniform {
            let description = describe(&offer, size, &root.label);
            entries.push(entry(offer.path, size, offer.level, description, None));
        } else if offer.level == SafetyLevel::Caution
            && offer.path.parent() == Some(root.path.as_path())
        {
            swept += 1;
            if root.uniform {
                swept_copies.push(offer.path);
            }
            swept_size += size;
        }
    }
    contents::name_repeat_producers(&mut entries);
    if swept > 0 && root.uniform {
        swept_size = copies_size(&swept_copies);
    }
    if swept > 0 {
        entries.push(entry(
            PathBuf::from(format!("{SWEEP_PREFIX}{}", root.path.display())),
            swept_size,
            SafetyLevel::Caution,
            format!("{swept} {} in {}", root.small_items, root.label),
            Some(swept),
        ));
    }
    entries
}

/// What deleting all of `copies` frees.
///
/// Thousands of copies of a few versions of one application share their blocks,
/// so one copy of each version tells what the others hold. Its files go for good
/// when no more files share them than there are copies to delete; while that
/// version is still installed, the installation shares them too.
fn copies_size(copies: &[PathBuf]) -> u64 {
    let mut versions: rustc_hash::FxHashMap<(u64, SystemTime), Vec<&PathBuf>> =
        rustc_hash::FxHashMap::default();
    for copy in copies {
        // Cloning keeps a file's own time, which differs from build to build.
        let bundle = walker::subdirs(copy).into_iter().next();
        let made = bundle
            .and_then(|b| b.join("Contents/Info.plist").metadata().ok())
            .and_then(|m| Some((m.len(), m.modified().ok()?)));
        if let Some(made) = made {
            versions.entry(made).or_default().push(copy);
        }
    }
    versions
        .into_values()
        .collect::<Vec<_>>()
        .par_iter()
        .map(|same| unshared_beyond(same[0], same.len()))
        .sum()
}

/// Bytes in `dir` whose files are shared by at most `copies`.
fn unshared_beyond(dir: &Path, copies: usize) -> u64 {
    sys::read_dir(dir)
        .unwrap_or_default()
        .iter()
        .map(|entry| match (entry.stat.kind, entry.stat.sharing) {
            (Kind::Dir, _) => unshared_beyond(&dir.join(&entry.name), copies),
            (Kind::File, Sharing::No) => entry.stat.allocated * copies as u64,
            (Kind::File, Sharing::Whole { count, .. }) if count as usize <= copies => {
                entry.stat.allocated
            }
            _ => 0,
        })
        .sum()
}

/// Remove the small leftovers a `temp-sweep:` entry stands for.
///
/// They are judged again: minutes may have passed since the scan.
pub fn clean_sweep(
    path_str: &str,
    config: &Config,
    open: Option<&OpenFiles>,
) -> std::io::Result<Option<u64>> {
    let path = Path::new(path_str.strip_prefix(SWEEP_PREFIX).unwrap_or(path_str));
    let roots = roots();
    let root = roots
        .iter()
        .find(|r| r.path == path)
        .ok_or_else(|| std::io::Error::other("not a temporary directory"))?;
    // Without the scan's map: it does not know what happened since.
    let surveyor = surveyor_for(&roots, config.temp_age(), open);
    Ok(Some(sweep(&surveyor, root)))
}

fn sweep(surveyor: &Surveyor<'_>, root: &Root) -> u64 {
    surveyor
        .offers_in(root)
        .into_par_iter()
        .filter(|o| {
            o.level == SafetyLevel::Caution
                && (o.occupied < MIN_LISTED || root.uniform)
                && o.path.parent() == Some(root.path.as_path())
        })
        .map(|offer| {
            let size = walker::dir_size_uncached(&offer.path);
            crate::cleaner::delete_path(&offer.path).map_or(0, |()| size)
        })
        .sum()
}

struct Root {
    path: PathBuf,
    label: String,
    category: Category,
    /// Holds nothing but copies of one thing, listed as one entry.
    uniform: bool,
    small_items: &'static str,
}

/// Every temporary directory of this user, each once.
///
/// An agent's own corner (`/tmp/claude-501`) is a root of its own: it is used by
/// every session, so as one item of `/tmp` it would never be quiet.
fn roots() -> Vec<Root> {
    let mut bases: Vec<PathBuf> = ["TMPDIR", "CLAUDE_CODE_TMPDIR"]
        .iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect();
    bases.push(std::env::temp_dir());
    let mut copies = Vec::new();
    if cfg!(unix) {
        bases.extend(["/tmp", "/var/tmp"].iter().map(PathBuf::from));
    }
    if cfg!(windows)
        && let Some(system) = std::env::var_os("SystemRoot")
    {
        bases.push(Path::new(&system).join("Temp"));
    }
    if cfg!(target_os = "macos") {
        for area in user_areas(Path::new("/private/var/folders")) {
            bases.push(area.join("T"));
            // Chrome runs from a copy of itself here and leaves the copy when
            // it is killed; each holds on to a whole old version.
            copies.extend(
                walker::subdirs(&area.join("X"))
                    .into_iter()
                    .filter(|p| p.to_string_lossy().ends_with(".code_sign_clone")),
            );
        }
    }

    let mut bases: Vec<PathBuf> = bases
        .iter()
        .filter_map(|b| sys::canonicalize(b).ok())
        .filter(|b| b.is_dir() && b.parent().is_some())
        .collect();
    bases.sort();
    bases.dedup();

    let mut roots: Vec<Root> = Vec::new();
    for base in bases {
        roots.extend(agent_corners(&base).into_iter().map(|path| Root {
            label: "agent scratch".to_owned(),
            path,
            category: Category::AgentLeftovers,
            uniform: false,
            small_items: "small leftovers",
        }));
        roots.push(Root {
            label: short_label(&base),
            path: base,
            category: Category::SystemJunk,
            uniform: false,
            small_items: "small leftovers",
        });
    }
    roots.extend(copies.into_iter().map(|path| Root {
        label: "macOS's app clone area".to_owned(),
        path,
        category: Category::SystemJunk,
        uniform: true,
        small_items: "browser copies left by killed processes",
    }));
    roots
}

/// Claude Code's directory in a temporary directory: `claude-<uid>`, or
/// `claude` where users have no number.
fn agent_corners(base: &Path) -> Vec<PathBuf> {
    walker::subdirs(base)
        .into_iter()
        .filter(|dir| {
            let name = dir.file_name().unwrap_or_default().to_string_lossy();
            name.strip_prefix("claude").is_some_and(|rest| {
                rest.is_empty()
                    || rest
                        .strip_prefix('-')
                        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
            }) && sys::stat(dir).is_ok_and(|s| s.mine)
        })
        .collect()
}

fn short_label(base: &Path) -> String {
    if base.starts_with("/private/var/folders") {
        return "$TMPDIR".to_owned();
    }
    base.strip_prefix("/private").map_or_else(
        |_| util::tilde_path(base),
        |rest| format!("/{}", rest.display()),
    )
}

/// `/var/folders/<xx>/<id>` directories that belong to this user.
fn user_areas(folders: &Path) -> Vec<PathBuf> {
    walker::subdirs(folders)
        .iter()
        .flat_map(|top| walker::subdirs(top))
        .filter(|area| sys::stat(&area.join("T")).is_ok_and(|s| s.mine))
        .collect()
}

fn scan_roots(config: &Config, wanted: Category) -> Vec<ScannedEntry> {
    // Without the list of open files nothing here can be called unused.
    let Some(open) = OpenFiles::recent() else {
        return Vec::new();
    };
    let roots = roots();
    let mut surveyor = surveyor_for(&roots, config.temp_age(), Some(&open));
    surveyor.map = disk_map::current();
    roots
        .iter()
        .filter(|r| r.category == wanted)
        .flat_map(|root| entries_in(&surveyor, root))
        .collect()
}

fn surveyor_for<'a>(
    roots: &[Root],
    temp_age: Duration,
    open: Option<&'a OpenFiles>,
) -> Surveyor<'a> {
    let mut surveyor = Surveyor::new(temp_age, open);
    surveyor.apart = roots.iter().map(|r| r.path.clone()).collect();
    surveyor
}

pub struct TempFilesRule;
pub struct AgentScratchRule;

impl CleanupRule for TempFilesRule {
    fn name(&self) -> &'static str {
        "Temp files"
    }

    fn category(&self) -> Category {
        Category::SystemJunk
    }

    fn scan(&self, config: &Config) -> Vec<ScannedEntry> {
        scan_roots(config, Category::SystemJunk)
    }
}

impl CleanupRule for AgentScratchRule {
    fn name(&self) -> &'static str {
        "Agent scratch directories"
    }

    fn category(&self) -> Category {
        Category::AgentLeftovers
    }

    fn scan(&self, config: &Config) -> Vec<ScannedEntry> {
        scan_roots(config, Category::AgentLeftovers)
    }
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![Box::new(TempFilesRule), Box::new(AgentScratchRule)]
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Duration = Duration::from_hours(24);

    fn file(path: &Path, bytes: usize) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, vec![1u8; bytes]).expect("file");
    }

    /// A surveyor for whom everything on disk now was written `ago`, except
    /// that nothing can be made newer; "recent" files get a future time.
    fn after(ago: Duration) -> Surveyor<'static> {
        let mut surveyor = Surveyor::new(DAY, None);
        surveyor.now += ago;
        surveyor
    }

    fn here(path: &Path) -> Root {
        Root {
            path: path.to_path_buf(),
            label: "here".to_owned(),
            category: Category::SystemJunk,
            uniform: false,
            small_items: "small leftovers",
        }
    }

    fn touch_at(path: &Path, when: SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .expect("open")
            .set_modified(when)
            .expect("mtime");
    }

    fn names(root: &Path, offers: &[Offer]) -> Vec<(String, SafetyLevel)> {
        let mut names: Vec<_> = offers
            .iter()
            .map(|o| {
                let rel = o.path.strip_prefix(root).expect("inside");
                (rel.display().to_string().replace('\\', "/"), o.level)
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn old_builds_are_found_inside_a_session_still_running() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let session = tmp.path().join("s/1234/scratchpad");
        file(&session.join("old-notes/log.txt"), 10);
        file(&session.join("live/server.log"), 10);
        let surveyor = after(DAY * 2);
        touch_at(&session.join("live/server.log"), surveyor.now);

        let offers = surveyor.offers_in(&here(tmp.path()));
        assert_eq!(
            names(tmp.path(), &offers),
            [(
                "s/1234/scratchpad/old-notes".to_owned(),
                SafetyLevel::Caution
            )]
        );
    }

    #[test]
    fn build_output_needs_an_hour_and_other_scratch_a_day() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let tag = [CACHEDIR_SIGNATURE, b"\n"].concat();
        file(&tmp.path().join("work/clippytarget/debug/app"), 10);
        std::fs::write(tmp.path().join("work/clippytarget/CACHEDIR.TAG"), &tag).expect("tag");
        file(&tmp.path().join("work/notes.md"), 10);

        assert!(
            after(Duration::from_mins(20))
                .offers_in(&here(tmp.path()))
                .is_empty()
        );
        assert_eq!(
            names(
                tmp.path(),
                &after(Duration::from_hours(3)).offers_in(&here(tmp.path()))
            ),
            [
                ("work".to_owned(), SafetyLevel::Danger),
                ("work/clippytarget".to_owned(), SafetyLevel::Caution),
            ]
        );
        assert_eq!(
            names(tmp.path(), &after(DAY).offers_in(&here(tmp.path()))),
            [("work".to_owned(), SafetyLevel::Caution)]
        );
    }

    #[test]
    fn a_checkout_in_use_gives_up_only_what_can_be_rebuilt() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        file(&repo.join("package.json"), 2);
        file(&repo.join("src/index.ts"), 10);
        file(&repo.join("docs/guide.md"), 10);
        file(&repo.join("node_modules/dep/index.js"), 10);
        let surveyor = after(DAY * 2);
        touch_at(&repo.join("package.json"), surveyor.now);

        assert_eq!(
            names(tmp.path(), &surveyor.offers_in(&here(tmp.path()))),
            [("repo/node_modules".to_owned(), SafetyLevel::Caution)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_with_a_live_socket_is_left_alone_and_a_dead_one_is_not() {
        let tmp = tempfile::tempdir_in("/tmp").expect("tempdir");
        file(&tmp.path().join("d/state/cache.bin"), 10);
        let listener =
            std::os::unix::net::UnixListener::bind(tmp.path().join("d/ipc.sock")).expect("bind");
        let open = OpenFiles::snapshot().expect("snapshot");
        let mut surveyor = Surveyor::new(DAY, Some(&open));
        surveyor.now += DAY * 2;
        assert!(surveyor.offers_in(&here(tmp.path())).is_empty());

        drop(listener);
        // Another test starting a process holds a copy until that has begun.
        let socket = tmp.path().join("d/ipc.sock");
        for _ in 0..200 {
            if sys::nothing_listens(&socket) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let nothing = OpenFiles::default();
        surveyor.open = Some(&nothing);
        assert_eq!(
            names(tmp.path(), &surveyor.offers_in(&here(tmp.path()))),
            [("d".to_owned(), SafetyLevel::Caution)]
        );
    }

    #[test]
    fn small_and_empty_leftovers_become_one_entry_that_cleans_them() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for i in 0..20 {
            std::fs::create_dir(tmp.path().join(format!("empty-{i}"))).expect("dir");
        }
        file(&tmp.path().join("big.bin"), 2 << 20);
        let root = here(tmp.path());
        let entries = entries_in(&after(DAY * 2), &root);
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().any(|e| e.item_count == Some(20)));

        // Nothing is a day old for real, so a sweep now takes nothing.
        sweep(&Surveyor::new(DAY, None), &root);
        assert_eq!(std::fs::read_dir(tmp.path()).expect("dir").count(), 21);
        std::thread::sleep(Duration::from_millis(1100));
        sweep(&Surveyor::new(Duration::from_secs(1), None), &root);
        assert_eq!(std::fs::read_dir(tmp.path()).expect("dir").count(), 1);
    }

    #[test]
    fn what_is_remembered_leads_to_the_same_offers() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("scratch/repo");
        for i in 0..Activity::WORTH_KEEPING {
            file(&repo.join(format!("node_modules/dep/{i}.js")), 10);
            file(&repo.join(format!("src/{i}.ts")), 10);
            file(&tmp.path().join(format!("scratch/notes/{i}.md")), 10);
        }
        file(&repo.join("package.json"), 2);

        for ago in [0, 2, 30] {
            let mut surveyor = after(Duration::from_hours(ago));
            touch_at(&repo.join("package.json"), surveyor.now);
            let plain = names(tmp.path(), &surveyor.offers_in(&here(tmp.path())));

            surveyor.map = Some(Arc::new(DiskMap::empty()));
            let first = names(tmp.path(), &surveyor.offers_in(&here(tmp.path())));
            let map = surveyor.map.clone().expect("map");
            assert!(map.activity(&repo.join("node_modules")).is_some());
            let second = names(tmp.path(), &surveyor.offers_in(&here(tmp.path())));

            assert_eq!(first, plain, "{ago} hours on");
            assert_eq!(second, plain, "{ago} hours on, from memory");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn copies_of_an_app_are_worth_one_and_only_when_all_go() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let first = tmp.path().join("copy.0");
        file(&first.join("A.app/Contents/Info.plist"), 4096);
        file(&first.join("A.app/Contents/MacOS/A"), 2 << 20);
        let clone = |to: &Path| {
            let copied = std::process::Command::new("cp")
                .arg("-Rcp")
                .arg(&first)
                .arg(to)
                .status()
                .expect("cp");
            assert!(copied.success());
        };
        let mut copies = vec![first.clone()];
        for i in 1..4 {
            let copy = tmp.path().join(format!("copy.{i}"));
            clone(&copy);
            copies.push(copy);
        }
        let all = copies_size(&copies);
        assert!((2 << 20..3 << 20).contains(&all), "{all}");

        clone(&tmp.path().join("installed"));
        assert_eq!(copies_size(&copies), 0, "still installed");
    }
}
