//! Folding one Codex turn's app-server notifications into its outcome,
//! transcript entry and telemetry. Pure: the process side feeds them in.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use ironclaw_orchestrator::model::now_ms;
use ironclaw_orchestrator::runtime::{
    HistoryMessage, HistoryRole, TurnEndStatus, TurnOutcome, TurnUsage,
};
use ironclaw_orchestrator::telemetry::TurnTelemetry;
use serde_json::Value;

use super::failure::{self, Class};
use crate::journal;

/// Items that carry conversation, not tool work.
const HIDDEN_ITEMS: [&str; 6] = [
    "userMessage",
    "agentMessage",
    "reasoning",
    "plan",
    "hookPrompt",
    "contextCompaction",
];

#[derive(Debug, Default)]
pub(crate) struct TurnFold {
    pub(crate) turn_id: Option<String>,
    /// Agent messages by item id: (first-seen step, text).
    messages: BTreeMap<String, (usize, String)>,
    /// Tool calls: (step, label, when it started).
    tools: Vec<(usize, String, i64)>,
    /// When each item was first seen (unix ms): its row's time.
    seen: HashMap<String, i64>,
    /// Steps so far (messages and calls), to keep their order.
    steps: usize,
    tool_items: HashSet<String>,
    /// Sum of the turn's model calls, from the running thread total.
    usage: Option<TurnUsage>,
    /// Thread total when the turn began, to take the turn's share.
    base_total: Option<Value>,
    /// Last call: prompt tokens, cache read.
    last_prompt: Option<(u64, u64)>,
    context_window: Option<u64>,
    pub(crate) model: Option<String>,
    /// Latest `account/rateLimits/updated` snapshot.
    pub(crate) limit_reading: Option<Value>,
    completed: Option<Value>,
    /// Last `error` notification that will not be retried.
    error: Option<Value>,
    /// Codex says it tries again, since when, and the error it hit; over
    /// once the model says or does something.
    retrying: Option<(Instant, Value)>,
    /// Pictures Codex made, where it saved them.
    images: Vec<String>,
    /// A review turn's findings (`exitedReviewMode`); they are its answer.
    review: Option<String>,
    /// Agent messages Codex reported complete.
    finished: HashSet<String>,
    /// Agent messages already journaled ahead of a steer.
    journaled: HashSet<String>,
    /// Tool labels already journaled ahead of a steer.
    tools_journaled: usize,
}

fn n(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

impl TurnFold {
    fn owns(&self, params: &Value) -> bool {
        match (
            params.get("turnId").and_then(Value::as_str),
            self.turn_id.as_deref(),
        ) {
            (Some(id), Some(ours)) => id == ours,
            _ => true,
        }
    }

    /// One server notification. Returns `true` once the turn has completed.
    pub(crate) fn push(&mut self, method: &str, params: &Value) -> bool {
        if method.starts_with("item/") && self.owns(params) {
            self.retrying = None;
        }
        match method {
            "item/agentMessage/delta" if self.owns(params) => {
                let id = params
                    .get("itemId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let entry = self.message(id);
                entry.1.push_str(
                    params
                        .get("delta")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                );
            }
            "item/started" if self.owns(params) => {
                if let Some(id) = params["item"].get("id").and_then(Value::as_str) {
                    self.seen.entry(id.to_string()).or_insert_with(now_ms);
                }
            }
            "item/completed" if self.owns(params) => self.push_item(&params["item"]),
            "thread/tokenUsage/updated" if self.owns(params) => {
                let usage = &params["tokenUsage"];
                let total = &usage["total"];
                let last = &usage["last"];
                let base = self.base_total.get_or_insert_with(|| {
                    // First reading of the turn: its `last` is this turn's
                    // first call, so the base is total minus last.
                    serde_json::json!({
                        "inputTokens": n(total, "inputTokens").saturating_sub(n(last, "inputTokens")),
                        "cachedInputTokens": n(total, "cachedInputTokens").saturating_sub(n(last, "cachedInputTokens")),
                        "outputTokens": n(total, "outputTokens").saturating_sub(n(last, "outputTokens")),
                    })
                });
                let input = n(total, "inputTokens").saturating_sub(n(base, "inputTokens"));
                let cached =
                    n(total, "cachedInputTokens").saturating_sub(n(base, "cachedInputTokens"));
                let output = n(total, "outputTokens").saturating_sub(n(base, "outputTokens"));
                self.context_window = usage.get("modelContextWindow").and_then(Value::as_u64);
                self.usage = Some(TurnUsage {
                    input_tokens: input.saturating_sub(cached),
                    output_tokens: output,
                    cache_read_tokens: cached,
                    cache_creation_tokens: 0,
                    context_window: self.context_window,
                });
                self.last_prompt = Some((n(last, "inputTokens"), n(last, "cachedInputTokens")));
            }
            "account/rateLimits/updated" => {
                self.limit_reading = params.get("rateLimits").cloned();
            }
            "model/rerouted" => {
                if let Some(model) = params.get("toModel").and_then(Value::as_str) {
                    self.model = Some(model.to_string());
                }
            }
            "error" if self.owns(params) => {
                let error = params.get("error").cloned();
                if params.get("willRetry").and_then(Value::as_bool) != Some(true) {
                    self.error = error;
                } else {
                    let since = self.retrying.take().map_or_else(Instant::now, |(at, _)| at);
                    self.retrying = Some((since, error.unwrap_or_default())); // silent-ok: an error without a body still counts as a retry
                }
            }
            "turn/completed" => {
                let turn = &params["turn"];
                if self.turn_id.is_none()
                    || turn.get("id").and_then(Value::as_str) == self.turn_id.as_deref()
                {
                    self.completed = Some(turn.clone());
                    self.attach_images();
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    fn push_item(&mut self, item: &Value) {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            return;
        };
        let kind = item.get("type").and_then(Value::as_str).unwrap_or_default();
        if kind == "agentMessage" {
            let entry = self.message(id);
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                entry.1 = text.to_string();
            }
            self.finished.insert(id.to_string());
            return;
        }
        if self.push_review(kind, item) {
            return;
        }
        if HIDDEN_ITEMS.contains(&kind) || !self.tool_items.insert(id.to_string()) {
            return;
        }
        if kind == "imageGeneration"
            && let Some(path) = item.get("savedPath").and_then(Value::as_str)
        {
            self.images.push(path.to_string());
        }
        let label = match kind {
            "commandExecution" => "shell".to_string(),
            "fileChange" => "apply_patch".to_string(),
            "mcpToolCall" => item
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or("mcp")
                .to_string(),
            "webSearch" => "web_search".to_string(),
            "imageGeneration" => "image_generation".to_string(),
            other => other.to_string(),
        };
        let call = match item.get("command").and_then(Value::as_str) {
            Some(command) => {
                let command = super::command::without_shell(command);
                journal::tool_call(&label, &serde_json::json!({"command": command}))
            }
            None => journal::tool_call(&label, item),
        };
        let step = self.next_step();
        let at = self.seen_at(id);
        self.tools.push((step, call, at));
    }

    /// A picture the answer does not name is linked under it: Codex saves it
    /// in a folder of its own, where nobody would look (T3 Code #19066).
    fn attach_images(&mut self) {
        let missing: Vec<String> = std::mem::take(&mut self.images)
            .into_iter()
            .filter(|path| {
                let link = path.replace(' ', "%20");
                let named = |text: &str| text.contains(path.as_str()) || text.contains(&link);
                !self.messages.values().any(|(_, text)| named(text))
            })
            .map(|path| format!("[Generated image]({})", path.replace(' ', "%20")))
            .collect();
        if missing.is_empty() {
            return;
        }
        let links = missing.join("\n\n");
        let last = self.messages.values_mut().max_by_key(|(order, _)| *order);
        match last {
            Some((_, text)) if !text.trim().is_empty() => {
                text.push_str("\n\n");
                text.push_str(&links);
            }
            _ => self.message("generated-images").1 = links,
        }
    }

    fn next_step(&mut self) -> usize {
        self.steps += 1;
        self.steps
    }

    /// When item `id` was first seen: now, unless already known.
    fn seen_at(&mut self, id: &str) -> i64 {
        *self.seen.entry(id.to_string()).or_insert_with(now_ms)
    }

    /// Agent message `id`, first seen now unless already known.
    fn message(&mut self, id: &str) -> &mut (usize, String) {
        self.seen_at(id);
        let next = self.steps + 1;
        let entry = self
            .messages
            .entry(id.to_string())
            .or_insert((next, String::new()));
        if entry.0 == next {
            self.steps = next;
        }
        entry
    }

    /// Review mode markers: entering is scaffolding, exiting carries the
    /// findings. `true` when `kind` was one of them.
    fn push_review(&mut self, kind: &str, item: &Value) -> bool {
        match kind {
            "enteredReviewMode" => true,
            "exitedReviewMode" => {
                self.review = item
                    .get("review")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .map(str::to_string);
                true
            }
            _ => false,
        }
    }

    fn answer(&self) -> Option<String> {
        if let Some(review) = &self.review {
            return Some(review.clone());
        }
        self.messages
            .values()
            .filter(|(_, text)| !text.trim().is_empty())
            .max_by_key(|(order, _)| *order)
            .map(|(_, text)| text.trim().to_string())
    }

    /// The messages `keep` selects and the calls from `from_tool` on, in
    /// the order they happened.
    fn steps(&self, keep: impl Fn(&str) -> bool, from_tool: usize) -> Vec<HistoryMessage> {
        let mut steps: Vec<(usize, journal::Step)> = self
            .messages
            .iter()
            .filter(|(id, _)| keep(id))
            .map(|(id, (step, text))| {
                let at = self.seen.get(id).copied().unwrap_or_else(now_ms);
                (*step, journal::Step::Said(text.clone(), at))
            })
            .chain(
                self.tools[from_tool..]
                    .iter()
                    .map(|(step, call, at)| (*step, journal::Step::Ran(call.clone(), *at))),
            )
            .collect();
        steps.sort_by_key(|(step, _)| *step);
        journal::entries(steps.into_iter().map(|(_, step)| step))
    }

    /// What the agent said and ran before a steer, in order, so the steer's
    /// row lands after it (T3 Code places a steer inside the run, after the
    /// work it interrupts). Only finished agent messages: one still
    /// streaming goes on into the next entry. Empty when nothing new
    /// happened since the last cut.
    pub(crate) fn take_segment(&mut self) -> Vec<HistoryMessage> {
        let entries = self.steps(
            |id| self.finished.contains(id) && !self.journaled.contains(id),
            self.tools_journaled,
        );
        self.journaled.extend(self.finished.iter().cloned());
        self.tools_journaled = self.tools.len();
        entries
    }

    /// The turn's last transcript entries: everything after the last cut,
    /// every message and call in the order it happened (Claude's
    /// transcript shape), so reloaded history reads like the live turn.
    pub(crate) fn final_entries(&self) -> Vec<HistoryMessage> {
        if let Some(review) = &self.review {
            let tools = self.tools[self.tools_journaled..]
                .iter()
                .map(|(_, call, _)| call.clone())
                .collect();
            return vec![journal::message(
                HistoryRole::Assistant,
                review.clone(),
                tools,
            )];
        }
        self.steps(|id| !self.journaled.contains(id), self.tools_journaled)
    }

    pub(crate) fn telemetry(&self, provider: &str) -> Option<TurnTelemetry> {
        let (prompt, cached) = self.last_prompt?;
        let mut t = TurnTelemetry::from_prompt_tokens(prompt.saturating_sub(cached), cached, 0);
        t.context_max = self.context_window;
        t.provider = Some(provider.to_string());
        t.model = self.model.clone();
        Some(t)
    }

    /// The plan's windows that are used up and have not reset yet: when each
    /// does (unix ms; `None` when Codex does not say).
    fn full_windows(&self) -> Vec<Option<i64>> {
        let reading = self.limit_reading.as_ref();
        ["primary", "secondary"]
            .iter()
            .filter_map(|w| reading?.get(*w))
            .filter(|w| w.get("usedPercent").and_then(Value::as_f64).unwrap_or(0.) >= 100.)
            .map(|w| w.get("resetsAt").and_then(Value::as_i64).map(|s| s * 1000))
            .filter(|at| at.is_none_or(|at| at > now_ms()))
            .collect()
    }

    /// When the plan limit resets: once every full window has. `None` while
    /// one of them does not say when.
    fn resets_at(&self) -> Option<i64> {
        let full: Option<Vec<i64>> = self.full_windows().into_iter().collect();
        full?.into_iter().max()
    }

    /// Why the turn failed, if it did.
    fn failed_with(&self) -> Option<&Value> {
        let turn = self.completed.as_ref()?;
        if turn.get("status").and_then(Value::as_str) != Some("failed") {
            return None;
        }
        turn.get("error")
            .filter(|e| !e.is_null())
            .or(self.error.as_ref())
    }

    /// How the turn failed, if it did.
    pub(crate) fn failure(&self) -> Option<Class> {
        self.failed_with().map(failure::class)
    }

    /// The turn failed on a limit whose reset Codex has not told: a first
    /// request can be refused before any reading was sent.
    pub(crate) fn wants_limit_reading(&self) -> bool {
        matches!(self.failure(), Some(Class::UsageLimit | Class::RateLimited))
            && self.resets_at().is_none()
    }

    /// Codex has said for `budget` that it tries again, and the model never
    /// answered: the turn ends failed with the error it hit.
    pub(crate) fn give_up_retrying(&mut self, budget: Duration) -> bool {
        let Some((_, error)) = self
            .retrying
            .take_if(|(since, _)| since.elapsed() >= budget)
        else {
            return false;
        };
        self.completed = Some(serde_json::json!({"status": "failed", "error": error}));
        true
    }

    /// The failed turn is carried on as Codex's turn `turn_id`; what was
    /// said, run and spent so far stays.
    pub(crate) fn carry_on(&mut self, turn_id: String) {
        self.turn_id = Some(turn_id);
        self.completed = None;
        self.error = None;
        self.retrying = None;
    }

    pub(crate) fn outcome(&self, cancelled: bool) -> TurnOutcome {
        let usage = self.usage;
        let Some(turn) = &self.completed else {
            if cancelled {
                return TurnOutcome::ended(TurnEndStatus::Cancelled, None);
            }
            return TurnOutcome::ended(TurnEndStatus::Failed, Some(super::server::EXITED.into()));
        };
        match turn.get("status").and_then(Value::as_str) {
            Some("completed") => TurnOutcome {
                usage,
                ..TurnOutcome::completed(self.answer())
            },
            Some("interrupted") => TurnOutcome {
                usage,
                ..TurnOutcome::ended(TurnEndStatus::Cancelled, None)
            },
            _ => {
                let error = self.failed_with();
                let window_full = !self.full_windows().is_empty();
                let limited = match error.map(failure::class) {
                    Some(Class::UsageLimit) => true,
                    Some(Class::RateLimited) => window_full,
                    _ => false,
                };
                let message = failure::words(error, window_full);
                TurnOutcome {
                    usage,
                    usage_limit_resets_at: if limited { self.resets_at() } else { None },
                    ..TurnOutcome::ended(TurnEndStatus::Failed, Some(message))
                }
            }
        }
    }
}

/// `model/list` rows: visible models across one or more pages, the default first.
pub(crate) fn model_rows_pages(pages: &[Value]) -> (Vec<String>, Option<String>) {
    let mut models = Vec::new();
    let mut default = None;
    for list in pages {
        for m in list["data"].as_array().into_iter().flatten() {
            if m.get("hidden").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(id) = m
                .get("model")
                .or_else(|| m.get("id"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            if m.get("isDefault").and_then(Value::as_bool) == Some(true) {
                default = Some(id.to_string());
            }
            if !models.iter().any(|x| x == id) {
                models.push(id.to_string());
            }
        }
    }
    if let Some(d) = &default {
        models.retain(|m| m != d);
        models.insert(0, d.clone());
    }
    (models, default)
}

/// Each listed model's own reasoning efforts, as Codex names them.
pub(crate) fn model_efforts(pages: &[Value]) -> std::collections::BTreeMap<String, Vec<String>> {
    pages
        .iter()
        .flat_map(|list| list["data"].as_array().into_iter().flatten())
        .filter_map(|m| {
            let id = m.get("model").or_else(|| m.get("id"))?.as_str()?;
            let efforts: Vec<String> = m["supportedReasoningEfforts"]
                .as_array()?
                .iter()
                .filter_map(|e| e["reasoningEffort"].as_str().or_else(|| e.as_str()))
                .map(str::to_string)
                .collect();
            (!efforts.is_empty()).then(|| (id.to_string(), efforts))
        })
        .collect()
}

/// `model/list` rows: visible models, the default first.
#[cfg(test)]
pub(crate) fn model_rows(list: &Value) -> (Vec<String>, Option<String>) {
    model_rows_pages(std::slice::from_ref(list))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fold() -> TurnFold {
        TurnFold {
            turn_id: Some("t1".into()),
            ..TurnFold::default()
        }
    }

    #[test]
    fn answer_tools_and_usage_fold_from_notifications() {
        let mut f = fold();
        f.push(
            "item/agentMessage/delta",
            &json!({"turnId": "t1", "itemId": "m1", "delta": "Hel"}),
        );
        f.push(
            "item/agentMessage/delta",
            &json!({"turnId": "t1", "itemId": "m1", "delta": "lo"}),
        );
        f.push(
            "item/completed",
            &json!({"turnId": "t1", "item": {"type": "commandExecution", "id": "c1", "command": "ls"}}),
        );
        f.push(
            "item/completed",
            &json!({"turnId": "t0", "item": {"type": "fileChange", "id": "x"}}),
        );
        f.push(
            "thread/tokenUsage/updated",
            &json!({"turnId": "t1", "tokenUsage": {
                "total": {"inputTokens": 1500, "cachedInputTokens": 500, "outputTokens": 40},
                "last": {"inputTokens": 1000, "cachedInputTokens": 500, "outputTokens": 40},
                "modelContextWindow": 272000}}),
        );
        let done = f.push(
            "turn/completed",
            &json!({"threadId": "th", "turn": {"id": "t1", "status": "completed", "error": null}}),
        );
        assert!(done);
        let out = f.outcome(false);
        assert_eq!(out.status, TurnEndStatus::Completed);
        let usage = out.usage.unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.cache_read_tokens,
                usage.output_tokens
            ),
            (500, 500, 40)
        );
        let entries: Vec<(String, Vec<String>)> = f
            .final_entries()
            .into_iter()
            .map(|e| (e.text, e.tool_calls))
            .collect();
        assert_eq!(
            entries,
            [
                ("Hello".to_string(), vec![]),
                (String::new(), vec!["shell(ls)".to_string()])
            ]
        );
        assert_eq!(f.telemetry("codex").unwrap().context_max, Some(272000));
    }

    /// A steer cuts the reply: what came before it is one entry, the rest
    /// the next; the turn's answer is still its last message.
    #[test]
    fn a_steer_cuts_the_transcript_entry_but_not_the_answer() {
        let mut f = fold();
        f.push(
            "item/agentMessage/delta",
            &json!({"turnId": "t1", "itemId": "m1", "delta": "Looking"}),
        );
        f.push("item/completed", &json!({"turnId": "t1", "item": {"id": "m1", "type": "agentMessage", "text": "Looking at it"}}));
        f.push(
            "item/completed",
            &json!({"turnId": "t1", "item": {"id": "c1", "type": "commandExecution"}}),
        );
        // Still streaming when the steer lands: stays for the next entry.
        f.push(
            "item/agentMessage/delta",
            &json!({"turnId": "t1", "itemId": "m2", "delta": "Now"}),
        );
        let before: Vec<(String, Vec<String>)> = f
            .take_segment()
            .into_iter()
            .map(|e| (e.text, e.tool_calls))
            .collect();
        assert_eq!(
            before,
            [
                ("Looking at it".to_string(), vec![]),
                (String::new(), vec!["shell()".to_string()])
            ]
        );
        assert!(f.take_segment().is_empty(), "nothing new");
        f.push("item/completed", &json!({"turnId": "t1", "item": {"id": "m2", "type": "agentMessage", "text": "Now shorter"}}));
        let after: Vec<(String, usize)> = f
            .final_entries()
            .into_iter()
            .map(|e| (e.text, e.tool_calls.len()))
            .collect();
        assert_eq!(after, [("Now shorter".to_string(), 0)]);
        f.push(
            "turn/completed",
            &json!({"turn": {"id": "t1", "status": "completed"}}),
        );
        assert_eq!(f.outcome(false).final_text.as_deref(), Some("Now shorter"));
    }

    /// Sol 7: after the last steer's cut, every message keeps its place
    /// (not only the last one).
    #[test]
    fn every_message_after_the_last_steer_is_kept_in_order() {
        let mut f = fold();
        let done = |f: &mut TurnFold, id: &str, text: &str| {
            f.push(
                "item/completed",
                &json!({"turnId": "t1", "item": {"id": id, "type": "agentMessage", "text": text}}),
            );
        };
        done(&mut f, "m0", "Before");
        assert_eq!(f.take_segment().len(), 1);
        done(&mut f, "m1", "First after");
        done(&mut f, "m2", "Second after");
        let rest: Vec<String> = f.final_entries().into_iter().map(|e| e.text).collect();
        assert_eq!(rest, ["First after", "Second after"]);
    }

    /// Reload equals live: commentary between calls is kept, each call
    /// after the words that led to it, the answer last, with or without a
    /// steer; every row carries when it was written.
    #[test]
    fn commentary_and_calls_are_journaled_in_the_order_they_happened() {
        let say = |f: &mut TurnFold, id: &str, text: &str| {
            f.push(
                "item/completed",
                &json!({"turnId": "t1", "item": {"id": id, "type": "agentMessage", "text": text}}),
            );
        };
        let run = |f: &mut TurnFold, id: &str, command: &str| {
            f.push(
                "item/completed",
                &json!({"turnId": "t1", "item": {"id": id, "type": "commandExecution", "command": command}}),
            );
        };
        let rows = |entries: Vec<HistoryMessage>| -> Vec<(String, Vec<String>)> {
            entries
                .into_iter()
                .inspect(|e| assert!(e.at.is_some(), "{e:?}"))
                .map(|e| (e.text, e.tool_calls))
                .collect()
        };
        let row = |text: &str, calls: &[&str]| -> (String, Vec<String>) {
            (
                text.to_string(),
                calls.iter().map(|c| c.to_string()).collect(),
            )
        };

        // Each step keeps the time it happened, not the time the turn is
        // written down: reloaded, the calls stay between the words.
        let tick = || std::thread::sleep(std::time::Duration::from_millis(3));
        let mut plain = fold();
        say(&mut plain, "m1", "Checking the config first.");
        tick();
        run(&mut plain, "c1", "cat a.toml");
        tick();
        say(&mut plain, "m2", "Now the tests.");
        tick();
        run(&mut plain, "c2", "cargo test");
        run(&mut plain, "c3", "cargo test -p b");
        tick();
        say(&mut plain, "m3", "All green.");
        let at: Vec<i64> = plain.final_entries().iter().filter_map(|e| e.at).collect();
        assert!(at.windows(2).all(|w| w[0] < w[1]), "{at:?}");
        assert_eq!(
            rows(plain.final_entries()),
            [
                row("Checking the config first.", &[]),
                row("", &["shell(cat a.toml)"]),
                row("Now the tests.", &[]),
                row("", &["shell(cargo test)", "shell(cargo test -p b)"]),
                row("All green.", &[]),
            ]
        );

        // A steer: before it, m1 and its call; after it, m3, its call, then
        // the answer m4, never glued onto m3.
        let mut steered = fold();
        say(&mut steered, "m1", "Looking.");
        run(&mut steered, "c1", "ls");
        assert_eq!(
            rows(steered.take_segment()),
            [row("Looking.", &[]), row("", &["shell(ls)"])]
        );
        say(&mut steered, "m3", "Updating docs too.");
        run(&mut steered, "c3", "touch docs");
        say(&mut steered, "m4", "Done.");
        assert_eq!(
            rows(steered.final_entries()),
            [
                row("Updating docs too.", &[]),
                row("", &["shell(touch docs)"]),
                row("Done.", &[]),
            ]
        );
    }

    /// A call is timed from when it started: one a steer declined finishes
    /// after the steer, but its row stays before it.
    #[test]
    fn a_call_is_timed_from_its_start() {
        let mut f = fold();
        let item = json!({"turnId": "t1", "item": {"id": "c1", "type": "commandExecution", "command": "rm -rf build"}});
        f.push("item/started", &item);
        let started = now_ms();
        std::thread::sleep(std::time::Duration::from_millis(5));
        f.push("item/completed", &item);
        let at = f.final_entries()[0].at.expect("stamped");
        assert!(at <= started, "{at} > {started}");
    }

    /// Sol 6: two messages finished before a steer are both kept, in order.
    #[test]
    fn every_message_before_a_steer_is_kept_in_order() {
        let mut f = fold();
        for (id, text) in [("m1", "First"), ("m2", "Second")] {
            f.push(
                "item/completed",
                &json!({"turnId": "t1", "item": {"id": id, "type": "agentMessage", "text": text}}),
            );
        }
        let cut: Vec<String> = f.take_segment().into_iter().map(|e| e.text).collect();
        assert_eq!(cut, ["First", "Second"]);
    }

    #[test]
    fn a_review_turn_answers_with_its_findings() {
        let mut f = fold();
        f.push(
            "item/completed",
            &json!({"turnId": "t1", "item": {"type": "enteredReviewMode", "id": "e", "review": "current changes"}}),
        );
        f.push(
            "item/completed",
            &json!({"turnId": "t1", "item": {"type": "exitedReviewMode", "id": "x",
                "review": "Review comment:\n\n- [P1] Off by one — /w/a.rs:3-3\n  i <= n"}}),
        );
        f.push(
            "turn/completed",
            &json!({"turn": {"id": "t1", "status": "completed", "error": null}}),
        );
        let out = f.outcome(false);
        assert!(out.final_text.unwrap().contains("[P1] Off by one"));
        let entries = f.final_entries();
        assert_eq!(entries.len(), 1);
        assert!(
            entries[0].tool_calls.is_empty(),
            "review markers are not tools"
        );
    }

    #[test]
    fn usage_limit_arms_resume_at_the_full_window_reset() {
        let mut f = fold();
        f.push(
            "account/rateLimits/updated",
            &json!({"rateLimits": {
                "primary": {"usedPercent": 100.0, "resetsAt": 1_900_000_000_i64},
                "secondary": {"usedPercent": 40.0, "resetsAt": 1_900_500_000_i64}}}),
        );
        f.push(
            "turn/completed",
            &json!({"turn": {"id": "t1", "status": "failed", "error": {
                "message": "limit for /Users/x", "codexErrorInfo": "usageLimitExceeded"}}}),
        );
        let out = f.outcome(false);
        assert_eq!(out.status, TurnEndStatus::Failed);
        assert_eq!(out.usage_limit_resets_at, Some(1_900_000_000_000));
        assert!(!out.error.unwrap().contains("/Users"));
    }

    #[test]
    fn model_list_puts_the_default_first_and_skips_hidden() {
        let (models, default) = model_rows(&json!({"data": [
            {"id": "a", "model": "gpt-a", "isDefault": false, "hidden": false},
            {"id": "b", "model": "gpt-b", "isDefault": true, "hidden": false},
            {"id": "c", "model": "gpt-c", "isDefault": false, "hidden": true},
        ]}));
        assert_eq!(models, vec!["gpt-b", "gpt-a"]);
        assert_eq!(default.as_deref(), Some("gpt-b"));
    }

    #[test]
    fn each_model_keeps_the_efforts_codex_lists_for_it() {
        let efforts = model_efforts(&[json!({"data": [
            {"model": "a", "supportedReasoningEfforts": [{"reasoningEffort": "low"}, {"reasoningEffort": "ultra"}]},
            {"model": "b"},
        ]})]);
        assert_eq!(efforts.len(), 1);
        assert_eq!(efforts["a"], ["low", "ultra"]);
    }
}
