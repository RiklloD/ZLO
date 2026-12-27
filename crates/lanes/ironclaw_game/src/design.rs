//! The living design document (`zlo/design.json`): what the game is meant to
//! be, in sections, and its rules, each tied to the files that hold it.
//!
//! A rule is `intended` (nobody built it yet), `implemented` or
//! `experimental`. An implemented rule was confirmed against its files as they
//! stood: once one of them changes the rule is in doubt until somebody looks
//! again. No agent can turn what is intended into something else on its own:
//! the text of a rule changes only with a reason, which stays in its history.

use std::collections::BTreeMap;
use std::path::Path;

use ironclaw_product_contracts::games::GameAction;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error::{Answer, GameError, args};
use crate::project::{self, now_ms};
use crate::{Found, Inner};

const SECTIONS: [&str; 11] = [
    "Vision",
    "Core gameplay loop",
    "Mechanics",
    "Characters",
    "Combat",
    "Economy",
    "Progression",
    "Art direction",
    "Audio direction",
    "Technical architecture",
    "Known issues",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Design {
    pub(crate) sections: Vec<Section>,
    pub(crate) rules: Vec<Rule>,
    pub(crate) decisions: Vec<Decision>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Section {
    pub(crate) name: String,
    pub(crate) text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Rule {
    pub(crate) id: String,
    pub(crate) section: String,
    pub(crate) text: String,
    pub(crate) status: String,
    /// The files that hold it, and what tests or moments show it.
    pub(crate) files: Vec<String>,
    pub(crate) proofs: Vec<String>,
    /// Each file as it was when somebody confirmed the rule.
    pub(crate) confirmed: BTreeMap<String, String>,
    pub(crate) confirmed_at: Option<i64>,
    pub(crate) history: Vec<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Decision {
    pub(crate) wall: i64,
    pub(crate) text: String,
    pub(crate) why: String,
}

impl Design {
    pub(crate) fn load(dir: &Path) -> Result<Self, GameError> {
        let mut design: Self = project::read(dir, "design.json")?.unwrap_or_default();
        for name in SECTIONS {
            if !design.sections.iter().any(|s| s.name == name) {
                design.sections.push(Section {
                    name: name.into(),
                    text: String::new(),
                });
            }
        }
        Ok(design)
    }
}

fn mark(dir: &Path, file: &str) -> String {
    project::inside(dir, file)
        .ok()
        .and_then(|path| std::fs::read(path).ok()) // silent-ok: a file that is gone is a file that changed
        .map_or_else(|| "gone".into(), |bytes| hex::encode(Sha256::digest(bytes)))
}

impl Rule {
    /// Files of it that are not as they were when it was confirmed.
    fn changed(&self, dir: &Path) -> Vec<String> {
        if self.status != "implemented" {
            return Vec::new();
        }
        self.files
            .iter()
            .filter(|file| self.confirmed.get(*file) != Some(&mark(dir, file)))
            .cloned()
            .collect()
    }

    fn view(&self, dir: &Path) -> Value {
        let changed = self.changed(dir);
        json!({
            "id": self.id, "section": self.section, "text": self.text, "status": self.status,
            "files": self.files, "proofs": self.proofs, "confirmed_at": self.confirmed_at,
            "in_doubt": !changed.is_empty(), "changed": changed, "history": self.history,
        })
    }
}

pub(crate) fn view(dir: &Path) -> Result<Value, GameError> {
    let design = Design::load(dir)?;
    Ok(json!({
        "sections": design.sections,
        "rules": design.rules.iter().map(|r| r.view(dir)).collect::<Vec<_>>(),
        "decisions": design.decisions,
    }))
}

pub(crate) fn read(found: &Found) -> Answer {
    Ok(json!({"design": view(&found.dir)?}))
}

/// Implemented rules whose files changed since somebody looked.
pub(crate) fn in_doubt(found: &Found) -> Result<Vec<Value>, GameError> {
    let design = Design::load(&found.dir)?;
    Ok(design
        .rules
        .iter()
        .filter(|r| !r.changed(&found.dir).is_empty())
        .map(|r| r.view(&found.dir))
        .collect())
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Given {
    id: Option<String>,
    section: Option<String>,
    text: Option<String>,
    status: Option<String>,
    files: Option<Vec<String>>,
    proofs: Option<Vec<String>>,
    why: Option<String>,
}

impl Inner {
    pub(crate) fn design(&self, found: &Found, action: GameAction, raw: &Value) -> Answer {
        let a: Given = args(raw)?;
        let mut design = Design::load(&found.dir)?;
        let text = |given: &Option<String>| {
            given
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
        };
        let answer = match action {
            GameAction::DesignSet => {
                let name =
                    text(&a.section).ok_or_else(|| GameError::invalid("section is required"))?;
                let words = a.text.clone().unwrap_or_default();
                match design
                    .sections
                    .iter_mut()
                    .find(|s| s.name.eq_ignore_ascii_case(&name))
                {
                    Some(section) => section.text = words,
                    None => design.sections.push(Section {
                        name: name.clone(),
                        text: words,
                    }),
                }
                json!({"section": name})
            }
            GameAction::Decide => {
                let words = text(&a.text).ok_or_else(|| GameError::invalid("text is required"))?;
                let why = text(&a.why).ok_or_else(|| {
                    GameError::invalid("why is required: a decision has a reason")
                })?;
                design.decisions.push(Decision {
                    wall: now_ms(),
                    text: words,
                    why,
                });
                json!({"decisions": design.decisions.len()})
            }
            GameAction::RuleConfirm => {
                let id = text(&a.id).ok_or_else(|| GameError::invalid("id is required"))?;
                let rule = design
                    .rules
                    .iter_mut()
                    .find(|r| r.id == id)
                    .ok_or_else(|| GameError::not_found(format!("No rule {id}.")))?;
                rule.status = "implemented".into();
                confirm(rule, &found.dir);
                json!({"rule": rule.view(&found.dir)})
            }
            _ => {
                let status = a.status.clone();
                if let Some(status) = status.as_deref()
                    && !matches!(status, "intended" | "implemented" | "experimental")
                {
                    return Err(GameError::invalid(
                        "status is intended, implemented or experimental",
                    ));
                }
                for file in a.files.iter().flatten() {
                    project::inside(&found.dir, file)?;
                }
                let known =
                    a.id.as_ref()
                        .and_then(|id| design.rules.iter().position(|r| &r.id == id));
                let ix = match known {
                    Some(ix) => ix,
                    None if a.id.is_some() => {
                        return Err(GameError::not_found("No rule has that id."));
                    }
                    None => {
                        let words =
                            text(&a.text).ok_or_else(|| GameError::invalid("text is required"))?;
                        design.rules.push(Rule {
                            id: project::id("rule"),
                            text: words,
                            status: "intended".into(),
                            section: "Mechanics".into(),
                            ..Rule::default()
                        });
                        design.rules.len() - 1
                    }
                };
                let rule = &mut design.rules[ix];
                if let Some(words) = text(&a.text)
                    && words != rule.text
                {
                    let why = text(&a.why).ok_or_else(|| {
                        GameError::invalid(
                            "why is required: a rule of the design changes only for a reason. \
                             Ask the person when it is theirs to decide.",
                        )
                    })?;
                    rule.history
                        .push(json!({"wall": now_ms(), "was": rule.text, "why": why}));
                    rule.text = words;
                    rule.confirmed.clear();
                }
                if let Some(section) = text(&a.section) {
                    rule.section = section;
                }
                if let Some(files) = a.files {
                    rule.files = files;
                }
                if let Some(proofs) = a.proofs {
                    rule.proofs = proofs;
                }
                if let Some(status) = status {
                    let now = status == "implemented" && rule.status != "implemented";
                    rule.status = status;
                    if now {
                        confirm(rule, &found.dir);
                    }
                }
                json!({"rule": rule.view(&found.dir)})
            }
        };
        project::write(&found.dir, "design.json", &design)?;
        self.touch_project(found.id());
        Ok(answer)
    }
}

fn confirm(rule: &mut Rule, dir: &Path) {
    rule.confirmed = rule
        .files
        .iter()
        .map(|file| (file.clone(), mark(dir, file)))
        .collect();
    rule.confirmed_at = Some(now_ms());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_confirmed_rule_is_in_doubt_once_its_code_changes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("combat.js"), "shield first").unwrap();
        let mut rule = Rule {
            status: "implemented".into(),
            files: vec!["combat.js".into()],
            ..Rule::default()
        };
        confirm(&mut rule, dir.path());
        assert!(rule.changed(dir.path()).is_empty());
        std::fs::write(dir.path().join("combat.js"), "armor first").unwrap();
        assert_eq!(rule.changed(dir.path()), ["combat.js"]);
        // An idea is held to nothing.
        rule.status = "experimental".into();
        assert!(rule.changed(dir.path()).is_empty());
    }
}
