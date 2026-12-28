//! Linked computers and unattended runs: a call an unattended run makes
//! over a peer link carries its mark, and what it starts on the other
//! computer runs unattended; a launch the follower retries from the tick
//! (the engine's own automation) never reads as attended there.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::environment_access::{DeviceId, EnvironmentId, PeerLinkAccess};
use ironclaw_product_contracts::peer::{
    BalancePreference, EnvironmentResources, LinkEnvironmentRequest, PeerCaller, PeerLinkError,
    PeerLinkService, PeerLinkSummary, PeerToolHandler, PeerToolRequest,
};
use serde_json::{Value, json};

use crate::engine::CallContext;
use crate::peer::PeerReceiver;
use crate::tests::{Harness, ctx, harness, scope};

const ENV: &str = "0b7c1f6e-1a2b-4c3d-8e9f-001122334455";
const DEVICE: &str = "00112233445566778899aabbccddeeff";

/// This side's links: one environment, `vps`, whose calls reach the other
/// engine's receiver as `peer_routes` hands them over.
struct Loopback {
    receiver: PeerReceiver,
    sent: Mutex<Vec<(String, PeerToolRequest)>>,
    /// Calls left to fail as unreachable.
    unreachable: Mutex<u32>,
    /// The next cancel call stops here (reached, release) before it is
    /// answered there.
    pause_cancel: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
}

#[async_trait]
impl PeerLinkService for Loopback {
    async fn local_environment(&self) -> Result<(EnvironmentId, String), PeerLinkError> {
        Ok((EnvironmentId::new(ENV).unwrap(), "laptop".into()))
    }
    async fn links(&self) -> Result<Vec<PeerLinkSummary>, PeerLinkError> {
        let link: PeerLinkSummary = serde_json::from_value(json!({
            "environment_id": ENV,
            "label": "vps",
            "urls": ["http://127.0.0.1:1"],
            "access": "full",
            "linked_at": "2026-12-01T00:00:00Z",
            "expires_at": "2099-01-01T00:00:00Z",
        }))
        .unwrap();
        Ok(vec![link])
    }
    async fn link(&self, _: LinkEnvironmentRequest) -> Result<PeerLinkSummary, PeerLinkError> {
        Err(PeerLinkError::Unavailable)
    }
    async fn forget(&self, _: &str) -> Result<bool, PeerLinkError> {
        Ok(false)
    }
    async fn set_preference(
        &self,
        _: &str,
        _: BalancePreference,
    ) -> Result<PeerLinkSummary, PeerLinkError> {
        Err(PeerLinkError::Unavailable)
    }
    async fn call_tool(
        &self,
        _environment_id: &str,
        tool: &str,
        request: PeerToolRequest,
    ) -> Result<Value, PeerLinkError> {
        {
            let mut left = self.unreachable.lock().unwrap();
            if *left > 0 {
                *left -= 1;
                return Err(PeerLinkError::Unreachable("vps".into()));
            }
        }
        self.sent
            .lock()
            .unwrap()
            .push((tool.to_string(), request.clone()));
        if request.input["action"] == "cancel" {
            let pause = self.pause_cancel.lock().unwrap().take();
            if let Some((reached, release)) = pause {
                reached.notify_one();
                release.notified().await;
            }
        }
        // Over the wire, read the way `peer_routes` reads it (an unmarked
        // call counts as unattended).
        let wire: PeerToolRequest =
            serde_json::from_value(serde_json::to_value(&request).unwrap()).unwrap();
        let caller = PeerCaller {
            device_id: DeviceId::new(DEVICE).unwrap(),
            label: "laptop".into(),
            access: PeerLinkAccess::Full.min(wire.mode_limit),
            caller_key: wire.caller_key.clone(),
            unattended: wire.reads_unattended(),
            devices: None,
        };
        Ok(self.receiver.call_peer_tool(caller, tool, wire.input).await)
    }
    async fn resources(&self, _: &str) -> Result<EnvironmentResources, PeerLinkError> {
        Err(PeerLinkError::Unavailable)
    }
}

/// Two computers: `here` linked to `there` (full access).
async fn linked() -> (Harness, Harness, Arc<Loopback>) {
    link_pair(harness().await, harness().await)
}

/// `here` linked to `there`.
fn link_pair(here: Harness, there: Harness) -> (Harness, Harness, Arc<Loopback>) {
    let link = Arc::new(Loopback {
        receiver: PeerReceiver::new(Arc::clone(&there.engine), scope()),
        sent: Mutex::new(Vec::new()),
        unreachable: Mutex::new(0),
        pause_cancel: Mutex::new(None),
    });
    here.engine.set_peer_links(link.clone());
    (here, there, link)
}

/// The thread the last turn started on `there` ran in.
fn last_started(there: &Harness) -> ThreadId {
    there.rt.started.lock().unwrap().last().unwrap().0.clone()
}

async fn delegate_there(here: &Harness, from: &CallContext) -> Value {
    here.engine
        .ensure_thread(&from.thread_id, &scope(), None)
        .await
        .unwrap();
    let input = json!({"task": "look at Mail", "environment": "vps"});
    here.engine
        .forward_tool("t3_delegate", from, &input)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn an_unattended_runs_delegate_runs_unattended_on_the_linked_computer() {
    let (here, there, link) = linked().await;
    let runs = there.engine.unattended_runs();

    let fire = CallContext {
        unattended: true,
        ..ctx("peer-fire")
    };
    delegate_there(&here, &fire).await;
    let sent = link.sent.lock().unwrap().last().unwrap().1.clone();
    assert_eq!(
        sent.unattended,
        Some(true),
        "the mark travels with the call"
    );
    let child = last_started(&there);
    assert!(runs.run_unattended(&child, None), "unattended there");

    // A person's run delegating the same way starts an attended child.
    delegate_there(&here, &ctx("peer-person")).await;
    assert_eq!(
        link.sent.lock().unwrap().last().unwrap().1.unattended,
        Some(false),
        "a person's call says so explicitly"
    );
    let child = last_started(&there);
    assert!(!runs.run_unattended(&child, None));
}

/// A launch that first fails (the other computer unreachable) is retried
/// by the follower from the tick, after a restart too: it still says the
/// run was unattended.
#[tokio::test]
async fn a_retried_launch_of_an_unattended_delegate_stays_unattended() {
    let (here, there, link) = linked().await;
    *link.unreachable.lock().unwrap() = 1;
    let fire = CallContext {
        unattended: true,
        ..ctx("peer-retry")
    };
    delegate_there(&here, &fire).await;
    assert!(link.sent.lock().unwrap().is_empty(), "not launched yet");

    let reopened = crate::tests::open_engine(&here.db).await;
    reopened.register_runtime(here.rt.clone());
    reopened.set_peer_links(link.clone());
    here.db
        .connect()
        .unwrap()
        // safety: one test-only statement, nothing to keep atomic
        .execute("UPDATE orch_remote_tasks SET next_poll_at = 0", ())
        .await
        .unwrap();
    reopened.tick().await;
    let launches: Vec<PeerToolRequest> = link
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter(|(tool, _)| tool == "t3_delegate")
        .map(|(_, r)| r.clone())
        .collect();
    assert_eq!(launches.len(), 1, "launched from the tick");
    assert_eq!(launches[0].unattended, Some(true));
    assert!(
        there
            .engine
            .unattended_runs()
            .run_unattended(&last_started(&there), None)
    );
}

/// A remote task a person launched, cancelled later by an unattended run
/// (a schedule's turn in the same thread): the cancel carries the
/// canceller's mark, not the launch's, so the other computer applies its
/// unattended rules to it. A person's cancel stays attended.
#[tokio::test]
async fn a_remote_cancel_carries_the_cancellers_mark() {
    for (by_unattended, sent_unattended) in [(true, true), (false, false)] {
        let (here, _there, link) = linked().await;
        let view = delegate_there(&here, &ctx("peer-cancel")).await;
        assert!(
            !link
                .sent
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .1
                .reads_unattended()
        );
        let id = crate::model::TaskId::new(view["taskId"].as_str().unwrap()).unwrap();
        let canceller = CallContext {
            unattended: by_unattended,
            ..ctx("peer-cancel")
        };
        here.engine
            .cancel_task(&canceller, &id, "stop it")
            .await
            .unwrap();
        here.engine.tick().await;
        let cancels: Vec<bool> = link
            .sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(tool, r)| tool == "t3_task" && r.input["action"] == "cancel")
            .map(|(_, r)| r.reads_unattended())
            .collect();
        assert_eq!(
            cancels,
            vec![sent_unattended],
            "by_unattended={by_unattended}"
        );
    }
}

/// An older peer sends no mark: its calls read as unattended (fail
/// closed), and a current sender never omits it, so its attended calls are
/// never mistaken for that.
#[test]
fn an_older_peers_request_reads_as_unattended() {
    let old = json!({
        "input": {"task": "x"},
        "mode_limit": "operate",
        "caller_key": "k",
        "origin_label": "old laptop",
    });
    let request: PeerToolRequest = serde_json::from_value(old).unwrap();
    assert_eq!(request.unattended, None);
    assert!(request.reads_unattended());

    let attended = PeerToolRequest {
        unattended: Some(false),
        ..request
    };
    let wire = serde_json::to_value(&attended).unwrap();
    assert_eq!(wire["unattended"], json!(false));
    assert!(
        !serde_json::from_value::<PeerToolRequest>(wire)
            .unwrap()
            .reads_unattended()
    );
}

/// The other computer refuses an unattended run's cancel (a person may be
/// running the task's turn there; `cancel_refused` comes back as a tool
/// answer, not a transport error). The task here is not finalized: its
/// cancel is withdrawn, the refusal is on the task where the model reads
/// it, and the follower keeps following the task there. A person's cancel
/// still ends it.
#[tokio::test]
async fn a_remote_cancel_the_other_computer_refuses_keeps_following() {
    let (here, there, link) = linked().await;
    let view = delegate_there(&here, &ctx("peer-refused")).await;
    let id = crate::model::TaskId::new(view["taskId"].as_str().unwrap()).unwrap();
    let remote_child = last_started(&there);
    there
        .engine
        .store()
        .set_turn_running(&remote_child, Some("person-run"), crate::model::now_ms())
        .await
        .unwrap();
    let canceller = CallContext {
        unattended: true,
        ..ctx("peer-refused")
    };
    here.engine
        .cancel_task(&canceller, &id, "stop it")
        .await
        .unwrap();
    here.engine.tick().await;
    let store = here.engine.store();
    let task = store.task(&id).await.unwrap().unwrap();
    assert!(!task.status.is_terminal(), "{task:?}");
    assert!(!task.cancel_requested, "{task:?}");
    let error = task.error.clone().unwrap_or_default();
    assert!(error.contains("refused"), "{task:?}");
    let record = store.remote_task(&id).await.unwrap().unwrap();
    assert!(!record.cancel_pending, "{record:?}");
    let status = here
        .engine
        .task_status(&ctx("peer-refused"), &id)
        .await
        .unwrap();
    assert!(status.to_string().contains("refused"), "{status}");

    // Followed still: the status poll goes out again.
    here.db
        .connect()
        .unwrap()
        // safety: one test-only statement, nothing to keep atomic
        .execute("UPDATE orch_remote_tasks SET next_poll_at = 0", ())
        .await
        .unwrap();
    let polls = |link: &Loopback| {
        link.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(tool, r)| tool == "t3_task" && r.input["action"] == "status")
            .count()
    };
    let before = polls(&link);
    here.engine.tick().await;
    assert!(polls(&link) > before, "still followed");

    // The person's cancel goes through.
    here.engine
        .cancel_task(&ctx("peer-refused"), &id, "stop it")
        .await
        .unwrap();
    here.engine.tick().await;
    let task = store.task(&id).await.unwrap().unwrap();
    assert_eq!(task.status, crate::model::TaskStatus::Cancelled, "{task:?}");
}

/// A person's cancel and an unattended run's cancel of the same remote task
/// (a person running its turn there, so the unattended one is refused). In
/// either order, the person's cancel is never lost: it goes out attended,
/// ends the task here, and reaches the other computer. Person first, then
/// the unattended cancel before the follower sends; and the unattended
/// cancel in flight when the person cancels, refused after.
#[tokio::test]
async fn a_persons_remote_cancel_survives_an_unattended_cancel_refused() {
    for person_first in [true, false] {
        let (here, there, link) = linked().await;
        let view = delegate_there(&here, &ctx("peer-both")).await;
        let id = crate::model::TaskId::new(view["taskId"].as_str().unwrap()).unwrap();
        let remote_child = last_started(&there);
        there
            .engine
            .store()
            .set_turn_running(&remote_child, Some("person-run"), crate::model::now_ms())
            .await
            .unwrap();
        let person = ctx("peer-both");
        let unattended = CallContext {
            unattended: true,
            ..ctx("peer-both")
        };
        if person_first {
            here.engine
                .cancel_task(&person, &id, "stop it")
                .await
                .unwrap();
            here.engine
                .cancel_task(&unattended, &id, "stop it")
                .await
                .unwrap();
            here.engine.tick().await;
        } else {
            here.engine
                .cancel_task(&unattended, &id, "stop it")
                .await
                .unwrap();
            let (reached, release) = (
                Arc::new(tokio::sync::Notify::new()),
                Arc::new(tokio::sync::Notify::new()),
            );
            *link.pause_cancel.lock().unwrap() = Some((reached.clone(), release.clone()));
            let engine = Arc::clone(&here.engine);
            let tick = tokio::spawn(async move { engine.tick().await });
            reached.notified().await;
            here.engine
                .cancel_task(&person, &id, "stop it")
                .await
                .unwrap();
            release.notify_one();
            tick.await.unwrap();
            // The refused cancel is sent again, attended.
            here.engine.tick().await;
        }
        let store = here.engine.store();
        let task = store.task(&id).await.unwrap().unwrap();
        assert_eq!(
            task.status,
            crate::model::TaskStatus::Cancelled,
            "person_first={person_first}: {task:?}"
        );
        let record = store.remote_task(&id).await.unwrap().unwrap();
        assert!(!record.cancel_pending, "{record:?}");
        let cancels: Vec<bool> = link
            .sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(tool, r)| tool == "t3_task" && r.input["action"] == "cancel")
            .map(|(_, r)| r.reads_unattended())
            .collect();
        assert_eq!(
            cancels.last(),
            Some(&false),
            "person_first={person_first}: {cancels:?}"
        );
        let remote_id =
            crate::model::TaskId::new(record.remote_task_id.as_deref().unwrap()).unwrap();
        let remote = there
            .engine
            .store()
            .task(&remote_id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            remote.cancel_requested || remote.status.is_terminal(),
            "person_first={person_first}: the person's cancel reached there: {remote:?}"
        );
    }
}

/// Every followed remote task is due now.
async fn due_now(here: &Harness) {
    here.db
        .connect()
        .unwrap()
        // safety: one test-only statement, nothing to keep atomic
        .execute("UPDATE orch_remote_tasks SET next_poll_at = 0", ())
        .await
        .unwrap();
}

fn task_id(view: &Value) -> crate::model::TaskId {
    crate::model::TaskId::new(view["taskId"].as_str().unwrap()).unwrap()
}

/// A child on the other computer that waits on the person there (an
/// approval) shows here: the task reads `waiting_for_input` with what it
/// waits for and where, and the parent's inbox row needs the person
/// instead of sitting in Background. The task view names the thread there
/// (`remoteThreadId`, `remoteTaskId`, `environmentId`) so the app can open
/// it. Answered there, the wait clears here.
#[tokio::test]
async fn a_remote_childs_wait_for_approval_surfaces_on_the_caller() {
    let (here, there, _link) = linked().await;
    let view = delegate_there(&here, &ctx("peer-wait")).await;
    let id = task_id(&view);
    let child = last_started(&there);
    there
        .engine
        .store()
        .set_awaiting(
            &child,
            None,
            crate::inbox::AwaitingKind::Approval,
            crate::model::now_ms(),
        )
        .await
        .unwrap();
    due_now(&here).await;
    here.engine.tick().await;

    let status = here
        .engine
        .task_status(&ctx("peer-wait"), &id)
        .await
        .unwrap();
    assert_eq!(status["workState"], "waiting_for_input", "{status}");
    assert_eq!(status["awaiting"], "approval", "{status}");
    assert!(
        status["awaitingMessage"]
            .as_str()
            .unwrap()
            .contains("approval on vps"),
        "{status}"
    );
    assert_eq!(status["remoteThreadId"], child.as_str(), "{status}");
    assert_eq!(status["environmentId"], ENV, "{status}");
    assert!(status["remoteTaskId"].is_string(), "{status}");

    let owner = crate::profiles::ProfileOwner::from(&scope());
    // Mission Control draws the task where it runs, and opens it there.
    let edges = here.engine.store().all_mission_tasks_for_owner(&owner);
    let edges = edges.await.unwrap();
    let afar = edges.iter().find_map(|e| e.afar.clone()).unwrap();
    assert_eq!(afar.environment_id, ENV);
    assert_eq!(afar.thread.as_deref(), Some(child.as_str()));
    let parent = |threads: Vec<crate::inbox::InboxThread>| {
        threads
            .into_iter()
            .find(|t| t.thread_id.as_str() == "peer-wait")
            .unwrap()
    };
    let row = parent(here.engine.store().inbox_threads(&owner).await.unwrap());
    assert!(row.facts.awaiting_elsewhere, "{row:?}");
    let (_, badge) = crate::inbox::classify(&row.facts, None, 0, crate::model::now_ms());
    assert_eq!(
        badge,
        Some(ironclaw_product_contracts::inbox::InboxStatus::NeedsInput)
    );

    there.engine.store().clear_awaiting(&child).await.unwrap();
    due_now(&here).await;
    here.engine.tick().await;
    let status = here
        .engine
        .task_status(&ctx("peer-wait"), &id)
        .await
        .unwrap();
    assert_eq!(status["workState"], "working", "{status}");
    let row = parent(here.engine.store().inbox_threads(&owner).await.unwrap());
    assert!(!row.facts.awaiting_elsewhere, "{row:?}");
}

/// An agent here finds threads on the other computer (`t3_thread list`)
/// and reads one (`t3_thread read`), tool calls included. Reads reach as
/// far as the link (full here), whatever the caller's own mode; the link's
/// hidden parent stays out of sight. The fence below full access is
/// `peer_tools_tests::search_everywhere_says_why_a_computer_is_fenced`.
#[tokio::test]
async fn an_agent_lists_and_reads_threads_on_the_linked_computer() {
    let (here, there, _link) = linked().await;
    let caller = ctx("peer-read");
    delegate_there(&here, &caller).await;
    let child = last_started(&there);
    let mut said = crate::tests::msg(crate::runtime::HistoryRole::Assistant, "Mail is fine");
    said.tool_calls = vec!["bash(ls)".into()];
    there.rt.history.lock().unwrap().insert(
        child.clone(),
        vec![
            crate::tests::msg(crate::runtime::HistoryRole::User, "look at Mail"),
            said,
        ],
    );
    let private = ThreadId::new("private-there").unwrap();
    there
        .engine
        .ensure_thread(&private, &scope(), None)
        .await
        .unwrap();

    let list = here
        .engine
        .call_tool(
            "t3_thread",
            &caller,
            &json!({"action": "list", "environment": "vps"}),
        )
        .await;
    let ids: Vec<&str> = list["threads"]
        .as_array()
        .unwrap_or_else(|| panic!("{list}"))
        .iter()
        .map(|t| t["threadId"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["private-there", child.as_str()], "{list}");
    assert_eq!(list["environment"], "vps");
    assert_eq!(list["fenced"], false, "{list}");

    let read = here
        .engine
        .call_tool(
            "t3_thread",
            &caller,
            &json!({"action": "read", "thread": child.as_str(), "environment": "vps"}),
        )
        .await;
    let messages = read["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("{read}"));
    assert_eq!(messages.len(), 2, "{read}");
    assert_eq!(messages[1]["text"], "Mail is fine");
    assert_eq!(messages[1]["toolCalls"][0], "bash(ls)");

    let other = here
        .engine
        .call_tool(
            "t3_thread",
            &caller,
            &json!({"action": "read", "thread": "private-there", "environment": "vps"}),
        )
        .await;
    assert_eq!(other["threadId"], "private-there", "{other}");
}

/// A follow-up sent to the child there after its task ended here: the
/// reply there comes back as a fresh result instead of being dropped on
/// the link's hidden parent.
#[tokio::test]
async fn a_late_reply_from_a_remote_child_reaches_the_caller() {
    let (here, there, _link) = linked().await;
    let caller = ctx("peer-late");
    let view = delegate_there(&here, &caller).await;
    let id = task_id(&view);
    let child = last_started(&there);
    crate::tests::finish(
        &there.engine,
        &child,
        crate::runtime::TurnOutcome::completed(Some("first answer".into())),
    )
    .await;
    due_now(&here).await;
    here.engine.tick().await;
    let task = here.engine.store().task(&id).await.unwrap().unwrap();
    assert_eq!(task.status, crate::model::TaskStatus::Completed, "{task:?}");
    assert!(task.result.as_deref().unwrap().contains("first answer"));
    // What ran it there is told when known, and left out when not.
    let told = |provider: Option<&str>, model: Option<&str>| {
        let mut task = task.clone();
        task.provider = provider.map(Into::into);
        task.model = model.map(Into::into);
        (task.started_at, task.finished_at) = (Some(0), Some(4_000));
        crate::wakes::result_turn_text(&[task])
    };
    let head = format!("task {}, ", task.id);
    assert!(told(Some("claude"), Some("opus")).contains(&format!("{head}claude / opus, 4s")));
    assert!(told(None, Some("opus")).contains(&format!("{head}opus, 4s")));
    assert!(told(None, None).contains(&format!("{head}4s")));

    let sent = here
        .engine
        .call_tool(
            "t3_thread",
            &caller,
            &json!({"action": "send", "thread": child.as_str(), "message": "and the rest?",
                    "environment": "vps"}),
        )
        .await;
    assert_ne!(sent["ok"], false, "{sent}");
    crate::tests::finish(
        &there.engine,
        &child,
        crate::runtime::TurnOutcome::completed(Some("second answer".into())),
    )
    .await;
    due_now(&here).await;
    here.engine.tick().await;
    let task = here.engine.store().task(&id).await.unwrap().unwrap();
    let result = task.result.clone().unwrap_or_default();
    assert!(result.contains("second answer"), "{task:?}");
    let record = here.engine.store().remote_task(&id).await.unwrap().unwrap();
    assert_eq!(record.followup_until, None, "answered: no longer followed");
}

/// Several threads here share one link (one hidden parent there): each
/// gets its own share of the task cap, so a busy thread never starves
/// another.
#[tokio::test]
async fn one_busy_thread_never_starves_another_on_the_same_link() {
    let (here, there, _link) = linked().await;
    let cap = there
        .engine
        .store()
        .settings()
        .await
        .unwrap()
        .max_running_per_parent;
    for _ in 0..cap {
        let view = delegate_there(&here, &ctx("peer-busy")).await;
        let record = here
            .engine
            .store()
            .remote_task(&task_id(&view))
            .await
            .unwrap()
            .unwrap();
        assert!(record.remote_task_id.is_some(), "{record:?}");
    }
    let view = delegate_there(&here, &ctx("peer-other")).await;
    let record = here
        .engine
        .store()
        .remote_task(&task_id(&view))
        .await
        .unwrap()
        .unwrap();
    assert!(
        record.remote_task_id.is_some(),
        "the other thread's task started there: {record:?}"
    );
}

/// The link's hidden parent takes no turns, a person's included.
#[tokio::test]
async fn a_link_parent_refuses_a_direct_turn() {
    let (here, there, _link) = linked().await;
    delegate_there(&here, &ctx("peer-direct")).await;
    let link = crate::peer::link_thread_id(DEVICE).unwrap();
    let error = there
        .engine
        .deliver(
            &link,
            "hello".into(),
            crate::runtime::TurnOrigin::UserPrompt,
            false,
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "link_parent", "{error}");
}

mod workspace {
    use std::path::Path;

    use base64::Engine as _;

    use super::*;
    use crate::tests::{FakeRuntime, harness_with};

    fn sh(dir: &Path, line: &str) -> String {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(line)
            .current_dir(dir)
            .envs(crate::repo_tests::PLAIN_GIT)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{line}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    const GIT: &str = "git -c user.name=t -c user.email=t@example.com";

    /// A computer whose agents work in `home`, with git worktrees.
    async fn computer(home: &Path, worktrees: &Path) -> Harness {
        let h = harness_with(FakeRuntime {
            work_dir: true,
            home: Some(home.to_path_buf()),
            ..FakeRuntime::default()
        })
        .await;
        h.engine.set_worktree_host(crate::worktree::WorktreeHost {
            runner: Arc::new(crate::repo_tests::ShellRunner),
            root: worktrees.to_path_buf(),
            approver: Arc::new(crate::repo_tests::NoApprover),
        });
        h
    }

    /// An upstream repository, a clone here with uncommitted work, and
    /// `there_home` on the other computer.
    fn repos(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let origin = dir.join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        sh(&origin, "git init -q -b main");
        std::fs::write(origin.join("a.txt"), "one\n").unwrap();
        sh(&origin, &format!("git add -A && {GIT} commit -q -m first"));
        sh(dir, "git clone -q origin here && git clone -q origin there");
        let here = ironclaw_host_os::file::real_path(dir.join("here")).unwrap();
        let there = ironclaw_host_os::file::real_path(dir.join("there")).unwrap();
        // Only here: an edit and a new file.
        std::fs::write(here.join("a.txt"), "one\nlocal\n").unwrap();
        std::fs::write(here.join("u.txt"), "untracked\n").unwrap();
        (here, there)
    }

    /// A delegation carries this thread's folder and the composer's files.
    /// The other computer sets the folder up in a worktree of its own
    /// checkout (the uncommitted work included) and hands the files to the
    /// child. What the child changes comes back (`t3_task changes`, the
    /// status's `work`) and lands in the folder here as uncommitted
    /// changes.
    #[tokio::test]
    async fn the_folder_and_files_travel_and_the_childs_changes_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let (here_repo, there_repo) = repos(dir.path());
        let here = computer(&here_repo, &dir.path().join("wt-here")).await;
        let there = computer(&there_repo, &dir.path().join("wt-there")).await;
        let (here, there, link) = link_pair(here, there);
        let caller = ctx("peer-ws");
        here.engine
            .ensure_thread(&caller.thread_id, &scope(), None)
            .await
            .unwrap();
        let note = base64::engine::general_purpose::STANDARD.encode("hello there");
        let input = json!({"task": "add c.txt", "environment": "vps",
            "attachments": [{"name": "../notes.txt", "data": note}]});
        let view = here
            .engine
            .forward_tool("t3_delegate", &caller, &input)
            .await
            .unwrap()
            .unwrap();
        let id = task_id(&view);
        let launch = link.sent.lock().unwrap()[0].1.input.clone();
        assert!(launch["workspace"]["patch"].is_string(), "{launch}");

        let child = last_started(&there);
        let binding = there
            .engine
            .store()
            .worktree(&child)
            .await
            .unwrap()
            .unwrap();
        let tree = binding.path.clone();
        assert_eq!(
            std::fs::read_to_string(tree.join("a.txt")).unwrap(),
            "one\nlocal\n"
        );
        assert_eq!(
            std::fs::read_to_string(tree.join("u.txt")).unwrap(),
            "untracked\n"
        );
        let brief = there.rt.starts_on(&child).join("\n");
        assert!(brief.contains("notes.txt"), "{brief}");
        let staged = brief
            .lines()
            .find_map(|l| l.strip_prefix("- ").filter(|p| p.ends_with("notes.txt")))
            .unwrap();
        assert_eq!(std::fs::read_to_string(staged).unwrap(), "hello there");

        // The child works there.
        std::fs::write(tree.join("c.txt"), "child work\n").unwrap();
        std::fs::write(tree.join("a.txt"), "one\nlocal\nchild\n").unwrap();
        crate::tests::finish(
            &there.engine,
            &child,
            crate::runtime::TurnOutcome::completed(Some("added c.txt".into())),
        )
        .await;
        due_now(&here).await;
        here.engine.tick().await;

        let task = here.engine.store().task(&id).await.unwrap().unwrap();
        assert_eq!(task.status, crate::model::TaskStatus::Completed, "{task:?}");
        let result = task.result.clone().unwrap_or_default();
        assert!(result.contains("uncommitted changes"), "{result}");
        assert_eq!(
            std::fs::read_to_string(here_repo.join("c.txt")).unwrap(),
            "child work\n"
        );
        assert_eq!(
            std::fs::read_to_string(here_repo.join("a.txt")).unwrap(),
            "one\nlocal\nchild\n"
        );
        let changes: Vec<_> = link
            .sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, r)| r.input["action"] == "changes")
            .map(|(_, r)| r.input.clone())
            .collect();
        assert_eq!(changes.len(), 1, "{changes:?}");
    }

    /// The other computer has no checkout with this folder's commit: it
    /// refuses the folder (`workspace_unsupported`, never a silent drop),
    /// the task goes again without it, and its result says the changes did
    /// not come back.
    #[tokio::test]
    async fn a_computer_without_the_repository_refuses_the_folder_explicitly() {
        let dir = tempfile::tempdir().unwrap();
        let (here_repo, _) = repos(dir.path());
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        sh(&elsewhere, "git init -q -b main");
        std::fs::write(elsewhere.join("x.txt"), "x\n").unwrap();
        sh(
            &elsewhere,
            &format!("git add -A && {GIT} commit -q -m other"),
        );
        let here = computer(&here_repo, &dir.path().join("wt-here")).await;
        let there = computer(&elsewhere, &dir.path().join("wt-there")).await;
        let (here, there, link) = link_pair(here, there);
        let caller = ctx("peer-nows");
        let view = delegate_there(&here, &caller).await;
        let id = task_id(&view);
        let launches: Vec<Value> = link
            .sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(tool, _)| tool == "t3_delegate")
            .map(|(_, r)| r.input.clone())
            .collect();
        assert_eq!(launches.len(), 2, "{launches:?}");
        assert!(launches[0]["workspace"].is_object());
        assert!(launches[1].get("workspace").is_none());
        let child = last_started(&there);
        crate::tests::finish(
            &there.engine,
            &child,
            crate::runtime::TurnOutcome::completed(Some("done".into())),
        )
        .await;
        due_now(&here).await;
        here.engine.tick().await;
        let task = here.engine.store().task(&id).await.unwrap().unwrap();
        let result = task.result.clone().unwrap_or_default();
        assert!(result.contains("did not travel"), "{result}");
        assert!(result.contains("no checkout"), "{result}");
    }
}
