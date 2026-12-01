//! The engine's own follow-ups on a thread whose mark is ambiguous, and the
//! worktree and quit-hold rules for unattended callers: what a run nobody
//! started by hand may touch is only what is surely its own.

use super::*;

/// An unattended run's subagent: its task and child thread, running
/// `child-run` (marked unattended).
async fn unattended_child(h: &Harness) -> (TaskId, ThreadId) {
    h.engine
        .ensure_thread(&tid("sched"), &scope(), None)
        .await
        .unwrap();
    *h.rt.next_run.lock().unwrap() = Some("child-run".into());
    let task = call(
        h,
        &unattended("sched"),
        "t3_delegate",
        json!({"task": "look around"}),
    )
    .await;
    (
        TaskId::new(task["taskId"].as_str().unwrap()).unwrap(),
        tid(task["childThreadId"].as_str().unwrap()),
    )
}

/// A fire restarts the child; the person restarts it before the runtime
/// names that run (the mark becomes unbound). The person's turn is cut by a
/// quit and the person continues it: the engine's auto-continue never makes
/// the thread "surely unattended", so no unattended restart or cancel cuts
/// the person's continuation. The person's own restart still goes through.
#[tokio::test]
async fn an_engine_follow_up_under_an_unbound_mark_stays_unbound() {
    let h = harness().await;
    let runs = h.engine.unattended_runs();
    let (task, child) = unattended_child(&h).await;
    let store = h.engine.store();
    store
        .set_turn_running(&child, Some("child-run"), now_ms())
        .await
        .unwrap();
    h.engine
        .unattended
        .begin(&child, TurnOrigin::Schedule, false)
        .superseding(Some("child-run"))
        .restarted();
    h.rt.script_steers(&[SteerOutcome::Restarted]);
    let out = h
        .engine
        .send(&ctx("person"), &child, "mine", SendMode::Restart)
        .await
        .unwrap();
    assert_eq!(out["delivery"], "restarted", "{out}");
    h.engine
        .turn_started(&child, Some("person-run".into()), now_ms())
        .await;
    // A quit cuts the person's turn; the person continues it.
    store
        .set_hold(&child, Some(HoldReason::Interrupted))
        .await
        .unwrap();
    h.engine
        .turn_finished(
            &child,
            Some("person-run".into()),
            TurnOutcome::ended(TurnEndStatus::Interrupted, None),
            now_ms(),
        )
        .await;
    *h.rt.next_run.lock().unwrap() = Some("continue-run".into());
    h.engine.queue_hold(&child, false).await.unwrap();
    assert!(
        h.rt.starts_on(&child).len() >= 2,
        "the auto-continue started"
    );
    let running = store.thread(&child).await.unwrap().unwrap();
    let run = running.active_run_id.clone();
    assert!(running.is_running(), "{running:?}");
    assert!(
        !runs.run_surely_unattended(&child, run.as_deref()),
        "never bound to the person's continuation"
    );
    assert!(
        runs.run_unattended(&child, run.as_deref()),
        "what the run may do still fails closed"
    );

    h.rt.script_steers(&[SteerOutcome::Restarted]);
    let refused = call(
        &h,
        &unattended("sched"),
        "t3_thread",
        json!({"action": "send", "thread": child.as_str(), "message": "x", "mode": "restart"}),
    )
    .await;
    assert_eq!(refused["error"], "restart_refused", "{refused}");
    let refused = call(
        &h,
        &unattended("sched"),
        "t3_task",
        json!({"action": "cancel", "task_id": task.as_str()}),
    )
    .await;
    assert_eq!(refused["error"], "cancel_refused", "{refused}");
    assert!(
        h.rt.cancelled.lock().unwrap().is_empty(),
        "the turn was cut"
    );

    // The person's own restart is unaffected.
    let restarted = call(
        &h,
        &ctx("person"),
        "t3_thread",
        json!({"action": "send", "thread": child.as_str(), "message": "x", "mode": "restart"}),
    )
    .await;
    assert_eq!(restarted["delivery"], "restarted", "{restarted}");
}

/// A quit cut the unattended subagent's own run (`Interrupted` hold over
/// its last run): the run that started it may still cancel it. A quit over
/// a person's run in the child refuses the same cancel; the person's own
/// cancel goes through either way.
#[tokio::test]
async fn an_unattended_cancel_goes_through_a_quit_hold_over_its_own_run() {
    let h = harness().await;
    let (task, child) = unattended_child(&h).await;
    let store = h.engine.store();
    store
        .set_hold(&child, Some(HoldReason::Interrupted))
        .await
        .unwrap();
    h.engine
        .turn_finished(
            &child,
            Some("child-run".into()),
            TurnOutcome::ended(TurnEndStatus::Interrupted, None),
            now_ms(),
        )
        .await;
    assert!(
        !store
            .task(&task)
            .await
            .unwrap()
            .unwrap()
            .status
            .is_terminal()
    );
    let cancelled = call(
        &h,
        &unattended("sched"),
        "t3_task",
        json!({"action": "cancel", "task_id": task.as_str()}),
    )
    .await;
    assert_ne!(cancelled["error"], "cancel_refused", "{cancelled}");
    assert!(store.task(&task).await.unwrap().unwrap().cancel_requested);

    // A quit over a person's run in the child.
    let (task, child) = unattended_child(&h).await;
    store
        .set_hold(&child, Some(HoldReason::Interrupted))
        .await
        .unwrap();
    h.engine
        .turn_finished(
            &child,
            Some("child-run".into()),
            TurnOutcome::ended(TurnEndStatus::Interrupted, None),
            now_ms(),
        )
        .await;
    h.engine
        .unattended
        .begin(&child, TurnOrigin::UserPrompt, false)
        .started(Some("person-run"));
    store
        .set_turn_running(&child, Some("person-run"), now_ms())
        .await
        .unwrap();
    h.engine
        .turn_finished(
            &child,
            Some("person-run".into()),
            TurnOutcome::ended(TurnEndStatus::Interrupted, None),
            now_ms(),
        )
        .await;
    let refused = call(
        &h,
        &unattended("sched"),
        "t3_task",
        json!({"action": "cancel", "task_id": task.as_str()}),
    )
    .await;
    assert_eq!(refused["error"], "cancel_refused", "{refused}");
    assert!(!store.task(&task).await.unwrap().unwrap().cancel_requested);
    h.engine
        .cancel_task(&ctx("sched"), &task, "stop")
        .await
        .unwrap();
    assert!(store.task(&task).await.unwrap().unwrap().cancel_requested);
}

/// `t3_thread merge_worktree` / `remove_worktree` from an unattended
/// caller: refused on a person's thread (idle or running) and on a turn
/// that is not surely unattended, model-visibly, before any git work. On
/// its own subagent's thread it reaches the worktree step (here: no
/// worktree). A person's call is never refused this way.
#[tokio::test]
async fn an_unattended_caller_never_merges_or_removes_a_persons_worktree() {
    let h = harness().await;
    let (_task, child) = unattended_child(&h).await;
    let person = persons_turn(&h, "wt-person").await;
    let idle_person = tid("wt-idle-person");
    h.engine
        .ensure_thread(&idle_person, &scope(), None)
        .await
        .unwrap();
    h.engine
        .unattended
        .begin(&idle_person, TurnOrigin::UserPrompt, false)
        .started(Some("p1"));
    h.engine
        .turn_finished(
            &idle_person,
            Some("p1".into()),
            TurnOutcome::completed(None),
            now_ms(),
        )
        .await;
    for action in ["merge_worktree", "remove_worktree"] {
        for target in [&person, &idle_person] {
            let refused = call(
                &h,
                &unattended("sched"),
                "t3_thread",
                json!({"action": action, "thread": target.as_str()}),
            )
            .await;
            assert_eq!(refused["error"], "worktree_refused", "{action}: {refused}");
            assert!(refused.to_string().contains("person"), "{refused}");
            let persons = call(
                &h,
                &ctx("sched"),
                "t3_thread",
                json!({"action": action, "thread": target.as_str()}),
            )
            .await;
            assert_ne!(persons["error"], "worktree_refused", "{action}: {persons}");
        }
        let own = call(
            &h,
            &unattended("sched"),
            "t3_thread",
            json!({"action": action, "thread": child.as_str()}),
        )
        .await;
        assert_ne!(own["error"], "worktree_refused", "{action}: {own}");
    }
}
