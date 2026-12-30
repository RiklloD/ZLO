//! What Nova owes the person (`orch_promises`): said in her conversation, due
//! once something else has happened (a project is over, ZLO was updated, a
//! computer is back, a time came). They are not kept in her head: when one is
//! due, ZLO wakes her and she does it. Who looks whether one is due is the
//! product tier's (`ironclaw_assistant::orchestration::nova_tools`).
//!
//! Beside them, what she passed on in the person's name (`orch_nova_words`),
//! with what they themselves had said: a limit of hers is no limit of theirs.

use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use libsql::Value;
use serde::{Deserialize, Serialize};

use crate::error::OrchestratorError;
use crate::model::Millis;
use crate::profiles::ProfileOwner;
use crate::store::{Cols, Result, Store, opt, s};

pub(crate) const PROMISES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_promises (
  id TEXT PRIMARY KEY,
  tenant_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  what TEXT NOT NULL,
  because TEXT,
  once TEXT NOT NULL,
  made_at INTEGER NOT NULL,
  to_tell INTEGER NOT NULL DEFAULT 0,
  woken_at INTEGER,
  wakes INTEGER NOT NULL DEFAULT 0,
  closed_at INTEGER,
  outcome TEXT
);
CREATE INDEX IF NOT EXISTS orch_promises_open ON orch_promises(closed_at);
CREATE TABLE IF NOT EXISTS orch_nova_words (
  thread_id TEXT NOT NULL,
  at INTEGER NOT NULL,
  hers TEXT NOT NULL,
  theirs TEXT
);
CREATE INDEX IF NOT EXISTS orch_nova_words_thread ON orch_nova_words(thread_id, at);
"#;

/// Characters of one, and how many can be open.
const WHAT_MAX: usize = 300;
const OPEN_MAX: usize = 40;
/// One she did not see to is brought up again after this, so many times.
const AGAIN: Millis = 6 * 60 * 60_000;
const WAKES_MAX: i64 = 3;
/// How long after she was woken she may act on what is due.
const ACTS: Millis = 30 * 60_000;

/// What has to happen first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "on", rename_all = "snake_case")]
pub enum Once {
    /// The project is over, or only the person can go on with it.
    /// `environment`: the linked computer it is on; `None`: this one.
    ProjectOver {
        thread_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<String>,
    },
    /// ZLO runs another build than `build` here.
    Updated {
        build: String,
    },
    /// The linked computer answers again.
    Back {
        environment: String,
    },
    At {
        at: Millis,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromiseRecord {
    pub id: String,
    pub owner: ProfileOwner,
    /// What she will do then.
    pub what: String,
    /// The person's own words it goes back to.
    pub because: Option<String>,
    pub once: Once,
    pub made_at: Millis,
    /// Only to say what came of a project: kept with being told.
    pub to_tell: bool,
    pub woken_at: Option<Millis>,
    pub wakes: i64,
}

impl PromiseRecord {
    /// Whether she can be woken for it now.
    pub fn may_wake(&self, now: Millis) -> bool {
        self.wakes < WAKES_MAX && self.woken_at.is_none_or(|at| now - at >= AGAIN)
    }

    /// She was woken for it, and it is still open after the last time.
    pub fn is_stuck(&self) -> bool {
        self.wakes >= WAKES_MAX
    }
}

/// What she passed on to a project, and what the person had said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassedOn {
    pub hers: String,
    pub theirs: Option<String>,
}

const COLS: &str = "id, tenant_id, user_id, what, because, once, made_at, to_tell, woken_at, wakes";

fn read_row(r: &libsql::Row) -> Result<PromiseRecord> {
    let mut c = Cols::new(r);
    Ok(PromiseRecord {
        id: c.text()?,
        owner: ProfileOwner {
            tenant_id: TenantId::new(c.text()?)?,
            user_id: UserId::new(c.text()?)?,
        },
        what: c.text()?,
        because: c.otext()?,
        once: serde_json::from_str(&c.text()?)?,
        made_at: c.int()?,
        to_tell: c.int()? != 0,
        woken_at: c.oint()?,
        wakes: c.int()?,
    })
}

impl Store {
    /// Keep `what` for `once`. Answers its id.
    pub async fn promise(
        &self,
        owner: &ProfileOwner,
        what: &str,
        because: Option<&str>,
        once: &Once,
        to_tell: bool,
        now: Millis,
    ) -> Result<String> {
        let what = what.split_whitespace().collect::<Vec<_>>().join(" ");
        if what.is_empty() || what.chars().count() > WHAT_MAX {
            return Err(OrchestratorError::invalid(format!(
                "a promise needs words, at most {WHAT_MAX} characters"
            )));
        }
        let open = self.promises(owner).await?;
        if let Some(same) = open.iter().find(|p| p.what == what && p.once == *once) {
            return Ok(same.id.clone());
        }
        if open.len() >= OPEN_MAX {
            return Err(OrchestratorError::request(
                "too_many",
                format!("{OPEN_MAX} are open already: see to one, or drop one first."),
            ));
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        self.exec(
            "INSERT INTO orch_promises \
             (id, tenant_id, user_id, what, because, once, made_at, to_tell) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            vec![
                s(&id),
                s(owner.tenant_id.as_str()),
                s(owner.user_id.as_str()),
                s(what),
                opt(because),
                s(serde_json::to_string(once)?),
                Value::Integer(now),
                Value::Integer(i64::from(to_tell)),
            ],
        )
        .await?;
        Ok(id)
    }

    /// What she owes `owner`, the oldest first.
    pub async fn promises(&self, owner: &ProfileOwner) -> Result<Vec<PromiseRecord>> {
        let mut all = self.all_promises().await?;
        all.retain(|p| p.owner == *owner);
        Ok(all)
    }

    pub async fn all_promises(&self) -> Result<Vec<PromiseRecord>> {
        self.rows(
            &format!(
                "SELECT {COLS} FROM orch_promises WHERE closed_at IS NULL ORDER BY made_at, rowid"
            ),
            vec![],
            read_row,
        )
        .await
    }

    /// She is woken for `promise` now. One that was only to be told is kept
    /// with that.
    pub async fn promise_woken(&self, promise: &PromiseRecord, now: Millis) -> Result<()> {
        self.exec(
            "UPDATE orch_promises SET woken_at = ?2, wakes = wakes + 1, \
               closed_at = CASE WHEN to_tell = 1 THEN ?2 ELSE closed_at END \
             WHERE id = ?1",
            vec![s(&promise.id), Value::Integer(now)],
        )
        .await?;
        Ok(())
    }

    /// It is kept, or no longer wanted. `false`: it was closed already.
    pub async fn promise_closed(&self, id: &str, outcome: &str, now: Millis) -> Result<bool> {
        let closed = self
            .exec(
                "UPDATE orch_promises SET closed_at = ?2, outcome = ?3 \
                 WHERE id = ?1 AND closed_at IS NULL",
                vec![s(id), Value::Integer(now), s(outcome)],
            )
            .await?;
        Ok(closed > 0)
    }

    /// Whether ZLO just woke her for something she owes `owner`: then she may
    /// do it without a new message of theirs.
    pub async fn nova_acts(&self, owner: &ProfileOwner, now: Millis) -> Result<bool> {
        let woken = self
            .row(
                "SELECT 1 FROM orch_promises WHERE tenant_id = ?1 AND user_id = ?2 \
                 AND woken_at >= ?3 LIMIT 1",
                vec![
                    s(owner.tenant_id.as_str()),
                    s(owner.user_id.as_str()),
                    Value::Integer(now - ACTS),
                ],
                |_| Ok(()),
            )
            .await?;
        Ok(woken.is_some())
    }

    /// She sends `hers` to `thread` in the person's name, who had said
    /// `theirs`.
    pub async fn nova_passed_on(
        &self,
        thread: &ThreadId,
        hers: &str,
        theirs: Option<&str>,
        now: Millis,
    ) -> Result<()> {
        self.exec(
            "INSERT INTO orch_nova_words (thread_id, at, hers, theirs) VALUES (?1, ?2, ?3, ?4)",
            vec![
                s(thread.as_str()),
                Value::Integer(now),
                s(hers.trim()),
                opt(theirs),
            ],
        )
        .await?;
        Ok(())
    }

    pub async fn passed_on_by_nova(&self, thread: &ThreadId) -> Result<Vec<PassedOn>> {
        self.rows(
            "SELECT hers, theirs FROM orch_nova_words WHERE thread_id = ?1 ORDER BY at, rowid",
            vec![s(thread.as_str())],
            |r| {
                let mut c = Cols::new(r);
                Ok(PassedOn {
                    hers: c.text()?,
                    theirs: c.otext()?,
                })
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{harness, scope};

    #[tokio::test]
    async fn a_promise_wakes_her_until_it_is_kept() {
        let h = harness().await;
        let store = h.engine.store();
        let owner = ProfileOwner::from(&scope());
        let once = Once::At { at: 50 };
        let id = store
            .promise(&owner, "Move  Luft", Some("move Luft"), &once, false, 10)
            .await
            .unwrap();
        // Said twice, owed once.
        let again = store.promise(&owner, "Move Luft", None, &once, false, 11);
        assert_eq!(again.await.unwrap(), id);
        let told = store.promise(&owner, "Say what came of it", None, &once, true, 12);
        told.await.unwrap();
        assert!(!store.nova_acts(&owner, 60).await.unwrap());
        for promise in store.promises(&owner).await.unwrap() {
            assert!(promise.may_wake(60));
            store.promise_woken(&promise, 60).await.unwrap();
        }
        assert!(store.nova_acts(&owner, 61).await.unwrap());
        assert!(!store.nova_acts(&owner, 61 + ACTS).await.unwrap());
        // Told is told; the other stays open until she did it.
        let open = store.promises(&owner).await.unwrap();
        assert_eq!(open.len(), 1);
        assert!(!open[0].may_wake(61) && open[0].may_wake(60 + AGAIN));
        assert!(store.promise_closed(&id, "Moved.", 70).await.unwrap());
        assert!(!store.promise_closed(&id, "Moved.", 71).await.unwrap());
        assert!(store.promises(&owner).await.unwrap().is_empty());
    }
}
