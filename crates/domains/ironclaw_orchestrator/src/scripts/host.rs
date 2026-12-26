//! Answers the calls of one run, as the thread it runs for: checks each
//! against the program's uses, then does it or asks the provider that can.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_host_api::ids::RunId;
use ironclaw_host_api::script::{ScriptCallError, ScriptCaller, ScriptHost, ScriptTool};
use serde_json::{Value, json};

use super::uses::{Uses, closed_tool};
use crate::engine::{CallContext, Engine};
use crate::error::OrchestratorError;
use crate::model::{Millis, now_ms};
use crate::schedules::ScheduleRecord;
use crate::tools::TOOLS;
use crate::worktree::{HostCommand, HostCommandEvent};

type Answer = std::result::Result<Value, ScriptCallError>;

const DEFAULT_SH_TIMEOUT_MS: u64 = 60_000;
const MAX_SH_TIMEOUT_MS: u64 = 600_000;
/// What a command prints is kept up to here, stdout and stderr each.
const MAX_SH_STREAM_BYTES: usize = 1024 * 1024;
const MAX_SH_COMMAND_BYTES: usize = 96 * 1024;
const DEFAULT_TOOLS_FOUND: usize = 10;
const MAX_TOOLS_FOUND: usize = 50;
const MIN_AGAIN_MS: i64 = 5_000;
const MAX_AGAIN_MS: i64 = 366 * 24 * 60 * 60 * 1000;
/// Turns one run may start: a loop that wakes on every line it reads is a
/// mistake, not a message.
const MAX_WAKES: u32 = 5;

/// What a run asked of its own automation.
#[derive(Debug, Clone, Default)]
pub(super) struct Asked {
    pub(super) again: Option<Millis>,
    pub(super) stopped: Option<String>,
    pub(super) wakes: u32,
}

pub(super) struct RunHost {
    engine: Arc<Engine>,
    ctx: CallContext,
    caller: ScriptCaller,
    uses: Uses,
    /// The automation this is a run of; `None` in code mode.
    automation: Option<ScheduleRecord>,
    asked: Mutex<Asked>,
}

/// `ctx` as providers see it.
pub(super) fn caller_of(ctx: &CallContext) -> ScriptCaller {
    ScriptCaller {
        tenant_id: ctx.scope.tenant_id.clone(),
        user_id: ctx.scope.user_id.clone(),
        agent_id: ctx.scope.agent_id.clone(),
        project_id: ctx.scope.project_id.clone(),
        thread_id: ctx.thread_id.clone(),
        // A CLI's turn has an id of its own shape: the run then gets one.
        run_id: ctx
            .run_id
            .as_deref()
            .and_then(|run| RunId::parse(run).ok()) // silent-ok: any fresh id names this run as well
            .unwrap_or_default(),
        unattended: ctx.unattended,
    }
}

fn call_error(error: OrchestratorError) -> ScriptCallError {
    if !error.is_correctable() {
        tracing::debug!(%error, "script call failed");
    }
    failed_answer(&error.to_tool_json())
}

/// A tool's `{ok: false, error, message}` as the failure of its call.
fn failed_answer(answer: &Value) -> ScriptCallError {
    let code = answer["error"].as_str().unwrap_or("tool_failed");
    let message = answer["message"].as_str().unwrap_or("The tool failed.");
    ScriptCallError::new(code, message)
}

fn text<'a>(args: &'a Value, field: &str) -> std::result::Result<&'a str, ScriptCallError> {
    args[field]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ScriptCallError::invalid(format!("{field} is required")))
}

/// Append `bytes` up to the limit; `true` when some were left out.
fn keep(kept: &mut Vec<u8>, bytes: &[u8]) -> bool {
    let room = MAX_SH_STREAM_BYTES.saturating_sub(kept.len());
    kept.extend_from_slice(&bytes[..bytes.len().min(room)]);
    bytes.len() > room
}

impl RunHost {
    /// A program an agent runs in its turn; `ctx.unattended` is settled.
    pub(super) fn for_turn(engine: Arc<Engine>, ctx: CallContext, uses: Uses) -> Self {
        Self {
            engine,
            caller: caller_of(&ctx),
            ctx,
            uses,
            automation: None,
            asked: Mutex::default(),
        }
    }

    /// A run of `automation`; `ctx` is its thread's.
    pub(super) fn for_automation(
        engine: Arc<Engine>,
        ctx: CallContext,
        automation: ScheduleRecord,
    ) -> Self {
        let uses = Uses::stored(&automation.uses);
        Self {
            automation: Some(automation),
            ..Self::for_turn(engine, ctx, uses)
        }
    }

    fn with_asked<R>(&self, f: impl FnOnce(&mut Asked) -> R) -> R {
        f(&mut self.asked.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(super) fn asked(&self) -> Asked {
        self.with_asked(|asked| asked.clone())
    }

    fn automation(&self, op: &str) -> std::result::Result<&ScheduleRecord, ScriptCallError> {
        self.automation.as_ref().ok_or_else(|| {
            ScriptCallError::new(
                "not_an_automation",
                format!("`{op}` works only in the script of an automation (t3_schedule)."),
            )
        })
    }

    async fn tool(&self, args: &Value) -> Answer {
        let name = text(args, "name")?.trim();
        if closed_tool(name) {
            return Err(ScriptCallError::new(
                "tool_not_for_scripts",
                format!("A script cannot call {name}."),
            ));
        }
        let input = match args.get("input") {
            None | Some(Value::Null) => json!({}),
            Some(input) => input.clone(),
        };
        if TOOLS.iter().any(|tool| tool.name == name) {
            // Its own uses were approved with this program; a program it
            // stores would bring uses nobody read.
            if name == "t3_schedule"
                && ["script", "uses"]
                    .iter()
                    .any(|field| input.get(field).is_some_and(|given| !given.is_null()))
            {
                return Err(ScriptCallError::new(
                    "tool_not_for_scripts",
                    "A script cannot give an automation a script.",
                ));
            }
            let answer = self.engine.call_tool(name, &self.ctx, &input).await;
            if answer["ok"] == Value::Bool(false) {
                return Err(failed_answer(&answer));
            }
            return Ok(answer);
        }
        for provider in self.engine.scripts.providers() {
            if let Some(answer) = provider.call_tool(&self.caller, name, input.clone()).await {
                return answer;
            }
        }
        Err(ScriptCallError::new(
            "unknown_tool",
            format!(
                "There is no tool {name:?} here. zlo.tools (or zlo_script action=tools) finds them."
            ),
        ))
    }

    async fn sh(&self, args: &Value) -> Answer {
        let command = text(args, "command")?;
        if command.len() > MAX_SH_COMMAND_BYTES {
            return Err(ScriptCallError::invalid("a command is at most 96 KiB"));
        }
        let timeout_ms = args["timeout_ms"]
            .as_u64()
            .unwrap_or(DEFAULT_SH_TIMEOUT_MS)
            .clamp(1, MAX_SH_TIMEOUT_MS);
        let runner = self.engine.consoles.runner().ok_or_else(|| {
            ScriptCallError::unavailable("This computer runs no shell commands for agents.")
        })?;
        let thread = self
            .engine
            .owned_thread(&self.ctx.thread_id, &self.ctx.scope)
            .await
            .map_err(call_error)?;
        let folder = self.engine.thread_cwd(&thread).await.map_err(call_error)?;
        let folder = match folder {
            Some(folder) => folder,
            None => self.shared_folder().await?,
        };
        let mut process = runner
            .spawn(HostCommand {
                line: format!(
                    "TERM=dumb NO_COLOR=1 CLICOLOR=0\nexport TERM NO_COLOR CLICOLOR\n{command}"
                ),
                workdir: folder,
                timeout: Duration::from_millis(timeout_ms),
            })
            .await
            .map_err(call_error)?;
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let mut truncated = false;
        let (code, timed_out) = loop {
            match process.next().await {
                Some(HostCommandEvent::Stdout(bytes)) => truncated |= keep(&mut stdout, &bytes),
                Some(HostCommandEvent::Stderr(bytes)) => truncated |= keep(&mut stderr, &bytes),
                Some(HostCommandEvent::Exited { code, timed_out }) => break (code, timed_out),
                None => break (None, false),
            }
        };
        Ok(json!({
            // -1: a signal ended it.
            "code": code.unwrap_or(-1),
            "stdout": String::from_utf8_lossy(&stdout),
            "stderr": String::from_utf8_lossy(&stderr),
            "timed_out": timed_out,
            "truncated": truncated,
        }))
    }

    async fn shared_folder(&self) -> std::result::Result<PathBuf, ScriptCallError> {
        for provider in self.engine.scripts.providers() {
            if let Some(folder) = provider.shared_folder(&self.caller).await {
                return Ok(folder);
            }
        }
        Err(ScriptCallError::unavailable(
            "This thread has no folder to run commands in.",
        ))
    }

    async fn kept(&self, op: &str, args: &Value) -> Answer {
        let owner = match &self.automation {
            Some(automation) => format!("schedule:{}", automation.id),
            None => format!("thread:{}", self.ctx.thread_id),
        };
        let store = &self.engine.store;
        let done = match op {
            "kv.all" => return store.script_state_all(&owner).await.map_err(call_error),
            "kv.get" => {
                let kept = store
                    .script_state(&owner, text(args, "key")?)
                    .await
                    .map_err(call_error)?;
                return Ok(kept.unwrap_or(Value::Null));
            }
            "kv.set" => {
                store
                    .set_script_state(&owner, text(args, "key")?, &args["value"])
                    .await
            }
            "kv.delete" => store.delete_script_state(&owner, text(args, "key")?).await,
            other => {
                return Err(ScriptCallError::unavailable(format!(
                    "`{other}` is not an operation scripts have"
                )));
            }
        };
        done.map(|()| json!({})).map_err(call_error)
    }

    async fn again(&self, automation: &ScheduleRecord, args: &Value) -> Answer {
        let in_ms = args["in_ms"]
            .as_i64()
            .filter(|ms| (MIN_AGAIN_MS..=MAX_AGAIN_MS).contains(ms))
            .ok_or_else(|| {
                ScriptCallError::invalid("the next run is 5 seconds to 366 days from now (in_ms)")
            })?;
        let at = now_ms() + in_ms;
        // Stored now, so a restart in the middle of this run keeps it.
        self.engine
            .script_again(&automation.id, at)
            .await
            .map_err(call_error)?;
        self.with_asked(|asked| {
            asked.again = Some(asked.again.map_or(at, |before| before.min(at)));
        });
        Ok(json!({"at": at}))
    }

    async fn stop(&self, automation: &ScheduleRecord, args: &Value) -> Answer {
        self.engine
            .script_stop(&automation.id)
            .await
            .map_err(call_error)?;
        let reason = args["reason"].as_str().unwrap_or_default().trim();
        self.with_asked(|asked| asked.stopped = Some(crate::model::clip(reason, 500)));
        Ok(json!({}))
    }

    async fn wake(&self, automation: &ScheduleRecord, args: &Value) -> Answer {
        let message = text(args, "message")?;
        // Counted before it is sent: the calls of a batch arrive together.
        let allowed = self.with_asked(|asked| {
            let allowed = asked.wakes < MAX_WAKES;
            asked.wakes += u32::from(allowed);
            allowed
        });
        if !allowed {
            return Err(ScriptCallError::new(
                "too_many_wakes",
                format!(
                    "One run wakes its agent at most {MAX_WAKES} times; put it in one message."
                ),
            ));
        }
        match self.engine.script_wake(automation, message).await {
            Ok(thread) => Ok(json!({"threadId": thread.as_str()})),
            Err(error) => {
                self.with_asked(|asked| asked.wakes = asked.wakes.saturating_sub(1));
                Err(call_error(error))
            }
        }
    }
}

#[async_trait]
impl ScriptHost for RunHost {
    async fn call(&self, op: &str, args: Value) -> Answer {
        // Said first: declaring it would not help outside an automation.
        if matches!(op, "again" | "stop" | "wake") {
            self.automation(op)?;
        }
        self.uses.allows(op, &args)?;
        match op {
            "tool" => self.tool(&args).await,
            "tools" => {
                let query = args["query"].as_str().unwrap_or_default();
                let limit = args["limit"].as_u64().and_then(|n| usize::try_from(n).ok()); // silent-ok: a limit no usize holds is no limit
                let found = self
                    .engine
                    .find_script_tools(&self.caller, query, limit)
                    .await;
                Ok(json!(found))
            }
            "sh" => self.sh(&args).await,
            "again" => self.again(self.automation(op)?, &args).await,
            "stop" => self.stop(self.automation(op)?, &args).await,
            "wake" => self.wake(self.automation(op)?, &args).await,
            op if op.starts_with("kv.") => self.kept(op, &args).await,
            op => {
                for provider in self.engine.scripts.providers() {
                    if provider.handles(op) {
                        return provider.call(&self.caller, op, args).await;
                    }
                }
                Err(ScriptCallError::unavailable(format!(
                    "`{op}` is not available here"
                )))
            }
        }
    }
}

/// How well a tool answers a search: a word in its name counts more than
/// one in its description. Zero: not at all.
fn score(tool: &ScriptTool, words: &[String]) -> usize {
    let name = tool.name.to_lowercase();
    let description = tool.description.to_lowercase();
    words
        .iter()
        .map(|word| 4 * usize::from(name.contains(word)) + usize::from(description.contains(word)))
        .sum()
}

impl Engine {
    /// The tools a script of `caller` can call, best match for `query`
    /// first; every tool when it is empty.
    pub(super) async fn find_script_tools(
        &self,
        caller: &ScriptCaller,
        query: &str,
        limit: Option<usize>,
    ) -> Vec<ScriptTool> {
        let mut found: Vec<ScriptTool> = TOOLS
            .iter()
            .filter(|tool| !closed_tool(tool.name))
            .map(|tool| ScriptTool {
                name: tool.name.to_string(),
                description: tool.description.to_string(),
                input_schema: (tool.schema)(),
            })
            .collect();
        for provider in self.scripts.providers() {
            match provider.tools(caller).await {
                Ok(tools) => found.extend(tools.into_iter().filter(|t| !closed_tool(&t.name))),
                Err(error) => {
                    // silent-ok: the other providers' tools are still an answer
                    tracing::debug!(provider = provider.id(), %error, "script tools not listed");
                }
            }
        }
        let words: Vec<String> = query
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase)
            .collect();
        if !words.is_empty() {
            let mut ranked: Vec<(usize, ScriptTool)> = found
                .into_iter()
                .map(|tool| (score(&tool, &words), tool))
                .filter(|(score, _)| *score > 0)
                .collect();
            // Stable: equal matches keep the providers' order.
            ranked.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
            found = ranked.into_iter().map(|(_, tool)| tool).collect();
        }
        found.truncate(
            limit
                .unwrap_or(DEFAULT_TOOLS_FOUND)
                .clamp(1, MAX_TOOLS_FOUND),
        );
        found
    }
}
