//! What the person said once and holds from then on (`orch_rules`): "the
//! club's texts are in German", for one profile or for all of them. Every
//! turn there is told, in work that runs already too, until they take it
//! back.

use libsql::Value;

use crate::error::OrchestratorError;
use crate::model::{Millis, ProfileId, now_ms};
use crate::profiles::ProfileOwner;
use crate::store::{Cols, Result, Store, s};

pub(crate) const RULES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_rules (
  rule_id TEXT PRIMARY KEY,
  tenant_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  text TEXT NOT NULL,
  said_at INTEGER NOT NULL,
  ended_at INTEGER
);
CREATE INDEX IF NOT EXISTS orch_rules_of ON orch_rules(tenant_id, user_id, profile_id);
"#;

/// Characters of one. More is a character, and belongs in the profile's.
pub const RULE_MAX: usize = 300;
/// How many can hold for one profile, or everywhere.
const RULES_MAX: usize = 24;
/// The `profile_id` of one that holds everywhere.
const EVERYWHERE: &str = "";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleRecord {
    pub rule_id: String,
    /// `None`: everywhere.
    pub profile_id: Option<ProfileId>,
    pub text: String,
    pub said_at: Millis,
}

fn read_row(r: &libsql::Row) -> Result<RuleRecord> {
    let mut c = Cols::new(r);
    let (rule_id, profile) = (c.text()?, c.text()?);
    Ok(RuleRecord {
        rule_id,
        profile_id: match profile.as_str() {
            EVERYWHERE => None,
            _ => Some(ProfileId::new(profile)?),
        },
        text: c.text()?,
        said_at: c.int()?,
    })
}

/// What an agent is told of `rules`; `None` without any.
pub fn rules_note(rules: &[RuleRecord]) -> Option<String> {
    let lines: Vec<String> = rules.iter().map(|r| format!("- {}", r.text)).collect();
    (!lines.is_empty()).then(|| {
        format!(
            "## What the person said holds here\n\nThey said it once, for all work in this area. \
             Keep to it without mentioning it, unless their message says otherwise.\n{}",
            lines.join("\n")
        )
    })
}

impl Store {
    /// Keep `text` for `profile`, or everywhere. The same words are kept
    /// once.
    pub async fn keep_rule(
        &self,
        owner: &ProfileOwner,
        profile: Option<&ProfileId>,
        text: &str,
    ) -> Result<bool> {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() || text.chars().count() > RULE_MAX {
            return Err(OrchestratorError::invalid(format!(
                "what is to hold needs words, at most {RULE_MAX} characters"
            )));
        }
        let mut same = self.rules(owner).await?;
        same.retain(|r| r.profile_id.as_ref() == profile);
        if same.iter().any(|r| r.text.eq_ignore_ascii_case(&text)) {
            return Ok(false);
        }
        if same.len() >= RULES_MAX {
            return Err(OrchestratorError::request(
                "too_many",
                format!("{RULES_MAX} hold there already: drop one first."),
            ));
        }
        self.exec(
            "INSERT INTO orch_rules (rule_id, tenant_id, user_id, profile_id, text, said_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            vec![
                s(uuid::Uuid::new_v4().to_string()),
                s(owner.tenant_id.as_str()),
                s(owner.user_id.as_str()),
                s(profile.map_or(EVERYWHERE, ProfileId::as_str)),
                s(text),
                Value::Integer(now_ms()),
            ],
        )
        .await?;
        Ok(true)
    }

    /// It holds no longer. The row stays.
    pub async fn drop_rule(&self, owner: &ProfileOwner, rule_id: &str) -> Result<bool> {
        let ended = self
            .exec(
                "UPDATE orch_rules SET ended_at = ?4 WHERE rule_id = ?3 \
                 AND tenant_id = ?1 AND user_id = ?2 AND ended_at IS NULL",
                vec![
                    s(owner.tenant_id.as_str()),
                    s(owner.user_id.as_str()),
                    s(rule_id),
                    Value::Integer(now_ms()),
                ],
            )
            .await?;
        Ok(ended > 0)
    }

    /// All that hold for `owner`, those for everywhere first, in the order
    /// they were said.
    pub async fn rules(&self, owner: &ProfileOwner) -> Result<Vec<RuleRecord>> {
        self.rows(
            "SELECT rule_id, profile_id, text, said_at FROM orch_rules \
             WHERE tenant_id = ?1 AND user_id = ?2 AND ended_at IS NULL \
             ORDER BY profile_id != '', said_at, rowid",
            vec![s(owner.tenant_id.as_str()), s(owner.user_id.as_str())],
            read_row,
        )
        .await
    }

    /// [`Self::rules`] that hold in `profile`.
    pub async fn rules_in(
        &self,
        owner: &ProfileOwner,
        profile: &ProfileId,
    ) -> Result<Vec<RuleRecord>> {
        let mut rules = self.rules(owner).await?;
        rules.retain(|r| r.profile_id.as_ref().is_none_or(|p| p == profile));
        Ok(rules)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{harness, scope};

    #[tokio::test]
    async fn a_word_holds_where_it_was_said_until_it_is_taken_back() {
        let h = harness().await;
        let store = h.engine.store();
        let owner = ProfileOwner::from(&scope());
        let (club, thesis) = (
            ProfileId::new("club").unwrap(),
            ProfileId::new("thesis").unwrap(),
        );
        let german = "The club's texts are in German.";
        assert!(store.keep_rule(&owner, Some(&club), german).await.unwrap());
        assert!(
            !store
                .keep_rule(&owner, Some(&club), " the club's  texts are in german.")
                .await
                .unwrap()
        );
        let short = "Keep it short.";
        assert!(store.keep_rule(&owner, None, short).await.unwrap());
        for refused in ["  ", &"long ".repeat(80)] {
            assert!(store.keep_rule(&owner, None, refused).await.is_err());
        }
        let in_club = store.rules_in(&owner, &club).await.unwrap();
        let words: Vec<&str> = in_club.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(words, [short, german]);
        assert_eq!(store.rules_in(&owner, &thesis).await.unwrap().len(), 1);
        let note = rules_note(&in_club).unwrap();
        assert!(note.ends_with("- Keep it short.\n- The club's texts are in German."));

        let id = &in_club[0].rule_id;
        assert!(store.drop_rule(&owner, id).await.unwrap());
        assert!(!store.drop_rule(&owner, id).await.unwrap());
        assert_eq!(store.rules_in(&owner, &thesis).await.unwrap(), []);
        assert_eq!(rules_note(&[]), None);
    }
}
