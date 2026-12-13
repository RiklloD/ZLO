//! Steers in a CLI thread's timeline: every steer the ledger knows is one
//! user row in the run it steered (FINDINGS 1-4 of the 2026-12-13 chat
//! review).

use std::sync::Arc;

use async_trait::async_trait;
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

/// Stands for IronClaw's own surface: a CLI thread has no session there.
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

/// A Claude-like CLI runtime: it steers, and its journal is whatever the
/// test writes (Claude journals a read steer as a plain prompt row whose id
/// is the steer id, so its reader starts a run there).
struct ClaudeJournal {
    taken: std::sync::Mutex<Vec<String>>,
    journal: std::sync::Mutex<Vec<HistoryMessage>>,
}

#[async_trait]
impl TurnRuntime for ClaudeJournal {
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
            .push(request.id.as_str().to_string());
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
        Ok(self.journal.lock().unwrap().clone())
    }
}

/// Every steer the ledger knows has exactly one user row in the CLI
/// timeline, in the run it steered, placed by its send time: unread and
/// not journaled yet ("waiting to be read", it survives a reload), read
/// but never journaled (a decline at an approval), and journaled by Claude
/// as a plain prompt row under the steer id (kept in the original run, not
/// a run of its own). A steer a Stop left unread is only its notice.
#[tokio::test]
async fn every_ledger_steer_is_one_user_row_in_the_run_it_steered() {
    use ironclaw_orchestrator::model::now_ms;
    use ironclaw_orchestrator::runtime::{SteerId, SteerReadState, TurnEventSink, TurnOutcome};

    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let thread = ThreadId::new("cli-claude-steers").unwrap();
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
    let msg = |role, text: &str, run: &str, at: i64| HistoryMessage {
        role,
        text: text.to_string(),
        tool_calls: Vec::new(),
        run_id: Some(run.to_string()),
        hidden: false,
        at: Some(at),
        steer_id: None,
    };
    // Work the agent journals later than any send below.
    let later = now_ms() + 3_600_000;
    let cli = Arc::new(ClaudeJournal {
        taken: Default::default(),
        journal: std::sync::Mutex::new(vec![
            msg(HistoryRole::User, "go", "r1", 1_000),
            HistoryMessage {
                tool_calls: vec!["Bash(ls)".into()],
                ..msg(HistoryRole::Assistant, "looking", "r1", 2_000)
            },
            msg(HistoryRole::Assistant, "still looking", "r1", later),
        ]),
    });
    engine.register_runtime(cli.clone());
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
    let rows_of = |rows: &[serde_json::Value], id: &str| -> Vec<usize> {
        rows.iter()
            .enumerate()
            .filter(|(_, r)| r["kind"] == "user" && r["steer"]["id"] == id)
            .map(|(i, _)| i)
            .collect()
    };

    // Unread, not journaled: a waiting row in run r1, by its send time.
    let out = submit("also check clippy").await.unwrap().output;
    assert_eq!(out["delivery"], "steered", "{out}");
    let first = out["steer_id"].as_str().unwrap().to_string();
    let rows = timeline().await;
    let at = rows_of(&rows, &first);
    assert_eq!(at.len(), 1, "{rows:#?}");
    let row = &rows[at[0]];
    assert_eq!(row["content"], "also check clippy");
    assert_eq!(row["steer_id"], first.as_str());
    assert_eq!(row["turn_run_id"], "r1");
    assert_eq!(row["steer"]["waiting_to_be_read"], true);
    assert!(row["created_at"].is_string(), "{row}");
    assert_eq!(rows[at[0] - 1]["kind"], "capability_display_preview");
    assert_eq!(rows[at[0] + 1]["content"], "still looking", "by send time");

    // Read but never journaled (a decline at an approval): still its row.
    let out = submit("no, use rg").await.unwrap().output;
    let second = out["steer_id"].as_str().unwrap().to_string();
    engine
        .steer_updated(
            &thread,
            "r1",
            &SteerId::new(&second).unwrap(),
            SteerReadState::Read,
            now_ms(),
        )
        .await;
    let rows = timeline().await;
    let at = rows_of(&rows, &second);
    assert_eq!(at.len(), 1, "{rows:#?}");
    assert_eq!(rows[at[0]]["steer"]["waiting_to_be_read"], false);

    // Claude journals the first as a prompt row under the steer id, and
    // files the work after it under that id too.
    {
        let mut journal = cli.journal.lock().unwrap();
        journal.push(msg(
            HistoryRole::User,
            "also check clippy",
            &first,
            later + 1,
        ));
        journal.push(msg(
            HistoryRole::Assistant,
            "clippy is clean",
            &first,
            later + 2,
        ));
    }
    engine
        .steer_updated(
            &thread,
            "r1",
            &SteerId::new(&first).unwrap(),
            SteerReadState::Read,
            now_ms(),
        )
        .await;
    let rows = timeline().await;
    let at = rows_of(&rows, &first);
    assert_eq!(at.len(), 1, "one row, the journaled one: {rows:#?}");
    let row = &rows[at[0]];
    assert_eq!(row["turn_run_id"], "r1", "kept in the run it steered");
    assert_eq!(row["steer_id"], first.as_str());
    assert_eq!(row["steer"]["waiting_to_be_read"], false);
    let answer = rows.last().unwrap();
    assert_eq!(answer["content"], "clippy is clean");
    assert_eq!(answer["turn_run_id"], "r1", "the work after it too");
    assert!(answer.get("commentary").is_none(), "the run's answer");
    assert!(
        rows.iter().all(|r| r["turn_run_id"] == "r1"),
        "no run of its own: {rows:#?}"
    );

    // Unread at a Stop: only the notice, no row.
    let out = submit("and the docs").await.unwrap().output;
    let third = out["steer_id"].as_str().unwrap().to_string();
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
    assert!(rows_of(&rows, &third).is_empty(), "{rows:#?}");
    assert!(
        !rows
            .iter()
            .any(|r| r["kind"] == "user" && r["content"] == "and the docs")
    );
    let notices: Vec<_> = rows
        .iter()
        .filter_map(|r| r["steer_notices"].as_array())
        .flatten()
        .collect();
    assert_eq!(notices.len(), 1, "{rows:#?}");
    assert_eq!(notices[0]["steer_id"], third.as_str());
}
