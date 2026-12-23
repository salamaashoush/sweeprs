use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::scanner::entry::SafetyLevel;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub general: GeneralConfig,
    pub scan: ScanConfig,
    pub categories: CategoriesConfig,
    pub monitor: MonitorConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    /// Ask before deleting in the TUI. Danger items are asked about regardless.
    #[serde(alias = "confirmBeforeDelete")]
    pub confirm_before_delete: bool,
    /// Whether `clean` only lists what it would delete unless given `--force`.
    #[serde(alias = "cliDryRunDefault")]
    pub cli_dry_run_default: bool,
    /// What `scan` prints: "table" or "json".
    #[serde(alias = "outputFormat")]
    pub output_format: String,
    #[serde(alias = "globalExcludes")]
    pub global_excludes: Vec<String>,
    /// Default categories for `sweeprs clean` when no category is specified.
    /// If empty, all enabled categories are used (original behavior).
    /// Example: `["cache", "build", "browser", "ide", "app-cache"]`
    #[serde(alias = "defaultCleanCategories")]
    pub default_clean_categories: Vec<String>,
    /// Categories to remove from the default clean list.
    /// Easier than rewriting `default_clean_categories` when you only want to skip a few.
    /// Example: `["trash", "llm"]` keeps all defaults except trash and LLM models.
    #[serde(alias = "excludeCleanCategories")]
    pub exclude_clean_categories: Vec<String>,
    /// Default safety level for `sweeprs clean` when --all is not passed.
    /// "safe" = only Safe items, "caution" = Safe + Caution, "all" = everything.
    #[serde(alias = "defaultCleanSafety")]
    pub default_clean_safety: String,
    /// Default directory for `--archive` mode. If empty, archives are placed
    /// next to the original directory.
    #[serde(alias = "archiveDir")]
    pub archive_dir: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ScanConfig {
    pub threads: usize,
    /// Project search roots for build/deps/gitignored scanning.
    /// Paths relative to home directory (e.g. "Workspace") or absolute.
    /// Defaults to: Workspace, Projects, Developer, Code, src, dev
    #[serde(alias = "projectRoots")]
    pub project_roots: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CategoriesConfig {
    #[serde(alias = "downloadAgeDays")]
    pub download_age_days: u64,
    #[serde(alias = "largeFileThreshold")]
    pub large_file_threshold: u64,
    #[serde(alias = "largeFileDirs")]
    pub large_file_dirs: Vec<String>,
    #[serde(alias = "enableDuplicates")]
    pub enable_duplicates: bool,
    #[serde(alias = "duplicateMinSize")]
    pub duplicate_min_size: u64,
    #[serde(alias = "duplicateDirs")]
    pub duplicate_dirs: Vec<String>,
    pub enabled: EnabledCategories,
    /// A temp file or agent scratch directory is offered once nothing in it has
    /// changed for this many hours (default: 24).
    #[serde(alias = "tempAgeHours")]
    pub temp_age_hours: u64,
    /// Days since last commit to consider a project stale (default: 90)
    #[serde(alias = "staleProjectDays")]
    pub stale_project_days: u64,
    /// Minimum bytes a `git gc` must be able to reclaim before a repo is listed.
    /// Repacking a repo that is already tidy costs minutes and returns nothing.
    #[serde(alias = "gitGcMinReclaim")]
    pub git_gc_min_reclaim: u64,
    /// Seconds a single `git gc` may run before it is stopped.
    #[serde(alias = "gitGcTimeoutSecs")]
    pub git_gc_timeout_secs: u64,
    /// An AI agent session is only offered once untouched for this many days.
    /// Below it, `--resume` and rewind still reach the session.
    #[serde(alias = "agentSessionDays")]
    pub agent_session_days: u64,
    /// Editor local file history (the Timeline view) older than this many days
    /// is offered; newer revisions are kept.
    #[serde(alias = "editorHistoryDays")]
    pub editor_history_days: u64,
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EnabledCategories {
    #[serde(alias = "packageCache")]
    pub package_cache: bool,
    #[serde(alias = "buildArtifact")]
    pub build_artifact: bool,
    #[serde(alias = "installedDeps")]
    pub installed_deps: bool,
    #[serde(alias = "browserCache")]
    pub browser_cache: bool,
    #[serde(alias = "ideCache")]
    pub ide_cache: bool,
    #[serde(alias = "rustToolchain")]
    pub rust_toolchain: bool,
    pub docker: bool,
    #[serde(alias = "logFile")]
    pub log_file: bool,
    pub trash: bool,
    #[serde(alias = "oldDownload")]
    pub old_download: bool,
    #[serde(alias = "largeFile")]
    pub large_file: bool,
    pub duplicate: bool,
    #[serde(alias = "macosSpecific")]
    pub macos_specific: bool,
    #[serde(alias = "linuxSpecific")]
    pub linux_specific: bool,
    #[serde(alias = "appCache")]
    pub app_cache: bool,
    #[serde(alias = "systemJunk")]
    pub system_junk: bool,
    #[serde(alias = "mobileBackup")]
    pub mobile_backup: bool,
    #[serde(alias = "llmModels")]
    pub llm_models: bool,
    pub simulator: bool,
    #[serde(alias = "aiTools")]
    pub ai_tools: bool,
    #[serde(alias = "agentSession")]
    pub agent_session: bool,
    #[serde(alias = "staleProject")]
    pub stale_project: bool,
    #[serde(alias = "agentLeftovers")]
    pub agent_leftovers: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MonitorConfig {
    #[serde(alias = "pollIntervalSecs")]
    pub poll_interval_secs: u64,
    #[serde(alias = "warningThresholdPercent")]
    pub warning_threshold_percent: u8,
    #[serde(alias = "criticalThresholdPercent")]
    pub critical_threshold_percent: u8,
    /// When true, the monitor daemon will auto-clean safe items when disk exceeds warning threshold
    #[serde(alias = "autoClean")]
    pub auto_clean: bool,
    /// Categories to auto-clean (same names as CLI args: cache, build, browser, etc.)
    /// If empty, defaults to: cache, build, browser, ide, app-cache
    #[serde(alias = "autoCleanCategories")]
    pub auto_clean_categories: Vec<String>,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            confirm_before_delete: true,
            cli_dry_run_default: true,
            output_format: "table".to_owned(),
            global_excludes: Vec::new(),
            // Default categories cover all safe-to-clean items on a dev machine.
            // Empty list means "all enabled categories" for backwards compat,
            // but we ship explicit defaults so users know what will be cleaned.
            default_clean_categories: {
                let mut cats = vec![
                    "cache".to_owned(),
                    "build".to_owned(),
                    "deps".to_owned(),
                    "browser".to_owned(),
                    "ide".to_owned(),
                    "app-cache".to_owned(),
                    "logs".to_owned(),
                    "system-junk".to_owned(),
                    "stale-project".to_owned(),
                    "agent-leftovers".to_owned(),
                    "docker".to_owned(),
                    "toolchain".to_owned(),
                    "trash".to_owned(),
                    "llm".to_owned(),
                    "mobile-backup".to_owned(),
                ];
                if cfg!(target_os = "macos") {
                    cats.push("macos".to_owned());
                }
                if cfg!(target_os = "linux") {
                    cats.push("linux".to_owned());
                }
                cats
            },
            exclude_clean_categories: Vec::new(),
            // "caution" = Safe + Caution items. On a dev machine, caution-level
            // items (temp files, old downloads, stale project artifacts, docker
            // images) are all regeneratable.
            default_clean_safety: "caution".to_owned(),
            archive_dir: None,
        }
    }
}

impl Default for CategoriesConfig {
    fn default() -> Self {
        Self {
            download_age_days: 30,
            large_file_threshold: 262_144_000, // 250 MB
            large_file_dirs: vec!["~/Downloads".to_owned(), "~/Desktop".to_owned()],
            enable_duplicates: false,
            duplicate_min_size: 1_048_576,
            duplicate_dirs: Vec::new(),
            enabled: EnabledCategories::default(),
            temp_age_hours: 24,
            stale_project_days: 60,
            git_gc_min_reclaim: 52_428_800, // 50 MB
            git_gc_timeout_secs: 300,
            agent_session_days: 30,
            editor_history_days: 30,
        }
    }
}

impl Default for EnabledCategories {
    fn default() -> Self {
        Self {
            package_cache: true,
            build_artifact: true,
            installed_deps: true,
            browser_cache: true,
            ide_cache: true,
            rust_toolchain: true,
            docker: true,
            log_file: true,
            trash: true,
            old_download: true,
            large_file: true,
            duplicate: false,
            macos_specific: true,
            linux_specific: true,
            app_cache: true,
            system_junk: true,
            mobile_backup: true,
            llm_models: true,
            simulator: true,
            ai_tools: true,
            agent_session: true,
            stale_project: true,
            agent_leftovers: true,
        }
    }
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            poll_interval_secs: 3600,
            warning_threshold_percent: 80,
            critical_threshold_percent: 90,
            auto_clean: true,
            auto_clean_categories: vec![
                "cache".to_owned(),
                "build".to_owned(),
                "browser".to_owned(),
                "ide".to_owned(),
                "app-cache".to_owned(),
                "system-junk".to_owned(),
                "logs".to_owned(),
                "docker".to_owned(),
                "toolchain".to_owned(),
            ],
        }
    }
}

impl Config {
    pub fn config_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("~/.config"))
            .join("sweeprs")
            .join("config.toml")
    }

    pub fn load() -> Result<Self> {
        let path = Self::config_path();
        if path.exists() {
            let contents = std::fs::read_to_string(&path)?;
            let config: Self = toml::from_str(&contents)
                .with_context(|| format!("invalid config {}", path.display()))?;
            config
                .validate()
                .with_context(|| format!("invalid config {}", path.display()))?;
            Ok(config)
        } else {
            Ok(Self::default())
        }
    }

    /// Reject what would otherwise be ignored in silence. A misspelled
    /// category or a pattern that does not parse is a protection the user
    /// believes is there.
    fn validate(&self) -> Result<()> {
        let lists = [
            (
                "default_clean_categories",
                &self.general.default_clean_categories,
            ),
            (
                "exclude_clean_categories",
                &self.general.exclude_clean_categories,
            ),
            ("auto_clean_categories", &self.monitor.auto_clean_categories),
        ];
        for (list, names) in lists {
            for name in names {
                if Self::parse_category(name).is_none() {
                    bail!("{list}: unknown category \"{name}\"; see `sweeprs categories`");
                }
            }
        }
        self.default_clean_level()?;
        if !matches!(self.general.output_format.as_str(), "table" | "json") {
            bail!(
                "output_format: \"{}\" is not \"table\" or \"json\"",
                self.general.output_format
            );
        }
        crate::filter::PathExcludes::new(&self.general.global_excludes)?;
        Ok(())
    }

    /// The least safe level `clean` takes without `--all`.
    pub fn default_clean_level(&self) -> Result<SafetyLevel> {
        match self.general.default_clean_safety.as_str() {
            "safe" => Ok(SafetyLevel::Safe),
            "caution" => Ok(SafetyLevel::Caution),
            "all" => Ok(SafetyLevel::Danger),
            other => {
                bail!("default_clean_safety: \"{other}\" is not \"safe\", \"caution\" or \"all\"")
            }
        }
    }

    pub fn save_default(path: &Path) -> Result<()> {
        let config = Self::default();
        let contents = toml::to_string_pretty(&config)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, contents)?;
        Ok(())
    }

    pub fn is_category_enabled(&self, category: crate::scanner::entry::Category) -> bool {
        use crate::scanner::entry::Category;
        match category {
            Category::PackageCache => self.categories.enabled.package_cache,
            Category::BuildArtifact => self.categories.enabled.build_artifact,
            Category::InstalledDeps => self.categories.enabled.installed_deps,
            Category::BrowserCache => self.categories.enabled.browser_cache,
            Category::IdeCache => self.categories.enabled.ide_cache,
            Category::Toolchain => self.categories.enabled.rust_toolchain,
            Category::Docker => self.categories.enabled.docker,
            Category::LogFile => self.categories.enabled.log_file,
            Category::Trash => self.categories.enabled.trash,
            Category::OldDownload => self.categories.enabled.old_download,
            Category::LargeFile => self.categories.enabled.large_file,
            Category::Duplicate => self.categories.enabled.duplicate,
            Category::MacosSpecific => self.categories.enabled.macos_specific,
            Category::LinuxSpecific => self.categories.enabled.linux_specific,
            Category::AppCache => self.categories.enabled.app_cache,
            Category::SystemJunk => self.categories.enabled.system_junk,
            Category::MobileBackup => self.categories.enabled.mobile_backup,
            Category::LlmModels => self.categories.enabled.llm_models,
            Category::Simulator => self.categories.enabled.simulator,
            Category::AiTools => self.categories.enabled.ai_tools,
            Category::AgentSession => self.categories.enabled.agent_session,
            Category::StaleProject => self.categories.enabled.stale_project,
            Category::AgentLeftovers => self.categories.enabled.agent_leftovers,
        }
    }

    /// Parse a category name string (as used in CLI args / config) into a `Category`.
    pub fn parse_category(name: &str) -> Option<crate::scanner::entry::Category> {
        use crate::scanner::entry::Category;
        match name {
            "cache" => Some(Category::PackageCache),
            "build" => Some(Category::BuildArtifact),
            "deps" => Some(Category::InstalledDeps),
            "browser" => Some(Category::BrowserCache),
            "ide" => Some(Category::IdeCache),
            "toolchain" => Some(Category::Toolchain),
            "docker" => Some(Category::Docker),
            "logs" => Some(Category::LogFile),
            "trash" => Some(Category::Trash),
            "downloads" => Some(Category::OldDownload),
            "large-files" => Some(Category::LargeFile),
            "duplicates" => Some(Category::Duplicate),
            "macos" => Some(Category::MacosSpecific),
            "linux" => Some(Category::LinuxSpecific),
            "app-cache" => Some(Category::AppCache),
            "system-junk" => Some(Category::SystemJunk),
            "mobile-backup" => Some(Category::MobileBackup),
            "llm" | "llm-models" => Some(Category::LlmModels),
            "simulator" | "simulators" => Some(Category::Simulator),
            "ai" | "ai-tools" => Some(Category::AiTools),
            "agent-sessions" | "agent-session" | "sessions" => Some(Category::AgentSession),
            "stale-project" | "stale-projects" => Some(Category::StaleProject),
            "agent-leftovers" | "leftovers" => Some(Category::AgentLeftovers),
            _ => None,
        }
    }

    /// The categories a bare `clean` covers: the configured list, or every
    /// category, minus `exclude_clean_categories` and disabled ones.
    pub fn default_clean_categories(&self) -> Vec<crate::scanner::entry::Category> {
        // Parse the exclude list into a set for O(1) lookup
        let excludes: rustc_hash::FxHashSet<_> = self
            .general
            .exclude_clean_categories
            .iter()
            .filter_map(|s| Self::parse_category(s))
            .collect();

        let listed: Vec<_> = if self.general.default_clean_categories.is_empty() {
            crate::scanner::entry::Category::ALL.to_vec()
        } else {
            self.general
                .default_clean_categories
                .iter()
                .filter_map(|s| Self::parse_category(s))
                .collect()
        };
        listed
            .into_iter()
            .filter(|cat| !excludes.contains(cat) && self.is_category_enabled(*cat))
            .collect()
    }

    /// Get the auto-clean categories from config.
    pub fn auto_clean_categories(&self) -> Vec<crate::scanner::entry::Category> {
        self.monitor
            .auto_clean_categories
            .iter()
            .filter_map(|s| Self::parse_category(s))
            .collect()
    }

    pub fn temp_age(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.categories.temp_age_hours.max(1) * 3600)
    }

    pub fn git_gc_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.categories.git_gc_timeout_secs.max(1))
    }

    pub fn expand_path(path: &str) -> PathBuf {
        if let Some(stripped) = path.strip_prefix("~/") {
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("/"))
                .join(stripped)
        } else {
            PathBuf::from(path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::entry::Category;

    fn parse(text: &str) -> Config {
        toml::from_str(text).expect("toml")
    }

    #[test]
    fn the_defaults_are_valid_and_never_take_danger_unasked() {
        let config = Config::default();
        config.validate().expect("valid");
        assert!(config.default_clean_level().expect("level") < SafetyLevel::Danger);
    }

    #[test]
    fn the_example_config_says_what_the_defaults_are() {
        let example = parse(include_str!("../config.example.toml"));
        example.validate().expect("valid");
        assert_eq!(
            toml::to_string(&example.categories).expect("toml"),
            toml::to_string(&Config::default().categories).expect("toml")
        );
    }

    #[test]
    fn excluding_every_category_cleans_none_rather_than_all() {
        let config = parse(
            "[general]\ndefault_clean_categories = [\"trash\"]\nexclude_clean_categories = [\"trash\"]\n",
        );
        assert_eq!(config.default_clean_categories(), Vec::<Category>::new());
    }

    #[test]
    fn a_disabled_category_is_not_cleaned_by_default() {
        let config = parse("[categories.enabled]\ndocker = false\n");
        let cats = config.default_clean_categories();
        assert!(!cats.contains(&Category::Docker));
        assert!(cats.contains(&Category::PackageCache));
    }

    #[test]
    fn a_misspelled_protection_is_an_error() {
        for text in [
            "[general]\nexclude_clean_categories = [\"dokcer\"]\n",
            "[general]\ndefault_clean_safety = \"Safe\"\n",
            "[general]\nglobal_excludes = [\"/work/{app\"]\n",
        ] {
            assert!(parse(text).validate().is_err(), "{text}");
        }
    }
}
