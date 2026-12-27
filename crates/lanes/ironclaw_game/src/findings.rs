//! What a playtest found: a moment to go back to, the steps, what shows it,
//! and what could be done.

use ironclaw_product_contracts::games::GameAction;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{Answer, GameError, args};
use crate::project::{self, now_ms};
use crate::{Found, Inner};

const FILE: &str = "findings.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Finding {
    pub(crate) id: String,
    pub(crate) title: String,
    /// `blocker`, `serious`, `minor` or `idea`.
    pub(crate) severity: String,
    /// `stuck`, `frustrating`, `unfair`, `broken`, `confusing`, `slow`, `dull`…
    pub(crate) kind: String,
    pub(crate) what: String,
    pub(crate) steps: Vec<String>,
    pub(crate) evidence: Vec<String>,
    pub(crate) proposal: String,
    pub(crate) moment: Option<String>,
    /// How it was found: `visual`, `state` or `simulation`.
    pub(crate) by: String,
    /// `open`, `fixed` or `dismissed`.
    pub(crate) status: String,
    pub(crate) wall: i64,
}

pub(crate) fn list(dir: &std::path::Path) -> Result<Vec<Finding>, GameError> {
    Ok(project::read(dir, FILE)?.unwrap_or_default())
}

pub(crate) fn all(found: &Found) -> Answer {
    Ok(json!({"findings": list(&found.dir)?}))
}

impl Inner {
    pub(crate) fn finding(&self, found: &Found, action: GameAction, raw: &Value) -> Answer {
        let mut all = list(&found.dir)?;
        let answer = if action == GameAction::FindingAdd {
            let mut finding: Finding = args(raw)?;
            if finding.title.trim().is_empty() || finding.steps.is_empty() {
                return Err(GameError::invalid(
                    "title and steps are required: a finding nobody can follow helps nobody",
                ));
            }
            if finding.moment.is_none() && finding.evidence.is_empty() {
                return Err(GameError::invalid(
                    "moment (from action=capture) or evidence is required: show it",
                ));
            }
            if let Some(moment) = &finding.moment {
                crate::moments::load(found, moment)?;
            }
            if !matches!(
                finding.severity.as_str(),
                "blocker" | "serious" | "minor" | "idea"
            ) {
                finding.severity = "minor".into();
            }
            finding.id = project::id("find");
            finding.status = "open".into();
            finding.wall = now_ms();
            all.insert(0, finding.clone());
            json!({"finding": finding})
        } else {
            let id = raw["finding"]
                .as_str()
                .or(raw["id"].as_str())
                .unwrap_or_default();
            let status = raw["status"].as_str().unwrap_or("fixed");
            if !matches!(status, "open" | "fixed" | "dismissed") {
                return Err(GameError::invalid("status is open, fixed or dismissed"));
            }
            let finding = all
                .iter_mut()
                .find(|f| f.id == id)
                .ok_or_else(|| GameError::not_found(format!("No finding {id}.")))?;
            finding.status = status.into();
            json!({"finding": finding})
        };
        project::write(&found.dir, FILE, &all)?;
        self.touch_project(found.id());
        Ok(answer)
    }
}
