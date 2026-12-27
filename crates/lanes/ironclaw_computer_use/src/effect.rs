//! Structured action-effect verdicts from a computer-use engine's
//! `structuredContent` (Cua Driver and other engines that report `effect`,
//! `escalation`, `next_call` and `hint`), turned into concise next-step
//! guidance for the model.
//!
//! Confirmed actions stay quiet so they add no context noise. Unconfirmed
//! actions (`unverifiable`, `suspected_noop`, `partial`, `refused`) get a
//! compact verdict line and the concrete next rung on the background-first
//! escalation ladder:
//!
//! 1. `unverifiable` → observe first before any retry (never blindly repeat
//!    an action whose effect is unknown).
//! 2. `suspected_noop` → do not repeat the same accessibility call; climb to
//!    the recommended rung (`next_call`, pixel coordinates in background,
//!    browser page tools, or foreground only if allowed).
//! 3. `partial` → read the window state to see what already landed before
//!    continuing.
//! 4. `refused` → surface the refusal code, hint and `next_call` with ZLO's
//!    `computer_use_` tool prefix.

use ironclaw_product_contracts::computer_use::COMPUTER_USE_TOOL_NAME_PREFIX;
use serde_json::Value;

/// Stable verdict reported by an engine in `structuredContent.effect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActionEffect {
    Confirmed,
    Partial,
    Unverifiable,
    SuspectedNoop,
    Refused,
}

impl ActionEffect {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "confirmed" => Some(Self::Confirmed),
            "partial" => Some(Self::Partial),
            "unverifiable" => Some(Self::Unverifiable),
            "suspected_noop" => Some(Self::SuspectedNoop),
            "refused" => Some(Self::Refused),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Partial => "partial",
            Self::Unverifiable => "unverifiable",
            Self::SuspectedNoop => "suspected_noop",
            Self::Refused => "refused",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EffectVerdict {
    pub(crate) effect: ActionEffect,
    route: Option<String>,
    delivery_mode: Option<String>,
    escalation_target: Option<String>,
    hint: Option<String>,
    error_code: Option<String>,
    next_call: Option<(String, Value)>,
}

/// Extract an action-effect verdict from an MCP `tools/call` reply's
/// `structuredContent`. Handles both single-action objects and batch results
/// whose `steps` array carries per-step verdicts.
pub(crate) fn parse_verdict(result: &Value) -> Option<EffectVerdict> {
    let structured = result.get("structuredContent")?.as_object()?;
    if let Some(verdict) = parse_object(structured) {
        return Some(verdict);
    }
    let steps = structured.get("steps")?.as_array()?;
    let mut last_confirmed = None;
    let mut last_non_confirmed = None;
    for step in steps {
        let Some(object) = step.as_object() else {
            continue;
        };
        let Some(verdict) = parse_object(object) else {
            continue;
        };
        if verdict.effect == ActionEffect::Confirmed {
            last_confirmed = Some(verdict);
        } else {
            last_non_confirmed = Some(verdict);
        }
    }
    last_non_confirmed.or(last_confirmed)
}

fn parse_object(object: &serde_json::Map<String, Value>) -> Option<EffectVerdict> {
    let effect = object
        .get("effect")
        .and_then(Value::as_str)
        .and_then(ActionEffect::parse)?;
    let route = non_empty_str(object.get("route"));
    let delivery_mode = object
        .get("delivery")
        .and_then(Value::as_object)
        .and_then(|d| non_empty_str(d.get("mode")))
        .filter(|mode| mode != "unknown" && mode != "not_applicable");
    let escalation_target = object
        .get("escalation")
        .and_then(Value::as_object)
        .and_then(|e| non_empty_str(e.get("target")));
    let error = object.get("error").and_then(Value::as_object);
    let error_code = error.and_then(|e| non_empty_str(e.get("code")));
    let hint = non_empty_str(object.get("hint"))
        .or_else(|| error.and_then(|e| non_empty_str(e.get("hint"))));
    let next_call = object
        .get("next_call")
        .and_then(Value::as_object)
        .and_then(|call| {
            let tool = non_empty_str(call.get("tool"))?;
            let args = call
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
            Some((tool, args))
        });
    Some(EffectVerdict {
        effect,
        route,
        delivery_mode,
        escalation_target,
        hint,
        error_code,
        next_call,
    })
}

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn format_next_call(tool: &str, args: &Value) -> String {
    let prefixed = if tool.starts_with(COMPUTER_USE_TOOL_NAME_PREFIX) {
        tool.to_string()
    } else {
        format!("{COMPUTER_USE_TOOL_NAME_PREFIX}{tool}")
    };
    let compact = serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string());
    format!("{prefixed}({compact})")
}

/// Format a concise next-step note to append to `existing_text`, or `None`
/// when the action was confirmed and needs no follow-up guidance.
pub(crate) fn format_guidance(verdict: &EffectVerdict, existing_text: &str) -> Option<String> {
    if verdict.effect == ActionEffect::Confirmed {
        return None;
    }

    let mut header = format!("[effect: {}", verdict.effect.as_str());
    if let Some(code) = &verdict.error_code {
        header.push_str(&format!("; code={code}"));
    }
    if let Some(route) = &verdict.route {
        header.push_str(&format!("; route={route}"));
    }
    if let Some(mode) = &verdict.delivery_mode {
        header.push_str(&format!("; mode={mode}"));
    }
    header.push(']');

    let mut lines = vec![header];
    if let Some(hint) = &verdict.hint
        && !existing_text.contains(hint.as_str())
    {
        lines.push(format!("Hint: {hint}"));
    }

    let formatted_call = verdict
        .next_call
        .as_ref()
        .map(|(tool, args)| format_next_call(tool, args));

    let next = match verdict.effect {
        ActionEffect::Confirmed => unreachable!("returned early above"),
        ActionEffect::SuspectedNoop => {
            if let Some(call) = formatted_call {
                format!("Next: call {call} instead of repeating the same action.")
            } else {
                match verdict.escalation_target.as_deref() {
                    Some("pixel") => "Next: do not repeat the same accessibility action; act by pixel coordinates from the latest screenshot (still in background), then verify.".to_string(),
                    Some("foreground") => "Next: background input had no effect; retry only this step with delivery_mode:\"foreground\" if visible focus change is acceptable, or use a menu/shortcut route.".to_string(),
                    Some("page") => "Next: use browser page tools (computer_use_get_browser_state, then computer_use_browser_*) instead of desktop pointer input.".to_string(),
                    Some("session") => "Next: refresh the session or re-read the window state before retrying.".to_string(),
                    _ => "Next: do not repeat the same call unchanged; try pixel coordinates in background, a menu/shortcut, or re-read the window state.".to_string(),
                }
            }
        }
        ActionEffect::Unverifiable => {
            let mut msg = "Next: observe first (e.g. computer_use_get_window_state with since:\"latest\") before retrying — repeating blindly can click, type, or send twice.".to_string();
            if let Some(call) = formatted_call {
                msg.push_str(&format!(" If the fresh read shows no change, call {call}."));
            } else {
                match verdict.escalation_target.as_deref() {
                    Some("pixel") => msg.push_str(" If the fresh read shows no change, escalate to pixel coordinates in the background."),
                    Some("foreground") => msg.push_str(" If the fresh read shows no change, escalate only this step to delivery_mode:\"foreground\" if visible focus change is acceptable."),
                    Some("page") => msg.push_str(" If the fresh read shows no change, use browser page tools instead."),
                    Some("session") => msg.push_str(" If the fresh read shows no change, refresh the session or window state."),
                    _ => {}
                }
            }
            msg
        }
        ActionEffect::Partial => {
            let mut msg =
                "Next: read the window state to see what already took effect before continuing."
                    .to_string();
            if let Some(call) = formatted_call {
                msg.push_str(&format!(" Suggested follow-up: {call}."));
            }
            msg
        }
        ActionEffect::Refused => {
            if let Some(call) = formatted_call {
                format!("Next: call {call}.")
            } else {
                match verdict.escalation_target.as_deref() {
                    Some("pixel") => "Next: act by pixel coordinates from the latest screenshot instead.".to_string(),
                    Some("foreground") => "Next: background delivery was refused; use an element/menu route, or retry only this step with delivery_mode:\"foreground\" if visible focus change is acceptable.".to_string(),
                    Some("page") => "Next: use browser page tools instead of desktop input.".to_string(),
                    Some("session") => "Next: refresh the session or window state before retrying.".to_string(),
                    _ => String::new(),
                }
            }
        }
    };

    if !next.is_empty() {
        lines.push(next);
    }

    Some(lines.join("\n"))
}

/// Whether an acting tool is naturally repeatable without risking double-send,
/// double-typing or double-toggling when retried with identical arguments
/// after an unverified outcome.
pub(crate) fn is_repeatable_navigation(tool: &str, arguments: &Value) -> bool {
    match tool {
        "scroll" | "move_cursor" | "hover" => true,
        "press_key" => arguments
            .get("key")
            .and_then(Value::as_str)
            .is_some_and(|key| {
                matches!(
                    key.to_ascii_lowercase().as_str(),
                    "up" | "down"
                        | "left"
                        | "right"
                        | "arrowup"
                        | "arrowdown"
                        | "arrowleft"
                        | "arrowright"
                        | "pageup"
                        | "pagedown"
                        | "page_up"
                        | "page_down"
                        | "home"
                        | "end"
                        | "tab"
                        | "escape"
                        | "esc"
                )
            }),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn confirmed_verdict_produces_no_extra_guidance() {
        let reply = json!({
            "structuredContent": {
                "effect": "confirmed",
                "route": "accessibility",
                "delivery": { "mode": "background" }
            }
        });
        let verdict = parse_verdict(&reply).expect("verdict parsed");
        assert_eq!(verdict.effect, ActionEffect::Confirmed);
        assert_eq!(format_guidance(&verdict, "Clicked Save"), None);
    }

    #[test]
    fn suspected_noop_with_pixel_escalation_gives_concrete_next_step() {
        let reply = json!({
            "structuredContent": {
                "effect": "suspected_noop",
                "route": "accessibility",
                "delivery": { "mode": "background" },
                "escalation": { "target": "pixel", "reason": "suspected_noop" },
                "hint": "AXPress returned ok but the control did not change."
            }
        });
        let verdict = parse_verdict(&reply).expect("verdict parsed");
        let note = format_guidance(&verdict, "Clicked Starred").expect("guidance");
        assert!(note.contains("[effect: suspected_noop; route=accessibility; mode=background]"));
        assert!(note.contains("Hint: AXPress returned ok"));
        assert!(note.contains("pixel coordinates"));
    }

    #[test]
    fn suspected_noop_with_next_call_prefixes_tool_name() {
        let reply = json!({
            "structuredContent": {
                "effect": "suspected_noop",
                "route": "accessibility",
                "next_call": {
                    "tool": "click",
                    "arguments": { "pid": 42, "window_id": 7, "x": 120, "y": 80 }
                }
            }
        });
        let verdict = parse_verdict(&reply).expect("verdict parsed");
        let note = format_guidance(&verdict, "Sent").expect("guidance");
        assert!(
            note.contains("computer_use_click("),
            "next_call should use ZLO's computer_use_ prefix: {note}"
        );
        assert!(note.contains("\"x\":120"));
    }

    #[test]
    fn unverifiable_instructs_observe_first_before_escalating() {
        let reply = json!({
            "structuredContent": {
                "effect": "unverifiable",
                "route": "synthetic_events",
                "delivery": { "mode": "background" },
                "escalation": { "target": "foreground", "reason": "effect_unconfirmed" }
            }
        });
        let verdict = parse_verdict(&reply).expect("verdict parsed");
        let note = format_guidance(&verdict, "Sent, effect not verified").expect("guidance");
        assert!(note.contains("[effect: unverifiable; route=synthetic_events; mode=background]"));
        assert!(note.contains("observe first"));
        assert!(note.contains("repeating blindly can click, type, or send twice"));
        assert!(note.contains("If the fresh read shows no change"));
        assert!(note.contains("foreground"));
    }

    #[test]
    fn duplicate_hint_already_in_text_is_not_repeated() {
        let reply = json!({
            "structuredContent": {
                "effect": "refused",
                "error": {
                    "code": "background_unavailable",
                    "hint": "Use invoke_menu instead."
                },
                "next_call": {
                    "tool": "invoke_menu",
                    "arguments": { "path": ["File", "Save"] }
                }
            }
        });
        let verdict = parse_verdict(&reply).expect("verdict parsed");
        let note =
            format_guidance(&verdict, "Refused. Use invoke_menu instead.").expect("guidance");
        assert!(note.contains("[effect: refused; code=background_unavailable]"));
        assert!(!note.contains("Hint:"), "already present in text: {note}");
        assert!(note.contains("computer_use_invoke_menu("));
    }

    #[test]
    fn batch_steps_surfaces_last_non_confirmed_step() {
        let reply = json!({
            "structuredContent": {
                "steps": [
                    { "effect": "confirmed", "route": "accessibility" },
                    { "effect": "suspected_noop", "route": "accessibility", "escalation": { "target": "pixel", "reason": "suspected_noop" } }
                ]
            }
        });
        let verdict = parse_verdict(&reply).expect("verdict parsed");
        assert_eq!(verdict.effect, ActionEffect::SuspectedNoop);
        assert_eq!(verdict.escalation_target.as_deref(), Some("pixel"));
    }

    #[test]
    fn repeatable_navigation_only_exempts_scroll_cursor_and_nav_keys() {
        assert!(is_repeatable_navigation(
            "scroll",
            &json!({"direction": "down"})
        ));
        assert!(is_repeatable_navigation(
            "move_cursor",
            &json!({"x": 10, "y": 20})
        ));
        assert!(is_repeatable_navigation(
            "hover",
            &json!({"x": 10, "y": 20})
        ));
        assert!(is_repeatable_navigation(
            "press_key",
            &json!({"key": "Down"})
        ));
        assert!(is_repeatable_navigation(
            "press_key",
            &json!({"key": "Tab"})
        ));
        assert!(!is_repeatable_navigation(
            "press_key",
            &json!({"key": "Return"})
        ));
        assert!(!is_repeatable_navigation(
            "press_key",
            &json!({"key": "Backspace"})
        ));
        assert!(!is_repeatable_navigation(
            "click",
            &json!({"element_token": "s1:3"})
        ));
        assert!(!is_repeatable_navigation(
            "type_text",
            &json!({"text": "hello"})
        ));
    }
}
