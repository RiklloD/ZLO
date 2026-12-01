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
