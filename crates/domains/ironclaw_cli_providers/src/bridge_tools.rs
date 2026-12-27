//! Host tools beside the orchestrator's on the loopback MCP route.
//!
//! The route lists and calls `ironclaw_orchestrator::tools::TOOLS`; a host
//! can add more (history search, computer use) through
//! [`BridgeToolProvider`]s. Calls run as the session's thread, exactly like
//! the orchestrator tools: the provider receives the thread record and
//! answers an MCP tool result. Additive: without a provider the route is
//! unchanged.
//!
//! A runtime may build its product surface more than once (the channel host
//! takes its own copy), and every build registers its providers again. A
//! provider that offers a name an earlier one offered replaces it, and
//! `tools/list` never repeats a name: Antigravity refuses to start a session
//! whose MCP servers list one tool name twice.

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::ThreadRecord;
use serde_json::{Value, json};

use crate::bridge::{CliBridge, SessionGrant, handle_mcp};

#[async_trait]
pub trait BridgeToolProvider: Send + Sync {
    /// A stable name for this kind of provider: registering one with the
    /// same id replaces the earlier one even when neither lists a tool yet
    /// (a provider whose tools come and go, like computer use).
    fn provider_id(&self) -> Option<&'static str> {
        None
    }
    /// `{name, description, inputSchema}` entries for `tools/list`, read on
    /// every listing (a CLI lists once per turn).
    fn tools(&self) -> Vec<Value>;
    /// A sentence for the route's MCP `initialize` instructions while this
    /// provider has something to say (the CLI shows server instructions to
    /// its model).
    fn instructions(&self) -> Option<String> {
        None
    }
    /// The entries `tools/list` answers the CLI session of `grant` (one run
    /// of a thread) with: what that CLI's model and its approval prompts
    /// see from now on. A provider whose tools can change underneath
    /// (computer use) takes one snapshot here and binds the session to it.
    /// `thread` is the grant's thread record (its owner's scope), when it
    /// could be read.
    fn tools_for(&self, _grant: &SessionGrant, _thread: Option<&ThreadRecord>) -> Vec<Value> {
        self.tools()
    }
    fn handles(&self, name: &str) -> bool;
    /// This provider's tools are all a thread with only ZLO's own tools may
    /// have ([`ThreadRecord::host_tools_only`]): the route lists and answers
    /// these for it, and refuses every other tool, the orchestrator's too.
    fn serves_closed_threads(&self) -> bool {
        false
    }
    /// How a call of `name` from the CLI session of `grant` is approved,
    /// decided from the provider's own state (never from anything the CLI
    /// sends besides the name). [`BridgeCallApproval::Ask`] (the default)
    /// goes through the CLI's approval gate. May read the person's settings,
    /// so it is awaited where the driver reads the ask (bounded by the
    /// provider).
    async fn call_approval(&self, _grant: &SessionGrant, _name: &str) -> BridgeCallApproval {
        BridgeCallApproval::Ask
    }
    /// The tool result `{content, isError}` for a call as `thread`.
    async fn call(&self, thread: &ThreadRecord, name: &str, arguments: &Value) -> Value;
    /// [`Self::call`] with the run the session token was minted for — the
    /// route's authenticated binding, not the thread's current run. A tool
    /// that acts for the turn (asks the person, dispatches) overrides this.
    async fn call_in_run(
        &self,
        thread: &ThreadRecord,
        _run_id: &str,
        name: &str,
        arguments: &Value,
    ) -> Value {
        self.call(thread, name, arguments).await
    }
}

/// How the CLI's approval gate treats one call of a provider's tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeCallApproval {
    /// The thread's owner (or its profile) decides, as for the CLI's own
    /// tools.
    Ask,
    /// Runs without asking: only for a tool that cannot change anything
    /// (computer use's read-only tools).
    Allow,
    /// Refused at once, without asking anyone, with this reason for the
    /// model (computer use acting on a thread set to read-only, or a tool
    /// the person disabled). A driver whose CLI cannot carry a reason in its
    /// approval reply (Codex) lets the call through so the model reads the
    /// refusal as the tool's result, and holds the refusal for that call
    /// (`CliBridge::hold_decision`): the route answers the call with it,
    /// whatever the state is by then, never calling the provider.
    Refuse(String),
}

/// Bridge tools that hold their own approval gate for the exact call they
/// make (`plugin_call` asks about the plugin tool and its input, `zlo_script`
/// is asked about on the route with its whole program and `zlo_game` with the
/// command it runs, `script_approval`), so a
/// driver that can verify the call reaches ZLO's route lets the outer MCP
/// call through instead of asking twice. Claude can (`--strict-mcp-config`:
/// ZLO's is its only MCP server); so can Antigravity, whose sessions know
/// ZLO's server by a per-runtime random name no other server can borrow.
pub const SELF_GATED_BRIDGE_TOOLS: [&str; 3] = [
    "plugin_call",
    crate::script_approval::SCRIPT_TOOL,
    ironclaw_product_contracts::games::GAME_TOOL,
];

/// Whether the call of `server`'s tool `tool` with `arguments` is asked about
/// by ZLO's own route: one of the self-gated tools, or a schedule that carries
/// a script.
pub fn is_self_gated(server: &str, tool: &str, arguments: &Value) -> bool {
    server == crate::bridge::MCP_SERVER_NAME
        && (SELF_GATED_BRIDGE_TOOLS.contains(&tool)
            || crate::script_approval::carries_program(tool, arguments))
}

/// [`handle_mcp`] plus the bridge's extra tools, when it has any.
pub(crate) async fn handle_with_tools(
    bridge: &CliBridge,
    engine: &Engine,
    grant: &SessionGrant,
    message: &Value,
) -> Option<Value> {
    let mut providers = bridge.tool_providers();
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let name = message["params"]["name"].as_str().unwrap_or("");
    let closed = match engine.store().thread(&grant.thread_id).await {
        Ok(thread) => thread.is_some_and(|t| t.host_tools_only()),
        Err(error) => {
            // Which tools the thread may have is not known: none are given.
            tracing::debug!(%error, "cli bridge: thread lookup failed");
            let id = message.get("id").cloned()?;
            return Some(json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32603, "message": "thread unavailable"}}));
        }
    };
    if closed {
        providers.retain(|provider| provider.serves_closed_threads());
        if method == "tools/call" && !providers.iter().any(|p| p.handles(name)) {
            let id = message.get("id").cloned()?;
            return Some(json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32602, "message": "unknown tool"}}));
        }
    }
    // A program runs, or is stored to run, only once the person has read it,
    // and a game is acted on only once they allowed it.
    if method == "tools/call"
        && let Some(id) = message.get("id")
    {
        let arguments = crate::decision_ledger::call_arguments(message["params"].get("arguments"));
        if let Some(refused) =
            crate::script_approval::refusal(bridge, grant, name, &arguments).await
        {
            return Some(json!({"jsonrpc": "2.0", "id": id, "result": refused}));
        }
    }
    if providers.is_empty() && !closed {
        return handle_mcp(engine, grant, message).await;
    }
    let handler = (method == "tools/call")
        .then(|| providers.iter().find(|provider| provider.handles(name)))
        .flatten();
    if let Some(provider) = handler {
        let id = message.get("id").cloned()?;
        let arguments = crate::decision_ledger::call_arguments(message["params"].get("arguments"));
        // What the driver's ask decided for this very call is binding: a
        // refusal (or, in a session that asks before each call, no decision
        // at all) answers it, and the provider is never reached.
        if let Some(crate::decision_ledger::HeldDecision::Refused(reason)) =
            bridge.decisions.take(grant, name, &arguments)
        {
            let refused = json!({"content": [{"type": "text", "text": reason}], "isError": true});
            return Some(json!({"jsonrpc": "2.0", "id": id, "result": refused}));
        }
        let result = match engine.store().thread(&grant.thread_id).await {
            Ok(Some(thread)) => {
                json!({"jsonrpc": "2.0", "id": id, "result": provider.call_in_run(&thread, &grant.run_id, name, &arguments).await})
            }
            Ok(None) => json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32602, "message": "thread not found"}}),
            Err(error) => {
                tracing::debug!(%error, "cli bridge: thread lookup failed");
                json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32603, "message": "thread unavailable"}})
            }
        };
        return Some(result);
    }
    let mut answer = handle_mcp(engine, grant, message).await?;
    if method == "initialize" {
        let said: Vec<String> = providers
            .iter()
            .filter_map(|provider| provider.instructions())
            .filter(|text| !text.trim().is_empty())
            .collect();
        if !said.is_empty()
            && let Some(result) = answer.get_mut("result").and_then(Value::as_object_mut)
        {
            result.insert("instructions".to_string(), Value::String(said.join("\n\n")));
        }
    }
    if method == "tools/list"
        && let Some(tools) = answer["result"]["tools"].as_array_mut()
    {
        if closed {
            tools.clear();
        }
        let mut seen: std::collections::HashSet<String> = tools
            .iter()
            .filter_map(|tool| tool["name"].as_str().map(str::to_string))
            .collect();
        let thread = match engine.store().thread(&grant.thread_id).await {
            Ok(thread) => thread,
            Err(error) => {
                tracing::debug!(%error, "cli bridge: thread lookup for tools/list failed");
                None
            }
        };
        for provider in &providers {
            for tool in provider.tools_for(grant, thread.as_ref()) {
                let fresh = tool["name"]
                    .as_str()
                    .is_some_and(|name| seen.insert(name.to_string()));
                if fresh {
                    tools.push(tool);
                }
            }
        }
    }
    Some(answer)
}

/// An orchestrator tool's call on the route, run as the session's thread.
pub(crate) async fn call_orchestrator_tool(
    engine: &Engine,
    grant: &SessionGrant,
    params: &Value,
) -> Result<Value, (i64, &'static str)> {
    let name = params["name"].as_str().unwrap_or("");
    if !ironclaw_orchestrator::tools::TOOLS
        .iter()
        .any(|t| t.name == name)
    {
        return Err((-32602, "unknown tool"));
    }
    // The call runs as the CLI thread: its owner's scope and current route.
    let thread = match engine.store().thread(&grant.thread_id).await {
        Ok(Some(thread)) => thread,
        Ok(None) => return Err((-32602, "thread not found")),
        Err(error) => {
            tracing::debug!(%error, "cli bridge: thread lookup failed");
            return Err((-32603, "thread unavailable"));
        }
    };
    let ctx =
        ironclaw_orchestrator::engine::CallContext::as_thread(&thread, Some(grant.run_id.clone()));
    let arguments = match params.get("arguments") {
        Some(Value::Null) | None => json!({}),
        Some(args) => args.clone(),
    };
    let output = engine.call_tool(name, &ctx, &arguments).await;
    let failed = output.get("ok") == Some(&Value::Bool(false));
    Ok(json!({
        "content": [{"type": "text", "text": output.to_string()}],
        "isError": failed,
    }))
}

impl CliBridge {
    /// Add host tools to the MCP route. A call goes to the first provider
    /// that handles its name. A provider offering a name an earlier one
    /// offered replaces that one, so registering again (a second product
    /// surface over the same runtime) never lists a tool twice.
    pub fn add_tool_provider(&self, provider: Arc<dyn BridgeToolProvider>) {
        let names = tool_names(provider.as_ref());
        let id = provider.provider_id();
        let mut providers = self
            .tool_providers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        providers.retain(|existing| {
            let same_kind = id.is_some() && existing.provider_id() == id;
            !same_kind && tool_names(existing.as_ref()).is_disjoint(&names)
        });
        providers.push(provider);
    }

    /// How a call of the route's tool `name` (the MCP tool name, without
    /// the CLI's server prefix) from the CLI session of `grant` is approved:
    /// the provider that handles it says; anything else asks.
    pub(crate) async fn call_approval(
        &self,
        grant: &SessionGrant,
        name: &str,
    ) -> BridgeCallApproval {
        let provider = self
            .tool_providers()
            .into_iter()
            .find(|provider| provider.handles(name));
        match provider {
            Some(provider) => provider.call_approval(grant, name).await,
            None => BridgeCallApproval::Ask,
        }
    }

    /// A driver accepted the CLI's ask about a call of the route's tool
    /// `name` with `arguments` (Codex, whose reply cannot carry a reason)
    /// and decided it so: that call, when it reaches the route, is answered
    /// by this decision (see `decision_ledger`).
    pub(crate) fn hold_decision(
        &self,
        grant: &SessionGrant,
        name: &str,
        arguments: Value,
        decision: crate::decision_ledger::HeldDecision,
    ) {
        self.decisions.hold(grant, name, arguments, decision);
    }

    /// `grant`'s CLI asks before each call of the route (Codex): a
    /// computer-use call of it that no ask decided is refused.
    pub(crate) fn asks_each_call(&self, grant: &SessionGrant) {
        self.decisions.asks_each_call(grant);
    }

    pub(crate) fn tool_providers(&self) -> Vec<Arc<dyn BridgeToolProvider>> {
        self.tool_providers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

fn tool_names(provider: &dyn BridgeToolProvider) -> std::collections::HashSet<String> {
    provider
        .tools()
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_string))
        .collect()
}

/// The server name ZLO's route has inside Codex.
pub const CODEX_ROUTE_NAME: &str = "zlo_bridge";

/// One turn's token for the loopback MCP route, revoked when the turn drops
/// it. For drivers that hand the route to a CLI per turn (Codex).
pub struct TurnMcpToken {
    bridge: Arc<CliBridge>,
    url: String,
    token: String,
}

impl TurnMcpToken {
    /// `None` without a bridge, or before the gateway reported its URL.
    pub fn mint(
        bridge: Option<&Arc<CliBridge>>,
        thread: &ironclaw_host_api::ids::ThreadId,
        run_id: &str,
    ) -> Option<Self> {
        let bridge = bridge?;
        let url = bridge.mcp_url()?.to_string();
        let token = bridge.mint_token(
            SessionGrant {
                thread_id: thread.clone(),
                run_id: run_id.to_string(),
            },
            crate::bridge::SESSION_TOKEN_TTL,
        );
        Some(Self {
            bridge: Arc::clone(bridge),
            url,
            token,
        })
    }

    /// Codex's `config` override for the route: one streamable-HTTP MCP
    /// server under `mcp_servers.<CODEX_ROUTE_NAME>`. Codex merges it into
    /// the person's own config field by field, so it takes a name nobody
    /// configures by hand (an `ironclaw` stdio server would keep its
    /// `command` beside this `url` and Codex would refuse the mix).
    pub fn codex_config(&self) -> Value {
        let mut config = serde_json::Map::new();
        config.insert(
            format!("mcp_servers.{CODEX_ROUTE_NAME}"),
            json!({
                "url": self.url,
                "http_headers": {"Authorization": format!("Bearer {}", self.token)},
                // `ask_user` waits for the person.
                "tool_timeout_sec": crate::bridge::SESSION_TOKEN_TTL.as_secs(),
            }),
        );
        Value::Object(config)
    }
}

impl Drop for TurnMcpToken {
    fn drop(&mut self) {
        self.bridge.revoke_token(&self.token);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
    use ironclaw_orchestrator::model::{RuntimeId, ThreadScope};

    use ironclaw_orchestrator::runtime::RuntimeError;

    use super::*;
    use crate::bridge::{DEFAULT_APPROVAL_TIMEOUT, SESSION_TOKEN_TTL, serve_mcp};

    #[derive(Default)]
    struct Recorder(Mutex<Vec<(String, Value)>>);

    /// Tools and instructions that come and go (computer use while its
    /// engine is installed or removed).
    #[derive(Default)]
    struct ComesAndGoes(Mutex<bool>);

    #[async_trait]
    impl BridgeToolProvider for ComesAndGoes {
        fn provider_id(&self) -> Option<&'static str> {
            Some("comes-and-goes")
        }
        fn tools(&self) -> Vec<Value> {
            if *self.0.lock().unwrap() {
                vec![json!({"name": "computer_use_click", "description": "d", "inputSchema": {}})]
            } else {
                Vec::new()
            }
        }
        fn instructions(&self) -> Option<String> {
            self.0
                .lock()
                .unwrap()
                .then(|| "Start with computer_use_click.".to_string())
        }
        fn handles(&self, name: &str) -> bool {
            *self.0.lock().unwrap() && name == "computer_use_click"
        }
        async fn call(&self, _thread: &ThreadRecord, _name: &str, _arguments: &Value) -> Value {
            json!({"content": [], "isError": false})
        }
    }

    #[async_trait]
    impl BridgeToolProvider for Recorder {
        fn tools(&self) -> Vec<Value> {
            vec![json!({"name": "history_search", "description": "d", "inputSchema": {}})]
        }
        fn handles(&self, name: &str) -> bool {
            name == "history_search"
        }
        async fn call(&self, thread: &ThreadRecord, _name: &str, arguments: &Value) -> Value {
            self.0
                .lock()
                .unwrap()
                .push((thread.thread_id.as_str().to_string(), arguments.clone()));
            json!({"content": [{"type": "text", "text": "ok"}], "isError": false})
        }
    }

    #[tokio::test]
    async fn host_tools_are_listed_and_called_as_the_session_thread() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(
            libsql::Builder::new_local(dir.path().join("o.db"))
                .build()
                .await
                .unwrap(),
        );
        let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
        let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
        let thread = ThreadId::new("cli-1").unwrap();
        engine
            .store()
            .ensure_thread(&ThreadRecord::new(
                thread.clone(),
                ThreadScope {
                    tenant_id: TenantId::new("t").unwrap(),
                    user_id: UserId::new("u").unwrap(),
                    agent_id: None,
                    project_id: None,
                },
                RuntimeId::new("claude-cli").unwrap(),
            ))
            .await
            .unwrap();
        let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
        let token = bridge.mint_token(
            SessionGrant {
                thread_id: thread.clone(),
                run_id: "r".into(),
            },
            SESSION_TOKEN_TTL,
        );
        let auth = format!("Bearer {token}");
        let call = |body: Value| {
            let (bridge, engine, auth) = (Arc::clone(&bridge), Arc::clone(&engine), auth.clone());
            async move {
                serve_mcp(
                    &bridge,
                    &engine,
                    true,
                    Some(&auth),
                    body.to_string().as_bytes(),
                )
                .await
                .unwrap()
                .unwrap()
            }
        };
        let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
        // Without a provider the route lists only the orchestrator tools.
        let before = call(list.clone()).await;
        let names = |v: &Value| -> Vec<String> {
            v["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_string())
                .collect()
        };
        assert!(!names(&before).contains(&"history_search".to_string()));

        // A second product surface over the same runtime registers its
        // providers again; the newest replaces the first and the name is
        // listed once (Antigravity refuses duplicate tool names).
        bridge.add_tool_provider(Arc::new(Recorder::default()));
        let recorder = Arc::new(Recorder::default());
        bridge.add_tool_provider(recorder.clone());
        let after = call(list).await;
        assert_eq!(
            names(&after)
                .iter()
                .filter(|name| *name == "history_search")
                .count(),
            1
        );
        assert_eq!(names(&after).len(), names(&before).len() + 1);

        let result = call(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "history_search", "arguments": {"query": "deploy"}}}))
        .await;
        assert_eq!(result["result"]["isError"], false);
        let calls = recorder.0.lock().unwrap().clone();
        assert_eq!(
            calls,
            vec![("cli-1".to_string(), json!({"query": "deploy"}))]
        );

        // A provider with no tools yet, registered by two product surfaces:
        // its id keeps it to one copy once its tools appear, and its
        // instructions reach the CLI at `initialize` only while it has some.
        let first = Arc::new(ComesAndGoes::default());
        let second = Arc::new(ComesAndGoes::default());
        bridge.add_tool_provider(first.clone());
        bridge.add_tool_provider(second.clone());
        let init = json!({"jsonrpc": "2.0", "id": 3, "method": "initialize", "params": {}});
        assert!(
            call(init.clone()).await["result"]
                .get("instructions")
                .is_none()
        );
        *first.0.lock().unwrap() = true;
        *second.0.lock().unwrap() = true;
        assert_eq!(
            call(init).await["result"]["instructions"],
            "Start with computer_use_click."
        );
        let listed = call(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list"})).await;
        assert_eq!(
            names(&listed)
                .iter()
                .filter(|name| *name == "computer_use_click")
                .count(),
            1
        );
        assert_eq!(
            bridge.tool_providers().len(),
            2,
            "history + one computer use"
        );
    }

    /// A runtime whose threads never start.
    struct NoStart;

    #[async_trait]
    impl ironclaw_orchestrator::runtime::TurnRuntime for NoStart {
        fn id(&self) -> RuntimeId {
            RuntimeId::new("claude-cli").unwrap()
        }
        fn capabilities(&self) -> ironclaw_orchestrator::runtime::RuntimeCapabilities {
            Default::default()
        }
        async fn create_thread(
            &self,
            _request: ironclaw_orchestrator::runtime::CreateThread,
        ) -> Result<ironclaw_orchestrator::runtime::CreatedThread, RuntimeError> {
            Err(RuntimeError::Unavailable("down".into()))
        }
        async fn start_turn(
            &self,
            _thread: &ThreadRecord,
            _input: ironclaw_orchestrator::runtime::TurnInput,
        ) -> Result<ironclaw_orchestrator::runtime::TurnAdmission, RuntimeError> {
            Err(RuntimeError::Unavailable("down".into()))
        }
        async fn steer(
            &self,
            _thread: &ThreadRecord,
            _text: &str,
            _how: ironclaw_orchestrator::runtime::SteerHow,
        ) -> Result<ironclaw_orchestrator::runtime::SteerOutcome, RuntimeError> {
            Err(RuntimeError::Unavailable("down".into()))
        }
        async fn cancel(&self, _thread: &ThreadRecord, _reason: &str) -> Result<(), RuntimeError> {
            Ok(())
        }
        async fn history(
            &self,
            _thread: &ThreadRecord,
            _limit: usize,
        ) -> Result<Vec<ironclaw_orchestrator::runtime::HistoryMessage>, RuntimeError> {
            Ok(Vec::new())
        }
    }

    /// A CLI's `t3_delegate` over the loopback route records the CLI turn's
    /// run on the task (the parent transcript's anchor), and a child that
    /// could not start still names its task in the tool body.
    #[tokio::test]
    async fn a_cli_delegate_call_anchors_its_task_to_the_cli_run() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(
            libsql::Builder::new_local(dir.path().join("o.db"))
                .build()
                .await
                .unwrap(),
        );
        let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
        let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
        // The child is recorded, then its runtime cannot make its thread.
        engine.register_runtime(Arc::new(NoStart));
        let thread = ThreadId::new("cli-anchor").unwrap();
        engine
            .store()
            .ensure_thread(&ThreadRecord::new(
                thread.clone(),
                ThreadScope {
                    tenant_id: TenantId::new("t").unwrap(),
                    user_id: UserId::new("u").unwrap(),
                    agent_id: None,
                    project_id: None,
                },
                RuntimeId::new("claude-cli").unwrap(),
            ))
            .await
            .unwrap();
        let grant = SessionGrant {
            thread_id: thread.clone(),
            run_id: "run-cli-7".into(),
        };
        let answer = handle_mcp(
            &engine,
            &grant,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "t3_delegate", "arguments": {"task": "look around"}}}),
        )
        .await
        .unwrap();
        let body: Value =
            serde_json::from_str(answer["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        let tasks = engine
            .store()
            .tasks_for_parent(&thread, false)
            .await
            .unwrap();
        assert_eq!(tasks.len(), 1, "{body}");
        assert_eq!(tasks[0].parent_run_id.as_deref(), Some("run-cli-7"));
        assert_eq!(body["taskId"], tasks[0].id.as_str(), "{body}");
    }
}
