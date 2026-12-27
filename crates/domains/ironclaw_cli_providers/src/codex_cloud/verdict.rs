//! What one `codex exec --cloud --json` run proved. The stream, the exit
//! code and the CLI's own error line decide two things apart: how the turn
//! ended for the person, and whether the Cloud side is known to be over.
//!
//! Shapes and exits from codex-cli 0.180.0 (`codex-rs/exec`): the thread is
//! named before its turn is submitted; a finished or failed turn has its
//! terminal event; an interrupted one has none and exits 1; everything the
//! CLI gives up on exits 1 with a line starting `Error:`.

use ironclaw_orchestrator::runtime::{TurnEndStatus, TurnOutcome, TurnUsage};
use nix::sys::signal::Signal;
use serde_json::Value;

use crate::journal::{self, Step};

/// How the CLI process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Exit {
    Code(i32),
    Signal(i32),
    /// ZLO killed it, or could not learn how it ended.
    Forced,
}

/// What is known about the turn on Cloud once the CLI is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Remote {
    /// The prompt was never submitted.
    NotSent,
    /// The turn is over.
    Over,
    /// It may be running, finished or never submitted.
    Unknown,
}

/// The stream's reading so far.
#[derive(Debug, Default)]
pub(super) struct Reading {
    pub(super) cloud_thread: Option<String>,
    turn_started: bool,
    completed: bool,
    failed: Option<String>,
    usage: Option<TurnUsage>,
    answer: Option<String>,
    /// The stream cannot be trusted (or ZLO could not keep up its record).
    pub(super) broken: bool,
    pub(super) steps: Vec<Step>,
}

/// A stream event the live view shows.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Shown {
    Thread(String),
    Text(String),
    Thinking(String),
    ToolStarted {
        id: String,
        tool: String,
        subject: Option<String>,
    },
    ToolEnded {
        id: String,
        tool: String,
        subject: Option<String>,
        failed: bool,
    },
}

impl Reading {
    pub(super) fn push(&mut self, event: &Value, at: i64) -> Option<Shown> {
        let Some(kind) = event["type"].as_str() else {
            self.broken = true;
            return None;
        };
        match kind {
            "thread.started" => {
                let id = event["thread_id"]
                    .as_str()
                    .and_then(|id| uuid::Uuid::parse_str(id).ok()) // silent-ok: a bad id breaks the reading below
                    .map(|id| id.to_string());
                match (id, &self.cloud_thread) {
                    (Some(id), None) => {
                        self.cloud_thread = Some(id.clone());
                        return Some(Shown::Thread(id));
                    }
                    _ => self.broken = true,
                }
            }
            "turn.started" => self.turn_started = true,
            "turn.completed" => {
                self.completed = true;
                self.usage = usage(&event["usage"]);
            }
            "turn.failed" => {
                self.failed = Some(text(&event["error"], "message").unwrap_or_default());
            }
            "item.started" | "item.completed" => {
                return self.item(&event["item"], kind == "item.completed", at);
            }
            _ => {}
        }
        None
    }

    fn item(&mut self, item: &Value, ended: bool, at: i64) -> Option<Shown> {
        let kind = item["type"].as_str()?;
        if matches!(kind, "agent_message" | "reasoning") {
            let words = text(item, "text").filter(|t| ended && !t.trim().is_empty())?;
            if kind == "reasoning" {
                return Some(Shown::Thinking(words));
            }
            // A message on the way is not the answer.
            if item["phase"].as_str() != Some("commentary") {
                self.answer = Some(words.clone());
            }
            self.steps.push(Step::Said(words.clone(), at));
            return Some(Shown::Text(words));
        }
        let (tool, subject) = match kind {
            "command_execution" => ("shell".to_string(), text(item, "command")),
            "file_change" => {
                let paths: Vec<&str> = item["changes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["path"].as_str())
                    .collect();
                ("apply_patch".to_string(), Some(paths.join(", ")))
            }
            "mcp_tool_call" => (
                format!(
                    "mcp__{}__{}",
                    item["server"].as_str().unwrap_or("mcp"),
                    item["tool"].as_str().unwrap_or("tool")
                ),
                None,
            ),
            "web_search" => ("web_search".to_string(), text(item, "query")),
            _ => return None,
        };
        let id = text(item, "id")?;
        let subject = subject.filter(|s| !s.is_empty());
        if !ended {
            return Some(Shown::ToolStarted { id, tool, subject });
        }
        let hint = subject.as_deref().map(journal::tool_hint);
        let call = format!("{tool}({})", hint.unwrap_or_default());
        self.steps.push(Step::Ran(call, at));
        let failed = matches!(item["status"].as_str(), Some("failed" | "declined"))
            || item["exit_code"].as_i64().is_some_and(|code| code != 0);
        Some(Shown::ToolEnded {
            id,
            tool,
            subject,
            failed,
        })
    }

    /// The verdict once the CLI is gone. `stopped`: the person's Stop was
    /// sent to it. `stderr`: its last words, read for known phrases only and
    /// never shown.
    pub(super) fn verdict(&self, exit: Exit, stopped: bool, stderr: &str) -> (TurnOutcome, Remote) {
        let gave_up = stderr.lines().any(|l| l.starts_with("Error:"));
        if !self.broken && self.failed.is_some() {
            let why = self.failed.as_deref().unwrap_or_default();
            let message = if journal::mentions_usage_limit(why) {
                "usage_limit: the ChatGPT plan's Codex usage limit is reached. ZLO does not switch to paid API use.".to_string()
            } else {
                format!("Codex Cloud reported that the turn failed.{}", self.look())
            };
            return (self.ended(TurnEndStatus::Failed, message), Remote::Over);
        }
        if !self.broken && self.completed {
            return (self.finished(exit), Remote::Over);
        }
        if self.cloud_thread.is_none() && !self.broken {
            // The thread is named before anything is submitted, so a CLI
            // that ended by itself without naming one sent nothing. SIGINT
            // kills it only before it listens for it, which is earlier.
            let unsent = match exit {
                Exit::Code(code) => code != 0,
                Exit::Signal(signal) => stopped && signal == Signal::SIGINT as i32,
                Exit::Forced => false,
            };
            if unsent {
                let outcome = if stopped {
                    TurnOutcome::ended(TurnEndStatus::Cancelled, None)
                } else {
                    self.ended(TurnEndStatus::Failed, not_sent(stderr).to_string())
                };
                return (outcome, Remote::NotSent);
            }
        }
        // An interrupted Cloud turn: no terminal event, exit 1, no error.
        if stopped
            && !self.broken
            && self.cloud_thread.is_some()
            && exit == Exit::Code(1)
            && !gave_up
        {
            return (
                TurnOutcome::ended(TurnEndStatus::Cancelled, None),
                Remote::Over,
            );
        }
        let status = if stopped {
            TurnEndStatus::Interrupted
        } else {
            TurnEndStatus::Failed
        };
        let what = if stopped {
            "Codex Cloud did not confirm the Stop."
        } else if stderr.contains("is waiting for approval or user input") {
            "Codex Cloud waits for an approval or an answer, which ZLO cannot give."
        } else {
            "ZLO lost sight of this Codex Cloud run before its end."
        };
        let message = format!("{what} {}", unsettled(self.cloud_thread.as_deref()));
        (self.ended(status, message), Remote::Unknown)
    }

    fn finished(&self, exit: Exit) -> TurnOutcome {
        let Some(answer) = &self.answer else {
            let message = format!("Codex Cloud ended the turn with no answer.{}", self.look());
            return self.ended(TurnEndStatus::Failed, message);
        };
        if exit != Exit::Code(0) {
            let message = format!(
                "Codex Cloud ended the turn, but its result was not verified.{}",
                self.look()
            );
            return self.ended(TurnEndStatus::Failed, message);
        }
        TurnOutcome {
            usage: self.usage,
            ..TurnOutcome::completed(Some(answer.clone()))
        }
    }

    fn ended(&self, status: TurnEndStatus, message: String) -> TurnOutcome {
        TurnOutcome {
            usage: self.usage,
            ..TurnOutcome::ended(status, Some(message))
        }
    }

    fn look(&self) -> String {
        self.cloud_thread
            .as_deref()
            .map(|id| format!(" Open Cloud thread {id} in Codex to see it."))
            .unwrap_or_default()
    }
}

/// What to say about a run whose end nobody saw.
pub(super) fn unsettled(cloud_thread: Option<&str>) -> String {
    match cloud_thread {
        Some(id) => format!(
            "Cloud thread {id} may still be running or may have finished. ZLO does not send this work again by itself: \
             open that thread in Codex first. A message you write here then continues it."
        ),
        None => "It is not known whether the prompt reached Cloud. ZLO sends nothing more from this thread: \
                 look in Codex Cloud, then start a new thread if the work is still needed."
            .to_string(),
    }
}

/// Why a CLI that sent nothing gave up, in ZLO's own words.
fn not_sent(stderr: &str) -> &'static str {
    if stderr.contains("Sign in with ChatGPT") || stderr.contains("sign-in") {
        "Nothing was sent: Codex Cloud needs a ChatGPT sign-in (run `codex login`)."
    } else if stderr.contains("not supported by the cloud conversation preview") {
        "Nothing was sent: this ChatGPT account has no access to Codex Cloud."
    } else if stderr.contains("already has an active turn") {
        "Nothing was sent: the Cloud thread is still working on its earlier turn."
    } else if stderr.contains("unexpected argument") || stderr.contains("unrecognized") {
        "Nothing was sent: this Codex CLI is too old for Codex Cloud (0.180 or newer is needed)."
    } else {
        "Nothing was sent: the Codex CLI could not open the Cloud thread."
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value[key].as_str().map(str::to_string)
}

/// Codex counts cached input inside the input; ZLO counts it apart.
fn usage(value: &Value) -> Option<TurnUsage> {
    let n = |key: &str| value[key].as_u64().unwrap_or(0);
    let input = value["input_tokens"].as_u64()?;
    Some(TurnUsage {
        input_tokens: input.saturating_sub(n("cached_input_tokens")),
        output_tokens: n("output_tokens"),
        cache_read_tokens: n("cached_input_tokens"),
        cache_creation_tokens: 0,
        context_window: None,
    })
}
