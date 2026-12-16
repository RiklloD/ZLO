use super::*;

/// Also: an item queued with the text it goes out as (prepared by the host)
/// is delivered as that, while the queue keeps showing what was typed.
#[tokio::test]
async fn queue_drains_only_when_idle_and_unheld() {
    let h = harness().await;
    let a = tid("a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    h.engine
        .store()
        .set_turn_running(&a, Some("r0"), now_ms())
        .await
        .unwrap();
    h.engine.queue_add(&a, "first", Author::User).await.unwrap();
    let view = h
        .engine
        .queue_add_prepared(&a, "second", Some("second, prepared"), Author::User)
        .await
        .unwrap();
    assert_eq!(view["items"][1]["text"], "second", "{view}");

    h.engine.tick().await;
    assert!(h.rt.starts_on(&a).is_empty(), "busy thread must not drain");

    finish(&h.engine, &a, TurnOutcome::completed(None)).await;
    h.engine.queue_hold(&a, true).await.unwrap();
    h.engine.tick().await;
    assert!(h.rt.starts_on(&a).is_empty(), "held thread must not drain");

    h.engine.queue_hold(&a, false).await.unwrap();
    h.engine.tick().await;
    h.engine.tick().await; // still running "first": no second drain
    assert_eq!(h.rt.starts_on(&a), vec!["first".to_string()]);
    finish(&h.engine, &a, TurnOutcome::completed(None)).await;
    h.engine.tick().await;
    assert_eq!(
        h.rt.starts_on(&a),
        vec!["first".to_string(), "second, prepared".to_string()]
    );
}

/// A claim whose write fails as the statement finishes (here a deferred
/// foreign key, checked only at commit, standing in for a WAL I/O error) is
/// an error, never a claimed item: the item stays pending and nothing is
/// handed out to deliver.
#[tokio::test]
async fn a_claim_that_does_not_commit_is_an_error() {
    let h = harness().await;
    let a = tid("a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    let store = h.engine.store();
    let view = h.engine.queue_add(&a, "go", Author::User).await.unwrap();
    let id = QueueItemId::new(view["queuedId"].as_str().unwrap()).unwrap();
    for sql in [
        "PRAGMA foreign_keys = ON",
        "CREATE TABLE claim_probe_parent (id TEXT PRIMARY KEY)",
        "CREATE TABLE claim_probe (parent TEXT REFERENCES claim_probe_parent(id) \
         DEFERRABLE INITIALLY DEFERRED)",
        "CREATE TRIGGER claim_probe_on_claim AFTER UPDATE OF status ON orch_queue \
         BEGIN INSERT INTO claim_probe (parent) VALUES ('missing'); END",
    ] {
        store.exec(sql, vec![]).await.unwrap();
    }
    assert!(store.queue_claim_item(&id, "c1").await.is_err());
    let item = store.queue_item(&a, &id).await.unwrap().unwrap();
    assert_eq!(
        item.status,
        QueueStatus::Pending,
        "the claim never committed"
    );
}

/// Prepared text goes out only with the text it was made from: an older
/// backend's edit (text only) sends the edit as written, and an edit saved
/// between a delivery's read and its claim is the one sent.
#[tokio::test]
async fn prepared_text_follows_the_text_it_was_made_from() {
    let h = harness().await;
    let a = tid("a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    let store = h.engine.store();
    let item =
        |view: &serde_json::Value| QueueItemId::new(view["queuedId"].as_str().unwrap()).unwrap();

    let view = h
        .engine
        .queue_add_prepared(&a, "typed", Some("typed, expanded"), Author::User)
        .await
        .unwrap();
    let id = item(&view);
    assert!(
        store
            .queue_edit(&id, "edited by an older backend")
            .await
            .unwrap()
    );
    let read = store.queue_item(&a, &id).await.unwrap().unwrap();
    assert_eq!(read.delivery_text(), "edited by an older backend");
    // Edited back to what it was: the old expansion stays gone.
    assert!(store.queue_edit(&id, "typed").await.unwrap());
    let read = store.queue_item(&a, &id).await.unwrap().unwrap();
    assert_eq!(read.delivery_text(), "typed");
    assert!(read.prepared.is_none());

    // Read, then an edit lands, then the claim: the edit goes out.
    let view = h
        .engine
        .queue_add_prepared(&a, "v1", Some("v1, expanded"), Author::User)
        .await
        .unwrap();
    let id = item(&view);
    let stale = store.queue_item(&a, &id).await.unwrap().unwrap();
    h.engine
        .queue_edit(&a, &id, "v2", Some("v2, expanded"))
        .await
        .unwrap();
    let claimed = store.queue_claim_item(&id, "c1").await.unwrap().unwrap();
    assert_eq!(claimed.delivery_text(), "v2, expanded");
    assert_eq!(
        stale.delivery_text(),
        "v1, expanded",
        "what the stale read held"
    );
    // Claimed once: a second claim takes nothing, so nothing is sent twice.
    assert!(store.queue_claim_item(&id, "c2").await.unwrap().is_none());
}

#[tokio::test]
async fn stop_propagates_to_every_descendant() {
    let h = harness().await;
    let child = h
        .engine
        .delegate(
            &ctx("root"),
            serde_json::from_value(json!({"task": "level 1"})).unwrap(),
        )
        .await
        .unwrap();
    let child_thread = tid(child["childThreadId"].as_str().unwrap());
    let grand = h
        .engine
        .delegate(
            &ctx(child_thread.as_str()),
            serde_json::from_value(json!({"task": "level 2"})).unwrap(),
        )
        .await
        .unwrap();
    let grand_thread = tid(grand["childThreadId"].as_str().unwrap());
    // The level-1 child finishes its own turn while its child still runs.
    finish(
        &h.engine,
        &child_thread,
        TurnOutcome::completed(Some("partial".into())),
    )
    .await;
    assert_eq!(
        task_status(&h.engine, child["taskId"].as_str().unwrap()).await,
        TaskStatus::WaitingChildren
    );

    h.engine.on_user_stop(&tid("root")).await.unwrap();
    assert!(h.rt.cancelled.lock().unwrap().contains(&grand_thread));
    assert!(h.engine.store().hold(&tid("root")).await.unwrap().is_some());
    // The interrupted grandchild reports back; its task ends cancelled.
    finish(
        &h.engine,
        &grand_thread,
        TurnOutcome::ended(TurnEndStatus::Cancelled, None),
    )
    .await;
    assert_eq!(
        task_status(&h.engine, grand["taskId"].as_str().unwrap()).await,
        TaskStatus::Cancelled
    );
    // A subagent that did not finish its task stays in the inbox.
    let owner = crate::profiles::ProfileOwner::from(&scope());
    let records = h.engine.store().inbox_records(&owner).await.unwrap();
    assert!(
        records
            .get(grand_thread.as_str())
            .is_none_or(|r| r.settled_at.is_none()),
        "a cancelled subagent is not auto-settled"
    );
    // The idle level-1 child is finalized directly.
    assert_eq!(
        task_status(&h.engine, child["taskId"].as_str().unwrap()).await,
        TaskStatus::Cancelled
    );
    // The held root receives no result card until the user speaks again.
    h.engine.tick().await;
    assert!(h.rt.starts_on(&tid("root")).is_empty());
    h.engine.on_user_prompt(&tid("root")).await.unwrap();
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&tid("root")).len(), 1);
}

#[tokio::test]
async fn delegation_limits_and_result_delivery() {
    let h = harness().await;
    h.engine
        .store()
        .set_settings(&json!({"max_running_per_parent": 1}))
        .await
        .unwrap();
    let first = h
        .engine
        .delegate(
            &ctx("p"),
            serde_json::from_value(json!({"task": "x", "client_request_id": "r1"})).unwrap(),
        )
        .await
        .unwrap();
    let again = h
        .engine
        .delegate(
            &ctx("p"),
            serde_json::from_value(json!({"task": "x", "client_request_id": "r1"})).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        first["taskId"], again["taskId"],
        "client_request_id is idempotent"
    );
    // A running task tells the parent what to do now (t3code's `next`):
    // its completion wakes the thread, so end the turn instead of polling.
    let next = first["next"].as_str().unwrap_or_default();
    assert!(
        next.contains("wakes this thread") && next.contains("end your turn"),
        "a running task carries its next step: {first}"
    );
    let err = h
        .engine
        .delegate(
            &ctx("p"),
            serde_json::from_value(json!({"task": "y"})).unwrap(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "too_many_tasks");

    let child = tid(first["childThreadId"].as_str().unwrap());
    h.engine
        .store()
        .set_turn_running(&tid("p"), Some("pr"), now_ms())
        .await
        .unwrap();
    finish(
        &h.engine,
        &child,
        TurnOutcome::completed(Some("done!".into())),
    )
    .await;
    // The finished subagent's thread settles by itself; the parent stays.
    let owner = crate::profiles::ProfileOwner::from(&scope());
    let records = h.engine.store().inbox_records(&owner).await.unwrap();
    assert!(
        records
            .get(child.as_str())
            .is_some_and(|r| r.settled_at.is_some()),
        "a completed subagent is auto-settled: {records:?}"
    );
    assert!(!records.contains_key("p"), "the parent is left alone");
    h.engine.tick().await;
    assert!(
        h.rt.starts_on(&tid("p")).is_empty(),
        "busy parent waits for its card"
    );
    finish(&h.engine, &tid("p"), TurnOutcome::completed(None)).await;
    h.engine.tick().await;
    let card = h.rt.starts_on(&tid("p"));
    assert_eq!(card.len(), 1);
    assert!(card[0].contains("done!"));
    let finished = h
        .engine
        .call_tool(
            "t3_task",
            &ctx("p"),
            &json!({"action": "status", "task_id": first["taskId"]}),
        )
        .await;
    assert_eq!(finished["workState"], "result_available");
    assert!(
        finished.get("next").is_none(),
        "a finished task has no next step: {finished}"
    );
}

/// The two kinds of delegation: a subagent on this task gets the parent's
/// conversation ahead of its task; a side thread gets only its brief.
#[tokio::test]
async fn a_subagent_inherits_the_conversation_and_a_side_thread_gets_only_its_brief() {
    let h = harness().await;
    let p = tid("p");
    h.engine.ensure_thread(&p, &scope(), None).await.unwrap();
    h.rt.history.lock().unwrap().insert(
        p.clone(),
        vec![
            msg(HistoryRole::User, "We are fixing the flaky inbox poller."),
            msg(HistoryRole::Assistant, "The poller backs off to 2 s."),
        ],
    );
    let brief_of = |task: &serde_json::Value| {
        let child = tid(task["childThreadId"].as_str().unwrap());
        h.rt.starts_on(&child).join("\n")
    };

    let sub = h
        .engine
        .delegate(
            &ctx("p"),
            serde_json::from_value(
                json!({"task": "Review the back-off.", "context": "inherit", "target": {"model": "m2"}}),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let brief = brief_of(&sub);
    assert!(brief.contains("conversation so far is below"), "{brief}");
    assert!(
        brief.contains("flaky inbox poller") && brief.contains("backs off to 2 s"),
        "{brief}"
    );
    assert!(brief.ends_with("Review the back-off."), "{brief}");
    assert_eq!(sub["model"], "m2");

    let side = h
        .engine
        .delegate(
            &ctx("p"),
            serde_json::from_value(json!({"task": "Summarize the README."})).unwrap(),
        )
        .await
        .unwrap();
    let brief = brief_of(&side);
    assert!(brief.contains("conversation is not available"), "{brief}");
    assert!(!brief.contains("flaky inbox poller"), "{brief}");

    let err = h
        .engine
        .delegate(
            &ctx("p"),
            serde_json::from_value(json!({"task": "x", "context": "everything"})).unwrap(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "invalid_request");
}

#[tokio::test]
async fn a_reply_after_cancel_or_a_follow_up_still_reaches_the_parent() {
    let h = harness().await;
    let task = h
        .engine
        .delegate(
            &ctx("p"),
            serde_json::from_value(json!({"task": "review it"})).unwrap(),
        )
        .await
        .unwrap();
    let id = task["taskId"].as_str().unwrap().to_string();
    let child = tid(task["childThreadId"].as_str().unwrap());
    // The cancel finalizes without a result (the child looked idle) ...
    h.engine
        .store()
        .set_turn_ended(&child, None, TurnState::Idle, None, now_ms())
        .await
        .unwrap();
    h.engine
        .cancel_task(&ctx("p"), &TaskId::new(&id).unwrap(), "stop")
        .await
        .unwrap();
    assert_eq!(task_status(&h.engine, &id).await, TaskStatus::Cancelled);
    h.engine.tick().await;
    // ... and the run it could not stop finishes anyway.
    finish(
        &h.engine,
        &child,
        TurnOutcome::completed(Some("late review".into())),
    )
    .await;
    finish(&h.engine, &tid("p"), TurnOutcome::completed(None)).await;
    h.engine.tick().await;
    let cards = h.rt.starts_on(&tid("p"));
    assert!(
        cards.last().is_some_and(|c| c.contains("late review")),
        "the late reply is delivered: {cards:?}"
    );

    // A follow-up the person asks for in the child chat comes back too.
    finish(&h.engine, &tid("p"), TurnOutcome::completed(None)).await;
    finish(
        &h.engine,
        &child,
        TurnOutcome::completed(Some("second pass".into())),
    )
    .await;
    h.engine.tick().await;
    let cards = h.rt.starts_on(&tid("p"));
    assert!(cards.last().is_some_and(|c| c.contains("second pass")));
}

/// `next` promises a wake only to the thread the result goes to: not to
/// the child reading its own task, not to a grandparent, and not on a peer
/// task whose result is read over the link.
#[tokio::test]
async fn only_the_result_recipient_is_told_to_end_its_turn() {
    let h = harness().await;
    let (child_task, child) = delegate_from(&h, "p", "outer").await;
    let (grand_task, grand) = delegate_from(&h, child.as_str(), "inner").await;
    let status = |id: &TaskId| json!({"action": "status", "task_id": id.as_str()});

    let own = h
        .engine
        .call_tool("t3_task", &ctx(child.as_str()), &status(&grand_task))
        .await;
    assert!(own["next"].is_string(), "the parent is told: {own}");
    let above = h
        .engine
        .call_tool("t3_task", &ctx("p"), &status(&grand_task))
        .await;
    assert_eq!(above["status"], "running", "{above}");
    assert!(
        above.get("next").is_none(),
        "a grandparent gets no wake: {above}"
    );
    finish(
        &h.engine,
        &grand,
        TurnOutcome::completed(Some("inner done".into())),
    )
    .await;
    let seen = h
        .engine
        .call_tool("t3_task", &ctx("p"), &status(&grand_task))
        .await;
    assert_eq!(seen["summary"], "inner done", "{seen}");
    assert_eq!(
        delivery_of(&h, &grand_task).await,
        Delivery::Pending,
        "a grandparent's look leaves the result due to its own parent"
    );

    let lineage = h
        .engine
        .call_tool(
            "t3_thread",
            &ctx(child.as_str()),
            &json!({"action": "lineage"}),
        )
        .await;
    let from = &lineage["delegatedFrom"];
    assert_eq!(from["taskId"], child_task.as_str(), "{lineage}");
    assert!(
        from.get("next").is_none(),
        "the child's own task wakes the parent, not it: {lineage}"
    );

    h.engine
        .store()
        .set_delivery(&child_task, Delivery::None, Delivery::Skipped, now_ms())
        .await
        .unwrap();
    let skipped = h
        .engine
        .call_tool("t3_task", &ctx("p"), &status(&child_task))
        .await;
    assert!(
        skipped.get("next").is_none(),
        "no delivery, no wake: {skipped}"
    );
}

/// `mode=wait` and the result card never both deliver a result and never
/// both miss it: an inline answer takes the card back, a wait that times
/// out or whose call is dropped leaves the card due.
#[tokio::test]
async fn a_wait_answers_inline_or_leaves_the_result_card_due() {
    let h = harness().await;
    let record = |id: TaskId| {
        let store = h.engine.store();
        async move { store.task(&id).await.unwrap().unwrap() }
    };

    // Answered inline: no card.
    let (id, child) = delegate_from(&h, "p", "quick").await;
    let wait = h.engine.maybe_wait(record(id.clone()).await, true, 30.0);
    let finisher = async {
        while !h.engine.has_waiter(&id) {
            tokio::task::yield_now().await;
        }
        finish(
            &h.engine,
            &child,
            TurnOutcome::completed(Some("inline".into())),
        )
        .await;
    };
    let (view, ()) = tokio::join!(wait, finisher);
    let view = view.unwrap();
    assert_eq!(view["summary"], "inline", "{view}");
    h.engine.tick().await;
    assert!(
        h.rt.starts_on(&tid("p")).is_empty(),
        "no card after an inline answer"
    );

    // Timed out first: the result comes as a card.
    let (id, child) = delegate_from(&h, "p", "slow").await;
    let view = h
        .engine
        .maybe_wait(record(id.clone()).await, true, 0.02)
        .await
        .unwrap();
    assert_eq!(view["waitTimedOut"], true, "{view}");
    assert!(view["next"].is_string(), "{view}");
    assert!(!h.engine.has_waiter(&id), "a timed-out wait unregisters");
    finish(
        &h.engine,
        &child,
        TurnOutcome::completed(Some("late".into())),
    )
    .await;
    h.engine.tick().await;
    let cards = h.rt.starts_on(&tid("p"));
    assert!(
        cards.last().is_some_and(|c| c.contains("late")),
        "{cards:?}"
    );
    finish(&h.engine, &tid("p"), TurnOutcome::completed(None)).await;

    // While a wait is registered the tick holds the card back for it.
    let (id, child) = delegate_from(&h, "p", "held").await;
    let registration = h.engine.register_waiter(&id).unwrap();
    finish(
        &h.engine,
        &child,
        TurnOutcome::completed(Some("held".into())),
    )
    .await;
    let before = h.rt.starts_on(&tid("p")).len();
    h.engine.tick().await;
    assert_eq!(
        h.rt.starts_on(&tid("p")).len(),
        before,
        "held for the waiter"
    );
    drop(registration);
    h.engine.tick().await;
    let cards = h.rt.starts_on(&tid("p"));
    assert!(
        cards.last().is_some_and(|c| c.contains("held")),
        "{cards:?}"
    );
    finish(&h.engine, &tid("p"), TurnOutcome::completed(None)).await;

    // The tool call itself dropped mid-wait: the card still comes.
    let (id, child) = delegate_from(&h, "p", "dropped").await;
    let wait = h.engine.maybe_wait(record(id.clone()).await, true, 30.0);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), wait)
            .await
            .is_err(),
        "the call is cut off while waiting"
    );
    assert!(!h.engine.has_waiter(&id), "a dropped wait unregisters");
    finish(
        &h.engine,
        &child,
        TurnOutcome::completed(Some("orphan".into())),
    )
    .await;
    h.engine.tick().await;
    let cards = h.rt.starts_on(&tid("p"));
    assert!(
        cards.last().is_some_and(|c| c.contains("orphan")),
        "{cards:?}"
    );
}

/// A reply that cannot be built leaves the result due: the read is only
/// acknowledged once the answer carrying it exists.
#[tokio::test]
async fn a_failed_answer_leaves_the_result_due() {
    let h = harness().await;
    let (id, child) = delegate_from(&h, "p", "done soon").await;
    finish(
        &h.engine,
        &child,
        TurnOutcome::completed(Some("kept".into())),
    )
    .await;
    // A worktree row that cannot be read makes the view fail.
    h.engine
        .store()
        .exec(
            "INSERT INTO orch_worktrees (thread_id, path, branch, base_commit, repo_root, \
             source_dir, state, created_at, updated_at) VALUES (?1, '/x', '', '', '/x', '/x', 'bogus', 0, 0)",
            vec![child.as_str().into()],
        )
        .await
        .unwrap();
    let record = h.engine.store().task(&id).await.unwrap().unwrap();
    assert!(h.engine.maybe_wait(record, true, 1.0).await.is_err());
    assert_eq!(
        delivery_of(&h, &id).await,
        Delivery::Pending,
        "a failed wait"
    );
    let status = h
        .engine
        .call_tool(
            "t3_task",
            &ctx("p"),
            &json!({"action": "status", "task_id": id.as_str()}),
        )
        .await;
    assert_eq!(status["ok"], false, "{status}");
    assert_eq!(
        delivery_of(&h, &id).await,
        Delivery::Pending,
        "a failed status read"
    );
}

/// A cancel that is not confirmed yet says so instead of reading as done.
#[tokio::test]
async fn a_pending_cancel_says_the_child_may_still_be_working() {
    let h = harness().await;
    let (id, child) = delegate_from(&h, "p", "edit files").await;
    h.engine
        .store()
        .set_turn_running(&child, Some("cr"), now_ms())
        .await
        .unwrap();
    let cancelled = h
        .engine
        .call_tool(
            "t3_task",
            &ctx("p"),
            &json!({"action": "cancel", "task_id": id.as_str()}),
        )
        .await;
    if cancelled["status"] == "cancelled" {
        assert!(cancelled.get("next").is_none(), "{cancelled}");
        return;
    }
    assert_eq!(cancelled["cancelRequested"], true, "{cancelled}");
    let next = cancelled["next"].as_str().unwrap_or_default();
    assert!(
        next.contains("not confirmed") && next.contains("still be working"),
        "a pending cancel is not a stop: {cancelled}"
    );
}

pub(crate) async fn delegate_from(h: &Harness, parent: &str, task: &str) -> (TaskId, ThreadId) {
    let task = h
        .engine
        .delegate(
            &ctx(parent),
            serde_json::from_value(json!({"task": task})).unwrap(),
        )
        .await
        .unwrap();
    (
        TaskId::new(task["taskId"].as_str().unwrap()).unwrap(),
        tid(task["childThreadId"].as_str().unwrap()),
    )
}

pub(crate) async fn delivery_of(h: &Harness, id: &TaskId) -> Delivery {
    h.engine.store().task(id).await.unwrap().unwrap().delivery
}

/// Make `thread` a peer link's hidden parent, as the receiving side does.
async fn make_link_parent(h: &Harness, device: &str) -> ThreadId {
    let link = crate::peer::link_thread_id(device).unwrap();
    let origin = crate::peer::LinkOrigin {
        device_id: device.into(),
        label: "laptop".into(),
        access: ironclaw_product_contracts::environment_access::PeerLinkAccess::Full,
        caller_key: None,
    };
    h.engine
        .store()
        .put_link_origin(&link, &origin)
        .await
        .unwrap();
    link
}

/// A parent the runtime cannot start a turn on (its thread is gone) must not
/// hold back other parents' results: before, its failure ended the whole
/// delivery pass on every tick, so no later result ever reached its parent.
/// The dead parent is retried on a back-off, not every tick, and gets its
/// result once a turn proves it live again.
#[tokio::test]
async fn a_parent_that_cannot_take_a_turn_never_blocks_another_parents_results() {
    let h = harness().await;
    let (_, dead_child) = delegate_from(&h, "dead", "work for dead").await;
    let (_, live_child) = delegate_from(&h, "live", "work for live").await;
    h.rt.unknown.lock().unwrap().push(tid("dead"));
    // The dead parent's result finished first, so it is first in line.
    finish(
        &h.engine,
        &dead_child,
        TurnOutcome::completed(Some("lost".into())),
    )
    .await;
    finish(
        &h.engine,
        &live_child,
        TurnOutcome::completed(Some("found".into())),
    )
    .await;
    h.engine.tick().await;
    h.engine.tick().await;
    let cards = h.rt.starts_on(&tid("live"));
    assert!(
        cards.iter().any(|c| c.contains("found")),
        "the live parent gets its result: {cards:?}"
    );
    assert_eq!(
        *h.rt.refused.lock().unwrap(),
        1,
        "backed off, not retried every tick"
    );
    let pending = h.engine.store().pending_deliveries().await.unwrap();
    assert_eq!(pending.len(), 1, "the dead parent's result is kept");
    assert_eq!(pending[0].parent_thread, tid("dead"));

    // The thread comes back and the person starts a turn there: the result
    // follows once that turn ends, without waiting out the back-off.
    h.rt.unknown.lock().unwrap().clear();
    assert!(
        h.engine
            .deliver(
                &tid("dead"),
                "hello again".into(),
                TurnOrigin::QueueDrain,
                false
            )
            .await
            .unwrap()
    );
    finish(&h.engine, &tid("dead"), TurnOutcome::completed(None)).await;
    h.engine.tick().await;
    assert!(
        h.rt.starts_on(&tid("dead"))
            .iter()
            .any(|c| c.contains("lost"))
    );
}

/// The same isolation for queued messages: a thread whose queued message
/// cannot start never holds back another thread's queue.
#[tokio::test]
async fn a_queue_that_cannot_start_never_blocks_another_queue() {
    let h = harness().await;
    for t in ["dead", "live"] {
        h.engine
            .ensure_thread(&tid(t), &scope(), None)
            .await
            .unwrap();
        h.engine
            .queue_add(&tid(t), &format!("hi {t}"), Author::User)
            .await
            .unwrap();
    }
    h.rt.unknown.lock().unwrap().push(tid("dead"));
    h.engine.tick().await;
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&tid("live")), vec!["hi live".to_string()]);
    assert_eq!(
        *h.rt.refused.lock().unwrap(),
        1,
        "backed off, not retried every tick"
    );
    let queue = h.engine.store().queue(&tid("dead"), false).await.unwrap();
    assert_eq!(queue.len(), 1, "the message waits, it is not lost");
    assert_eq!(queue[0].status, QueueStatus::Pending);
}

/// A late reply from a child: a peer link's task stays skipped (its hidden
/// parent takes no turns, the link reads the result), while an ordinary
/// task whose result was skipped (its first turn failed to start) still
/// brings the new reply to its parent.
#[tokio::test]
async fn a_late_reply_reaches_ordinary_parents_but_never_a_link_parent() {
    let h = harness().await;
    let link = make_link_parent(&h, "0000").await;
    let (link_task, link_child) = delegate_from(&h, link.as_str(), "link work").await;
    let (own_task, own_child) = delegate_from(&h, "p", "review it").await;
    for (id, child) in [(&link_task, &link_child), (&own_task, &own_child)] {
        assert!(
            h.engine
                .store()
                .set_delivery(id, Delivery::None, Delivery::Skipped, now_ms())
                .await
                .unwrap()
        );
        finish(
            &h.engine,
            child,
            TurnOutcome::completed(Some("first".into())),
        )
        .await;
        finish(
            &h.engine,
            child,
            TurnOutcome::completed(Some("late".into())),
        )
        .await;
    }
    assert_eq!(delivery_of(&h, &link_task).await, Delivery::Skipped);
    assert_eq!(delivery_of(&h, &own_task).await, Delivery::Pending);
    h.engine.tick().await;
    assert!(h.rt.starts_on(&link).is_empty());
    assert!(h.rt.starts_on(&tid("p")).iter().any(|c| c.contains("late")));
}

/// A link's result an older build re-armed as a turn on the hidden link
/// parent is put back to skipped when the engine boots; a thread that only
/// looks like a link parent keeps its result.
#[tokio::test]
async fn boot_skips_results_pending_on_a_hidden_link_parent() {
    let h = harness().await;
    let link = make_link_parent(&h, "0000").await;
    let (link_task, link_child) = delegate_from(&h, link.as_str(), "link work").await;
    let (lookalike_task, lookalike_child) =
        delegate_from(&h, "peer-link-lookalike", "ordinary work").await;
    for child in [&link_child, &lookalike_child] {
        finish(
            &h.engine,
            child,
            TurnOutcome::completed(Some("done".into())),
        )
        .await;
    }
    assert_eq!(delivery_of(&h, &link_task).await, Delivery::Pending);
    h.engine.tick().await;
    assert_eq!(delivery_of(&h, &link_task).await, Delivery::Skipped);
    assert!(h.rt.starts_on(&link).is_empty());
    assert_eq!(delivery_of(&h, &lookalike_task).await, Delivery::Delivered);
}

/// A CLI update holds the runtimes its program serves: turns already
/// running count (the update waits for them), no new turn starts on them
/// (the message waits in the queue), and other runtimes are not touched.
/// Dropping the hold lets the queue drain at the next tick.
#[tokio::test]
async fn a_held_runtime_keeps_new_turns_queued_and_counts_running_ones() {
    let h = harness().await;
    let a = tid("a");
    let b = tid("b");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    h.engine.ensure_thread(&b, &scope(), None).await.unwrap();
    let runtime = h
        .engine
        .store()
        .thread(&a)
        .await
        .unwrap()
        .unwrap()
        .runtime_id;
    let other = RuntimeId::new("other-cli").unwrap();
    h.engine
        .store()
        .set_turn_running(&b, Some("r0"), now_ms())
        .await
        .unwrap();
    assert_eq!(
        h.engine
            .running_threads_on(std::slice::from_ref(&runtime))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        h.engine
            .running_threads_on(std::slice::from_ref(&other))
            .await
            .unwrap(),
        0,
        "only the named runtimes count"
    );

    let hold = h.engine.hold_runtimes(vec![runtime.clone()]).await;
    // Nothing else starts the program either: a thread action is busy.
    let record = h.engine.store().thread(&a).await.unwrap().unwrap();
    assert_eq!(
        h.engine
            .thread_action(
                &record,
                ironclaw_product_contracts::orchestration::ThreadAction::Compact
            )
            .await
            .unwrap(),
        ironclaw_product_contracts::orchestration::ThreadActionOutcome::Busy
    );
    h.engine
        .queue_add(&a, "after the update", Author::User)
        .await
        .unwrap();
    h.engine.tick().await;
    assert!(
        h.rt.starts_on(&a).is_empty(),
        "no turn starts on a held runtime"
    );
    // A second hold on the same runtime keeps it held when the first goes.
    let again = h.engine.hold_runtimes(vec![runtime.clone()]).await;
    drop(hold);
    h.engine.tick().await;
    assert!(h.rt.starts_on(&a).is_empty(), "still held by the second");
    // A hold on another runtime does not hold this one.
    let elsewhere = h.engine.hold_runtimes(vec![other]).await;
    drop(again);
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&a), vec!["after the update".to_string()]);
    drop(elsewhere);
}

/// A subagent its delegator gave up on leaves the inbox by itself: one the
/// delegator cancelled, and a failed one the delegator launched again under
/// the same title. A failure nobody retried stays for the person.
#[tokio::test]
async fn cancelled_and_retried_subagents_settle_by_themselves() {
    let h = harness().await;
    let owner = crate::profiles::ProfileOwner::from(&scope());
    let launch = |title: &'static str| {
        let h = &h;
        async move {
            let task = h
                .engine
                .delegate(
                    &ctx("p"),
                    serde_json::from_value(json!({"task": "build it", "title": title})).unwrap(),
                )
                .await
                .unwrap();
            (
                TaskId::new(task["taskId"].as_str().unwrap()).unwrap(),
                tid(task["childThreadId"].as_str().unwrap()),
            )
        }
    };
    let settled = |thread: ThreadId| {
        let (h, owner) = (&h, &owner);
        async move {
            h.engine
                .store()
                .inbox_records(owner)
                .await
                .unwrap()
                .get(thread.as_str())
                .is_some_and(|r| r.settled_at.is_some())
        }
    };

    // The delegator swaps a worker for another model: the first is cancelled.
    let (swapped_task, swapped) = launch("Worker A").await;
    h.engine
        .cancel_task(&ctx("p"), &swapped_task, "replacing it")
        .await
        .unwrap();
    finish(
        &h.engine,
        &swapped,
        TurnOutcome::ended(TurnEndStatus::Cancelled, None),
    )
    .await;
    assert_eq!(
        task_status(&h.engine, swapped_task.as_str()).await,
        TaskStatus::Cancelled
    );
    assert!(
        settled(swapped.clone()).await,
        "a subagent its delegator cancelled is auto-settled"
    );

    // Two workers fail at once (a signed-out account).
    let (_, failed_b) = launch("Worker B").await;
    let (_, failed_c) = launch("Worker C").await;
    for child in [&failed_b, &failed_c] {
        finish(
            &h.engine,
            child,
            TurnOutcome::ended(TurnEndStatus::Failed, Some("not signed in".into())),
        )
        .await;
    }
    assert!(
        !settled(failed_b.clone()).await,
        "a failure stays in the inbox until something replaces it"
    );
    // Only Worker B is launched again.
    let (_, retry_b) = launch("Worker B").await;
    assert!(
        settled(failed_b).await,
        "the failed attempt settles when its retry starts"
    );
    assert!(!settled(failed_c).await, "nobody retried Worker C");
    assert!(!settled(retry_b).await, "the retry itself is open");
}
