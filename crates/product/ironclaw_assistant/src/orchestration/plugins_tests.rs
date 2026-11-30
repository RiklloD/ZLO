use std::sync::Mutex;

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
        origin_gate_matrix: None,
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
}

#[async_trait]
impl PluginHost for RecordingHost {
    async fn plugins(&self, _user: &UserId) -> Result<Vec<PluginInfo>, PluginHostError> {
        Ok(catalog())
    }

    async fn call(&self, call: PluginCall) -> PluginCallOutcome {
        self.calls.lock().unwrap().push(call);
        PluginCallOutcome::Completed(json!({"number": 7}))
    }
}

fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

/// A CLI agent finds an on-demand plugin, must load it before calling it,
/// and the call reaches the host as this thread's running turn.
#[tokio::test]
async fn cli_agents_search_load_then_call() {
    let w = world().await;
    let host = Arc::new(RecordingHost::default());
    let tools = PluginBridgeTools {
        engine: Arc::downgrade(&w.engine),
        host: host.clone(),
    };
    let mut thread = ThreadRecord::new(
        w.narrowed.clone(),
        w.scope.clone(),
        ironclaw_orchestrator::model::RuntimeId::new("claude-cli").unwrap(),
    );
    let run_id = RunId::new();
    thread.active_run_id = Some(run_id.to_string());

    // Search lists every plugin for CLIs, autoloaded ones marked loaded.
    let found = tools
        .call(
            &thread,
            PLUGINS_TOOL_NAME,
            &json!({"query": "github issue"}),
        )
        .await;
    assert_eq!(found["isError"], false);
    assert!(
        text(&found).contains("\"plugin\":\"github\""),
        "{}",
        text(&found)
    );

    // The tool the profile picks runs without a load.
    let picked = tools
        .call(
            &thread,
            PLUGIN_CALL_TOOL_NAME,
            &json!({"tool": "github.search_code"}),
        )
        .await;
    assert_eq!(picked["isError"], false, "{}", text(&picked));
    host.calls.lock().unwrap().clear();

    // Not loaded yet: refused with the way forward, the host is not called.
    let refused = tools
        .call(
            &thread,
            PLUGIN_CALL_TOOL_NAME,
            &json!({"tool": "github.create_issue", "arguments": {"title": "x"}}),
        )
        .await;
    assert_eq!(refused["isError"], true);
    assert!(
        text(&refused).contains("plugins(load=\"github\")"),
        "{}",
        text(&refused)
    );
    assert!(host.calls.lock().unwrap().is_empty());

    // Load returns the full input schema CLIs need.
    let loaded = tools
        .call(&thread, PLUGINS_TOOL_NAME, &json!({"load": "github"}))
        .await;
    assert_eq!(loaded["isError"], false);
    let body: Value = serde_json::from_str(text(&loaded)).unwrap();
    assert_eq!(body["tools"][0]["input_schema"]["required"][0], "title");

    let ran = tools
        .call(
            &thread,
            PLUGIN_CALL_TOOL_NAME,
            &json!({"tool": "github.create_issue", "arguments": {"title": "x"}}),
        )
        .await;
    assert_eq!(ran["isError"], false);
    assert_eq!(text(&ran), "{\"number\":7}");
    let calls = std::mem::take(&mut *host.calls.lock().unwrap());
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].capability.as_str(), "github.create_issue");
    assert_eq!(calls[0].input, json!({"title": "x"}));
    assert_eq!(calls[0].run_id, run_id);
    assert_eq!(calls[0].thread_id, w.narrowed);
    assert_eq!(calls[0].scope, w.scope);

    // The tool the profile picks from an otherwise on-demand plugin needs no
    // load (the lean profile picks slack.send_message in full; this checks a
    // half-picked plugin through classify).
    let half = ThreadPlugins::classify(
        Some(&ProfileSettings {
            allowed_capabilities: Some(vec!["github.search_code".into()]),
            ..ProfileSettings::default()
        }),
        &[],
        catalog(),
    );
    assert!(half.on_demand.iter().any(|p| p.id.as_str() == "github"));
    assert!(
        half.picked
            .contains(&CapabilityId::new("github.search_code").unwrap())
    );
    assert!(
        !half
            .picked
            .contains(&CapabilityId::new("github.create_issue").unwrap())
    );

    // An autoloaded plugin needs no load; a thread with no running turn cannot call.
    thread.active_run_id = None;
    let idle = tools
        .call(
            &thread,
            PLUGIN_CALL_TOOL_NAME,
            &json!({"tool": "slack.send_message"}),
        )
        .await;
    assert!(text(&idle).contains("no running turn"), "{}", text(&idle));
}

#[test]
fn call_outcomes_read_as_next_steps() {
    assert!(text(&call_result(PluginCallOutcome::NeedsAuth)).contains("Settings → Plugins"));
    let long = "x".repeat(CALL_OUTPUT_MAX_CHARS + 5);
    let cut = call_result(PluginCallOutcome::Completed(Value::String(long)));
    assert!(text(&cut).ends_with("(output cut)"));
}
