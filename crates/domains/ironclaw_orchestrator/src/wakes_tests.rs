//! Per-item wake isolation, continuations, steer refusal, and boot recovery.

use serde_json::json;

use ironclaw_host_api::ids::ThreadId;

use crate::model::*;
use crate::runtime::TurnOutcome;
use crate::tests::{delegate_from, delivery_of, finish, harness, scope, tid};

/// Make every write of `sql_when` on `table` fail until [`heal`] runs.
async fn break_writes(h: &crate::tests::Harness, table: &str, sql_when: &str) {
    h.db.connect()
        .unwrap()
        .execute(
            // safety: one test-only statement, nothing to keep atomic
            &format!(
                "CREATE TRIGGER broken BEFORE UPDATE ON {table} WHEN {sql_when} \
                 BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END"
            ),
            (),
        )
        .await
        .unwrap();
}

async fn heal(h: &crate::tests::Harness) {
    h.db.connect()
        .unwrap()
        .execute("DROP TRIGGER broken", ()) // safety: one test-only statement, nothing to keep atomic
        .await
        .unwrap();
}

async fn usage_limited(h: &crate::tests::Harness, name: &str) -> ThreadId {
    h.engine
        .store()
        .set_settings(&json!({"usage_limit_grace_ms": 0}))
        .await
        .unwrap();
    let t = tid(name);
    h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
    assert!(h.engine.arm_usage_limit(&t, now_ms(), None).await.unwrap());
    t
}

/// One cancel that cannot be finalized never keeps the others running.
#[tokio::test]
async fn a_cancel_that_cannot_be_written_never_blocks_the_others() {
    let h = harness().await;
    let (stuck, stuck_child) = delegate_from(&h, "a", "first").await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let (other, other_child) = delegate_from(&h, "b", "second").await;
    for (parent, id) in [("a", &stuck), ("b", &other)] {
        h.engine
            .cancel_task(&crate::tests::ctx(parent), id, "stop")
            .await
            .unwrap();
    }
    for child in [&stuck_child, &other_child] {
        h.engine
            .store()
            .set_turn_ended(child, None, TurnState::Idle, None, now_ms())
            .await
            .unwrap();
    }
    break_writes(
        &h,
        "orch_tasks",
        &format!("NEW.status = 'cancelled' AND NEW.id = '{stuck}'"),
    )
    .await;
    h.engine.tick().await;
    let status = |id: TaskId| {
        let engine = h.engine.clone();
        async move { engine.store().task(&id).await.unwrap().unwrap().status }
    };
    assert_ne!(status(stuck.clone()).await, TaskStatus::Cancelled);
    assert_eq!(status(other).await, TaskStatus::Cancelled);
}

/// A child its parent stops reports what it had done: the parent's wake
/// carries the reason, the run's tool calls and the child's last words.
#[tokio::test]
async fn a_cancelled_child_hands_back_its_work_so_far() {
    use crate::runtime::{HistoryMessage, HistoryRole};
    let h = harness().await;
    let (id, child) = delegate_from(&h, "a", "look it up").await;
    let said = |text: &str, calls: &[&str]| HistoryMessage {
        tool_calls: calls.iter().map(|c| c.to_string()).collect(),
        run_id: Some("r1".into()),
        ..crate::tests::msg(HistoryRole::Assistant, text)
    };
    h.rt.history.lock().unwrap().insert(
        child.clone(),
        vec![
            said("Two candidates so far.", &["search()", "read()"]),
            said("", &["search()"]),
        ],
    );
    h.engine
        .cancel_task(&crate::tests::ctx("a"), &id, "found it myself")
        .await
        .unwrap();
    h.engine
        .store()
        .set_turn_ended(&child, None, TurnState::Idle, None, now_ms())
        .await
        .unwrap();
    h.engine.tick().await;
    let task = h.engine.store().task(&id).await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Cancelled);
    assert_eq!(
        task.result.as_deref(),
        Some("Work so far (3 tool calls), its last words:\n\nTwo candidates so far.")
    );
    h.engine.tick().await;
    let wake = h.rt.starts_on(&tid("a")).pop().unwrap_or_default();
    assert!(
        wake.contains("Cancelled: found it myself\n\nWork so far (3 tool calls)"),
        "{wake}"
    );
}

async fn running(h: &crate::tests::Harness, name: &str) -> ThreadRecord {
    let thread = tid(name);
    h.engine
        .ensure_thread(&thread, &scope(), None)
        .await
        .unwrap();
    h.engine
        .store()
        .set_turn_running(&thread, Some("r1"), now_ms())
        .await
        .unwrap();
    h.engine.store().thread(&thread).await.unwrap().unwrap()
}

/// A resumed turn that hits the usage limit again is armed and resumed again.
#[tokio::test]
async fn a_continuation_cut_again_is_resumed_again() {
    let h = harness().await;
    let t = usage_limited(&h, "t").await;
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&t).len(), 1);
    let mut cut = TurnOutcome::completed(None);
    cut.usage_limit_resets_at = Some(now_ms());
    finish(&h.engine, &t, cut).await;
    h.engine.tick().await;
    let rows = h.engine.store().recoveries_for(&t).await.unwrap();
    assert_eq!(h.rt.starts_on(&t).len(), 2, "resumed again: {rows:?}");
}

/// An explicit steer refused during a compaction leaves no delivery row
/// that could run it later.
#[tokio::test]
async fn a_steer_refused_during_compaction_leaves_no_row() {
    let h = harness().await;
    let c = tid("c");
    h.engine.ensure_thread(&c, &scope(), None).await.unwrap();
    let record = h.engine.store().thread(&c).await.unwrap().unwrap();
    h.engine.user_turn(&record, "/compact").await.unwrap();
    let _refused = h
        .engine
        .send(
            &crate::tests::ctx("caller"),
            &c,
            "steer it",
            SendMode::Steer,
        )
        .await;
    let rows = h.engine.store().queue(&c, true).await.unwrap();
    assert!(rows.iter().all(|r| r.text != "steer it"), "{rows:?}");
}

/// A claim whose steer the runtime already took (its settle lost to an
/// exit) is sent at boot, never queued to run again.
#[tokio::test]
async fn boot_counts_a_claim_with_a_taken_steer_as_sent() {
    let h = harness().await;
    let a = running(&h, "a").await;
    h.engine.tick().await;
    break_writes(&h, "orch_queue", "NEW.status = 'sent'").await;
    h.engine.user_turn(&a, "steer it").await.unwrap();
    heal(&h).await;
    // The read report landed; then the backend exited before settling.
    h.db.connect()
        .unwrap()
        .execute("UPDATE orch_steers SET state = 'read'", ()) // safety: one test-only statement
        .await
        .unwrap();
    let reborn = crate::tests::open_engine(&h.db).await;
    reborn.register_runtime(h.rt.clone());
    reborn.tick().await;
    let rows = reborn.store().queue(&a.thread_id, true).await.unwrap();
    assert_eq!(rows[0].status, QueueStatus::Sent, "{rows:?}");
}

/// A steer requeued because its run never read it keeps its queue row: a
/// later claim of that row is not "taken" by the old steer at boot.
#[tokio::test]
async fn boot_never_counts_an_old_requeued_steer_as_this_claims() {
    let h = crate::tests::harness_with(crate::tests::FakeRuntime {
        reads: true,
        ..Default::default()
    })
    .await;
    let a = running(&h, "a").await;
    h.engine.user_turn(&a, "steer it").await.unwrap();
    finish(&h.engine, &a.thread_id, TurnOutcome::completed(None)).await;
    let rows = h.engine.store().queue(&a.thread_id, false).await.unwrap();
    let row = rows.iter().find(|r| r.text == "steer it").unwrap();
    assert_eq!(row.status, QueueStatus::Pending, "requeued: {rows:?}");
    tokio::time::sleep(std::time::Duration::from_millis(3)).await;
    // The next drain claimed it, then the backend exited.
    assert!(
        h.engine
            .store()
            .queue_claim_item(&row.id, "c1")
            .await
            .unwrap()
            .is_some()
    );
    let reborn = crate::tests::open_engine(&h.db).await;
    reborn.register_runtime(h.rt.clone());
    reborn.tick().await;
    assert!(
        h.rt.starts_on(&a.thread_id)
            .iter()
            .any(|t| t.contains("steer it")),
        "run, not dropped: {:?}",
        h.rt.starts_on(&a.thread_id)
    );
}

/// A delegated result the runtime takes by restarting the parent's turn
/// (`SteerOutcome::Restarted`: the result is the new turn's prompt) is
/// delivered: it is never sent again when that turn ends.
#[tokio::test]
async fn a_result_steer_that_restarts_the_turn_is_delivered_once() {
    use crate::runtime::{SteerOutcome, TurnEventSink as _};
    let h = crate::tests::harness_with(crate::tests::FakeRuntime {
        gentle: true,
        ..crate::tests::FakeRuntime::default()
    })
    .await;
    let (id, child) = delegate_from(&h, "restart-parent", "work").await;
    let parent = running(&h, "restart-parent").await.thread_id;
    finish(
        &h.engine,
        &child,
        TurnOutcome::completed(Some("done".into())),
    )
    .await;
    h.rt.script_steers(&[SteerOutcome::Restarted]);
    h.engine.tick().await;
    assert_eq!(h.rt.steered_on(&parent).len(), 1, "taken as a restart");
    assert_eq!(delivery_of(&h, &id).await, Delivery::Delivered);
    h.engine
        .turn_started(&parent, Some("r2".into()), now_ms())
        .await;
    finish(&h.engine, &parent, TurnOutcome::completed(None)).await;
    h.engine.tick().await;
    h.engine.tick().await;
    assert!(h.rt.starts_on(&parent).is_empty(), "never delivered again");
    assert_eq!(h.rt.steered_on(&parent).len(), 1);
}
