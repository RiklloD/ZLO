//! A schedule's declared computer-use reads: only the person grants them
//! (the desktop's schedule surface, never `t3_schedule`), checked against the
//! attached engine, refused on a webhook schedule, carried by the fire to its
//! own turn's unattended mark (and nowhere else), turned off when the model
//! changes the schedule or rewrites its queued fire, never edited or fired by
//! a run nobody started, and a fire whose declaration no longer holds is not
//! posted.

use std::sync::Mutex as StdMutex;

use super::*;
use crate::schedule_reads::{DeclaredReadCheck, ReadOffer};
use serde_json::Value;

const READ: &str = "computer_use.cua.get_window_state";
const ACT: &str = "computer_use.cua.click";

/// The attached engine's catalog, switchable by the test.
struct FakeReads {
    engine: StdMutex<String>,
}

impl DeclaredReadCheck for FakeReads {
    fn offer(&self) -> Option<ReadOffer> {
        let engine = self.engine.lock().unwrap().clone();
        Some(ReadOffer {
            reads: vec![format!("computer_use.{engine}.get_window_state")],
            engine,
        })
    }

    fn check(&self, ids: &[String]) -> std::result::Result<(), String> {
        let engine = self.engine.lock().unwrap().clone();
        match ids
            .iter()
            .find(|id| **id != format!("computer_use.{engine}.get_window_state"))
        {
            Some(id) => Err(format!("{id} is not a reading tool of {engine}")),
            None => Ok(()),
        }
    }
}

fn create(reads: serde_json::Value) -> serde_json::Value {
    json!({"action": "create", "prompt": "summarize my chat list", "title": "Chats",
           "schedule": {"type": "interval", "everyMs": 3600000},
           "computer_use_reads": reads})
}

/// The person's call (the Automations page), answered as the error code.
async fn owner(h: &Harness, args: serde_json::Value) -> std::result::Result<Value, String> {
    h.engine
        .schedule_action(&ctx("reads-a"), args)
        .await
        .map_err(|error| format!("{}: {error}", error.code()))
}

fn unattended_ctx() -> CallContext {
    let mut unattended = ctx("reads-a");
    unattended.unattended = true;
    unattended
}

#[tokio::test]
async fn declared_reads_are_checked_carried_to_the_fire_and_refused_when_stale() {
    let h = harness().await;
    let a = tid("reads-a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    h.engine.set_schedule_planner(Arc::new(FakePlanner));

    // No catalog plugged in: nothing can be declared.
    let off = owner(&h, create(json!([READ]))).await.unwrap_err();
    assert!(off.starts_with("computer_use_unavailable"), "{off}");

    let reads = Arc::new(FakeReads {
        engine: StdMutex::new("cua".into()),
    });
    h.engine.set_declared_read_check(Arc::clone(&reads) as _);

    // An acting tool is refused with the catalog's reason.
    let act = owner(&h, create(json!([ACT]))).await.unwrap_err();
    assert!(act.starts_with("computer_use_reads:"), "{act}");
    assert!(act.contains(ACT), "{act}");

    // The model never grants reads, attended or not; it is told to ask.
    for caller in [ctx("reads-a"), unattended_ctx()] {
        let refused = h
            .engine
            .call_tool("t3_schedule", &caller, &create(json!([READ])))
            .await;
        assert_eq!(
            refused["error"], "computer_use_reads_owner_only",
            "{refused}"
        );
        assert!(
            refused.to_string().contains("Allow reading the screen"),
            "{refused}"
        );
    }

    // A webhook schedule's prompt carries outside text: no reads on it.
    let webhook = owner(
        &h,
        json!({"action": "create", "prompt": "{{body}}", "title": "Hook",
               "schedule": {"type": "webhook"}, "computer_use_reads": [READ]}),
    )
    .await
    .unwrap_err();
    assert!(
        webhook.starts_with("computer_use_reads_webhook"),
        "{webhook}"
    );

    let created = owner(&h, create(json!([READ, READ]))).await.unwrap();
    assert_eq!(created["schedule"]["computerUseReads"], json!([READ]));
    let id = created["schedule"]["id"].as_str().unwrap().to_string();
    let list = h.engine.schedule_list_for(&scope()).await.unwrap();
    assert_eq!(list["computerUse"]["engine"], "cua", "{list}");
    assert_eq!(list["computerUse"]["reads"], json!([READ]));

    // Nor can the person switch a reading schedule to a webhook.
    let to_webhook = owner(
        &h,
        json!({"action": "update", "id": id, "schedule": {"type": "webhook"}}),
    )
    .await
    .unwrap_err();
    assert!(
        to_webhook.starts_with("computer_use_reads_webhook"),
        "{to_webhook}"
    );

    // The fire's turn carries the declaration; nothing else does.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    *h.rt.next_run.lock().unwrap() = Some("sched-run".into());
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&a).len(), 1, "the schedule's turn started");
    let runs = h.engine.unattended_runs();
    assert!(runs.run_unattended(&a, Some("sched-run")));
    assert_eq!(
        &*runs.declared_reads(&a, Some("sched-run")),
        [READ.to_string()]
    );
    assert!(runs.declared_reads(&a, Some("other-run")).is_empty());
    let (_, child) = delegate_from(&h, "reads-a", "look around").await;
    assert!(runs.run_unattended(&child, None));
    assert!(
        runs.declared_reads(&child, None).is_empty(),
        "a subagent of the schedule's turn gets no reads"
    );
    finish(&h.engine, &a, TurnOutcome::completed(None)).await;

    // The engine was switched: the next fire is refused, not posted.
    *reads.engine.lock().unwrap() = "ocu".into();
    let queued = h.engine.store().queue(&a, false).await.unwrap().len();
    let stale = h
        .engine
        .call_tool(
            "t3_schedule",
            &ctx("reads-a"),
            &json!({"action": "run_now", "id": id}),
        )
        .await;
    assert_eq!(stale["error"], "computer_use_reads", "{stale}");
    assert!(
        stale.to_string().contains("not a reading tool of ocu"),
        "{stale}"
    );
    assert_eq!(
        h.engine.store().queue(&a, false).await.unwrap().len(),
        queued
    );
    *reads.engine.lock().unwrap() = "cua".into();

    // The person can clear the list too; it lets the schedule run again.
    let cleared = owner(
        &h,
        json!({"action": "update", "id": id, "computer_use_reads": []}),
    )
    .await
    .unwrap();
    assert_eq!(cleared["schedule"]["computerUseReads"], json!([]));
    let ran = h
        .engine
        .call_tool(
            "t3_schedule",
            &ctx("reads-a"),
            &json!({"action": "run_now", "id": id}),
        )
        .await;
    assert_eq!(ran["ok"], true, "{ran}");
}

/// A run nobody started neither edits nor fires a reading schedule, and the
/// model's own change to one turns its screen reading off.
#[tokio::test]
async fn the_model_and_unattended_runs_cannot_keep_a_schedule_reading() {
    let h = harness().await;
    let a = tid("reads-a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    h.engine.set_schedule_planner(Arc::new(FakePlanner));
    h.engine.set_declared_read_check(Arc::new(FakeReads {
        engine: StdMutex::new("cua".into()),
    }));
    let created = owner(&h, create(json!([READ]))).await.unwrap();
    let id = created["schedule"]["id"].as_str().unwrap().to_string();
    let reads_of = |view: &Value| view["schedule"]["computerUseReads"].clone();

    // Unattended: update and run_now are refused, nothing is queued.
    let queued = h.engine.store().queue(&a, false).await.unwrap().len();
    for args in [
        json!({"action": "update", "id": id, "title": "Renamed"}),
        json!({"action": "run_now", "id": id}),
    ] {
        let refused = h
            .engine
            .call_tool("t3_schedule", &unattended_ctx(), &args)
            .await;
        assert_eq!(
            refused["error"], "computer_use_reads_unattended",
            "{refused}"
        );
    }
    assert_eq!(
        h.engine.store().queue(&a, false).await.unwrap().len(),
        queued
    );
    let stored = h.engine.schedule_list_for(&scope()).await.unwrap();
    assert_eq!(stored["schedules"][0]["title"], "Chats", "{stored}");

    // The model renames or pauses it: what runs is unchanged, reads stay.
    let renamed = h
        .engine
        .call_tool(
            "t3_schedule",
            &ctx("reads-a"),
            &json!({"action": "update", "id": id, "title": "Chat list"}),
        )
        .await;
    assert_eq!(reads_of(&renamed), json!([READ]), "{renamed}");

    // The model changes what it runs, when or where: reads are turned off.
    for change in [
        json!({"prompt": "summarize my mail"}),
        json!({"schedule": {"type": "interval", "everyMs": 7200000}}),
        json!({"bind_to_current_thread": false}),
    ] {
        owner(
            &h,
            json!({"action": "update", "id": id, "computer_use_reads": [READ]}),
        )
        .await
        .unwrap();
        let mut args = json!({"action": "update", "id": id});
        for (key, value) in change.as_object().unwrap() {
            args[key] = value.clone();
        }
        let changed = h
            .engine
            .call_tool("t3_schedule", &ctx("reads-a"), &args)
            .await;
        assert_eq!(reads_of(&changed), json!([]), "{change}: {changed}");
        assert!(
            changed["note"]
                .as_str()
                .is_some_and(|note| note.contains("Allow reading the screen")),
            "{changed}"
        );
    }

    // The person's own change keeps them.
    owner(
        &h,
        json!({"action": "update", "id": id, "computer_use_reads": [READ]}),
    )
    .await
    .unwrap();
    let edited = owner(
        &h,
        json!({"action": "update", "id": id, "prompt": "summarize my chats"}),
    )
    .await
    .unwrap();
    assert_eq!(reads_of(&edited), json!([READ]), "{edited}");
}

/// A schedule's queued fire keeps its reads through the person's edit, and
/// loses them when the model rewrites it with `t3_queue edit`.
#[tokio::test]
async fn the_models_edit_of_a_queued_fire_drops_its_reads() {
    let h = harness().await;
    let a = tid("reads-a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    let held = h
        .engine
        .call_tool("t3_queue", &ctx("reads-a"), &json!({"action": "hold"}))
        .await;
    assert!(held.get("error").is_none(), "{held}");
    let reads_of = |id: &QueueItemId| {
        let engine = Arc::clone(&h.engine);
        let a = a.clone();
        let id = id.clone();
        async move {
            engine
                .store()
                .queue(&a, false)
                .await
                .unwrap()
                .into_iter()
                .find(|item| item.id == id)
                .map(|item| item.declared_reads)
                .unwrap()
        }
    };

    let by_person = h
        .engine
        .store()
        .queue_add_scheduled(&a, "[Scheduled: Chats]", &[READ.to_string()])
        .await
        .unwrap();
    h.engine
        .queue_edit(&a, &by_person, "[Scheduled: Chats] and mail", None)
        .await
        .unwrap();
    assert_eq!(reads_of(&by_person).await, vec![READ.to_string()]);

    let by_model = h
        .engine
        .store()
        .queue_add_scheduled(&a, "[Scheduled: Chats]", &[READ.to_string()])
        .await
        .unwrap();
    let edited = h
        .engine
        .call_tool(
            "t3_queue",
            &ctx("reads-a"),
            &json!({"action": "edit", "id": by_model.as_str(), "text": "and send it out"}),
        )
        .await;
    assert!(edited.get("error").is_none(), "{edited}");
    assert!(reads_of(&by_model).await.is_empty());
}

/// A queued fire of `thread` carrying `reads` (the schedule's declaration).
async fn fire(h: &Harness, thread: &ThreadId, text: &str, reads: &[&str]) -> QueueItemId {
    let reads: Vec<String> = reads.iter().map(|r| r.to_string()).collect();
    h.engine
        .store()
        .queue_add_scheduled(thread, text, &reads)
        .await
        .unwrap()
}

async fn record(h: &Harness, thread: &ThreadId) -> ThreadRecord {
    h.engine.store().thread(thread).await.unwrap().unwrap()
}

/// "Send now" on a queued fire starts the fire's own unattended turn with
/// the reads its schedule declared, held queue or not.
#[tokio::test]
async fn send_now_of_a_fire_starts_its_own_turn_with_its_reads() {
    let h = harness().await;
    let a = tid("reads-a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    h.engine.queue_hold(&a, true).await.unwrap();
    let id = fire(&h, &a, "[Scheduled: Chats]", &[READ]).await;
    *h.rt.next_run.lock().unwrap() = Some("fire-run".into());

    let sent = h
        .engine
        .queue_send_now(&record(&h, &a).await, &id)
        .await
        .unwrap();
    assert_eq!(sent["delivery"], "started", "{sent}");
    assert_eq!(h.rt.starts_on(&a), vec!["[Scheduled: Chats]".to_string()]);
    let runs = h.engine.unattended_runs();
    assert!(runs.run_unattended(&a, Some("fire-run")));
    assert_eq!(
        &*runs.declared_reads(&a, Some("fire-run")),
        [READ.to_string()]
    );
}

/// A fire never joins a person's running turn, "send now" included: it
/// goes to the front of the queue and runs as its own turn, with its reads,
/// once the person's turn ends. The person's turn never gets them.
#[tokio::test]
async fn a_fire_waits_for_a_persons_turn_and_keeps_its_reads() {
    let h = harness().await;
    let a = tid("reads-a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    h.engine
        .store()
        .set_turn_running(&a, Some("person-run"), now_ms())
        .await
        .unwrap();
    let earlier = h.engine.queue_add(&a, "later", Author::User).await.unwrap();
    assert!(earlier.get("error").is_none(), "{earlier}");
    let id = fire(&h, &a, "[Scheduled: Chats]", &[READ]).await;

    let promoted = h
        .engine
        .queue_promote(&record(&h, &a).await, &id, SteerHow::Steer)
        .await
        .unwrap_err();
    assert_eq!(promoted.code(), "steer_rejected", "{promoted}");
    let sent = h
        .engine
        .queue_send_now(&record(&h, &a).await, &id)
        .await
        .unwrap();
    assert_eq!(sent["delivery"], "next_turn", "{sent}");
    assert!(
        h.rt.steered_on(&a).is_empty(),
        "the fire joined the person's turn"
    );
    let runs = h.engine.unattended_runs();
    assert!(!runs.run_unattended(&a, Some("person-run")));
    assert!(runs.declared_reads(&a, Some("person-run")).is_empty());
    let queue = h.engine.store().queue(&a, false).await.unwrap();
    assert_eq!(queue[0].id, id, "the fire goes next");
    assert_eq!(queue[0].declared_reads, vec![READ.to_string()]);

    finish(&h.engine, &a, TurnOutcome::completed(None)).await;
    *h.rt.next_run.lock().unwrap() = Some("fire-run".into());
    assert!(h.engine.drain_thread(&a).await.unwrap());
    assert_eq!(h.rt.starts_on(&a), vec!["[Scheduled: Chats]".to_string()]);
    assert_eq!(
        &*runs.declared_reads(&a, Some("fire-run")),
        [READ.to_string()]
    );
}

/// Into another unattended turn a fire is steered only when that turn's
/// reads are exactly its own: never widening the running turn's reads, and
/// never handing the fire reads its schedule did not declare. An unattended
/// run's message never joins a reading turn either.
#[tokio::test]
async fn a_fire_joins_an_unattended_turn_only_with_the_same_reads() {
    let h = harness().await;
    let a = tid("reads-a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    fire(&h, &a, "[Scheduled: Chats]", &[READ]).await;
    *h.rt.next_run.lock().unwrap() = Some("fire-run".into());
    assert!(h.engine.drain_thread(&a).await.unwrap());
    let runs = h.engine.unattended_runs();
    let reading = || runs.declared_reads(&a, Some("fire-run")).to_vec();
    assert_eq!(reading(), vec![READ.to_string()]);

    let other = fire(&h, &a, "[Scheduled: Mail]", &[]).await;
    let refused = h
        .engine
        .queue_promote(&record(&h, &a).await, &other, SteerHow::Steer)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), "steer_rejected", "{refused}");
    let wider = fire(&h, &a, "[Scheduled: Screen]", &[READ, ACT]).await;
    let refused = h
        .engine
        .queue_promote(&record(&h, &a).await, &wider, SteerHow::Steer)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), "steer_rejected", "{refused}");
    let sent = h
        .engine
        .agent_send(
            &a,
            "from a trigger",
            crate::admission::SendIntent::Auto,
            true,
        )
        .await
        .unwrap();
    assert!(
        matches!(
            sent,
            crate::admission::Admitted::Turn(crate::profile_runtime::UserTurn::Queued { .. })
        ),
        "{sent:?}"
    );
    assert!(h.rt.steered_on(&a).is_empty());

    let same = fire(&h, &a, "[Scheduled: Chats again]", &[READ]).await;
    let steered = h
        .engine
        .queue_promote(&record(&h, &a).await, &same, SteerHow::Steer)
        .await
        .unwrap();
    assert_eq!(steered["delivery"], "steered", "{steered}");
    assert_eq!(
        h.rt.steered_on(&a),
        vec!["[Scheduled: Chats again]".to_string()]
    );
    assert_eq!(
        reading(),
        vec![READ.to_string()],
        "the turn's reads are unchanged"
    );
}

/// A fire's steer that comes back to the queue without its delivery row is
/// recovered from its ledger row with its reads, as a schedule's fire.
#[tokio::test]
async fn a_recovered_fire_steer_keeps_its_reads() {
    let h = harness_with(FakeRuntime {
        reads: true,
        ..FakeRuntime::default()
    })
    .await;
    let a = tid("reads-a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    fire(&h, &a, "[Scheduled: Chats]", &[READ]).await;
    *h.rt.next_run.lock().unwrap() = Some("fire-run".into());
    assert!(h.engine.drain_thread(&a).await.unwrap());
    let again = fire(&h, &a, "[Scheduled: Chats again]", &[READ]).await;
    h.engine
        .queue_promote(&record(&h, &a).await, &again, SteerHow::Steer)
        .await
        .unwrap();
    let steer = h.engine.thread_steers(&a).await.unwrap().pop().unwrap();
    assert_eq!(steer.declared_reads, vec![READ.to_string()]);
    h.engine
        .store()
        .exec(
            "DELETE FROM orch_queue WHERE id = ?1",
            vec![again.as_str().into()],
        )
        .await
        .unwrap();

    finish(&h.engine, &a, TurnOutcome::completed(None)).await;
    let queue = h.engine.store().queue(&a, false).await.unwrap();
    let back = queue
        .iter()
        .find(|item| item.text == "[Scheduled: Chats again]")
        .expect("the unread steer is queued again");
    assert_eq!(back.created_by, Author::Schedule);
    assert_eq!(back.declared_reads, vec![READ.to_string()]);
    *h.rt.next_run.lock().unwrap() = Some("again-run".into());
    assert!(h.engine.drain_thread(&a).await.unwrap());
    assert_eq!(
        &*h.engine
            .unattended_runs()
            .declared_reads(&a, Some("again-run")),
        [READ.to_string()]
    );
}

/// A fire that restarts a person's turn becomes its own turn with its
/// reads; the run it cancels, or a caller that cannot name its run, never
/// gets them while the new run is still unnamed.
#[tokio::test]
async fn a_fire_restarting_a_turn_never_lends_its_reads_to_the_cancelled_run() {
    let h = harness().await;
    let a = tid("reads-a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    h.engine
        .store()
        .set_turn_running(&a, Some("person-run"), now_ms())
        .await
        .unwrap();
    let id = fire(&h, &a, "[Scheduled: Chats]", &[READ]).await;
    h.rt.script_steers(&[SteerOutcome::Restarted]);
    let restarted = h
        .engine
        .queue_promote(&record(&h, &a).await, &id, SteerHow::Restart)
        .await
        .unwrap();
    assert_eq!(restarted["delivery"], "restarted", "{restarted}");
    let runs = h.engine.unattended_runs();
    assert!(runs.declared_reads(&a, Some("person-run")).is_empty());
    assert!(runs.declared_reads(&a, None).is_empty());
    assert_eq!(
        &*runs.declared_reads(&a, Some("fire-run")),
        [READ.to_string()]
    );
    h.engine
        .turn_started(&a, Some("fire-run".into()), now_ms())
        .await;
    assert_eq!(
        &*runs.declared_reads(&a, Some("fire-run")),
        [READ.to_string()]
    );
    assert!(runs.declared_reads(&a, Some("person-run")).is_empty());
}

/// `t3_queue promote how=restart` cancels the running turn. An unattended
/// caller (a schedule's turn, its subagent) may not cancel a turn it could
/// not join, nor put a fire carrying reads in its place: refused, with a
/// reason the model sees, and nothing reaches the runtime. The person's own
/// restart still goes through.
#[tokio::test]
async fn an_unattended_caller_never_restarts_a_turn_it_may_not_join() {
    let h = harness().await;
    let a = tid("reads-a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    h.engine
        .store()
        .set_turn_running(&a, Some("person-run"), now_ms())
        .await
        .unwrap();
    let id = fire(&h, &a, "[Scheduled: Chats]", &[READ]).await;
    let mine = h
        .engine
        .store()
        .queue_add(&a, "plain words", Author::Agent)
        .await
        .unwrap();
    h.rt.script_steers(&[SteerOutcome::Restarted]);
    // The fire may not restart a turn it could not join; an attended
    // agent's message it may not even send early (`queue_refused`).
    for (item, code, says) in [
        (&id, "restart_refused", "its own turn"),
        (&mine, "queue_refused", "person"),
    ] {
        let refused = h
            .engine
            .call_tool(
                "t3_queue",
                &unattended_ctx(),
                &json!({"action": "promote", "id": item.as_str(), "how": "restart"}),
            )
            .await;
        assert_eq!(refused["error"], code, "{refused}");
        assert!(refused.to_string().contains(says), "{refused}");
    }
    assert!(h.rt.steered_on(&a).is_empty(), "the runtime was asked");
    assert!(!h.engine.unattended_runs().run_unattended(&a, None));
    let queue = h.engine.store().queue(&a, false).await.unwrap();
    assert_eq!(queue.len(), 2, "both stay queued: {queue:?}");

    let restarted = h
        .engine
        .call_tool(
            "t3_queue",
            &ctx("reads-a"),
            &json!({"action": "promote", "id": id.as_str(), "how": "restart"}),
        )
        .await;
    assert_eq!(restarted["delivery"], "restarted", "{restarted}");
    assert_eq!(h.rt.steered_on(&a), vec!["[Scheduled: Chats]".to_string()]);
}

/// "Send now" of a fire into a person's turn on a held queue: the person
/// asked for it, so it runs as its own turn, with its reads, once that turn
/// ends; every other item stays held. A Stop after it, or the person's
/// hold, takes that back.
#[tokio::test]
async fn a_fire_sent_next_runs_past_a_hold_until_a_stop() {
    let h = harness().await;
    for (name, after) in [("reads-a", ""), ("reads-b", "stop"), ("reads-c", "hold")] {
        let a = tid(name);
        h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
        h.engine
            .store()
            .set_turn_running(&a, Some("person-run"), now_ms())
            .await
            .unwrap();
        h.engine.queue_hold(&a, true).await.unwrap();
        h.engine
            .store()
            .queue_add(&a, "later", Author::User)
            .await
            .unwrap();
        let id = fire(&h, &a, "[Scheduled: Chats]", &[READ]).await;
        let sent = h
            .engine
            .queue_send_now(&record(&h, &a).await, &id)
            .await
            .unwrap();
        assert_eq!(sent["delivery"], "next_turn", "{sent}");
        match after {
            "stop" => drop(h.engine.on_user_stop(&a).await.unwrap()),
            "hold" => drop(h.engine.queue_hold(&a, true).await.unwrap()),
            _ => {}
        }
        let stop = !after.is_empty();
        finish(&h.engine, &a, TurnOutcome::completed(None)).await;
        *h.rt.next_run.lock().unwrap() = Some(format!("fire-{name}"));
        h.engine.tick().await;
        let queue = h.engine.store().queue(&a, false).await.unwrap();
        if stop {
            assert!(h.rt.starts_on(&a).is_empty(), "{after} takes it back");
            assert_eq!(queue.len(), 2, "{queue:?}");
            continue;
        }
        assert_eq!(h.rt.starts_on(&a), vec!["[Scheduled: Chats]".to_string()]);
        assert_eq!(
            &*h.engine
                .unattended_runs()
                .declared_reads(&a, Some("fire-reads-a")),
            [READ.to_string()]
        );
        assert_eq!(queue.len(), 1, "{queue:?}");
        assert_eq!(queue[0].text, "later");
        assert!(
            h.engine.store().hold(&a).await.unwrap().is_some(),
            "still held"
        );
        finish(&h.engine, &a, TurnOutcome::completed(None)).await;
        h.engine.tick().await;
        assert_eq!(h.rt.starts_on(&a).len(), 1, "the held item waits");
    }
}
