//! `zlo_cli_manager` / `zlo_cli_manager_change` through the bridge's MCP
//! route with a real engine and a signed-in CLI runtime.

use std::time::Duration;

use ironclaw_cli_providers::bridge::serve_mcp;
use ironclaw_host_api::ids::{TenantId, UserId};
use ironclaw_orchestrator::model::{RuntimeId, ThreadScope};
use ironclaw_orchestrator::runtime::{
    CatalogProvider, CreateThread, CreatedThread, HistoryMessage, RuntimeCapabilities,
    RuntimeError, SteerHow, SteerOutcome, TurnAdmission, TurnInput, TurnRuntime,
};

use super::*;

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
    async fn catalog(&self, _: &ThreadScope) -> Result<Vec<CatalogProvider>, RuntimeError> {
        Ok(vec![CatalogProvider {
            provider: "claude-cli".into(),
            name: "Claude Code".into(),
            authenticated: true,
            current: false,
            models: vec!["claude-opus-5-5".into()],
            efforts: vec!["low".into(), "high".into()],
            model_efforts: Default::default(),
            brand: None,
            launch: None,
        }])
    }
}

fn scope(user: &str) -> ThreadScope {
    ThreadScope {
        tenant_id: TenantId::new("t").unwrap(),
        user_id: UserId::new(user).unwrap(),
        agent_id: None,
        project_id: None,
    }
}

pub(crate) async fn engine() -> (tempfile::TempDir, Arc<Engine>) {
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
    (dir, engine)
}

pub(crate) async fn thread(engine: &Engine, id: &str, user: &str) -> ThreadId {
    let thread = ThreadId::new(id).unwrap();
    let mut record = ThreadRecord::new(
        thread.clone(),
        scope(user),
        RuntimeId::new("claude-cli").unwrap(),
    );
    record.provider = Some("claude-cli".into());
    record.model = Some("claude-opus-5-5".into());
    engine.store().ensure_thread(&record).await.unwrap();
    thread
}

/// Calls the route as the CLI session of `thread`, answering the tool result.
pub(crate) struct Route {
    pub(crate) bridge: Arc<CliBridge>,
    pub(crate) engine: Arc<Engine>,
    auth: String,
}

impl Route {
    pub(crate) fn new(bridge: Arc<CliBridge>, engine: Arc<Engine>, thread: &ThreadId) -> Self {
        let token = bridge.mint_token(
            SessionGrant {
                thread_id: thread.clone(),
                run_id: "r".into(),
            },
            Duration::from_secs(60),
        );
        Self {
            bridge,
            engine,
            auth: format!("Bearer {token}"),
        }
    }

    pub(crate) async fn send(&self, body: Value) -> Value {
        serve_mcp(
            &self.bridge,
            &self.engine,
            true,
            Some(&self.auth),
            body.to_string().as_bytes(),
        )
        .await
        .unwrap()
        .unwrap()
    }

    pub(crate) async fn names(&self) -> Vec<String> {
        let list = self
            .send(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
            .await;
        list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_string))
            .collect()
    }

    /// `(isError, parsed text)` of one call.
    pub(crate) async fn call(&self, name: &str, arguments: Value) -> (bool, Value) {
        let answer = self
            .send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {"name": name, "arguments": arguments}}))
            .await;
        let result = &answer["result"];
        let text = result["content"][0]["text"].as_str().unwrap();
        (
            result["isError"].as_bool().unwrap(),
            serde_json::from_str(text).unwrap(),
        )
    }
}

async fn route() -> (tempfile::TempDir, Route, ThreadId) {
    let (dir, engine) = engine().await;
    let id = thread(&engine, "thread-a", "u").await;
    let bridge = CliBridge::new(Duration::from_secs(10));
    register_cli_manager_bridge_tool(&bridge, &engine);
    (dir, Route::new(bridge, engine, &id), id)
}

#[tokio::test]
async fn both_tools_are_listed_beside_the_orchestrator_tools() {
    let (_dir, route, _) = route().await;
    let names = route.names().await;
    assert!(
        names.contains(&CLI_MANAGER_TOOL_NAME.to_string()),
        "{names:?}"
    );
    assert!(
        names.contains(&CLI_MANAGER_CHANGE_TOOL_NAME.to_string()),
        "{names:?}"
    );
    assert!(names.iter().any(|n| n.starts_with("t3_")), "{names:?}");
}

#[tokio::test]
async fn list_answers_providers_and_each_supported_cli_program() {
    let (_dir, route, _) = route().await;
    let (error, view) = route
        .call(CLI_MANAGER_TOOL_NAME, json!({"action": "list"}))
        .await;
    assert!(!error, "{view}");
    assert_eq!(view["ok"], json!(true));
    let providers = view["providers"].as_array().unwrap();
    let claude = providers
        .iter()
        .find(|p| p["provider"] == "claude-cli")
        .unwrap();
    assert_eq!(claude["models"], json!(["claude-opus-5-5"]));
    let clis: Vec<&str> = view["binaries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["cli"].as_str().unwrap())
        .collect();
    assert_eq!(clis, ["claude", "codex", "antigravity", "muse"]);
    for binary in view["binaries"].as_array().unwrap() {
        assert_eq!(
            binary["installed"].as_bool().unwrap(),
            !binary["path"].is_null()
        );
    }
}

#[tokio::test]
async fn rescan_answers_the_providers_view_with_what_it_added() {
    let (_dir, route, _) = route().await;
    let (error, view) = route
        .call(CLI_MANAGER_CHANGE_TOOL_NAME, json!({"action": "rescan"}))
        .await;
    assert!(!error, "{view}");
    // No discovery is wired: nothing is added, the view still answers.
    assert_eq!(view["added"], json!(0));
    assert_eq!(view["restartNeeded"], json!([]));
    assert!(
        view["providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["provider"] == "claude-cli")
    );
}

#[tokio::test]
async fn get_route_reads_this_thread_and_refuses_another_owners() {
    let (_dir, route, id) = route().await;
    let (error, view) = route
        .call(CLI_MANAGER_TOOL_NAME, json!({"action": "get_route"}))
        .await;
    assert!(!error, "{view}");
    assert_eq!(view["threadId"], json!(id.as_str()));
    assert_eq!(view["provider"], json!("claude-cli"));
    assert_eq!(view["model"], json!("claude-opus-5-5"));

    thread(&route.engine, "thread-other", "someone-else").await;
    let (error, view) = route
        .call(
            CLI_MANAGER_TOOL_NAME,
            json!({"action": "get_route", "thread_id": "thread-other"}),
        )
        .await;
    assert!(error);
    assert_eq!(view["ok"], json!(false));
    assert_eq!(view["error"], json!("thread_not_found"));
}

#[tokio::test]
async fn set_route_changes_effort_and_reads_back_through_get_route() {
    let (_dir, route, _) = route().await;
    let (error, out) = route
        .call(
            CLI_MANAGER_CHANGE_TOOL_NAME,
            json!({"action": "set_route", "effort": "high"}),
        )
        .await;
    assert!(!error, "{out}");
    assert_eq!(out["effort"], json!("high"));
    let (_, view) = route
        .call(CLI_MANAGER_TOOL_NAME, json!({"action": "get_route"}))
        .await;
    assert_eq!(view["effort"], json!("high"));
}

#[tokio::test]
async fn set_route_refuses_an_unknown_provider_and_another_owners_thread() {
    let (_dir, route, _) = route().await;
    let (error, out) = route
        .call(
            CLI_MANAGER_CHANGE_TOOL_NAME,
            json!({"action": "set_route", "provider": "no-such-cli"}),
        )
        .await;
    assert!(error, "{out}");
    assert_eq!(out["ok"], json!(false));
    assert!(
        out["error"].is_string() && out["message"].is_string(),
        "{out}"
    );

    thread(&route.engine, "thread-other", "someone-else").await;
    let (error, out) = route
        .call(
            CLI_MANAGER_CHANGE_TOOL_NAME,
            json!({"action": "set_route", "thread_id": "thread-other", "effort": "low"}),
        )
        .await;
    assert!(error);
    assert_eq!(out["error"], json!("thread_not_found"));
    let other = route
        .engine
        .store()
        .thread_effort(&ThreadId::new("thread-other").unwrap())
        .await
        .unwrap();
    assert_eq!(other, None, "another owner's thread is untouched");
}

#[tokio::test]
async fn bad_arguments_are_model_visible_errors() {
    let (_dir, route, _) = route().await;
    for (name, arguments, code) in [
        (
            CLI_MANAGER_TOOL_NAME,
            json!({"action": "explode"}),
            "invalid_arguments",
        ),
        (CLI_MANAGER_TOOL_NAME, json!({}), "invalid_arguments"),
        (
            CLI_MANAGER_TOOL_NAME,
            json!({"action": "list", "bogus": 1}),
            "invalid_arguments",
        ),
        (
            CLI_MANAGER_CHANGE_TOOL_NAME,
            json!({"action": "set_route"}),
            "invalid_arguments",
        ),
        // A change through the read-only (never asked) tool is refused.
        (
            CLI_MANAGER_TOOL_NAME,
            json!({"action": "set_route", "effort": "high"}),
            "wrong_tool",
        ),
        (
            CLI_MANAGER_TOOL_NAME,
            json!({"action": "rescan"}),
            "wrong_tool",
        ),
        (
            CLI_MANAGER_CHANGE_TOOL_NAME,
            json!({"action": "list"}),
            "wrong_tool",
        ),
    ] {
        let (error, out) = route.call(name, arguments.clone()).await;
        assert!(error, "{name} {arguments}");
        assert_eq!(out["ok"], json!(false));
        assert_eq!(out["error"], json!(code), "{name} {arguments}: {out}");
    }
    let (_, view) = route
        .call(CLI_MANAGER_TOOL_NAME, json!({"action": "get_route"}))
        .await;
    assert_eq!(
        view["effort"],
        json!(null),
        "the refused change did not land"
    );
}

#[tokio::test]
async fn reads_run_without_asking_and_changes_always_ask() {
    let (_dir, engine) = engine().await;
    let tools = CliManagerBridgeTools {
        engine: Arc::downgrade(&engine),
        home: None,
    };
    let grant = SessionGrant {
        thread_id: ThreadId::new("thread-a").unwrap(),
        run_id: "r".into(),
    };
    assert_eq!(
        tools.call_approval(&grant, CLI_MANAGER_TOOL_NAME).await,
        BridgeCallApproval::Allow
    );
    assert_eq!(
        tools
            .call_approval(&grant, CLI_MANAGER_CHANGE_TOOL_NAME)
            .await,
        BridgeCallApproval::Ask
    );
    assert!(tools.handles(CLI_MANAGER_TOOL_NAME) && tools.handles(CLI_MANAGER_CHANGE_TOOL_NAME));
    assert!(!tools.handles("zlo_cli_manager_other"));
}
