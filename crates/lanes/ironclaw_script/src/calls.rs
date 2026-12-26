//! Answers one line of calls: `batch`, `sleep` and `now` here, everything
//! else by the host.

use std::sync::Arc;
use std::time::Duration;

use chrono::{Local, SecondsFormat, Utc};
use ironclaw_host_api::script::{MAX_SCRIPT_REPLY_BYTES, ScriptCallError, ScriptHost};
use serde_json::{Value, json};
use tokio::task::JoinSet;
use tokio::time::Instant;

const MAX_BATCH_CALLS: usize = 64;
const BATCH_AT_ONCE: usize = 16;

/// How many calls this one stands for.
pub(crate) fn count(op: &str, args: &Value) -> u32 {
    if op != "batch" {
        return 1;
    }
    let calls = args
        .get("calls")
        .and_then(Value::as_array)
        .map_or(1, |calls| calls.len().max(1));
    u32::try_from(calls).unwrap_or(u32::MAX)
}

/// The line that answers call `id`.
pub(crate) async fn answer(
    id: &Value,
    op: &str,
    args: Value,
    host: &Arc<dyn ScriptHost>,
    deadline: Instant,
) -> String {
    let result = if op == "batch" {
        batch(args, host, deadline).await
    } else {
        one(op, args, host, deadline).await
    };
    let line = line(id, result);
    if line.len() <= MAX_SCRIPT_REPLY_BYTES {
        return line;
    }
    self::line(
        id,
        Err(ScriptCallError::new(
            "reply_too_large",
            format!(
                "`{op}` answered {} bytes; {MAX_SCRIPT_REPLY_BYTES} is the most: ask for less",
                line.len()
            ),
        )),
    )
}

fn line(id: &Value, result: Result<Value, ScriptCallError>) -> String {
    let mut line = match result {
        Ok(value) => json!({ "id": id, "ok": value }),
        Err(error) => json!({ "id": id, "err": failure(&error) }),
    }
    .to_string();
    line.push('\n');
    line
}

fn failure(error: &ScriptCallError) -> Value {
    json!({ "code": error.code, "message": error.message })
}

async fn one(
    op: &str,
    args: Value,
    host: &Arc<dyn ScriptHost>,
    deadline: Instant,
) -> Result<Value, ScriptCallError> {
    match op {
        "sleep" => sleep(&args, deadline).await,
        "now" => Ok(now()),
        "batch" => Err(ScriptCallError::invalid("a batch cannot hold a batch")),
        _ => host.call(op, args).await,
    }
}

/// Runs the calls together and answers them in order. One that fails is a
/// failure in its place, not of the batch.
async fn batch(
    mut args: Value,
    host: &Arc<dyn ScriptHost>,
    deadline: Instant,
) -> Result<Value, ScriptCallError> {
    let Some(Value::Array(calls)) = args.get_mut("calls").map(Value::take) else {
        return Err(ScriptCallError::invalid("`calls` must be a list of calls"));
    };
    if calls.len() > MAX_BATCH_CALLS {
        return Err(ScriptCallError::invalid(format!(
            "a batch holds {MAX_BATCH_CALLS} calls at most, not {}",
            calls.len()
        )));
    }
    let mut answers = vec![Value::Null; calls.len()];
    let mut waiting = calls.into_iter().enumerate();
    // Dropped with the run, which ends the calls that are still under way.
    let mut running = JoinSet::new();
    loop {
        while running.len() < BATCH_AT_ONCE {
            let Some((index, call)) = waiting.next() else {
                break;
            };
            let host = Arc::clone(host);
            running.spawn(async move { (index, batched(call, &host, deadline).await) });
        }
        match running.join_next().await {
            None => break,
            Some(Ok((index, result))) => {
                if let Some(answer) = answers.get_mut(index) {
                    *answer = match result {
                        Ok(value) => json!({ "ok": value }),
                        Err(error) => json!({ "err": failure(&error) }),
                    };
                }
            }
            Some(Err(error)) => {
                tracing::debug!(%error, "a call of a script's batch broke off");
                return Err(ScriptCallError::new(
                    "internal",
                    "a call of the batch broke off",
                ));
            }
        }
    }
    Ok(Value::Array(answers))
}

async fn batched(
    mut call: Value,
    host: &Arc<dyn ScriptHost>,
    deadline: Instant,
) -> Result<Value, ScriptCallError> {
    let args = call.get_mut("args").map(Value::take).unwrap_or(Value::Null);
    let Some(op) = call.get("op").and_then(Value::as_str) else {
        return Err(ScriptCallError::invalid("a call needs an `op`"));
    };
    one(op, args, host, deadline).await
}

/// Sleeps, at most until the run's time is up (which then ends it).
async fn sleep(args: &Value, deadline: Instant) -> Result<Value, ScriptCallError> {
    let ms = args
        .get("ms")
        .and_then(Value::as_u64)
        .ok_or_else(|| ScriptCallError::invalid("`ms` must be a whole number of milliseconds"))?;
    let left = deadline.saturating_duration_since(Instant::now());
    tokio::time::sleep(Duration::from_millis(ms).min(left)).await;
    Ok(json!({}))
}

fn now() -> Value {
    let utc = Utc::now();
    let local = utc.with_timezone(&Local);
    json!({
        "ms": utc.timestamp_millis(),
        "iso": utc.to_rfc3339_opts(SecondsFormat::Millis, true),
        "local": local.format("%Y-%m-%dT%H:%M:%S").to_string(),
        "offset_minutes": local.offset().local_minus_utc() / 60,
    })
}
