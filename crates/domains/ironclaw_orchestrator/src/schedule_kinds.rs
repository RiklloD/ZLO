//! The kinds of schedule the engine keeps itself, beside the clocks the
//! host's planner knows:
//!
//! - `{type:'webhook'}`: one run per request (`crate::schedule_webhooks`),
//! - `{type:'manual'}`: only when somebody asks, or the automation's script
//!   asked for its next run,
//! - `{type:'event', on:'turn_completed'|'turn_stopped', thread?}`: when a
//!   turn somebody started ends,
//! - `{type:'interval', everyMs}` below the planner's minute, for scripts.

use ironclaw_host_api::ids::ThreadId;
use serde_json::{Value, json};

use crate::engine::Result;
use crate::error::OrchestratorError;
use crate::model::Millis;
use crate::schedules::SchedulePlanner;

/// The shortest interval of a script.
const MIN_SCRIPT_INTERVAL_MS: i64 = 5_000;
/// From here up an interval is the planner's.
const PLANNER_INTERVAL_MS: i64 = 60_000;

pub(crate) const TURN_COMPLETED: &str = "turn_completed";
pub(crate) const TURN_STOPPED: &str = "turn_stopped";

fn kind(spec: &Value) -> &str {
    spec.get("type").and_then(Value::as_str).unwrap_or_default()
}

/// The webhook spec: no clock, one fire per request.
pub(crate) fn is_webhook(spec: &Value) -> bool {
    kind(spec) == "webhook"
}

pub(crate) fn is_event(spec: &Value) -> bool {
    kind(spec) == "event"
}

/// Nothing on a clock starts it.
fn clockless(spec: &Value) -> bool {
    matches!(kind(spec), "webhook" | "manual" | "event")
}

/// What a run the clock started says started it. A run its script asked for
/// (`zlo.again`) on an automation without a clock says `manual`.
pub(crate) fn clock_trigger(spec: &Value) -> &'static str {
    match kind(spec) {
        "interval" => "interval",
        "fixed_time" => "fixed_time",
        "cron" => "cron",
        _ => "manual",
    }
}

/// The period of a stored interval only scripts may have.
pub(crate) fn short_interval(spec: &Value) -> Option<i64> {
    if kind(spec) != "interval" {
        return None;
    }
    spec["everyMs"]
        .as_i64()
        .filter(|every| (MIN_SCRIPT_INTERVAL_MS..PLANNER_INTERVAL_MS).contains(every))
}

/// The canonical spec: what needs no planner is ours, every other clock goes
/// to it. `script`: the automation runs a program.
pub(crate) fn normalize_spec(
    planner: &dyn SchedulePlanner,
    raw: &Value,
    script: bool,
) -> Result<Value> {
    // Some models hand the object over as text; what does not parse is the
    // planner's to refuse.
    let parsed = raw
        .as_str()
        .and_then(|text| serde_json::from_str::<Value>(text).ok()); // silent-ok: the planner refuses the text itself
    let raw = parsed.as_ref().unwrap_or(raw);
    match kind(raw) {
        "webhook" => Ok(json!({"type": "webhook"})),
        "manual" => Ok(json!({"type": "manual"})),
        "event" => event(raw),
        "interval" if script => {
            let every = raw["everyMs"].as_f64().or_else(|| raw["every_ms"].as_f64());
            match every {
                Some(every) if every < MIN_SCRIPT_INTERVAL_MS as f64 => Err(
                    OrchestratorError::invalid("a script's interval is at least 5000 ms (everyMs)"),
                ),
                Some(every) if every < PLANNER_INTERVAL_MS as f64 => {
                    Ok(json!({"type": "interval", "everyMs": every as i64}))
                }
                _ => planner.normalize(raw),
            }
        }
        _ => planner.normalize(raw),
    }
}

fn event(raw: &Value) -> Result<Value> {
    let on = match raw["on"].as_str() {
        Some(on @ (TURN_COMPLETED | TURN_STOPPED)) => on,
        _ => {
            return Err(OrchestratorError::invalid(
                "event schedules need on: 'turn_completed' or 'turn_stopped'",
            ));
        }
    };
    let mut spec = json!({"type": "event", "on": on});
    match raw.get("thread") {
        None | Some(Value::Null) => {}
        Some(Value::String(thread)) if thread.trim().is_empty() => {}
        Some(Value::String(thread)) => {
            spec["thread"] = json!(ThreadId::new(thread.trim())?.as_str());
        }
        Some(_) => {
            return Err(OrchestratorError::invalid(
                "event thread must be a thread id",
            ));
        }
    }
    Ok(spec)
}

/// The one thread an event schedule listens to, if it names one.
pub(crate) fn event_thread(spec: &Value) -> Option<&str> {
    spec["thread"].as_str().filter(|_| is_event(spec))
}

/// Next clock slot; a kind without a clock has none.
pub(crate) fn next_slot(
    planner: &dyn SchedulePlanner,
    spec: &Value,
    last: Option<Millis>,
    now: Millis,
) -> Result<Option<Millis>> {
    if clockless(spec) {
        return Ok(None);
    }
    if let Some(every) = short_interval(spec) {
        // On the grid of the last slot, as the planner's intervals are;
        // slots missed while down are skipped.
        let base = last.unwrap_or(now);
        let behind = (now - base).max(0) / every;
        return Ok(Some(base + (behind + 1) * every));
    }
    planner.next_after(spec, last, now)
}

/// Human label of a stored spec.
pub(crate) fn describe(planner: Option<&dyn SchedulePlanner>, spec: &Value) -> String {
    match kind(spec) {
        "webhook" => "on each webhook request".to_string(),
        "manual" => "only when asked".to_string(),
        "event" => {
            let what = if spec["on"] == TURN_STOPPED {
                "stops"
            } else {
                "completes"
            };
            match event_thread(spec) {
                Some(_) => format!("when a turn of one thread {what}"),
                None => format!("when a turn {what}"),
            }
        }
        _ => match (short_interval(spec), planner) {
            (Some(every), _) => format!("every {} seconds", every / 1000),
            (None, Some(planner)) => planner.describe(spec),
            (None, None) => String::new(),
        },
    }
}
