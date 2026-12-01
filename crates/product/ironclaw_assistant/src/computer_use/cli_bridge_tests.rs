use std::sync::Mutex;
use std::time::Duration;

use ironclaw_approvals::{
    EmptyApprovalSettingsProvider, FullAccessSource, ToolOverrideLookup, ToolPermissionOverride,
};
use ironclaw_cli_providers::bridge::{SessionGrant, serve_mcp};
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::{RuntimeId, ThreadScope};
use ironclaw_product_contracts::computer_use::{
    ComputerUseControlAction, ComputerUseFrameRequest, ComputerUseImage, ComputerUseToolEffect,
    ComputerUseToolSpec,
};

use super::*;

/// One recorded call: scope, engine build (`<engine>@<generation>`),
/// tool, input.
type RecordedCall = (ResourceScope, Option<String>, String, Value);

/// Records each call's scope and input; answers like the engine, with a
/// screenshot number, and keeps bound frames like the session does.
#[derive(Default)]
struct RecordingSessions {
    tools: Mutex<Vec<ComputerUseToolSpec>>,
    calls: Mutex<Vec<RecordedCall>>,
    bound: Mutex<Vec<(ComputerUseSession, u64, String)>>,
    warmed: Mutex<Vec<ComputerUseSession>>,
    /// Sessions set to read-only: their acting tools are refused.
    read_only: Mutex<Vec<ComputerUseSession>>,
}

#[async_trait]
impl ComputerUseSessions for RecordingSessions {
    fn tools(&self) -> Arc<[ComputerUseToolSpec]> {
        self.tools.lock().unwrap().clone().into()
    }
    fn pointer(&self) -> Option<String> {
        (!self.tools.lock().unwrap().is_empty())
            .then(|| "Start with computer_use_get_app_state.".to_string())
    }
    async fn call_tool(
        &self,
        scope: ResourceScope,
        engine: Option<&ComputerUseEngineBinding>,
        tool: &str,
        input: Value,
    ) -> Value {
        self.calls.lock().unwrap().push((
            scope,
            engine.map(|binding| {
                format!(
                    "{}@{}",
                    binding.engine,
                    binding.generation.as_deref().unwrap_or("any")
                )
            }),
            tool.to_string(),
            input,
        ));
        if tool == "click" {
            json!({"ok": false, "code": "human_has_control", "error": "You have control."})
        } else {
            json!({"ok": true, "result": "Finder window tree", COMPUTER_USE_RESULT_FRAME: 3})
        }
    }
    fn bind_result_frame(&self, session: &ComputerUseSession, seq: u64, result_ref: &str) {
        self.bound
            .lock()
            .unwrap()
            .push((session.clone(), seq, result_ref.to_string()));
    }
    fn result_image(
        &self,
        session: &ComputerUseSession,
        result_ref: &str,
    ) -> Option<ComputerUseImage> {
        let bound = self.bound.lock().unwrap();
        bound
            .iter()
            .any(|(s, seq, r)| s == session && *seq == 3 && r == result_ref)
            .then(|| ComputerUseImage {
                mime_type: "image/jpeg".into(),
                data: "/9j/4A==".into(),
            })
    }
    fn session_view(&self, _: &ComputerUseSession, _: Option<u64>) -> Value {
        Value::Null
    }
    fn viewer_state(&self, _: &TenantId, _: &UserId, _: Option<&str>) -> Value {
        Value::Null
    }
    async fn window_frame(&self, _: &ComputerUseSession, _: &ComputerUseFrameRequest) -> Value {
        Value::Null
    }
    async fn control(
        &self,
        _: &ComputerUseSession,
        _: ComputerUseControlAction,
        _: Option<&str>,
    ) -> Value {
        Value::Null
    }
    fn prewarm(&self, session: &ComputerUseSession, _tool: Option<&str>) {
        self.warmed.lock().unwrap().push(session.clone());
    }
    fn refusal_before_approval(&self, session: &ComputerUseSession, tool: &str) -> Option<Value> {
        (tool != "get_app_state" && self.read_only.lock().unwrap().contains(session))
            .then(|| json!({"ok": false, "code": "read_only"}))
    }
    async fn thread_stopped(&self, _: &TenantId, _: &ThreadId) {}
    async fn turn_ended(&self, _: &TenantId, _: &ThreadId) {}
}

/// The thread owner's per-tool setting and Full access as the in-app
/// gate's settings provider answers them, recording what was asked.
/// Global auto-approve is on: it must never let a read asked each time
/// run.
#[derive(Default)]
struct SettingsDouble {
    tool: Mutex<Option<ToolOverrideLookup>>,
    full_access: Mutex<Option<FullAccessSource>>,
    asked: Mutex<Vec<(ResourceScope, String)>>,
}

#[async_trait]
impl ApprovalSettingsProvider for SettingsDouble {
    async fn global_auto_approve(&self, _: &ResourceScope) -> bool {
        true
    }
    async fn tool_always_allow(&self, _: &ResourceScope, _: &CapabilityId, _: &Principal) -> bool {
        false
    }
    async fn tool_override_lookup(
        &self,
        scope: &ResourceScope,
        capability_id: &CapabilityId,
    ) -> ToolOverrideLookup {
        self.asked
            .lock()
            .unwrap()
            .push((scope.clone(), capability_id.as_str().to_string()));
        self.tool
            .lock()
            .unwrap()
            .unwrap_or(ToolOverrideLookup::Unset)
    }
    async fn full_access_source(&self, _: &ResourceScope) -> FullAccessSource {
        self.full_access
            .lock()
            .unwrap()
            .unwrap_or(FullAccessSource::Off)
    }
}

fn no_settings() -> Arc<dyn ApprovalSettingsProvider> {
    Arc::new(EmptyApprovalSettingsProvider)
}

async fn approval<S: ComputerUseSessions + 'static>(
    tools: &ComputerUseBridgeTools<S>,
    grant: SessionGrant,
    name: &str,
) -> BridgeCallApproval {
    tools.call_approval(&grant, name).await
}

fn spec(name: &str) -> ComputerUseToolSpec {
    ComputerUseToolSpec {
        name: name.into(),
        description: format!("{name} desc"),
        input_schema: json!({"type": "object", "properties": {"app": {"type": "string"}}}),
        engine: Some("eng-a".into()),
        generation: Some("g1".into()),
        effect: if name == "get_app_state" {
            ComputerUseToolEffect::Read
        } else {
            ComputerUseToolEffect::Act
        },
    }
}

/// A CLI thread (Claude `-p`, `--strict-mcp-config`) gets this host's
/// computer use on its MCP route: listed beside the orchestrator tools,
/// run in the session of its own thread, the screenshot handed back as
/// an image block, a refusal as a tool error.
#[tokio::test]
async fn cli_runs_reach_the_thread_computer_use_session_over_the_bridge() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let thread = ThreadId::new("cli-cu").unwrap();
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
            RuntimeId::new("claude-cli-2").unwrap(),
        ))
        .await
        .unwrap();
    let sessions = Arc::new(RecordingSessions {
        tools: Mutex::new(vec![spec("get_app_state"), spec("click")]),
        ..RecordingSessions::default()
    });
    let bridge = CliBridge::new(Duration::from_secs(10));
    register_computer_use_bridge_tools(&bridge, Arc::clone(&sessions), None, no_settings());
    let token = bridge.mint_token(
        SessionGrant {
            thread_id: thread.clone(),
            run_id: "r".into(),
        },
        Duration::from_secs(60),
    );
    let auth = format!("Bearer {token}");
    let send = |body: Value| {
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

    let list = send(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"computer_use_get_app_state"), "{names:?}");
    assert!(names.contains(&"computer_use_click"), "{names:?}");
    assert!(
        names.iter().any(|n| n.starts_with("t3_")),
        "orchestrator tools stay listed: {names:?}"
    );

    let state = send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
    .await;
    assert_eq!(state["result"]["isError"], false, "{state}");
    assert_eq!(
        state["result"]["content"],
        json!([
            {"type": "text", "text": "Finder window tree"},
            {"type": "image", "data": "/9j/4A==", "mimeType": "image/jpeg"}
        ])
    );
    {
        let calls = sessions.calls.lock().unwrap();
        let (scope, engine, tool, input) = &calls[0];
        assert_eq!(tool, "get_app_state");
        assert_eq!(
            engine.as_deref(),
            Some("eng-a@g1"),
            "the call goes to the engine build that offered the tool"
        );
        assert_eq!(input, &json!({"app": "Finder"}));
        assert_eq!(scope.thread_id.as_ref(), Some(&thread));
        assert_eq!(scope.user_id.as_str(), "u");
        assert_eq!(scope.tenant_id.as_str(), "t");
    }

    let click = send(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {"name": "computer_use_click", "arguments": {"app": "Finder"}}}))
    .await;
    assert_eq!(click["result"]["isError"], true, "{click}");
    let text = click["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("human_has_control"), "{text}");
    assert_eq!(click["result"]["content"].as_array().unwrap().len(), 1);

    // A name the engine does not serve is not ours.
    let unknown = send(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
        "params": {"name": "computer_use_format_disk", "arguments": {}}}))
    .await;
    assert_ne!(unknown["result"]["isError"], false);
    assert_eq!(sessions.calls.lock().unwrap().len(), 2);

    // The engine is switched after this CLI was shown its tools (and
    // approved a call): the call still names the engine it was shown, so
    // the lane refuses it rather than running it on the new engine.
    for tool in sessions.tools.lock().unwrap().iter_mut() {
        tool.engine = Some("eng-b".into());
        tool.generation = Some("g7".into());
    }
    send(json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call",
        "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
    .await;
    assert_eq!(
        sessions.calls.lock().unwrap()[2].1.as_deref(),
        Some("eng-a@g1"),
        "the engine this CLI was shown, not the one attached now"
    );
    // A listing later in the same run (while that call could still wait
    // for approval) never moves the run to the new engine.
    let relisted = send(json!({"jsonrpc": "2.0", "id": 6, "method": "tools/list"})).await;
    let offered = |list: &Value| {
        list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|tool| {
                tool["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with(COMPUTER_USE_TOOL_NAME_PREFIX))
            })
            .count()
    };
    assert_eq!(
        offered(&relisted),
        0,
        "never shown another build's tools: {relisted}"
    );
    send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
    .await;
    assert_eq!(
        sessions.calls.lock().unwrap()[3].1.as_deref(),
        Some("eng-a@g1"),
        "pinned for the run"
    );

    // The thread's next run is shown, and bound to, the new engine.
    let next_run = format!(
        "Bearer {}",
        bridge.mint_token(
            SessionGrant {
                thread_id: thread.clone(),
                run_id: "r2".into(),
            },
            Duration::from_secs(60),
        )
    );
    let send_next = |body: Value| {
        let (bridge, engine, auth) = (Arc::clone(&bridge), Arc::clone(&engine), next_run.clone());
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
    send_next(json!({"jsonrpc": "2.0", "id": 8, "method": "tools/list"})).await;
    send_next(json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call",
        "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
    .await;
    assert_eq!(
        sessions.calls.lock().unwrap()[4].1.as_deref(),
        Some("eng-b@g7")
    );

    // An update installs another build of the same engine: each run's
    // calls still name the build it was shown.
    for tool in sessions.tools.lock().unwrap().iter_mut() {
        tool.generation = Some("g8".into());
    }
    send_next(json!({"jsonrpc": "2.0", "id": 10, "method": "tools/list"})).await;
    send_next(json!({"jsonrpc": "2.0", "id": 11, "method": "tools/call",
        "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
    .await;
    send(json!({"jsonrpc": "2.0", "id": 12, "method": "tools/call",
        "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
    .await;
    let bound: Vec<Option<String>> = sessions
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|call| call.1.clone())
        .collect();
    assert_eq!(
        bound[5].as_deref(),
        Some("eng-b@g7"),
        "the build this run was shown, not the update"
    );
    assert_eq!(bound[6].as_deref(), Some("eng-a@g1"));

    // A run that listed while no engine was attached has no binding:
    // a call it makes is refused, never run unbound. Once an engine is
    // attached, its next listing binds it to that engine.
    sessions.tools.lock().unwrap().clear();
    let bare = format!(
        "Bearer {}",
        bridge.mint_token(
            SessionGrant {
                thread_id: thread.clone(),
                run_id: "r3".into(),
            },
            Duration::from_secs(60),
        )
    );
    let send_bare = |body: Value| {
        let (bridge, engine, auth) = (Arc::clone(&bridge), Arc::clone(&engine), bare.clone());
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
    let empty = send_bare(json!({"jsonrpc": "2.0", "id": 13, "method": "tools/list"})).await;
    assert_eq!(offered(&empty), 0);
    sessions.tools.lock().unwrap().push(spec("get_app_state"));
    let refused = send_bare(json!({"jsonrpc": "2.0", "id": 14, "method": "tools/call",
        "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
    .await;
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert!(
        refused["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("engine_changed")
    );
    assert_eq!(sessions.calls.lock().unwrap().len(), 7, "never dispatched");
    let listed = send_bare(json!({"jsonrpc": "2.0", "id": 15, "method": "tools/list"})).await;
    assert_eq!(offered(&listed), 1, "bound once an engine is attached");
    send_bare(json!({"jsonrpc": "2.0", "id": 16, "method": "tools/call",
        "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
    .await;
    assert_eq!(
        sessions.calls.lock().unwrap()[7].1.as_deref(),
        Some("eng-a@g1")
    );
}

/// How a CLI call is approved is this provider's call, from the catalog
/// of the engine build the session was bound to: a reading tool of that
/// build runs unasked; an acting one asks, or is refused at once on a
/// thread its owner set to read-only; an unbound session, a name that is
/// not ours, or a build no longer attached asks. A later run of a thread
/// that used computer use warms its engine when it lists tools, for that
/// owner's session only.
#[tokio::test]
async fn reads_skip_approval_by_the_bound_catalog_and_a_used_thread_warms_up() {
    let sessions = Arc::new(RecordingSessions {
        tools: Mutex::new(vec![spec("get_app_state"), spec("click")]),
        ..RecordingSessions::default()
    });
    let tools = ComputerUseBridgeTools {
        sessions: Arc::clone(&sessions),
        unattended: None,
        settings: no_settings(),
    };
    let thread_id = ThreadId::new("cli-cu-reads").unwrap();
    let grant = |run: &str| SessionGrant {
        thread_id: thread_id.clone(),
        run_id: run.into(),
    };
    let record_of = |user: &str| {
        ThreadRecord::new(
            thread_id.clone(),
            ThreadScope {
                tenant_id: TenantId::new("t").unwrap(),
                user_id: UserId::new(user).unwrap(),
                agent_id: None,
                project_id: None,
            },
            RuntimeId::new("claude-cli-2").unwrap(),
        )
    };
    let record = record_of("u");
    let read = "computer_use_get_app_state";
    let click = "computer_use_click";
    assert_eq!(
        approval(&tools, grant("r1"), read).await,
        BridgeCallApproval::Ask,
        "never listed"
    );
    assert!(!tools.tools_for(&grant("r1"), Some(&record)).is_empty());
    assert_eq!(
        approval(&tools, grant("r1"), read).await,
        BridgeCallApproval::Allow
    );
    assert_eq!(
        approval(&tools, grant("r1"), click).await,
        BridgeCallApproval::Ask
    );
    assert_eq!(
        approval(&tools, grant("r1"), "get_app_state").await,
        BridgeCallApproval::Ask
    );
    assert!(
        sessions.warmed.lock().unwrap().is_empty(),
        "a thread that never used computer use is not warmed"
    );

    // Its owner sets the thread to read-only: the click is refused with
    // the lane's answer, nobody asked; reads still run.
    let owner = ComputerUseSession::from_scope(&thread_scope(&record)).unwrap();
    sessions.read_only.lock().unwrap().push(owner.clone());
    match approval(&tools, grant("r1"), click).await {
        BridgeCallApproval::Refuse(reason) => assert!(reason.contains("read_only"), "{reason}"),
        other => panic!("refused at once, got {other:?}"),
    }
    assert_eq!(
        approval(&tools, grant("r1"), read).await,
        BridgeCallApproval::Allow
    );
    sessions.read_only.lock().unwrap().clear();

    tools
        .call_in_run(&record, "r1", read, &json!({"app": "Finder"}))
        .await;
    assert!(!tools.tools_for(&grant("r2"), Some(&record)).is_empty());
    let warmed = sessions.warmed.lock().unwrap().clone();
    assert_eq!(warmed, [owner], "the next run warms the owner's engine");

    // Another user's thread with the same id is not that session.
    assert!(
        !tools
            .tools_for(&grant("r3"), Some(&record_of("v")))
            .is_empty()
    );
    assert!(!tools.tools_for(&grant("r4"), None).is_empty());
    assert_eq!(
        sessions.warmed.lock().unwrap().len(),
        1,
        "never by id alone"
    );

    // Another build attached: run r1 is bound to the old one, so its
    // reads ask again (the lane would refuse them anyway).
    for tool in sessions.tools.lock().unwrap().iter_mut() {
        tool.generation = Some("g2".into());
    }
    assert_eq!(
        approval(&tools, grant("r1"), read).await,
        BridgeCallApproval::Ask
    );
}

/// A reading tool over the CLI follows its owner's per-tool setting
/// exactly as in-app: read for the thread's whole scope and the tool's
/// `computer_use.<engine>.<tool>` id, Disabled and unreadable settings
/// refuse (at the ask and again at the call), Ask each time asks (global
/// auto-approve and an inherited Full access never undo it; an explicit
/// Full-access profile does). An acting tool is unchanged.
#[tokio::test]
async fn a_cli_read_follows_the_owners_per_tool_setting() {
    let sessions = Arc::new(RecordingSessions {
        tools: Mutex::new(vec![spec("get_app_state"), spec("click")]),
        ..RecordingSessions::default()
    });
    let settings = Arc::new(SettingsDouble::default());
    let tools = ComputerUseBridgeTools {
        sessions: Arc::clone(&sessions),
        unattended: None,
        settings: Arc::clone(&settings) as Arc<dyn ApprovalSettingsProvider>,
    };
    let thread_id = ThreadId::new("cli-cu-settings").unwrap();
    let grant = |run: &str| SessionGrant {
        thread_id: thread_id.clone(),
        run_id: run.into(),
    };
    let record = ThreadRecord::new(
        thread_id.clone(),
        ThreadScope {
            tenant_id: TenantId::new("t").unwrap(),
            user_id: UserId::new("u").unwrap(),
            agent_id: None,
            project_id: None,
        },
        RuntimeId::new("claude-cli-2").unwrap(),
    );
    let (read, click) = ("computer_use_get_app_state", "computer_use_click");
    let set = |lookup: ToolOverrideLookup, full: FullAccessSource| {
        *settings.tool.lock().unwrap() = Some(lookup);
        *settings.full_access.lock().unwrap() = Some(full);
    };
    assert!(!tools.tools_for(&grant("r1"), Some(&record)).is_empty());

    // Nothing set: the read runs, read for the owner's thread and tool.
    assert_eq!(
        approval(&tools, grant("r1"), read).await,
        BridgeCallApproval::Allow
    );
    {
        let asked = settings.asked.lock().unwrap();
        let (scope, capability) = asked.last().unwrap();
        assert_eq!(capability, "computer_use.eng-a.get_app_state");
        assert_eq!(scope.thread_id.as_ref(), Some(&thread_id));
        assert_eq!(scope.user_id.as_str(), "u");
        assert_eq!(scope.tenant_id.as_str(), "t");
    }

    // Disabled: refused at the ask with the in-app text, and again when
    // the call arrives (a CLI that let it through never reaches the engine).
    set(
        ToolOverrideLookup::Set(ToolPermissionOverride::Disabled),
        FullAccessSource::Explicit,
    );
    let disabled = match approval(&tools, grant("r1"), read).await {
        BridgeCallApproval::Refuse(reason) => reason,
        other => panic!("a disabled read is refused, got {other:?}"),
    };
    let refusal: Value = serde_json::from_str(&disabled).unwrap();
    assert_eq!(refusal["code"], "disabled");
    assert_eq!(refusal["error"], TOOL_DISABLED_REFUSAL);
    let called = tools
        .call_in_run(&record, "r1", read, &json!({"app": "Finder"}))
        .await;
    assert_eq!(called["isError"], true, "{called}");
    assert_eq!(called["content"][0]["text"], disabled.as_str());
    assert!(sessions.calls.lock().unwrap().is_empty(), "never reached");

    // Unreadable settings: refused, as a temporary outage.
    set(ToolOverrideLookup::Unavailable, FullAccessSource::Explicit);
    match approval(&tools, grant("r1"), read).await {
        BridgeCallApproval::Refuse(reason) => {
            let refusal: Value = serde_json::from_str(&reason).unwrap();
            assert_eq!(refusal["code"], "settings_unavailable");
            assert_eq!(refusal["error"], SETTINGS_UNAVAILABLE_REFUSAL);
        }
        other => panic!("unreadable settings refuse, got {other:?}"),
    }
    let called = tools
        .call_in_run(&record, "r1", read, &json!({"app": "Finder"}))
        .await;
    assert!(
        called.to_string().contains("settings_unavailable"),
        "{called}"
    );
    assert!(sessions.calls.lock().unwrap().is_empty(), "never reached");

    // Ask each time: asked, over global auto-approve and an inherited
    // Full access; an explicit Full-access profile runs it.
    let ask_each_time = ToolOverrideLookup::Set(ToolPermissionOverride::AskEachTime);
    set(ask_each_time, FullAccessSource::InheritedGlobal);
    assert_eq!(
        approval(&tools, grant("r1"), read).await,
        BridgeCallApproval::Ask
    );
    set(ask_each_time, FullAccessSource::Explicit);
    assert_eq!(
        approval(&tools, grant("r1"), read).await,
        BridgeCallApproval::Allow
    );
    // Once the CLI's gate asked and the owner approved, the call runs.
    set(ask_each_time, FullAccessSource::Off);
    let called = tools
        .call_in_run(&record, "r1", read, &json!({"app": "Finder"}))
        .await;
    assert_eq!(called["isError"], false, "{called}");
    assert_eq!(sessions.calls.lock().unwrap().len(), 1);

    // An acting tool the owner disabled is refused too, even on an
    // explicit Full-access profile (Disabled wins, as in-app), and again
    // when the call arrives; otherwise the CLI gate asks, as before.
    set(
        ToolOverrideLookup::Set(ToolPermissionOverride::Disabled),
        FullAccessSource::Explicit,
    );
    match approval(&tools, grant("r1"), click).await {
        BridgeCallApproval::Refuse(reason) => {
            let refusal: Value = serde_json::from_str(&reason).unwrap();
            assert_eq!(refusal["code"], "disabled");
        }
        other => panic!("a disabled act is refused, got {other:?}"),
    }
    let before = sessions.calls.lock().unwrap().len();
    let called = tools
        .call_in_run(&record, "r1", click, &json!({"app": "Finder"}))
        .await;
    assert_eq!(called["isError"], true, "{called}");
    assert_eq!(
        sessions.calls.lock().unwrap().len(),
        before,
        "never reached"
    );
    // Disabled and on a read-only thread: `read_only`, as in-app and in
    // the README (that refusal comes before the setting), at the ask and
    // again at the call.
    let owner = ComputerUseSession::from_scope(&thread_scope(&record)).unwrap();
    sessions.read_only.lock().unwrap().push(owner);
    match approval(&tools, grant("r1"), click).await {
        BridgeCallApproval::Refuse(reason) => {
            let refusal: Value = serde_json::from_str(&reason).unwrap();
            assert_eq!(refusal["code"], "read_only", "{reason}");
        }
        other => panic!("a read-only thread refuses the act, got {other:?}"),
    }
    let called = tools
        .call_in_run(&record, "r1", click, &json!({"app": "Finder"}))
        .await;
    let text = called["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(text).unwrap()["code"],
        "read_only",
        "{called}"
    );
    assert_eq!(
        sessions.calls.lock().unwrap().len(),
        before,
        "never reached"
    );
    sessions.read_only.lock().unwrap().clear();
    set(ToolOverrideLookup::Unset, FullAccessSource::Off);
    assert_eq!(
        approval(&tools, grant("r1"), click).await,
        BridgeCallApproval::Ask
    );
}

/// A CLI runtime stand-in that starts each turn as the next pinned run.
struct ScheduledCli;

#[async_trait]
impl ironclaw_orchestrator::runtime::TurnRuntime for ScheduledCli {
    fn id(&self) -> RuntimeId {
        RuntimeId::new("scheduled-cli").unwrap()
    }
    fn capabilities(&self) -> ironclaw_orchestrator::runtime::RuntimeCapabilities {
        ironclaw_orchestrator::runtime::RuntimeCapabilities::default()
    }
    async fn create_thread(
        &self,
        _request: ironclaw_orchestrator::runtime::CreateThread,
    ) -> Result<
        ironclaw_orchestrator::runtime::CreatedThread,
        ironclaw_orchestrator::runtime::RuntimeError,
    > {
        Err(ironclaw_orchestrator::runtime::RuntimeError::Unavailable(
            "unused".into(),
        ))
    }
    async fn start_turn(
        &self,
        _thread: &ThreadRecord,
        _input: ironclaw_orchestrator::runtime::TurnInput,
    ) -> Result<
        ironclaw_orchestrator::runtime::TurnAdmission,
        ironclaw_orchestrator::runtime::RuntimeError,
    > {
        Ok(ironclaw_orchestrator::runtime::TurnAdmission::Started {
            run_id: Some("scheduled-run".into()),
        })
    }
    async fn steer(
        &self,
        _thread: &ThreadRecord,
        _text: &str,
        _how: ironclaw_orchestrator::runtime::SteerHow,
    ) -> Result<
        ironclaw_orchestrator::runtime::SteerOutcome,
        ironclaw_orchestrator::runtime::RuntimeError,
    > {
        Ok(ironclaw_orchestrator::runtime::SteerOutcome::Steered)
    }
    async fn cancel(
        &self,
        _thread: &ThreadRecord,
        _reason: &str,
    ) -> Result<(), ironclaw_orchestrator::runtime::RuntimeError> {
        Ok(())
    }
    async fn history(
        &self,
        _thread: &ThreadRecord,
        _limit: usize,
    ) -> Result<
        Vec<ironclaw_orchestrator::runtime::HistoryMessage>,
        ironclaw_orchestrator::runtime::RuntimeError,
    > {
        Ok(Vec::new())
    }
}

/// An orchestrator schedule's prompt drains from the queue as a CLI
/// turn: on the bridge that run is listed no computer use, and every
/// call of it, a read included, is refused at once without reaching the
/// engine. Another run of the same thread keeps it.
#[tokio::test]
async fn a_scheduled_cli_run_gets_no_computer_use_over_the_bridge() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    engine.register_runtime(Arc::new(ScheduledCli));
    let thread = ThreadId::new("cli-cu-scheduled").unwrap();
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
            RuntimeId::new("scheduled-cli").unwrap(),
        ))
        .await
        .unwrap();
    engine
        .store()
        .queue_add(
            &thread,
            "[Scheduled: Mail]\n\nread my mail",
            ironclaw_orchestrator::model::Author::Schedule,
        )
        .await
        .unwrap();
    engine.tick().await;

    let sessions = Arc::new(RecordingSessions {
        tools: Mutex::new(vec![spec("get_app_state"), spec("click")]),
        ..RecordingSessions::default()
    });
    let bridge = CliBridge::new(Duration::from_secs(10));
    register_computer_use_bridge_tools(
        &bridge,
        Arc::clone(&sessions),
        Some(engine.unattended_runs()),
        no_settings(),
    );
    let grant = |run: &str| SessionGrant {
        thread_id: thread.clone(),
        run_id: run.into(),
    };
    let token = bridge.mint_token(grant("scheduled-run"), Duration::from_secs(60));
    let auth = format!("Bearer {token}");
    let send = |body: Value| {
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

    let list = send(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(
        !names
            .iter()
            .any(|n| n.starts_with(COMPUTER_USE_TOOL_NAME_PREFIX)),
        "a scheduled run is listed no computer use: {names:?}"
    );
    let read = send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Mail"}}}))
    .await;
    assert_eq!(read["result"]["isError"], true, "{read}");
    assert!(read.to_string().contains("unattended"), "{read}");
    assert!(sessions.calls.lock().unwrap().is_empty(), "never reached");

    // The CLI's own gate (Claude's PreToolUse, Codex's elicitation) asks
    // the provider first: refused at once, a read included.
    let provider = ComputerUseBridgeTools {
        sessions: Arc::clone(&sessions),
        unattended: Some(engine.unattended_runs()),
        settings: no_settings(),
    };
    for name in ["computer_use_get_app_state", "computer_use_click"] {
        match provider.call_approval(&grant("scheduled-run"), name).await {
            BridgeCallApproval::Refuse(reason) => {
                assert!(reason.contains("unattended"), "{reason}")
            }
            other => panic!("{name}: refused at once, got {other:?}"),
        }
    }
    // Another run of the thread (the person's) keeps computer use.
    let record = engine.store().thread(&thread).await.unwrap().unwrap();
    assert!(
        !provider
            .tools_for(&grant("person-run"), Some(&record))
            .is_empty()
    );
    assert_eq!(
        provider
            .call_approval(&grant("person-run"), "computer_use_get_app_state")
            .await,
        BridgeCallApproval::Allow
    );

    // A schedule that declared reads: its run is listed and allowed
    // exactly the declared reading tools; an acting tool stays refused
    // even when declared.
    let declared = ThreadId::new("cli-cu-declared").unwrap();
    engine
        .store()
        .ensure_thread(&ThreadRecord::new(
            declared.clone(),
            ThreadScope {
                tenant_id: TenantId::new("t").unwrap(),
                user_id: UserId::new("u").unwrap(),
                agent_id: None,
                project_id: None,
            },
            RuntimeId::new("scheduled-cli").unwrap(),
        ))
        .await
        .unwrap();
    engine
        .store()
        .queue_add_scheduled(
            &declared,
            "[Scheduled: Chats]\n\nsummarize my chat list",
            &[
                "computer_use.eng-a.get_app_state".to_string(),
                "computer_use.eng-a.click".to_string(),
            ],
        )
        .await
        .unwrap();
    engine.tick().await;
    let run = SessionGrant {
        thread_id: declared.clone(),
        run_id: "scheduled-run".into(),
    };
    // A declared read still follows the owner's per-tool setting.
    let settings = Arc::new(SettingsDouble::default());
    let provider = ComputerUseBridgeTools {
        sessions: Arc::clone(&sessions),
        unattended: Some(engine.unattended_runs()),
        settings: Arc::clone(&settings) as Arc<dyn ApprovalSettingsProvider>,
    };
    let record = engine.store().thread(&declared).await.unwrap().unwrap();
    let listed: Vec<String> = provider
        .tools_for(&run, Some(&record))
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect();
    assert_eq!(listed, vec!["computer_use_get_app_state".to_string()]);
    assert_eq!(
        provider
            .call_approval(&run, "computer_use_get_app_state")
            .await,
        BridgeCallApproval::Allow
    );
    assert!(matches!(
        provider.call_approval(&run, "computer_use_click").await,
        BridgeCallApproval::Refuse(_)
    ));
    // Disabled: the declared read is refused at the ask and at the call.
    *settings.tool.lock().unwrap() =
        Some(ToolOverrideLookup::Set(ToolPermissionOverride::Disabled));
    match provider
        .call_approval(&run, "computer_use_get_app_state")
        .await
    {
        BridgeCallApproval::Refuse(reason) => assert!(reason.contains("disabled"), "{reason}"),
        other => panic!("a disabled declared read is refused, got {other:?}"),
    }
    let disabled = provider
        .call_in_run(
            &record,
            "scheduled-run",
            "computer_use_get_app_state",
            &json!({"app": "WhatsApp"}),
        )
        .await;
    assert_eq!(disabled["isError"], true, "{disabled}");
    assert!(sessions.calls.lock().unwrap().is_empty(), "never reached");
    *settings.tool.lock().unwrap() = None;
    let clicked = provider
        .call_in_run(&record, "scheduled-run", "computer_use_click", &json!({}))
        .await;
    assert_eq!(clicked["isError"], true, "{clicked}");
    assert!(
        sessions.calls.lock().unwrap().is_empty(),
        "an act never runs"
    );
    let read = provider
        .call_in_run(
            &record,
            "scheduled-run",
            "computer_use_get_app_state",
            &json!({"app": "WhatsApp"}),
        )
        .await;
    assert_eq!(read["isError"], false, "{read}");
    let calls = sessions.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].2, "get_app_state");
}
