//! A moved thread is closed (`crate::thread_moves`): no turn, no queued
//! message, no second trip; a same-thread schedule keeps it here, and one
//! that fires anyway says why on the schedule.

use ironclaw_product_contracts::inbox::InboxMovedTo;

use super::schedules_and_goals::FakePlanner;
use super::*;
use crate::error::OrchestratorError;
use crate::model::SendMode;

fn moved_code<T: std::fmt::Debug>(result: Result<T, OrchestratorError>) -> &'static str {
    match result {
        Err(error) => error.code(),
        Ok(value) => panic!("not refused: {value:?}"),
    }
}

#[tokio::test]
async fn a_moved_thread_takes_nothing_more() {
    let h = harness().await;
    h.engine.set_schedule_planner(Arc::new(FakePlanner));
    let t = tid("move-src");
    let other = tid("move-other");
    for id in [&t, &other] {
        h.engine.ensure_thread(id, &scope(), None).await.unwrap();
    }
    let record = || async { h.engine.store().thread(&t).await.unwrap().unwrap() };

    // A schedule that posts into the thread keeps it here until it is off.
    let created = h
        .engine
        .schedule_action(
            &ctx("move-src"),
            json!({"action": "create", "title": "Daily", "prompt": "check",
                   "schedule": {"type": "interval", "everyMs": 3_600_000}}),
        )
        .await
        .unwrap();
    let schedule = created["schedule"]["id"].as_str().unwrap().to_string();
    let refused = h.engine.move_header(&record().await).await.unwrap_err();
    assert_eq!(refused.code(), "thread_scheduled");
    assert!(
        refused.to_string().contains("Switch it off or delete it"),
        "{refused}"
    );
    h.engine
        .schedule_action(
            &ctx("move-src"),
            json!({"action": "update", "id": schedule, "enabled": false}),
        )
        .await
        .unwrap();
    // It goes by the name the person knows it by, there too.
    let name = crate::inbox::SavedTitle {
        title: "Cheap flats".into(),
        replies: None,
    };
    let owner = crate::profiles::ProfileOwner::from(&scope());
    h.engine
        .store()
        .inbox_set_title(&owner, &t, &name, None, 1)
        .await
        .unwrap();
    let header = h.engine.move_header(&record().await).await.unwrap();
    assert_eq!(header.title.as_deref(), Some("Cheap flats"));
    assert!(
        header.handoff.contains("\"Cheap flats\""),
        "{}",
        header.handoff
    );

    // A subagent's result still waiting for the thread when it leaves.
    h.engine
        .store()
        .exec(
            "INSERT INTO orch_tasks (id, parent_thread, root_thread, depth, title, role, \
             runtime_id, prompt, status, delivery, result, created_at, finished_at) \
             VALUES ('k1', ?1, ?1, 1, 'x', 'general', 'fake', 'p', 'completed', 'pending', \
             'found it', 1, 2)",
            vec![crate::store::s(t.as_str())],
        )
        .await
        .unwrap();
    h.engine
        .store()
        .mark_moved(
            &t,
            &InboxMovedTo {
                environment_id: "env-laptop".into(),
                label: "Laptop".into(),
                thread_id: "far".into(),
                moved_at: 3,
            },
        )
        .await
        .unwrap();

    let second = h.engine.move_header(&record().await).await.unwrap_err();
    assert_eq!(second.code(), "thread_moved");
    assert!(
        second.to_string().contains("continues on Laptop"),
        "{second}"
    );
    assert_eq!(
        moved_code(h.engine.user_turn(&record().await, "hi").await),
        "thread_moved"
    );
    for mode in [SendMode::Auto, SendMode::Steer, SendMode::Queue] {
        assert_eq!(
            moved_code(h.engine.send(&ctx("move-other"), &t, "go", mode).await),
            "thread_moved"
        );
    }
    assert_eq!(
        moved_code(h.engine.queue_add(&t, "later", Author::User).await),
        "thread_moved"
    );
    // Runtime operations (review, compact) and a fork merging back are
    // refused too.
    assert_eq!(
        moved_code(
            h.engine
                .thread_action(
                    &record().await,
                    ironclaw_product_contracts::orchestration::ThreadAction::Compact,
                )
                .await
        ),
        "thread_moved"
    );
    let fork = h.engine.store().thread(&other).await.unwrap().unwrap();
    assert_eq!(
        moved_code(
            h.engine
                .merge_back(
                    &ctx("move-other"),
                    &fork,
                    Some(&t),
                    None,
                    None,
                    Author::User
                )
                .await
        ),
        "thread_moved"
    );

    // The schedule switched back on fires at the moved thread: nothing is
    // posted, and the schedule says why.
    h.engine
        .schedule_action(
            &ctx("move-src"),
            json!({"action": "update", "id": schedule, "enabled": true}),
        )
        .await
        .unwrap();
    h.engine
        .store()
        .exec(
            "UPDATE orch_schedules SET next_run_at = 1 WHERE id = ?1",
            vec![crate::store::s(&schedule)],
        )
        .await
        .unwrap();
    h.engine.fire_schedules().await.unwrap();
    let error: Option<String> = h
        .engine
        .store()
        .row(
            "SELECT last_error FROM orch_schedules WHERE id = ?1",
            vec![crate::store::s(&schedule)],
            |r| crate::store::Cols::new(r).otext(),
        )
        .await
        .unwrap()
        .flatten();
    assert!(
        error.as_deref().is_some_and(|e| e.contains("thread_moved")),
        "{error:?}"
    );

    // No turn ran and no row waits for the thread (the engine's own
    // `user_turn` above leaves its refused delivery cancelled; the product
    // surface refuses before it); the result is kept on its task,
    // undelivered.
    h.engine.deliver_results().await.unwrap();
    let rows = h.engine.store().queue(&t, true).await.unwrap();
    assert!(
        rows.iter()
            .all(|q| q.status == QueueStatus::Cancelled && q.created_by == Author::User),
        "{rows:?}"
    );
    assert!(!record().await.is_running());
    assert!(
        h.engine
            .store()
            .pending_deliveries()
            .await
            .unwrap()
            .is_empty()
    );
    let task = h
        .engine
        .store()
        .task(&TaskId::new("k1").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(task.result.as_deref(), Some("found it"));
    assert_eq!(task.delivery, Delivery::Pending);
}
