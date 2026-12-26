//! Scripts: short programs an agent (or the person) writes so that work needs
//! no model. One contract, two uses:
//!
//! - **Code mode**: the agent runs a program once, in the middle of its turn.
//!   The program calls many tools, keeps what they answered to itself and
//!   hands back only the answer (`zlo_script`).
//! - **Automations**: a schedule carries a script in place of a prompt. It
//!   runs on a clock, a webhook, an event or by hand, costs no tokens, and
//!   wakes an agent only when it says so (`t3_schedule`).
//!
//! The parts, each with one owner:
//!
//! - [`ScriptRunner`] compiles and runs a program (`ironclaw_script`, a lane).
//!   It knows nothing of ZLO: every effect a program has is a call it hands to
//!   its [`ScriptHost`].
//! - [`ScriptHost`] answers those calls for one run. The orchestrator owns it:
//!   it checks what the script may use and routes each call.
//! - [`ScriptOps`] adds operations the orchestrator cannot do itself (plugins,
//!   the inbox, HTTP), plugged in by the host.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::ids::{AgentId, ProjectId, RunId, TenantId, ThreadId, UserId};

/// The largest program, in bytes.
pub const MAX_SCRIPT_SOURCE_BYTES: usize = 64 * 1024;
/// The largest input a run is started with, as JSON text.
pub const MAX_SCRIPT_INPUT_BYTES: usize = 256 * 1024;
/// The largest answer a run hands back, as JSON text.
pub const MAX_SCRIPT_OUTPUT_BYTES: usize = 64 * 1024;
/// The most a run may log, over all its lines.
pub const MAX_SCRIPT_LOG_BYTES: usize = 64 * 1024;
/// The most calls one run may make (a batch counts each of its calls).
pub const MAX_SCRIPT_CALLS: u32 = 2_000;
/// The largest answer of one call a program is given, as JSON text.
pub const MAX_SCRIPT_REPLY_BYTES: usize = 4 * 1024 * 1024;
/// The longest a run may take, however long its caller would wait.
pub const MAX_SCRIPT_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Who a script acts as. Built by the host from the thread it belongs to,
/// never from anything the script says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptCaller {
    pub tenant_id: TenantId,
    pub user_id: UserId,
    pub agent_id: Option<AgentId>,
    pub project_id: Option<ProjectId>,
    /// The thread the script runs for: the agent's own in code mode, the
    /// schedule's in an automation.
    pub thread_id: ThreadId,
    /// The turn's run in code mode; an id of its own for an automation's run.
    pub run_id: RunId,
    /// Nobody started this run by hand.
    pub unattended: bool,
}

/// Why a call did not work, in words the program (and the agent that wrote
/// it) can act on. `code` is stable snake_case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ScriptCallError {
    pub code: String,
    pub message: String,
}

impl ScriptCallError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    /// The arguments of the call were wrong.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_request", message)
    }

    /// The script did not declare what it tried to use.
    pub fn not_declared(message: impl Into<String>) -> Self {
        Self::new("not_declared", message)
    }

    /// The operation does not exist here (not installed, switched off).
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new("unavailable", message)
    }
}

/// Answers the calls of one run. Calls of one batch arrive concurrently.
#[async_trait]
pub trait ScriptHost: Send + Sync {
    async fn call(&self, op: &str, args: Value) -> Result<Value, ScriptCallError>;
}

/// One thing the compiler said about a program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptDiagnostic {
    /// 1-based, counted in the source as it was given (never in the file the
    /// runner wraps around it). `None`: about the program as a whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    /// The compiler's code, such as `unbound_name`; empty when it has none.
    #[serde(default)]
    pub code: String,
    pub message: String,
    /// How to put it right, when the compiler says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// How much a program is worth optimizing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScriptBuild {
    /// Runs once: compile as fast as possible.
    Once,
    /// Kept and run again and again: worth a slower compile.
    Kept,
}

/// One run of a program.
#[derive(Debug, Clone)]
pub struct ScriptRequest {
    pub source: String,
    /// What the program reads with `zlo.input()`.
    pub input: Value,
    pub timeout: Duration,
    pub build: ScriptBuild,
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ScriptEnd {
    Completed,
    /// The program failed by itself: a call's failure it did not catch, a
    /// trap, a limit.
    Failed {
        code: String,
        message: String,
    },
    TimedOut,
}

/// What a run came to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptOutcome {
    #[serde(flatten)]
    pub end: ScriptEnd,
    /// The last value the program handed over with `zlo.out`; kept from a
    /// run that failed after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log: Vec<String>,
    /// Calls it made.
    pub calls: u32,
    /// Zero when the program was compiled before.
    pub compile_ms: u64,
    pub run_ms: u64,
}

/// Why a program did not run at all.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScriptError {
    /// This computer cannot run scripts (no Blood compiler, no Clang).
    #[error("scripts are not available here: {reason}")]
    Unavailable { reason: String },
    /// The request was refused before compiling (too large, empty).
    #[error("invalid script: {reason}")]
    Invalid { reason: String },
    #[error("the script does not compile")]
    DoesNotCompile { diagnostics: Vec<ScriptDiagnostic> },
    /// The runner itself failed. `reason` is safe to show.
    #[error("the script could not be run: {reason}")]
    Internal { reason: String },
}

/// Compiles and runs programs. Dropping the future of [`Self::run`] ends the
/// program and everything it started.
#[async_trait]
pub trait ScriptRunner: Send + Sync {
    /// Whether programs can run here, without compiling one.
    async fn ready(&self) -> Result<(), ScriptError>;

    /// Compile without running. The build is kept, so a run of the same
    /// source with the same `build` starts at once.
    async fn check(&self, source: &str, build: ScriptBuild) -> Result<(), ScriptError>;

    async fn run(
        &self,
        request: ScriptRequest,
        host: Arc<dyn ScriptHost>,
    ) -> Result<ScriptOutcome, ScriptError>;

    /// The reference an agent reads before it writes a script: `None` is the
    /// overview of everything, a topic one of its parts. `Err` names the
    /// topics there are.
    fn guide(&self, topic: Option<&str>) -> Result<&'static str, String>;
}

/// A tool a script can call by name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// Operations the host plugs into the orchestrator. The orchestrator has
/// checked the script's declared uses before it asks a provider, and asks
/// providers in the order they were added.
#[async_trait]
pub trait ScriptOps: Send + Sync {
    /// A stable name; adding one with the same id replaces the earlier one
    /// (a runtime may build its product surface more than once).
    fn id(&self) -> &'static str;

    /// Whether [`Self::call`] answers `op`.
    fn handles(&self, _op: &str) -> bool {
        false
    }

    async fn call(
        &self,
        _caller: &ScriptCaller,
        op: &str,
        _args: Value,
    ) -> Result<Value, ScriptCallError> {
        Err(ScriptCallError::unavailable(format!(
            "`{op}` is not available here"
        )))
    }

    /// Where the commands of `caller` run when its thread has no folder of its
    /// own: the one its agent's shell works in.
    async fn shared_folder(&self, _caller: &ScriptCaller) -> Option<PathBuf> {
        None
    }

    /// The tools this provider can run for `caller`, for `zlo.tools`.
    async fn tools(&self, _caller: &ScriptCaller) -> Result<Vec<ScriptTool>, ScriptCallError> {
        Ok(Vec::new())
    }

    /// Run a tool by name; `None` when it is not one of this provider's.
    async fn call_tool(
        &self,
        _caller: &ScriptCaller,
        _name: &str,
        _input: Value,
    ) -> Option<Result<Value, ScriptCallError>> {
        None
    }
}
