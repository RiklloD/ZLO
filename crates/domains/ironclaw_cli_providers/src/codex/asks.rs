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

/// How an MCP tool-call ask from ZLO's route is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RouteAsk {
    /// Accepted at once, nobody asked: anything but computer use; a
    /// computer-use tool the bridge allows (a reading tool of this run's
    /// engine build the person did not set to ask or disable); and one the
    /// bridge refuses (an acting tool on a read-only thread, a disabled
    /// tool, unreadable settings, a run nobody started). Codex's elicitation
    /// reply has no message field, so a decline would reach the model as a
    /// bare "declined": accepted instead, the call reaches the route, whose
    /// provider refuses it again at call time with the reason, and Codex
    /// shows that refusal as the tool's result. Accepting is never a bypass:
    /// every refusal the bridge answers here is enforced again at call time.
    Accept,
    /// Put to the thread's owner through the shared approval seam.
    Owner,
}

impl RouteAsk {
    /// The reply sent at once, or `None` when the owner decides.
    pub(super) fn reply_now(self) -> Option<Value> {
        match self {
            Self::Accept => Some(serde_json::json!({"action": "accept", "content": {}})),
            Self::Owner => None,
        }
    }
}

/// How an ask from ZLO's route ([`own_tool_call`], once this turn's route
/// was granted) is answered; `None` for any other request. Only the tool's
/// name comes from Codex; whether it reads, the person's settings for it, or
/// the thread forbidding it, is the bridge's call.
pub(super) async fn route_ask(
    turn: &super::Turn,
    method: &str,
    params: &Value,
) -> Option<RouteAsk> {
    let own = turn.route_granted.load(std::sync::atomic::Ordering::SeqCst)
        && own_tool_call(method, params);
    if !own {
        return None;
    }
    Some(own_route_ask(turn, params).await)
}

async fn own_route_ask(turn: &super::Turn, params: &Value) -> RouteAsk {
    let Some(tool) = computer_use_call(params) else {
        return RouteAsk::Accept;
    };
    let Some(bridge) = turn.bridge.as_ref() else {
        return RouteAsk::Owner;
    };
    let grant = crate::bridge::SessionGrant {
        thread_id: turn.thread_id.clone(),
        run_id: turn.run_id.clone(),
    };
    match bridge.call_approval(&grant, &tool).await {
        crate::bridge_tools::BridgeCallApproval::Allow
        | crate::bridge_tools::BridgeCallApproval::Refuse(_) => RouteAsk::Accept,
        crate::bridge_tools::BridgeCallApproval::Ask => RouteAsk::Owner,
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
