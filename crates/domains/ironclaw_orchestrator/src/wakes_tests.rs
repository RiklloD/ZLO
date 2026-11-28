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
