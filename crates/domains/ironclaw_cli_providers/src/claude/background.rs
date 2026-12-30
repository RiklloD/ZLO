//! Commands the CLI runs beside its reply: a `run_in_background` call, a
//! Monitor, or a command moved aside so a steer is read (`steer.rs`).
//!
//! The process ends with the turn and takes them along, so the turn stays
//! open while one runs, and then until Claude has answered its end: the CLI
//! starts that turn itself (checked against 2.1.358: `task_notification`,
//! then a `result` whose `origin` is the notification's run). Both waits
//! are bounded: a server never ends.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;
use tokio::time::Instant;

/// How long background work may stay quiet (no frame, no new output) before
/// the turn ends without it. A quiet server costs this much once.
pub(super) const QUIET: Duration = Duration::from_secs(10 * 60);
/// How long an answered turn waits for background work at all.
pub(super) const TOTAL: Duration = Duration::from_secs(60 * 60);

/// The two bounds of a wait on background work.
#[derive(Debug, Clone, Copy)]
pub(super) struct Bounds {
    pub(super) quiet: Duration,
    pub(super) total: Duration,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            quiet: QUIET,
            total: TOTAL,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Background {
    /// Tasks running in the background now.
    running: HashSet<String>,
    /// The CLI's own housekeeping, never waited for.
    ambient: HashSet<String>,
    /// Commands a call still waits on, by task: the call's id.
    foreground: HashMap<String, String>,
    /// Ended tasks Claude has not answered yet, each with its run id.
    unanswered: HashMap<String, Option<String>>,
    /// Claude answers one: a turn nobody's message started.
    waking: bool,
    /// Where each task writes its output.
    outputs: HashMap<String, PathBuf>,
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

impl Background {
    /// Fold one output frame in; `answered`: the turn already has a result.
    pub(super) fn observe(&mut self, frame: &Value, answered: bool) {
        let root = frame.get("parent_tool_use_id").is_none_or(Value::is_null);
        match frame.get("type").and_then(Value::as_str) {
            Some("system") => self.observe_task(frame),
            Some("user") if root => self.observe_results(frame),
            // A call it asks about is work on the answer as well.
            Some("assistant" | "control_request") if root => self.note_wake(answered),
            Some("stream_event") if root && frame["event"]["type"] == "message_start" => {
                self.note_wake(answered);
            }
            Some("result") => {
                self.waking = false;
                let origin = &frame["origin"];
                if origin["kind"] == "task-notification" {
                    let run = text(origin, "runId");
                    self.unanswered.retain(|_, ended| *ended != run);
                }
            }
            _ => {}
        }
    }

    fn note_wake(&mut self, answered: bool) {
        self.waking |= answered && (self.runs() || !self.unanswered.is_empty());
    }

    fn observe_task(&mut self, frame: &Value) {
        let Some(id) = text(frame, "task_id") else {
            if frame["subtype"] == "background_tasks_changed" {
                let listed = frame["tasks"].as_array().into_iter().flatten();
                self.running = listed
                    .filter_map(|task| text(task, "task_id"))
                    .filter(|id| !self.ambient.contains(id))
                    .collect();
                let running = &self.running;
                self.foreground.retain(|id, _| !running.contains(id));
            }
            return;
        };
        match frame["subtype"].as_str() {
            Some("task_started") => {
                if frame["ambient"] == true {
                    self.running.remove(&id);
                    self.ambient.insert(id);
                } else if frame["is_backgrounded"] == false
                    && frame["task_type"] == "local_bash"
                    && let Some(call) = text(frame, "tool_use_id")
                {
                    self.foreground.insert(id, call);
                }
            }
            Some("task_notification") => {
                self.foreground.remove(&id);
                // A stopped task, or one a subagent is told about, starts no
                // turn here.
                if self.running.remove(&id)
                    && frame["status"] != "stopped"
                    && frame["owned_by_subagent"] != true
                {
                    self.unanswered.insert(id, text(frame, "run_id"));
                }
            }
            _ => {}
        }
    }

    /// Tool results go to Claude together with every notice that came
    /// before them, so those start no turn of their own.
    fn observe_results(&mut self, frame: &Value) {
        let blocks = frame["message"]["content"].as_array();
        if !blocks.is_some_and(|b| b.iter().any(|b| b["type"] == "tool_result")) {
            return;
        }
        self.unanswered.clear();
        let result = &frame["tool_use_result"];
        if let (Some(id), Some(path)) = (
            text(result, "backgroundTaskId"),
            text(result, "backgroundOutputPath"),
        ) {
            self.outputs.insert(id, PathBuf::from(path));
        }
    }

    /// Something still runs in the background.
    pub(super) fn runs(&self) -> bool {
        !self.running.is_empty()
    }

    /// Claude answers an ended task, or is about to.
    pub(super) fn wakes(&self) -> bool {
        self.waking || !self.unanswered.is_empty()
    }

    /// Stop expecting an answer that never came.
    pub(super) fn forget_wakes(&mut self) {
        self.waking = false;
        self.unanswered.clear();
    }

    /// Stop waiting for what still runs.
    pub(super) fn give_up(&mut self) {
        self.running.clear();
        self.forget_wakes();
    }

    /// The calls whose command could move to the background now.
    pub(super) fn movable(&self) -> Vec<String> {
        self.foreground.values().cloned().collect()
    }

    pub(super) fn is_movable(&self, call: &str) -> bool {
        self.foreground.values().any(|known| known == call)
    }

    /// The output files of what still runs.
    pub(super) fn outputs(&self) -> Vec<PathBuf> {
        let known = |id| self.outputs.get(id).cloned();
        self.running.iter().filter_map(known).collect()
    }
}

/// When one of `outputs` was last written to, if that is less than `quiet`
/// ago: a build that prints is at work although the CLI says nothing.
pub(super) async fn last_written(outputs: Vec<PathBuf>, quiet: Duration) -> Option<Instant> {
    let mut newest: Option<Duration> = None;
    for path in outputs {
        let written = match tokio::fs::metadata(&path).await.and_then(|m| m.modified()) {
            Ok(written) => written,
            Err(error) => {
                tracing::debug!(error = %error.kind(), "claude cli: background output unreadable");
                continue;
            }
        };
        let age = written.elapsed().unwrap_or_default(); // silent-ok: a write in the future is a write just now
        newest = Some(newest.map_or(age, |known| known.min(age)));
    }
    let age = newest.filter(|age| *age < quiet)?;
    Instant::now().checked_sub(age)
}
