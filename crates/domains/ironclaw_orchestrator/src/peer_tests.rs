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
        };
        Ok(self.receiver.call_peer_tool(caller, tool, wire.input).await)
    }
    async fn resources(&self, _: &str) -> Result<EnvironmentResources, PeerLinkError> {
        Err(PeerLinkError::Unavailable)
    }
}

/// Two computers: `here` linked to `there` (full access).
async fn linked() -> (Harness, Harness, Arc<Loopback>) {
    let here = harness().await;
    let there = harness().await;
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
