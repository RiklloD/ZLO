//! What Codex asks mid-turn about MCP tool calls, and how its answers are
//! shaped.

use std::sync::Arc;

use ironclaw_host_api::ids::ThreadId;
use serde_json::Value;

use crate::bridge::{CallClaim, CliBridge};
use crate::bridge_tools::BridgeCallApproval;
use crate::permissions::{self, PermissionDecision, PermissionRequest};
use crate::rpc::RpcClient;

/// Codex asks before every MCP tool call (an elicitation of kind
/// `mcp_tool_call`). ZLO's own route (this turn's token, the thread
/// owner's tools only, each with its own checks behind it) is answered by
/// [`spawn_route_ask`]; any other server's ask is still put to the person
/// as a question (`plan.rs`).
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

/// An MCP tool-call ask from ZLO's route ([`own_tool_call`], once this
/// turn's route was granted), answered off the message loop so a slow
/// settings read never stalls streaming or steers; `false` for any other
/// request. Only the tool's name comes from Codex; whether it reads, the
/// person's settings for it, or the thread forbidding it, is the bridge's
/// call:
///
/// - anything but computer use is accepted at once, as Claude Code runs it
///   without asking;
/// - a computer-use tool the bridge allows (a reading tool of this run's
///   engine build the person did not set to ask or disable) is accepted;
/// - one the bridge refuses (an acting tool on a read-only thread, a
///   disabled tool, unreadable settings, a run nobody started) is accepted
///   too, since Codex's elicitation reply has no message field and a decline
///   would reach the model as a bare "declined": the refusal is held for the
///   call first (`CliBridge::hold_refusal`), and the route answers that call
///   with it, never reaching the provider, so accepting is never a bypass
///   even when the state changes before the call arrives;
/// - anything else is put to the thread's owner through the shared seam.
///
/// The approval claim is taken here, in stream order, before the decision
/// is spawned (as for every other approval), so the words that explain a
/// call are cut where Codex asked; an accepted ask leaves its claim unused.
pub(super) fn spawn_route_ask(
    turn: &super::Turn,
    client: &RpcClient,
    id: &Value,
    method: &str,
    params: &Value,
) -> bool {
    let own = turn.route_granted.load(std::sync::atomic::Ordering::SeqCst)
        && own_tool_call(method, params);
    if !own {
        return false;
    }
    let Some(tool) = computer_use_call(params) else {
        accept(client, id);
        return true;
    };
    let claim = permissions::claim(turn.bridge.as_deref(), &turn.thread_id, &turn.run_id);
    let approval = Approval {
        client: client.clone(),
        id: id.clone(),
        request: PermissionRequest {
            runtime: turn.config.runtime_id.clone(),
            session_id: turn.session.clone(),
            tool: tool.clone(),
            subject: computer_use_subject(params),
            reason: crate::approval_reason::explicit(params, &["reason"]),
        },
        reply: Reply::Elicitation,
        claim,
        bridge: turn.bridge.clone(),
        door: Arc::clone(&turn.door),
        thread: turn.thread_id.clone(),
        run: turn.run_id.clone(),
    };
    tokio::spawn(async move {
        let grant = crate::bridge::SessionGrant {
            thread_id: approval.thread.clone(),
            run_id: approval.run.clone(),
        };
        let verdict = match approval.bridge.as_deref() {
            Some(bridge) => bridge.call_approval(&grant, &tool).await,
            // Nobody to ask: the shared seam denies it.
            None => BridgeCallApproval::Ask,
        };
        match verdict {
            BridgeCallApproval::Allow => accept(&approval.client, &approval.id),
            BridgeCallApproval::Refuse(reason) => {
                if let Some(bridge) = approval.bridge.as_deref() {
                    bridge.hold_refusal(&grant, &tool, reason);
                }
                accept(&approval.client, &approval.id);
            }
            BridgeCallApproval::Ask => decide_and_reply(approval).await,
        }
    });
    true
}

/// Decline without asking, in the shape Codex asked for.
pub(super) fn decline(client: &RpcClient, id: &Value, reply: Reply) {
    let answer = match reply {
        Reply::V2 => serde_json::json!({"decision": "decline"}),
        Reply::V1 => serde_json::json!({"decision": "denied"}),
        Reply::Elicitation => serde_json::json!({"action": "decline"}),
    };
    if let Err(error) = client.respond(id, answer) {
        tracing::debug!(error = %error.label(), "codex: decline not sent");
    }
}

fn accept(client: &RpcClient, id: &Value) {
    let sent = client.respond(id, serde_json::json!({"action": "accept", "content": {}}));
    if let Err(error) = sent {
        tracing::debug!(error = %error.label(), "codex: tool-call approval not sent");
    }
}

/// One approval put to the thread's owner, claimed where Codex asked.
pub(super) struct Approval {
    pub(super) client: RpcClient,
    pub(super) id: Value,
    pub(super) request: PermissionRequest,
    pub(super) reply: Reply,
    pub(super) claim: CallClaim,
    pub(super) bridge: Option<Arc<CliBridge>>,
    pub(super) door: super::Door,
    pub(super) thread: ThreadId,
    pub(super) run: String,
}

/// Wait for the owner's answer (the turn's events keep flowing), then send
/// it in the shape Codex asked for; a rejection's feedback follows as a
/// steer, or waits for the next turn.
pub(super) async fn decide_and_reply(approval: Approval) {
    let Approval {
        client,
        id,
        request,
        reply,
        claim,
        bridge,
        door,
        thread,
        run,
    } = approval;
    let (decision, mut receipt) =
        permissions::decide_receipted(bridge.as_deref(), &thread, &run, &request, claim).await;
    // Codex's answer carries no message: plain either way.
    receipt.claim();
    let feedback = match &decision {
        PermissionDecision::Deny { feedback } => feedback.clone(),
        PermissionDecision::AllowOnce => None,
    };
    let answer = match (decision, reply) {
        (PermissionDecision::AllowOnce, Reply::V2) => serde_json::json!({"decision": "accept"}),
        (PermissionDecision::Deny { .. }, Reply::V2) => serde_json::json!({"decision": "decline"}),
        (PermissionDecision::AllowOnce, Reply::V1) => serde_json::json!({"decision": "approved"}),
        (PermissionDecision::Deny { .. }, Reply::V1) => serde_json::json!({"decision": "denied"}),
        (PermissionDecision::AllowOnce, Reply::Elicitation) => {
            serde_json::json!({"action": "accept", "content": {}})
        }
        (PermissionDecision::Deny { .. }, Reply::Elicitation) => {
            serde_json::json!({"action": "decline"})
        }
    };
    // The receipt follows the reply onto Codex's stdin: a steer that
    // declined this call goes out only after it.
    match client.respond_acked(&id, answer) {
        Ok(mut written) => receipt.delivered(written.outcome().await),
        Err(error) => {
            tracing::debug!(error = %error.label(), "codex: approval reply not sent");
            receipt.delivered(false);
            return;
        }
    }
    if let Some(feedback) = feedback
        && !super::steer_rejection_feedback(&door, &feedback).await
    {
        super::deliver_later(bridge.as_deref(), &thread, &feedback).await;
    }
}

/// Characters an approval's subject is cut to.
const SUBJECT_CHARS: usize = 400;
/// Characters each argument's value is cut to, so one long value never
/// pushes the others out of the subject.
const VALUE_CHARS: usize = 80;

/// `text` cut to `max` characters (never inside one), marked when cut.
fn cut(text: String, max: usize) -> String {
    if text.chars().count() > max {
        let kept: String = text.chars().take(max).collect();
        format!("{kept}…")
    } else {
        text
    }
}

/// What a computer-use ask is about: Codex's message, then the action's
/// arguments (`_meta.tool_params`), on one bounded line each, so two clicks
/// in different apps never look the same to the person approving.
pub(super) fn computer_use_subject(params: &Value) -> Option<String> {
    // One plain line: control characters and text-direction overrides
    // (which could make one action read as another) become spaces.
    let flat = |text: &str| {
        text.chars()
            .map(|c| {
                let direction = matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
                if c.is_control() || direction { ' ' } else { c }
            })
            .collect::<String>()
    };
    let message = params
        .get("message")
        .and_then(Value::as_str)
        .map(|text| flat(text.trim()))
        .filter(|text| !text.is_empty());
    let arguments = match params["_meta"].get("tool_params") {
        Some(Value::Object(fields)) if !fields.is_empty() => Some(
            fields
                .iter()
                .map(|(name, value)| {
                    let value = match value {
                        Value::String(text) => flat(text),
                        other => flat(&other.to_string()),
                    };
                    format!("{}: {}", flat(name), cut(value, VALUE_CHARS))
                })
                .collect::<Vec<_>>()
                .join(", "),
        ),
        Some(Value::String(text)) if !text.trim().is_empty() => Some(flat(text.trim())),
        _ => None,
    };
    let subject = match (message, arguments) {
        (None, None) => return None,
        (Some(text), None) | (None, Some(text)) => text,
        (Some(message), Some(arguments)) => format!("{message}\n{arguments}"),
    };
    Some(cut(subject, SUBJECT_CHARS))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::computer_use_subject;

    /// The person approving reads one plain line per part: names and values
    /// are flattened, direction overrides dropped, each value bounded so a
    /// long one never hides the next, the whole cut on a character.
    #[test]
    fn a_computer_use_subject_is_plain_bounded_and_keeps_every_field() {
        let long = "é".repeat(300);
        let params = json!({
            "message": "Allow computer_use_click?",
            "_meta": {"tool_params": {
                "a\nfake": "x\u{202E}gnp.exe",
                "element": long,
                "zz_app": "Mail",
            }},
        });
        let subject = computer_use_subject(&params).unwrap();
        let mut lines = subject.lines();
        assert_eq!(lines.next(), Some("Allow computer_use_click?"));
        let fields = lines.next().unwrap();
        assert!(lines.next().is_none(), "{subject}");
        assert!(
            fields.starts_with("a fake: x gnp.exe, element: "),
            "{fields}"
        );
        assert!(
            fields.contains("zz_app: Mail"),
            "a long value never hides the next"
        );
        assert!(!subject.contains('\u{202E}'));
        assert!(subject.chars().count() <= 401);
    }
}
