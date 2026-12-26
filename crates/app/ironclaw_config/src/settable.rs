//! The `config.toml` fields that may be changed one at a time by something
//! other than a person with an editor (an agent, on the person's behalf).
//!
//! A field is listed only when all of this holds: a running ZLO reads it, no
//! value [`SettableField::check`] lets through can keep ZLO from starting,
//! and it does not say whose installation this is, where it listens, where it
//! stores things or how it is reached. The boot code checks some ranges the
//! parser does not (`[runner]`, `[trigger_poller]`); they are repeated here,
//! because a value refused at boot is found out only once ZLO is gone.
//!
//! None of them applies live ([`crate::config_key_reloadability`]).

use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config_file::{
    RebornConfigFile, RebornConfigFileError, RebornConfigFileUpdateError, acquire_update_lock,
    load_edit_document, write_edit_document,
};

/// The memory provider that declares the upkeep `curation_interval_turns`
/// turns on; with another one bound the key fails startup.
const NATIVE_MEMORY_PROVIDER: &str = "ironclaw.memory";
const CURATION_FIELD: &str = "curation_interval_turns";

/// A value of a settable field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SettableValue {
    Switch(bool),
    Whole(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettableKind {
    Switch,
    /// A whole number in this range, both ends included.
    Whole {
        min: u64,
        max: u64,
    },
}

/// One field: `[section] name`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettableField {
    pub section: &'static str,
    pub name: &'static str,
    pub kind: SettableKind,
    /// What it does and what holds without it, for a person.
    pub about: &'static str,
}

const fn whole(
    section: &'static str,
    name: &'static str,
    (min, max): (u64, u64),
    about: &'static str,
) -> SettableField {
    SettableField {
        section,
        name,
        kind: SettableKind::Whole { min, max },
        about,
    }
}

const fn switch(section: &'static str, name: &'static str, about: &'static str) -> SettableField {
    SettableField {
        section,
        name,
        kind: SettableKind::Switch,
        about,
    }
}

/// Far more turns at once than one computer runs, far fewer than the
/// scheduler's own ceiling.
const MOST_AT_ONCE: u64 = 1_024;

pub const SETTABLE_FIELDS: &[SettableField] = &[
    whole(
        "runner",
        "worker_count",
        (0, MOST_AT_ONCE),
        "Turns ZLO's own agent runs at once. 0 is no limit; 16 when not set",
    ),
    whole(
        "runner",
        "max_concurrent_runs_per_user",
        (0, MOST_AT_ONCE),
        "Turns one person has running at once. 0 is no limit",
    ),
    whole(
        "runner",
        "max_concurrent_trigger_runs",
        (0, MOST_AT_ONCE),
        "Scheduled turns running at once. 0 is no limit",
    ),
    whole(
        "runner",
        "max_concurrent_conversation_runs",
        (0, MOST_AT_ONCE),
        "Chat turns running at once. 0 is no limit",
    ),
    whole(
        "runner",
        "max_concurrent_unbound_runs",
        (0, MOST_AT_ONCE),
        "Background turns without a chat running at once. 0 is no limit",
    ),
    // Half the 90 s process lease (`MAX_HEARTBEAT_INTERVAL_WITHIN_LEASE`).
    whole(
        "runner",
        "heartbeat_interval_secs",
        (1, 45),
        "Seconds between the signs of life of a running turn",
    ),
    whole(
        "runner",
        "poll_interval_ms",
        (10, 60_000),
        "Milliseconds between looks for turns that wait to run",
    ),
    switch(
        "skills",
        "regex_activation_enabled",
        "Whether a skill's patterns load it by themselves; its keywords and its name still do",
    ),
    switch(
        "trigger_poller",
        "enabled",
        "Whether scheduled automations run at all",
    ),
    whole(
        "trigger_poller",
        "poll_interval_secs",
        (1, 3_600),
        "Seconds between looks for automations that are due; 30 when not set",
    ),
    whole(
        "trigger_poller",
        "fires_per_tick",
        (1, 1_000),
        "Automations started in one look; 32 when not set",
    ),
    whole(
        "trigger_poller",
        "startup_jitter_max_secs",
        (0, 3_600),
        "The longest random wait before the first look",
    ),
    whole(
        "trigger_poller",
        "tick_jitter_max_secs",
        (0, 3_600),
        "The longest random wait added to each look",
    ),
    whole(
        "memory",
        CURATION_FIELD,
        (2, 10_000),
        "Tidy the memory document after this many turns, which costs model use. Not set: never",
    ),
];

#[derive(Debug, Error)]
pub enum SettableError {
    /// The value does not fit; the words are for whoever asked.
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Read(#[from] RebornConfigFileError),
    #[error(transparent)]
    Update(#[from] RebornConfigFileUpdateError),
}

impl SettableField {
    pub fn find(section: &str, name: &str) -> Option<Self> {
        SETTABLE_FIELDS
            .iter()
            .copied()
            .find(|field| field.section == section && field.name == name)
    }

    /// What a value must look like.
    pub fn wants(&self) -> String {
        match self.kind {
            SettableKind::Switch => "true, false or null".to_string(),
            SettableKind::Whole { min, max } => {
                format!("a whole number from {min} to {max}, or null")
            }
        }
    }

    pub fn check(&self, value: SettableValue) -> Result<(), SettableError> {
        let fits = match (self.kind, value) {
            (SettableKind::Switch, SettableValue::Switch(_)) => true,
            (SettableKind::Whole { min, max }, SettableValue::Whole(value)) => {
                (min..=max).contains(&value)
            }
            _ => false,
        };
        if fits {
            Ok(())
        } else {
            Err(SettableError::Refused(format!(
                "[{}] {} takes {}.",
                self.section,
                self.name,
                self.wants()
            )))
        }
    }
}

/// Every settable field with what the file at `path` holds for it; `None`:
/// the file leaves it at its default.
pub fn read_settable_fields(
    path: &Path,
) -> Result<Vec<(SettableField, Option<SettableValue>)>, SettableError> {
    // Through the parser, so a broken file says so instead of reading as empty.
    let file = RebornConfigFile::load(path)?.unwrap_or_default();
    let table = toml::Table::try_from(&file)
        .map_err(|error| SettableError::Refused(format!("config.toml did not read: {error}")))?;
    Ok(SETTABLE_FIELDS
        .iter()
        .map(|field| {
            let value = table.get(field.section).and_then(|s| s.get(field.name));
            let value = match value {
                Some(toml::Value::Boolean(on)) => Some(SettableValue::Switch(*on)),
                Some(toml::Value::Integer(n)) => {
                    u64::try_from(*n).ok().map(SettableValue::Whole) // silent-ok: the parser takes no negative number for these fields
                }
                _ => None,
            };
            (*field, value)
        })
        .collect())
}

/// Write one field, or take it out (`None`), under the update lock. The rest
/// of the file, comments included, stays as it is, and nothing is written
/// that the parser would refuse.
pub fn update_settable_field(
    path: &Path,
    field: SettableField,
    value: Option<SettableValue>,
) -> Result<(), SettableError> {
    if let Some(value) = value {
        field.check(value)?;
    }
    let _lock = acquire_update_lock(path)?;
    let mut doc = load_edit_document(path)?;
    if field.name == CURATION_FIELD && value.is_some() {
        let provider = doc.get("memory").and_then(|memory| memory.get("provider"));
        let provider = provider.and_then(toml_edit::Item::as_str);
        if provider.is_some_and(|provider| provider != NATIVE_MEMORY_PROVIDER) {
            return Err(SettableError::Refused(
                "Only ZLO's own memory is tidied; another provider is set here.".to_string(),
            ));
        }
    }
    match value {
        None => {
            let section = doc.get_mut(field.section);
            if let Some(table) = section.and_then(toml_edit::Item::as_table_like_mut) {
                table.remove(field.name);
            }
        }
        Some(value) => {
            let section = doc
                .as_table_mut()
                .entry(field.section)
                .or_insert_with(toml_edit::table);
            let table = section.as_table_like_mut().ok_or_else(|| {
                SettableError::Refused(format!("[{}] is not a section here.", field.section))
            })?;
            let mut new = match value {
                SettableValue::Switch(on) => toml_edit::Value::from(on),
                SettableValue::Whole(n) => {
                    toml_edit::Value::from(i64::try_from(n).unwrap_or(i64::MAX))
                }
            };
            // A comment behind the old value stays there.
            if let Some(old) = table.get(field.name).and_then(toml_edit::Item::as_value) {
                *new.decor_mut() = old.decor().clone();
            }
            table.insert(field.name, toml_edit::Item::Value(new));
        }
    }
    write_edit_document(path, &doc)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every listed field is one the parser knows, at both ends of its range.
    #[test]
    fn every_field_is_written_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for field in SETTABLE_FIELDS {
            let values = match field.kind {
                SettableKind::Switch => [true, false].map(SettableValue::Switch),
                SettableKind::Whole { min, max } => [min, max].map(SettableValue::Whole),
            };
            for value in values {
                update_settable_field(&path, *field, Some(value)).unwrap();
                let all = read_settable_fields(&path).unwrap();
                assert!(all.contains(&(*field, Some(value))), "{field:?} {value:?}");
            }
        }
    }

    #[test]
    fn a_change_keeps_the_rest_of_the_file_and_refuses_what_would_not_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let text = "# mine\n[runner]\nworker_count = 4 # four\n\n[memory]\nprovider = \"mem0\"\n";
        std::fs::write(&path, text).unwrap();
        let workers = SettableField::find("runner", "worker_count").unwrap();
        update_settable_field(&path, workers, Some(SettableValue::Whole(8))).unwrap();
        let changed = text.replace("= 4", "= 8");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), changed);

        let beat = SettableField::find("runner", "heartbeat_interval_secs").unwrap();
        let tidy = SettableField::find("memory", CURATION_FIELD).unwrap();
        for (field, value) in [(beat, 46), (beat, 0), (tidy, 10)] {
            let refused = update_settable_field(&path, field, Some(SettableValue::Whole(value)));
            assert!(matches!(refused, Err(SettableError::Refused(_))));
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), changed);

        update_settable_field(&path, workers, None).unwrap();
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("worker_count")
        );
    }
}
