//! How much one project, agent or session may hold before it is worth saying.
//!
//! A limit counts everything found to belong to an owner, what is in use as much
//! as what could go: a session that is still running is the one that fills the
//! disk.

use rustc_hash::FxHashMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::owners::GroupBy;
use crate::scanner::entry::ScannedEntry;
use crate::util;

/// One `[[limits]]` table of the config.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limit {
    pub per: GroupBy,
    #[serde(serialize_with = "as_size", deserialize_with = "size")]
    pub size: u64,
}

fn size<'de, D: Deserializer<'de>>(input: D) -> Result<u64, D::Error> {
    let text = String::deserialize(input)?;
    match crate::filter::parse_size(&text) {
        Ok(size) if size > 0 => Ok(size),
        _ => Err(serde::de::Error::custom(format!(
            "\"{text}\" is not a size like 500M or 20G"
        ))),
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)] // what serde calls it with
fn as_size<S: Serializer>(size: &u64, output: S) -> Result<S::Ok, S::Error> {
    output.serialize_str(&format!("{size}"))
}

/// An owner over a limit.
#[derive(Debug, PartialEq, Eq)]
pub struct Excess {
    pub per: GroupBy,
    pub owner: String,
    pub size: u64,
    pub limit: u64,
}

impl Excess {
    pub fn describe(&self) -> String {
        format!(
            "{} {} holds {}, over its limit of {}",
            self.per.label(),
            self.owner,
            util::human_size(self.size),
            util::human_size(self.limit)
        )
    }
}

/// Every owner over one of `limits`, the furthest over first.
pub fn exceeded(limits: &[Limit], entries: &[ScannedEntry]) -> Vec<Excess> {
    let mut excesses: Vec<Excess> = limits
        .iter()
        .flat_map(|limit| {
            let mut held: FxHashMap<String, u64> = FxHashMap::default();
            for entry in entries {
                if let Some(owner) = limit.per.owner_of(entry) {
                    *held.entry(owner).or_default() += entry.size + entry.in_use;
                }
            }
            held.into_iter()
                .filter(|(_, size)| *size > limit.size)
                .map(|(owner, size)| Excess {
                    per: limit.per,
                    owner,
                    size,
                    limit: limit.size,
                })
        })
        .collect();
    excesses.sort_by_key(|e| std::cmp::Reverse(e.size - e.limit));
    excesses
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owners::{Owner, SessionName};
    use crate::scanner::entry::{Category, SafetyLevel};

    #[derive(Deserialize)]
    struct Config {
        limits: Vec<Limit>,
    }

    #[test]
    fn what_a_session_is_using_counts_towards_its_limit() {
        let entry = |session: Option<&str>, size: u64, in_use: u64| ScannedEntry {
            in_use,
            owner: Owner {
                session: session.map(|id| SessionName {
                    id: id.to_owned(),
                    title: None,
                }),
                ..Owner::default()
            },
            ..ScannedEntry::new(
                "/x".into(),
                size,
                Category::AgentLeftovers,
                SafetyLevel::Caution,
                "",
            )
        };
        let config: Config =
            toml::from_str("[[limits]]\nper = \"session\"\nsize = \"1K\"\n").expect("limits");
        let entries = [
            entry(Some("busy"), 100, 2000),
            entry(Some("small"), 1000, 0),
            entry(Some("many"), 600, 0),
            entry(Some("many"), 600, 0),
            entry(None, 5000, 0),
        ];
        let over = exceeded(&config.limits, &entries);
        let names: Vec<_> = over.iter().map(|e| (e.owner.as_str(), e.size)).collect();
        assert_eq!(names, [("busy", 2100), ("many", 1200)]);
    }

    #[test]
    fn a_limit_that_says_nothing_is_an_error() {
        for wrong in [
            "per = \"session\"\nsize = \"0\"",
            "per = \"team\"\nsize = \"1G\"",
        ] {
            assert!(toml::from_str::<Config>(&format!("[[limits]]\n{wrong}\n")).is_err());
        }
    }
}
