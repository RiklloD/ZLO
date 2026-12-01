//! Computer use's real capabilities (`ironclaw_assistant::computer_use`)
//! through the shared synthetic gate over the production settings: a tool
//! the engine marks read-only runs without an approval (and is the only kind
//! an unattended run is offered); an acting tool parks on the person, and
//! its thread's engine is warmed meanwhile.

use std::sync::Mutex;

use ironclaw_host_api::capability_surface::CapabilitySurfacePolicy;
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
}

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
    async fn thread_stopped(&self, _: &TenantId, _: &ThreadId) {}
    async fn turn_ended(&self, _: &TenantId, _: &ThreadId) {}
}

#[tokio::test]
async fn a_reading_tool_runs_unasked_and_an_acting_one_parks_and_warms_the_engine() {
    let (_dir, engine) = engine().await;
    let thread = thread_on(&engine, "computer-use-reads", None).await;
    let settings = production_settings(
        FlakyOverrides::new(),
        Arc::new(in_memory_backed_auto_approve_setting_store()),
        Some(Arc::clone(&engine)),
    );
    let sessions = Arc::new(Recording::default());
    let capabilities =
        ironclaw_assistant::computer_use::computer_use_capabilities(Arc::clone(&sessions), user())
            .unwrap();

    // Unattended runs (nobody can approve) are offered the reading tool
    // only: a scheduled run may read the screen, never act on it.
    let unattended = CapabilitySurfacePolicy::allow_all().without_approval_gated();
    let offered: Vec<bool> = capabilities
        .iter()
        .map(|capability| capability.admitted_by(&unattended))
        .collect();
    assert_eq!(offered, [true, false], "list_windows yes, click no");

    let gate = gate_over(
        settings,
        capabilities,
        Arc::new(AtomicUsize::new(0)),
        run_on(&thread).await,
    )
    .await;
    let scope = gate.run.acting_resource_scope(&user());

    let (read, _) = gate.call_tool("computer_use_list_windows").await;
    assert_eq!(read.kind(), "done", "{read:?}");
    assert_eq!(*sessions.calls.lock().unwrap(), ["list_windows"]);
    assert!(
        gate.stores
            .approval_requests
            .records_for_scope(&scope)
            .await
            .unwrap()
            .is_empty(),
        "a read raises no approval request"
    );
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
    assert_eq!(warmed[0].0.thread_id, thread);
    assert_eq!(warmed[0].0.user_id, user());
    assert_eq!(warmed[0].1.as_deref(), Some("click"));
}
