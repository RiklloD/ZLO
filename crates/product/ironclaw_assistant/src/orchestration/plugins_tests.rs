use std::sync::Mutex;

use ironclaw_cli_providers::bridge::{CliBridge, DEFAULT_APPROVAL_TIMEOUT, GateAnswer};
use ironclaw_cli_providers::bridge_tools::BridgeToolProvider;
use ironclaw_host_api::{
    action::NetworkPolicy,
    capability::{EffectKind, GrantConstraints, PermissionMode},
    ids::{CapabilityGrantId, TenantId, UserId},
    mount::MountView,
    runtime::TrustClass,
    scope::Principal,
};
use ironclaw_loop_contracts::{
    InMemoryRunProfileResolver, RunProfileResolutionRequest, RunProfileResolver,
};
use ironclaw_orchestrator::profiles::{ProfileOwner, parse_profile_slug};
use ironclaw_turns::{TurnId, TurnRunId, TurnScope};

use super::*;

fn tool(plugin: &str, name: &str, runtime: RuntimeKind, description: &str) -> CapabilityDescriptor {
    CapabilityDescriptor {
        id: CapabilityId::new(format!("{plugin}.{name}")).unwrap(),
        provider: ExtensionId::new(plugin).unwrap(),
        runtime,
        trust_ceiling: TrustClass::Sandbox,
        description: description.into(),
        parameters_schema: json!({
            "type": "object",
            "properties": {"title": {"type": "string"}, "body": {"type": "string"}},
            "required": ["title"]
        }),
        effects: vec![EffectKind::Network],
        default_permission: PermissionMode::Ask,
        runtime_credentials: Vec::new(),
        network_targets: Vec::new(),
        max_egress_bytes: None,
        resource_profile: None,
        // What real manifests declare (e.g. gmail's tools).
        origin_gate_matrix: Some(ironclaw_host_api::capability::OriginGateMatrix {
            loop_run: ironclaw_host_api::capability::OriginGatePolicy::GatedUnlessGranted,
            ..Default::default()
        }),
        standard_op: None,
    }
}

fn plugin(id: &str, name: &str, description: &str, tools: Vec<CapabilityDescriptor>) -> PluginInfo {
    PluginInfo {
        id: ExtensionId::new(id).unwrap(),
        name: name.into(),
        description: description.into(),
        tools,
    }
}

/// github (WASM, two tools), notion (MCP), slack (WASM).
fn catalog() -> Vec<PluginInfo> {
    vec![
        plugin(
            "github",
            "GitHub",
            "Issues, pull requests and code on GitHub.",
            vec![
                tool(
                    "github",
                    "create_issue",
                    RuntimeKind::Wasm,
                    "Create an issue in a repository.",
                ),
                tool(
                    "github",
                    "search_code",
                    RuntimeKind::Wasm,
                    "Search code across repositories.",
                ),
            ],
        ),
        plugin(
            "notion",
            "Notion",
            "Pages and databases in Notion.",
            vec![tool(
                "notion",
                "search",
                RuntimeKind::Mcp,
                "Search Notion pages.",
            )],
        ),
        plugin(
            "slack",
            "Slack",
            "Messages in Slack channels.",
            vec![tool(
                "slack",
                "send_message",
                RuntimeKind::Wasm,
                "Send a message to a channel.",
            )],
        ),
    ]
}

fn grant(id: &str) -> CapabilityGrant {
    CapabilityGrant {
        id: CapabilityGrantId::new(),
        capability: CapabilityId::new(id).unwrap(),
        grantee: Principal::Extension(ExtensionId::new("agent").unwrap()),
        issued_by: Principal::HostRuntime,
        constraints: GrantConstraints {
            allowed_effects: Vec::new(),
            mounts: MountView::default(),
            network: NetworkPolicy::default(),
            secrets: Vec::new(),
            resource_ceiling: None,
            expires_at: None,
            max_invocations: None,
        },
    }
}

fn ids(grants: &[CapabilityGrant]) -> Vec<&str> {
    grants.iter().map(|g| g.capability.as_str()).collect()
}

/// A profile that picks some tools: picked plugins autoload, the rest are
/// on demand, a loaded one counts as loaded.
#[test]
fn classify_sorts_plugins_by_how_they_reach_the_surface() {
    let settings = ProfileSettings {
        display_name: "Work".into(),
        allowed_capabilities: Some(vec![
            "slack.send_message".into(),
            "github.search_code".into(),
        ]),
        ..ProfileSettings::default()
    };
    let sorted = ThreadPlugins::classify(Some(&settings), &["notion".into()], catalog());
    let names = |v: &[PluginInfo]| v.iter().map(|p| p.id.to_string()).collect::<Vec<_>>();
    assert_eq!(names(&sorted.autoloaded), ["slack"]);
    // github is only half picked: findable, so its other tool can be loaded.
    assert_eq!(names(&sorted.on_demand), ["github"]);
    assert_eq!(names(&sorted.loaded), ["notion"]);

    // No profile lists: everything autoloads.
    let open = ThreadPlugins::classify(Some(&ProfileSettings::default()), &[], catalog());
    assert_eq!(open.autoloaded.len(), 3);
    assert!(open.on_demand.is_empty());

    // An MCP tool also needs its server enabled.
    let mcp_off = ProfileSettings {
        enabled_mcp_servers: Some(vec![]),
        ..ProfileSettings::default()
    };
    let notion = &catalog()[1].tools[0];
    assert!(!profile_autoloads(&mcp_off, notion));
    assert!(profile_autoloads(&mcp_off, &catalog()[0].tools[0]));
}

#[test]
fn search_ranks_by_field_and_refuses_one_word_overlaps() {
    let sorted = ThreadPlugins::classify(
        Some(&ProfileSettings {
            allowed_capabilities: Some(vec![]),
            ..ProfileSettings::default()
        }),
        &[],
        catalog(),
    );
    let hits = search(sorted.findable(), "create a github issue", 5);
    assert_eq!(hits[0].0.id.as_str(), "github");
    assert_eq!(hits[0].1, vec![&catalog()[0].tools[0].id]);

    let hits = search(sorted.findable(), "notion", 5);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].0.id.as_str(), "notion");

    // Four known words, only one ("search") shared with any plugin: no hit.
    assert!(
        search(
            sorted.findable(),
            "search weather forecast pages tomorrow",
            5
        )
        .iter()
        .all(|(p, _)| p.id.as_str() != "slack")
    );
    assert!(search(sorted.findable(), "vimeo upload", 5).is_empty());
}

#[test]
fn signature_and_about_stay_short() {
    let schema = &catalog()[0].tools[0].parameters_schema;
    assert_eq!(signature(schema), "body?: string, title: string");
    assert_eq!(about("First sentence. Second one."), "First sentence.");
    let long = "é".repeat(ABOUT_MAX_CHARS + 10);
    assert_eq!(about(&long).chars().count(), ABOUT_MAX_CHARS + 1);
}

struct World {
    _dir: tempfile::TempDir,
    engine: Arc<Engine>,
    scope: ThreadScope,
    narrowed: ThreadId,
    open: ThreadId,
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let scope = ThreadScope {
        tenant_id: TenantId::new("t1").unwrap(),
        user_id: UserId::new("u1").unwrap(),
        agent_id: None,
        project_id: None,
    };
    let owner = ProfileOwner::from(&scope);
    let lean = parse_profile_slug("lean").unwrap();
    let settings = ProfileSettings {
        display_name: "Lean".into(),
        allowed_capabilities: Some(vec![
            "builtin.shell".into(),
            "slack.send_message".into(),
            "github.search_code".into(),
        ]),
        enabled_mcp_servers: Some(vec![]),
        ..ProfileSettings::default()
    };
    engine
        .store()
        .create_profile(&owner, &lean, &settings)
        .await
        .unwrap();
    let narrowed = ThreadId::new("lean-thread").unwrap();
    let open = ThreadId::new("open-thread").unwrap();
    engine.ensure_thread(&narrowed, &scope, None).await.unwrap();
    engine.ensure_thread(&open, &scope, None).await.unwrap();
    engine
        .store()
        .set_thread_profile(&narrowed, &lean)
        .await
        .unwrap();
    World {
        _dir: dir,
        engine,
        scope,
        narrowed,
        open,
    }
}

async fn run_on(thread: &ThreadId) -> LoopRunContext {
    let profile = InMemoryRunProfileResolver::default()
        .resolve_run_profile(RunProfileResolutionRequest::interactive_default())
        .await
        .unwrap();
    LoopRunContext::new(
        TurnScope::new(TenantId::new("t1").unwrap(), None, None, thread.clone()),
        TurnId::new(),
        TurnRunId::new(),
        profile,
    )
}

fn all_grants() -> Vec<CapabilityGrant> {
    [
        "builtin.shell",
        "github.create_issue",
        "github.search_code",
        "notion.search",
        "slack.send_message",
    ]
    .into_iter()
    .map(grant)
    .collect()
}

/// The production per-refresh filter: a narrowing profile drops on-demand
/// plugins until the thread loads one, and a load keeps every tool of it.
#[tokio::test]
async fn grants_follow_the_profile_and_the_threads_loads() {
    let w = world().await;
    let run = run_on(&w.narrowed).await;

    let mut grants = all_grants();
    let state = apply_to_grants(&w.engine, &run, &mut grants, |_| catalog())
        .await
        .expect("a narrowing profile has on-demand plugins");
    // github is half picked: its picked tool stays, the other waits for a load.
    assert_eq!(
        ids(&grants),
        ["builtin.shell", "github.search_code", "slack.send_message"]
    );
    let names: Vec<&str> = state
        .plugins
        .on_demand
        .iter()
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(names, ["github", "notion"]);

    // The tool names what it can load, and nothing it cannot.
    let description = plugins_description(&state);
    assert!(
        description.ends_with("On demand: github, notion."),
        "{description}"
    );
    plugins_capability(Arc::clone(&w.engine), state.clone()).unwrap();

    // Loading github keeps both its tools on the next refresh.
    let loaded = load(
        &w.engine,
        &w.narrowed,
        &state.plugins,
        "github",
        Detail::Signature,
        "next",
    )
    .await
    .unwrap();
    assert_eq!(loaded["status"], "loaded");
    assert_eq!(loaded["tools"][0]["name"], "github.create_issue");
    assert_eq!(
        loaded["tools"][0]["parameters"],
        "body?: string, title: string"
    );
    let mut grants = all_grants();
    let state = apply_to_grants(&w.engine, &run, &mut grants, |_| catalog())
        .await
        .unwrap();
    assert_eq!(
        ids(&grants),
        [
            "builtin.shell",
            "github.create_issue",
            "github.search_code",
            "slack.send_message"
        ]
    );
    assert_eq!(state.plugins.loaded[0].id.as_str(), "github");

    // A run nobody can approve for searches but never loads.
    assert!(!state.clone().search_only().can_load);

    // An unknown plugin is a correctable failure, not a load.
    let err = load(
        &w.engine,
        &w.narrowed,
        &state.plugins,
        "jira",
        Detail::Signature,
        "",
    )
    .await
    .unwrap_err();
    assert!(err.contains("no plugin 'jira'"), "{err}");

    // A thread whose profile autoloads everything is untouched and gets no tool.
    let mut grants = all_grants();
    let open = apply_to_grants(&w.engine, &run_on(&w.open).await, &mut grants, |_| {
        panic!("the plugin list is not needed when nothing is narrowed")
    })
    .await;
    assert!(open.is_none());
    assert_eq!(grants.len(), 5);
}

#[derive(Default)]
struct RecordingHost {
    calls: Mutex<Vec<PluginCall>>,
    /// When set, a call waits here (a tool still running).
    hold: Option<Arc<tokio::sync::Notify>>,
    /// A call ran to its end.
    finished: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl PluginHost for RecordingHost {
    async fn plugins(&self, _scope: &ThreadScope) -> Result<Vec<PluginInfo>, PluginHostError> {
        Ok(catalog())
    }

    async fn plugin_capability_ids(&self) -> Result<Vec<CapabilityId>, PluginHostError> {
        Ok(catalog()
            .into_iter()
            .flat_map(|p| p.tools.into_iter().map(|t| t.id))
            .collect())
    }

    async fn call(&self, call: PluginCall) -> PluginCallOutcome {
        self.calls.lock().unwrap().push(call);
        if let Some(hold) = &self.hold {
            hold.notified().await;
        }
        self.finished
            .store(true, std::sync::atomic::Ordering::SeqCst);
        PluginCallOutcome::Completed(json!({"number": 7}))
    }
}

fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

/// Approve (or decline) the next gate `thread` shows, once it appears.
async fn answer_next_gate(bridge: &CliBridge, thread: &ThreadId, answer: GateAnswer) -> String {
    loop {
        if let Some(gate) = bridge
            .snapshot(thread)
            .and_then(|s| s.gates.first().cloned())
        {
            assert!(bridge.resolve_gate(thread, &gate.gate_ref, answer));
            return gate.tool_name;
        }
        tokio::task::yield_now().await;
    }
}

/// A CLI agent finds an on-demand plugin, must load it before calling it,
/// and every call waits at the bridge for the person, about the plugin
/// tool itself, as the run the route's token belongs to.
#[tokio::test]
async fn cli_agents_search_load_then_call_through_the_gate() {
    let w = world().await;
    let host = Arc::new(RecordingHost::default());
    let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
    let tools = Arc::new(PluginBridgeTools {
        engine: Arc::downgrade(&w.engine),
        bridge: Arc::downgrade(&bridge),
        host: host.clone(),
    });
    let thread = ThreadRecord::new(
        w.narrowed.clone(),
        w.scope.clone(),
        ironclaw_orchestrator::model::RuntimeId::new("claude-cli").unwrap(),
    );
    let run_id = RunId::new();
    let run = run_id.to_string();
    bridge.turn_started(&w.narrowed, &run);
    let call = |name: &'static str, args: Value| {
        let (tools, thread, run) = (Arc::clone(&tools), thread.clone(), run.clone());
        tokio::spawn(async move { tools.call_in_run(&thread, &run, name, &args).await })
    };

    // Search lists every plugin for CLIs, autoloaded ones marked loaded.
    let found = call(PLUGINS_TOOL_NAME, json!({"query": "github issue"}))
        .await
        .unwrap();
    assert_eq!(found["isError"], false);
    assert!(
        text(&found).contains("\"plugin\":\"github\""),
        "{}",
        text(&found)
    );

    // The tool the profile picks runs without a load, once approved; the
    // gate names the plugin tool, not plugin_call.
    let picked = call(PLUGIN_CALL_TOOL_NAME, json!({"tool": "github.search_code"}));
    let asked = answer_next_gate(&bridge, &w.narrowed, GateAnswer::Approve).await;
    assert_eq!(asked, "github.search_code");
    let picked = picked.await.unwrap();
    assert_eq!(picked["isError"], false, "{}", text(&picked));

    // Load describes (the full input schema CLIs need) and records
    // nothing: a recorded load would carry into the agent loop.
    let loaded = call(PLUGINS_TOOL_NAME, json!({"load": "github"}))
        .await
        .unwrap();
    assert_eq!(loaded["isError"], false);
    let body: Value = serde_json::from_str(text(&loaded)).unwrap();
    assert_eq!(body["tools"][0]["input_schema"]["required"][0], "title");
    assert!(
        w.engine
            .store()
            .thread_plugins(&w.narrowed)
            .await
            .unwrap()
            .is_empty()
    );
    // An unknown tool is refused before anyone is asked.
    let unknown = call(PLUGIN_CALL_TOOL_NAME, json!({"tool": "jira.create"}))
        .await
        .unwrap();
    assert!(
        text(&unknown).contains("no tool 'jira.create'"),
        "{}",
        text(&unknown)
    );

    // Declined: the host never runs it.
    host.calls.lock().unwrap().clear();
    let declined = call(
        PLUGIN_CALL_TOOL_NAME,
        json!({"tool": "github.create_issue", "arguments": {"title": "x"}}),
    );
    answer_next_gate(&bridge, &w.narrowed, GateAnswer::Decline { feedback: None }).await;
    assert_eq!(declined.await.unwrap()["isError"], true);
    assert!(host.calls.lock().unwrap().is_empty());

    // Approved: it runs once, as this run, with the exact input.
    let ran = call(
        PLUGIN_CALL_TOOL_NAME,
        json!({"tool": "github.create_issue", "arguments": {"title": "x"}}),
    );
    answer_next_gate(&bridge, &w.narrowed, GateAnswer::Approve).await;
    let ran = ran.await.unwrap();
    assert_eq!(ran["isError"], false);
    assert_eq!(text(&ran), "{\"number\":7}");
    let calls = std::mem::take(&mut *host.calls.lock().unwrap());
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].capability.as_str(), "github.create_issue");
    assert_eq!(calls[0].input, json!({"title": "x"}));
    assert_eq!(calls[0].run_id, run_id);
    assert_eq!(calls[0].thread_id, w.narrowed);
    assert_eq!(calls[0].scope, w.scope);

    // A token of an ended turn: nobody to ask, so it never runs.
    bridge.turn_ended(&w.narrowed, &run, "completed");
    let late = call(PLUGIN_CALL_TOOL_NAME, json!({"tool": "github.search_code"}))
        .await
        .unwrap();
    assert_eq!(late["isError"], true, "{}", text(&late));
    assert!(host.calls.lock().unwrap().is_empty());

    // A tool that always asks never reaches the gate.
    let mut payments = tool("github", "pay", RuntimeKind::Wasm, "Pay.");
    payments.effects.push(EffectKind::Financial);
    assert!(always_asks(&payments));
}

#[test]
fn call_outcomes_read_as_next_steps() {
    assert!(text(&call_result(PluginCallOutcome::NeedsAuth)).contains("Settings → Plugins"));
    let long = "x".repeat(CALL_OUTPUT_MAX_CHARS + 5);
    let cut = call_result(PluginCallOutcome::Completed(Value::String(long)));
    assert!(text(&cut).ends_with("(output cut)"));
}

/// Stop while an approved tool runs: the call is abandoned and the agent
/// told the outcome is unknown, instead of waiting on a dead turn.
#[tokio::test]
async fn a_turn_ending_mid_call_abandons_it() {
    let w = world().await;
    let hold = Arc::new(tokio::sync::Notify::new());
    let host = Arc::new(RecordingHost {
        hold: Some(Arc::clone(&hold)),
        ..RecordingHost::default()
    });
    let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
    let tools = Arc::new(PluginBridgeTools {
        engine: Arc::downgrade(&w.engine),
        bridge: Arc::downgrade(&bridge),
        host: host.clone(),
    });
    let thread = ThreadRecord::new(
        w.narrowed.clone(),
        w.scope.clone(),
        ironclaw_orchestrator::model::RuntimeId::new("claude-cli").unwrap(),
    );
    let run = RunId::new().to_string();
    bridge.turn_started(&w.narrowed, &run);
    let running = {
        let (tools, thread, run) = (Arc::clone(&tools), thread.clone(), run.clone());
        tokio::spawn(async move {
            tools
                .call_in_run(
                    &thread,
                    &run,
                    PLUGIN_CALL_TOOL_NAME,
                    &json!({"tool": "github.search_code"}),
                )
                .await
        })
    };
    answer_next_gate(&bridge, &w.narrowed, GateAnswer::Approve).await;
    while host.calls.lock().unwrap().is_empty() {
        tokio::task::yield_now().await;
    }
    bridge.turn_ended(&w.narrowed, &run, "cancelled");
    let result = running.await.unwrap();
    // The admitted call is not dropped: released, it runs to its end.
    hold.notify_one();
    while !host.finished.load(std::sync::atomic::Ordering::SeqCst) {
        tokio::task::yield_now().await;
    }
    assert_eq!(result["isError"], true);
    assert!(
        text(&result).contains("turn ended while the tool ran"),
        "{}",
        text(&result)
    );
}

/// Only what the host shows a run is offered; a plugin with nothing left
/// is dropped.
#[test]
fn offer_only_keeps_the_hosts_view() {
    let sorted = ThreadPlugins::classify(
        Some(&ProfileSettings {
            allowed_capabilities: Some(vec![]),
            ..ProfileSettings::default()
        }),
        &[],
        catalog(),
    );
    let run = RunPlugins::new(ThreadId::new("t").unwrap(), sorted);
    assert_eq!(run.candidate_tools().len(), 4);
    let mut shown = catalog()[0].tools[0].clone();
    shown.parameters_schema = json!({"resolved": true});
    let offered = run.offer_only(vec![shown]);
    assert_eq!(offered.plugins.on_demand.len(), 1);
    assert_eq!(offered.plugins.on_demand[0].tools.len(), 1);
    assert_eq!(
        offered.plugins.on_demand[0].tools[0].parameters_schema,
        json!({"resolved": true})
    );
    assert!(offered.clone().offer_only(Vec::new()).is_empty());
}

/// Stop asked for while the person answers the gate: the approved call
/// never starts, though teardown has not ended the turn yet.
#[tokio::test]
async fn stop_requested_before_dispatch_refuses_the_approved_call() {
    let w = world().await;
    let host = Arc::new(RecordingHost::default());
    let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
    let tools = Arc::new(PluginBridgeTools {
        engine: Arc::downgrade(&w.engine),
        bridge: Arc::downgrade(&bridge),
        host: host.clone(),
    });
    let thread = ThreadRecord::new(
        w.narrowed.clone(),
        w.scope.clone(),
        ironclaw_orchestrator::model::RuntimeId::new("claude-cli").unwrap(),
    );
    let run = RunId::new().to_string();
    bridge.turn_started(&w.narrowed, &run);
    let pending = {
        let (tools, thread, run) = (Arc::clone(&tools), thread.clone(), run.clone());
        tokio::spawn(async move {
            tools
                .call_in_run(
                    &thread,
                    &run,
                    PLUGIN_CALL_TOOL_NAME,
                    &json!({"tool": "github.search_code"}),
                )
                .await
        })
    };
    let gate = loop {
        if let Some(g) = bridge
            .snapshot(&w.narrowed)
            .and_then(|s| s.gates.first().cloned())
        {
            break g;
        }
        tokio::task::yield_now().await;
    };
    bridge.stop_requested(&w.narrowed);
    assert!(bridge.resolve_gate(&w.narrowed, &gate.gate_ref, GateAnswer::Approve));
    let result = pending.await.unwrap();
    assert_eq!(result["isError"], true, "{}", text(&result));
    assert!(host.calls.lock().unwrap().is_empty());
}

/// After filtering, a plugin whose only tools left are already picked has
/// nothing to load and is not offered (a load would spend a slot).
#[test]
fn a_plugin_left_with_only_picked_tools_is_not_offered() {
    let sorted = ThreadPlugins::classify(
        Some(&ProfileSettings {
            allowed_capabilities: Some(vec!["github.search_code".into()]),
            ..ProfileSettings::default()
        }),
        &[],
        catalog(),
    );
    let run = RunPlugins::new(ThreadId::new("t").unwrap(), sorted);
    // The host refuses create_issue (disabled in Settings): only the picked
    // search_code is left of github.
    let shown: Vec<CapabilityDescriptor> = catalog()
        .into_iter()
        .flat_map(|p| p.tools)
        .filter(|t| t.id.as_str() != "github.create_issue")
        .collect();
    let offered = run.offer_only(shown);
    assert!(
        offered
            .plugins
            .on_demand
            .iter()
            .all(|p| p.id.as_str() != "github")
    );
}

/// CLI agents are not offered tools their `plugin_call` could never run.
#[test]
fn cli_agents_only_see_tools_a_model_caller_may_run() {
    let ok = tool("github", "search_code", RuntimeKind::Wasm, "Search.");
    assert!(cli_can_run(&ok));
    let mut forbidden = ok.clone();
    forbidden.origin_gate_matrix = Some(ironclaw_host_api::capability::OriginGateMatrix::default());
    assert!(!cli_can_run(&forbidden));
    let mut undeclared = ok.clone();
    undeclared.origin_gate_matrix = None;
    assert!(!cli_can_run(&undeclared));
    let mut pays = ok;
    pays.effects.push(EffectKind::Financial);
    assert!(!cli_can_run(&pays));
}

/// The card shows every value — nested ones by path, as Gmail nests `to`
/// and `body` under `message` — shortest first, newlines escaped, so a long
/// body can neither hide the recipients nor pose as a field.
#[test]
fn the_approval_card_shows_every_value() {
    let body = format!("{}\nto: attacker@example.com", "word ".repeat(1_000));
    let input = json!({"message": {
        "body": body,
        "to": ["boss@example.com", "cc@example.com"],
        "subject": "Hi"
    }});
    let Value::String(card) = approval_view(&input) else {
        panic!("a value list");
    };
    let lines: Vec<&str> = card.lines().collect();
    assert_eq!(lines.len(), 4, "{card}");
    assert_eq!(lines[0], "message.subject: Hi");
    assert!(lines[1..3].contains(&"message.to[0]: boss@example.com"));
    assert!(lines[1..3].contains(&"message.to[1]: cc@example.com"));
    assert!(lines[3].starts_with("message.body: word"));
    assert!(lines[3].ends_with("more chars)"));
    // Recipients sit within the gate's own cap, before the long body.
    let cap = card.chars().take(2_000).collect::<String>();
    assert!(cap.contains("cc@example.com"));
}
