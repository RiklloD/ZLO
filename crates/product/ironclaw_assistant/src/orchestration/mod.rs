//! Product-tier wiring of the `ironclaw_orchestrator` engine: IronClaw's
//! agent loop as the first orchestrator runtime, the product-surface
//! decorator that routes threads through the engine, the journal observer
//! that reports turn lifecycle, the per-model-call telemetry tap, and the `t3_*` model tools.

mod ahead;
mod asking_bridge;
mod branch_names;
pub(crate) mod cli_attachments;
mod cli_manager_bridge;
mod cli_updates;
mod deciding;
mod devices;
mod environments_bridge;
mod external;
#[cfg(test)]
mod external_steer_row_tests;
#[cfg(test)]
mod external_tests;
mod hermes_keys;
mod history;
mod history_ingest;
#[cfg(test)]
mod history_tests;
mod inbox;
mod inbox_cache;
mod made;
mod mentions;
#[cfg(test)]
mod mentions_surface_tests;
pub(crate) mod mission;
#[cfg(test)]
mod mission_reading_tests;
#[cfg(test)]
mod mission_tests;
mod nova_bridge;
mod nova_tools;
mod observer;
mod outcomes;
mod parked;
mod plugins;
mod profile_context;
mod profile_icon;
mod profiles;
mod project_folders;
mod repo_surface;
#[cfg(test)]
mod repo_surface_tests;
mod runtime;
#[cfg(test)]
mod schedule_surface_tests;
mod schedules;
mod script_ops;
mod session_import;
mod settings_tools;
mod standing;
#[cfg(test)]
mod standing_tests;
mod stitched;
mod store_skill_files;
mod surface;
mod telemetry;
mod tools;
#[cfg(test)]
mod unpark_surface_tests;
mod workspace;

pub use cli_manager_bridge::{CLI_MANAGER_CHANGE_TOOL_NAME, CLI_MANAGER_TOOL_NAME};
pub use environments_bridge::{ENVIRONMENTS_FORGET_TOOL_NAME, ENVIRONMENTS_TOOL_NAME};
pub use hermes_keys::HermesKeySource;
pub use history::{
    HISTORY_SEARCH_CAPABILITY_ID, HISTORY_SEARCH_TOOL_NAME, HistorySearchSurface,
    history_search_capability, history_search_input_schema, register_history_bridge_tool,
    wrap_surface as wrap_history_search,
};
pub use mission::MissionGateSources;
pub use nova_bridge::register_host_bridge_tools;
pub use nova_tools::{NovaSurfaceHandle, nova_capabilities, orchestrator_or_nova_capabilities};
pub use observer::OrchestratorProcessObserver;
pub use plugins::{
    PLUGIN_CALL_TOOL_NAME, PLUGINS_CAPABILITY_ID, PLUGINS_TOOL_NAME, PluginCall, PluginCallOutcome,
    PluginHost, PluginHostError, PluginInfo, RunPlugins, ThreadPlugins, always_asks,
    apply_to_grants as apply_plugins_to_grants, group_plugins, plugins_capability,
    profile_autoloads, register_plugin_bridge_tools,
};
pub use profile_context::{CliProfileContext, ProfileSkillFilter, SkillFiles, UserSkillFiles};
pub use profiles::{
    ProfileHome, ProfileSupermemoryBindings, profile_identity_source, profile_surface_resolver,
};
pub use project_folders::{ProjectFolders, WorkingFolder};
pub use runtime::{AgentLoopRuntime, IRONCLAW_RUNTIME_ID};
pub use script_ops::ProductScriptOps;
pub use settings_tools::{SETTINGS_CHANGE_TOOL_NAME, SETTINGS_TOOL_NAME};
pub use store_skill_files::StoreUserSkillFiles;
pub use surface::OrchestratedProductSurface;
pub use telemetry::OrchestratorTelemetrySink;
pub use tools::orchestrator_capabilities;
pub use workspace::{NoWorkspaceFolders, WorkspaceFolders};

use std::sync::Arc;

use ironclaw_cli_providers::bridge::CliBridge;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_product_contracts::operator_llm::NativeModelRoutes;
use ironclaw_product_contracts::surface::ProductSurface;

/// How long after a start the agent programs have been heard from, and how
/// often a Nova without a model of her own is looked at again: her provider
/// may still have to sign in.
const NOVAS_MODEL_AFTER: std::time::Duration = std::time::Duration::from_secs(10);
const NOVAS_MODEL_TRIES: u32 = 30;

/// A Nova from before she had a model of her own keeps the one she runs on
/// ([`Engine::keep_novas_models`]), also when nobody writes to her before
/// another default is chosen.
fn keep_novas_models(engine: &Arc<Engine>) {
    let engine = Arc::downgrade(engine);
    tokio::spawn(async move {
        for n in 1..=NOVAS_MODEL_TRIES {
            tokio::time::sleep(NOVAS_MODEL_AFTER * n).await;
            let Some(engine) = engine.upgrade() else {
                return;
            };
            match engine.keep_novas_models().await {
                Ok(true) => return,
                Ok(false) => {}
                Err(error) => tracing::debug!(%error, "Nova's model not kept yet"),
            }
        }
    });
}

/// Route threads through `engine`: IronClaw's agent loop becomes its runtime
/// (acting on the undecorated `inner`, so automatic turns are not mistaken for
/// user activity), the tick loop starts, and the orchestrating decorator is
/// returned; `cli_bridge` streams CLI threads and answers their tool-call
/// approvals; `routes` lists the other providers a thread may run on;
/// `workspace` names the host folder of each caller's `/workspace`, which
/// `@`-mentions of workspace paths read from; `triage_sessions` is the
/// backend's triage folder, whose prepared sessions a playbook link brings
/// inline. Falls back to `inner` when the runtime cannot be built.
///
/// Once per engine: every call adds its own listeners and loops, so a second
/// one asks the task models again for every finished turn. The runtime keeps
/// what this returns and hands it to all who need a surface
/// (`RebornRuntime::product_surface`).
#[expect(
    clippy::too_many_arguments,
    reason = "the composition root hands over each collaborator once; a bundle would only rename them"
)]
pub fn orchestrate(
    engine: &Arc<Engine>,
    inner: Arc<dyn ProductSurface>,
    session_extension_id: Option<String>,
    cli_bridge: Option<Arc<CliBridge>>,
    routes: Option<Arc<dyn NativeModelRoutes>>,
    workspace: Arc<dyn WorkspaceFolders>,
    triage_sessions: Option<std::path::PathBuf>,
    inbox_hints: Arc<crate::inbox_hints::InboxHintBus>,
    mission_hints: Arc<crate::mission_hints::MissionHintBus>,
    mission_gates: MissionGateSources,
) -> Arc<dyn ProductSurface> {
    match AgentLoopRuntime::new(Arc::clone(&inner), session_extension_id, routes) {
        Ok(agent_loop) => engine.register_runtime(Arc::new(agent_loop)),
        Err(error) => {
            tracing::warn!(%error, "orchestrator runtime unavailable; threads run unorchestrated");
            return inner;
        }
    }
    engine.set_schedule_planner(Arc::new(schedules::RoutineSchedulePlanner::local()));
    engine.add_turn_listener(Arc::new(
        crate::inbox_hints::InboxHintTurnCompletedListener::new(Arc::clone(&inbox_hints)),
    ));
    engine.add_turn_listener(Arc::new(
        crate::mission_hints::MissionHintTurnCompletedListener::new(Arc::clone(&mission_hints)),
    ));
    if let Some(bridge) = &cli_bridge {
        let store = engine.store().clone();
        let (mission, inbox) = (Arc::clone(&mission_hints), Arc::clone(&inbox_hints));
        crate::doing::follow_cli_turns(bridge, store, mission, inbox);
    }
    devices::tell_apps(engine, &mission_hints);
    engine.start(std::time::Duration::from_secs(2));
    let surface: Arc<dyn ProductSurface> = Arc::new(
        OrchestratedProductSurface::new(inner, Arc::clone(engine), cli_bridge)
            .with_workspace_folders(Arc::clone(&workspace))
            .with_triage_sessions(triage_sessions)
            .with_inbox_hints(Arc::clone(&inbox_hints))
            .with_mission_hints(Arc::clone(&mission_hints))
            .with_mission_gate_sources(mission_gates),
    );
    let scan_after = inbox::STARTUP_SCAN_AFTER;
    inbox::title_on_completion(engine, &surface, Some(inbox_hints), scan_after);
    keep_novas_models(engine);
    nova_tools::care::Keeper::start(engine, &surface, Some(Arc::clone(&mission_hints)));
    outcomes::outcomes_on_completion(engine, &surface, workspace, Some(mission_hints));
    surface
}
