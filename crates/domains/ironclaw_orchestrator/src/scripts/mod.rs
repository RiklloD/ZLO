//! Scripts: programs in Blood that do work without a model
//! (`ironclaw_host_api::script` is the contract).
//!
//! - **Code mode** (`tool`): the `zlo_script` tool. An agent runs one program
//!   in the middle of its turn and gets back only what it hands over.
//! - **Automations** (`automation`): a schedule carries a script in place of
//!   a prompt and runs it on its clock, webhook or event, off the tick.
//!
//! The engine compiles and runs nothing itself: the host plugs in a
//! [`ScriptRunner`]. Every effect a program has is a call `host::RunHost`
//! answers, within the program's uses (`uses`); what the engine cannot do
//! itself (plugins, the inbox, HTTP) is a [`ScriptOps`] provider's. `runs`
//! keeps what came of each run and what programs remember.

mod automation;
mod host;
mod reader;
mod runs;
mod tool;
mod uses;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};

use ironclaw_host_api::script::{
    MAX_SCRIPT_SOURCE_BYTES, ScriptBuild, ScriptDiagnostic, ScriptError, ScriptOps, ScriptRunner,
};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::task::AbortHandle;

pub(crate) use automation::Fire;
pub(crate) use runs::SCRIPTS_SCHEMA;
pub(crate) use uses::Uses;

use crate::engine::{CallContext, Engine, Result};
use crate::error::OrchestratorError;
use crate::model::{ScheduleId, ThreadRecord};

/// Automation scripts working at once; more wait their turn.
const RUNNING_MAX: usize = 8;
/// Diagnostics one answer carries.
const MAX_DIAGNOSTICS: usize = 20;
/// The largest stored input of an automation, as JSON text: the run's whole
/// input (`MAX_SCRIPT_INPUT_BYTES`) also holds a webhook's request.
const MAX_ARGS_BYTES: usize = 128 * 1024;
const LANGUAGE_HINT: &str = "Fix the program at the lines named and send it whole. zlo_script \
     action=guide topic=language has Blood's syntax, topic=api the functions of `zlo`.";

/// The run in flight of one automation: which start it is, and how to end it.
struct InFlight {
    start: u64,
    abort: Option<AbortHandle>,
}

#[derive(Default)]
struct Running {
    starts: u64,
    by_schedule: HashMap<ScheduleId, InFlight>,
}

fn lock(running: &Mutex<Running>) -> MutexGuard<'_, Running> {
    // A counter and a map of handles: a panic cannot tear them.
    running.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The engine's part of scripts.
pub(crate) struct Scripts {
    runner: OnceLock<Arc<dyn ScriptRunner>>,
    ops: RwLock<Vec<Arc<dyn ScriptOps>>>,
    running: Arc<Mutex<Running>>,
    slots: Arc<Semaphore>,
}

impl Default for Scripts {
    fn default() -> Self {
        Self {
            runner: OnceLock::new(),
            ops: RwLock::new(Vec::new()),
            running: Arc::default(),
            slots: Arc::new(Semaphore::new(RUNNING_MAX)),
        }
    }
}

/// One automation's right to run now; dropping it lets the next run start.
struct Claim {
    running: Arc<Mutex<Running>>,
    schedule: ScheduleId,
    start: u64,
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut running = lock(&self.running);
        if running
            .by_schedule
            .get(&self.schedule)
            .is_some_and(|run| run.start == self.start)
        {
            running.by_schedule.remove(&self.schedule);
        }
    }
}

impl Scripts {
    /// `None` while the automation's last run still works.
    fn claim(&self, schedule: &ScheduleId) -> Option<Claim> {
        let mut running = lock(&self.running);
        if running.by_schedule.contains_key(schedule) {
            return None;
        }
        running.starts += 1;
        let start = running.starts;
        running
            .by_schedule
            .insert(schedule.clone(), InFlight { start, abort: None });
        Some(Claim {
            running: Arc::clone(&self.running),
            schedule: schedule.clone(),
            start,
        })
    }

    /// Remember how to end the run of start `start`, if it still works.
    fn attach(&self, schedule: &ScheduleId, start: u64, abort: AbortHandle) {
        if let Some(run) = lock(&self.running)
            .by_schedule
            .get_mut(schedule)
            .filter(|run| run.start == start)
        {
            run.abort = Some(abort);
        }
    }

    /// End every automation's run (backend shutdown). Its row stays
    /// `running` and is marked cut at the next boot.
    pub(crate) fn stop_all(&self) {
        let handles: Vec<AbortHandle> = lock(&self.running)
            .by_schedule
            .values_mut()
            .filter_map(|run| run.abort.take())
            .collect();
        for handle in handles {
            handle.abort();
        }
    }

    fn providers(&self) -> Vec<Arc<dyn ScriptOps>> {
        self.ops
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// No automation's run is in flight.
#[cfg(test)]
pub(crate) fn idle(scripts: &Scripts) -> bool {
    lock(&scripts.running).by_schedule.is_empty()
}

/// A program checked and ready to be stored.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Program {
    pub(crate) source: String,
    pub(crate) uses: Vec<String>,
}

/// `source`, refused when it is empty or too large.
pub(crate) fn check_source(source: &str) -> Result<()> {
    if source.trim().is_empty() {
        return Err(OrchestratorError::invalid("the script is empty"));
    }
    if source.len() > MAX_SCRIPT_SOURCE_BYTES {
        return Err(OrchestratorError::invalid("a script is at most 64 KiB"));
    }
    Ok(())
}

/// An automation's stored input, refused when it is too large.
pub(crate) fn check_args(args: &Value) -> Result<()> {
    if args.to_string().len() > MAX_ARGS_BYTES {
        return Err(OrchestratorError::invalid(
            "a script's input is at most 128 KiB; let it read larger data itself",
        ));
    }
    Ok(())
}

/// The answer to a program that does not compile.
fn does_not_compile(diagnostics: &[ScriptDiagnostic]) -> Value {
    let shown = &diagnostics[..diagnostics.len().min(MAX_DIAGNOSTICS)]; // safety: a slice of structs, bounded by its length
    json!({
        "ok": false,
        "error": "does_not_compile",
        "message": "The script does not compile.",
        "diagnostics": shown,
        "hint": LANGUAGE_HINT,
    })
}

/// Why nothing ran, as an answer. A program that does not compile is one
/// with its diagnostics; the rest are errors.
fn refused(error: ScriptError) -> Result<Value> {
    match error {
        ScriptError::DoesNotCompile { diagnostics } => Ok(does_not_compile(&diagnostics)),
        ScriptError::Unavailable { reason } => {
            Err(OrchestratorError::request("scripts_unavailable", reason))
        }
        ScriptError::Invalid { reason } => Err(OrchestratorError::invalid(reason)),
        ScriptError::Internal { reason } => {
            Err(OrchestratorError::request("script_not_run", reason))
        }
    }
}

/// Scripts run commands and reach connectors, which an agent held to ZLO's
/// own tools (Nova) must not get by writing one.
pub(crate) fn refuse_closed_thread(thread: &ThreadRecord) -> Result<()> {
    if thread.host_tools_only() {
        return Err(OrchestratorError::request(
            "scripts_not_here",
            "This thread's agent may only use ZLO's own tools, so it runs no scripts. Use a \
             thread of another profile.",
        ));
    }
    Ok(())
}

impl Engine {
    /// Plug in what compiles and runs programs (first call wins). Without
    /// it, scripts answer that they are not available.
    pub fn set_script_runner(&self, runner: Arc<dyn ScriptRunner>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "first call wins by contract; a later wiring is ignored"
        )]
        let _ = self.scripts.runner.set(runner);
    }

    /// Add operations or tools programs can call. One with the same id takes
    /// the earlier one's place.
    pub fn add_script_ops(&self, ops: Arc<dyn ScriptOps>) {
        let mut all = self
            .scripts
            .ops
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        match all.iter_mut().find(|known| known.id() == ops.id()) {
            Some(known) => *known = ops,
            None => all.push(ops),
        }
    }

    fn script_runner(&self) -> Result<Arc<dyn ScriptRunner>> {
        self.scripts.runner.get().cloned().ok_or_else(|| {
            OrchestratorError::request(
                "scripts_unavailable",
                "Scripts are not available in this backend.",
            )
        })
    }

    /// Compile a program and say what it would use, without running it:
    /// `{"ok": true, "uses": […]}`, or `ok: false` with `diagnostics`.
    pub async fn script_check(
        &self,
        ctx: &CallContext,
        source: &str,
        uses: Option<Vec<String>>,
    ) -> Result<Value> {
        if let Some(thread) = self.store.thread(&ctx.thread_id).await? {
            refuse_closed_thread(&thread)?;
        }
        check_source(source)?;
        let uses = Uses::of(source, uses.as_deref())?.list();
        let mut answer = match self.script_runner()?.check(source, ScriptBuild::Once).await {
            Ok(()) => json!({"ok": true}),
            Err(error) => refused(error)?,
        };
        answer["uses"] = json!(uses);
        Ok(answer)
    }

    /// Check and compile an automation's program before it is stored. The
    /// inner `Err` is the answer to one that does not compile.
    pub(crate) async fn checked_program(
        &self,
        source: &str,
        given: Option<&[String]>,
    ) -> Result<std::result::Result<Program, Value>> {
        check_source(source)?;
        let uses = Uses::of(source, given)?.list();
        match self.script_runner()?.check(source, ScriptBuild::Kept).await {
            Ok(()) => Ok(Ok(Program {
                source: source.to_string(),
                uses,
            })),
            Err(error) => Ok(Err(refused(error)?)),
        }
    }
}
