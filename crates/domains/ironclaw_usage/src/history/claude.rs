//! Claude CLI transcripts, ported from t3code (MIT,
//! `apps/server/src/provider/Drivers/claudeUsage.ts`).
//!
//! Claude Code repeats a message's usage on every content block, and a
//! subagent's blocks progress from the stream start to the final usage, so
//! the copies share one dedupe key and are merged keeping each token count's
//! maximum (`super::merge_copies`). Advisor calls run on another model at its
//! own rates and appear only in `usage.iterations`, each its own record.

use std::sync::Arc;

use serde_json::Value;

use super::{Record, Speed, Totals, contains, parse_ms, token_count};

/// Claude Code's placeholder for local messages that never reached the API.
const SYNTHETIC: &str = "<synthetic>";

fn totals(usage: &Value) -> Totals {
    Totals {
        uncached: token_count(usage.get("input_tokens")),
        cached: token_count(usage.get("cache_read_input_tokens")),
        cache_write: token_count(usage.get("cache_creation_input_tokens")),
        output: token_count(usage.get("output_tokens")),
        // Anthropic folds thinking into output and does not break it out.
        reasoning: 0,
    }
}

fn hour_writes(usage: &Value) -> u64 {
    token_count(usage.pointer("/cache_creation/ephemeral_1h_input_tokens"))
}

pub(super) fn parse(line: &[u8]) -> Vec<Record> {
    if !contains(line, b"\"usage\"") {
        return Vec::new();
    }
    let Ok(parsed) = serde_json::from_slice::<Value>(line) else {
        return Vec::new();
    };
    if parsed.get("type").and_then(Value::as_str) != Some("assistant") {
        return Vec::new();
    }
    let Some(message) = parsed.get("message").filter(|m| m.is_object()) else {
        return Vec::new();
    };
    let Some(usage) = message.get("usage").filter(|u| u.is_object()) else {
        return Vec::new();
    };
    let Some(at_ms) = parsed
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_ms)
    else {
        return Vec::new();
    };
    let model = message
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if model.is_empty() || model == SYNTHETIC {
        return Vec::new();
    }
    let message_id = message.get("id").and_then(Value::as_str);
    let request_id = parsed.get("requestId").and_then(Value::as_str);
    let dedupe = (message_id.is_some() || request_id.is_some()).then(|| {
        format!(
            "{}:{}",
            message_id.unwrap_or_default(),
            request_id.unwrap_or_default()
        )
    });
    let session: Arc<str> = parsed
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .into();
    let speed = if usage.get("speed").and_then(Value::as_str) == Some("fast") {
        Speed::Fast
    } else {
        Speed::Standard
    };
    let mut records = vec![Record {
        at_ms,
        model: model.into(),
        rate_model: None,
        session: Arc::clone(&session),
        totals: totals(usage),
        cache_write_1h: hour_writes(usage),
        speed,
        reported_cost: parsed
            .get("costUSD")
            .and_then(Value::as_f64)
            .filter(|c| c.is_finite()),
        dedupe: dedupe.clone().map(String::into_boxed_str),
    }];
    let iterations = usage.get("iterations").and_then(Value::as_array);
    for (index, advisor) in iterations.into_iter().flatten().enumerate() {
        if advisor.get("type").and_then(Value::as_str) != Some("advisor_message") {
            continue;
        }
        let model = advisor
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if model.is_empty() || model == SYNTHETIC {
            continue;
        }
        records.push(Record {
            at_ms,
            model: model.into(),
            rate_model: None,
            session: Arc::clone(&session),
            totals: totals(advisor),
            cache_write_1h: hour_writes(advisor),
            speed,
            reported_cost: None,
            dedupe: dedupe
                .as_ref()
                .map(|key| format!("{key}:advisor:{index}").into_boxed_str()),
        });
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executor_and_advisor_calls_are_separate_records() {
        let line = br#"{"type":"assistant","timestamp":"2026-10-24T10:00:00Z","requestId":"r1","sessionId":"s1","message":{"id":"m1","model":"claude-opus-5-5","usage":{"input_tokens":10,"cache_read_input_tokens":100,"cache_creation_input_tokens":5,"cache_creation":{"ephemeral_1h_input_tokens":3},"output_tokens":20,"speed":"fast","iterations":[{"type":"message"},{"type":"advisor_message","model":"claude-fable-5-2","input_tokens":7,"output_tokens":2}]}}}"#;
        let records = parse(line);
        assert_eq!(records.len(), 2);
        let (executor, advisor) = (&records[0], &records[1]);
        assert_eq!(executor.totals.sum(), 135);
        assert_eq!(executor.cache_write_1h, 3);
        assert_eq!(executor.speed, Speed::Fast);
        assert_eq!(executor.dedupe.as_deref(), Some("m1:r1"));
        assert_eq!(&*advisor.model, "claude-fable-5-2");
        assert_eq!(advisor.totals.sum(), 9);
        assert_eq!(advisor.dedupe.as_deref(), Some("m1:r1:advisor:1"));
        let synthetic = br#"{"type":"assistant","timestamp":"2026-10-24T10:00:00Z","message":{"model":"<synthetic>","usage":{"output_tokens":1}}}"#;
        assert!(parse(synthetic).is_empty());
    }
}
