//! `ask_user` of a coding agent, from its call to the person's answer, over
//! the real route, bridge and product surface.

use std::sync::Mutex;
use std::time::Duration;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::cli_approvals::CliApprovalDecision;
use ironclaw_orchestrator::model::RuntimeId;
use ironclaw_orchestrator::runtime::{
    CreateThread, CreatedThread, HistoryMessage, RuntimeCapabilities, RuntimeError, SteerHow,
    SteerOutcome, TurnAdmission, TurnInput, TurnRuntime,
};
use ironclaw_product_contracts::inbound_requests::ProductResolveGateRequest;
use ironclaw_product_contracts::inbox::InboxAction;
use ironclaw_product_contracts::mission::{AttentionItem, AttentionKind};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceError, ProductSurfaceInvokeRequest,
};

use super::super::cli_manager_bridge::tests::Route;
use super::super::mission_tests::{FakeInner, caller, query_map, scope, setup};
use super::super::surface::OrchestratedProductSurface;
use super::*;
use crate::reborn_services::{RESOLVE_GATE_COMMAND, SUBMIT_TURN_COMMAND};

/// The CLI behind the thread: what each turn was begun with.
#[derive(Default)]
struct Cli(Mutex<Vec<String>>);

#[async_trait]
impl TurnRuntime for Cli {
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
        input: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        self.0.lock().unwrap().push(input.text);
        Ok(TurnAdmission::Started {
            run_id: Some("r2".into()),
        })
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
}

struct Asked {
    cli: Arc<Cli>,
    _dir: tempfile::TempDir,
    route: Arc<Route>,
    surface: OrchestratedProductSurface,
    thread: ThreadId,
}

/// An agent whose questions wait `waits` before they are parked.
async fn agent(waits: Duration) -> Asked {
    let (dir, _db, engine, _catalog, _hints, _surface) = setup().await;
    let thread = ThreadId::new("poster").unwrap();
    let runtime = RuntimeId::new("claude-cli").unwrap();
    let record = ThreadRecord::new(thread.clone(), scope(), runtime);
    engine.store().ensure_thread(&record).await.unwrap();
    let bridge = CliBridge::new(Duration::from_secs(20));
    bridge.record_to(engine.store().clone());
    let cli = Arc::new(Cli::default());
    engine.register_runtime(cli.clone());
    register(&bridge, &engine, Some(waits));
    bridge.turn_started(&thread, "r");
    let surface = OrchestratedProductSurface::new(
        Arc::new(FakeInner::default()),
        Arc::clone(&engine),
        Some(Arc::clone(&bridge)),
    );
    Asked {
        cli,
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
        let answer = answer.map(|a| json!({"values": {field: [a]}}));
        self.resolve_with(item, resolution, answer.unwrap_or(Value::Null))
            .await
    }

    async fn resolve_with(
        &self,
        item: &AttentionItem,
        resolution: &str,
        answer: Value,
    ) -> Result<(), ProductSurfaceError> {
        let request = ProductResolveGateRequest {
            client_action_id: Some("press".into()),
            thread_id: Some(item.thread_id.clone()),
            run_id: item.run_id.clone(),
            gate_ref: Some(item.source_ref.clone()),
            resolution: Some(resolution.into()),
            answer: serde_json::from_value(answer).unwrap(),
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
    let asked = agent(Duration::from_secs(20)).await;
    let (store, now) = (
        asked.route.engine.store(),
        ironclaw_orchestrator::model::now_ms(),
    );
    let running = store.set_turn_running(&asked.thread, Some("r"), now);
    running.await.unwrap();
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
    let asked = agent(Duration::from_secs(20)).await;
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

/// An agent that waits costs, and no process survives the night: the question
/// does, and its answer begins the agent's next turn.
#[tokio::test]
async fn a_question_that_takes_long_outlives_the_turn_that_asked_it() {
    let asked = agent(Duration::from_millis(40)).await;
    let store = asked.route.engine.store();
    let (failed, output) = asked.ask(photo()).await.unwrap();
    assert!(!failed && output["answered"] == json!(false));
    let told = output["message"].as_str().unwrap();
    assert!(told.contains("End your turn now"), "{told}");
    asked
        .route
        .bridge
        .turn_ended(&asked.thread, "r", "completed", None);

    // A restart closes what a process waited with, and leaves this one.
    let runtime = RuntimeId::new("ironclaw").unwrap();
    store.migrate(&runtime).await.unwrap();
    let item = asked.waits().await;
    assert_eq!(item.kind, AttentionKind::Question);
    assert_eq!(item.choices.len(), 2);

    // Put away it asks nothing; taken out again it does.
    let owner = ironclaw_orchestrator::profiles::ProfileOwner::from(&scope());
    let mark = async |action| {
        let now = ironclaw_orchestrator::model::now_ms() + 60_000;
        let marked = store.inbox_mark(&owner, &asked.thread, action, None, now);
        marked.await.unwrap();
    };
    mark(InboxAction::Settle).await;
    assert!(query_map(&asked.surface).await.attention.is_empty());
    mark(InboxAction::Unsettle).await;
    assert_eq!(asked.waits().await.source_ref, item.source_ref);

    // An answer that does not fit begins nothing.
    let two = json!({"values": {"q1": ["The seedlings", "The market at noon"]}});
    assert!(asked.resolve_with(&item, "answered", two).await.is_err());
    for _ in 0..2 {
        let pressed = asked
            .resolve(&item, "answered", Some("The seedlings"))
            .await;
        // The second press finds it answered.
        pressed.ok();
    }
    let begun = asked.cli.0.lock().unwrap().clone();
    assert_eq!(begun, ["Which photo goes on the poster?\nThe seedlings"]);
    let map = query_map(&asked.surface).await;
    assert!(map.attention.is_empty());
    let kept = store.decisions(&owner, None, 0, 9).await.unwrap();
    assert_eq!(kept[0].answer, "The seedlings");
}

/// Words sent to the thread answer what it still asks, and a helper asks the
/// agent it works for.
#[tokio::test]
async fn words_answer_a_parked_question_and_a_helper_does_not_ask() {
    let asked = agent(Duration::from_millis(40)).await;
    let store = asked.route.engine.store();
    asked.ask(photo()).await.unwrap();
    asked
        .route
        .bridge
        .turn_ended(&asked.thread, "r", "completed", None);
    let open = store.open_questions(&asked.thread).await.unwrap();
    assert_eq!(open.len(), 1);
    let request = ProductSurfaceInvokeRequest {
        operation_id: SUBMIT_TURN_COMMAND.capability_id().unwrap(),
        input: json!({"client_action_id": "words", "thread_id": asked.thread.as_str(),
            "content": "Neither: use the greenhouse."}),
        activity_id: ironclaw_host_api::ids::ActivityId::new(),
    };
    asked.surface.invoke(caller(), request).await.unwrap();
    let begun = asked.cli.0.lock().unwrap().clone();
    assert_eq!(begun, ["Neither: use the greenhouse."]);
    assert!(
        store
            .open_questions(&asked.thread)
            .await
            .unwrap()
            .is_empty()
    );
}
