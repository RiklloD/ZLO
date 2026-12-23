//! `ask_user` of a coding agent, from its call to the person's answer, over
//! the real route, bridge and product surface.

use std::time::Duration;

use ironclaw_host_api::agent_plan::QuestionValue;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::cli_approvals::CliApprovalDecision;
use ironclaw_orchestrator::model::RuntimeId;
use ironclaw_product_contracts::inbound_requests::ProductResolveGateRequest;
use ironclaw_product_contracts::mission::{AttentionItem, AttentionKind};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceError, ProductSurfaceInvokeRequest,
};

use super::super::cli_manager_bridge::tests::Route;
use super::super::mission_tests::{FakeInner, caller, query_map, scope, setup};
use super::super::surface::OrchestratedProductSurface;
use super::*;
use crate::reborn_services::RESOLVE_GATE_COMMAND;

struct Asked {
    _dir: tempfile::TempDir,
    route: Arc<Route>,
    surface: OrchestratedProductSurface,
    thread: ThreadId,
}

async fn agent() -> Asked {
    let (dir, _db, engine, _catalog, _hints, _surface) = setup().await;
    let thread = ThreadId::new("poster").unwrap();
    let runtime = RuntimeId::new("claude-cli").unwrap();
    let record = ThreadRecord::new(thread.clone(), scope(), runtime);
    engine.store().ensure_thread(&record).await.unwrap();
    let bridge = CliBridge::new(Duration::from_secs(20));
    bridge.record_to(engine.store().clone());
    register_asking_bridge_tool(&bridge);
    bridge.turn_started(&thread, "r");
    let surface = OrchestratedProductSurface::new(
        Arc::new(FakeInner::default()),
        Arc::clone(&engine),
        Some(Arc::clone(&bridge)),
    );
    Asked {
        _dir: dir,
        route: Arc::new(Route::new(bridge, engine, &thread)),
        surface,
        thread,
    }
}

impl Asked {
    fn ask(&self, arguments: Value) -> tokio::task::JoinHandle<(bool, Value)> {
        let route = Arc::clone(&self.route);
        tokio::spawn(async move { route.call(ASK_USER_TOOL_NAME, arguments).await })
    }

    /// What waits on the person in Mission Control, once something does.
    async fn waits(&self) -> AttentionItem {
        for _ in 0..200 {
            if let Some(item) = query_map(&self.surface).await.attention.pop() {
                return item;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("nothing waits on the person");
    }

    async fn resolve(
        &self,
        item: &AttentionItem,
        resolution: &str,
        answer: Option<&str>,
    ) -> Result<(), ProductSurfaceError> {
        let field = item.question_field_id.clone().unwrap_or_default();
        let request = ProductResolveGateRequest {
            client_action_id: Some("press".into()),
            thread_id: Some(item.thread_id.clone()),
            run_id: item.run_id.clone(),
            gate_ref: Some(item.source_ref.clone()),
            resolution: Some(resolution.into()),
            answer: answer.map(|a| ironclaw_host_api::agent_plan::QuestionAnswer {
                values: [(field, QuestionValue::Choices(vec![a.into()]))].into(),
            }),
            ..ProductResolveGateRequest::default()
        };
        let request = ProductSurfaceInvokeRequest {
            operation_id: RESOLVE_GATE_COMMAND.capability_id().unwrap(),
            input: serde_json::to_value(request).unwrap(),
            activity_id: ironclaw_host_api::ids::ActivityId::new(),
        };
        self.surface.invoke(caller(), request).await.map(|_| ())
    }
}

fn photo() -> Value {
    json!({"questions": [{
        "question": "Which photo goes on the poster?",
        "why": "The market one prints well at A2.",
        "options": [{"label": "The market at noon", "recommended": true}, {"label": "The seedlings"}],
    }]})
}

/// A question of a coding agent was listed as an approval ("Use ask user
/// question?") whose yes told the agent that nobody would answer.
#[tokio::test]
async fn a_coding_agent_asks_and_goes_on_with_the_answer() {
    let asked = agent().await;
    let call = asked.ask(photo());
    let item = asked.waits().await;
    assert_eq!(item.kind, AttentionKind::Question);
    assert_eq!(item.question, "Which photo goes on the poster?");
    assert_eq!(
        item.why.as_deref(),
        Some("The market one prints well at A2.")
    );
    let choices: Vec<_> = item.choices.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(choices, ["The market at noon", "The seedlings"]);
    assert!(item.choices[0].recommended && item.question_open);

    // An older window's yes answers nothing, and the question stays.
    assert!(asked.resolve(&item, "approved", None).await.is_err());
    assert_eq!(asked.waits().await.source_ref, item.source_ref);

    asked
        .resolve(&item, "answered", Some("The seedlings"))
        .await
        .unwrap();
    let (failed, output) = call.await.unwrap();
    assert!(!failed);
    assert_eq!(output["answered"], json!(true));
    assert_eq!(
        output["summary"],
        json!("The user answered:\n- Which photo goes on the poster?: The seedlings")
    );
    let map = query_map(&asked.surface).await;
    assert!(map.attention.is_empty());
    // It is kept beside the work it was asked in.
    let all = map.profiles.iter();
    let mut projects = all.flat_map(|p| p.projects.iter().chain(&p.parked_projects));
    let project = projects.find(|p| p.project_id == "poster").unwrap();
    let decided = &project.decided[0];
    assert_eq!(decided.question, "Which photo goes on the poster?");
    assert_eq!(decided.answer, "The seedlings");
}

/// Nobody is shown a question no agent waits for any more.
#[tokio::test]
async fn a_question_ends_with_the_call_that_asked_it() {
    let asked = agent().await;
    let call = asked.ask(photo());
    asked.waits().await;
    call.abort();
    for _ in 0..200 {
        if query_map(&asked.surface).await.attention.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let store = asked.route.engine.store();
    let rows = store.cli_approvals(&asked.thread).await.unwrap();
    assert_eq!(rows[0].decision, Some(CliApprovalDecision::TurnEnded));

    let (failed, output) = asked.ask(json!({"questions": []})).await.unwrap();
    assert!(failed, "{output}");
}
