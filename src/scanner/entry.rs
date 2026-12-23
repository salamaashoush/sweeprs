use std::fmt;
use std::path::PathBuf;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::owners::Owner;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    PackageCache,
    BuildArtifact,
    InstalledDeps,
    BrowserCache,
    IdeCache,
    Toolchain,
    Docker,
    LogFile,
    Trash,
    OldDownload,
    LargeFile,
    Duplicate,
    MacosSpecific,
    LinuxSpecific,
    AppCache,
    SystemJunk,
    MobileBackup,
    LlmModels,
    Simulator,
    AiTools,
    AgentSession,
    StaleProject,
    AgentLeftovers,
}

impl Category {
    pub const ALL: &[Self] = &[
        Self::PackageCache,
        Self::BuildArtifact,
        Self::InstalledDeps,
        Self::BrowserCache,
        Self::IdeCache,
        Self::Toolchain,
        Self::Docker,
        Self::LogFile,
        Self::Trash,
        Self::OldDownload,
        Self::LargeFile,
        Self::Duplicate,
        Self::MacosSpecific,
        Self::LinuxSpecific,
        Self::AppCache,
        Self::SystemJunk,
        Self::MobileBackup,
        Self::LlmModels,
        Self::Simulator,
        Self::AiTools,
        Self::AgentSession,
        Self::StaleProject,
        Self::AgentLeftovers,
    ];

    /// The name used on the command line, in the config and in rule files.
    pub fn arg(self) -> &'static str {
        match self {
            Self::PackageCache => "cache",
            Self::BuildArtifact => "build",
            Self::InstalledDeps => "deps",
            Self::BrowserCache => "browser",
            Self::IdeCache => "ide",
            Self::Toolchain => "toolchain",
            Self::Docker => "docker",
            Self::LogFile => "logs",
            Self::Trash => "trash",
            Self::OldDownload => "downloads",
            Self::LargeFile => "large-files",
            Self::Duplicate => "duplicates",
            Self::MacosSpecific => "macos",
            Self::LinuxSpecific => "linux",
            Self::AppCache => "app-cache",
            Self::SystemJunk => "system-junk",
            Self::MobileBackup => "mobile-backup",
            Self::LlmModels => "llm",
            Self::Simulator => "simulator",
            Self::AiTools => "ai",
            Self::AgentSession => "agent-sessions",
            Self::StaleProject => "stale-project",
            Self::AgentLeftovers => "agent-leftovers",
        }
    }

    /// Other names configs in use today may have.
    fn aliases(self) -> &'static [&'static str] {
        match self {
            Self::LlmModels => &["llm-models"],
            Self::Simulator => &["simulators"],
            Self::AiTools => &["ai-tools"],
            Self::AgentSession => &["agent-session", "sessions"],
            Self::StaleProject => &["stale-projects"],
            Self::AgentLeftovers => &["leftovers"],
            _ => &[],
        }
    }

    pub fn from_arg(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|c| c.arg() == name || c.aliases().contains(&name))
    }

    pub fn default_safety(self) -> SafetyLevel {
        match self {
            Self::PackageCache
            | Self::BuildArtifact
            | Self::InstalledDeps
            | Self::BrowserCache
            | Self::IdeCache
            | Self::AppCache => SafetyLevel::Safe,
            Self::Toolchain
            | Self::Docker
            | Self::LogFile
            | Self::OldDownload
            | Self::MacosSpecific
            | Self::LinuxSpecific
            | Self::SystemJunk
            | Self::MobileBackup
            | Self::LlmModels
            | Self::Simulator
            | Self::AiTools
            | Self::StaleProject
            | Self::AgentLeftovers => SafetyLevel::Caution,
            // Transcripts, chat history and rewind checkpoints have no second
            // copy anywhere. Deleting them is not a cache miss, it is the
            // record of the work.
            Self::AgentSession | Self::Trash | Self::LargeFile | Self::Duplicate => {
                SafetyLevel::Danger
            }
        }
    }
}

impl clap::ValueEnum for Category {
    fn value_variants<'a>() -> &'a [Self] {
        Self::ALL
    }

    fn to_possible_value(&self) -> Option<clap::builder::PossibleValue> {
        Some(clap::builder::PossibleValue::new(self.arg()).aliases(self.aliases()))
    }
}

impl fmt::Display for Category {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PackageCache => write!(f, "Package Caches"),
            Self::BuildArtifact => write!(f, "Build Artifacts"),
            Self::InstalledDeps => write!(f, "Installed Dependencies"),
            Self::BrowserCache => write!(f, "Browser Caches"),
            Self::IdeCache => write!(f, "IDE Caches"),
            Self::Toolchain => write!(f, "Toolchains"),
            Self::Docker => write!(f, "Docker"),
            Self::LogFile => write!(f, "Log Files"),
            Self::Trash => write!(f, "Trash"),
            Self::OldDownload => write!(f, "Old Downloads"),
            Self::LargeFile => write!(f, "Large Files"),
            Self::Duplicate => write!(f, "Duplicates"),
            Self::MacosSpecific => write!(f, "macOS Specific"),
            Self::LinuxSpecific => write!(f, "Linux Specific"),
            Self::AppCache => write!(f, "App Caches"),
            Self::SystemJunk => write!(f, "System Junk"),
            Self::MobileBackup => write!(f, "Mobile Backups"),
            Self::LlmModels => write!(f, "LLM Models"),
            Self::Simulator => write!(f, "Simulators"),
            Self::AiTools => write!(f, "AI Tools"),
            Self::AgentSession => write!(f, "AI Agent Sessions"),
            Self::StaleProject => write!(f, "Stale Projects"),
            Self::AgentLeftovers => write!(f, "Agent Leftovers"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyLevel {
    Safe,
    Caution,
    Danger,
    /// Scan failed for this entry (tool not available, daemon not running, timeout, etc.)
    Error,
}

impl fmt::Display for SafetyLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Safe => write!(f, "Safe"),
            Self::Caution => write!(f, "Caution"),
            Self::Danger => write!(f, "Danger"),
            Self::Error => write!(f, "Error"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScannedEntry {
    pub path: PathBuf,
    pub size: u64,
    pub category: Category,
    pub safety: SafetyLevel,
    pub description: String,
    pub item_count: Option<usize>,
    /// Bytes it grew by since the moment the scan is compared with; negative
    /// when it shrank. `None` when nothing is known of it from then.
    #[serde(default)]
    pub growth: Option<i64>,
    #[serde(default)]
    pub owner: Owner,
    /// Bytes it holds that a clean leaves alone, being in use.
    #[serde(default)]
    pub in_use: u64,
}

impl ScannedEntry {
    pub fn new(
        path: PathBuf,
        size: u64,
        category: Category,
        safety: SafetyLevel,
        description: impl Into<String>,
    ) -> Self {
        Self {
            path,
            size,
            category,
            safety,
            description: description.into(),
            item_count: None,
            growth: None,
            owner: Owner::default(),
            in_use: 0,
        }
    }

    /// An entry for what is at `path`, sized now; `None` if deleting it would
    /// free nothing.
    pub fn measured(
        path: PathBuf,
        category: Category,
        safety: SafetyLevel,
        description: impl Into<String>,
    ) -> Option<Self> {
        Self::at_least(1, path, category, safety, description)
    }

    /// As `measured`, and `None` below `min_size` bytes.
    pub fn at_least(
        min_size: u64,
        path: PathBuf,
        category: Category,
        safety: SafetyLevel,
        description: impl Into<String>,
    ) -> Option<Self> {
        let size = super::walker::dir_size(&path);
        (size >= min_size).then(|| Self::new(path, size, category, safety, description))
    }

    /// Growth worth a mention next to sizes in gigabytes.
    pub fn grew_noticeably(&self) -> bool {
        self.growth.is_some_and(|g| g >= Self::NOTICEABLE)
    }

    pub const NOTICEABLE: i64 = 10 * 1_048_576;

    pub fn with_count(mut self, count: usize) -> Self {
        self.item_count = Some(count);
        self
    }
}

/// What a listing puts first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Order {
    #[default]
    Size,
    Growth,
}

impl Order {
    /// The figure to sort by, largest first.
    pub fn weight(self, size: u64, growth: Option<i64>) -> i64 {
        match self {
            Self::Size => i64::try_from(size).unwrap_or(i64::MAX),
            Self::Growth => growth.unwrap_or(0),
        }
    }
}

/// The earlier moment a scan is compared with.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Comparison {
    pub at: SystemTime,
    /// The first scan there was, later than the moment asked for.
    pub is_first_scan: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanResult {
    pub entries: Vec<ScannedEntry>,
    pub total_size: u64,
    pub disk_info: Option<DiskInfo>,
    pub scan_duration_secs: Option<f64>,
    /// When the scan began: what changed later is not what it found.
    #[serde(default)]
    pub scanned_at: Option<SystemTime>,
    /// What `growth` is measured from.
    #[serde(default)]
    pub compared_with: Option<Comparison>,
}

impl ScanResult {
    /// Leave only what grew, for a listing that asks about that.
    pub fn keep_grown(&mut self) {
        self.entries.retain(ScannedEntry::grew_noticeably);
        self.total_size = self.entries.iter().map(|e| e.size).sum();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumeInfo {
    pub name: String,
    pub mount_point: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    pub usage_percent: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskInfo {
    pub name: String,
    pub mount_point: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    pub usage_percent: f64,
    pub purgeable_bytes: Option<u64>,
    pub snapshot_bytes: u64,
    /// Size of locally cached iCloud Drive files that could be evicted.
    pub icloud_local_bytes: Option<u64>,
    /// Estimated size consumed by system and apps (not user data).
    pub system_app_bytes: Option<u64>,
    /// Other mounted APFS volumes (non-root).
    #[serde(default)]
    pub other_volumes: Vec<VolumeInfo>,
    /// Estimated bytes reclaimable by deleting old Time Machine snapshots.
    #[serde(default)]
    pub tm_reclaimable_bytes: Option<u64>,
}
