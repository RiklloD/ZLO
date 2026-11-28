//! A wake the runtime accepted is delivered: a store write that fails
//! afterwards is retried, never a reason to send the wake again, and never
//! leaves a queue row stuck in `sending`.

use serde_json::json;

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
        .queue_insert(&q, "hello", Author::User, QueueKind::Message, None, None)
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

#[tokio::test]
async fn a_fired_continuation_whose_settle_fails_never_fires_twice() {
    let h = harness().await;
    h.engine
        .store()
        .set_settings(&json!({"usage_limit_grace_ms": 0}))
        .await
        .unwrap();
    let t = tid("t");
    h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
    assert!(h.engine.arm_usage_limit(&t, now_ms(), None).await.unwrap());
    break_writes(&h, "orch_recoveries", "NEW.status = 'fired'").await;
    h.engine.tick().await;
    finish(&h.engine, &t, TurnOutcome::completed(None)).await;
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&t).len(), 1, "continued once");
    heal(&h).await;
    h.engine.tick().await;
    let fired = h.engine.store().recoveries_for(&t).await.unwrap();
    assert!(
        fired.iter().all(|r| r.status == RecoveryStatus::Fired),
        "{fired:?}"
    );
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&t).len(), 1, "never continued twice");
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

/// A resumed turn that hits the usage limit again while the first resume's
/// "fired" mark is still owed is armed again, not lost.
#[tokio::test]
async fn a_continuation_cut_again_before_its_ack_is_armed_again() {
    let h = harness().await;
    h.engine
        .store()
        .set_settings(&json!({"usage_limit_grace_ms": 0}))
        .await
        .unwrap();
    let t = tid("t");
    h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
    let reset = now_ms();
    assert!(h.engine.arm_usage_limit(&t, reset, None).await.unwrap());
    break_writes(&h, "orch_recoveries", "NEW.status = 'fired'").await;
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&t).len(), 1);
    heal(&h).await;
    let mut cut = TurnOutcome::completed(None);
    cut.usage_limit_resets_at = Some(reset);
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
            .queue_insert(&q, text, Author::User, QueueKind::Message, None, None)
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
    h.engine.tick().await;
    assert!(
        h.engine
            .store()
            .thread(&q)
            .await
            .unwrap()
            .unwrap()
            .is_running()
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
    finish(
        &h.engine,
        &child,
        TurnOutcome::completed(Some("late answer".into())),
    )
    .await;
    heal(&h).await;
    finish(&h.engine, &tid("p"), TurnOutcome::completed(None)).await;
    h.engine.tick().await;
    h.engine.tick().await;
    let cards = h.rt.starts_on(&tid("p"));
    assert_eq!(cards.len(), 2, "{cards:?}");
    assert!(cards[1].contains("late answer") && !cards[1].contains("first answer"));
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
