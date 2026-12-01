//! A wake the runtime accepted is delivered: a store write that fails
//! afterwards is retried, never a reason to send the wake again, and never
//! leaves a queue row stuck in `sending`.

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

#[tokio::test]
async fn a_delivered_result_whose_ack_fails_is_acknowledged_later_never_resent() {
    let h = harness().await;
    let (id, child) = delegate_from(&h, "p", "work").await;
    finish(
        &h.engine,
        &child,
        TurnOutcome::completed(Some("done".into())),
    )
    .await;
    break_writes(&h, "orch_tasks", "NEW.delivery = 'delivered'").await;
    h.engine.tick().await;
    h.engine.tick().await;
    assert_eq!(
        h.rt.starts_on(&tid("p")).len(),
        1,
        "started once, not again"
    );
    heal(&h).await;
    h.engine.tick().await;
    assert_eq!(delivery_of(&h, &id).await, Delivery::Delivered);
    finish(&h.engine, &tid("p"), TurnOutcome::completed(None)).await;
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&tid("p")).len(), 1, "never resent");
}

#[tokio::test]
async fn a_started_queue_item_whose_settle_fails_is_settled_later_never_resent() {
    let h = harness().await;
    let q = tid("q");
    h.engine.ensure_thread(&q, &scope(), None).await.unwrap();
    let item = h
        .engine
        .store()
        .queue_insert(
            &q,
            "hello",
            &crate::admission::Sender::of(Author::User),
            QueueKind::Message,
            None,
            None,
        )
        .await
        .unwrap();
    break_writes(&h, "orch_queue", "NEW.status = 'sent'").await;
    h.engine.tick().await;
    finish(&h.engine, &q, TurnOutcome::completed(None)).await;
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&q), vec!["hello".to_string()]);
    heal(&h).await;
    h.engine.tick().await;
    let row = h.engine.store().queue(&q, true).await.unwrap();
    let row = row.iter().find(|r| r.id == item).unwrap();
    assert_eq!(row.status, QueueStatus::Sent, "not stuck in sending");
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&q).len(), 1, "never resent");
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

/// A continuation is marked fired before its turn starts: one that cannot
/// be marked never starts (so it can never start twice), and one whose
/// turn does not start goes back to armed with its attempt returned.
#[tokio::test]
async fn a_continuation_is_claimed_before_it_starts_and_released_when_it_does_not() {
    let h = harness().await;
    let t = usage_limited(&h, "t").await;
    break_writes(&h, "orch_recoveries", "NEW.status = 'firing'").await;
    h.engine.tick().await;
    assert!(h.rt.starts_on(&t).is_empty(), "never started unmarked");
    heal(&h).await;

    let u = usage_limited(&h, "u").await;
    h.rt.unknown.lock().unwrap().push(u.clone());
    h.engine.tick().await;
    let rows = h.engine.store().recoveries_for(&u).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, RecoveryStatus::Armed, "{rows:?}");
    assert_eq!(rows[0].attempts, 0, "{rows:?}");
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

/// A steer the runtime took whose settle fails is settled later: its row
/// never stays `sending`, so the queue behind it drains.
#[tokio::test]
async fn a_steer_whose_settle_fails_never_blocks_the_queue() {
    let h = harness().await;
    let a = running(&h, "a").await;
    h.engine.tick().await; // boot (and its restart-only repair) is behind us
    break_writes(&h, "orch_queue", "NEW.status = 'sent'").await;
    h.engine.user_turn(&a, "steer it").await.unwrap();
    assert_eq!(h.rt.steered_on(&a.thread_id), vec!["steer it".to_string()]);
    heal(&h).await;
    h.engine.tick().await;
    // Settled while the turn still runs, not only once it ends.
    let rows = h.engine.store().queue(&a.thread_id, true).await.unwrap();
    let steer = rows.iter().find(|r| r.text == "steer it").unwrap();
    assert_eq!(steer.status, QueueStatus::Sent, "{rows:?}");
    finish(&h.engine, &a.thread_id, TurnOutcome::completed(None)).await;
    h.engine
        .queue_add(&a.thread_id, "next", Author::User)
        .await
        .unwrap();
    h.engine.tick().await;
    assert_eq!(
        h.rt.starts_on(&a.thread_id),
        vec!["next".to_string()],
        "the queue drains, and the steer is never sent again"
    );
    let rows = h.engine.store().queue(&a.thread_id, true).await.unwrap();
    let steer = rows.iter().find(|r| r.text == "steer it").unwrap();
    assert_eq!(steer.status, QueueStatus::Sent, "{rows:?}");
}

/// A resumed turn that hits the usage limit again is armed and resumed
/// again: the first resume's mark was written before it started, so it
/// never lands on the second attempt.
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

/// A started turn whose running state cannot be saved keeps its thread
/// busy: nothing else starts beside it.
#[tokio::test]
async fn a_turn_whose_running_state_is_owed_keeps_its_thread_busy() {
    let h = harness().await;
    let q = tid("q");
    h.engine.ensure_thread(&q, &scope(), None).await.unwrap();
    for text in ["one", "two"] {
        h.engine
            .store()
            .queue_insert(
                &q,
                text,
                &crate::admission::Sender::of(Author::User),
                QueueKind::Message,
                None,
                None,
            )
            .await
            .unwrap();
    }
    break_writes(&h, "orch_threads", "NEW.turn_state = 'running'").await;
    h.engine.tick().await;
    h.engine.tick().await;
    assert_eq!(
        h.rt.starts_on(&q),
        vec!["one".to_string()],
        "one turn at a time"
    );
    heal(&h).await;
    // The run's end frees the thread (its id was never saved, so any run
    // end on it counts); the next message then starts.
    finish(&h.engine, &q, TurnOutcome::completed(None)).await;
    h.engine.tick().await;
    assert_eq!(
        h.rt.starts_on(&q),
        vec!["one".to_string(), "two".to_string()]
    );
}

/// A child's late reply while its result's ack is owed reaches the parent
/// alone: the result it already got is not sent again.
#[tokio::test]
async fn a_late_reply_during_an_owed_ack_is_delivered_alone() {
    let h = harness().await;
    let (_, child) = delegate_from(&h, "p", "work").await;
    finish(
        &h.engine,
        &child,
        TurnOutcome::completed(Some("first answer".into())),
    )
    .await;
    break_writes(&h, "orch_tasks", "NEW.delivery = 'delivered'").await;
    h.engine.tick().await;
    for late in ["late answer", "later answer"] {
        finish(&h.engine, &child, TurnOutcome::completed(Some(late.into()))).await;
    }
    heal(&h).await;
    finish(&h.engine, &tid("p"), TurnOutcome::completed(None)).await;
    h.engine.tick().await;
    h.engine.tick().await;
    let cards = h.rt.starts_on(&tid("p"));
    assert_eq!(cards.len(), 2, "{cards:?}");
    assert!(
        cards[1].contains("late answer")
            && cards[1].contains("later answer")
            && !cards[1].contains("first answer"),
        "{cards:?}"
    );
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

#[test]
fn a_busy_reservation_is_released_only_by_its_own_run() {
    let ledger = crate::wakes::AckLedger::default();
    let t = tid("t");
    ledger.reserve_running(&t, Some("r2".into()));
    ledger.release_running(&t, Some("r1"));
    assert!(ledger.holds_running(&t), "an older run's end keeps it");
    ledger.release_running(&t, Some("r2"));
    assert!(!ledger.holds_running(&t));
}

/// Boot settles a continuation left `firing`: fired when its thread
/// recorded a turn start after the claim, armed again (attempt returned)
/// when the process ended before the turn started.
#[tokio::test]
async fn boot_settles_firing_continuations_by_whether_a_turn_started() {
    let h = harness().await;
    let started = usage_limited(&h, "started").await;
    break_writes(&h, "orch_recoveries", "NEW.status = 'fired'").await;
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&started).len(), 1);
    heal(&h).await;
    let never = usage_limited(&h, "never").await;
    h.db.connect()
        .unwrap()
        .execute(
            "UPDATE orch_recoveries SET status = 'firing', attempts = 1, fired_at = 1 \
             WHERE thread_id = 'never'", // safety: one test-only statement
            (),
        )
        .await
        .unwrap();
    let reborn = crate::tests::open_engine(&h.db).await;
    reborn.register_runtime(h.rt.clone());
    reborn.tick().await;
    let row = |t: ThreadId| {
        let engine = reborn.clone();
        async move { engine.store().recoveries_for(&t).await.unwrap().remove(0) }
    };
    assert_eq!(row(started).await.status, RecoveryStatus::Fired);
    // Armed again at boot, so the same tick resumed it: one attempt.
    let never_row = row(never.clone()).await;
    assert_eq!(h.rt.starts_on(&never).len(), 1, "{never_row:?}");
    assert_eq!(never_row.status, RecoveryStatus::Fired);
    assert_eq!(never_row.attempts, 1, "{never_row:?}");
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

/// Cancelling a child whose running state could not be saved stops its
/// run instead of finalizing it as idle.
#[tokio::test]
async fn cancelling_a_child_with_a_reserved_run_stops_it() {
    let h = harness().await;
    break_writes(&h, "orch_threads", "NEW.turn_state = 'running'").await;
    let (id, child) = delegate_from(&h, "p", "work").await;
    heal(&h).await;
    h.engine
        .cancel_task(&crate::tests::ctx("p"), &id, "stop")
        .await
        .unwrap();
    assert!(h.rt.cancelled.lock().unwrap().contains(&child));
    let task = h.engine.store().task(&id).await.unwrap().unwrap();
    assert_ne!(
        task.status,
        TaskStatus::Cancelled,
        "waits for the run's end"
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
