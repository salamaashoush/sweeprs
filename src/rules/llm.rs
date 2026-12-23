use std::path::PathBuf;

use crate::config::Config;
use crate::rules::CleanupRule;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};

/// Models Ollama has pulled or built.
///
/// Its store is a set of blobs that several models share and manifests that say
/// which model uses which. Deleting one half leaves models that are listed and
/// do not run, so each model is offered by itself and goes through `ollama rm`.
pub struct OllamaModelsRule;

pub const PREFIX: &str = "ollama:";

impl CleanupRule for OllamaModelsRule {
    fn name(&self) -> &'static str {
        "Ollama models"
    }

    fn category(&self) -> Category {
        Category::LlmModels
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        let listed = crate::scanner::cli_cache::get("ollama_list");
        let models = listed.map_or_default(|r| parse_models(&r.stdout));
        if !models.is_empty() {
            return models
                .into_iter()
                .map(|(name, size)| {
                    ScannedEntry::new(
                        PathBuf::from(format!("{PREFIX}{name}")),
                        size,
                        Category::LlmModels,
                        SafetyLevel::Caution,
                        format!("Ollama model {name}"),
                    )
                })
                .collect();
        }
        // The server is not running: the whole store is all there is to offer.
        let store = std::env::var_os("OLLAMA_MODELS").map_or_else(
            || dirs::home_dir().unwrap_or_default().join(".ollama/models"),
            PathBuf::from,
        );
        ScannedEntry::measured(
            store,
            Category::LlmModels,
            SafetyLevel::Caution,
            "Ollama models, all of them",
        )
        .into_iter()
        .collect()
    }
}

/// Parse `ollama list`: `NAME  ID  SIZE  MODIFIED`, as in
/// `llama3:8b  365c0bd3c000  4.7 GB  2 weeks ago`.
fn parse_models(stdout: &str) -> Vec<(String, u64)> {
    stdout
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let (name, _id, number, unit) =
                (words.next()?, words.next()?, words.next()?, words.next()?);
            let size = crate::util::parse_decimal_size(&format!("{number}{unit}"))?;
            Some((name.to_owned(), size))
        })
        .collect()
}

/// Remove the model an `ollama:` entry names.
pub fn clean_model(path_str: &str) -> std::io::Result<()> {
    let name = path_str.strip_prefix(PREFIX).unwrap_or(path_str);
    crate::util::run_checked(&["ollama", "rm", name], std::time::Duration::from_secs(120))
        .map(|_| ())
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    vec![Box::new(OllamaModelsRule)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_listed_model_has_its_name_and_size() {
        let out = "NAME          ID              SIZE      MODIFIED\nllama3:8b     365c0bd3c000    4.7 GB    2 weeks ago\nnomic-embed-text:latest 0a109f422b47 274 MB 3 days ago\n";
        assert_eq!(
            parse_models(out),
            [
                ("llama3:8b".to_owned(), 4_700_000_000),
                ("nomic-embed-text:latest".to_owned(), 274_000_000),
            ]
        );
    }
}
