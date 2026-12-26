//! Nova's tools for a CLI agent (Claude Code), over the bridge's MCP route.
//!
//! On a computer whose own model provider is not signed in, Nova runs on the
//! coding-agent CLI the person uses. The boundaries are the loop's
//! (`nova_tools`): the tools exist only on Nova's thread, that thread has no
//! others (`ThreadRecord::host_tools_only` closes both the CLI's own and the
//! rest of this route), and a run the person did not start may look, show and
//! propose work but change nothing.

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use ironclaw_cli_providers::bridge::{CliBridge, SessionGrant};
use ironclaw_cli_providers::bridge_tools::{BridgeCallApproval, BridgeToolProvider};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::ThreadRecord;
use ironclaw_product_contracts::surface::ProductSurfaceCaller;
use serde_json::{Value, json};

use super::cli_manager_bridge::tool_error;
use super::nova_tools::{NovaSurfaceHandle, nova_tool_specs, open_desk, run_nova_tool};

struct NovaBridgeTools {
    engine: Weak<Engine>,
    surface: Arc<NovaSurfaceHandle>,
}

/// Everything a CLI session can manage of ZLO itself: the coding agents, the
/// linked computers, the settings, and Mission Control for Nova's own thread; and the way
/// to ask the person something.
pub fn register_host_bridge_tools(
    bridge: &Arc<CliBridge>,
    engine: &Arc<Engine>,
    nova: &Arc<NovaSurfaceHandle>,
) {
    super::asking_bridge::register_asking_bridge_tool(bridge, engine);
    super::cli_manager_bridge::register_cli_manager_bridge_tool(bridge, engine);
    super::environments_bridge::register_environments_bridge_tool(bridge, engine);
    super::settings_tools::register_settings_bridge_tools(bridge, engine, nova);
    register_nova_bridge_tools(bridge, engine, nova);
    open_desk(engine, nova);
}

/// Offer Nova's tools to the CLI session of Nova's thread, and to no other.
fn register_nova_bridge_tools(
    bridge: &CliBridge,
    engine: &Arc<Engine>,
    surface: &Arc<NovaSurfaceHandle>,
) {
    bridge.add_tool_provider(Arc::new(NovaBridgeTools {
        engine: Arc::downgrade(engine),
        surface: Arc::clone(surface),
    }));
}

#[async_trait]
impl BridgeToolProvider for NovaBridgeTools {
    fn provider_id(&self) -> Option<&'static str> {
        Some("nova")
    }

    /// None in general: they depend on the thread ([`Self::tools_for`]).
    fn tools(&self) -> Vec<Value> {
        Vec::new()
    }

    fn tools_for(&self, _grant: &SessionGrant, thread: Option<&ThreadRecord>) -> Vec<Value> {
        if !thread.is_some_and(ThreadRecord::host_tools_only) {
            return Vec::new();
        }
        nova_tool_specs()
            .into_iter()
            .map(|(name, description, schema)| {
                json!({"name": name, "description": description, "inputSchema": schema})
            })
            .collect()
    }

    fn handles(&self, name: &str) -> bool {
        nova_tool_specs().iter().any(|(tool, ..)| *tool == name)
    }

    fn serves_closed_threads(&self) -> bool {
        true
    }

    /// They read, show, or do what the person just asked for, by the
    /// operations the person's own clicks use: nothing here waits for an
    /// approval.
    async fn call_approval(&self, _grant: &SessionGrant, _name: &str) -> BridgeCallApproval {
        BridgeCallApproval::Allow
    }

    /// Without the run it came from, a call counts as nobody's message.
    async fn call(&self, thread: &ThreadRecord, name: &str, arguments: &Value) -> Value {
        self.run(thread, None, name, arguments).await
    }

    async fn call_in_run(
        &self,
        thread: &ThreadRecord,
        run_id: &str,
        name: &str,
        arguments: &Value,
    ) -> Value {
        self.run(thread, Some(run_id), name, arguments).await
    }
}

impl NovaBridgeTools {
    async fn run(
        &self,
        thread: &ThreadRecord,
        run_id: Option<&str>,
        name: &str,
        arguments: &Value,
    ) -> Value {
        if !thread.host_tools_only() {
            return tool_error("not_nova", "Only Nova has the mission tools.");
        }
        let Some(engine) = self.engine.upgrade() else {
            return tool_error("unavailable", "ZLO is shutting down.");
        };
        let unattended = run_id.is_none_or(|run| {
            engine
                .unattended_runs()
                .run_unattended(&thread.thread_id, Some(run))
        });
        let scope = &thread.scope;
        let caller = ProductSurfaceCaller::new(
            scope.tenant_id.clone(),
            scope.user_id.clone(),
            scope.agent_id.clone(),
            scope.project_id.clone(),
        );
        let said = run_nova_tool(
            &engine,
            &self.surface,
            thread.thread_id.clone(),
            caller,
            (name, arguments),
            unattended,
        )
        .await;
        // Plain text, not a JSON document: it is only ever read by a model.
        let (text, failed) = match said {
            Ok(text) => (text, false),
            Err(refusal) => (refusal.message, true),
        };
        json!({"content": [{"type": "text", "text": text}], "isError": failed})
    }
}

#[cfg(test)]
#[path = "nova_bridge_tests.rs"]
pub(super) mod tests;
