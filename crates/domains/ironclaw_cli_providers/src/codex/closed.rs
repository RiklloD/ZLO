//! A Codex thread whose agent has only ZLO's own tools
//! (`ThreadRecord::host_tools_only`: Nova's). Codex has no one switch for
//! its own, so each source of them is off for the thread: the shell, files
//! it can look at, the web, connectors, plugins, hooks, its subagents and
//! the person's MCP servers. What is left of Codex is its plan, its clock
//! and `apply_patch`, which cannot write: the sandbox is read-only and every
//! request that is not for ZLO's route is declined ([`refuse`]).

use std::path::Path;

use serde_json::{Value, json};

use super::asks::{self, Reply};
use super::{ASIDE_TIMEOUT, CODEX_ROUTE_NAME};
use crate::rpc::{RpcClient, RpcError};

/// `(approval policy, sandbox)`.
pub(super) const POLICY: (&str, &str) = ("untrusted", "read-only");

/// A name this Codex does not know is passed over.
const FEATURES_OFF: [&str; 17] = [
    "apps",
    "browser_use",
    "browser_use_external",
    "computer_use",
    "goals",
    "hooks",
    "image_generation",
    "in_app_browser",
    "multi_agent",
    "multi_agent_v2",
    "plugins",
    "remote_plugin",
    "shell_tool",
    "skill_mcp_dependency_install",
    "tool_suggest",
    "unified_exec",
    "view_image",
];

/// Put the lock into a thread's `config`. Fails when Codex does not say
/// which MCP servers the person has: one of them could still be on.
pub(super) async fn shut(
    client: &RpcClient,
    cwd: &Path,
    config: &mut Value,
) -> Result<(), RpcError> {
    let params = json!({"cwd": cwd, "includeLayers": false});
    let read = client.request("config/read", params, ASIDE_TIMEOUT).await?;
    for feature in FEATURES_OFF {
        config[format!("features.{feature}")] = json!(false);
    }
    config["agents.enabled"] = json!(false);
    config["web_search"] = json!("disabled");
    let servers = read["config"]["mcp_servers"].as_object();
    for name in servers.into_iter().flat_map(|all| all.keys()) {
        if name != CODEX_ROUTE_NAME {
            config[format!("mcp_servers.{name}.enabled")] = json!(false);
        }
    }
    Ok(())
}

/// Anything Codex asks for beside ZLO's route: no, without asking anyone.
pub(super) fn refuse(client: &RpcClient, id: &Value, method: &str) {
    let reply = match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => Reply::V2,
        "execCommandApproval" | "applyPatchApproval" => Reply::V1,
        "item/permissions/requestApproval" => Reply::Permissions,
        "mcpServer/elicitation/request" => Reply::Elicitation,
        _ => {
            let sent = client.respond_error(id, -32601, "not supported by this client");
            if let Err(error) = sent {
                tracing::debug!(error = %error.label(), "codex: reply not sent");
            }
            return;
        }
    };
    asks::decline(client, id, reply);
}
