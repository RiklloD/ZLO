//! A run nobody started by hand (a schedule's turn, its subagents) never
//! takes a person's turn or hold from them: it cannot restart or cancel a
//! person's running turn, nor lift a hold the person (or a quit) put on a
//! queue. Each refusal is model-visible; the person's own action is
//! unchanged.

use super::*;
use serde_json::Value;

#[path = "unattended_follow_ups.rs"]
mod follow_ups;
#[path = "unattended_queue.rs"]
mod queue;

fn unattended(thread: &str) -> CallContext {
    CallContext {
        unattended: true,
        ..ctx(thread)
    }
}

async fn call(h: &Harness, caller: &CallContext, tool: &str, args: Value) -> Value {
    h.engine.call_tool(tool, caller, &args).await
}

/// A thread with a person's turn running.
async fn persons_turn(h: &Harness, raw: &str) -> ThreadId {
    let t = tid(raw);
    h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
    h.engine
        .store()
        .set_turn_running(&t, Some("person-run"), now_ms())
        .await
        .unwrap();
    t
}

#[tokio::test]
async fn an_unattended_send_never_restarts_a_persons_turn() {
    let h = harness().await;
    h.engine
        .ensure_thread(&tid("sched"), &scope(), None)
        .await
        .unwrap();
    let a = persons_turn(&h, "hands-a").await;
    h.rt.script_steers(&[SteerOutcome::Restarted]);
    let refused = call(
        &h,
        &unattended("sched"),
        "t3_thread",
        json!({"action": "send", "thread": a.as_str(), "message": "again", "mode": "restart"}),
    )
    .await;
    assert_eq!(refused["error"], "restart_refused", "{refused}");
    assert!(refused.to_string().contains("mode='queue'"), "{refused}");
    assert!(h.rt.steered_on(&a).is_empty(), "the runtime was asked");
    assert!(!h.engine.unattended_runs().run_unattended(&a, None));

    // The person's (attended) restart goes through.
    let restarted = call(
        &h,
        &ctx("sched"),
        "t3_thread",
        json!({"action": "send", "thread": a.as_str(), "message": "again", "mode": "restart"}),
    )
    .await;
    assert_eq!(restarted["delivery"], "restarted", "{restarted}");
}

/// `t3_queue release` of a hold the person put (a Stop, a hold) or a quit
/// left (`Interrupted`, whose release resumes the cut turn) is refused to
/// an unattended caller; its own hold never replaces theirs. The person's
/// release still works.
#[tokio::test]
async fn an_unattended_caller_never_lifts_a_persons_hold() {
    let h = harness().await;
    h.engine
        .ensure_thread(&tid("sched"), &scope(), None)
        .await
        .unwrap();
    for (raw, hold) in [
        ("hold-user", HoldReason::User),
        ("hold-stopped", HoldReason::Stopped),
        ("hold-quit", HoldReason::Interrupted),
    ] {
        let t = tid(raw);
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        h.engine.store().set_hold(&t, Some(hold)).await.unwrap();
        h.engine
            .store()
            .queue_add(&t, "later", Author::User)
            .await
            .unwrap();
        let refused = call(
            &h,
            &unattended("sched"),
            "t3_queue",
            json!({"action": "release", "thread": t.as_str()}),
        )
        .await;
        assert_eq!(refused["error"], "release_refused", "{raw}: {refused}");
        assert!(refused.to_string().contains("person"), "{refused}");
        let held = call(
            &h,
            &unattended("sched"),
            "t3_queue",
            json!({"action": "hold", "thread": t.as_str()}),
        )
        .await;
        assert_eq!(held["ok"], true, "{raw}: {held}");
        h.engine.tick().await;
        assert_eq!(
            h.engine.store().hold(&t).await.unwrap(),
            Some(hold),
            "{raw}"
        );
        assert!(h.rt.starts_on(&t).is_empty(), "{raw}: nothing ran");

        h.engine.queue_hold(&t, false).await.unwrap();
        assert_eq!(h.engine.store().hold(&t).await.unwrap(), None, "{raw}");
    }
}

/// `t3_task cancel` from an unattended parent never cuts a person's turn
/// in the child thread (the person typed into it).
#[tokio::test]
async fn an_unattended_cancel_never_cuts_a_persons_turn_in_the_child() {
    let h = harness().await;
    h.engine
        .ensure_thread(&tid("sched"), &scope(), None)
        .await
        .unwrap();
    *h.rt.next_run.lock().unwrap() = Some("child-run".into());
    let task = call(
        &h,
        &unattended("sched"),
        "t3_delegate",
        json!({"task": "look around"}),
    )
    .await;
    let id = task["taskId"].as_str().unwrap().to_string();
    let child = tid(task["childThreadId"].as_str().unwrap());
    h.engine
        .store()
        .set_turn_running(&child, Some("person-run"), now_ms())
        .await
        .unwrap();
    let refused = call(
        &h,
        &unattended("sched"),
        "t3_task",
        json!({"action": "cancel", "task_id": id}),
    )
    .await;
    assert_eq!(refused["error"], "cancel_refused", "{refused}");
    assert!(
        h.rt.cancelled.lock().unwrap().is_empty(),
        "the turn was cut"
    );
    let record = h
        .engine
        .store()
        .task(&TaskId::new(&id).unwrap())
        .await
        .unwrap()
        .unwrap();
    assert!(!record.cancel_requested && !record.status.is_terminal());

    // Its own (unattended) turn it may cancel.
    h.engine
        .store()
        .set_turn_running(&child, Some("child-run"), now_ms())
        .await
        .unwrap();
    let cancelled = call(
        &h,
        &unattended("sched"),
        "t3_task",
        json!({"action": "cancel", "task_id": id}),
    )
    .await;
    assert_ne!(cancelled["error"], "cancel_refused", "{cancelled}");
}

/// An unattended cancel reaches the whole subtree, so it checks the whole
/// subtree: a person's turn (or hold) in a grandchild refuses it, and
/// nothing is marked. The person's own cancel never replaces a hold they
/// put with `Cancelled`.
#[tokio::test]
async fn an_unattended_cancel_checks_the_whole_subtree_and_keeps_a_persons_hold() {
    let h = harness().await;
    h.engine
        .ensure_thread(&tid("sched"), &scope(), None)
        .await
        .unwrap();
    *h.rt.next_run.lock().unwrap() = Some("child-run".into());
    let task = call(
        &h,
        &unattended("sched"),
        "t3_delegate",
        json!({"task": "look around"}),
    )
    .await;
    let id = TaskId::new(task["taskId"].as_str().unwrap()).unwrap();
    let child = tid(task["childThreadId"].as_str().unwrap());
    *h.rt.next_run.lock().unwrap() = Some("grand-run".into());
    let child_ctx = CallContext {
        run_id: Some("child-run".into()),
        ..unattended(child.as_str())
    };
    let grand_task = call(&h, &child_ctx, "t3_delegate", json!({"task": "deeper"})).await;
    let grand_id = TaskId::new(grand_task["taskId"].as_str().unwrap()).unwrap();
    let grand = tid(grand_task["childThreadId"].as_str().unwrap());
    let store = h.engine.store();
    let untouched = |why: &'static str| {
        let (h, id, grand_id) = (&h, id.clone(), grand_id.clone());
        async move {
            for task in [&id, &grand_id] {
                let record = h.engine.store().task(task).await.unwrap().unwrap();
                assert!(!record.cancel_requested, "{why}: {record:?}");
            }
            assert!(h.rt.cancelled.lock().unwrap().is_empty(), "{why}");
        }
    };

    // A person's turn in the grandchild.
    store
        .set_turn_running(&grand, Some("person-run"), now_ms())
        .await
        .unwrap();
    let refused = call(
        &h,
        &unattended("sched"),
        "t3_task",
        json!({"action": "cancel", "task_id": id.as_str()}),
    )
    .await;
    assert_eq!(refused["error"], "cancel_refused", "{refused}");
    untouched("a person's turn below").await;

    // The grandchild's own run again, but the person holds its queue.
    store
        .set_turn_running(&grand, Some("grand-run"), now_ms())
        .await
        .unwrap();
    store
        .set_hold(&grand, Some(HoldReason::User))
        .await
        .unwrap();
    let refused = call(
        &h,
        &unattended("sched"),
        "t3_task",
        json!({"action": "cancel", "task_id": id.as_str()}),
    )
    .await;
    assert_eq!(refused["error"], "cancel_refused", "{refused}");
    untouched("a person's hold below").await;

    // With neither, its own subtree it may cancel.
    store.set_hold(&grand, None).await.unwrap();
    let cancelled = call(
        &h,
        &unattended("sched"),
        "t3_task",
        json!({"action": "cancel", "task_id": id.as_str()}),
    )
    .await;
    assert_ne!(cancelled["error"], "cancel_refused", "{cancelled}");
    assert!(
        store
            .task(&grand_id)
            .await
            .unwrap()
            .unwrap()
            .cancel_requested
    );

    // The person's cancel goes through their own hold, and keeps it.
    let (person_task, person_child) = delegate_from(&h, "person-parent", "look").await;
    store
        .set_hold(&person_child, Some(HoldReason::User))
        .await
        .unwrap();
    h.engine
        .cancel_task(&ctx("person-parent"), &person_task, "stop")
        .await
        .unwrap();
    assert!(
        store
            .task(&person_task)
            .await
            .unwrap()
            .unwrap()
            .cancel_requested
    );
    assert_eq!(
        store.hold(&person_child).await.unwrap(),
        Some(HoldReason::User),
        "the person's hold stays theirs"
    );
}
