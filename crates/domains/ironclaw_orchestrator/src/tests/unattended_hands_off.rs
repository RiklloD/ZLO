//! A run nobody started by hand (a schedule's turn, its subagents) never
//! takes a person's turn or hold from them: it cannot restart or cancel a
//! person's running turn, nor lift a hold the person (or a quit) put on a
//! queue. Each refusal is model-visible; the person's own action is
//! unchanged.

use super::*;
use serde_json::Value;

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
