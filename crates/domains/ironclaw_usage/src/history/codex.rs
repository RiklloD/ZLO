//! Codex rollouts, ported from t3code (MIT,
//! `apps/server/src/provider/Drivers/codexUsage.ts`).
//!
//! `token_count` events carry no model or service tier, so both are carried
//! forward: the model from the latest `turn_context`, the tier from the
//! latest `thread_settings_applied`. Identified `token_usage_record` request
//! ledgers are authoritative; legacy snapshots are validated against their
//! cumulative counters (replays, resumes that restart the counters, rewinds,
//! and requests an interrupted turn never reported). A forked rollout's
//! copied parent history, written in one burst after `session_meta`, is
//! skipped. t3code also resolves a request's tier from its own thread
//! records; ZLO has no such records, so the rollout's tier stands.

use std::sync::Arc;

use serde_json::Value;

use super::{Record, Speed, Totals, contains, parse_ms};

/// Forks copy parent history in a burst (0-40 ms gaps); a child's own usage
/// follows a model turn (5 s or more observed).
const FORK_COPY_MAX_GAP_MS: i64 = 1000;

/// `input`, `cached`, `cache_write`, `output`, `reasoning`, `total`.
type Usage = [u64; 6];
const INPUT: usize = 0;
const CACHED: usize = 1;
const CACHE_WRITE: usize = 2;
const OUTPUT: usize = 3;
const REASONING: usize = 4;
const TOTAL: usize = 5;

/// What a request bills as, fixed when it is read.
#[derive(Debug, Clone)]
struct Attribution {
    at_ms: i64,
    model: Arc<str>,
    speed: Speed,
}

#[derive(Debug, Clone)]
struct Pending {
    attribution: Attribution,
    usage: Usage,
}

/// What earlier lines of a rollout established.
#[derive(Debug, Clone, Default)]
pub(super) struct State {
    model: Arc<str>,
    speed: Speed,
    session: Arc<str>,
    saw_meta: bool,
    last_signature: Option<Usage>,
    last_cumulative: Option<Usage>,
    sequence_start: Option<(i64, Usage)>,
    latest_cumulative_at: Option<i64>,
    /// `token_usage_record` usage since the last cumulative snapshot.
    unreported: Option<Vec<Pending>>,
    ledger_active: bool,
    suppressing_fork: bool,
    fork_anchor_ms: i64,
}

/// JavaScript's largest safe integer.
const MAX_SAFE: f64 = 9_007_199_254_740_991.;

fn count(value: Option<&Value>, default: u64) -> Option<u64> {
    match value {
        None => Some(default),
        Some(v) => {
            let n = v.as_f64()?;
            // A safe integer, as t3code's schema demands; larger ones drop
            // the record.
            (n.is_finite() && (0. ..=MAX_SAFE).contains(&n) && n.fract() == 0.).then_some(n as u64)
        }
    }
}

/// A usage object, valid only when its parts add up.
fn read_usage(value: Option<&Value>) -> Option<Usage> {
    let raw = value?.as_object()?;
    let input = count(Some(raw.get("input_tokens")?), 0)?;
    let output = count(Some(raw.get("output_tokens")?), 0)?;
    let usage = [
        input,
        count(raw.get("cached_input_tokens"), 0)?,
        count(raw.get("cache_write_input_tokens"), 0)?,
        output,
        count(raw.get("reasoning_output_tokens"), 0)?,
        count(raw.get("total_tokens"), input.checked_add(output)?)?,
    ];
    valid(usage)
}

fn valid(u: Usage) -> Option<Usage> {
    let cached = u[CACHED].checked_add(u[CACHE_WRITE])?;
    let billed = u[INPUT].checked_add(u[OUTPUT])?;
    (cached <= u[INPUT] && u[REASONING] <= u[OUTPUT] && u[TOTAL] >= billed).then_some(u)
}

fn add(previous: Option<Usage>, last: &Usage) -> Option<Usage> {
    let base = previous.unwrap_or_default();
    let mut out = [0; 6];
    for k in 0..6 {
        out[k] = base[k].checked_add(last[k])?;
    }
    valid(out)
}

/// `a - b`, when every part stays non-negative and the result is valid.
fn sub(a: &Usage, b: &Usage) -> Option<Usage> {
    let mut out = [0; 6];
    for k in 0..6 {
        out[k] = a[k].checked_sub(b[k])?;
    }
    valid(out)
}

fn codex_speed(tier: Option<&Value>) -> Speed {
    match tier.and_then(Value::as_str) {
        Some("priority" | "fast") => Speed::Fast,
        Some("ultrafast") => Speed::Ultrafast,
        _ => Speed::Standard,
    }
}

impl State {
    fn date_baseline(&mut self, at_ms: i64) {
        self.latest_cumulative_at = Some(self.latest_cumulative_at.unwrap_or(at_ms).max(at_ms));
    }

    /// A zeroed baseline rebases the counters and forgets the sequence start.
    fn rebase(&mut self, cumulative: Usage, at_ms: i64) {
        self.last_cumulative = Some(cumulative);
        self.date_baseline(at_ms);
        self.unreported = None;
        if cumulative[INPUT] + cumulative[OUTPUT] == 0 {
            self.sequence_start = None;
        }
    }

    /// The first usage line past the copied burst ends suppression.
    fn is_fork_copy(&mut self, at_ms: i64) -> bool {
        if !self.suppressing_fork {
            return false;
        }
        if at_ms - self.fork_anchor_ms < FORK_COPY_MAX_GAP_MS {
            self.fork_anchor_ms = at_ms;
            return true;
        }
        self.suppressing_fork = false;
        self.last_signature = None;
        false
    }

    fn attribution(&self, at_ms: i64) -> Attribution {
        Attribution {
            at_ms,
            model: Arc::clone(&self.model),
            speed: self.speed,
        }
    }

    fn record(&self, usage: &Usage, a: &Attribution) -> Record {
        Record {
            at_ms: a.at_ms,
            model: Arc::clone(&a.model),
            rate_model: None,
            session: Arc::clone(&self.session),
            totals: Totals {
                // Codex reports input inclusive of the cached portion.
                uncached: usage[INPUT] - usage[CACHED] - usage[CACHE_WRITE],
                cached: usage[CACHED],
                cache_write: usage[CACHE_WRITE],
                output: usage[OUTPUT],
                reasoning: usage[REASONING],
            },
            cache_write_1h: 0,
            speed: a.speed,
            reported_cost: None,
            dedupe: None,
        }
    }
}

/// An interrupted turn can end before a snapshot reports its last request.
/// Bill the requests read since the previous snapshot only when they explain
/// the whole gap; `last` is the final one.
fn bridge(
    previous: Option<&Usage>,
    cumulative: &Usage,
    last: &Usage,
    pending: Option<&Vec<Pending>>,
) -> Option<Vec<Pending>> {
    let (previous, pending) = (previous?, pending?);
    let (finale, rest) = pending.split_last()?;
    let explained = (0..6).all(|k| {
        let sum = pending
            .iter()
            .try_fold(0u64, |sum, p| sum.checked_add(p.usage[k]));
        sum.is_some() && cumulative[k].checked_sub(previous[k]) == sum
    });
    if !explained {
        return None;
    }
    let remainder = sub(&finale.usage, last)?;
    Some(
        rest.iter()
            .cloned()
            .chain([Pending {
                attribution: finale.attribution.clone(),
                usage: remainder,
            }])
            .filter(|p| p.usage[INPUT] + p.usage[OUTPUT] > 0)
            .collect(),
    )
}

const MARKERS: [&[u8]; 5] = [
    b"\"token_count\"",
    b"\"token_usage_record\"",
    b"\"turn_context\"",
    b"\"thread_settings_applied\"",
    b"\"session_meta\"",
];

fn is_forked(payload: &Value) -> bool {
    payload.get("forked_from_id").is_some_and(Value::is_string)
        || payload
            .pointer("/source/subagent/thread_spawn/parent_thread_id")
            .is_some_and(Value::is_string)
}

pub(super) fn parse(line: &[u8], state: &mut State) -> Vec<Record> {
    if !MARKERS.iter().any(|m| contains(line, m)) {
        return Vec::new();
    }
    let Ok(parsed) = serde_json::from_slice::<Value>(line) else {
        return Vec::new();
    };
    let Some(payload) = parsed.get("payload").filter(|p| p.is_object()) else {
        return Vec::new();
    };
    let at = parsed
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_ms);
    let kind = parsed.get("type").and_then(Value::as_str);
    let payload_type = payload.get("type").and_then(Value::as_str);

    if kind == Some("session_meta") {
        // Only the first meta names this session; copied ancestors' would
        // misattribute later records.
        if state.saw_meta {
            return Vec::new();
        }
        state.saw_meta = true;
        if let Some(id) = payload
            .get("id")
            .filter(|v| !v.is_null())
            .or_else(|| payload.get("session_id"))
            .and_then(Value::as_str)
        {
            state.session = id.into();
        }
        if let Some(at) = at
            && is_forked(payload)
        {
            state.suppressing_fork = true;
            state.fork_anchor_ms = at;
        }
        return Vec::new();
    }

    if kind == Some("turn_context") {
        state.ledger_active = false;
        if let Some(model) = payload.get("model").and_then(Value::as_str) {
            state.model = model.into();
        }
        return Vec::new();
    }

    // Request ledgers include spending that context snapshots can omit.
    if kind == Some("token_usage_record") {
        let usage = read_usage(payload.get("usage"));
        let (Some(at), Some(usage)) = (at, usage) else {
            return Vec::new();
        };
        if state.model.is_empty() || state.is_fork_copy(at) {
            return Vec::new();
        }
        let response = payload
            .get("response_id")
            .and_then(Value::as_str)
            .filter(|r| !r.is_empty());
        let Some(response) = response else {
            state.ledger_active = false;
            let pending = Pending {
                attribution: state.attribution(at),
                usage,
            };
            state.unreported.get_or_insert_with(Vec::new).push(pending);
            return Vec::new();
        };
        let pending = state.unreported.take().unwrap_or_default();
        state.ledger_active = true;
        for request in &pending {
            state.last_cumulative = add(state.last_cumulative, &request.usage);
        }
        state.last_cumulative = add(state.last_cumulative, &usage);
        state.date_baseline(at);
        let mut records: Vec<Record> = pending
            .iter()
            .map(|p| state.record(&p.usage, &p.attribution))
            .collect();
        let mut last = state.record(&usage, &state.attribution(at));
        last.dedupe = serde_json::to_string(&["codex", &state.session, response])
            .ok()
            .map(String::into_boxed_str);
        records.push(last);
        return records;
    }

    if payload_type == Some("thread_settings_applied") {
        if let Some(settings) = payload.get("thread_settings").filter(|s| s.is_object()) {
            state.speed = codex_speed(settings.get("service_tier"));
        }
        return Vec::new();
    }

    if payload_type != Some("token_count") {
        return Vec::new();
    }
    let Some(info) = payload.get("info").filter(|i| i.is_object()) else {
        return Vec::new();
    };
    // Codex may re-emit these counters once the model or time is known.
    let Some(at) = at else { return Vec::new() };
    if state.model.is_empty() {
        return Vec::new();
    }
    let last = read_usage(info.get("last_token_usage"));
    let raw_cumulative = info.get("total_token_usage").filter(|v| !v.is_null());
    let has_cumulative = raw_cumulative.is_some();
    let cumulative = raw_cumulative.and_then(|v| read_usage(Some(v)));

    if state.is_fork_copy(at) {
        // Copied history is billed in the parent, but sets the child's baseline.
        if let Some(c) = cumulative {
            state.rebase(c, at);
        } else if !has_cumulative
            && let Some(l) = last
            && Some(l) != state.last_signature
        {
            state.last_cumulative = add(state.last_cumulative, &l);
            state.date_baseline(at);
        }
        state.last_signature = last;
        return Vec::new();
    }

    // Snapshots can rewind on resume and omit compaction spending;
    // identified requests are authoritative.
    if state.ledger_active {
        if let Some(c) = cumulative {
            state.rebase(c, at);
        }
        return Vec::new();
    }

    let previous = state.last_cumulative;
    let latest_at = state.latest_cumulative_at;
    let pending = state.unreported.clone();
    // A valid snapshot is the next baseline even when its request is malformed.
    if let Some(c) = cumulative {
        state.rebase(c, at);
    }
    // Codex repeats a snapshot when it refreshes the limits: that does not
    // report the requests still pending (t3code #67633).
    let unchanged = cumulative.is_some() && cumulative == previous;
    if unchanged {
        state.unreported.clone_from(&pending);
    }
    let Some(last) = last.filter(|_| !has_cumulative || cumulative.is_some()) else {
        return Vec::new();
    };
    // Zero-component counters report context size, not a request.
    if last[INPUT] + last[OUTPUT] == 0 {
        state.last_signature = None;
        return Vec::new();
    }
    if unchanged {
        return Vec::new();
    }
    if last[TOTAL] != last[INPUT] + last[OUTPUT] {
        return Vec::new();
    }

    let mut unreported: Vec<Pending> = Vec::new();
    match cumulative {
        Some(c) => {
            // A session resumed in a new process restarts its counters here.
            let restarted = c == last;
            let sequence_start = (at, last);
            // Only the same event is a replay; a later request can restart
            // with identical counters.
            if restarted && state.sequence_start == Some(sequence_start) {
                state.last_cumulative = previous;
                state.unreported = pending;
                if latest_at.is_none() {
                    state.latest_cumulative_at = None;
                }
                return Vec::new();
            }
            let lowered = previous.is_some_and(|p| (0..6).any(|k| c[k] < p[k]));
            let rewound = lowered && latest_at.is_some_and(|l| at > l);
            let reconciled = match previous {
                Some(p) if !rewound => (0..6).all(|k| c[k].checked_sub(p[k]) == Some(last[k])),
                _ => sub(&c, &last).is_some(),
            };
            if !restarted && !reconciled {
                match bridge(previous.as_ref(), &c, &last, pending.as_ref()) {
                    Some(bridged) => unreported = bridged,
                    None => {
                        // A rejected snapshot older than the baseline is a
                        // replay, not the next baseline.
                        let replayed = latest_at.is_some_and(|l| {
                            at < l || (at == l && lowered && c[INPUT] + c[OUTPUT] > 0)
                        });
                        if replayed {
                            state.last_cumulative = previous;
                            if pending.is_some() {
                                state.unreported = pending;
                            }
                        }
                        return Vec::new();
                    }
                }
            }
            if restarted {
                state.sequence_start = Some(sequence_start);
            }
        }
        None => {
            if Some(last) == state.last_signature {
                return Vec::new();
            }
            // Advance the expected totals so a cumulative re-emission is stale.
            let Some(advanced) = add(previous, &last) else {
                return Vec::new();
            };
            state.last_cumulative = Some(advanced);
            state.date_baseline(at);
        }
    }
    state.last_signature = Some(last);
    let mut records: Vec<Record> = unreported
        .iter()
        .map(|p| state.record(&p.usage, &p.attribution))
        .collect();
    records.push(state.record(&last, &state.attribution(at)));
    records
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(lines: &[&str]) -> Vec<Record> {
        let mut state = State::default();
        lines
            .iter()
            .flat_map(|l| parse(l.as_bytes(), &mut state))
            .collect()
    }

    #[test]
    fn the_model_comes_from_turn_context_and_repeats_drop() {
        let records = run(&[
            r#"{"type":"session_meta","timestamp":"2026-10-24T10:00:00Z","payload":{"id":"s1"}}"#,
            r#"{"type":"turn_context","timestamp":"2026-10-24T10:00:01Z","payload":{"model":"gpt-6.1-sol"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-10-24T10:00:02Z","payload":{"type":"thread_settings_applied","thread_settings":{"service_tier":"priority"}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-10-24T10:00:05Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"cached_input_tokens":60,"output_tokens":10,"reasoning_output_tokens":4},"total_token_usage":{"input_tokens":100,"cached_input_tokens":60,"output_tokens":10,"reasoning_output_tokens":4}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-10-24T10:00:06Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"cached_input_tokens":60,"output_tokens":10,"reasoning_output_tokens":4},"total_token_usage":{"input_tokens":100,"cached_input_tokens":60,"output_tokens":10,"reasoning_output_tokens":4}}}}"#,
        ]);
        assert_eq!(records.len(), 1, "the repeated event is dropped");
        let r = &records[0];
        assert_eq!((&*r.model, &*r.session), ("gpt-6.1-sol", "s1"));
        assert_eq!(r.speed, Speed::Fast, "priority bills as fast");
        assert_eq!(
            (r.totals.uncached, r.totals.cached, r.totals.output),
            (40, 60, 10)
        );
    }

    #[test]
    fn unsafe_counts_drop_the_record_and_a_null_id_falls_back() {
        let records = run(&[
            r#"{"type":"session_meta","timestamp":"2026-10-24T10:00:00Z","payload":{"id":null,"session_id":"s1"}}"#,
            r#"{"type":"turn_context","timestamp":"2026-10-24T10:00:01Z","payload":{"model":"gpt-6.2-sol"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-10-24T10:00:02Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"cached_input_tokens":1e20,"cache_write_input_tokens":1,"output_tokens":0,"total_tokens":100}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-10-24T10:00:03Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1e20,"output_tokens":1}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-10-24T10:00:04Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":30,"output_tokens":3}}}}"#,
        ]);
        assert_eq!(records.len(), 1, "only the sane event");
        assert_eq!(&*records[0].session, "s1");
        assert_eq!(records[0].totals.sum(), 33);
    }

    #[test]
    fn a_forked_rollout_skips_its_copied_history() {
        let records = run(&[
            r#"{"type":"session_meta","timestamp":"2026-10-24T10:00:00.000Z","payload":{"id":"child","forked_from_id":"parent"}}"#,
            r#"{"type":"turn_context","timestamp":"2026-10-24T10:00:00.010Z","payload":{"model":"gpt-6.1-sol"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-10-24T10:00:00.020Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":500,"output_tokens":50}}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-10-24T10:00:09.000Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":30,"output_tokens":3}}}}"#,
        ]);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].totals.sum(), 33);
    }

    #[test]
    fn identified_ledger_requests_bill_pending_ones_and_mute_snapshots() {
        let records = run(&[
            r#"{"type":"session_meta","timestamp":"2026-10-24T10:00:00Z","payload":{"id":"s1"}}"#,
            r#"{"type":"turn_context","timestamp":"2026-10-24T10:00:01Z","payload":{"model":"gpt-6.2-sol"}}"#,
            r#"{"type":"token_usage_record","timestamp":"2026-10-24T10:00:02Z","payload":{"usage":{"input_tokens":5,"output_tokens":1}}}"#,
            r#"{"type":"token_usage_record","timestamp":"2026-10-24T10:00:03Z","payload":{"response_id":"resp-1","usage":{"input_tokens":20,"output_tokens":2}}}"#,
            r#"{"type":"event_msg","timestamp":"2026-10-24T10:00:04Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":20,"output_tokens":2},"total_token_usage":{"input_tokens":25,"output_tokens":3}}}}"#,
        ]);
        let sums: Vec<u64> = records.iter().map(|r| r.totals.sum()).collect();
        assert_eq!(
            sums,
            [6, 22],
            "the pending request, then the identified one"
        );
        assert_eq!(
            records[1].dedupe.as_deref(),
            Some(r#"["codex","s1","resp-1"]"#)
        );
    }

    /// An interrupted turn's requests wait for a snapshot; one that only
    /// repeats the last (a limits refresh) does not report them.
    #[test]
    fn a_repeated_snapshot_keeps_the_pending_requests() {
        let snapshot = |t: &str, last: u64, total: u64| {
            format!(
                r#"{{"type":"event_msg","timestamp":"2026-10-24T10:00:{t}Z","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":{last},"output_tokens":0}},"total_token_usage":{{"input_tokens":{total},"output_tokens":0}}}}}}}}"#
            )
        };
        let request = |t: &str, input: u64| {
            format!(
                r#"{{"type":"token_usage_record","timestamp":"2026-10-24T10:00:{t}Z","payload":{{"usage":{{"input_tokens":{input},"output_tokens":0}}}}}}"#
            )
        };
        let lines = [
            r#"{"type":"turn_context","timestamp":"2026-10-24T10:00:01Z","payload":{"model":"gpt-6.2-sol"}}"#.to_string(),
            snapshot("02", 100, 100),
            request("03", 50),
            snapshot("04", 100, 100),
            request("05", 30),
            snapshot("06", 30, 180),
        ];
        let records = run(&lines.iter().map(String::as_str).collect::<Vec<_>>());
        let sums: Vec<u64> = records.iter().map(|r| r.totals.sum()).collect();
        assert_eq!(sums, [100, 50, 30]);
    }

    #[test]
    fn a_resumed_process_restarts_its_counters_and_a_replay_is_dropped() {
        let snapshot = |t: &str, last: u64, total: u64| {
            format!(
                r#"{{"type":"event_msg","timestamp":"2026-10-24T10:00:{t}Z","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":{last},"output_tokens":0}},"total_token_usage":{{"input_tokens":{total},"output_tokens":0}}}}}}}}"#
            )
        };
        let lines = [
            r#"{"type":"turn_context","timestamp":"2026-10-24T10:00:01Z","payload":{"model":"gpt-6.2-sol"}}"#.to_string(),
            snapshot("02", 10, 10),
            snapshot("03", 5, 15),
            // A new process: the counters restart at this request.
            snapshot("09", 7, 7),
            // The same event again is a replay.
            snapshot("09", 7, 7),
        ];
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let sums: Vec<u64> = run(&refs).iter().map(|r| r.totals.sum()).collect();
        assert_eq!(sums, [10, 5, 7]);
    }
}
