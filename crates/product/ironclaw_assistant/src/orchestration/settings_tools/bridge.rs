//! The settings tools for the coding-agent CLIs, over the bridge's MCP route.
//!
//! The change tool holds its own approval gate, as `plugin_call` does: the
//! route's gate knows a call by its tool name alone, and here the setting
//! decides whether Full access covers it. So the outer call passes, and the
//! person is asked once, about the exact change.

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use ironclaw_cli_providers::bridge::{CliBridge, SessionGrant};
use ironclaw_cli_providers::bridge_tools::{BridgeCallApproval, BridgeToolProvider};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::ThreadRecord;
use ironclaw_product_contracts::surface::ProductSurfaceCaller;
use serde_json::{Value, json};

use super::keys::Change;
use super::{
    Desk, SETTINGS_CHANGE_TOOL_NAME, SETTINGS_TOOL_NAME, refuse, refused, run, specs, store,
};
use crate::orchestration::cli_manager_bridge::tool_answer;
use crate::orchestration::nova_tools::{NovaSurfaceHandle, Refusal};

struct SettingsBridgeTools {
    engine: Weak<Engine>,
    bridge: Weak<CliBridge>,
    handle: Arc<NovaSurfaceHandle>,
}

/// Offer [`SETTINGS_TOOL_NAME`] and [`SETTINGS_CHANGE_TOOL_NAME`] to CLI
/// sessions through the bridge's MCP route.
pub(in crate::orchestration) fn register_settings_bridge_tools(
    bridge: &Arc<CliBridge>,
    engine: &Arc<Engine>,
    handle: &Arc<NovaSurfaceHandle>,
) {
    bridge.add_tool_provider(Arc::new(SettingsBridgeTools {
        engine: Arc::downgrade(engine),
        bridge: Arc::downgrade(bridge),
        handle: Arc::clone(handle),
    }));
}

impl SettingsBridgeTools {
    async fn answer(
        &self,
        thread: &ThreadRecord,
        run_id: &str,
        name: &str,
        arguments: &Value,
    ) -> Result<Value, Refusal> {
        let scope = &thread.scope;
        let caller = ProductSurfaceCaller::new(
            scope.tenant_id.clone(),
            scope.user_id.clone(),
            scope.agent_id.clone(),
            scope.project_id.clone(),
        );
        if name == SETTINGS_CHANGE_TOOL_NAME {
            self.allowed(thread, run_id, caller.clone(), arguments)
                .await?;
        }
        run(&self.handle, caller, name, arguments).await
    }

    /// The person allowed this exact change, in the turn that asked for it.
    async fn allowed(
        &self,
        thread: &ThreadRecord,
        run_id: &str,
        caller: ProductSurfaceCaller,
        arguments: &Value,
    ) -> Result<(), Refusal> {
        let (Some(engine), Some(bridge)) = (self.engine.upgrade(), self.bridge.upgrade()) else {
            return Err(refuse("unavailable", "ZLO is shutting down."));
        };
        let change = Change::parse(arguments)?;
        let desk = Desk::open(&self.handle, caller)?;
        desk.allows(&change.key)?;
        if engine
            .unattended_runs()
            .run_unattended(&thread.thread_id, Some(run_id))
        {
            return Err(refuse(
                "nobody_here",
                "Nobody started this run by hand, so it cannot change settings. Say what you \
                 would change, and the person decides.",
            ));
        }
        // The bridge's own gate knows nothing of the per-tool setting; the
        // loop's refuses such a call before it gets here.
        if store::is_disabled(&desk, SETTINGS_CHANGE_TOOL_NAME).await? {
            return Err(refuse(
                "disabled",
                "The person switched this tool off in Settings → Permissions.",
            ));
        }
        let now = desk.now(&change.key).await;
        let shown = Value::String(change.shown(now.as_ref()));
        let decision = if change.key.always_asks() {
            bridge
                .request_approval_always(
                    &thread.thread_id,
                    run_id,
                    SETTINGS_CHANGE_TOOL_NAME,
                    &shown,
                )
                .await
        } else {
            bridge
                .request_approval(&thread.thread_id, run_id, SETTINGS_CHANGE_TOOL_NAME, &shown)
                .await
        };
        if let Some(denied) = decision.denial_message() {
            return Err(refuse("not_approved", format!("Not changed. {denied}")));
        }
        if !bridge.is_live(&thread.thread_id, run_id) {
            return Err(refuse("not_approved", "Not changed. The turn ended."));
        }
        Ok(())
    }
}

#[async_trait]
impl BridgeToolProvider for SettingsBridgeTools {
    fn provider_id(&self) -> Option<&'static str> {
        Some(SETTINGS_TOOL_NAME)
    }

    fn tools(&self) -> Vec<Value> {
        specs()
            .into_iter()
            .map(|(name, description, schema)| {
                json!({"name": name, "description": description, "inputSchema": schema})
            })
            .collect()
    }

    fn handles(&self, name: &str) -> bool {
        name == SETTINGS_TOOL_NAME || name == SETTINGS_CHANGE_TOOL_NAME
    }

    /// A turn in ZLO passes to the call, which reads or asks for itself. An
    /// outside session has no turn here and nobody watching it: it gets
    /// neither tool.
    async fn call_approval(&self, grant: &SessionGrant, _name: &str) -> BridgeCallApproval {
        let live = self
            .bridge
            .upgrade()
            .is_some_and(|bridge| bridge.is_live(&grant.thread_id, &grant.run_id));
        if live {
            BridgeCallApproval::Allow
        } else {
            BridgeCallApproval::Ask
        }
    }

    async fn call(&self, _thread: &ThreadRecord, name: &str, _arguments: &Value) -> Value {
        let refusal = refuse("no_turn", format!("{name} needs a running turn."));
        tool_answer(&refused(&refusal), true)
    }

    async fn call_in_run(
        &self,
        thread: &ThreadRecord,
        run_id: &str,
        name: &str,
        arguments: &Value,
    ) -> Value {
        match self.answer(thread, run_id, name, arguments).await {
            Ok(answer) => tool_answer(&answer, false),
            Err(refusal) => tool_answer(&refused(&refusal), true),
        }
    }
}
