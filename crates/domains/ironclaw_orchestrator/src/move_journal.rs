//! The durable journal of thread sends (`orch_move_journal`; the states and
//! what each means for the fence are in `crate::thread_moves`' module docs).

use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::inbox::InboxMovedTo;

use super::MOVE_HOLD_TTL;
use crate::engine::Result;
use crate::error::OrchestratorError;
use crate::model::Millis;
use crate::store::{Cols, Store, s};

/// Where a thread's latest send is (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveState {
    Prepared,
    Sending,
    TargetCommitted,
    SourceClosed,
    Aborted,
}

impl MoveState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Sending => "sending",
            Self::TargetCommitted => "target_committed",
            Self::SourceClosed => "source_closed",
            Self::Aborted => "aborted",
        }
    }

    fn parse(raw: &str) -> Result<Self> {
        [
            Self::Prepared,
            Self::Sending,
            Self::TargetCommitted,
            Self::SourceClosed,
            Self::Aborted,
        ]
        .into_iter()
        .find(|state| state.as_str() == raw)
        .ok_or_else(|| OrchestratorError::Store(format!("move journal: unknown state {raw}")))
    }
}

/// One thread's row of `orch_move_journal`: its latest send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveJournalEntry {
    pub thread_id: ThreadId,
    /// Minted on part 0; a send started over is a new operation.
    pub operation_id: String,
    /// Where it went, known from `target_committed` on.
    pub to_environment_id: Option<String>,
    pub to_environment_label: Option<String>,
    pub remote_thread_id: Option<String>,
    pub state: MoveState,
    /// The last part left: the target may hold the whole thread.
    pub target_may_hold: bool,
    pub updated_at: Millis,
}

impl MoveJournalEntry {
    /// The send is neither closed nor aborted.
    pub fn open(&self) -> bool {
        !matches!(self.state, MoveState::SourceClosed | MoveState::Aborted)
    }

    /// Whether the thread takes no turn at `now` because of this send.
    pub fn fenced(&self, now: Millis) -> bool {
        match self.state {
            MoveState::TargetCommitted => true,
            MoveState::Prepared | MoveState::Sending => {
                self.target_may_hold || now.saturating_sub(self.updated_at) < hold_ttl_ms()
            }
            MoveState::SourceClosed | MoveState::Aborted => false,
        }
    }
}

fn hold_ttl_ms() -> Millis {
    Millis::try_from(MOVE_HOLD_TTL.as_millis()).unwrap_or(Millis::MAX)
}

fn journal_row(r: &libsql::Row) -> Result<MoveJournalEntry> {
    let mut c = Cols::new(r);
    Ok(MoveJournalEntry {
        thread_id: c.thread()?,
        operation_id: c.text()?,
        to_environment_id: c.otext()?,
        to_environment_label: c.otext()?,
        remote_thread_id: c.otext()?,
        state: MoveState::parse(&c.text()?)?,
        target_may_hold: c.int()? != 0,
        updated_at: c.int()?,
    })
}

impl Store {
    /// A send of `thread` starts (part 0): `prepared`, a new operation. A
    /// send it replaces that may have landed keeps `target_may_hold`; a
    /// thread already committed or closed is left as it is.
    pub async fn begin_move(&self, thread: &ThreadId, now: Millis) -> Result<()> {
        self.exec(
            "INSERT INTO orch_move_journal (thread_id, operation_id, state, updated_at) \
             VALUES (?1,?2,'prepared',?3) \
             ON CONFLICT(thread_id) DO UPDATE SET operation_id = excluded.operation_id, \
             state = 'prepared', to_environment = NULL, to_label = NULL, to_thread = NULL, \
             target_may_hold = CASE WHEN state IN ('prepared','sending') THEN target_may_hold \
             ELSE 0 END, updated_at = excluded.updated_at \
             WHERE state NOT IN ('target_committed','source_closed')",
            vec![
                s(thread.as_str()),
                s(uuid::Uuid::new_v4().simple().to_string()),
                now.into(),
            ],
        )
        .await?;
        Ok(())
    }

    /// A part of the send leaves (`sending`, its lease renewed); written
    /// before the part is handed out, so `last_part` is durable before the
    /// target can hold the whole thread.
    pub async fn renew_move(&self, thread: &ThreadId, last_part: bool, now: Millis) -> Result<()> {
        self.exec(
            "UPDATE orch_move_journal SET state = 'sending', \
             target_may_hold = MAX(target_may_hold, ?2), updated_at = ?3 \
             WHERE thread_id = ?1 AND state NOT IN ('target_committed','source_closed')",
            vec![s(thread.as_str()), i64::from(last_part).into(), now.into()],
        )
        .await?;
        Ok(())
    }

    /// The send stopped: `aborted`, the fence gone. Only `explicit` (the
    /// abort part) ends a send whose last part left; a committed one stays.
    pub async fn abort_move(&self, thread: &ThreadId, explicit: bool, now: Millis) -> Result<()> {
        self.exec(
            "UPDATE orch_move_journal SET state = 'aborted', target_may_hold = 0, updated_at = ?3 \
             WHERE thread_id = ?1 AND state IN ('prepared','sending') \
             AND (?2 = 1 OR target_may_hold = 0)",
            vec![s(thread.as_str()), i64::from(explicit).into(), now.into()],
        )
        .await?;
        Ok(())
    }

    /// The target holds `thread` (`target_committed`): from here the fence
    /// only ends in the close, however often this or the close is retried.
    pub async fn commit_move(&self, thread: &ThreadId, to: &InboxMovedTo) -> Result<()> {
        self.exec(
            "INSERT INTO orch_move_journal (thread_id, operation_id, to_environment, to_label, \
             to_thread, state, target_may_hold, updated_at) \
             VALUES (?1,?2,?3,?4,?5,'target_committed',1,?6) \
             ON CONFLICT(thread_id) DO UPDATE SET to_environment = excluded.to_environment, \
             to_label = excluded.to_label, to_thread = excluded.to_thread, \
             state = 'target_committed', target_may_hold = 1, updated_at = excluded.updated_at",
            vec![
                s(thread.as_str()),
                s(uuid::Uuid::new_v4().simple().to_string()),
                s(&to.environment_id),
                s(&to.label),
                s(&to.thread_id),
                to.moved_at.into(),
            ],
        )
        .await?;
        Ok(())
    }

    /// Every `target_committed` send becomes `source_closed` with its
    /// `orch_thread_moves` row, in one transaction (idempotent).
    pub(super) async fn close_committed(&self) -> Result<()> {
        let committed = self
            .row(
                "SELECT COUNT(*) FROM orch_move_journal WHERE state = 'target_committed'",
                Vec::new(),
                |r| Cols::new(r).int(),
            )
            .await?
            .unwrap_or(0);
        if committed == 0 {
            return Ok(());
        }
        self.tx(vec![
            (
                "INSERT OR REPLACE INTO orch_thread_moves \
                 (thread_id, to_environment, to_label, to_thread, moved_at) \
                 SELECT thread_id, to_environment, to_label, to_thread, updated_at \
                 FROM orch_move_journal WHERE state = 'target_committed'"
                    .to_string(),
                Vec::new(),
            ),
            (
                "UPDATE orch_move_journal SET state = 'source_closed' \
                 WHERE state = 'target_committed'"
                    .to_string(),
                Vec::new(),
            ),
        ])
        .await
    }

    /// Finish what a crash cut short: committed sends are closed, and sends
    /// whose last part never left and whose lease ran out at `now` are
    /// aborted. Idempotent; also done lazily by the reads below.
    pub async fn reconcile_move_journal(&self, now: Millis) -> Result<()> {
        self.close_committed().await?;
        self.exec(
            "UPDATE orch_move_journal SET state = 'aborted', updated_at = ?1 \
             WHERE state IN ('prepared','sending') AND target_may_hold = 0 AND updated_at <= ?2",
            vec![now.into(), now.saturating_sub(hold_ttl_ms()).into()],
        )
        .await?;
        Ok(())
    }

    /// `thread`'s latest send, if it was ever sent.
    pub async fn move_journal(&self, thread: &ThreadId) -> Result<Option<MoveJournalEntry>> {
        self.row(
            "SELECT thread_id, operation_id, to_environment, to_label, to_thread, state, \
             target_may_hold, updated_at FROM orch_move_journal WHERE thread_id = ?1",
            vec![s(thread.as_str())],
            journal_row,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    fn laptop(moved_at: i64) -> ironclaw_product_contracts::inbox::InboxMovedTo {
        ironclaw_product_contracts::inbox::InboxMovedTo {
            environment_id: "env-laptop".into(),
            label: "Laptop".into(),
            thread_id: "far".into(),
            moved_at,
        }
    }

    /// A thread on its way takes no turn (`thread_moving`) until its send is
    /// aborted; its own send may start over meanwhile.
    #[tokio::test]
    async fn a_thread_on_its_way_is_held_until_the_send_ends() {
        use crate::model::now_ms;
        use crate::tests::{harness, scope, tid};
        let h = harness().await;
        let t = tid("move-held-7b3");
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        let store = h.engine.store();
        store.begin_move(&t, now_ms()).await.unwrap();
        let err = h.engine.refuse_moved(&t).await.unwrap_err();
        assert_eq!(err.code(), "thread_moving");
        let record = store.thread(&t).await.unwrap().unwrap();
        assert!(
            h.engine.move_header(&record).await.is_ok(),
            "a send starts over"
        );
        store.abort_move(&t, false, now_ms()).await.unwrap();
        assert!(h.engine.refuse_moved(&t).await.is_ok());
        let entry = store.move_journal(&t).await.unwrap().unwrap();
        assert_eq!(entry.state, super::MoveState::Aborted);
    }

    /// A crash mid-send: the fence is in the database, so the restarted
    /// backend still holds the thread, until the abort part or (while the
    /// last part never left) the lease running out.
    #[tokio::test]
    async fn a_send_cut_short_by_a_restart_stays_fenced_until_abort_or_lease_expiry() {
        use super::super::MOVE_HOLD_TTL;
        use super::MoveState;
        use crate::model::now_ms;
        use crate::tests::{harness, open_engine, scope, tid};
        let h = harness().await;
        let (aborted, lapsed, last_out) = (tid("mv-abort"), tid("mv-lapse"), tid("mv-last"));
        let ttl = i64::try_from(MOVE_HOLD_TTL.as_millis()).unwrap();
        let now = now_ms();
        for t in [&aborted, &lapsed, &last_out] {
            h.engine.ensure_thread(t, &scope(), None).await.unwrap();
            h.engine.store().begin_move(t, now).await.unwrap();
        }
        let store = h.engine.store();
        store.renew_move(&aborted, false, now).await.unwrap();
        // Its lease already ran out; its last part never left.
        store.renew_move(&lapsed, false, now - ttl).await.unwrap();
        // Its last part left long ago: the target may hold it.
        store
            .renew_move(&last_out, true, now - 3 * ttl)
            .await
            .unwrap();
        let first = store.move_journal(&last_out).await.unwrap().unwrap();
        assert_eq!(first.state, MoveState::Sending);

        // The process dies; a new one opens the same database.
        let engine = open_engine(&h.db).await;
        let code = |r: crate::engine::Result<()>| r.map_err(|e| e.code().to_string());
        assert_eq!(
            code(engine.refuse_moved(&aborted).await),
            Err("thread_moving".into())
        );
        assert_eq!(
            code(engine.refuse_moved(&last_out).await),
            Err("thread_moving".into()),
            "no lease ends a send whose last part left"
        );
        assert_eq!(code(engine.refuse_moved(&lapsed).await), Ok(()));
        let store = engine.store();
        let state = |t| async move { store.move_journal(t).await.unwrap().unwrap().state };
        assert_eq!(state(&lapsed).await, MoveState::Aborted);

        // A plan that only went away (not the abort part) keeps the thread
        // whose last part left; the abort part lets both go.
        engine
            .store()
            .abort_move(&last_out, false, now)
            .await
            .unwrap();
        assert!(engine.refuse_moved(&last_out).await.is_err());
        // A send started over is a new operation, and still fenced.
        engine
            .store()
            .begin_move(&last_out, now - 3 * ttl)
            .await
            .unwrap();
        let again = engine
            .store()
            .move_journal(&last_out)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(again.operation_id, first.operation_id);
        assert!(again.target_may_hold && again.state == MoveState::Prepared);
        for t in [&aborted, &last_out] {
            engine.store().abort_move(t, true, now).await.unwrap();
            assert_eq!(code(engine.refuse_moved(t).await), Ok(()));
            assert_eq!(state(t).await, MoveState::Aborted);
        }
    }

    /// A crash after the target committed and before the source closed:
    /// the thread is fenced the whole time, and reconciling closes it (the
    /// moved row and the journal in one step), however often it runs.
    #[tokio::test]
    async fn a_committed_move_cut_short_by_a_restart_is_closed_by_reconcile() {
        use super::MoveState;
        use crate::model::now_ms;
        use crate::tests::{harness, open_engine, scope, tid};
        let h = harness().await;
        let (t, lazy) = (tid("mv-committed"), tid("mv-committed-lazy"));
        for t in [&t, &lazy] {
            h.engine.ensure_thread(t, &scope(), None).await.unwrap();
            h.engine.store().begin_move(t, 1).await.unwrap();
            h.engine.store().renew_move(t, true, 1).await.unwrap();
            h.engine.store().commit_move(t, &laptop(7)).await.unwrap();
        }

        // The process dies before `orch_thread_moves` is written.
        let engine = open_engine(&h.db).await;
        let store = engine.store();
        let moved_rows = || async {
            store
                .row("SELECT COUNT(*) FROM orch_thread_moves", Vec::new(), |r| {
                    crate::store::Cols::new(r).int()
                })
                .await
                .unwrap()
        };
        assert_eq!(moved_rows().await, Some(0));
        let before = store.move_journal(&t).await.unwrap().unwrap();
        assert_eq!(before.state, MoveState::TargetCommitted);
        assert_eq!(before.remote_thread_id.as_deref(), Some("far"));
        assert!(before.fenced(now_ms()), "fenced before the close");
        // Neither an abort nor a new send un-fences a committed move.
        store.abort_move(&t, true, now_ms()).await.unwrap();
        store.begin_move(&t, now_ms()).await.unwrap();
        let held = store.move_journal(&t).await.unwrap().unwrap();
        assert_eq!(held.state, MoveState::TargetCommitted);

        store.reconcile_move_journal(now_ms()).await.unwrap();
        store.reconcile_move_journal(now_ms()).await.unwrap();
        assert_eq!(moved_rows().await, Some(2));
        let closed = store.move_journal(&t).await.unwrap().unwrap();
        assert_eq!(closed.state, MoveState::SourceClosed);
        let err = engine.refuse_moved(&t).await.unwrap_err();
        assert_eq!(err.code(), "thread_moved");
        assert_eq!(store.moved_to(&t).await.unwrap(), Some(laptop(7)));
        let record = store.thread(&t).await.unwrap().unwrap();
        let err = engine.move_header(&record).await.unwrap_err();
        assert_eq!(err.code(), "thread_moved", "it is not sent again");
    }

    /// Without an explicit reconcile, the first turn (or read of where the
    /// thread went) after the restart closes a committed move itself.
    #[tokio::test]
    async fn a_committed_move_is_closed_by_the_first_turn_after_a_restart() {
        use crate::tests::{harness, open_engine, scope, tid};
        let h = harness().await;
        let t = tid("mv-lazy-close");
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        h.engine.store().commit_move(&t, &laptop(9)).await.unwrap();
        let engine = open_engine(&h.db).await;
        let err = engine.refuse_moved(&t).await.unwrap_err();
        assert_eq!(err.code(), "thread_moved");
        let owner = crate::profiles::ProfileOwner::from(&scope());
        let moves = engine.store().thread_moves(&owner).await.unwrap();
        assert_eq!(moves.get(t.as_str()), Some(&laptop(9)));
    }
}
