//! A schedule's declared computer-use reads: checked against the attached
//! engine on create and update, refused from an unattended caller, carried
//! by the fire to its own turn's unattended mark (and nowhere else), and a
//! fire whose declaration no longer holds is not posted.

use std::sync::Mutex as StdMutex;

use super::*;
use crate::schedule_reads::{DeclaredReadCheck, ReadOffer};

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

#[tokio::test]
async fn declared_reads_are_checked_carried_to_the_fire_and_refused_when_stale() {
    let h = harness().await;
    let a = tid("reads-a");
    h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
    h.engine.set_schedule_planner(Arc::new(FakePlanner));
    let create = |reads: serde_json::Value| {
        json!({"action": "create", "prompt": "summarize my chat list", "title": "Chats",
               "schedule": {"type": "interval", "everyMs": 3600000},
               "computer_use_reads": reads})
    };

    // No catalog plugged in: nothing can be declared.
    let off = h
        .engine
        .call_tool("t3_schedule", &ctx("reads-a"), &create(json!([READ])))
        .await;
    assert_eq!(off["error"], "computer_use_unavailable", "{off}");

    let reads = Arc::new(FakeReads {
        engine: StdMutex::new("cua".into()),
    });
    h.engine.set_declared_read_check(Arc::clone(&reads) as _);

    // An acting tool is refused with the catalog's reason.
    let act = h
        .engine
        .call_tool("t3_schedule", &ctx("reads-a"), &create(json!([ACT])))
        .await;
    assert_eq!(act["error"], "computer_use_reads", "{act}");
    assert!(act.to_string().contains(ACT), "{act}");

    // A run nobody started cannot grant reads, even valid ones.
    let mut unattended = ctx("reads-a");
    unattended.unattended = true;
    let refused = h
        .engine
        .call_tool("t3_schedule", &unattended, &create(json!([READ])))
        .await;
    assert_eq!(
        refused["error"], "computer_use_reads_unattended",
        "{refused}"
    );

    let created = h
        .engine
        .call_tool("t3_schedule", &ctx("reads-a"), &create(json!([READ, READ])))
        .await;
    assert_eq!(created["ok"], true, "{created}");
    assert_eq!(created["schedule"]["computerUseReads"], json!([READ]));
    let id = created["schedule"]["id"].as_str().unwrap().to_string();
    let list = h.engine.schedule_list_for(&scope()).await.unwrap();
    assert_eq!(list["computerUse"]["engine"], "cua", "{list}");
    assert_eq!(list["computerUse"]["reads"], json!([READ]));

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

    // Clearing the list lets it run again, with no reads.
    let cleared = h
        .engine
        .call_tool(
            "t3_schedule",
            &ctx("reads-a"),
            &json!({"action": "update", "id": id, "computer_use_reads": []}),
        )
        .await;
    assert_eq!(
        cleared["schedule"]["computerUseReads"],
        json!([]),
        "{cleared}"
    );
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
