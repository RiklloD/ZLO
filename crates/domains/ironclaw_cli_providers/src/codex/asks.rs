//! What Codex asks mid-turn about MCP tool calls, and how its answers are
//! shaped.

use serde_json::Value;

/// Codex asks before every MCP tool call (an elicitation of kind
/// `mcp_tool_call`). ZLO's own route (this turn's token, the thread
/// owner's tools only, each with its own checks behind it) is answered yes,
/// as Claude Code runs it without asking, except computer use, which goes
/// through the shared approval seam ([`computer_use_call`]); any other
/// server's ask is still put to the person as a question (`plan.rs`).
pub(super) fn own_tool_call(method: &str, params: &Value) -> bool {
    method == "mcpServer/elicitation/request"
        && params.get("serverName").and_then(Value::as_str)
            == Some(crate::bridge_tools::CODEX_ROUTE_NAME)
        && params["_meta"]
            .get("codex_approval_kind")
            .and_then(Value::as_str)
            == Some("mcp_tool_call")
}

/// How Codex wants an approval answered.
#[derive(Debug, Clone, Copy)]
pub(super) enum Reply {
    /// `item/*/requestApproval`: accept / decline.
    V2,
    /// `execCommandApproval` / `applyPatchApproval`: approved / denied.
    V1,
    /// An MCP tool-call elicitation: action accept / decline.
    Elicitation,
}

/// The computer-use tool behind an MCP tool-call ask from ZLO's route
/// (`computer_use_<tool>`), if it is one.
pub(super) fn computer_use_call(params: &Value) -> Option<String> {
    params["_meta"]
        .get("tool_name")
        .and_then(Value::as_str)
        .filter(|name| name.starts_with("computer_use_"))
        .map(str::to_string)
}
