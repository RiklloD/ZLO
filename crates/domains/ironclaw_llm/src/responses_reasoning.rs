use serde_json::{Value, json};

use crate::provider::{ChatMessage, Role};

const MAX_REASONING_SUMMARY_BYTES: usize = 64 * 1024;

/// The `reasoning` block; the effort is the request's pick
/// ([`crate::provider_routing::REASONING_EFFORT_METADATA`]), else medium.
pub(crate) fn summary_request(metadata: &std::collections::HashMap<String, String>) -> Value {
    let effort = metadata
        .get(crate::provider_routing::REASONING_EFFORT_METADATA)
        .map(String::as_str)
        .filter(|effort| !effort.is_empty())
        .unwrap_or("medium");
    json!({ "effort": effort, "summary": "auto" })
}

pub(crate) fn apply_summary_event(reasoning: &mut String, event_type: &str, data: &Value) -> bool {
    match event_type {
        "response.reasoning_summary_text.delta" => {
            if let Some(delta) = data.get("delta").and_then(|d| d.as_str()) {
                push_summary_text(reasoning, delta);
            }
            true
        }
        "response.reasoning_summary_text.done" => {
            if reasoning.is_empty()
                && let Some(text) = data.get("text").and_then(|t| t.as_str())
            {
                push_summary_text(reasoning, text);
            }
            true
        }
        "response.reasoning_summary_part.done" => {
            if reasoning.is_empty()
                && let Some(text) = data
                    .get("part")
                    .and_then(|part| part.get("text"))
                    .and_then(|text| text.as_str())
            {
                push_summary_text(reasoning, text);
            }
            true
        }
        _ => false,
    }
}

fn push_summary_text(reasoning: &mut String, text: &str) {
    if reasoning.len() >= MAX_REASONING_SUMMARY_BYTES {
        return;
    }
    let remaining = MAX_REASONING_SUMMARY_BYTES - reasoning.len();
    if text.len() <= remaining {
        reasoning.push_str(text);
        return;
    }
    for ch in text.chars() {
        if reasoning.len() + ch.len_utf8() > MAX_REASONING_SUMMARY_BYTES {
            break;
        }
        reasoning.push(ch);
    }
}

pub(crate) fn finish_summary(reasoning: String) -> Option<String> {
    (!reasoning.trim().is_empty()).then_some(reasoning)
}

/// The non-system messages in Responses API `input` order. Host reminders
/// trailing the transcript (memory recall, the runtime clock) move up to just
/// after the latest user message: they go on the wire as user items, and a
/// user item after the tool results opens a new turn, so the model drops the
/// turn's reasoning and starts over (computer use re-read the app state on
/// every step instead of acting on it).
pub(crate) fn input_messages(messages: &[ChatMessage]) -> Vec<&ChatMessage> {
    let mut ordered: Vec<&ChatMessage> =
        messages.iter().filter(|m| m.role != Role::System).collect();
    let tail = ordered
        .iter()
        .rposition(|m| m.role != Role::HostReminder)
        .map_or(0, |index| index + 1);
    if let Some(user) = ordered[..tail].iter().rposition(|m| m.role == Role::User)
        && user + 1 < tail
    {
        let reminders: Vec<&ChatMessage> = ordered.drain(tail..).collect();
        ordered.splice(user + 1..user + 1, reminders);
    }
    ordered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_request_enables_reasoning_effort() {
        let mut metadata = std::collections::HashMap::new();
        assert_eq!(
            summary_request(&metadata),
            json!({ "effort": "medium", "summary": "auto" })
        );
        metadata.insert(
            crate::provider_routing::REASONING_EFFORT_METADATA.to_string(),
            "xhigh".to_string(),
        );
        assert_eq!(
            summary_request(&metadata),
            json!({ "effort": "xhigh", "summary": "auto" })
        );
    }

    #[test]
    fn captures_summary_part_done_when_text_events_are_absent_cases() {
        for (case, reasoning_2, data_2, input, expected) in [
            (
                "captures summary part done when text events are absent",
                String::new(),
                json!({
                    "part": {
                        "type": "summary_text",
                        "text": "Checked the user request and selected a concise answer."
                    }
                }),
                "response.reasoning_summary_part.done",
                "Checked the user request and selected a concise answer.",
            ),
            (
                "captures summary text done when accumulator empty",
                String::new(),
                json!({
                    "text": "Fallback reasoning from done event"
                }),
                "response.reasoning_summary_text.done",
                "Fallback reasoning from done event",
            ),
            // Done event should not overwrite when accumulator has content
            (
                "done event does not overwrite accumulated deltas",
                "Existing delta content".to_string(),
                json!({
                    "text": "This should not overwrite"
                }),
                "response.reasoning_summary_text.done",
                "Existing delta content",
            ),
            (
                "part done does not overwrite accumulated deltas",
                "Existing delta content".to_string(),
                json!({
                    "part": {
                        "type": "summary_text",
                        "text": "This should not overwrite"
                    }
                }),
                "response.reasoning_summary_part.done",
                "Existing delta content",
            ),
            (
                "delta event appends to accumulator",
                "Initial ".to_string(),
                json!({
                    "delta": "continuation"
                }),
                "response.reasoning_summary_text.delta",
                "Initial continuation",
            ),
        ] {
            let mut reasoning = reasoning_2;
            let data = data_2;

            assert!(apply_summary_event(&mut reasoning, input, &data), "{case}");
            assert_eq!(reasoning, expected, "{case}");
        }
    }

    #[test]
    fn delta_event_ignores_non_string_delta() {
        let mut reasoning = String::new();
        let data = json!({
            "delta": 123  // Invalid type
        });

        assert!(apply_summary_event(
            &mut reasoning,
            "response.reasoning_summary_text.delta",
            &data
        ));
        assert_eq!(reasoning, "");
    }

    #[test]
    fn delta_event_stops_appending_at_summary_cap() {
        let mut reasoning = "a".repeat(MAX_REASONING_SUMMARY_BYTES - 2);
        let data = json!({
            "delta": "bcdef"
        });

        assert!(apply_summary_event(
            &mut reasoning,
            "response.reasoning_summary_text.delta",
            &data
        ));
        assert_eq!(reasoning.len(), MAX_REASONING_SUMMARY_BYTES);
        assert!(reasoning.ends_with("bc"));
    }

    #[test]
    fn delta_event_preserves_utf8_boundary_at_summary_cap() {
        let mut reasoning = "a".repeat(MAX_REASONING_SUMMARY_BYTES - 1);
        let data = json!({
            "delta": "é"
        });

        assert!(apply_summary_event(
            &mut reasoning,
            "response.reasoning_summary_text.delta",
            &data
        ));
        assert_eq!(reasoning.len(), MAX_REASONING_SUMMARY_BYTES - 1);
        assert!(reasoning.ends_with('a'));
    }

    #[test]
    fn unknown_event_type_returns_false() {
        let mut reasoning = String::new();
        let data = json!({});

        assert!(!apply_summary_event(
            &mut reasoning,
            "response.unknown_event",
            &data
        ));
    }

    #[test]
    fn finish_summary_returns_none_for_empty_string() {
        assert_eq!(finish_summary(String::new()), None);
    }

    #[test]
    fn finish_summary_returns_none_for_whitespace_only() {
        assert_eq!(finish_summary("   \n\t  ".to_string()), None);
    }

    #[test]
    fn finish_summary_returns_some_for_valid_content() {
        assert_eq!(
            finish_summary("Valid reasoning".to_string()),
            Some("Valid reasoning".to_string())
        );
    }
}
