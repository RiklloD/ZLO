//! Folding the CLI's stream-json frames into one turn's outcome and
//! telemetry. Pure: the process side feeds lines and timestamps in.

use std::time::Instant;

use claude_codes::{ClaudeOutput, OverageStatus, RateLimitInfo, RateLimitStatus, RateLimitWindow};
use ironclaw_orchestrator::runtime::{TurnEndStatus, TurnOutcome, TurnUsage};
use ironclaw_orchestrator::telemetry::{TurnTelemetry, tokens_per_second};
use serde_json::Value;

use super::failure::{self, FailedStart};

/// The CLI's own notices and errors arrive as replies of this "model".
const SYNTHETIC_MODEL: &str = "<synthetic>";
/// What a blocking Stop hook tells Claude opens with this.
const STOP_HOOK_FEEDBACK: &str = "Stop hook feedback:";

/// What one turn's frames add up to.
#[derive(Debug, Default)]
pub(crate) struct TurnFold {
    /// See [`Self::answered_before_stop`].
    answered: bool,
    model: Option<String>,
    /// Prompt-side tokens of the latest assistant message: (fresh, read, write).
    last_prompt: Option<(u64, u64, u64)>,
    /// A compaction after the latest assistant message, with the context it
    /// left when the CLI says (`post_tokens`). The call before it read the
    /// whole uncompacted context, so its figure no longer describes the
    /// session.
    compacted: Option<Option<u64>>,
    /// Streamed generation of the message in flight.
    first_delta: Option<Instant>,
    message_output: u64,
    /// Totals over finished messages.
    generation_ms: u64,
    generated_tokens: u64,
    rate_limit_resets_at: Option<i64>,
    rate_limited: bool,
    /// Which limit refused the turn, as the person reads it ("5-hour").
    limit_window: Option<&'static str>,
    /// The latest `unifiedWindows` reading (5-hour, weekly), as the CLI sent it.
    limit_windows: Option<serde_json::Value>,
    result: Option<ResultFold>,
    /// The latest reply: its message, and its text so far.
    reply: Option<(String, String)>,
    /// Replies a Stop hook had Claude go on from; its `result` names only
    /// the last one.
    continued: Vec<String>,
    /// The CLI compacts at this many tokens, short of the model's window.
    compacts_at: Option<u64>,
    /// How a CLI that never answered failed to start.
    failed_start: Option<FailedStart>,
    /// Background commands were still running when the turn stopped waiting.
    left_running: bool,
}

#[derive(Debug)]
struct ResultFold {
    is_error: bool,
    subtype: String,
    text: Option<String>,
    /// The CLI's own words about a failure (`errors`, else `result`).
    reason: String,
    api_status: Option<u16>,
    /// It cannot be waited out: the model needs usage credits.
    credits_required: bool,
    conversation_missing: bool,
    /// Every non-empty reply of the turn, oldest first. A steer sent while
    /// the turn runs gets its own `result`; the answer to the original
    /// prompt (a delegated task's brief) must not be lost behind it.
    replies: Vec<String>,
    usage: Option<TurnUsage>,
    context_window: Option<u64>,
}

impl TurnFold {
    /// The meter measures against `compacts_at`, when that is what fills up.
    pub(crate) fn compacting_at(compacts_at: Option<u64>) -> Self {
        Self {
            compacts_at,
            ..Self::default()
        }
    }

    /// See [`failure::failed_start`].
    pub(crate) fn failed_to_start(&mut self, how: Option<FailedStart>) {
        self.failed_start = how;
    }

    pub(crate) fn left_commands_running(&mut self) {
        self.left_running = true;
    }

    pub(crate) fn push_line(&mut self, line: &str, now: Instant) {
        self.push_line_steered(line, now, false, false);
    }

    /// Fold one stream-json line, ignoring Claude's intermediate
    /// `aborted_streaming` / `aborted_tools` `result` emitted when a
    /// steer interrupts in-flight work (matching T3 Code's
    /// `isClaudeActiveSteeringAbortResult`).
    pub(crate) fn push_line_steered(
        &mut self,
        line: &str,
        now: Instant,
        was_steered: bool,
        cancelled: bool,
    ) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        if !cancelled
            && was_steered
            && let Ok(raw) = serde_json::from_str::<serde_json::Value>(line)
            && raw.get("type").and_then(serde_json::Value::as_str) == Some("result")
            && super::steer::is_active_steering_abort_result(&raw)
        {
            return;
        }
        if line.contains(STOP_HOOK_FEEDBACK) {
            self.stop_hook_continues(line);
        }
        match ClaudeOutput::parse_json_tolerant(line) {
            Ok(frame) => self.push(frame, line, now),
            Err(error) => tracing::debug!(%error, "claude cli: unparsed stream frame"),
        }
    }

    /// A blocking Stop hook makes Claude go on after its answer, which is
    /// kept: the turn's `result` will hold only what Claude says next.
    fn stop_hook_continues(&mut self, line: &str) {
        // silent-ok: a line that is no JSON is reported by the caller
        let Ok(frame) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let content = &frame["message"]["content"];
        let said = content.as_str().or_else(|| content[0]["text"].as_str());
        if frame["type"] == "user"
            && frame["parent_tool_use_id"].is_null()
            && frame["isSynthetic"] == true
            && said.is_some_and(|text| text.starts_with(STOP_HOOK_FEEDBACK))
            && let Some((_, answer)) = self.reply.take()
        {
            self.continued.push(answer);
        }
    }

    fn push(&mut self, frame: ClaudeOutput, line: &str, now: Instant) {
        match frame {
            // A forked skill's agent has a context and a model of its own.
            ClaudeOutput::Assistant(msg) if msg.parent_tool_use_id.is_some() => {}
            ClaudeOutput::Assistant(msg) => {
                // A refused call repeats its limit here on every retry; the
                // CLI throttles the unchanged `rate_limit_event` (2.1.292+).
                if let Some(info) = msg
                    .api_error_params
                    .as_ref()
                    .and_then(|p| p.rate_limit_info.as_ref())
                {
                    self.refused_by(info, Some(now_secs()));
                }
                if msg.message.model == SYNTHETIC_MODEL {
                    return;
                }
                self.model = Some(msg.message.model.clone());
                // silent-ok: the typed parse above took this very line
                let raw: Value = serde_json::from_str(line).unwrap_or_default();
                self.note_reply(&raw["message"]);
                if self.note_prompt(&raw["message"]["usage"]) {
                    self.compacted = None;
                }
            }
            ClaudeOutput::System(sys) => {
                if let Some(boundary) = sys.as_compact_boundary() {
                    self.compacted = Some(boundary.compact_metadata.post_tokens);
                }
            }
            ClaudeOutput::StreamEvent(ev) => {
                if ev.parent_tool_use_id.is_none() {
                    self.push_stream_event(&ev.event, now);
                }
            }
            ClaudeOutput::RateLimitEvent(ev) => {
                let info = ev.rate_limit_info;
                if let Some(windows) = &info.unified_windows {
                    self.limit_windows = serde_json::to_value(windows).ok();
                }
                self.refused_by(&info, None);
            }
            ClaudeOutput::Result(r) => {
                let usage = r.usage.as_ref().map(|u| TurnUsage {
                    input_tokens: u64::from(u.input_tokens),
                    output_tokens: u64::from(u.output_tokens),
                    cache_read_tokens: u64::from(u.cache_read_input_tokens),
                    cache_creation_tokens: u64::from(u.cache_creation_input_tokens),
                    context_window: None,
                });
                // The window of the model that answered, else the largest.
                let context_window = r.model_usage.as_ref().and_then(|m| {
                    self.model
                        .as_ref()
                        .and_then(|name| {
                            // A model on its long window is listed as `<id>[1m]`.
                            m.get(name).or_else(|| m.get(&format!("{name}[1m]")))
                        })
                        .map(|e| e.context_window)
                        .or_else(|| m.values().map(|e| e.context_window).max())
                        .filter(|w| *w > 0)
                        .map(|w| self.compacts_at.map_or(w, |at| w.min(at)))
                });
                let earlier = self.result.take();
                // Each `result` counts only its own part of the turn (a
                // steer's, a background command's end).
                let usage = add_usage(earlier.as_ref().and_then(|f| f.usage), usage);
                let mut replies = earlier.map(|f| f.replies).unwrap_or_default();
                replies.append(&mut self.continued);
                self.reply = None;
                if !r.is_error
                    && let Some(reply) =
                        r.result.as_deref().map(str::trim).filter(|t| !t.is_empty())
                {
                    replies.push(reply.to_string());
                }
                let reason = if r.errors.is_empty() {
                    r.result.clone().unwrap_or_default()
                } else {
                    r.errors.join("\n")
                };
                self.result = Some(ResultFold {
                    is_error: r.is_error,
                    subtype: format!("{:?}", r.subtype).to_lowercase(),
                    text: r.result.clone(),
                    api_status: r.api_error_status,
                    credits_required: r.api_error.as_deref()
                        == Some("model_requires_usage_credits")
                        || needs_credits(&reason),
                    conversation_missing: reason.starts_with("No conversation found with session"),
                    reason,
                    replies,
                    usage: usage.map(|u| TurnUsage {
                        context_window,
                        ..u
                    }),
                    context_window,
                });
            }
            _ => {}
        }
    }

    /// Text of a reply comes in one frame per block.
    fn note_reply(&mut self, message: &Value) {
        let id = message["id"].as_str().unwrap_or_default();
        for block in message["content"].as_array().into_iter().flatten() {
            let Some(text) = block["text"].as_str().filter(|t| !t.trim().is_empty()) else {
                continue;
            };
            match &mut self.reply {
                Some((of, said)) if of == id => {
                    said.push_str("\n\n");
                    said.push_str(text.trim());
                }
                _ => self.reply = Some((id.to_string(), text.trim().to_string())),
            }
        }
    }

    /// The context a call read. Gateways send usage that is empty or comes
    /// late: a frame without any says nothing about the context.
    fn note_prompt(&mut self, usage: &Value) -> bool {
        let prompt = prompt_tokens(usage);
        self.last_prompt = prompt.or(self.last_prompt);
        prompt.is_some()
    }

    /// A rejected limit reading: the turn is limited until `resetsAt`. With
    /// `not_before` (a blocked call's record, which is never updated) a reset
    /// already past arms nothing.
    fn refused_by(&mut self, info: &RateLimitInfo, not_before: Option<u64>) {
        // Extra usage carries the turn on, and a limit that only credits lift
        // never resets.
        let carried_on = matches!(info.overage_status, Some(OverageStatus::Allowed))
            || info.is_using_overage == Some(true)
            || info.overage_in_use == Some(true);
        if !matches!(info.status, RateLimitStatus::Rejected)
            || carried_on
            || only_credits_lift(info)
        {
            return;
        }
        self.rate_limited = true;
        if let Some(window) = &info.rate_limit_type {
            self.limit_window = Some(window_label(window));
        }
        if let Some(at) = info
            .resets_at
            .filter(|at| not_before.is_none_or(|now| *at > now))
        {
            self.rate_limit_resets_at = Some(at as i64 * 1000);
        }
    }

    fn push_stream_event(&mut self, event: &serde_json::Value, now: Instant) {
        match event.get("type").and_then(|t| t.as_str()) {
            Some("message_start") => {
                self.first_delta = None;
                self.message_output = 0;
                let msg = &event["message"];
                if let Some(model) = msg.get("model").and_then(|m| m.as_str()) {
                    self.model = Some(model.to_string());
                }
                self.note_prompt(&msg["usage"]);
            }
            Some("content_block_delta") => {
                self.first_delta.get_or_insert(now);
            }
            Some("message_delta") => {
                self.note_prompt(&event["usage"]);
                if let Some(out) = event["usage"].get("output_tokens").and_then(|v| v.as_u64()) {
                    self.message_output = out;
                }
            }
            Some("message_stop") => {
                if let Some(start) = self.first_delta.take() {
                    self.generation_ms += now.duration_since(start).as_millis() as u64;
                    self.generated_tokens += self.message_output;
                }
                self.message_output = 0;
            }
            _ => {}
        }
    }

    /// A `result` frame has arrived.
    pub(crate) fn has_result(&self) -> bool {
        self.result.is_some()
    }

    pub(crate) fn limit_windows(&self) -> Option<&serde_json::Value> {
        self.limit_windows.as_ref()
    }

    /// After a compaction the context is what it left (`None` when the CLI
    /// does not say, so readers estimate instead of showing a stale count).
    pub(crate) fn telemetry(&self, provider: &str) -> Option<TurnTelemetry> {
        let measured = match (self.compacted, self.last_prompt) {
            (Some(left), _) => TurnTelemetry {
                context_used: left,
                ..TurnTelemetry::default()
            },
            (None, Some((input, read, write))) => {
                TurnTelemetry::from_prompt_tokens(input, read, write)
            }
            (None, None) => return None,
        };
        Some(TurnTelemetry {
            provider: Some(provider.to_string()),
            model: self.model.clone(),
            context_max: self.result.as_ref().and_then(|r| r.context_window),
            tps: tokens_per_second(self.generated_tokens, self.generation_ms),
            ..measured
        })
    }

    /// The result is in and nothing more can be asked of the CLI: a Stop
    /// from here on only ends a slow exit, so the turn keeps its answer.
    ///
    /// A turn that only waits for a background command has its answer too,
    /// until another message is taken (`false`).
    pub(crate) fn answered_before_stop(&mut self, answered: bool) {
        self.answered = answered;
    }

    /// The turn's outcome once the process is gone.
    pub(crate) fn outcome(&self, cancelled: bool, exit: Option<i32>) -> TurnOutcome {
        if cancelled && !self.answered {
            return TurnOutcome::ended(TurnEndStatus::Cancelled, None);
        }
        let Some(result) = &self.result else {
            return self.ended_without_result(exit);
        };
        if !result.is_error {
            let mut text = if result.replies.len() > 1 {
                Some(result.replies.join("\n\n"))
            } else {
                result.text.clone()
            };
            if self.left_running {
                text = Some(format!("{}\n\n{LEFT_RUNNING}", text.unwrap_or_default()));
            }
            return TurnOutcome {
                usage: result.usage,
                ..TurnOutcome::completed(text)
            };
        }
        let text = &result.reason;
        let resets_at = self
            .rate_limit_resets_at
            .or_else(|| legacy_limit_reset(text));
        let limited = !result.credits_required
            && (self.rate_limited || resets_at.is_some() || mentions_usage_limit(text));
        let error = if limited {
            self.limit_error()
        } else if mentions_sign_in(text) {
            SIGN_IN_REQUIRED.to_string()
        } else if result.conversation_missing {
            failure::CONVERSATION_MISSING.to_string()
        } else if result.api_status == Some(OVERLOADED) {
            "Claude is overloaded right now. Try again in a few minutes.".to_string()
        } else {
            failure::said(text).unwrap_or_else(|| format!("claude cli error ({})", result.subtype))
        };
        TurnOutcome {
            usage: result.usage,
            usage_limit_resets_at: if limited { resets_at } else { None },
            ..TurnOutcome::ended(TurnEndStatus::Failed, Some(error))
        }
    }

    fn limit_error(&self) -> String {
        format!(
            "usage_limit: the Claude {} limit is reached",
            self.limit_window.unwrap_or("subscription")
        )
    }

    fn ended_without_result(&self, exit: Option<i32>) -> TurnOutcome {
        let (error, resets_at) = match &self.failed_start {
            Some(FailedStart::OverQuota(resets_at)) => (self.limit_error(), *resets_at),
            Some(FailedStart::Because(reason)) => ((*reason).to_string(), None),
            None => {
                let code = exit.map_or_else(|| "signal".to_string(), |c| c.to_string());
                let error = format!("claude cli exited without a result (exit {code})");
                (error, None)
            }
        };
        TurnOutcome {
            usage_limit_resets_at: resets_at,
            ..TurnOutcome::ended(TurnEndStatus::Failed, Some(error))
        }
    }
}

/// The API's status for "too many people at once".
const OVERLOADED: u16 = 529;

/// Ends the answer of a turn that stopped background commands.
const LEFT_RUNNING: &str =
    "(A background command was still running when this turn ended, so it was stopped.)";

/// `(fresh, read, write)` prompt tokens of `usage`; `None` when it has none.
/// After an advisor's call the totals count the same context twice, so the
/// model's own last pass counts.
fn prompt_tokens(usage: &Value) -> Option<(u64, u64, u64)> {
    let passes = usage["iterations"].as_array();
    let own = passes.and_then(|p| p.iter().rfind(|pass| pass["type"] == "message"));
    let usage = own.unwrap_or(usage);
    let count = |key: &str| usage[key].as_u64().unwrap_or(0);
    let tokens = (
        count("input_tokens"),
        count("cache_read_input_tokens"),
        count("cache_creation_input_tokens"),
    );
    (tokens != (0, 0, 0)).then_some(tokens)
}

fn add_usage(earlier: Option<TurnUsage>, more: Option<TurnUsage>) -> Option<TurnUsage> {
    let (Some(a), Some(b)) = (earlier, more) else {
        return earlier.or(more);
    };
    Some(TurnUsage {
        input_tokens: a.input_tokens.saturating_add(b.input_tokens),
        output_tokens: a.output_tokens.saturating_add(b.output_tokens),
        cache_read_tokens: a.cache_read_tokens.saturating_add(b.cache_read_tokens),
        cache_creation_tokens: a
            .cache_creation_tokens
            .saturating_add(b.cache_creation_tokens),
        context_window: b.context_window,
    })
}

/// The extra-usage "limit" of an account that has none to use: no reset
/// lifts it, so waiting for one would be for nothing.
fn only_credits_lift(info: &RateLimitInfo) -> bool {
    let reason = info
        .overage_disabled_reason
        .as_ref()
        .and_then(|r| serde_json::to_value(r).ok()); // silent-ok: an unreadable reason is none
    let reason = reason.as_ref().and_then(Value::as_str).unwrap_or_default();
    matches!(info.rate_limit_type, Some(RateLimitWindow::Overage))
        && (matches!(reason, "overage_not_provisioned" | "no_limits_configured")
            || reason.ends_with("_disabled")
            || reason.ends_with("_zero_credit_limit"))
}

/// The API refuses the call until the account has usage credits.
fn needs_credits(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    lower.contains("usage credits required for 1m context")
        || lower.contains("usage credits are required for long context")
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) // silent-ok: a clock before 1970 treats every reset as ahead
}

fn window_label(window: &RateLimitWindow) -> &'static str {
    match window {
        RateLimitWindow::FiveHour => "5-hour",
        RateLimitWindow::SevenDay | RateLimitWindow::SevenDayOverageIncluded => "weekly",
        RateLimitWindow::SevenDayOpus => "weekly Opus",
        RateLimitWindow::SevenDaySonnet => "weekly Sonnet",
        RateLimitWindow::Overage => "extra-usage",
        RateLimitWindow::Unknown(_) => "subscription",
    }
}

/// Older CLIs end a limited turn with `...usage limit reached|<epoch secs>`.
fn legacy_limit_reset(text: &str) -> Option<i64> {
    let (_, tail) = text.rsplit_once('|')?;
    let secs: i64 = tail.trim().parse().ok()?;
    (secs > 1_000_000_000).then_some(secs * 1000)
}

/// The turn failed because the CLI's login is missing or expired. One
/// text for both logins: the fold does not know which it ran on.
pub(crate) const SIGN_IN_REQUIRED: &str = "claude cli: sign-in required, its login expired or is missing \
     (run `claude auth login` in a terminal; for Claude CLI 2, \
     `CLAUDE_CONFIG_DIR=~/.claude-account2 claude auth login`)";

/// The CLI reports a dead login as an ordinary result (`subtype: success`,
/// `is_error`), told apart only by its text.
fn mentions_sign_in(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "failed to authenticate",
        "claude auth login",
        "please run /login",
        "invalid api key",
        "not logged in",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

fn mentions_usage_limit(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    ["usage limit", "session limit", "weekly limit", "rate limit"]
        .iter()
        .any(|p| lower.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const BIG_CALL: &str = r#"{"type":"assistant","message":{"id":"m","type":"message","role":"assistant","model":"claude-haiku-5-5","content":[{"type":"text","text":"summary"}],"usage":{"input_tokens":10,"cache_read_input_tokens":170000,"cache_creation_input_tokens":0,"output_tokens":900}},"session_id":"s","uuid":"a1"}"#;
    const RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":600,"duration_api_ms":500,"num_turns":1,"result":"","session_id":"s","total_cost_usd":0.01,"usage":{"input_tokens":10,"cache_read_input_tokens":170000,"cache_creation_input_tokens":0,"output_tokens":900},"modelUsage":{"claude-haiku-5-5":{"inputTokens":10,"outputTokens":900,"cacheReadInputTokens":170000,"cacheCreationInputTokens":0,"webSearchRequests":0,"costUSD":0.01,"contextWindow":200000,"maxOutputTokens":32000}}}"#;

    fn boundary(post: Option<u64>) -> String {
        let post = post
            .map(|p| format!(r#","post_tokens":{p}"#))
            .unwrap_or_default();
        format!(
            r#"{{"type":"system","subtype":"compact_boundary","session_id":"s","uuid":"b","compact_metadata":{{"pre_tokens":170010,"trigger":"manual"{post}}}}}"#
        )
    }

    #[test]
    fn a_compaction_reports_the_context_it_left_not_the_one_it_read() {
        let t = Instant::now();
        let mut fold = TurnFold::default();
        for line in [BIG_CALL, &boundary(Some(9_000)), RESULT] {
            fold.push_line(line, t);
        }
        let tel = fold.telemetry("claude-cli").expect("telemetry");
        assert_eq!(
            (tel.context_used, tel.context_max),
            (Some(9_000), Some(200_000))
        );

        // No post-compaction count: the exact figure is gone, not stale.
        let mut fold = TurnFold::default();
        for line in [BIG_CALL, &boundary(None), RESULT] {
            fold.push_line(line, t);
        }
        let tel = fold.telemetry("claude-cli").expect("telemetry");
        assert_eq!((tel.context_used, tel.context_max), (None, Some(200_000)));

        // A call after the boundary measured the compacted context itself.
        let mut fold = TurnFold::default();
        let after = BIG_CALL.replace("170000", "7000");
        for line in [BIG_CALL, &boundary(Some(9_000)), &after, RESULT] {
            fold.push_line(line, t);
        }
        assert_eq!(
            fold.telemetry("claude-cli")
                .expect("telemetry")
                .context_used,
            Some(7_010)
        );

        // A compaction alone (the idle /compact run streams no call of its own).
        let mut fold = TurnFold::default();
        for line in [&boundary(Some(9_000)), RESULT] {
            fold.push_line(line, t);
        }
        assert_eq!(
            fold.telemetry("claude-cli")
                .expect("telemetry")
                .context_used,
            Some(9_000)
        );
    }

    #[test]
    fn usage_limit_result_arms_resume_at_reset() {
        let mut fold = TurnFold::default();
        let t = Instant::now();
        fold.push_line(
            r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1792801800},"session_id":"s","uuid":"u"}"#,
            t,
        );
        fold.push_line(
            r#"{"type":"result","subtype":"success","is_error":true,"duration_ms":5,"duration_api_ms":0,"num_turns":1,"result":"You've hit your session limit","session_id":"s","total_cost_usd":0}"#,
            t + Duration::from_millis(5),
        );
        let outcome = fold.outcome(false, Some(1));
        assert_eq!(outcome.status, TurnEndStatus::Failed);
        assert_eq!(outcome.usage_limit_resets_at, Some(1_792_801_800_000));
        assert!(!outcome.error.unwrap_or_default().contains("hit your"));
    }

    /// An expired login comes back as `subtype: success` with `is_error`:
    /// the error names the sign-in, not "claude cli error (success)".
    #[test]
    fn an_expired_login_says_sign_in_required() {
        let mut fold = TurnFold::default();
        fold.push_line(
            r#"{"type":"result","subtype":"success","is_error":true,"duration_ms":5,"duration_api_ms":0,"num_turns":1,"result":"Failed to authenticate: this login reached its time limit and cannot be renewed. Run `claude auth login` to sign in again","session_id":"s","total_cost_usd":0}"#,
            Instant::now(),
        );
        let outcome = fold.outcome(false, Some(1));
        assert_eq!(outcome.status, TurnEndStatus::Failed);
        assert_eq!(outcome.error.as_deref(), Some(SIGN_IN_REQUIRED));
        assert_eq!(outcome.usage_limit_resets_at, None);
    }

    /// 2.1.292+ repeats a refusal on the blocked assistant frame (the
    /// `rate_limit_event` is throttled); the error names the limit, and a
    /// reset already in the past arms nothing.
    #[test]
    fn a_blocked_assistant_frame_names_the_limit_and_its_reset() {
        let t = Instant::now();
        let reset = now_secs() + 3_600;
        let blocked = |at: u64| {
            format!(
                r#"{{"type":"assistant","message":{{"id":"m","type":"message","role":"assistant","model":"claude-opus-5-5","content":[{{"type":"text","text":"You've hit your limit"}}]}},"session_id":"s","uuid":"a1","is_api_error_message":true,"api_error":"usage_limit_reached","api_error_params":{{"rate_limit_info":{{"status":"rejected","rateLimitType":"five_hour","resetsAt":{at},"isUsingOverage":false}}}}}}"#
            )
        };
        let failed = r#"{"type":"result","subtype":"success","is_error":true,"duration_ms":5,"duration_api_ms":0,"num_turns":1,"result":"You've hit your limit","session_id":"s","total_cost_usd":0}"#;
        let mut fold = TurnFold::default();
        fold.push_line(&blocked(reset), t);
        fold.push_line(failed, t);
        let outcome = fold.outcome(false, Some(1));
        assert_eq!(outcome.usage_limit_resets_at, Some(reset as i64 * 1000));
        assert_eq!(
            outcome.error.as_deref(),
            Some("usage_limit: the Claude 5-hour limit is reached")
        );

        let mut stale = TurnFold::default();
        stale.push_line(&blocked(1_000_000_000), t);
        stale.push_line(failed, t);
        let outcome = stale.outcome(false, Some(1));
        assert_eq!(outcome.usage_limit_resets_at, None);
        assert!(
            outcome
                .error
                .unwrap_or_default()
                .starts_with("usage_limit:")
        );
    }

    /// A steer during a delegated child's turn ends in a second `result`.
    /// The task result keeps the answer to the brief ahead of it (it used
    /// to be replaced by the steer's reply).
    #[test]
    fn a_steered_turn_keeps_every_reply() {
        let mut fold = TurnFold::default();
        let t = Instant::now();
        let result = |text: &str| {
            format!(
                r#"{{"type":"result","subtype":"success","is_error":false,"duration_ms":5,"duration_api_ms":0,"num_turns":1,"result":"{text}","session_id":"s","total_cost_usd":0}}"#
            )
        };
        fold.push_line(&result("## Review: the full findings"), t);
        fold.push_line(&result("Stopped."), t + Duration::from_millis(5));
        let outcome = fold.outcome(false, Some(0));
        assert_eq!(outcome.status, TurnEndStatus::Completed);
        assert_eq!(
            outcome.final_text.as_deref(),
            Some("## Review: the full findings\n\nStopped.")
        );

        let mut single = TurnFold::default();
        single.push_line(&result("Only reply"), t);
        assert_eq!(
            single.outcome(false, Some(0)).final_text.as_deref(),
            Some("Only reply")
        );
    }

    /// A steer can interrupt streaming/tools with an intermediate
    /// `aborted_streaming` or `aborted_tools` result. When steered and not
    /// user-cancelled, `TurnFold` ignores that intermediate abort so the turn
    /// stays open and completes cleanly with the steer's final result.
    #[test]
    fn active_steering_abort_result_is_ignored_until_steer_finishes() {
        let t = Instant::now();
        for reason in ["aborted_streaming", "aborted_tools"] {
            let abort = format!(
                r#"{{"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"{reason}","duration_ms":5,"duration_api_ms":0,"num_turns":1,"result":"","session_id":"s","total_cost_usd":0}}"#
            );
            let final_ok = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":5,"duration_api_ms":0,"num_turns":1,"result":"Word doc written.","session_id":"s","total_cost_usd":0}"#;

            let mut fold = TurnFold::default();
            fold.push_line_steered(&abort, t, true, false);
            assert!(!fold.has_result(), "{reason}: abort must not settle fold");
            fold.push_line_steered(final_ok, t + Duration::from_millis(5), true, false);
            assert!(fold.has_result());
            let outcome = fold.outcome(false, Some(0));
            assert_eq!(outcome.status, TurnEndStatus::Completed);
            assert_eq!(outcome.final_text.as_deref(), Some("Word doc written."));

            // Without a steer, the same error result is NOT ignored.
            let mut unsteered = TurnFold::default();
            unsteered.push_line_steered(&abort, t, false, false);
            assert!(unsteered.has_result());
            assert_eq!(
                unsteered.outcome(false, Some(1)).status,
                TurnEndStatus::Failed
            );

            // When user-cancelled, outcome is Cancelled.
            let mut stopped = TurnFold::default();
            stopped.push_line_steered(&abort, t, true, true);
            assert_eq!(
                stopped.outcome(true, Some(0)).status,
                TurnEndStatus::Cancelled
            );
        }
    }

    /// The meter follows the main model's own calls: not the CLI's notices,
    /// a forked skill's agent, an advisor's double count or a gateway's
    /// empty usage. It measures against the point the CLI compacts at.
    #[test]
    fn the_context_meter_follows_the_main_model() {
        let t = Instant::now();
        let mut fold = TurnFold::compacting_at(Some(150_000));
        fold.push_line(BIG_CALL, t);
        for (from, to) in [
            (r#""claude-haiku-5-5""#, r#""<synthetic>""#),
            (
                r#""session_id":"s""#,
                r#""session_id":"s","parent_tool_use_id":"tu""#,
            ),
            ("170000", "0"),
        ] {
            let line = BIG_CALL.replace("\"input_tokens\":10", "\"input_tokens\":0");
            fold.push_line(&line.replace(from, to), t);
        }
        fold.push_line(
            r#"{"type":"stream_event","event":{"type":"message_delta","usage":{"input_tokens":20,"cache_read_input_tokens":340000,"output_tokens":9,"iterations":[{"type":"message","input_tokens":5,"cache_read_input_tokens":90000},{"type":"advisor_message","input_tokens":90000}]}},"session_id":"s","uuid":"u"}"#,
            t,
        );
        fold.push_line(RESULT, t);
        let seen = fold.telemetry("claude-cli").expect("telemetry");
        assert_eq!(seen.model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(
            (seen.context_used, seen.context_max),
            (Some(90_005), Some(150_000))
        );

        // Every part of the turn counts towards what it used.
        fold.push_line(RESULT, t);
        let usage = fold.outcome(false, Some(0)).usage.expect("usage");
        assert_eq!((usage.output_tokens, usage.input_tokens), (1_800, 20));
    }

    /// A Stop hook that makes Claude go on does not take its answer away.
    #[test]
    fn an_answer_before_a_stop_hook_is_kept() {
        let t = Instant::now();
        let mut fold = TurnFold::default();
        fold.push_line(BIG_CALL, t);
        fold.push_line(
            r#"{"type":"user","isSynthetic":true,"message":{"role":"user","content":"Stop hook feedback:\n[lint]: run it"},"parent_tool_use_id":null,"session_id":"s","uuid":"h"}"#,
            t,
        );
        fold.push_line(
            &RESULT.replace(r#""result":"""#, r#""result":"Lint is clean.""#),
            t,
        );
        assert_eq!(
            fold.outcome(false, Some(0)).final_text.as_deref(),
            Some("summary\n\nLint is clean.")
        );
    }
}
