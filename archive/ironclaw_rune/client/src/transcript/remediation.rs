//! "How to fix this": host-authored setup remediation on a failed tool call.
//!
//! When the host refuses a call for a setup gap (an extension not connected,
//! no OAuth client on this install), it writes the remedy through the
//! trusted `HostRemediation` channel. That text reaches the thread as the
//! call's stored tool-result reference: a model observation with
//! `status: "error"`, `trust: "host_authored"` and the remedy in its
//! `generic_failure` detail. Only that exact provenance tag counts: an
//! untrusted tool's error text never becomes a fix-it line.

use crate::wire::TimelineMessage;

fn str_at<'a>(v: &'a serde_json::Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(|x| x.as_str())
}

/// Upper bound on a shown remedy, in characters (the host caps it at 4 KiB).
const FIX_MAX_CHARS: usize = 600;

/// The host-authored remedy a stored tool result carries, if any.
pub(super) fn host_remediation(message: &TimelineMessage) -> Option<String> {
    let content = message.content.as_deref()?;
    let envelope: serde_json::Value = serde_json::from_str(content).ok()?;
    let observation = envelope.get("model_observation")?;
    if str_at(observation, "trust") != Some("host_authored")
        || str_at(observation, "status") != Some("error")
    {
        return None;
    }
    let detail = observation.get("detail")?;
    if str_at(detail, "kind") != Some("generic_failure") {
        return None;
    }
    bounded(str_at(detail, "detail")?)
}

fn bounded(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some(match text.char_indices().nth(FIX_MAX_CHARS) {
        Some((at, _)) => format!("{}…", text[..at].trim_end()), // safety: char_indices boundary
        None => text.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(content: serde_json::Value) -> TimelineMessage {
        serde_json::from_value(serde_json::json!({
            "message_id": "m1", "sequence": 1, "kind": "tool_result_reference",
            "status": "finalized", "content": content.to_string(),
        }))
        .expect("message")
    }

    fn observation(trust: &str, status: &str, kind: &str) -> serde_json::Value {
        serde_json::json!({
            "version": 1, "result_ref": "result:abc", "safe_summary": "failed",
            "model_observation": {
                "schema_version": 1, "status": status, "summary": "The call failed.",
                "detail": {"kind": kind, "failure_kind": "operation_failed",
                           "detail": "Run `zlo serve` with the callback set."},
                "trust": trust,
            }
        })
    }

    #[test]
    fn only_host_authored_error_detail_is_a_remedy() {
        assert_eq!(
            host_remediation(&message(observation(
                "host_authored",
                "error",
                "generic_failure"
            )))
            .as_deref(),
            Some("Run `zlo serve` with the callback set.")
        );
        for (trust, status, kind) in [
            ("untrusted_tool_output", "error", "generic_failure"),
            ("host_authored", "ok", "generic_failure"),
            ("host_authored", "error", "invalid_input"),
        ] {
            assert_eq!(
                host_remediation(&message(observation(trust, status, kind))),
                None,
                "{trust}/{status}/{kind}"
            );
        }
        let mut no_trust = observation("host_authored", "error", "generic_failure");
        no_trust["model_observation"]
            .as_object_mut()
            .expect("object")
            .remove("trust");
        assert_eq!(host_remediation(&message(no_trust)), None, "fails closed");
    }

    #[test]
    fn a_long_remedy_is_cut_on_a_character_boundary() {
        let long = "é".repeat(FIX_MAX_CHARS + 50);
        let cut = bounded(&long).expect("text");
        assert_eq!(cut.chars().count(), FIX_MAX_CHARS + 1);
        assert!(cut.ends_with('…'));
    }
}
