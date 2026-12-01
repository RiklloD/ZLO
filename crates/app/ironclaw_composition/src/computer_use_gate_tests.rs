//! Computer use's real capabilities (`ironclaw_assistant::computer_use`)
//! through the shared synthetic gate over the production settings: a tool
//! the engine marks read-only runs without an approval, yet the person's
//! own setting for it still rules (Disabled denies, Ask each time asks,
//! unreadable settings refuse); an acting tool parks on the person, and its
//! thread's engine is warmed meanwhile, unless the thread is read-only,
//! which refuses it before anyone is asked. An unattended run is offered no
//! computer use unless its automation names a reading tool.

use std::sync::Mutex;

use ironclaw_approvals::{CapabilityPermissionOverride, CapabilityPermissionOverrideInput};
use ironclaw_host_api::{capability_surface::CapabilitySurfacePolicy, ids::CapabilityId};
use ironclaw_product_contracts::computer_use::{
    ComputerUseControlAction, ComputerUseEngineBinding, ComputerUseFrameRequest,
    ComputerUseSession, ComputerUseSessions, ComputerUseToolEffect, ComputerUseToolSpec,
};

use super::*;

/// Records calls and warm starts; nothing touches a screen.
#[derive(Default)]
struct Recording {
    calls: Mutex<Vec<String>>,
    warmed: Mutex<Vec<(ComputerUseSession, Option<String>)>>,
    /// The thread is set to read-only: acting tools are refused.
    read_only: AtomicBool,
}

const READ: &str = "computer_use.cua-driver.list_windows";
const ACT: &str = "computer_use.cua-driver.click";

fn spec(name: &str, effect: ComputerUseToolEffect) -> ComputerUseToolSpec {
    ComputerUseToolSpec {
        name: name.to_string(),
        description: name.to_string(),
        input_schema: json!({"type": "object"}),
        engine: Some("cua-driver".to_string()),
        generation: None,
        effect,
    }
}

#[async_trait]
impl ComputerUseSessions for Recording {
    fn tools(&self) -> Arc<[ComputerUseToolSpec]> {
        vec![
            spec("list_windows", ComputerUseToolEffect::Read),
            spec("click", ComputerUseToolEffect::Act),
        ]
        .into()
    }
    fn pointer(&self) -> Option<String> {
        None
    }
    async fn call_tool(
        &self,
        _scope: ResourceScope,
        _engine: Option<&ComputerUseEngineBinding>,
        tool: &str,
        _input: Value,
    ) -> Value {
        self.calls.lock().unwrap().push(tool.to_string());
        json!({"ok": true, "result": "windows"})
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
    fn prewarm(&self, session: &ComputerUseSession, tool: Option<&str>) {
        self.warmed
            .lock()
            .unwrap()
            .push((session.clone(), tool.map(str::to_string)));
    }
    fn refusal_before_approval(&self, _: &ComputerUseSession, tool: &str) -> Option<Value> {
        (tool == "click" && self.read_only.load(Ordering::SeqCst))
            .then(|| json!({"ok": false, "code": "read_only", "error": "read-only thread"}))
    }
    async fn thread_stopped(&self, _: &TenantId, _: &ThreadId) {}
    async fn turn_ended(&self, _: &TenantId, _: &ThreadId) {}
}

/// Set the person's own permission for `capability`, as the Tools page does.
async fn set_override(
    overrides: &FlakyOverrides,
    capability: &str,
    state: CapabilityPermissionOverride,
) {
    use ironclaw_approvals::CapabilityPermissionOverrideStorePort as _;
    overrides
        .set(CapabilityPermissionOverrideInput {
            scope: ResourceScope {
                tenant_id: tenant(),
                user_id: user(),
                agent_id: None,
                project_id: None,
                mission_id: None,
                thread_id: None,
                invocation_id: ironclaw_host_api::ids::InvocationId::new(),
            },
            capability_id: CapabilityId::new(capability).unwrap(),
            state,
            updated_by: Principal::User(user()),
        })
        .await
        .unwrap();
}

/// The computer-use gate over the production settings with `overrides`.
async fn computer_use_gate(
    name: &str,
    overrides: Arc<FlakyOverrides>,
) -> (tempfile::TempDir, Gate, Arc<Recording>) {
    let (dir, engine) = engine().await;
    let thread = thread_on(&engine, name, None).await;
    let settings = production_settings(
        overrides,
        Arc::new(in_memory_backed_auto_approve_setting_store()),
        Some(Arc::clone(&engine)),
    );
    let sessions = Arc::new(Recording::default());
    let capabilities =
        ironclaw_assistant::computer_use::computer_use_capabilities(Arc::clone(&sessions), user())
            .unwrap();
    let gate = gate_over(
        settings,
        capabilities,
        Arc::new(AtomicUsize::new(0)),
        run_on(&thread).await,
    )
    .await;
    (dir, gate, sessions)
}

impl Gate {
    async fn approval_requests(&self) -> usize {
        let scope = self.run.acting_resource_scope(&user());
        self.stores
            .approval_requests
            .records_for_scope(&scope)
            .await
            .unwrap()
            .len()
    }
}

#[tokio::test]
async fn a_reading_tool_runs_unasked_and_an_acting_one_parks_and_warms_the_engine() {
    let (_dir, gate, sessions) =
        computer_use_gate("computer-use-reads", FlakyOverrides::new()).await;

    let (read, _) = gate.call_tool("computer_use_list_windows").await;
    assert_eq!(read.kind(), "done", "{read:?}");
    assert_eq!(*sessions.calls.lock().unwrap(), ["list_windows"]);
    assert_eq!(gate.approval_requests().await, 0, "a read asks nothing");
    assert!(sessions.warmed.lock().unwrap().is_empty());

    let (act, _) = gate.call_tool("computer_use_click").await;
    assert!(matches!(act, Resolution::Blocked(_)), "{act:?}");
    assert_eq!(
        *sessions.calls.lock().unwrap(),
        ["list_windows"],
        "the click waits for the person"
    );
    let warmed = sessions.warmed.lock().unwrap().clone();
    assert_eq!(warmed.len(), 1);
    assert_eq!(warmed[0].0.thread_id, gate.run.scope.thread_id);
    assert_eq!(warmed[0].0.user_id, user());
    assert_eq!(warmed[0].1.as_deref(), Some("click"));
}

/// The person's own setting for a reading tool still rules: Disabled
/// refuses it, Ask each time asks every call, and unreadable settings
/// refuse it as they refuse an acting one.
#[tokio::test]
async fn a_reading_tool_honours_disabled_ask_each_time_and_unreadable_settings() {
    let overrides = FlakyOverrides::new();
    let (_dir, gate, sessions) =
        computer_use_gate("computer-use-read-settings", overrides.clone()).await;

    set_override(&overrides, READ, CapabilityPermissionOverride::Disabled).await;
    let (disabled, _) = gate.call_tool("computer_use_list_windows").await;
    assert_eq!(disabled.kind(), "denied", "{disabled:?}");
    assert!(sessions.calls.lock().unwrap().is_empty(), "no screenshot");
    assert_eq!(gate.approval_requests().await, 0);

    set_override(&overrides, READ, CapabilityPermissionOverride::AskEachTime).await;
    let (asked, _) = gate.call_tool("computer_use_list_windows").await;
    assert!(matches!(asked, Resolution::Blocked(_)), "{asked:?}");
    let (again, _) = gate.call_tool("computer_use_list_windows").await;
    assert!(matches!(again, Resolution::Blocked(_)), "asks each call");
    assert_eq!(gate.approval_requests().await, 2);
    assert!(sessions.calls.lock().unwrap().is_empty());

    overrides.failing.store(true, Ordering::SeqCst);
    match gate.call_tool("computer_use_list_windows").await.0 {
        Resolution::Denied(denial) => assert_eq!(
            denial.reason_kind,
            Some(ironclaw_host_api::decision::DenyReason::SettingsUnavailable)
        ),
        other => panic!("unreadable settings refuse a read, got {other:?}"),
    }
    assert!(sessions.calls.lock().unwrap().is_empty());
}

/// On a thread set to read-only an acting tool is refused before anyone is
/// asked (no approval request, no warm start); reading tools still run.
#[tokio::test]
async fn a_read_only_thread_refuses_an_acting_tool_without_asking() {
    let (_dir, gate, sessions) =
        computer_use_gate("computer-use-read-only", FlakyOverrides::new()).await;
    sessions.read_only.store(true, Ordering::SeqCst);

    let (act, _) = gate.call_tool("computer_use_click").await;
    assert_eq!(act.kind(), "done", "answered with the refusal: {act:?}");
    assert_eq!(gate.approval_requests().await, 0, "nobody is asked");
    assert!(sessions.warmed.lock().unwrap().is_empty());
    assert!(sessions.calls.lock().unwrap().is_empty());

    let (read, _) = gate.call_tool("computer_use_list_windows").await;
    assert_eq!(read.kind(), "done");
    assert_eq!(*sessions.calls.lock().unwrap(), ["list_windows"]);
}

/// A run nobody started by hand (a scheduled automation) gets no computer
/// use by default. An automation that declares a reading tool by name gets
/// that one; an acting tool never runs unattended, named or not — not even on
/// a fire that could park on an approval. An allowlist the run did not
/// declare (a thread profile's) is not a declaration.
#[tokio::test]
async fn unattended_runs_get_computer_use_reads_only_when_declared() {
    let capabilities = ironclaw_assistant::computer_use::computer_use_capabilities(
        Arc::new(Recording::default()),
        user(),
    )
    .unwrap();
    let offered = |policy: &CapabilitySurfacePolicy| -> Vec<bool> {
        capabilities
            .iter()
            .map(|capability| capability.admitted_by(policy))
            .collect()
    };
    let id = |raw: &str| CapabilityId::new(raw).unwrap();

    // A scheduled fire keeps its approval channel; suggestions have none.
    let fire = CapabilitySurfacePolicy::allow_all().unattended([]);
    assert_eq!(offered(&fire), [false, false], "none by default");
    let cannot_ask = CapabilitySurfacePolicy::allow_all()
        .without_approval_gated()
        .unattended([]);
    assert_eq!(offered(&cannot_ask), [false, false], "none by default");

    let other_tools = CapabilitySurfacePolicy::allow_only([id("builtin.read_file")])
        .unattended([id("builtin.read_file")]);
    assert_eq!(offered(&other_tools), [false, false]);

    let profile_listed = CapabilitySurfacePolicy::allow_only([id(READ), id(ACT)]).unattended([]);
    assert_eq!(offered(&profile_listed), [false, false]);

    let declared =
        CapabilitySurfacePolicy::allow_only([id(READ), id(ACT)]).unattended([id(READ), id(ACT)]);
    assert_eq!(
        offered(&declared),
        [true, false],
        "list_windows when declared, click never"
    );
    assert_eq!(
        offered(&declared.clone().without_approval_gated()),
        [true, false]
    );

    let attended = CapabilitySurfacePolicy::allow_all();
    assert_eq!(offered(&attended), [true, true]);
}
