//! A child settle is paid exactly once and in turn order, even when a
//! store error lands after its write or between a child's turn ends, and a
//! settle lost anyway is found by the tick.

use super::*;

const LATE: &str = "Reply from the child chat after the task ended";

/// The parent's result transfers for `parent`.
async fn result_transfers(r: &Repo, parent: &str) -> i64 {
    r.engine
        .store()
        .row(
            "SELECT COUNT(*) FROM orch_transfers WHERE kind = 'subagent_result' \
             AND target_thread = ?1",
            vec![libsql::Value::Text(parent.into())],
            |row| crate::store::Cols::new(row).int(),
        )
        .await
        .unwrap()
        .unwrap_or(0)
}

async fn sql(r: &Repo, statement: &str) {
    r.engine.store().exec(statement, vec![]).await.unwrap();
}

/// The result's transfer cannot be written at the turn end: the terminal
/// write goes with it (one transaction), the retry lands once, and no
/// "late reply" of the same turn follows. Then an owed settle whose paid
/// mark fails after its settle landed is paid again: it finds its key and
/// writes nothing twice (usage once, no late reply).
#[tokio::test]
async fn a_settle_whose_write_landed_is_never_paid_twice() {
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let id = view["taskId"].as_str().unwrap().to_string();
    rename(&r, "orch_transfers", "transfers_away").await;
    r.engine
        .turn_finished(&child, None, done_with_usage("done"), now_ms())
        .await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    rename(&r, "transfers_away", "orch_transfers").await;
    r.wait_status(&id, TaskStatus::Completed).await;
    // Room for a duplicate retry to land.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let task = r.task(&id).await;
    assert_eq!(task.status, TaskStatus::Completed, "{task:?}");
    assert_eq!(task.usage, Some(USAGE), "counted once");
    let result = task.result.unwrap_or_default();
    assert!(!result.contains(LATE), "{result}");
    assert_eq!(result_transfers(&r, "parent").await, 1);

    // Owed, settled, but its paid mark fails: paid again, once.
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let id = view["taskId"].as_str().unwrap().to_string();
    r.engine
        .child_settle_drains
        .lock()
        .unwrap()
        .insert(child.clone());
    r.finish_inside_a_start(&child, done_with_usage("done"))
        .await;
    sql(
        &r,
        "CREATE TRIGGER no_paid BEFORE UPDATE OF paid_at ON orch_child_settles \
         BEGIN SELECT RAISE(ABORT, 'injected'); END",
    )
    .await;
    r.engine.child_settle_drains.lock().unwrap().clear();
    assert!(r.engine.drain_child_settles(&child).await.is_err());
    let task = r.task(&id).await;
    assert_eq!(task.status, TaskStatus::Completed, "{task:?}");
    assert!(r.engine.store().child_settle_owed(&child).await.unwrap());
    sql(&r, "DROP TRIGGER no_paid").await;
    r.engine.drain_child_settles(&child).await.unwrap();
    assert!(!r.engine.store().child_settle_owed(&child).await.unwrap());
    let task = r.task(&id).await;
    assert_eq!(task.usage, Some(USAGE), "counted once");
    let result = task.result.unwrap_or_default();
    assert!(!result.contains(LATE), "{result}");
    assert_eq!(result_transfers(&r, "parent").await, 1);
}

/// Turn N's settle fails and is retried from memory; turn N+1 ends while
/// it is pending. N+1 waits behind N (it never settles ahead of it): once
/// N lands, N+1 arrives after it as a late reply.
#[tokio::test]
async fn a_later_turn_end_waits_behind_a_settle_retried_from_memory() {
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let id = view["taskId"].as_str().unwrap().to_string();
    sql(
        &r,
        "CREATE TRIGGER fail_first BEFORE UPDATE ON orch_tasks WHEN NEW.result LIKE 'first%' \
         BEGIN SELECT RAISE(ABORT, 'injected'); END",
    )
    .await;
    r.engine
        .turn_finished(
            &child,
            Some("first-run".into()),
            TurnOutcome::completed(Some("first".into())),
            now_ms(),
        )
        .await;
    r.engine
        .turn_finished(
            &child,
            Some("second-run".into()),
            TurnOutcome::completed(Some("second".into())),
            now_ms(),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let task = r.task(&id).await;
    assert!(
        !task.status.is_terminal(),
        "N+1 settled ahead of N: {task:?}"
    );

    sql(&r, "DROP TRIGGER fail_first").await;
    let mut result = String::new();
    for _ in 0..500 {
        result = r.task(&id).await.result.unwrap_or_default();
        if result.contains("second") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let first = result.find("first").expect("the first turn's result");
    let second = result.find("second").expect("the second turn's late reply");
    assert!(first < second, "{result}");
    assert_eq!(r.task(&id).await.status, TaskStatus::Completed);
}

/// Retries that give up (the task cannot be written throughout) owe the
/// settle durably, so the tick pays it once the store is back.
#[tokio::test]
async fn retries_that_give_up_owe_the_settle() {
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let id = view["taskId"].as_str().unwrap().to_string();
    sql(
        &r,
        "CREATE TRIGGER no_task_writes BEFORE UPDATE ON orch_tasks \
         BEGIN SELECT RAISE(ABORT, 'injected'); END",
    )
    .await;
    r.engine
        .turn_finished(&child, None, done_with_usage("done"), now_ms())
        .await;
    let mut owed = false;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        owed = r.engine.store().child_settle_owed(&child).await.unwrap();
        if owed {
            break;
        }
    }
    assert!(owed, "given up, the settle is owed");
    sql(&r, "DROP TRIGGER no_task_writes").await;
    r.engine.drain_child_settles(&child).await.unwrap();
    let task = r.task(&id).await;
    assert_eq!(task.status, TaskStatus::Completed, "{task:?}");
    assert_eq!(task.usage, Some(USAGE), "counted once");
}

/// A settle lost outright (never written, never owed: a quit before its
/// retries finished) is found by the tick: the child idle past the grace,
/// its last turn ended, the task still live. Not before the grace, and not
/// while a quit's hold says the person's Continue will run it again.
#[tokio::test]
async fn the_tick_settles_a_lost_child_settle() {
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let id = view["taskId"].as_str().unwrap().to_string();
    let store = r.engine.store();
    let lost = |ended_at: Millis| {
        let (store, child) = (store.clone(), child.clone());
        async move {
            store
                .insert_turn_log(&TurnLogRecord {
                    id: TurnLogId::generate(),
                    thread_id: child.clone(),
                    run_id: Some(format!("run-{ended_at}")),
                    status: TurnEndStatus::Completed,
                    started_at: None,
                    ended_at,
                    usage: Some(USAGE),
                    error: None,
                })
                .await
                .unwrap();
            store
                .set_turn_ended(&child, None, TurnState::Idle, None, ended_at)
                .await
                .unwrap();
        }
    };
    store
        .exec(
            "UPDATE orch_tasks SET started_at = ?2 WHERE id = ?1",
            vec![libsql::Value::Text(id.clone()), (now_ms() - 600_000).into()],
        )
        .await
        .unwrap();
    lost(now_ms()).await;
    r.engine.tick().await;
    assert_eq!(
        r.task(&id).await.status,
        TaskStatus::Running,
        "within the grace"
    );

    lost(now_ms() - 300_000).await;
    store
        .set_hold(&child, Some(HoldReason::Interrupted))
        .await
        .unwrap();
    r.engine.tick().await;
    assert_eq!(
        r.task(&id).await.status,
        TaskStatus::Running,
        "Continue runs it"
    );

    store.set_hold(&child, None).await.unwrap();
    r.engine.tick().await;
    let task = r.task(&id).await;
    assert_eq!(task.status, TaskStatus::Completed, "{task:?}");
    assert_eq!(task.usage, Some(USAGE), "the lost turn's usage");
    r.engine.tick().await;
    assert_eq!(r.task(&id).await.usage, Some(USAGE), "settled once");
}

/// A replayed old turn end (its `at` already past the sweep's grace) is
/// being settled when the tick's sweep runs: the sweep leaves it to the
/// live settle. A completion lands once (no "late reply" of the same
/// turn), and a usage-limited end waits for its resume instead of failing.
#[tokio::test]
async fn the_sweep_leaves_a_turn_end_in_flight_to_its_live_settle() {
    let limited = TurnOutcome {
        usage_limit_resets_at: Some(now_ms() + 3_600_000),
        ..TurnOutcome::ended(TurnEndStatus::Failed, Some("usage limit".into()))
    };
    for (outcome, settled) in [
        (done_with_usage("done"), TaskStatus::Completed),
        (limited, TaskStatus::Waiting),
    ] {
        let r = repo(true).await;
        let view = r.delegate("look only").await;
        let child = child_of(&view);
        let id = view["taskId"].as_str().unwrap().to_string();
        r.engine
            .store()
            .exec(
                "UPDATE orch_tasks SET started_at = ?2 WHERE id = ?1",
                vec![libsql::Value::Text(id.clone()), (now_ms() - 600_000).into()],
            )
            .await
            .unwrap();
        let (reached, release) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        let engine = r.engine.clone();
        let ended = tokio::spawn(crate::child_settle::test_pause::PAUSE.scope(
            (reached.clone(), release.clone()),
            {
                let child = child.clone();
                async move {
                    engine
                        .turn_finished(&child, None, outcome, now_ms() - 300_000)
                        .await;
                }
            },
        ));
        reached.notified().await;
        r.engine.sweep_lost_child_settles().await.unwrap();
        release.notify_one();
        ended.await.unwrap();
        let task = r.task(&id).await;
        assert_eq!(task.status, settled, "{task:?}");
        let result = task.result.unwrap_or_default();
        assert!(!result.contains(LATE), "{result}");
        if settled == TaskStatus::Completed {
            assert_eq!(task.usage, Some(USAGE), "counted once");
            assert_eq!(result_transfers(&r, "parent").await, 1);
        }
    }
}

/// Turn N's settle can be neither written nor owed throughout its retries
/// (lost); turn N+1 waits behind it. Given up, the child's queue stops: N+1
/// never settles directly ahead of the lost N. The tick's sweep then
/// settles the task from the child's last turn, once.
#[tokio::test]
async fn a_lost_settle_stops_its_childs_queue_for_the_sweep() {
    let r = repo(true).await;
    let view = r.delegate("look only").await;
    let child = child_of(&view);
    let id = view["taskId"].as_str().unwrap().to_string();
    sql(
        &r,
        "CREATE TRIGGER fail_first BEFORE UPDATE ON orch_tasks WHEN NEW.result LIKE 'first%' \
         BEGIN SELECT RAISE(ABORT, 'injected'); END",
    )
    .await;
    sql(
        &r,
        "CREATE TRIGGER no_first_owe BEFORE INSERT ON orch_child_settles \
         WHEN NEW.outcome LIKE '%first%' BEGIN SELECT RAISE(ABORT, 'injected'); END",
    )
    .await;
    for text in ["first", "second"] {
        r.engine
            .turn_finished(
                &child,
                None,
                TurnOutcome::completed(Some(text.into())),
                now_ms(),
            )
            .await;
    }
    for _ in 0..100 {
        if !r.engine.child_settle_retries.pending(&child) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!r.engine.child_settle_retries.pending(&child), "given up");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let task = r.task(&id).await;
    assert_eq!(
        task.status,
        TaskStatus::Running,
        "N+1 settled ahead of the lost N: {task:?}"
    );

    // The store back and past the grace: the sweep settles it from the
    // last turn, once.
    sql(&r, "DROP TRIGGER fail_first").await;
    sql(&r, "DROP TRIGGER no_first_owe").await;
    let long_ago = now_ms() - 300_000;
    let store = r.engine.store();
    store
        .exec(
            "UPDATE orch_tasks SET started_at = ?2 WHERE id = ?1",
            vec![libsql::Value::Text(id.clone()), (long_ago - 1).into()],
        )
        .await
        .unwrap();
    store
        .exec(
            "UPDATE orch_threads SET turn_ended_at = ?2 WHERE thread_id = ?1",
            vec![libsql::Value::Text(child.as_str().into()), long_ago.into()],
        )
        .await
        .unwrap();
    r.engine.sweep_lost_child_settles().await.unwrap();
    let task = r.task(&id).await;
    assert_eq!(task.status, TaskStatus::Completed, "{task:?}");
    assert_eq!(result_transfers(&r, "parent").await, 1);
}
