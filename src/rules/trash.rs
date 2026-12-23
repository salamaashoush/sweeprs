use crate::config::Config;
use crate::rules::CleanupRule;
use crate::rules::contents::Contents;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};

pub struct TrashRule;

impl CleanupRule for TrashRule {
    fn name(&self) -> &'static str {
        "Trash"
    }

    fn category(&self) -> Category {
        Category::Trash
    }

    /// Emptying the Trash removes what is in it. The folder itself carries the
    /// permissions Finder and the desktop's trash implementation expect.
    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let home = dirs::home_dir().unwrap_or_default();
        let trash_path = if cfg!(target_os = "macos") {
            home.join(".Trash")
        } else {
            home.join(".local/share/Trash")
        };
        let mut entries = Vec::new();
        let trash = Contents {
            category: Category::Trash,
            safety: SafetyLevel::Danger,
            description: "Trash",
            untouched_since: None,
        };
        trash.push(&mut entries, &trash_path);
        // Files deleted on an external disk stay on that disk.
        #[cfg(target_os = "macos")]
        for volume in std::fs::read_dir("/Volumes")
            .into_iter()
            .flatten()
            .flatten()
        {
            if volume.file_type().is_ok_and(|t| t.is_dir()) {
                let uid = nix::unistd::getuid().to_string();
                trash.push(&mut entries, &volume.path().join(".Trashes").join(uid));
            }
        }
        entries
    }
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    // The Recycle Bin is the shell's to empty; see `windows.rs`.
    if cfg!(windows) {
        return Vec::new();
    }
    vec![Box::new(TrashRule)]
}
