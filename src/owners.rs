//! Whose something is: the project it was made in, and the agent session that
//! made it.
//!
//! A project is a repository, with all its worktrees. A session is known from
//! the record its agent keeps. Agents rename their scratch directories between
//! versions and the name need not say whose one is, so a scratch directory
//! belongs to the session whose record speaks of it most.

use std::path::{Path, PathBuf};

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

use crate::rules::agent_leftovers::{self, Session};
use crate::scanner::entry::ScannedEntry;
use crate::scanner::project_index;
use crate::util;
use crate::virtual_entry;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionName {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Fill in the owner of every entry that has one.
pub fn assign(entries: &mut [ScannedEntry]) {
    let index = project_index::current();
    let projects = Projects::new(index.git_roots());
    let sessions = agent_leftovers::sessions();
    let owners = Sessions::new(&sessions);
    for entry in entries {
        let target = virtual_entry::target(&entry.path);
        let path = target.as_deref().unwrap_or(&entry.path);
        let session = owners.of(path);
        entry.owner = Owner {
            project: projects.of(path).or_else(|| {
                let cwd = session?.cwd.as_deref()?;
                projects.of(cwd)
            }),
            agent: session.map(|s| s.agent.label().to_owned()),
            session: session.map(|s| SessionName {
                id: s.id.clone(),
                title: s.title.clone(),
            }),
        };
    }
}

/// The main directory of the repository each checkout belongs to.
struct Projects(FxHashMap<PathBuf, PathBuf>);

impl Projects {
    fn new(checkouts: &[PathBuf]) -> Self {
        Self(
            checkouts
                .iter()
                .map(|root| (root.clone(), main_directory(root)))
                .collect(),
        )
    }

    fn of(&self, path: &Path) -> Option<PathBuf> {
        // A checkout inside another, as worktrees in `.worktrees/` are, is the
        // nearer one.
        path.ancestors().find_map(|dir| self.0.get(dir)).cloned()
    }
}

fn main_directory(checkout: &Path) -> PathBuf {
    let Some(store) = project_index::resolve_git_dir(checkout) else {
        return checkout.to_path_buf();
    };
    // `app/.git`, or `app/.bare` with worktrees around it.
    let hidden = store
        .file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with('.'));
    match store.parent() {
        Some(parent) if hidden => parent.to_path_buf(),
        _ => store,
    }
}

struct Sessions<'a> {
    ids: FxHashMap<&'a str, &'a Session>,
    scratch: FxHashMap<&'a Path, &'a Session>,
    created: FxHashMap<&'a Path, &'a Session>,
}

impl<'a> Sessions<'a> {
    fn new(sessions: &'a [Session]) -> Self {
        let mut ids: FxHashMap<&str, &Session> = FxHashMap::default();
        let mut mentions: FxHashMap<(&Path, &str), u64> = FxHashMap::default();
        let mut created: FxHashMap<&Path, &Session> = FxHashMap::default();
        for session in sessions {
            // Subagents keep records of their own under the session's id. The
            // one with a title is the session itself.
            let known = ids.entry(&session.id).or_insert(session);
            if known.title.is_none() && session.title.is_some() {
                *known = session;
            }
            for (dir, count) in &session.scratch {
                *mentions.entry((dir, &session.id)).or_default() += count;
            }
            for made in &session.created {
                let maker = created.entry(&made.path).or_insert(session);
                if session.last_active > maker.last_active {
                    *maker = session;
                }
            }
        }
        let mut most: FxHashMap<&Path, (u64, &str)> = FxHashMap::default();
        for ((dir, id), count) in mentions {
            let leading = most.entry(dir).or_insert((count, id));
            if (count, id) > *leading {
                *leading = (count, id);
            }
        }
        let scratch = most
            .into_iter()
            .filter_map(|(dir, (_, id))| Some((dir, *ids.get(id)?)))
            .collect();
        Self {
            ids,
            scratch,
            created,
        }
    }

    fn of(&self, path: &Path) -> Option<&'a Session> {
        path.ancestors()
            .find_map(|dir| {
                self.scratch
                    .get(dir)
                    .or_else(|| self.ids.get(dir.file_stem()?.to_str()?))
                    .or_else(|| self.created.get(dir))
            })
            .copied()
    }
}

/// What a listing is divided by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupBy {
    #[default]
    Category,
    Project,
    Agent,
    Session,
}

impl GroupBy {
    /// The next way to divide, for a key that goes round.
    pub fn next(self) -> Self {
        match self {
            Self::Category => Self::Project,
            Self::Project => Self::Agent,
            Self::Agent => Self::Session,
            Self::Session => Self::Category,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Category => "category",
            Self::Project => "project",
            Self::Agent => "agent",
            Self::Session => "session",
        }
    }

    /// The name of the group `entry` goes in, or `None` if it has no owner of
    /// this kind.
    pub fn owner_of(self, entry: &ScannedEntry) -> Option<String> {
        let owner = &entry.owner;
        match self {
            Self::Category => Some(entry.category.to_string()),
            Self::Project => owner.project.as_deref().map(util::tilde_path),
            Self::Agent => owner.agent.clone(),
            Self::Session => owner.session.as_ref().map(|session| {
                // Titles repeat; the start of the id does not.
                let id: String = session.id.chars().take(8).collect();
                match &session.title {
                    Some(title) => format!("{title} ({id})"),
                    None => id,
                }
            }),
        }
    }

    /// The heading over what has no owner of this kind.
    pub fn nobody(self) -> String {
        format!("No {}", self.label())
    }

    pub fn plural(self) -> &'static str {
        match self {
            Self::Category => "categories",
            Self::Project => "projects",
            Self::Agent => "agents",
            Self::Session => "sessions",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::agent_leftovers::Agent;

    fn session(id: &str, title: Option<&str>, scratch: &[(&str, u64)]) -> Session {
        Session {
            agent: Agent::Claude,
            id: id.to_owned(),
            title: title.map(str::to_owned),
            last_active: 1,
            cwd: None,
            scratch: scratch
                .iter()
                .map(|(dir, count)| (PathBuf::from(dir), *count))
                .collect(),
            created: Vec::new(),
        }
    }

    #[test]
    fn a_scratch_directory_is_that_of_who_speaks_of_it_most() {
        let sessions = [
            session("aaaa", Some("The owner"), &[("/tmp/claude-1/s/11", 40)]),
            session("aaaa", None, &[("/tmp/claude-1/s/11", 30)]),
            session("bbbb", Some("Only looked"), &[("/tmp/claude-1/s/11", 60)]),
        ];
        let owners = Sessions::new(&sessions);
        let of = |path: &str| owners.of(Path::new(path)).and_then(|s| s.title.as_deref());
        // Its subagent's record counts for it.
        assert_eq!(of("/tmp/claude-1/s/11/scratchpad/gate"), Some("The owner"));
        assert_eq!(of("/tmp/claude-1/s/22/scratchpad"), None);
        assert_eq!(
            of("/home/me/.claude/projects/x/bbbb.jsonl"),
            Some("Only looked")
        );
        assert_eq!(of("/tmp/claude-1/-work/bbbb/tasks/1"), Some("Only looked"));
    }

    #[test]
    fn a_worktree_belongs_to_its_repository() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let app = tmp.path().canonicalize().expect("canonical").join("app");
        let worktree = app.join(".worktrees/fix");
        std::fs::create_dir_all(app.join(".git/worktrees/fix")).expect("store");
        std::fs::create_dir_all(&worktree).expect("worktree");
        let link = app.join(".git/worktrees/fix");
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", link.display()),
        )
        .expect("link");

        let projects = Projects::new(&[app.clone(), worktree.clone()]);
        assert_eq!(projects.of(&worktree.join("target")), Some(app.clone()));
        assert_eq!(projects.of(&app.join("target")), Some(app));
        assert_eq!(projects.of(tmp.path()), None);
    }
}
