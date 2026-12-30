//! What Codex asks mid-turn about MCP tool calls, and how its answers are
//! shaped.

use std::sync::Arc;

use ironclaw_host_api::ids::ThreadId;
use serde_json::Value;

use crate::bridge::{CallClaim, CliBridge, SessionGrant};
use crate::bridge_tools::BridgeCallApproval;
use crate::decision_ledger::{self, HeldDecision};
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
    /// `item/permissions/requestApproval`: what is granted, for this turn.
    Permissions,
}

/// The computer-use tool behind an MCP tool-call ask from ZLO's route
/// (`computer_use_<tool>`), if it is one.
pub(super) fn computer_use_call(params: &Value) -> Option<String> {
    params["_meta"]
        .get("tool_name")
        .and_then(Value::as_str)
        .filter(|name| decision_ledger::decided_at_ask(name))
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
///   without asking; the route itself asks about a call that carries a script
///   (`script_approval`);
/// - every computer-use ask is accepted, since Codex's elicitation reply has
///   no message field and a decline would reach the model as a bare
///   "declined"; what was decided is held first for that very call (its
///   tool and arguments, `CliBridge::hold_decision`), and the route answers
///   the call by it: allowed (a reading tool of this run's engine build the
///   person did not set to ask or disable, or one the thread's owner
///   approved), or refused with its reason, never reaching the provider (an
///   acting tool on a read-only thread, a disabled tool, unreadable
///   settings, a run nobody started, or the owner's decline with their
///   feedback). Accepting is never a bypass: a call no ask decided is
///   refused at the route (`decision_ledger`);
/// - anything else the bridge leaves to the thread's owner, through the
///   shared seam.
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
    let arguments = decision_ledger::call_arguments(params["_meta"].get("tool_params"));
    let claim = permissions::claim(turn.bridge.as_deref(), &turn.thread_id, &turn.run_id);
    let approval = Approval {
        client: client.clone(),
        id: id.clone(),
        request: PermissionRequest {
            runtime: turn.config.runtime_id.clone(),
            tool: tool.clone(),
            subject: computer_use_subject(params),
            reason: crate::approval_reason::explicit(params, &["reason"]),
        },
        reply: Reply::Elicitation,
        input: None,
        access: None,
        route_call: Some(RouteCall {
            tool: tool.clone(),
            arguments,
        }),
        claim,
        bridge: turn.bridge.clone(),
        door: Arc::clone(&turn.door),
        thread: turn.thread_id.clone(),
        run: turn.run_id.clone(),
    };
    tokio::spawn(async move {
        let verdict = match approval.bridge.as_deref() {
            Some(bridge) => bridge.call_approval(&approval.grant(), &tool).await,
            // Nobody to ask: the shared seam denies it.
            None => BridgeCallApproval::Ask,
        };
        let held = match verdict {
            BridgeCallApproval::Allow => HeldDecision::Allowed,
            BridgeCallApproval::Refuse(reason) => HeldDecision::Refused(reason),
            BridgeCallApproval::Ask => return decide_and_reply(approval).await,
        };
        if approval.hold(held) {
            accept(&approval.client, &approval.id);
        } else {
            decline(&approval.client, &approval.id, Reply::Elicitation);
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
        Reply::Permissions => granted(None),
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

/// The answer to a request for more access: what was asked, for the rest of
/// this turn only, or nothing.
fn granted(asked: Option<&Value>) -> Value {
    let mut permissions = asked.cloned().unwrap_or_else(|| serde_json::json!({}));
    if let Some(fields) = permissions.as_object_mut() {
        fields.retain(|_, wanted| !wanted.is_null());
    }
    serde_json::json!({"permissions": permissions, "scope": "turn"})
}

/// The access a request names, one per line: folders to read or write, the
/// network.
pub(super) fn access_subject(permissions: &Value) -> Option<String> {
    let files = &permissions["fileSystem"];
    let mut lines: Vec<String> = Vec::new();
    for access in ["read", "write"] {
        for path in files[access].as_array().into_iter().flatten() {
            lines.extend(path.as_str().map(|path| format!("{access} {path}")));
        }
    }
    for entry in files["entries"].as_array().into_iter().flatten() {
        let path = &entry["path"];
        let place = ["path", "pattern", "value"]
            .iter()
            .find_map(|key| path.get(*key))
            .unwrap_or(path);
        let place = place
            .as_str()
            .map_or_else(|| place.to_string(), str::to_string);
        let access = entry["access"].as_str().unwrap_or("access");
        lines.push(format!("{access} {place}"));
    }
    if permissions["network"]["enabled"].as_bool() == Some(true) {
        lines.push("use the network".into());
    }
    // Codex may list a path both ways.
    let mut seen = std::collections::HashSet::new();
    lines.retain(|line| seen.insert(line.clone()));
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// A computer-use call on ZLO's route that Codex asked about: what it
/// decides is held for this call (`decision_ledger`).
pub(super) struct RouteCall {
    pub(super) tool: String,
    pub(super) arguments: Value,
}

/// One approval put to the thread's owner, claimed where Codex asked.
pub(super) struct Approval {
    pub(super) client: RpcClient,
    pub(super) id: Value,
    pub(super) request: PermissionRequest,
    pub(super) reply: Reply,
    /// What the call would do, as its approval shows it (a file and its
    /// change); `None` shows the request's subject.
    pub(super) input: Option<Value>,
    /// The access asked for ([`Reply::Permissions`]).
    pub(super) access: Option<Value>,
    /// Set for a computer-use ask of ZLO's route (answered by holding the
    /// decision and accepting); `None` for every other approval.
    pub(super) route_call: Option<RouteCall>,
    pub(super) claim: CallClaim,
    pub(super) bridge: Option<Arc<CliBridge>>,
    pub(super) door: super::Door,
    pub(super) thread: ThreadId,
    pub(super) run: String,
}

impl Approval {
    fn grant(&self) -> SessionGrant {
        SessionGrant {
            thread_id: self.thread.clone(),
            run_id: self.run.clone(),
        }
    }

    /// Hold `decision` for this route call; `false` when there is no route
    /// call or no bridge to hold it (the ask is then declined).
    fn hold(&self, decision: HeldDecision) -> bool {
        match (&self.route_call, self.bridge.as_deref()) {
            (Some(call), Some(bridge)) => {
                bridge.hold_decision(&self.grant(), &call.tool, call.arguments.clone(), decision);
                true
            }
            _ => false,
        }
    }
}

/// Wait for the owner's answer (the turn's events keep flowing), then send
/// it in the shape Codex asked for; a rejection's feedback follows as a
/// steer, or waits for the next turn. A computer-use ask of ZLO's route is
/// accepted either way, its decision held for the call: a decline reaches
/// the model as that call's result ("The person declined this call." and
/// their feedback), never as a bare decline plus a steer.
pub(super) async fn decide_and_reply(mut approval: Approval) {
    let claim = std::mem::take(&mut approval.claim);
    let subject = approval.request.subject.clone();
    let input = approval
        .input
        .take()
        .unwrap_or_else(|| subject.map_or(Value::Null, Value::String));
    let (tool_decision, mut receipt) = permissions::decide_input_receipted(
        approval.bridge.as_deref(),
        &approval.thread,
        &approval.run,
        &approval.request,
        input,
        claim,
    )
    .await;
    // `false`: the steer that answered this gate gave up waiting and sends
    // its words itself, so they must not go out here too.
    let words_here = receipt.claim();
    if approval.route_call.is_some() {
        let held = match &tool_decision {
            crate::bridge::ToolDecision::Allow => HeldDecision::Allowed,
            // The person answered no (with or without words).
            crate::bridge::ToolDecision::Rejected(feedback) => HeldDecision::Refused(
                decision_ledger::declined_reason(words_here.then_some(feedback.as_str())),
            ),
            // A plain "no" (or one whose words a steer sends itself).
            crate::bridge::ToolDecision::Deny(reason)
                if reason == decision_ledger::DECLINED
                    || reason == crate::bridge::PLAIN_DECLINE =>
            {
                HeldDecision::Refused(decision_ledger::declined_reason(None))
            }
            // Nobody answered (a timeout, no live turn): never "declined".
            crate::bridge::ToolDecision::Deny(reason) => {
                HeldDecision::Refused(decision_ledger::not_approved_reason(reason))
            }
        };
        let answer = if approval.hold(held) {
            serde_json::json!({"action": "accept", "content": {}})
        } else {
            serde_json::json!({"action": "decline"})
        };
        match approval.client.respond_acked(&approval.id, answer) {
            Ok(mut written) => receipt.delivered(written.outcome().await),
            Err(error) => {
                tracing::debug!(error = %error.label(), "codex: approval reply not sent");
                receipt.delivered(false);
            }
        }
        return;
    }
    let decision = match tool_decision {
        crate::bridge::ToolDecision::Allow => PermissionDecision::AllowOnce,
        crate::bridge::ToolDecision::Deny(_) => PermissionDecision::DENY,
        crate::bridge::ToolDecision::Rejected(feedback) => PermissionDecision::Deny {
            feedback: Some(feedback),
        },
    };
    let Approval {
        client,
        id,
        reply,
        access,
        bridge,
        door,
        thread,
        ..
    } = approval;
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
        (PermissionDecision::AllowOnce, Reply::Permissions) => granted(access.as_ref()),
        (PermissionDecision::Deny { .. }, Reply::Permissions) => granted(None),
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
