//! Where each profile stands, in a sentence or two, and what could come next
//! (`orch_standings`). A person with a thesis, a business and a household has
//! several of them going at once; this is what they read to be back in one.

use ironclaw_host_api::ids::{TenantId, UserId};
use ironclaw_product_contracts::profiles::DEFAULT_PROFILE_ID;
use libsql::Value;

use crate::error::OrchestratorError;
use crate::model::{Millis, ProfileId};
use crate::profiles::ProfileOwner;
use crate::store::{Cols, Result, Store, s};

pub(crate) const STANDINGS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_standings (
  tenant_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  written_at INTEGER NOT NULL,
  text TEXT NOT NULL,
  next TEXT NOT NULL,
  PRIMARY KEY (tenant_id, user_id, profile_id, written_at)
);
"#;

/// What the background model is asked for.
pub const STANDING_SYSTEM_PROMPT: &str = include_str!("../prompts/standing.md");

/// Characters of a note, and of one thing that could come next.
const TEXT_MAX: usize = 320;
const NEXT_MAX: usize = 90;
/// Things that could come next.
const NEXT_COUNT: usize = 3;

/// One note. An older one is kept beside it and never read again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandingRecord {
    pub profile_id: ProfileId,
    pub text: String,
    pub next: Vec<String>,
    pub written_at: Millis,
}

/// The note in a model's answer: what stands, and what could come next.
pub fn read_standing(answer: &str) -> Option<(String, Vec<String>)> {
    let mut text = None;
    let mut next: Vec<String> = Vec::new();
    for line in answer.lines() {
        let line = line.trim().trim_start_matches(['-', '*', '#', ' ']);
        let Some((label, said)) = line.split_once(':') else {
            continue;
        };
        let said = said.trim().trim_matches(['*', '"', ' ']);
        let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
        if said.is_empty() {
            continue;
        }
        match label.trim_matches(['*', ' ']).to_lowercase().as_str() {
            "stands" if text.is_none() => {
                text = crate::outcomes::bound_outcome_text(&said, TEXT_MAX);
            }
            "next" => {
                let said = said.trim_end_matches('.').to_string();
                let nothing = ["none", "nothing", "n/a"].contains(&said.to_lowercase().as_str());
                // Half an instruction is none.
                if !nothing
                    && said.chars().count() <= NEXT_MAX
                    && next.len() < NEXT_COUNT
                    && !next.contains(&said)
                {
                    next.push(said);
                }
            }
            _ => {}
        }
    }
    text.map(|text| (text, next))
}

fn read_row(r: &libsql::Row) -> Result<StandingRecord> {
    let mut c = Cols::new(r);
    Ok(StandingRecord {
        profile_id: ProfileId::new(c.text()?)?,
        written_at: c.int()?,
        text: c.text()?,
        next: serde_json::from_str(&c.text()?)
            .map_err(|error| OrchestratorError::Corrupt(format!("orch_standings.next: {error}")))?,
    })
}

impl Store {
    pub async fn record_standing(
        &self,
        owner: &ProfileOwner,
        record: &StandingRecord,
    ) -> Result<()> {
        let next = serde_json::to_string(&record.next)
            .map_err(|error| OrchestratorError::Store(format!("orch_standings.next: {error}")))?;
        self.exec(
            "INSERT OR REPLACE INTO orch_standings \
             (tenant_id, user_id, profile_id, written_at, text, next) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            vec![
                s(owner.tenant_id.as_str()),
                s(owner.user_id.as_str()),
                s(record.profile_id.as_str()),
                Value::Integer(record.written_at),
                s(&record.text),
                s(next),
            ],
        )
        .await?;
        Ok(())
    }

    /// The newest note of each of `owner`'s profiles that has one.
    pub async fn standings(&self, owner: &ProfileOwner) -> Result<Vec<StandingRecord>> {
        self.rows(
            "SELECT s.profile_id, s.written_at, s.text, s.next FROM orch_standings s \
             WHERE s.tenant_id = ?1 AND s.user_id = ?2 \
               AND NOT EXISTS (SELECT 1 FROM orch_standings n \
                 WHERE n.tenant_id = s.tenant_id AND n.user_id = s.user_id \
                   AND n.profile_id = s.profile_id AND n.written_at > s.written_at)",
            vec![s(owner.tenant_id.as_str()), s(owner.user_id.as_str())],
            read_row,
        )
        .await
    }

    /// Profiles where something ended after `since` and after their note was
    /// written, the latest first.
    pub async fn profiles_behind(
        &self,
        since: Millis,
        limit: u32,
    ) -> Result<Vec<(ProfileOwner, ProfileId)>> {
        self.rows(
            // A thread of no profile is the default one's.
            "SELECT t.tenant_id, t.user_id, COALESCE(t.profile_id, ?3) AS profile, \
               MAX(o.created_at) AS latest \
             FROM orch_outcomes o JOIN orch_threads t ON t.thread_id = o.thread_id \
             WHERE o.created_at > ?1 \
             GROUP BY t.tenant_id, t.user_id, profile \
             HAVING latest > COALESCE((SELECT MAX(s.written_at) FROM orch_standings s \
               WHERE s.tenant_id = t.tenant_id AND s.user_id = t.user_id \
                 AND s.profile_id = COALESCE(t.profile_id, ?3)), 0) \
             ORDER BY latest DESC LIMIT ?2",
            vec![
                Value::Integer(since),
                Value::Integer(i64::from(limit)),
                s(DEFAULT_PROFILE_ID),
            ],
            |r| {
                let mut c = Cols::new(r);
                let owner = ProfileOwner {
                    tenant_id: TenantId::new(c.text()?)?,
                    user_id: UserId::new(c.text()?)?,
                };
                Ok((owner, ProfileId::new(c.text()?)?))
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outcomes::OutcomeRecord;
    use crate::tests::{harness, scope, tid};
    use ironclaw_product_contracts::mission::OutcomeSource;

    #[test]
    fn a_note_is_read_out_of_the_answer_whatever_surrounds_it() {
        let answer = "Here is the note.\n\n**Stands:** The chapter is drafted; the figures are \
            still missing.\nNext: Draw the three figures.\n- Next: *Send the draft to Ana*\n\
            Next: none\nNext: Draw the three figures";
        let (text, next) = read_standing(answer).unwrap();
        assert_eq!(
            text,
            "The chapter is drafted; the figures are still missing."
        );
        assert_eq!(next, ["Draw the three figures", "Send the draft to Ana"]);
        assert_eq!(read_standing("I cannot help with that."), None);
        let long = format!("Stands: Fine.\nNext: {}", "and ".repeat(40));
        assert_eq!(read_standing(&long), Some(("Fine.".into(), Vec::new())));
    }

    #[tokio::test]
    async fn the_newest_note_counts_and_a_profile_is_behind_until_it_has_one() {
        let h = harness().await;
        let store = h.engine.store();
        let owner = ProfileOwner::from(&scope());
        let thesis = ProfileId::new("thesis").unwrap();
        let thread = tid("chapter");
        h.engine
            .ensure_thread(&thread, &scope(), None)
            .await
            .unwrap();
        store.set_thread_profile(&thread, &thesis).await.unwrap();
        assert_eq!(store.profiles_behind(0, 9).await.unwrap(), []);
        let outcome = OutcomeRecord {
            thread_id: thread,
            run_id: "r1".into(),
            text: "Chapter 3 is drafted.".into(),
            source: OutcomeSource::Excerpt,
            created_at: 1_000,
            made: None,
            changed: None,
        };
        assert!(store.record_outcome(&outcome).await.unwrap());
        let behind = [(owner.clone(), thesis.clone())];
        assert_eq!(store.profiles_behind(0, 9).await.unwrap(), behind);
        assert_eq!(store.profiles_behind(1_000, 9).await.unwrap(), []);
        for (written_at, text) in [(1_500, "Drafted."), (2_500, "Handed in.")] {
            let note = StandingRecord {
                profile_id: thesis.clone(),
                text: text.into(),
                next: vec!["Print it".into()],
                written_at,
            };
            store.record_standing(&owner, &note).await.unwrap();
        }
        assert_eq!(store.profiles_behind(0, 9).await.unwrap(), []);
        let notes = store.standings(&owner).await.unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(
            (notes[0].text.as_str(), notes[0].written_at),
            ("Handed in.", 2_500)
        );
        assert_eq!(notes[0].next, ["Print it"]);
    }
}
