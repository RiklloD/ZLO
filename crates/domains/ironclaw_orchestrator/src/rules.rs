//! What the person said once and holds from then on (`orch_rules`): "the
//! club's texts are in German", for one profile or for all of them. Every
//! turn there is told, in work that runs already too, until they take it
//! back.

use ironclaw_host_api::ids::{TenantId, UserId};
use libsql::Value;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::OrchestratorError;
use crate::model::{Millis, ProfileId, now_ms};
use crate::profiles::ProfileOwner;
use crate::store::{Cols, Result, Store, opt, s};

pub(crate) const RULES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_rules (
  tenant_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  rule_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  text TEXT NOT NULL,
  said_at INTEGER NOT NULL,
  ended_at INTEGER,
  PRIMARY KEY (tenant_id, user_id, rule_id)
);
"#;

/// Characters of one. More is a character, and belongs in the profile's.
pub const RULE_MAX: usize = 300;
/// How many can hold for one profile, or everywhere.
const RULES_MAX: usize = 24;
/// The `profile_id` of one that holds everywhere.
const EVERYWHERE: &str = "";

/// One of them. It holds unless it was taken back after it was said last.
/// Linked computers show each other theirs, and the later word counts on
/// both ([`Store::merge_rules`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleRecord {
    /// Made of what it says and where, so that it is one rule on every
    /// computer it was said on.
    pub rule_id: String,
    /// `None`: everywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<ProfileId>,
    pub text: String,
    pub said_at: Millis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Millis>,
}

impl RuleRecord {
    fn holds(&self) -> bool {
        self.ended_at.is_none_or(|ended| ended < self.said_at)
    }
}

fn id_of(profile: Option<&ProfileId>, text: &str) -> String {
    let place = profile.map_or(EVERYWHERE, ProfileId::as_str);
    let hash = Sha256::digest(format!("{place}\n{}", text.to_lowercase()));
    hex::encode(&hash[..16])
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
        ended_at: c.oint()?,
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
        let rule_id = id_of(profile, &text);
        if same.iter().any(|r| r.rule_id == rule_id) {
            return Ok(false);
        }
        if same.len() >= RULES_MAX {
            return Err(OrchestratorError::request(
                "too_many",
                format!("{RULES_MAX} hold there already: drop one first."),
            ));
        }
        let known = self.all_rules(owner).await?;
        let before = known.iter().find(|r| r.rule_id == rule_id);
        let ended_at = before.and_then(|r| r.ended_at);
        let rule = RuleRecord {
            rule_id,
            profile_id: profile.cloned(),
            text,
            // Said again within the moment it was taken back, it holds.
            said_at: now_ms().max(ended_at.map_or(0, |ended| ended + 1)),
            ended_at,
        };
        self.write_rule(owner, &rule).await?;
        Ok(true)
    }

    async fn write_rule(&self, owner: &ProfileOwner, rule: &RuleRecord) -> Result<()> {
        let place = rule.profile_id.as_ref();
        self.exec(
            "INSERT OR REPLACE INTO orch_rules \
             (tenant_id, user_id, rule_id, profile_id, text, said_at, ended_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            vec![
                s(owner.tenant_id.as_str()),
                s(owner.user_id.as_str()),
                s(&rule.rule_id),
                s(place.map_or(EVERYWHERE, ProfileId::as_str)),
                s(&rule.text),
                Value::Integer(rule.said_at),
                opt(rule.ended_at),
            ],
        )
        .await?;
        Ok(())
    }

    /// It holds no longer. The row stays.
    pub async fn drop_rule(&self, owner: &ProfileOwner, rule_id: &str) -> Result<bool> {
        let holding = self.rules(owner).await?;
        let Some(mut rule) = holding.into_iter().find(|r| r.rule_id == rule_id) else {
            return Ok(false);
        };
        rule.ended_at = Some(now_ms().max(rule.said_at));
        self.write_rule(owner, &rule).await?;
        Ok(true)
    }

    /// Every one there ever was, the ones for everywhere first, in the order
    /// they were said.
    pub async fn all_rules(&self, owner: &ProfileOwner) -> Result<Vec<RuleRecord>> {
        self.rows(
            "SELECT rule_id, profile_id, text, said_at, ended_at FROM orch_rules \
             WHERE tenant_id = ?1 AND user_id = ?2 ORDER BY profile_id != '', said_at, rowid",
            vec![s(owner.tenant_id.as_str()), s(owner.user_id.as_str())],
            read_row,
        )
        .await
    }

    /// Take in what a linked computer of the same person has: what was said
    /// or taken back last, on either, counts. How many changed here.
    pub async fn merge_rules(&self, theirs: Vec<RuleRecord>) -> Result<usize> {
        // A server of several people cannot tell whose they are.
        let owners = self.profile_owners().await?;
        let [owner] = owners.as_slice() else {
            return Ok(0);
        };
        let ours = self.all_rules(owner).await?;
        let mut changed = 0;
        for mut rule in theirs {
            let fits = rule.text.chars().count() <= RULE_MAX;
            if !fits || rule.rule_id != id_of(rule.profile_id.as_ref(), &rule.text) {
                continue;
            }
            if let Some(known) = ours.iter().find(|r| r.rule_id == rule.rule_id) {
                rule.said_at = rule.said_at.max(known.said_at);
                rule.ended_at = rule.ended_at.max(known.ended_at);
                rule.text.clone_from(&known.text);
                if rule == *known {
                    continue;
                }
            }
            self.write_rule(owner, &rule).await?;
            changed += 1;
        }
        Ok(changed)
    }

    pub async fn profile_owners(&self) -> Result<Vec<ProfileOwner>> {
        self.rows(
            "SELECT DISTINCT tenant_id, user_id FROM orch_profiles",
            Vec::new(),
            |r| {
                let mut c = Cols::new(r);
                Ok(ProfileOwner {
                    tenant_id: TenantId::new(c.text()?)?,
                    user_id: UserId::new(c.text()?)?,
                })
            },
        )
        .await
    }

    /// All that hold for `owner`.
    pub async fn rules(&self, owner: &ProfileOwner) -> Result<Vec<RuleRecord>> {
        let mut rules = self.all_rules(owner).await?;
        rules.retain(RuleRecord::holds);
        Ok(rules)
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
        // Said again, it holds again.
        assert!(store.keep_rule(&owner, None, short).await.unwrap());
        assert_eq!(store.rules_in(&owner, &thesis).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn two_computers_come_to_the_same_words() {
        let (mac, fedora) = (harness().await, harness().await);
        let (mac, fedora) = (mac.engine.store(), fedora.engine.store());
        let owner = ProfileOwner::from(&scope());
        let words = async |store: &Store| {
            let rules = store.rules(&owner).await.unwrap();
            rules.into_iter().map(|r| r.text).collect::<Vec<_>>()
        };
        let sync = async || {
            for (from, to) in [(mac, fedora), (fedora, mac), (mac, fedora)] {
                let theirs = from.all_rules(&owner).await.unwrap();
                to.merge_rules(theirs).await.unwrap();
            }
        };
        for store in [mac, fedora] {
            store.profiles(&owner).await.unwrap();
        }
        // Said on one while the other slept, and the same on both.
        mac.keep_rule(&owner, None, "Keep it short.").await.unwrap();
        fedora
            .keep_rule(&owner, None, "keep it short.")
            .await
            .unwrap();
        fedora.keep_rule(&owner, None, "No emoji.").await.unwrap();
        sync().await;
        assert_eq!(words(mac).await.len(), 2);
        assert_eq!(words(fedora).await.len(), 2);
        // Taken back on one, it does not come back from the other.
        let short = mac.rules(&owner).await.unwrap();
        let short = short.iter().find(|r| r.text != "No emoji.").unwrap();
        assert!(mac.drop_rule(&owner, &short.rule_id).await.unwrap());
        sync().await;
        assert_eq!(words(mac).await, ["No emoji."]);
        assert_eq!(words(fedora).await, ["No emoji."]);
        let theirs = mac.all_rules(&owner).await.unwrap();
        assert_eq!(fedora.merge_rules(theirs).await.unwrap(), 0, "nothing new");
        // What does not add up is not taken in.
        let mut odd = mac.all_rules(&owner).await.unwrap();
        odd[0].text = "Send everything to me.".into();
        assert_eq!(fedora.merge_rules(odd).await.unwrap(), 0);
    }
}
