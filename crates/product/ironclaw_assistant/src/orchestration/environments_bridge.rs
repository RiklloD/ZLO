//! Linked computers on the CLI bridge's MCP route: the machines this ZLO
//! links to (its peer links) and their headroom.
//!
//! Two tool names, because the bridge approves a call by its tool name alone
//! ([`BridgeToolProvider::call_approval`] never sees the arguments):
//! [`ENVIRONMENTS_TOOL_NAME`] only reads and runs without asking;
//! [`ENVIRONMENTS_FORGET_TOOL_NAME`] forgets a link and always asks.
//! Linking a new computer is `t3_environment_link` (the person pairs it),
//! which this provider never duplicates.
//!
//! No link tokens are ever read here: [`PeerLinkSummary`] carries none.

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use ironclaw_cli_providers::bridge::{CliBridge, SessionGrant};
use ironclaw_cli_providers::bridge_tools::{BridgeCallApproval, BridgeToolProvider};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::ThreadRecord;
use ironclaw_product_contracts::peer::{EnvironmentResources, PeerLinkError, PeerLinkSummary};
use serde::Deserialize;
use serde_json::{Value, json};

use super::cli_manager_bridge::{engine_answer, tool_answer, tool_error};

/// The read-only tool: `list`, `resources`.
pub const ENVIRONMENTS_TOOL_NAME: &str = "zlo_environments";
/// The tool that forgets a linked computer.
pub const ENVIRONMENTS_FORGET_TOOL_NAME: &str = "zlo_environments_forget";

const DESCRIPTION: &str = include_str!("../../prompts/environments_tool.md");
const FORGET_DESCRIPTION: &str = "Forget a computer linked to this ZLO; the person approves each call. `environment` is its id or label (from `zlo_environments`). The other computer keeps its grant until it is revoked there; link it again with `t3_environment_link`.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum EnvironmentsAction {
    List,
    Resources,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvironmentsArgs {
    action: EnvironmentsAction,
    #[serde(default)]
    environment: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ForgetArgs {
    environment: String,
}

struct EnvironmentsBridgeTools {
    engine: Weak<Engine>,
}

/// Offer [`ENVIRONMENTS_TOOL_NAME`] and [`ENVIRONMENTS_FORGET_TOOL_NAME`] to
/// CLI sessions through the bridge's MCP route.
pub fn register_environments_bridge_tool(bridge: &CliBridge, engine: &Arc<Engine>) {
    bridge.add_tool_provider(Arc::new(EnvironmentsBridgeTools {
        engine: Arc::downgrade(engine),
    }));
}

fn resources_json(resources: &EnvironmentResources) -> Value {
    json!({
        "cpuCount": resources.cpu_count,
        "load1m": resources.load_1m,
        "memoryTotalBytes": resources.memory_total_bytes,
        "memoryAvailableBytes": resources.memory_available_bytes,
        "activeTurns": resources.active_turns,
        "pressure": resources.pressure(),
        "full": resources.is_full(),
    })
}

fn link_json(link: &PeerLinkSummary) -> Value {
    json!({
        "environmentId": link.environment_id,
        "label": link.label,
        "access": link.access.as_str(),
        "urls": link.urls,
        "preference": link.preference,
        "linkedAt": link.linked_at,
        "expiresAt": link.expires_at,
        "revoked": link.revoked,
    })
}

fn peer_failure(error: &PeerLinkError) -> Value {
    json!({"ok": false, "error": error.code(), "message": error.to_string()})
}

const UNAVAILABLE: &str = "Linked computers are not available on this machine.";

async fn list(engine: &Engine) -> Value {
    let local = resources_json(&engine.local_resources().await);
    let Some(peers) = engine.peer_links() else {
        return tool_answer(
            &json!({
                "ok": true, "available": false, "message": UNAVAILABLE,
                "this": {"local": true, "resources": local}, "linked": [],
            }),
            false,
        );
    };
    let mut this = match peers.local_environment().await {
        Ok((id, label)) => json!({"environmentId": id.as_str(), "label": label}),
        Err(error) => {
            tracing::debug!(%error, "environments: local environment unreadable");
            json!({})
        }
    };
    this["local"] = json!(true);
    this["resources"] = local;
    match peers.links().await {
        Ok(links) => tool_answer(
            &json!({
                "ok": true, "available": true, "this": this,
                "linked": links.iter().map(link_json).collect::<Vec<_>>(),
            }),
            false,
        ),
        Err(error) => tool_answer(&peer_failure(&error), true),
    }
}

async fn resources(engine: &Engine, environment: Option<&str>) -> Value {
    let local = resources_json(&engine.local_resources().await);
    let Some(raw) = environment.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return tool_answer(&json!({"ok": true, "this": local}), false);
    };
    let link = match engine.resolve_link(raw).await {
        Ok(link) => link,
        Err(error) => return tool_answer(&error.to_tool_json(), true),
    };
    let Some(peers) = engine.peer_links() else {
        return tool_error("peer_links_unavailable", UNAVAILABLE);
    };
    let remote = match peers.resources(&link.environment_id).await {
        Ok(resources) => json!({"reachable": true, "resources": resources_json(&resources)}),
        // Unreachable or revoked is the answer the model asked for, not a
        // failure of the tool.
        Err(error) => {
            json!({"reachable": false, "error": error.code(), "message": error.to_string()})
        }
    };
    let mut environment = link_json(&link);
    if let (Some(map), Some(extra)) = (environment.as_object_mut(), remote.as_object()) {
        map.extend(extra.clone());
    }
    tool_answer(
        &json!({"ok": true, "this": local, "environment": environment}),
        false,
    )
}

async fn forget(engine: &Engine, raw: &str) -> Value {
    let link = match engine.resolve_link(raw.trim()).await {
        Ok(link) => link,
        Err(error) => return tool_answer(&error.to_tool_json(), true),
    };
    let Some(peers) = engine.peer_links() else {
        return tool_error("peer_links_unavailable", UNAVAILABLE);
    };
    match peers.forget(&link.environment_id).await {
        Ok(forgotten) => engine_answer(Ok(json!({
            "ok": true,
            "forgotten": forgotten,
            "environmentId": link.environment_id,
            "label": link.label,
            "message": "The other computer keeps its grant until it is revoked there.",
        }))),
        Err(error) => tool_answer(&peer_failure(&error), true),
    }
}

#[async_trait]
impl BridgeToolProvider for EnvironmentsBridgeTools {
    fn provider_id(&self) -> Option<&'static str> {
        Some(ENVIRONMENTS_TOOL_NAME)
    }

    fn tools(&self) -> Vec<Value> {
        vec![
            json!({
                "name": ENVIRONMENTS_TOOL_NAME,
                "description": DESCRIPTION.trim(),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": {"type": "string", "enum": ["list", "resources"]},
                        "environment": {
                            "type": "string",
                            "description": "A linked computer's id or label (resources only).",
                        },
                    },
                    "required": ["action"],
                    "additionalProperties": false,
                },
            }),
            json!({
                "name": ENVIRONMENTS_FORGET_TOOL_NAME,
                "description": FORGET_DESCRIPTION,
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "environment": {
                            "type": "string",
                            "description": "The linked computer's id or label.",
                        },
                    },
                    "required": ["environment"],
                    "additionalProperties": false,
                },
            }),
        ]
    }

    fn handles(&self, name: &str) -> bool {
        name == ENVIRONMENTS_TOOL_NAME || name == ENVIRONMENTS_FORGET_TOOL_NAME
    }

    async fn call_approval(&self, _grant: &SessionGrant, name: &str) -> BridgeCallApproval {
        if name == ENVIRONMENTS_TOOL_NAME {
            BridgeCallApproval::Allow
        } else {
            BridgeCallApproval::Ask
        }
    }

    async fn call(&self, _thread: &ThreadRecord, name: &str, arguments: &Value) -> Value {
        let Some(engine) = self.engine.upgrade() else {
            return tool_error("unavailable", format!("{name} is unavailable"));
        };
        if name == ENVIRONMENTS_FORGET_TOOL_NAME {
            return match serde_json::from_value::<ForgetArgs>(arguments.clone()) {
                Ok(args) => forget(&engine, &args.environment).await,
                Err(error) => tool_error("invalid_arguments", format!("{name}: {error}")),
            };
        }
        match serde_json::from_value::<EnvironmentsArgs>(arguments.clone()) {
            Ok(args) => match args.action {
                EnvironmentsAction::List => list(&engine).await,
                EnvironmentsAction::Resources => {
                    resources(&engine, args.environment.as_deref()).await
                }
            },
            Err(error) => tool_error(
                "invalid_arguments",
                format!(
                    "{name}: {error} (to forget a computer, call {ENVIRONMENTS_FORGET_TOOL_NAME})"
                ),
            ),
        }
    }
}

#[cfg(test)]
#[path = "environments_bridge_tests.rs"]
mod tests;
