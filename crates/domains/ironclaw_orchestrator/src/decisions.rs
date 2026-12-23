//! What the person decided when an agent asked (`orch_decisions`): the
//! question and their answer, kept beside the thread it was asked in. Later
//! work in the same area is told, so that nothing is asked twice.

use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::profiles::DEFAULT_PROFILE_ID;
use libsql::Value;

use crate::model::{Millis, ProfileId, now_ms};
use crate::profiles::ProfileOwner;
use crate::store::{Cols, Result, Store, s};

pub(crate) const DECISIONS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_decisions (
  gate_ref TEXT NOT NULL,
  question TEXT NOT NULL,
  thread_id TEXT NOT NULL,
  answer TEXT NOT NULL,
  decided_at INTEGER NOT NULL,
  PRIMARY KEY (gate_ref, question)
);
CREATE INDEX IF NOT EXISTS orch_decisions_at ON orch_decisions(decided_at);
"#;

/// One question and what the person answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionRecord {
    /// Its row; 0 before it is kept.
    pub id: i64,
    pub thread_id: ThreadId,
    pub question: String,
    pub answer: String,
    pub decided_at: Millis,
}

fn read_row(r: &libsql::Row) -> Result<DecisionRecord> {
    let mut c = Cols::new(r);
    Ok(DecisionRecord {
        id: c.int()?,
        thread_id: ThreadId::new(c.text()?)?,
        question: c.text()?,
        answer: c.text()?,
        decided_at: c.int()?,
    })
}

impl Store {
    /// Keep what was answered at `gate_ref`. The first answer stays.
    pub async fn record_decision(&self, gate_ref: &str, decided: &DecisionRecord) -> Result<()> {
        self.exec(
            "INSERT OR IGNORE INTO orch_decisions \
             (gate_ref, question, thread_id, answer, decided_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            vec![
                s(gate_ref),
                s(&decided.question),
                s(decided.thread_id.as_str()),
                s(&decided.answer),
                Value::Integer(decided.decided_at),
            ],
        )
        .await?;
        Ok(())
    }

    /// The person decided otherwise since: later work is not told of it. The
    /// row stays, with what was decided then.
    pub async fn drop_decision(&self, owner: &ProfileOwner, id: i64) -> Result<bool> {
        let ended = self
            .exec(
                "UPDATE orch_decisions SET ended_at = ?4 WHERE rowid = ?3 AND ended_at IS NULL \
                 AND thread_id IN (SELECT thread_id FROM orch_threads \
                   WHERE tenant_id = ?1 AND user_id = ?2)",
                vec![
                    s(owner.tenant_id.as_str()),
                    s(owner.user_id.as_str()),
                    Value::Integer(id),
                    Value::Integer(now_ms()),
                ],
            )
            .await?;
        Ok(ended > 0)
    }

    pub(crate) async fn upgrade_decisions_schema(&self) -> Result<()> {
        self.add_column_once("orch_decisions", "ended_at", "INTEGER")
            .await
    }

    /// The latest `limit` decisions of `owner` since `since`, the latest
    /// first: in all their threads, or in those of `profile` (one of no
    /// profile is the default one's).
    pub async fn decisions(
        &self,
        owner: &ProfileOwner,
        profile: Option<&ProfileId>,
        since: Millis,
        limit: u32,
    ) -> Result<Vec<DecisionRecord>> {
        self.rows(
            "SELECT d.rowid, d.thread_id, d.question, d.answer, d.decided_at FROM orch_decisions d \
             JOIN orch_threads t ON t.thread_id = d.thread_id \
             WHERE t.tenant_id = ?1 AND t.user_id = ?2 AND d.decided_at > ?3 AND d.ended_at IS NULL \
               AND (?4 IS NULL OR COALESCE(t.profile_id, ?5) = ?4) \
             ORDER BY d.decided_at DESC, d.rowid DESC LIMIT ?6",
            vec![
                s(owner.tenant_id.as_str()),
                s(owner.user_id.as_str()),
                Value::Integer(since),
                profile.map_or(Value::Null, |p| s(p.as_str())),
                s(DEFAULT_PROFILE_ID),
                Value::Integer(i64::from(limit)),
            ],
            read_row,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{harness, scope, tid};

    #[tokio::test]
    async fn a_decision_belongs_to_the_area_it_was_made_in() {
        let h = harness().await;
        let store = h.engine.store();
        let owner = ProfileOwner::from(&scope());
        let garden = ProfileId::new("garden").unwrap();
        for thread in ["poster", "flat"] {
            let id = tid(thread);
            h.engine.ensure_thread(&id, &scope(), None).await.unwrap();
        }
        let poster = tid("poster");
        store.set_thread_profile(&poster, &garden).await.unwrap();
        let decided = |thread: &str, answer: &str, at| DecisionRecord {
            id: 0,
            thread_id: tid(thread),
            question: "Which one?".into(),
            answer: answer.into(),
            decided_at: at,
        };
        let (seedlings, lake) = (
            decided("poster", "The seedlings", 10),
            decided("flat", "Rue du Lac", 20),
        );
        store.record_decision("g1", &seedlings).await.unwrap();
        store.record_decision("g2", &lake).await.unwrap();
        // A press that arrives twice decides once.
        let again = decided("poster", "The market", 30);
        store.record_decision("g1", &again).await.unwrap();

        let of = async |profile: Option<&ProfileId>, since| {
            let found = store.decisions(&owner, profile, since, 9).await;
            let mut found = found.unwrap();
            assert!(found.iter().all(|d| d.id > 0));
            found.iter_mut().for_each(|d| d.id = 0);
            found
        };
        assert_eq!(of(None, 0).await, [lake.clone(), seedlings.clone()]);
        assert_eq!(of(Some(&garden), 0).await, [seedlings]);
        assert_eq!(of(Some(&garden), 10).await, []);
        let default = ProfileId::new(DEFAULT_PROFILE_ID).unwrap();
        assert_eq!(of(Some(&default), 0).await, [lake]);

        let kept = store.decisions(&owner, Some(&garden), 0, 9).await.unwrap();
        assert!(store.drop_decision(&owner, kept[0].id).await.unwrap());
        assert!(!store.drop_decision(&owner, kept[0].id).await.unwrap());
        assert_eq!(of(Some(&garden), 0).await, []);
    }
}
