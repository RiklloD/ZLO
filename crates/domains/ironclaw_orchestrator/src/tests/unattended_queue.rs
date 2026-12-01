//! A run nobody started by hand never changes what a person queued: its
//! `t3_queue edit | remove | reorder | promote` touch only items an
//! unattended run queued (or a schedule's own fire), its `clear` clears only
//! those, and it never moves its items ahead of a person's. The person's
//! own queue actions, and an attended agent's, are unchanged.

use super::*;
use serde_json::Value;

fn unattended(thread: &str) -> CallContext {
    CallContext {
        unattended: true,
        ..ctx(thread)
    }
}

async fn queue(h: &Harness, caller: &CallContext, args: Value) -> Value {
    h.engine.call_tool("t3_queue", caller, &args).await
}

/// Pending items of `t` in queue order: (text, unattended mark).
async fn pending(h: &Harness, t: &ThreadId) -> Vec<(String, bool)> {
    h.engine
        .store()
        .queue(t, false)
        .await
        .unwrap()
        .into_iter()
        .filter(|q| q.status == QueueStatus::Pending)
        .map(|q| (q.text, q.unattended))
        .collect()
}

fn queued_id(view: &Value) -> String {
    view["queuedId"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn an_unattended_caller_never_changes_what_a_person_queued() {
    let h = harness().await;
    for raw in ["sched", "q"] {
        h.engine
            .ensure_thread(&tid(raw), &scope(), None)
            .await
            .unwrap();
    }
    let t = tid("q");
    let person = queued_id(&h.engine.queue_add(&t, "mine", Author::User).await.unwrap());
    let attended = queued_id(
        &h.engine
            .queue_add_from_agent(&t, "attended agent's", false)
            .await
            .unwrap(),
    );
    let own = queued_id(
        &queue(
            &h,
            &unattended("sched"),
            json!({"action": "add", "thread": "q", "text": "own"}),
        )
        .await,
    );
    let other = queued_id(
        &h.engine
            .queue_add_from_agent(&t, "other unattended", true)
            .await
            .unwrap(),
    );
    let by = unattended("sched");

    for (action, id) in [("edit", &person), ("edit", &attended)] {
        let out = queue(
            &h,
            &by,
            json!({"action": action, "thread": "q", "id": id, "text": "rewritten"}),
        )
        .await;
        assert_eq!(out["error"], "queue_refused", "{action} {id}: {out}");
        assert!(out.to_string().contains("person"), "{out}");
    }
    for action in ["remove", "promote"] {
        let out = queue(
            &h,
            &by,
            json!({"action": action, "thread": "q", "id": person}),
        )
        .await;
        assert_eq!(out["error"], "queue_refused", "{action}: {out}");
    }
    let moved = queue(
        &h,
        &by,
        json!({"action": "reorder", "thread": "q", "id": person}),
    )
    .await;
    assert_eq!(moved["error"], "queue_refused", "{moved}");
    let jumped = queue(
        &h,
        &by,
        json!({"action": "reorder", "thread": "q", "id": own, "before_id": person}),
    )
    .await;
    assert_eq!(
        jumped["error"], "queue_refused",
        "ahead of a person: {jumped}"
    );
    assert!(h.rt.starts_on(&t).is_empty() && h.rt.steered_on(&t).is_empty());
    assert_eq!(
        pending(&h, &t).await,
        vec![
            ("mine".into(), false),
            ("attended agent's".into(), false),
            ("own".into(), true),
            ("other unattended".into(), true),
        ],
        "nothing a person queued changed"
    );

    // Its own items it may edit (still unattended), reorder behind and
    // among the person's, and remove.
    let edited = queue(
        &h,
        &by,
        json!({"action": "edit", "thread": "q", "id": own, "text": "own, edited"}),
    )
    .await;
    assert_eq!(edited["ok"], true, "{edited}");
    let behind = queue(
        &h,
        &by,
        json!({"action": "reorder", "thread": "q", "id": other, "before_id": own}),
    )
    .await;
    assert_eq!(behind["ok"], true, "{behind}");
    let removed = queue(
        &h,
        &by,
        json!({"action": "remove", "thread": "q", "id": other}),
    )
    .await;
    assert_eq!(removed["ok"], true, "{removed}");
    assert_eq!(
        pending(&h, &t).await,
        vec![
            ("mine".into(), false),
            ("attended agent's".into(), false),
            ("own, edited".into(), true),
        ]
    );

    // Its clear clears only unattended items.
    h.engine
        .store()
        .queue_add(&t, "[Scheduled: Mail]\n\ncheck", Author::Schedule)
        .await
        .unwrap();
    let cleared = queue(&h, &by, json!({"action": "clear", "thread": "q"})).await;
    assert_eq!(cleared["ok"], true, "{cleared}");
    assert_eq!(cleared["kept"], 2, "{cleared}");
    assert_eq!(
        pending(&h, &t).await,
        vec![("mine".into(), false), ("attended agent's".into(), false)]
    );

    // An attended agent (and the person) still change anything.
    let attended_by = ctx("sched");
    let out = queue(
        &h,
        &attended_by,
        json!({"action": "edit", "thread": "q", "id": person, "text": "mine, edited"}),
    )
    .await;
    assert_eq!(out["ok"], true, "{out}");
    let out = queue(
        &h,
        &attended_by,
        json!({"action": "reorder", "thread": "q", "id": attended, "before_id": person}),
    )
    .await;
    assert_eq!(out["ok"], true, "{out}");
    h.engine
        .queue_remove(&t, &QueueItemId::new(&attended).unwrap())
        .await
        .unwrap();
    assert_eq!(pending(&h, &t).await, vec![("mine, edited".into(), false)]);
    let out = queue(&h, &attended_by, json!({"action": "clear", "thread": "q"})).await;
    assert_eq!(out["ok"], true, "{out}");
    assert!(pending(&h, &t).await.is_empty());
}
