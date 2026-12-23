//! Cache and download directories known by name.
//!
//! The rules themselves are data: `caches.toml` is built in, and files in the
//! user's `rules` directory are read the same way after it. The format is
//! described at the top of `caches.toml`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde::Deserialize;

use crate::config::Config;
use crate::rules::CleanupRule;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};

const BUILT_IN: &str = include_str!("caches.toml");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    #[serde(default)]
    cache: Vec<CacheRule>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CacheRule {
    name: String,
    #[serde(deserialize_with = "category")]
    category: Category,
    safety: SafetyLevel,
    paths: Vec<String>,
}

fn category<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Category, D::Error> {
    let name = String::deserialize(input)?;
    Category::from_arg(&name).ok_or_else(|| {
        serde::de::Error::custom(format!(
            "unknown category \"{name}\"; see `sweeprs categories`"
        ))
    })
}

/// Read one rule file and check what serde cannot.
fn parse(text: &str) -> Result<Vec<CacheRule>> {
    let file: RuleFile = toml::from_str(text)?;
    for rule in &file.cache {
        if rule.safety == SafetyLevel::Error {
            bail!("\"{}\": safety is safe, caution or danger", rule.name);
        }
        for path in &rule.paths {
            check_template(path).with_context(|| format!("\"{}\"", rule.name))?;
        }
    }
    Ok(file.cache)
}

/// Reject a template that would silently name nothing, or a whole root.
fn check_template(template: &str) -> Result<()> {
    let rest = ["cache:", "local:", "roaming:", "~/"]
        .iter()
        .find_map(|prefix| template.strip_prefix(prefix))
        .or_else(|| {
            template
                .strip_prefix('$')
                .filter(|rest| !rest.starts_with('/'))
        });
    let Some(rest) = rest else {
        bail!("path \"{template}\" does not start with cache:, local:, roaming:, ~/ or $VAR");
    };
    let mut parts = Path::new(rest).components();
    if !parts.clone().any(|_| true) || !parts.all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        bail!("path \"{template}\" does not name a directory below its start");
    }
    Ok(())
}

/// Put `added` over `rules`: the same name replaces, no paths removes.
fn overlay(rules: &mut Vec<CacheRule>, added: Vec<CacheRule>) {
    for rule in added {
        rules.retain(|r| r.name != rule.name);
        if !rule.paths.is_empty() {
            rules.push(rule);
        }
    }
}

/// The built-in rules with every `.toml` file of `user_dir` over them, in the
/// order of the files' names.
fn load_from(user_dir: &Path) -> Result<Vec<CacheRule>> {
    let mut rules = parse(BUILT_IN).context("built-in caches.toml")?;
    let mut files: Vec<PathBuf> = crate::scanner::walker::children(user_dir)
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "toml"))
        .collect();
    files.sort();
    for file in files {
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("could not read {}", file.display()))?;
        overlay(
            &mut rules,
            parse(&text).with_context(|| format!("invalid rule file {}", file.display()))?,
        );
    }
    Ok(rules)
}

static RULES: RwLock<Option<Arc<Vec<CacheRule>>>> = RwLock::new(None);

/// Read the rule files. Called when the config is, so that a mistake in one is
/// reported before anything is scanned.
pub fn load(user_dir: &Path) -> Result<()> {
    let rules = Arc::new(load_from(user_dir)?);
    *RULES.write().unwrap_or_else(PoisonError::into_inner) = Some(rules);
    Ok(())
}

fn rules_in_use() -> Arc<Vec<CacheRule>> {
    let loaded = RULES.read().unwrap_or_else(PoisonError::into_inner).clone();
    loaded.unwrap_or_else(|| Arc::new(parse(BUILT_IN).unwrap_or_default()))
}

/// Where the templates' roots are on this machine.
struct Roots {
    home: PathBuf,
    caches: Vec<PathBuf>,
    local: Option<PathBuf>,
    roaming: Option<PathBuf>,
    var: fn(&str) -> Option<PathBuf>,
}

impl Roots {
    fn here() -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        Self {
            caches: cache_roots(),
            local: dirs::data_local_dir().filter(|_| cfg!(windows)),
            roaming: dirs::config_dir().filter(|_| cfg!(windows)),
            home,
            var: |name| std::env::var_os(name).map(PathBuf::from),
        }
    }

    fn resolve(&self, place: &str) -> Vec<PathBuf> {
        let under = |root: &Option<PathBuf>, rest: &str| {
            root.iter().map(|r| r.join(rest)).collect::<Vec<_>>()
        };
        if let Some(rest) = place.strip_prefix("cache:") {
            self.caches.iter().map(|c| c.join(rest)).collect()
        } else if let Some(rest) = place.strip_prefix("local:") {
            under(&self.local, rest)
        } else if let Some(rest) = place.strip_prefix("roaming:") {
            under(&self.roaming, rest)
        } else if let Some(rest) = place.strip_prefix('$') {
            let (name, rest) = rest.split_once('/').unwrap_or((rest, ""));
            // `GOCACHE=off` and the like name no directory.
            (self.var)(name)
                .filter(|dir| dir.is_absolute())
                .map(|dir| if rest.is_empty() { dir } else { dir.join(rest) })
                .into_iter()
                .collect()
        } else {
            vec![self.home.join(place.trim_start_matches("~/"))]
        }
    }

    fn places<'a>(&'a self, row: &'a CacheRule) -> impl Iterator<Item = PathBuf> + 'a {
        row.paths.iter().flat_map(|place| self.resolve(place))
    }
}

/// The system's cache directory, and `~/.cache` where that is another one.
///
/// Windows has no cache directory: `%LOCALAPPDATA%` is where programs keep all
/// that belongs to this machine, whole browser profiles included.
pub fn cache_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = dirs::cache_dir()
        .filter(|_| !cfg!(windows))
        .into_iter()
        .chain(dirs::home_dir().map(|h| h.join(".cache")))
        .collect();
    roots.dedup();
    roots
}

/// Every path the table names on this machine, whether it exists or not.
pub fn all_places() -> Vec<PathBuf> {
    let roots = Roots::here();
    rules_in_use()
        .iter()
        .flat_map(|row| roots.places(row))
        .collect()
}

/// The directories of one category.
struct KnownDirsRule(Category);

impl CleanupRule for KnownDirsRule {
    fn name(&self) -> &'static str {
        match self.0 {
            Category::PackageCache => "Package manager caches",
            Category::LlmModels => "Model caches",
            Category::BrowserCache => "Browser caches",
            Category::IdeCache => "Editor caches",
            Category::AppCache => "App caches",
            _ => "Known caches",
        }
    }

    fn category(&self) -> Category {
        self.0
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        scan(&Roots::here(), &rules_in_use(), self.0)
    }
}

fn scan(roots: &Roots, rules: &[CacheRule], category: Category) -> Vec<ScannedEntry> {
    let mut found: Vec<(PathBuf, &CacheRule)> = rules
        .iter()
        .filter(|row| row.category == category)
        .flat_map(|row| roots.places(row).map(move |path| (path, row)))
        .collect();
    // Two templates can name one directory: a variable set to the default, or
    // `Yarn` and `yarn` where names ignore case.
    let mut seen = rustc_hash::FxHashSet::default();
    found.retain(|(path, _)| is_real_dir(path) && seen.insert(identity(path)));

    found
        .into_par_iter()
        .filter_map(|(path, row)| {
            ScannedEntry::measured(path, row.category, row.safety, row.name.as_str())
        })
        .collect()
}

fn is_real_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}

fn identity(path: &Path) -> PathBuf {
    crate::sys::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    // One per category, used by a rule or not: the user's files may add rules
    // to any, after this list is made.
    Category::ALL
        .iter()
        .map(|c| Box::new(KnownDirsRule(*c)) as Box<dyn CleanupRule>)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots(home: &Path) -> Roots {
        Roots {
            home: home.to_path_buf(),
            caches: vec![home.join("Library/Caches"), home.join(".cache")],
            local: Some(home.join("AppData/Local")),
            roaming: None,
            var: |name| match name {
                "GOCACHE" => Some(PathBuf::from("off")),
                "CARGO_HOME" => Some(std::env::temp_dir().join("cargo-home")),
                _ => None,
            },
        }
    }

    #[test]
    fn templates_resolve_to_every_place_and_nowhere_else() {
        let home = std::env::temp_dir().join("me");
        let r = roots(&home);
        assert_eq!(
            r.resolve("cache:pip"),
            [home.join("Library/Caches/pip"), home.join(".cache/pip")]
        );
        assert_eq!(r.resolve("~/.npm/_npx"), [home.join(".npm/_npx")]);
        assert_eq!(
            r.resolve("$CARGO_HOME/git/db"),
            [std::env::temp_dir().join("cargo-home/git/db")]
        );
        assert_eq!(r.resolve("$GOCACHE"), Vec::<PathBuf>::new());
        assert_eq!(r.resolve("$UNSET/x"), Vec::<PathBuf>::new());
        assert_eq!(r.resolve("roaming:Jan"), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_directory_two_templates_name_is_found_once() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = tmp.path().join(".cache/pnpm");
        std::fs::create_dir_all(&store).expect("dir");
        std::fs::write(store.join("blob"), vec![1u8; 8192]).expect("file");
        let mut r = roots(tmp.path());
        r.caches = vec![tmp.path().join(".cache"), tmp.path().join("./.cache")];
        assert_eq!(
            scan(&r, &parse(BUILT_IN).expect("rules"), Category::PackageCache).len(),
            1
        );
    }

    fn built_in() -> Vec<CacheRule> {
        parse(BUILT_IN).expect("caches.toml")
    }

    #[test]
    fn the_built_in_rules_name_every_rule_and_place_once() {
        let mut seen = rustc_hash::FxHashSet::default();
        for rule in built_in() {
            assert!(seen.insert(rule.name.clone()), "{} twice", rule.name);
            assert_ne!(rule.paths, Vec::<String>::new(), "{}", rule.name);
            for path in rule.paths {
                assert!(seen.insert(path.clone()), "{path} is listed twice");
            }
        }
    }

    #[test]
    fn no_built_in_rule_names_a_directory_that_keeps_credentials_or_settings() {
        for path in built_in().iter().flat_map(|r| &r.paths) {
            for kept in [
                "~/.gem",
                "~/.dotnet",
                "~/.cargo",
                "~/.npm",
                "~/.aws",
                "~/.azure",
                "~/.kube",
                "~/.docker",
                "~/.gradle",
                "~/.m2",
                "~/.codex",
                "~/.claude",
                "cache:huggingface",
                "$CARGO_HOME",
                "$HF_HOME",
                "$GRADLE_USER_HOME",
            ] {
                assert_ne!(path, kept);
            }
        }
    }

    #[test]
    fn the_users_files_add_replace_and_turn_off_rules() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join("mine.toml"),
            r#"
            [[cache]]
            name = "Acme builds"
            category = "build"
            safety = "caution"
            paths = ["~/.acme/builds"]

            [[cache]]
            name = "npm cache"
            category = "cache"
            safety = "caution"
            paths = ["~/.npm/_cacache"]

            [[cache]]
            name = "Bun cache"
            category = "cache"
            safety = "safe"
            paths = []
            "#,
        )
        .expect("file");
        std::fs::write(tmp.path().join("notes.txt"), "not a rule file").expect("file");

        let rules = load_from(tmp.path()).expect("rules");
        let find = |name: &str| rules.iter().filter(|r| r.name == name).collect::<Vec<_>>();
        assert_eq!(find("Acme builds")[0].category, Category::BuildArtifact);
        assert_eq!(find("npm cache").len(), 1);
        assert_eq!(find("npm cache")[0].safety, SafetyLevel::Caution);
        assert!(find("Bun cache").is_empty());
        assert_eq!(rules.len(), built_in().len());
    }

    #[test]
    fn a_mistake_in_a_rule_file_is_an_error_that_names_it() {
        let rule = |body: &str| format!("[[cache]]\nname = \"x\"\n{body}");
        for (body, says) in [
            (
                "category = \"cahce\"\nsafety = \"safe\"\npaths = []",
                "cahce",
            ),
            (
                "category = \"cache\"\nsafety = \"error\"\npaths = []",
                "safety",
            ),
            ("category = \"cache\"\nsafety = \"safe\"\npath = []", "path"),
            (
                "category = \"cache\"\nsafety = \"safe\"\npaths = [\"/etc\"]",
                "/etc",
            ),
            (
                "category = \"cache\"\nsafety = \"safe\"\npaths = [\"~/\"]",
                "~/",
            ),
            (
                "category = \"cache\"\nsafety = \"safe\"\npaths = [\"~/a/../..\"]",
                "..",
            ),
        ] {
            let error = format!("{:#}", parse(&rule(body)).expect_err(body));
            assert!(error.contains(says), "{error}");
        }
    }
}
