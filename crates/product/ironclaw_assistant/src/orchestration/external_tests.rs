//! A CLI thread through the orchestrating surface: its stream shows the
//! pending tool call, `gate.resolve` from the owner answers it, and nobody
//! else reaches either.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_cli_providers::bridge::{CliBridge, ToolDecision};
use ironclaw_host_api::ids::{ActivityId, AgentId, CapabilityId, TenantId, ThreadId, UserId};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::{RuntimeId, ThreadRecord};
use ironclaw_orchestrator::runtime::{
    CreateThread, CreatedThread, HistoryMessage, HistoryRole, RuntimeCapabilities, RuntimeError,
    SteerHow, SteerOutcome, TurnAdmission, TurnInput, TurnRuntime,
};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceInvokeResponse, ProductSurfaceQueryPage, ProductSurfaceQueryRequest,
    ProductSurfaceStreamRequest, ProductSurfaceStreamResponse,
};
use serde_json::json;

use super::surface::{OrchestratedProductSurface, scope_of};
use crate::reborn_services::RESOLVE_GATE_COMMAND_ID;

#[path = "external_side_chat_tests.rs"]
mod side_chat;
#[path = "external_timeline_tests.rs"]
mod timeline;

/// Stands for IronClaw's own surface: anything reaching it was not a CLI thread.
struct Inner;

#[async_trait]
impl ProductSurface for Inner {
    async fn invoke(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }
    async fn query(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }
    async fn stream_events(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        Ok(ProductSurfaceStreamResponse {
            events: Vec::new(),
            next_cursor: None,
            subscription: None,
        })
    }
}

/// IronClaw's own surface holding a CLI thread's session: its timeline
/// reads for callers in the owner's scope (no project) and no one else.
struct SessionInner;

#[async_trait]
impl ProductSurface for SessionInner {
    async fn invoke(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }
    async fn query(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        if request.view_id != crate::reborn_services::TIMELINE_VIEW.id
            || caller.project_id.is_some()
        {
            return Err(ProductSurfaceError::not_found());
        }
        let page = json!({"messages": [], "summary_artifacts": []});
        Ok(serde_json::from_value(json!({"items": [page]})).unwrap())
    }
    async fn stream_events(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        Ok(ProductSurfaceStreamResponse {
            events: Vec::new(),
            next_cursor: None,
            subscription: None,
        })
    }
}

fn caller(user: &str) -> ProductSurfaceCaller {
    ProductSurfaceCaller::new(
        TenantId::new("t").unwrap(),
        UserId::new(user).unwrap(),
        None,
        None,
    )
}

#[tokio::test]
async fn cli_thread_gate_streams_and_resolves_for_its_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let thread = ThreadId::new("cli-thread").unwrap();
    let owner = caller("owner");
    engine
        .store()
        .ensure_thread(&ThreadRecord::new(
            thread.clone(),
            scope_of(&owner),
            RuntimeId::new("claude-cli").unwrap(),
        ))
        .await
        .unwrap();
    let bridge = CliBridge::new(Duration::from_secs(10));
    let surface =
        OrchestratedProductSurface::new(Arc::new(Inner), engine, Some(Arc::clone(&bridge)));

    let run = uuid::Uuid::new_v4().to_string();
    bridge.turn_started(&thread, &run);
    let waiter = {
        let (bridge, thread, run) = (Arc::clone(&bridge), thread.clone(), run.clone());
        tokio::spawn(async move {
            bridge
                .request_approval(&thread, &run, "Bash", &json!({"command": "ls"}))
                .await
        })
    };
    while bridge.snapshot(&thread).is_some_and(|s| s.gates.is_empty()) {
        tokio::task::yield_now().await;
    }

    let stream = |who: ProductSurfaceCaller| {
        surface.stream_events(
            who,
            ProductSurfaceStreamRequest {
                stream_id: Some(thread.to_string()),
                after_cursor: None,
            },
        )
    };
    // Another user's stream never reaches the bridge.
    let foreign = stream(caller("intruder")).await.unwrap();
    assert!(foreign.events.is_empty() && foreign.subscription.is_none());
    let mine = stream(owner.clone()).await.unwrap();
    assert!(mine.subscription.is_some());
    let items = &mine.events[0]["payload"]["projection_update"]["state"]["items"];
    let gate = items
        .as_array()
        .unwrap()
        .iter()
        .find_map(|i| i.get("gate"))
        .unwrap_or_else(|| panic!("no gate in {items}"));
    assert_eq!(gate["headline"], "Run this command?");
    assert_eq!(gate["allow_always"], false);
    let gate_ref = gate["gate_ref"].as_str().unwrap().to_string();

    let resolve = |who: ProductSurfaceCaller| {
        surface.invoke(
            who,
            ProductSurfaceInvokeRequest {
                operation_id: CapabilityId::new(RESOLVE_GATE_COMMAND_ID).unwrap(),
                input: json!({"thread_id": thread.as_str(), "run_id": run,
                              "gate_ref": gate_ref, "resolution": "approved"}),
                activity_id: ActivityId::new(),
            },
        )
    };
    // The intruder falls through to the inner surface, which knows no such gate.
    assert!(resolve(caller("intruder")).await.is_err());
    let answered = resolve(owner).await.unwrap();
    assert_eq!(answered.output["outcome"], "resumed");
    assert_eq!(waiter.await.unwrap(), ToolDecision::Allow);
}

/// A CLI runtime whose session holds one reply.
struct OneReply;

#[async_trait]
impl TurnRuntime for OneReply {
    fn id(&self) -> RuntimeId {
        RuntimeId::new("claude-cli").unwrap()
    }
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities::default()
    }
    async fn create_thread(&self, _: CreateThread) -> Result<CreatedThread, RuntimeError> {
        Err(RuntimeError::Unsupported("create"))
    }
    async fn start_turn(
        &self,
        _: &ThreadRecord,
        _: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        Err(RuntimeError::Unsupported("turns"))
    }
    async fn steer(
        &self,
        _: &ThreadRecord,
        _: &str,
        _: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        Err(RuntimeError::Unsupported("steer"))
    }
    async fn cancel(&self, _: &ThreadRecord, _: &str) -> Result<(), RuntimeError> {
        Ok(())
    }
    async fn history(
        &self,
        _: &ThreadRecord,
        _: usize,
    ) -> Result<Vec<HistoryMessage>, RuntimeError> {
        Ok(vec![HistoryMessage {
            role: HistoryRole::Assistant,
            text: "Forty-two.".into(),
            tool_calls: Vec::new(),
            run_id: None,
            hidden: false,
            at: None,
            steer_id: None,
        }])
    }
}

/// A fork or delegated child the orchestrator created never reached the
/// session thread store, so the inner timeline answers 404. The surface
/// still serves its timeline, in the gateway's shape, to its owner only.
#[tokio::test]
async fn orchestrator_made_cli_thread_serves_a_timeline() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let thread = ThreadId::new("cli-fork").unwrap();
    let owner = ProductSurfaceCaller::new(
        TenantId::new("t").unwrap(),
        UserId::new("owner").unwrap(),
        Some(AgentId::new("agent").unwrap()),
        None,
    );
    let mut record = ThreadRecord::new(
        thread.clone(),
        scope_of(&owner),
        RuntimeId::new("claude-cli").unwrap(),
    );
    record.title = Some("Side chat".into());
    engine.store().ensure_thread(&record).await.unwrap();
    engine.register_runtime(Arc::new(OneReply));
    let surface = OrchestratedProductSurface::new(Arc::new(Inner), engine, None);

    let timeline = |who: ProductSurfaceCaller| {
        surface.query(
            who,
            ProductSurfaceQueryRequest {
                view_id: crate::reborn_services::TIMELINE_VIEW.id.to_string(),
                input: json!({"thread_id": thread.as_str(), "limit": 50}),
                cursor: None,
                limit: None,
            },
        )
    };
    let page = timeline(owner).await.unwrap();
    let response: crate::reborn_services::RebornTimelineResponse =
        serde_json::from_value(page.items[0].clone()).unwrap();
    assert_eq!(response.thread.thread_id.as_str(), "cli-fork");
    assert_eq!(response.thread.title.as_deref(), Some("Side chat"));
    assert_eq!(response.messages.len(), 1);
    assert_eq!(response.messages[0].content.as_deref(), Some("Forty-two."));
    assert!(response.next_cursor.is_none());
    // Anyone else still falls through to the inner 404.
    assert!(timeline(caller("intruder")).await.is_err());
}

/// A CLI-born side chat whose stored scope has `agent_id = None` still serves
/// its timeline by falling back to the authenticated caller's `agent_id`.
#[tokio::test]
async fn orchestrator_made_cli_thread_without_stored_agent_id_serves_timeline() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let thread = ThreadId::new("cli-fork-no-agent").unwrap();
    let owner = ProductSurfaceCaller::new(
        TenantId::new("t").unwrap(),
        UserId::new("owner").unwrap(),
        Some(AgentId::new("agent").unwrap()),
        None,
    );
    let mut stored_scope = scope_of(&owner);
    stored_scope.agent_id = None;
    let mut record = ThreadRecord::new(
        thread.clone(),
        stored_scope,
        RuntimeId::new("claude-cli").unwrap(),
    );
    record.title = Some("Side chat".into());
    engine.store().ensure_thread(&record).await.unwrap();
    engine.register_runtime(Arc::new(OneReply));
    let surface = OrchestratedProductSurface::new(Arc::new(Inner), engine, None);

    let page = surface
        .query(
            owner,
            ProductSurfaceQueryRequest {
                view_id: crate::reborn_services::TIMELINE_VIEW.id.to_string(),
                input: json!({"thread_id": thread.as_str(), "limit": 50}),
                cursor: None,
                limit: None,
            },
        )
        .await
        .expect("caller agent_id fallback must avoid 404");
    let response: crate::reborn_services::RebornTimelineResponse =
        serde_json::from_value(page.items[0].clone()).unwrap();
    assert_eq!(response.thread.thread_id.as_str(), "cli-fork-no-agent");
    assert_eq!(response.messages.len(), 1);
}

/// Regression: a CLI-born side chat that switched between CLI runtimes has
/// segments in the orchestrator store but no session thread in `inner`. The
/// stitched timeline must fall back to `bare_timeline` instead of returning 404.
#[tokio::test]
async fn stitched_cli_side_chat_serves_timeline_without_inner_thread() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db.clone()).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let thread = ThreadId::new("cli-side-stitched").unwrap();
    let owner = ProductSurfaceCaller::new(
        TenantId::new("t").unwrap(),
        UserId::new("owner").unwrap(),
        Some(AgentId::new("agent").unwrap()),
        None,
    );
    let mut record = ThreadRecord::new(
        thread.clone(),
        scope_of(&owner),
        RuntimeId::new("claude-cli").unwrap(),
    );
    record.title = Some("Side chat".into());
    engine.store().ensure_thread(&record).await.unwrap();
    db.connect()
        .unwrap()
        .execute(
            "INSERT INTO orch_thread_segments \
             (thread_id, ordinal, runtime_id, provider, model, provider_name, native_session_id, start_mark, end_mark, created_at) \
             VALUES (?1, 0, 'claude-cli', 'claude-cli', 'claude-sonnet-4-6', 'Claude', NULL, 0, NULL, 1700000000000)",
            [thread.as_str()],
        )
        .await
        .unwrap();
    engine.register_runtime(Arc::new(OneReply));
    let surface = OrchestratedProductSurface::new(Arc::new(Inner), engine, None);

    let page = surface
        .query(
            owner.clone(),
            ProductSurfaceQueryRequest {
                view_id: crate::reborn_services::TIMELINE_VIEW.id.to_string(),
                input: json!({"thread_id": thread.as_str(), "limit": 50}),
                cursor: None,
                limit: None,
            },
        )
        .await
        .expect("stitched CLI side chat must not 404 when inner has no session thread");
    let response: crate::reborn_services::RebornTimelineResponse =
        serde_json::from_value(page.items[0].clone()).unwrap();
    assert_eq!(response.thread.thread_id.as_str(), "cli-side-stitched");
    assert_eq!(response.messages.len(), 1);
    assert_eq!(response.messages[0].content.as_deref(), Some("Forty-two."));
    // Intruder still gets 404.
    assert!(
        surface
            .query(
                caller("intruder"),
                ProductSurfaceQueryRequest {
                    view_id: crate::reborn_services::TIMELINE_VIEW.id.to_string(),
                    input: json!({"thread_id": thread.as_str(), "limit": 50}),
                    cursor: None,
                    limit: None,
                },
            )
            .await
            .is_err()
    );
}

/// Live command output, the turn diff and a review reach a CLI thread's
/// stream as typed `cli_detail` items: the snapshot at connect carries
/// them, and later changes arrive on the subscription.
#[tokio::test]
async fn cli_thread_stream_carries_command_output_diff_and_review() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let thread = ThreadId::new("codex-thread").unwrap();
    let owner = caller("owner");
    engine
        .store()
        .ensure_thread(&ThreadRecord::new(
            thread.clone(),
            scope_of(&owner),
            RuntimeId::new("codex").unwrap(),
        ))
        .await
        .unwrap();
    let bridge = CliBridge::new(Duration::from_secs(10));
    let surface =
        OrchestratedProductSurface::new(Arc::new(Inner), engine, Some(Arc::clone(&bridge)));

    let run = uuid::Uuid::new_v4().to_string();
    bridge.turn_started(&thread, &run);
    bridge.tool_observed(&thread, &run, "shell", Some("cargo test"), "c1");
    bridge.tool_output(&thread, &run, "c1", "running 3 tests\n");
    bridge.turn_diff(&thread, &run, "diff --git a/x b/x\n");

    let mut stream = surface
        .stream_events(
            owner,
            ProductSurfaceStreamRequest {
                stream_id: Some(thread.to_string()),
                after_cursor: None,
            },
        )
        .await
        .unwrap();
    let items = stream.events[0]["payload"]["projection_update"]["state"]["items"]
        .as_array()
        .unwrap()
        .clone();
    let details: Vec<&serde_json::Value> =
        items.iter().filter_map(|i| i.get("cli_detail")).collect();
    let output = details
        .iter()
        .find(|d| d["kind"] == "tool_output")
        .unwrap_or_else(|| panic!("no output in {items:?}"));
    assert_eq!(output["body"], "running 3 tests\n");
    assert!(output["invocation_id"].is_string());
    assert!(
        details
            .iter()
            .any(|d| d["kind"] == "turn_diff" && d["body"] == "diff --git a/x b/x\n")
    );

    // A finding quoting a hardcoded key: the stream carries it redacted,
    // the workspace-relative location intact.
    bridge.review(
        &thread,
        &run,
        "- [P1] Hardcoded key — src/a.rs:1-2\n  let k = \"sk-proj-abcdefghijklmnopqrstuvwxyz0123456789\";",
    );
    let subscription = stream.subscription.take().unwrap();
    let next = tokio::time::timeout(Duration::from_secs(5), subscription.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let frame = &next.events[0]["payload"]["projection_update"]["state"]["items"][0];
    assert_eq!(frame["cli_detail"]["kind"], "review");
    let body = frame["cli_detail"]["body"].as_str().unwrap();
    assert!(body.contains("src/a.rs:1-2"), "{body}");
    assert!(!body.contains("sk-proj-abcdefghijklmnop"), "{body}");
}

/// `orchestrator.thread_action` reaches the runtime of the caller's own
/// thread only; a runtime without the action answers a correctable error.
#[tokio::test]
async fn thread_action_reaches_the_owners_runtime_only() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let thread = ThreadId::new("cli-thread").unwrap();
    let owner = caller("owner");
    engine
        .store()
        .ensure_thread(&ThreadRecord::new(
            thread.clone(),
            scope_of(&owner),
            RuntimeId::new("claude-cli").unwrap(),
        ))
        .await
        .unwrap();
    engine.register_runtime(Arc::new(OneReply));
    let surface = OrchestratedProductSurface::new(Arc::new(Inner), engine, None);
    let act = |who: ProductSurfaceCaller| {
        surface.invoke(
            who,
            ProductSurfaceInvokeRequest {
                operation_id: CapabilityId::new(
                    ironclaw_product_contracts::orchestration::ORCHESTRATOR_THREAD_ACTION_COMMAND_ID,
                )
                .unwrap(),
                input: json!({"thread_id": thread.as_str(), "action": {"action": "compact"}}),
                activity_id: ActivityId::new(),
            },
        )
    };
    assert!(act(caller("intruder")).await.is_err());
    let answer = act(owner).await.unwrap();
    assert_eq!(answer.output["ok"], false, "{}", answer.output);
    assert_eq!(answer.output["error"], "unsupported");
}

/// A CLI runtime that steers (when `steers`) and reports steer reads; its
/// history is the steers it took, in run `r1`.
struct Steering {
    steers: bool,
    taken: std::sync::Mutex<Vec<String>>,
}

#[async_trait]
impl TurnRuntime for Steering {
    fn id(&self) -> RuntimeId {
        RuntimeId::new("claude-cli").unwrap()
    }
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            steer_in_turn: self.steers,
            ..RuntimeCapabilities::default()
        }
    }
    fn reports_steer_reads(&self) -> bool {
        true
    }
    async fn create_thread(&self, _: CreateThread) -> Result<CreatedThread, RuntimeError> {
        Err(RuntimeError::Unsupported("create"))
    }
    async fn start_turn(
        &self,
        _: &ThreadRecord,
        _: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        Ok(TurnAdmission::Busy)
    }
    async fn steer(
        &self,
        _: &ThreadRecord,
        text: &str,
        _: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        self.taken.lock().unwrap().push(text.to_string());
        Ok(SteerOutcome::Steered)
    }
    async fn cancel(&self, _: &ThreadRecord, _: &str) -> Result<(), RuntimeError> {
        Ok(())
    }
    async fn history(
        &self,
        _: &ThreadRecord,
        _: usize,
    ) -> Result<Vec<HistoryMessage>, RuntimeError> {
        let row = |text: &str| HistoryMessage {
            role: HistoryRole::User,
            text: text.to_string(),
            tool_calls: Vec::new(),
            run_id: Some("r1".into()),
            hidden: false,
            at: None,
            steer_id: None,
        };
        // The run's prompt, then the steers it took.
        let mut rows = vec![row("start")];
        rows.extend(self.taken.lock().unwrap().iter().map(|text| row(text)));
        Ok(rows)
    }
}

/// SUBMIT_TURN into a busy CLI thread answers a typed delivery (PLAN 10):
/// `steered` with the steer's ledger id, or `queued` with the queue item on
/// a runtime that cannot steer; the notice stays for older clients. The
/// timeline marks the steer "waiting to be read" until the runtime reports
/// it read, and a steer a Stop left unread shows "Steer delivery not
/// confirmed" on its run (PLAN 2, 5).
#[tokio::test]
async fn busy_cli_submit_reports_typed_delivery_and_steer_read_state() {
    use ironclaw_orchestrator::model::now_ms;
    use ironclaw_orchestrator::runtime::{SteerId, SteerReadState, TurnEventSink, TurnOutcome};

    for steers in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(
            libsql::Builder::new_local(dir.path().join("o.db"))
                .build()
                .await
                .unwrap(),
        );
        let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
        let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
        let thread = ThreadId::new("cli-busy").unwrap();
        let owner = ProductSurfaceCaller::new(
            TenantId::new("t").unwrap(),
            UserId::new("owner").unwrap(),
            Some(AgentId::new("agent").unwrap()),
            None,
        );
        let record = ThreadRecord::new(
            thread.clone(),
            scope_of(&owner),
            RuntimeId::new("claude-cli").unwrap(),
        );
        engine.store().ensure_thread(&record).await.unwrap();
        engine
            .store()
            .set_turn_running(&thread, Some("r1"), now_ms())
            .await
            .unwrap();
        engine.register_runtime(Arc::new(Steering {
            steers,
            taken: Default::default(),
        }));
        let surface = OrchestratedProductSurface::new(Arc::new(Inner), engine.clone(), None);
        let submit = |text: &str| {
            surface.invoke(
                owner.clone(),
                ProductSurfaceInvokeRequest {
                    operation_id: CapabilityId::new(crate::reborn_services::SUBMIT_TURN_COMMAND_ID)
                        .unwrap(),
                    input: json!({"thread_id": thread.as_str(), "client_action_id": text,
                                  "content": text}),
                    activity_id: ActivityId::new(),
                },
            )
        };
        let timeline = || async {
            let page = surface
                .query(
                    owner.clone(),
                    ProductSurfaceQueryRequest {
                        view_id: crate::reborn_services::TIMELINE_VIEW.id.to_string(),
                        input: json!({"thread_id": thread.as_str(), "limit": 50}),
                        cursor: None,
                        limit: None,
                    },
                )
                .await
                .unwrap();
            page.items[0]["messages"].as_array().unwrap().clone()
        };

        let out = submit("use tabs").await.unwrap().output;
        assert_eq!(out["outcome"], "deferred_busy", "{out}");
        if !steers {
            assert_eq!(out["delivery"], "queued", "{out}");
            assert!(out["queued_id"].is_string(), "{out}");
            assert!(out["steer_id"].is_null());
            assert!(out["notice"].as_str().unwrap().starts_with("Queued"));
            continue;
        }
        assert_eq!(out["delivery"], "steered", "{out}");
        let steer_id = SteerId::new(out["steer_id"].as_str().unwrap()).unwrap();
        let rows = timeline().await;
        assert_eq!(rows[1]["steer"]["waiting_to_be_read"], true, "{rows:?}");

        engine
            .steer_updated(&thread, "r1", &steer_id, SteerReadState::Read, now_ms())
            .await;
        let rows = timeline().await;
        assert_eq!(rows[1]["steer"]["waiting_to_be_read"], false);
        assert_eq!(rows[1]["steer"]["state"], "read");

        // Unread at a Stop: a notice on the run, not a resend.
        submit("and the docs").await.unwrap();
        engine.on_user_stop(&thread).await.unwrap();
        engine
            .turn_finished(
                &thread,
                Some("r1".into()),
                TurnOutcome::ended(
                    ironclaw_orchestrator::runtime::TurnEndStatus::Cancelled,
                    None,
                ),
                now_ms(),
            )
            .await;
        let rows = timeline().await;
        let notice = &rows.last().unwrap()["steer_notices"][0];
        assert_eq!(notice["title"], "Steer delivery not confirmed", "{rows:?}");
        assert_eq!(notice["text"], "and the docs");
        assert!(
            engine
                .store()
                .queue(&thread, false)
                .await
                .unwrap()
                .is_empty()
        );
    }
}

/// A CLI runtime that journals each steer under the engine's id, after an
/// opening prompt with the same text.
struct Journaling {
    taken: std::sync::Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl TurnRuntime for Journaling {
    fn id(&self) -> RuntimeId {
        RuntimeId::new("claude-cli").unwrap()
    }
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            steer_in_turn: true,
            ..RuntimeCapabilities::default()
        }
    }
    fn reports_steer_reads(&self) -> bool {
        true
    }
    async fn create_thread(&self, _: CreateThread) -> Result<CreatedThread, RuntimeError> {
        Err(RuntimeError::Unsupported("create"))
    }
    async fn start_turn(
        &self,
        _: &ThreadRecord,
        _: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        Ok(TurnAdmission::Busy)
    }
    async fn steer(
        &self,
        _: &ThreadRecord,
        _: &str,
        _: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        Err(RuntimeError::Unsupported("plain steer"))
    }
    async fn steer_message(
        &self,
        _: &ThreadRecord,
        request: &ironclaw_orchestrator::runtime::SteerRequest,
    ) -> Result<SteerOutcome, RuntimeError> {
        self.taken
            .lock()
            .unwrap()
            .push((request.text.clone(), request.id.as_str().to_string()));
        Ok(SteerOutcome::Steered)
    }
    async fn cancel(&self, _: &ThreadRecord, _: &str) -> Result<(), RuntimeError> {
        Ok(())
    }
    async fn history(
        &self,
        _: &ThreadRecord,
        _: usize,
    ) -> Result<Vec<HistoryMessage>, RuntimeError> {
        let row = |text: &str, steer_id: Option<String>| HistoryMessage {
            role: HistoryRole::User,
            text: text.to_string(),
            tool_calls: Vec::new(),
            run_id: Some("r1".into()),
            hidden: false,
            at: None,
            steer_id,
        };
        let mut rows = vec![row("go", None)];
        for (text, id) in self.taken.lock().unwrap().iter() {
            rows.push(row(text, Some(id.clone())));
        }
        Ok(rows)
    }
}

/// The steer marker lands on the row the runtime journaled under the
/// steer's id, not on an opening prompt with the same text; it survives
/// the typed timeline (`steer_marks`, which the WebUI decodes); and a
/// retried submit with the same client action id answers the first one
/// without steering again (PLAN 10, Sol 7).
#[tokio::test]
async fn steer_markers_follow_the_steer_id_and_retries_steer_once() {
    use ironclaw_orchestrator::model::now_ms;

    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let thread = ThreadId::new("cli-journal").unwrap();
    let owner = ProductSurfaceCaller::new(
        TenantId::new("t").unwrap(),
        UserId::new("owner").unwrap(),
        Some(AgentId::new("agent").unwrap()),
        None,
    );
    let record = ThreadRecord::new(
        thread.clone(),
        scope_of(&owner),
        RuntimeId::new("claude-cli").unwrap(),
    );
    engine.store().ensure_thread(&record).await.unwrap();
    engine
        .store()
        .set_turn_running(&thread, Some("r1"), now_ms())
        .await
        .unwrap();
    let cli = Arc::new(Journaling {
        taken: Default::default(),
    });
    engine.register_runtime(cli.clone());
    let surface = OrchestratedProductSurface::new(Arc::new(Inner), engine.clone(), None);
    let submit = || {
        surface.invoke(
            owner.clone(),
            ProductSurfaceInvokeRequest {
                operation_id: CapabilityId::new(crate::reborn_services::SUBMIT_TURN_COMMAND_ID)
                    .unwrap(),
                input: json!({"thread_id": thread.as_str(), "client_action_id": "act-1",
                              "content": "go"}),
                activity_id: ActivityId::new(),
            },
        )
    };
    let first = submit().await.unwrap().output;
    let again = submit().await.unwrap().output;
    assert_eq!(first["delivery"], "steered", "{first}");
    assert_eq!(first["steer_id"], again["steer_id"], "{again}");
    assert_eq!(cli.taken.lock().unwrap().len(), 1, "a retry steered again");
    let steer_id = first["steer_id"].as_str().unwrap().to_string();

    let page = surface
        .query(
            owner.clone(),
            ProductSurfaceQueryRequest {
                view_id: crate::reborn_services::TIMELINE_VIEW.id.to_string(),
                input: json!({"thread_id": thread.as_str(), "limit": 50}),
                cursor: None,
                limit: None,
            },
        )
        .await
        .unwrap();
    let rows = page.items[0]["messages"].as_array().unwrap().clone();
    assert!(
        rows[0].get("steer").is_none(),
        "the opening prompt is not a steer"
    );
    assert_eq!(rows[1]["steer"]["id"], steer_id.as_str());
    let typed: crate::reborn_services::RebornTimelineResponse =
        serde_json::from_value(page.items[0].clone()).unwrap();
    assert_eq!(typed.steer_marks.len(), 1);
    assert_eq!(
        typed.steer_marks[0].message_id,
        rows[1]["message_id"].as_str().unwrap()
    );
    assert_eq!(
        typed.steer_marks[0].steer.as_ref().unwrap().id,
        steer_id.as_str()
    );
}

/// The queue route takes files and Send now (the desktop app's queue):
/// a queued message with an attachment lands the file and names it in the
/// queued text; `send_now` steers it into the running turn once, and a
/// second `send_now` or a `remove` of it answers `not_queued` instead of a
/// silent success. A queued message is prepared when it is queued, as a
/// send is: the queue shows what was typed, the runtime gets its @-mentions
/// expanded, and files are read only inside the folders the sender grants.
#[tokio::test]
async fn queue_route_takes_files_and_sends_one_item_now_once() {
    use base64::Engine as _;
    use ironclaw_orchestrator::model::now_ms;

    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let thread = ThreadId::new("cli-queue").unwrap();
    let owner = caller("owner");
    // An agent id on the record: a thread the orchestrator alone knows
    // reads through its own header (`bare_timeline`) for its scope only.
    let mut thread_scope = scope_of(&owner);
    thread_scope.agent_id = Some(AgentId::new("agent").unwrap());
    let record = ThreadRecord::new(
        thread.clone(),
        thread_scope,
        RuntimeId::new("claude-cli").unwrap(),
    );
    engine.store().ensure_thread(&record).await.unwrap();
    engine
        .store()
        .set_turn_running(&thread, Some("r1"), now_ms())
        .await
        .unwrap();
    let steering = Arc::new(Steering {
        steers: true,
        taken: Default::default(),
    });
    engine.register_runtime(steering.clone());
    let home = tempfile::tempdir().unwrap();
    let surface = OrchestratedProductSurface::new(Arc::new(SessionInner), engine.clone(), None)
        .with_home(super::profiles::ProfileHome::new(home.path().to_path_buf()));
    let mutate_as = |who: ProductSurfaceCaller, input: serde_json::Value| {
        surface.invoke(
            who,
            ProductSurfaceInvokeRequest {
                operation_id: CapabilityId::new(
                    ironclaw_product_contracts::orchestration::ORCHESTRATOR_QUEUE_MUTATE_COMMAND_ID,
                )
                .unwrap(),
                input,
                activity_id: ActivityId::new(),
            },
        )
    };
    let mutate = |input: serde_json::Value| mutate_as(owner.clone(), input);
    let data = base64::engine::general_purpose::STANDARD.encode(b"hello notes");
    let out = mutate(json!({"thread_id": thread.as_str(), "action": "add",
        "text": "read the notes",
        "attachments": [{"mime_type": "text/plain", "filename": "notes.txt", "data_base64": data}]}))
    .await
    .unwrap()
    .output;
    let item = out["queuedId"].as_str().unwrap().to_string();
    let queued = out["items"][0]["text"].as_str().unwrap();
    assert!(queued.starts_with("read the notes"), "{queued}");
    assert!(queued.contains("notes.txt"), "the file is named: {queued}");

    let sent = mutate(json!({"thread_id": thread.as_str(), "action": "send_now", "item_id": item}))
        .await
        .unwrap()
        .output;
    assert_eq!(sent["delivery"], "steered", "{sent}");
    assert_eq!(steering.taken.lock().unwrap().len(), 1);
    for action in ["send_now", "remove"] {
        let again =
            mutate(json!({"thread_id": thread.as_str(), "action": action, "item_id": item}))
                .await
                .unwrap()
                .output;
        assert_eq!(again["error"], "not_queued", "{action}: {again}");
    }
    assert_eq!(steering.taken.lock().unwrap().len(), 1, "delivered once");

    // A queued message's @-mentions go out expanded, prepared with the
    // folders the sender grants, as a send's are.
    use ironclaw_orchestrator::profiles::{ProfileOwner, parse_profile_slug};
    use ironclaw_product_contracts::mention::{MentionUri, strip_mention_context};
    use ironclaw_product_contracts::profiles::ProfileSettings;
    let project = dir.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("plan.md"), "THE-PLAN").unwrap();
    engine
        .store()
        .create_profile(
            &ProfileOwner::from(&scope_of(&owner)),
            &parse_profile_slug("research").unwrap(),
            &ProfileSettings {
                display_name: "Research".into(),
                ..ProfileSettings::default()
            },
        )
        .await
        .unwrap();
    let typed = format!(
        "follow {} with {}",
        MentionUri::File {
            path: project.join("plan.md").to_string_lossy().into_owned(),
            line_range: None,
        }
        .to_link("plan.md"),
        MentionUri::Profile {
            id: "research".into()
        }
        .to_link("Research"),
    );
    // The same user in another project's scope does not read this thread
    // (its session timeline), so nothing expands for it, as on a send.
    let elsewhere = ProductSurfaceCaller::new(
        TenantId::new("t").unwrap(),
        UserId::new("owner").unwrap(),
        None,
        Some(ironclaw_host_api::ids::ProjectId::new("other").unwrap()),
    );
    let granted_roots = vec![project.to_string_lossy().into_owned()];
    let mut sent = Vec::new();
    for (who, roots) in [
        (owner.clone(), granted_roots.clone()),
        (owner.clone(), Vec::new()),
        (elsewhere, granted_roots),
    ] {
        let out = mutate_as(
            who,
            json!({"thread_id": thread.as_str(), "action": "add",
            "text": typed, "mention_roots": roots}),
        )
        .await
        .unwrap()
        .output;
        let item = out["queuedId"].as_str().unwrap().to_string();
        let shown = out["items"].as_array().unwrap().last().unwrap()["text"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(shown, typed, "the queue shows what was typed");
        mutate(json!({"thread_id": thread.as_str(), "action": "send_now", "item_id": item}))
            .await
            .unwrap();
        sent.push(steering.taken.lock().unwrap().last().unwrap().clone());
    }
    let granted = &sent[0];
    assert_eq!(strip_mention_context(granted), typed);
    assert!(
        granted.contains("- `research`: start a subagent on it"),
        "{granted}"
    );
    assert!(
        granted
            .replace('\\', "/")
            .contains("/project/plan.md (8 bytes). Read it from disk."),
        "{granted}"
    );
    // No folder granted: the file is not read, as on a send.
    let ungranted = &sent[1];
    assert!(ungranted.contains("- `research`:"), "{ungranted}");
    assert!(
        !ungranted.contains("(8 bytes)") && ungranted.contains("not expanded"),
        "{ungranted}"
    );
    assert_eq!(&sent[2], &typed, "another scope expands nothing");
}

/// IronClaw's own surface creating session threads, as `POST /threads` does.
struct CreatesThreads;

#[async_trait]
impl ProductSurface for CreatesThreads {
    async fn invoke(
        &self,
        _: ProductSurfaceCaller,
        request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        if request.operation_id.as_str() != crate::reborn_services::CREATE_THREAD_COMMAND_ID {
            return Err(ProductSurfaceError::not_found());
        }
        Ok(ProductSurfaceInvokeResponse {
            output: json!({"thread": {"thread_id": "plain-new-thread"}}),
        })
    }
    async fn query(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }
    async fn stream_events(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }
}

/// A signed-in CLI runtime whose catalog lists its own provider and which
/// opens a session per thread.
struct SignedInCli;

#[async_trait]
impl TurnRuntime for SignedInCli {
    fn id(&self) -> RuntimeId {
        RuntimeId::new("claude-cli").unwrap()
    }
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities::default()
    }
    async fn create_thread(&self, request: CreateThread) -> Result<CreatedThread, RuntimeError> {
        Ok(CreatedThread {
            thread_id: ThreadId::new("native-thread").unwrap(),
            native_session_id: Some("session-1".into()),
            provider: request.provider,
            model: request.model,
        })
    }
    async fn start_turn(
        &self,
        _: &ThreadRecord,
        _: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        Err(RuntimeError::Unsupported("turns"))
    }
    async fn steer(
        &self,
        _: &ThreadRecord,
        _: &str,
        _: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        Err(RuntimeError::Unsupported("steer"))
    }
    async fn cancel(&self, _: &ThreadRecord, _: &str) -> Result<(), RuntimeError> {
        Ok(())
    }
    async fn history(
        &self,
        _: &ThreadRecord,
        _: usize,
    ) -> Result<Vec<HistoryMessage>, RuntimeError> {
        Ok(Vec::new())
    }
    async fn catalog(
        &self,
        _: &ironclaw_orchestrator::model::ThreadScope,
    ) -> Result<Vec<ironclaw_orchestrator::runtime::CatalogProvider>, RuntimeError> {
        Ok(vec![ironclaw_orchestrator::runtime::CatalogProvider {
            provider: "claude-cli".into(),
            name: "Claude Code".into(),
            authenticated: true,
            current: false,
            models: vec!["claude-opus-5-5".into()],
            efforts: Vec::new(),
            model_efforts: Default::default(),
            brand: None,
            launch: None,
        }])
    }
}

/// Regression (live, 2026-12-01): `POST /threads` made a thread on
/// IronClaw's loop with no route while the person's default profile runs on
/// the Claude CLI. The first message then carried `claude-cli` to the loop as
/// an LLM provider, which the catalog does not know, and the run retried
/// forever. A thread created without a route starts on the default
/// profile's provider and model — the same pick the new-thread screen shows
/// and `POST /profiles/{id}/threads` binds.
#[tokio::test]
async fn a_plain_new_thread_starts_on_the_default_profiles_route() {
    use ironclaw_orchestrator::profiles::{ProfileOwner, default_profile_id};

    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    engine.register_runtime(Arc::new(SignedInCli));
    let owner = ProductSurfaceCaller::new(
        TenantId::new("t").unwrap(),
        UserId::new("owner").unwrap(),
        Some(AgentId::new("agent").unwrap()),
        None,
    );
    let profile_owner = ProfileOwner::from(&scope_of(&owner));
    let default = default_profile_id().unwrap();
    engine
        .store()
        .ensure_default_profile(&profile_owner)
        .await
        .unwrap();
    let mut settings = engine
        .store()
        .profile(&profile_owner, &default, false)
        .await
        .unwrap()
        .expect("default profile")
        .settings;
    settings.default_provider = Some("claude-cli".into());
    settings.default_model = Some("claude-opus-5-5".into());
    engine
        .store()
        .update_profile(&profile_owner, &default, &settings)
        .await
        .unwrap();
    let surface = OrchestratedProductSurface::new(Arc::new(CreatesThreads), engine.clone(), None);

    surface
        .invoke(
            owner,
            ProductSurfaceInvokeRequest {
                operation_id: CapabilityId::new(crate::reborn_services::CREATE_THREAD_COMMAND_ID)
                    .unwrap(),
                input: json!({}),
                activity_id: ActivityId::new(),
            },
        )
        .await
        .unwrap();

    let thread = engine
        .store()
        .thread(&ThreadId::new("plain-new-thread").unwrap())
        .await
        .unwrap()
        .expect("the new thread is registered");
    assert_eq!(thread.runtime_id.as_str(), "claude-cli");
    assert_eq!(thread.provider.as_deref(), Some("claude-cli"));
    assert_eq!(thread.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(thread.native_session_id.as_deref(), Some("session-1"));
    // A pick made after creation survives the bind running again (a
    // replayed create, or the first message's bind).
    engine
        .store()
        .set_thread_route(
            &ThreadId::new("plain-new-thread").unwrap(),
            Some("claude-cli"),
            Some("claude-sonnet-5-5"),
            None,
        )
        .await
        .unwrap();
    assert!(
        !engine
            .bind_thread_profile_route(&ThreadId::new("plain-new-thread").unwrap())
            .await
            .unwrap()
    );
    let kept = engine
        .store()
        .thread(&ThreadId::new("plain-new-thread").unwrap())
        .await
        .unwrap()
        .expect("thread");
    assert_eq!(kept.model.as_deref(), Some("claude-sonnet-5-5"));
}

/// An unauthenticated runtime (like `ironclaw` on a computer whose ChatGPT /
/// OpenAI Codex account is not signed in).
struct SignedOutIronclaw;

#[async_trait]
impl TurnRuntime for SignedOutIronclaw {
    fn id(&self) -> RuntimeId {
        RuntimeId::new("ironclaw").unwrap()
    }
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities::default()
    }
    async fn create_thread(&self, _: CreateThread) -> Result<CreatedThread, RuntimeError> {
        Err(RuntimeError::Unsupported("create"))
    }
    async fn start_turn(
        &self,
        _: &ThreadRecord,
        _: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        Err(RuntimeError::Unsupported("turns"))
    }
    async fn steer(
        &self,
        _: &ThreadRecord,
        _: &str,
        _: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        Err(RuntimeError::Unsupported("steer"))
    }
    async fn cancel(&self, _: &ThreadRecord, _: &str) -> Result<(), RuntimeError> {
        Ok(())
    }
    async fn history(
        &self,
        _: &ThreadRecord,
        _: usize,
    ) -> Result<Vec<HistoryMessage>, RuntimeError> {
        Ok(Vec::new())
    }
    async fn catalog(
        &self,
        _: &ironclaw_orchestrator::model::ThreadScope,
    ) -> Result<Vec<ironclaw_orchestrator::runtime::CatalogProvider>, RuntimeError> {
        Ok(vec![ironclaw_orchestrator::runtime::CatalogProvider {
            provider: "ironclaw".into(),
            name: "ChatGPT".into(),
            authenticated: false,
            current: false,
            models: vec!["gpt-6.1-sol".into()],
            efforts: Vec::new(),
            model_efforts: Default::default(),
            brand: None,
            launch: None,
        }])
    }
}

/// Regression (live, 2026-12-16): starting a new thread in a synced profile
/// whose default provider is not authenticated on this computer (e.g.
/// `avallon-case` defaulting to `ironclaw` on Fedora) failed at
/// `profiles.thread_create` before the client could apply its picked model
/// (`claude-cli` / `claude-opus-5-5`), blocking the profile and stranding an
/// orphan thread. Thread creation must succeed so `/route` can immediately
/// bind the picked provider.
#[tokio::test]
async fn profile_thread_create_succeeds_when_default_provider_is_unauthenticated() {
    use ironclaw_orchestrator::profiles::{ProfileOwner, parse_profile_slug};
    use ironclaw_product_contracts::profiles::{PROFILE_THREAD_CREATE_COMMAND_ID, ProfileSettings};

    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    engine.register_runtime(Arc::new(SignedOutIronclaw));
    engine.register_runtime(Arc::new(SignedInCli));
    let owner = ProductSurfaceCaller::new(
        TenantId::new("t").unwrap(),
        UserId::new("owner").unwrap(),
        Some(AgentId::new("agent").unwrap()),
        None,
    );
    let profile_owner = ProfileOwner::from(&scope_of(&owner));
    let slug = parse_profile_slug("avallon-case").unwrap();
    let settings = ProfileSettings {
        display_name: "Avallon Case".into(),
        default_provider: Some("ironclaw".into()),
        default_model: Some("gpt-6.1-sol".into()),
        ..ProfileSettings::default()
    };
    let created = engine.store();
    let created = created.create_profile(&profile_owner, &slug, &settings);
    created.await.unwrap();
    let surface = OrchestratedProductSurface::new(Arc::new(CreatesThreads), engine.clone(), None);

    let out = surface
        .invoke(
            owner,
            ProductSurfaceInvokeRequest {
                operation_id: CapabilityId::new(PROFILE_THREAD_CREATE_COMMAND_ID).unwrap(),
                input: json!({"profile_id": "avallon-case"}),
                activity_id: ActivityId::new(),
            },
        )
        .await
        .unwrap()
        .output;

    assert_eq!(out["thread_id"], "plain-new-thread", "{out}");
    assert_eq!(out["profile_id"], "avallon-case", "{out}");
    let thread_id = ThreadId::new("plain-new-thread").unwrap();
    let profile = engine
        .store()
        .thread_profile(&thread_id)
        .await
        .unwrap()
        .expect("thread stays attached to its profile");
    assert_eq!(profile.profile_id.as_str(), "avallon-case");
}

/// IronClaw's own surface as it is for a thread born on a CLI: no
/// conversation under that id until one is created with it, so the
/// timeline (and a submit) answers 404 before then.
#[derive(Default)]
struct KnowsCreatedThreads {
    created: std::sync::Mutex<Vec<String>>,
    action_ids: std::sync::Mutex<Vec<String>>,
}

#[async_trait]
impl ProductSurface for KnowsCreatedThreads {
    async fn invoke(
        &self,
        _: ProductSurfaceCaller,
        request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        if request.operation_id.as_str() != crate::reborn_services::CREATE_THREAD_COMMAND_ID {
            return Err(ProductSurfaceError::not_found());
        }
        let Some(id) = request.input["requested_thread_id"].as_str() else {
            return Err(ProductSurfaceError::not_found());
        };
        self.created.lock().unwrap().push(id.to_string());
        if let Some(action) = request.input["client_action_id"].as_str() {
            self.action_ids.lock().unwrap().push(action.to_string());
        }
        Ok(ProductSurfaceInvokeResponse {
            output: json!({"thread": session_thread(id)}),
        })
    }
    async fn query(
        &self,
        _: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        let id = request.input["thread_id"].as_str().unwrap_or_default();
        if request.view_id != crate::reborn_services::TIMELINE_VIEW.id
            || !self.created.lock().unwrap().iter().any(|c| c == id)
        {
            return Err(ProductSurfaceError::not_found());
        }
        let page = json!({"thread": session_thread(id), "messages": [], "summary_artifacts": []});
        Ok(serde_json::from_value(json!({"items": [page]})).unwrap())
    }
    async fn stream_events(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }
}

/// The IronClaw thread record [`KnowsCreatedThreads`] answers with.
fn session_thread(id: &str) -> serde_json::Value {
    json!({
        "scope": {"tenant_id": "t", "agent_id": "a", "owner_user_id": "owner"},
        "thread_id": id, "created_by_actor_id": "owner",
        "title": null, "metadata_json": null,
    })
}

/// Regression (live, 2026-12-02): switching a used Claude CLI or
/// Antigravity thread (a delegated child or a main thread) to an API model
/// — IronClaw's loop — answered "Not found (HTTP 404)": the loop had no
/// conversation under the CLI thread's id. The switch now creates it there
/// under that same id, and the thread moves onto the loop.
#[tokio::test]
async fn a_used_cli_thread_switches_onto_the_loop() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let inner = Arc::new(KnowsCreatedThreads::default());
    engine.register_runtime(Arc::new(
        super::runtime::AgentLoopRuntime::new(inner.clone(), None, None).unwrap(),
    ));
    engine.register_runtime(Arc::new(SignedInCli));
    let owner = caller("owner");
    let thread = ThreadId::new("cli-born-thread").unwrap();
    engine
        .store()
        .ensure_thread(&ThreadRecord::new(
            thread.clone(),
            scope_of(&owner),
            RuntimeId::new("claude-cli").unwrap(),
        ))
        .await
        .unwrap();
    engine.on_user_prompt(&thread).await.unwrap();
    let surface = OrchestratedProductSurface::new(inner.clone(), engine.clone(), None);

    let out = surface
        .invoke(
            owner,
            ProductSurfaceInvokeRequest {
                operation_id: CapabilityId::new(
                    ironclaw_product_contracts::orchestration::ORCHESTRATOR_ROUTE_COMMAND_ID,
                )
                .unwrap(),
                input: json!({"thread_id": "cli-born-thread", "model": "default"}),
                activity_id: ActivityId::new(),
            },
        )
        .await
        .expect("the switch is not a 404")
        .output;

    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["moved"], "switched", "{out}");
    assert_eq!(*inner.created.lock().unwrap(), ["cli-born-thread"]);
    // Hashed, so an id already at the limit still makes a valid action id.
    let actions = inner.action_ids.lock().unwrap().clone();
    assert_eq!(actions.len(), 1);
    assert!(actions[0].starts_with("adopt:") && actions[0].len() == "adopt:".len() + 36);
    let moved = engine.store().thread(&thread).await.unwrap().unwrap();
    assert_eq!(moved.runtime_id.as_str(), "ironclaw");
}

/// A live CLI stream that fell behind the bridge sends a fresh snapshot,
/// then nothing older than it: replaying frames from before the snapshot
/// (an earlier `running`) would undo the ended run it reports.
#[tokio::test]
async fn a_lagging_live_stream_replays_nothing_older_than_its_snapshot() {
    let bridge = CliBridge::new(Duration::from_secs(10));
    let thread = ThreadId::new("thread-lag").unwrap();
    let run = &uuid::Uuid::new_v4().to_string();
    bridge.turn_started(&thread, run);
    let (_dir, _db, engine, ..) = super::mission_tests::setup().await;
    let store = engine.store().clone();
    let stream = super::external::live_stream(store, Arc::clone(&bridge), thread.clone());
    let stream = stream.await.unwrap();
    let live = stream.subscription.expect("live subscription");
    // Overflow the bridge's buffer before the stream reads a frame.
    for i in 0..400 {
        bridge.tool_observed(&thread, run, "shell", Some("ls"), &format!("c{i}"));
    }
    bridge.turn_ended(&thread, run, "failed", Some("rate limited"));

    let snapshot = tokio::time::timeout(Duration::from_secs(5), live.next())
        .await
        .expect("a frame in time")
        .expect("a frame")
        .unwrap();
    let text = serde_json::to_string(&snapshot.events).unwrap();
    assert!(
        text.contains("\"failed\""),
        "the lag snapshot reports the end: {text}"
    );
    let later = tokio::time::timeout(Duration::from_millis(100), live.next()).await;
    assert!(
        later.is_err(),
        "nothing from before the snapshot follows it: {:?}",
        later.map(|f| f.map(|r| r.map(|r| r.events)))
    );
}
