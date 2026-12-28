//! What an outside agent (Claude Code or Codex in a terminal, any MCP
//! client on `POST /api/mcp`) may use here: the orchestrator tools and the
//! bridge's host tools, as one MCP session's own thread.
//!
//! - Below `Full` access the orchestrator tools go through the peer-link
//!   path ([`PeerToolHandler`]), fenced exactly as before: read-only devices
//!   list and read, operating devices act only on threads they started, and
//!   nothing names another environment. None of them gets to run or store a
//!   script: that is running commands here.
//! - At `Full` (the operator's master token, or a device with every scope)
//!   the agent is one of this machine's own: every orchestrator tool with
//!   its `environment` argument, run as the session thread.
//! - Bridge tools follow each provider's own approval rule for the session
//!   ([`BridgeToolProvider::call_approval`]). Nobody watches an outside
//!   session in ZLO, so a call that would ask the thread's owner is never
//!   run: it answers `approval_required` for the model. Only tools that
//!   run without asking (they cannot change anything) reach a device below
//!   `Full`.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::engine::{CallContext, Engine};
use ironclaw_orchestrator::model::{ThreadRecord, ThreadScope};
use ironclaw_product_contracts::environment_access::PeerLinkAccess;
use ironclaw_product_contracts::peer::{
    OutsideAgentCaller, OutsideAgentTools, PeerCaller, PeerToolHandler, PeerToolSpec,
};
use serde_json::{Value, json};

use crate::bridge::{CliBridge, SessionGrant};
use crate::bridge_tools::{BridgeCallApproval, BridgeToolProvider};

/// Retry keys of fenced calls are namespaced by this (unchanged since the
/// route first served devices).
const FENCED_CALLER_KEY: &str = "outside-agent";
const THREAD_PREFIX: &str = ironclaw_orchestrator::peer::OUTSIDE_AGENT_THREAD_PREFIX;

/// [`OutsideAgentTools`] over the engine, the CLI bridge and the fenced
/// peer path.
pub struct OutsideAgentHost {
    engine: Arc<Engine>,
    bridge: Arc<CliBridge>,
    fenced: Arc<dyn PeerToolHandler>,
    /// The installation operator's scope, which session threads run as.
    scope: ThreadScope,
}

impl OutsideAgentHost {
    pub fn new(
        engine: Arc<Engine>,
        bridge: Arc<CliBridge>,
        fenced: Arc<dyn PeerToolHandler>,
        scope: ThreadScope,
    ) -> Self {
        Self {
            engine,
            bridge,
            fenced,
            scope,
        }
    }

    /// The session's thread: one per device and MCP session.
    fn thread_id(caller: &OutsideAgentCaller) -> Option<ThreadId> {
        let id = match &caller.session {
            Some(session) => format!("{THREAD_PREFIX}{}-{session}", caller.device_id.as_str()),
            None => format!("{THREAD_PREFIX}{}", caller.device_id.as_str()),
        };
        ThreadId::new(id).ok()
    }

    /// What the bridge's providers know the session by. Stable for the
    /// session, so what a listing bound (computer use) holds for its calls.
    fn grant(caller: &OutsideAgentCaller) -> Option<SessionGrant> {
        Some(SessionGrant {
            thread_id: Self::thread_id(caller)?,
            run_id: match &caller.session {
                Some(session) => format!("outside-{session}"),
                None => "outside".to_string(),
            },
        })
    }

    /// The session thread, made on first use and named after the device.
    async fn session_thread(&self, caller: &OutsideAgentCaller) -> Result<ThreadRecord, String> {
        let id = Self::thread_id(caller).ok_or("this session has no valid thread id")?;
        let mut thread = self
            .engine
            .ensure_thread(&id, &self.scope, None)
            .await
            .map_err(|error| error.to_string())?;
        if thread.title.is_none() {
            let title = format!("Outside agent · {}", caller.label);
            self.engine
                .store()
                .set_thread_route(&id, None, None, Some(&title))
                .await
                .map_err(|error| error.to_string())?;
            thread.title = Some(title);
        }
        Ok(thread)
    }

    /// The thread if it exists already (listing never makes one).
    async fn existing_thread(&self, grant: &SessionGrant) -> Option<ThreadRecord> {
        match self.engine.store().thread(&grant.thread_id).await {
            Ok(thread) => thread,
            Err(error) => {
                tracing::debug!(%error, "outside mcp: session thread unreadable for tools/list");
                None // silent-ok: providers list without a thread record
            }
        }
    }

    fn orchestrator_tools(&self, caller: &OutsideAgentCaller) -> Vec<PeerToolSpec> {
        if caller.access < PeerLinkAccess::Full {
            let mut tools = self.fenced.tool_catalog();
            tools.retain(|tool| tool.name != crate::script_approval::SCRIPT_TOOL);
            return tools;
        }
        ironclaw_orchestrator::tools::TOOLS
            .iter()
            .map(|tool| PeerToolSpec {
                name: tool.name.to_string(),
                description: tool.description.to_string(),
                input_schema: (tool.schema)(),
            })
            .collect()
    }

    fn provider_for(&self, name: &str) -> Option<Arc<dyn BridgeToolProvider>> {
        self.bridge
            .tool_providers()
            .into_iter()
            .find(|provider| provider.handles(name))
    }

    async fn call_orchestrator(
        &self,
        caller: &OutsideAgentCaller,
        name: &str,
        arguments: Value,
    ) -> Value {
        let fenced = caller.access < PeerLinkAccess::Full;
        if fenced && crate::script_approval::carries_program(name, &arguments) {
            return refusal(
                "access_refused",
                &format!(
                    "Scripts run commands on this computer, and this agent's {} access here does \
                     not allow that.",
                    caller.access.as_str()
                ),
            );
        }
        let answer = if fenced {
            let peer = PeerCaller {
                device_id: caller.device_id.clone(),
                label: caller.label.clone(),
                access: caller.access,
                caller_key: FENCED_CALLER_KEY.into(),
                unattended: false,
                devices: None,
            };
            self.fenced.call_peer_tool(peer, name, arguments).await
        } else {
            match self.session_thread(caller).await {
                Ok(thread) => {
                    let ctx = CallContext::as_thread(&thread, None);
                    self.engine.call_tool(name, &ctx, &arguments).await
                }
                Err(error) => {
                    tracing::debug!(%error, "outside mcp: session thread unavailable");
                    json!({"ok": false, "error": "session_unavailable",
                        "message": "This session's thread could not be opened; try again."})
                }
            }
        };
        let is_error = answer.get("ok") == Some(&Value::Bool(false));
        json!({
            "content": [{"type": "text", "text": answer.to_string()}],
            "structuredContent": answer,
            "isError": is_error,
        })
    }

    async fn call_bridge(
        &self,
        caller: &OutsideAgentCaller,
        provider: Arc<dyn BridgeToolProvider>,
        name: &str,
        arguments: Value,
    ) -> Value {
        let Some(grant) = Self::grant(caller) else {
            return refusal("session_unavailable", "This session has no thread.");
        };
        match provider.call_approval(&grant, name).await {
            BridgeCallApproval::Allow => {}
            BridgeCallApproval::Refuse(reason) => return refusal("refused", &reason),
            BridgeCallApproval::Ask if caller.access < PeerLinkAccess::Full => {
                return refusal(
                    "access_refused",
                    &format!(
                        "{name} can change things, and this agent's {} access here allows only \
                         tools that cannot.",
                        caller.access.as_str()
                    ),
                );
            }
            BridgeCallApproval::Ask => {
                return refusal(
                    "approval_required",
                    &format!(
                        "{name} needs its owner's approval in ZLO, and nobody approves calls \
                         from an outside session. Ask the person to run it from a ZLO thread, \
                         or delegate the work there with t3_delegate."
                    ),
                );
            }
        }
        match self.session_thread(caller).await {
            Ok(thread) => {
                provider
                    .call_in_run(&thread, &grant.run_id, name, &arguments)
                    .await
            }
            Err(error) => {
                tracing::debug!(%error, "outside mcp: session thread unavailable");
                refusal(
                    "session_unavailable",
                    "This session's thread could not be opened; try again.",
                )
            }
        }
    }
}

/// A model-visible refusal, shaped like the orchestrator tools' errors.
fn refusal(code: &str, message: &str) -> Value {
    let body = json!({"ok": false, "error": code, "message": message});
    json!({
        "content": [{"type": "text", "text": body.to_string()}],
        "structuredContent": body,
        "isError": true,
    })
}

fn spec_of(entry: Value) -> Option<PeerToolSpec> {
    match serde_json::from_value(entry) {
        Ok(spec) => Some(spec),
        Err(error) => {
            tracing::debug!(%error, "outside mcp: a bridge tool entry is malformed; skipped");
            None
        }
    }
}

#[async_trait]
impl OutsideAgentTools for OutsideAgentHost {
    async fn instructions(&self, caller: &OutsideAgentCaller) -> String {
        let mut said = vec![if caller.access == PeerLinkAccess::Full {
            "ZLO orchestrator tools: t3_capabilities lists providers and linked machines; \
             t3_delegate starts work in a new thread; t3_task follows it. Pass environment \
             (a linked machine's id or label) to run a t3_* tool there."
                .to_string()
        } else {
            "ZLO orchestrator tools: t3_capabilities lists providers; t3_delegate starts work \
             in a new thread; t3_task follows it. Pass thread ids explicitly."
                .to_string()
        }];
        said.extend(
            self.bridge
                .tool_providers()
                .iter()
                .filter_map(|provider| provider.instructions())
                .filter(|text| !text.trim().is_empty()),
        );
        said.join("\n\n")
    }

    async fn tools(&self, caller: &OutsideAgentCaller) -> Vec<PeerToolSpec> {
        let mut tools = self.orchestrator_tools(caller);
        let mut seen: HashSet<String> = tools.iter().map(|tool| tool.name.clone()).collect();
        let Some(grant) = Self::grant(caller) else {
            return tools;
        };
        let thread = self.existing_thread(&grant).await;
        for provider in self.bridge.tool_providers() {
            for entry in provider.tools_for(&grant, thread.as_ref()) {
                let Some(spec) = spec_of(entry) else { continue };
                if seen.contains(&spec.name) {
                    continue;
                }
                // Below Full only what runs without asking is offered.
                if caller.access < PeerLinkAccess::Full
                    && provider.call_approval(&grant, &spec.name).await != BridgeCallApproval::Allow
                {
                    continue;
                }
                seen.insert(spec.name.clone());
                tools.push(spec);
            }
        }
        tools
    }

    async fn call(
        &self,
        caller: &OutsideAgentCaller,
        name: &str,
        arguments: Value,
    ) -> Option<Value> {
        if self
            .orchestrator_tools(caller)
            .iter()
            .any(|t| t.name == name)
        {
            return Some(self.call_orchestrator(caller, name, arguments).await);
        }
        let provider = self.provider_for(name)?;
        Some(self.call_bridge(caller, provider, name, arguments).await)
    }
}

#[cfg(test)]
#[path = "outside_agent_tests.rs"]
mod tests;
