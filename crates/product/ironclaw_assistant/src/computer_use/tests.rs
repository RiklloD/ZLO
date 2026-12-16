use std::sync::Mutex;

use ironclaw_host_api::ids::{CapabilityId, ProcessId, TenantId};
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_processes::{JournaledProcessSnapshot, ProcessJournalCursor, ProcessJournalKind};
use ironclaw_product_contracts::computer_use::ComputerUseControlAction;

use super::*;

/// Records what reached the session layer; nothing touches a screen.
#[derive(Default)]
struct FakeSessions {
    tools: Vec<ComputerUseToolSpec>,
    calls: Mutex<Vec<String>>,
}

impl FakeSessions {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            tools: vec![
                ComputerUseToolSpec {
                    name: "click".to_string(),
                    description: "Click".to_string(),
                    input_schema: json!({"type": "object", "required": ["app"]}),
                    engine: Some("eng-a".to_string()),
                    generation: None,
                    effect: ComputerUseToolEffect::Act,
                },
                ComputerUseToolSpec {
                    name: "list_windows".to_string(),
                    description: "List windows".to_string(),
                    input_schema: json!({"type": "object"}),
                    engine: Some("eng-a".to_string()),
                    generation: None,
                    effect: ComputerUseToolEffect::Read,
                },
            ],
            calls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl ComputerUseSessions for FakeSessions {
    fn tools(&self) -> Arc<[ComputerUseToolSpec]> {
        self.tools.clone().into()
    }

    fn pointer(&self) -> Option<String> {
        None
    }

    async fn call_tool(
        &self,
        _scope: ResourceScope,
        _engine: Option<&ironclaw_product_contracts::computer_use::ComputerUseEngineBinding>,
        tool: &str,
        _input: Value,
    ) -> Value {
        self.calls.lock().unwrap().push(format!("call:{tool}"));
        json!({"ok": true})
    }

    fn session_view(&self, session: &ComputerUseSession, _after: Option<u64>) -> Value {
        json!({"enabled": true, "user": session.user_id.as_str()})
    }

    fn viewer_state(&self, _tenant_id: &TenantId, user_id: &UserId, viewer: Option<&str>) -> Value {
        json!({"user": user_id.as_str(), "viewer": viewer})
    }

    async fn window_frame(
        &self,
        session: &ComputerUseSession,
        request: &ComputerUseFrameRequest,
    ) -> Value {
        json!({"thread": session.thread_id.as_str(), "window": request.window_id})
    }

    async fn control(
        &self,
        session: &ComputerUseSession,
        action: ComputerUseControlAction,
        viewer: Option<&str>,
    ) -> Value {
        self.calls.lock().unwrap().push(format!(
            "control:{action:?}:{}:{}",
            session.thread_id.as_str(),
            viewer.unwrap_or("-")
        ));
        json!({"ok": true})
    }

    async fn thread_stopped(&self, _tenant_id: &TenantId, thread_id: &ThreadId) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("stopped:{}", thread_id.as_str()));
    }

    async fn turn_ended(&self, _tenant_id: &TenantId, thread_id: &ThreadId) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("ended:{}", thread_id.as_str()));
    }
}

/// An acting tool asks like this: global auto-approve never hands the
/// desktop over, and one approval covers the rest of its task. A reading
/// tool is a private read (asks only when set to ask each time), with its
/// own gate text, so approving a read never stands for the task's approval
/// to act. The shared synthetic gate's own tests pin what those settings
/// do; composition's computer-use gate test drives both through it.
#[test]
fn acting_tools_ask_ignoring_global_auto_approve_and_reading_tools_do_not() {
    let capabilities =
        computer_use_capabilities(FakeSessions::new(), UserId::new("user-cu").unwrap()).unwrap();
    assert_eq!(capabilities.len(), 2);
    let SyntheticCapabilityEffect::Mutating(approval) = capabilities[0].effect() else {
        panic!("an acting tool must be declared mutating");
    };
    assert!(!approval.honors_global_auto_approve());
    assert!(approval.lasts_for_task());
    let SyntheticCapabilityEffect::PrivateRead(read) = capabilities[1].effect() else {
        panic!("a reading tool must be declared a private read");
    };
    assert!(!read.lasts_for_task());
    assert!(!read.honors_global_auto_approve());
    assert_ne!(
        format!("{read:?}"),
        format!("{approval:?}"),
        "its own gate text"
    );
}

/// Approvals and permissions belong to one engine: the capability id names
/// it, and the CapabilityId grammar accepts the shipped engine ids.
#[test]
fn capability_ids_name_the_engine() {
    let mut tool = FakeSessions::new().tools[0].clone();
    assert_eq!(capability_id(&tool), "computer_use.eng-a.click");
    for engine in ["open-computer-use", "cua-driver"] {
        tool.engine = Some(engine.to_string());
        ironclaw_host_api::ids::CapabilityId::new(capability_id(&tool)).unwrap();
    }
    tool.engine = None;
    assert_eq!(capability_id(&tool), "computer_use.click");
}

fn commit(status: ProcessLifecycleStatus) -> ProcessJournalCommit {
    let scope = ResourceScope {
        tenant_id: TenantId::new("tenant-cu").unwrap(),
        user_id: UserId::new("user-cu").unwrap(),
        agent_id: None,
        project_id: None,
        mission_id: None,
        thread_id: Some(ThreadId::new("thread-cu").unwrap()),
        invocation_id: InvocationId::new(),
    };
    ProcessJournalCommit {
        state: JournaledProcessSnapshot {
            process_id: ProcessId::new(),
            process_kind: ProcessKind::AgentTurn,
            scope,
            status,
            suspension: None,
            checkpoint_ref: None,
            checkpoint_kind: None,
            input_ref: None,
            failure: None,
            journal_cursor: ProcessJournalCursor(1),
            lease: None,
            crash_reclaim_count: 0,
            created_at: chrono::Utc::now(),
            owner_user_id: None,
            concurrency_class: None,
            parent_process_id: None,
            root_process_id: None,
            metadata: Value::Null,
        },
        kind: ProcessJournalKind::Completed,
        occurred_at: None,
        sanitized_reason: None,
    }
}

#[tokio::test]
async fn a_stopped_turn_ends_the_session_and_a_finished_one_only_notifies() {
    let sessions = FakeSessions::new();
    let observer = stop_observer(&sessions);
    observer
        .observe_process_commit(commit(ProcessLifecycleStatus::Running))
        .await
        .unwrap();
    observer
        .observe_process_commit(commit(ProcessLifecycleStatus::CancelRequested))
        .await
        .unwrap();
    observer
        .observe_process_commit(commit(ProcessLifecycleStatus::Completed))
        .await
        .unwrap();
    assert_eq!(sessions.calls(), ["stopped:thread-cu", "ended:thread-cu"]);
}

/// Everything not computer use falls through to here.
struct NotFoundSurface;

#[async_trait]
impl ProductSurface for NotFoundSurface {
    async fn invoke(
        &self,
        _caller: ProductSurfaceCaller,
        _request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }

    async fn query(
        &self,
        _caller: ProductSurfaceCaller,
        _request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }

    async fn stream_events(
        &self,
        _caller: ProductSurfaceCaller,
        _request: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }
}

#[tokio::test]
async fn the_surface_serves_the_live_view_frames_and_controls_for_the_caller() {
    let sessions = FakeSessions::new();
    let surface = wrap_surface(
        Arc::new(NotFoundSurface),
        Some(Arc::clone(&sessions)),
        fixed_readiness(true),
        FakePlugin::new(),
    );
    let caller = ProductSurfaceCaller::new(
        TenantId::new("t1").unwrap(),
        UserId::new("alice").unwrap(),
        None,
        None,
    );
    let query = |view: &str, input: Value| ProductSurfaceQueryRequest {
        view_id: view.to_string(),
        input,
        cursor: None,
        limit: None,
    };

    let state = surface
        .query(
            caller.clone(),
            query("computer_use.state", json!({"viewer": "v1abc"})),
        )
        .await
        .unwrap();
    assert_eq!(state.items[0], json!({"user": "alice", "viewer": "v1abc"}));
    let bad_viewer = surface
        .query(
            caller.clone(),
            query("computer_use.state", json!({"viewer": "../x"})),
        )
        .await;
    assert!(bad_viewer.is_err(), "viewer ids are bounded labels");

    let frame = surface
        .query(
            caller.clone(),
            query(
                "computer_use.frame",
                json!({"thread_id": "thread-1", "window_id": 77, "width": 480}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(frame.items[0], json!({"thread": "thread-1", "window": 77}));

    surface
        .invoke(
            caller.clone(),
            ProductSurfaceInvokeRequest {
                operation_id: CapabilityId::new(COMPUTER_USE_CONTROL_COMMAND_ID).unwrap(),
                input: json!({"thread_id": "thread-1", "action": "take_over", "viewer": "v1abc"}),
                activity_id: ironclaw_host_api::ids::ActivityId::new(),
            },
        )
        .await
        .unwrap();
    assert_eq!(sessions.calls(), vec!["control:TakeOver:thread-1:v1abc"]);

    let passthrough = surface.query(caller, query("threads", json!({}))).await;
    assert!(passthrough.is_err(), "other views reach the inner surface");

    let off = wrap_surface::<FakeSessions>(
        Arc::new(NotFoundSurface),
        None,
        fixed_readiness(true),
        FakePlugin::new(),
    );
    let state = off
        .query(
            ProductSurfaceCaller::new(
                TenantId::new("t1").unwrap(),
                UserId::new("alice").unwrap(),
                None,
                None,
            ),
            query("computer_use.state", json!({})),
        )
        .await
        .unwrap();
    assert_eq!(state.items[0]["enabled"], false);
}

struct FixedReadiness(ComputerUseReadiness);

impl ComputerUseReadinessProbe for FixedReadiness {
    fn readiness(&self) -> ComputerUseReadiness {
        self.0.clone()
    }
}

fn fixed_readiness(screen_recording: bool) -> Arc<dyn ComputerUseReadinessProbe> {
    use ironclaw_product_contracts::computer_use::{
        ComputerUseEngineState, ComputerUsePermissionState, ComputerUsePlatform,
    };
    Arc::new(FixedReadiness(ComputerUseReadiness {
        platform: ComputerUsePlatform::Macos,
        engine: ComputerUseEngineState::Present,
        accessibility: ComputerUsePermissionState::Granted,
        screen_recording: if screen_recording {
            ComputerUsePermissionState::Granted
        } else {
            ComputerUsePermissionState::Missing
        },
        linux: None,
    }))
}

/// A probe that notes which thread answered.
struct ThreadNotingReadiness(std::sync::Mutex<Option<std::thread::ThreadId>>);

impl ComputerUseReadinessProbe for ThreadNotingReadiness {
    fn readiness(&self) -> ComputerUseReadiness {
        *self.0.lock().unwrap() = Some(std::thread::current().id());
        let fixed = fixed_readiness(true);
        fixed.readiness()
    }
}

/// The probe runs programs (`gnome-extensions`, up to seconds), so the
/// readiness view asks it off the async worker: on a current-thread runtime
/// it answers on another thread.
#[tokio::test]
async fn readiness_is_probed_off_the_async_worker() {
    let probe = Arc::new(ThreadNotingReadiness(std::sync::Mutex::new(None)));
    let surface = wrap_surface::<FakeSessions>(
        Arc::new(NotFoundSurface),
        None,
        probe.clone(),
        FakePlugin::new(),
    );
    let operator = ProductSurfaceCaller::new(
        TenantId::new("t1").unwrap(),
        UserId::new("alice").unwrap(),
        None,
        None,
    )
    .with_operator_config(true);
    surface
        .query(
            operator,
            ProductSurfaceQueryRequest {
                view_id: "computer_use.readiness".to_string(),
                input: json!({}),
                cursor: None,
                limit: None,
            },
        )
        .await
        .unwrap();
    let answered = probe.0.lock().unwrap().expect("probe ran");
    assert_ne!(answered, std::thread::current().id());
}

/// The backend's readiness is an operator read: its shape is the probe's
/// answer plus `ready`, and a non-operator caller is refused before the
/// probe runs.
#[tokio::test]
async fn readiness_is_the_probes_answer_for_operators_only() {
    let off = wrap_surface::<FakeSessions>(
        Arc::new(NotFoundSurface),
        None,
        fixed_readiness(false),
        FakePlugin::new(),
    );
    let user = ProductSurfaceCaller::new(
        TenantId::new("t1").unwrap(),
        UserId::new("alice").unwrap(),
        None,
        None,
    );
    let request = || ProductSurfaceQueryRequest {
        view_id: "computer_use.readiness".to_string(),
        input: json!({}),
        cursor: None,
        limit: None,
    };
    let refused = off.query(user.clone(), request()).await.unwrap_err();
    assert_eq!(refused.status_code, 403, "{refused:?}");

    let page = off
        .query(user.clone().with_operator_config(true), request())
        .await
        .unwrap();
    assert_eq!(
        page.items[0],
        json!({
            "platform": "macos",
            "engine": "present",
            "accessibility": "granted",
            "screen_recording": "missing",
            "ready": false,
        })
    );

    // A Linux engine that cannot see GNOME Wayland's windows is not ready,
    // and the item says what to do.
    use ironclaw_product_contracts::computer_use::{
        ComputerUseDisplayServer, ComputerUseEngineState, ComputerUseLinuxDesktop,
        ComputerUsePermissionState, ComputerUsePlatform, ComputerUseWaylandHelper,
    };
    let linux = wrap_surface::<FakeSessions>(
        Arc::new(NotFoundSurface),
        None,
        Arc::new(FixedReadiness(ComputerUseReadiness {
            platform: ComputerUsePlatform::Linux,
            engine: ComputerUseEngineState::Present,
            accessibility: ComputerUsePermissionState::NotApplicable,
            screen_recording: ComputerUsePermissionState::NotApplicable,
            linux: Some(ComputerUseLinuxDesktop {
                display_server: ComputerUseDisplayServer::Wayland,
                gnome: true,
                wayland_helper: ComputerUseWaylandHelper::NotLoaded,
            }),
        })),
        FakePlugin::new(),
    );
    // safety: two read-only view queries on test surfaces, no DB writes.
    let page = linux
        .query(user.with_operator_config(true), request())
        .await
        .unwrap();
    let item = &page.items[0];
    assert_eq!(item["ready"], false);
    assert_eq!(item["linux"]["display_server"], "wayland");
    assert_eq!(item["linux"]["wayland_helper"], "not_loaded");
    assert!(
        item["guidance"]
            .as_str()
            .is_some_and(|g| g.contains("log out and back in")),
        "{item}"
    );

    // GNOME 50+: the helper is unsupported on the wire, and the guidance
    // points at another engine instead of a login.
    let unsupported = ComputerUseReadiness {
        platform: ComputerUsePlatform::Linux,
        engine: ComputerUseEngineState::Present,
        accessibility: ComputerUsePermissionState::NotApplicable,
        screen_recording: ComputerUsePermissionState::NotApplicable,
        linux: Some(ComputerUseLinuxDesktop {
            display_server: ComputerUseDisplayServer::Wayland,
            gnome: true,
            wayland_helper: ComputerUseWaylandHelper::Unsupported,
        }),
    };
    let item = readiness_item(&unsupported).unwrap();
    assert_eq!(item["ready"], false);
    assert_eq!(item["linux"]["wayland_helper"], "unsupported");
    let guidance = item["guidance"].as_str().unwrap_or_default();
    assert!(
        guidance.contains("Open Computer Use") && !guidance.contains("log out and back in"),
        "{item}"
    );
    let back: ComputerUseReadiness = serde_json::from_value(item).unwrap();
    assert_eq!(back, unsupported);
}

/// Records install/remove; the second install fails like a lost download.
/// Counts update checks apart.
struct FakePlugin {
    calls: Mutex<Vec<String>>,
    installed: Mutex<bool>,
    checks: Mutex<usize>,
}

impl FakePlugin {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            installed: Mutex::new(false),
            checks: Mutex::new(0),
        })
    }

    fn snapshot(&self) -> ComputerUsePluginStatus {
        use ironclaw_product_contracts::computer_use::ComputerUsePluginState;
        let installed = *self.installed.lock().unwrap();
        ComputerUsePluginStatus {
            state: if installed {
                ComputerUsePluginState::Installed
            } else {
                ComputerUsePluginState::NotInstalled
            },
            active: installed,
            restart_needed: false,
            turned_off: false,
            busy: None,
            busy_engine: None,
            last_error: None,
            release: "engine-v0".to_string(),
            source: "https://github.com/example/engine".to_string(),
            engine: installed.then(|| "open-computer-use".to_string()),
            engine_name: None,
            engines: Vec::new(),
        }
    }
}

#[async_trait]
impl ComputerUsePluginHost for FakePlugin {
    fn status(&self) -> ComputerUsePluginStatus {
        self.snapshot()
    }

    async fn install(&self, engine: Option<&str>) -> Result<ComputerUsePluginStatus, String> {
        let mut calls = self.calls.lock().unwrap();
        calls.push(format!("install:{}", engine.unwrap_or("default")));
        if calls.len() > 1 {
            return Err("Could not download the engine.".to_string());
        }
        drop(calls);
        *self.installed.lock().unwrap() = true;
        Ok(self.snapshot())
    }

    async fn check_for_updates(&self) {
        *self.checks.lock().unwrap() += 1;
    }

    async fn remove(&self) -> Result<ComputerUsePluginStatus, String> {
        self.calls.lock().unwrap().push("remove".to_string());
        *self.installed.lock().unwrap() = false;
        Ok(self.snapshot())
    }
}

/// The plugin view and command are operator-only; a non-operator never
/// reaches the host. A failed action answers `ok: false` with the reason and
/// the status as it stands.
#[tokio::test]
async fn the_plugin_installs_and_removes_for_operators_only() {
    // safety: `query` here is the ProductSurface view call on a fake plugin host, not a database operation
    let plugin = FakePlugin::new();
    let surface = wrap_surface::<FakeSessions>(
        Arc::new(NotFoundSurface),
        None,
        fixed_readiness(true),
        Arc::clone(&plugin) as Arc<dyn ComputerUsePluginHost>,
    );
    let user = ProductSurfaceCaller::new(
        TenantId::new("t1").unwrap(),
        UserId::new("alice").unwrap(),
        None,
        None,
    );
    let operator = user.clone().with_operator_config(true);
    let view = || ProductSurfaceQueryRequest {
        view_id: "computer_use.plugin".to_string(),
        input: json!({}),
        cursor: None,
        limit: None,
    };
    let command_with = |input: Value| ProductSurfaceInvokeRequest {
        operation_id: CapabilityId::new(COMPUTER_USE_PLUGIN_COMMAND_ID).unwrap(),
        input,
        activity_id: ironclaw_host_api::ids::ActivityId::new(),
    };
    let command = |action: &str| command_with(json!({"action": action}));

    assert_eq!(
        surface
            .query(user.clone(), view())
            .await
            .unwrap_err()
            .status_code,
        403
    );
    assert_eq!(
        surface
            .invoke(user.clone(), command("install"))
            .await
            .unwrap_err()
            .status_code,
        403
    );
    assert!(plugin.calls.lock().unwrap().is_empty());
    assert_eq!(
        *plugin.checks.lock().unwrap(),
        0,
        "no update check for a non-operator"
    );

    let status = surface.query(operator.clone(), view()).await.unwrap();
    assert_eq!(status.items[0]["state"], "not_installed");
    assert_eq!(status.items[0]["ok"], true);
    // Opening Plugins looks for newer engine releases before answering.
    assert_eq!(*plugin.checks.lock().unwrap(), 1);

    let installed = surface
        .invoke(operator.clone(), command("install"))
        .await
        .unwrap()
        .output;
    assert_eq!(
        installed,
        json!({
            "state": "installed",
            "active": true,
            "restart_needed": false,
            "turned_off": false,
            "release": "engine-v0",
            "source": "https://github.com/example/engine",
            "engine": "open-computer-use",
            "engines": [],
            "ok": true,
        })
    );

    // The engine the person picked reaches the host.
    let failed = surface
        .invoke(
            operator.clone(),
            command_with(json!({"action": "install", "engine": "cua-driver"})),
        )
        .await
        .unwrap()
        .output;
    assert_eq!(failed["ok"], false);
    assert_eq!(failed["error"], "Could not download the engine.");
    assert_eq!(failed["state"], "installed");

    let removed = surface
        .invoke(operator.clone(), command("remove"))
        .await
        .unwrap()
        .output;
    assert_eq!(removed["state"], "not_installed");
    assert!(
        surface
            .invoke(operator, command("delete-everything"))
            .await
            .is_err()
    );
    assert_eq!(
        *plugin.calls.lock().unwrap(),
        ["install:default", "install:cua-driver", "remove"]
    );
}

#[test]
fn a_window_tree_reaches_the_model_in_full_not_behind_result_read() {
    use ironclaw_loop_contracts::{ObservationTrust, ToolObservationStatus};

    // A real Outlook state read is 4-20 KB: past the generic 3 KB first look.
    let tree = "\t12 row Inbox message from a sender\n".repeat(150);
    let output = serde_json::json!({"ok": true, "result": tree});
    let serialized = serde_json::to_vec(&output).expect("serialize");
    let result_ref = ironclaw_turns::LoopResultRef::new("result:cu_run.1").expect("result ref");
    let first_look = ModelVisibleToolObservation {
        schema_version: 1,
        status: ToolObservationStatus::Success,
        summary: "Tool completed; preview is a bounded JSON view.".to_string(),
        detail: ToolObservationDetail::ResultReference {
            result_ref: result_ref.as_str().to_string(),
            byte_len: serialized.len() as u64,
            preview: Some("{\"content\":{\"ok\":true}}".to_string()),
            structured_json_view: true,
            total_bytes: Some(serialized.len() as u64),
            next_offset: None,
            item_count: None,
        },
        artifacts: Vec::new(),
        recovery: None,
        trust: ObservationTrust::UntrustedToolOutput,
    };

    let observation = inline_observation(first_look, &result_ref, &serialized);

    assert_eq!(
        observation.summary,
        "Tool completed; preview contains the full result."
    );
    let ToolObservationDetail::ResultReference {
        preview,
        structured_json_view,
        ..
    } = observation.detail
    else {
        panic!("expected a result reference");
    };
    let preview = preview.expect("preview");
    // The engine's own text, as Hermes shows it: real newlines, no JSON page
    // around it (escaped twice, the tree read as noise and models re-read it).
    assert_eq!(preview, tree);
    assert!(!structured_json_view);

    // A failure keeps its JSON (code and message stay separate fields).
    let failed = serde_json::to_vec(&serde_json::json!({
        "ok": false, "code": "app_not_found", "message": "no such app"
    }))
    .expect("serialize");
    let observation = inline_observation(
        ModelVisibleToolObservation {
            summary: "Tool completed; preview is a bounded JSON view.".to_string(),
            ..observation_for(&result_ref, failed.len())
        },
        &result_ref,
        &failed,
    );
    let ToolObservationDetail::ResultReference {
        structured_json_view,
        ..
    } = observation.detail
    else {
        panic!("expected a result reference");
    };
    assert!(structured_json_view);

    // A Spotify-sized tree (80 KB) keeps its first whole lines, not a bare
    // `{"ok":true}`, and the observation still fits a stored tool result.
    let long_tree = "\t\t\t42 row Chicago, Michael Jackson, Xscape\n".repeat(2000);
    let long = serde_json::to_vec(&serde_json::json!({"ok": true, "result": long_tree}))
        .expect("serialize");
    let observation =
        inline_observation(observation_for(&result_ref, long.len()), &result_ref, &long);
    assert_eq!(
        observation.summary,
        "Tool completed; preview holds the first part of a long result."
    );
    let stored = serde_json::to_value(&observation).expect("observation json");
    let ToolObservationDetail::ResultReference { preview, .. } = observation.detail else {
        panic!("expected a result reference");
    };
    let preview = preview.expect("preview");
    assert!(preview.starts_with("\t\t\t42 row Chicago"));
    assert!(preview.contains("\n(tree cut at"));
    assert!(preview.len() <= 32 * 1024);
    let line = "\t\t\t42 row Chicago, Michael Jackson, Xscape\n";
    let kept = preview.split("\n(tree cut").next().expect("kept lines");
    assert_eq!(kept.len() % line.len(), line.len() - 1, "cut on a line end");
    ironclaw_threads::ToolResultReferenceEnvelope::with_model_observation(
        result_ref.as_str(),
        ironclaw_threads::ToolResultSafeSummary::new("get_app_state done").expect("summary"),
        stored,
    )
    .expect("a cut tree fits the stored observation cap");
}

fn observation_for(
    result_ref: &ironclaw_turns::LoopResultRef,
    byte_len: usize,
) -> ModelVisibleToolObservation {
    use ironclaw_loop_contracts::{ObservationTrust, ToolObservationStatus};
    ModelVisibleToolObservation {
        schema_version: 1,
        status: ToolObservationStatus::Success,
        summary: String::new(),
        detail: ToolObservationDetail::ResultReference {
            result_ref: result_ref.as_str().to_string(),
            byte_len: byte_len as u64,
            preview: Some("{\"content\":{\"ok\":false}}".to_string()),
            structured_json_view: true,
            total_bytes: Some(byte_len as u64),
            next_offset: None,
            item_count: None,
        },
        artifacts: Vec::new(),
        recovery: None,
        trust: ObservationTrust::UntrustedToolOutput,
    }
}

/// Accepts every command (a thread its caller owns), else like
/// [`NotFoundSurface`].
/// Accepts every command; a cancel answers whether the run had already
/// finished.
struct AcceptsCommands {
    already_terminal: bool,
}

#[async_trait]
impl ProductSurface for AcceptsCommands {
    async fn invoke(
        &self,
        _caller: ProductSurfaceCaller,
        _request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        Ok(ProductSurfaceInvokeResponse {
            output: json!({"already_terminal": self.already_terminal}),
        })
    }

    async fn query(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        NotFoundSurface.query(caller, request).await
    }

    async fn stream_events(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        NotFoundSurface.stream_events(caller, request).await
    }
}

/// The chat's Stop (a CLI thread's too, which has no process journal the
/// stop observer would see) stops the thread's computer use once the thread's
/// owner had it accepted; a refused cancel stops nothing.
#[tokio::test]
async fn an_accepted_chat_stop_stops_the_threads_computer_use() {
    let caller = ProductSurfaceCaller::new(
        TenantId::new("t1").unwrap(),
        UserId::new("alice").unwrap(),
        None,
        None,
    );
    let cancel = || ProductSurfaceInvokeRequest {
        operation_id: CapabilityId::new(crate::reborn_services::CANCEL_RUN_COMMAND_ID).unwrap(),
        input: json!({"thread_id": "thread-cli", "run_id": "run-1"}),
        activity_id: ironclaw_host_api::ids::ActivityId::new(),
    };
    let sessions = FakeSessions::new();
    let surface = wrap_surface(
        Arc::new(AcceptsCommands {
            already_terminal: false,
        }),
        Some(Arc::clone(&sessions)),
        fixed_readiness(true),
        FakePlugin::new() as Arc<dyn ComputerUsePluginHost>,
    );
    surface.invoke(caller.clone(), cancel()).await.unwrap();
    assert_eq!(sessions.calls(), ["stopped:thread-cli"]);

    // The run had already finished: the cancel stopped nothing, so the
    // thread's next run is not held.
    let late = FakeSessions::new();
    let surface = wrap_surface(
        Arc::new(AcceptsCommands {
            already_terminal: true,
        }),
        Some(Arc::clone(&late)),
        fixed_readiness(true),
        FakePlugin::new() as Arc<dyn ComputerUsePluginHost>,
    );
    surface.invoke(caller.clone(), cancel()).await.unwrap();
    assert!(late.calls().is_empty(), "a late cancel holds nothing");

    let refused = FakeSessions::new();
    let surface = wrap_surface(
        Arc::new(NotFoundSurface),
        Some(Arc::clone(&refused)),
        fixed_readiness(true),
        FakePlugin::new() as Arc<dyn ComputerUsePluginHost>,
    );
    assert!(surface.invoke(caller, cancel()).await.is_err());
    assert!(
        refused.calls().is_empty(),
        "not the caller's: nothing stops"
    );
}
