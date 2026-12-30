//! Engine core tests over a real libSQL file and a scripted runtime.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use serde_json::json;

use crate::engine::{CallContext, Engine};
use crate::model::*;
use crate::restart::CONTINUE_PROMPT;
use crate::runtime::*;
use crate::store::Store;

#[derive(Default)]
pub(crate) struct FakeRuntime {
    pub(crate) garden: Option<crate::placement::GardenPolicy>,
    /// The local CLI `garden` is paired with; `local` when not said.
    pub(crate) pair: Option<&'static str>,
    pub(crate) garden_model: crate::placement::CloudModel,
    /// On a subscription, and not the one the cloud was allowed for.
    pub(crate) other_account: bool,
    pub(crate) started: Mutex<Vec<(ThreadId, String)>>,
    pub(crate) cancelled: Mutex<Vec<ThreadId>>,
    pub(crate) history: Mutex<HashMap<ThreadId, Vec<HistoryMessage>>>,
    pub(crate) created: Mutex<u32>,
    /// A second runtime (a CLI driver stand-in) advertising one provider of
    /// this name; `None` is the default runtime `fake`.
    pub(crate) name: Option<&'static str>,
    pub(crate) history_reads: Mutex<u32>,
    /// The run id the next admission returns, when a test pins it.
    pub(crate) next_run: Mutex<Option<String>>,
    /// Outcomes the next steers return, in order; `Steered` once empty.
    pub(crate) steer_script: Mutex<std::collections::VecDeque<SteerOutcome>>,
    /// Every steer handed over: thread, engine id, text.
    pub(crate) steers: Mutex<Vec<(ThreadId, SteerId, String)>>,
    /// Reports steer read state (`reports_steer_reads`).
    pub(crate) reads: bool,
    /// Steers without cancelling tool calls (`steer_interrupts_tools`).
    pub(crate) gentle: bool,
    /// When set, each steer waits for a permit (a test releases it).
    pub(crate) steer_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// When set, each turn start waits for a permit.
    pub(crate) start_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// Told when a gated call is in flight.
    pub(crate) entered: Arc<tokio::sync::Notify>,
    /// The runtime's session lock, held through every steer.
    pub(crate) session: Arc<tokio::sync::Mutex<()>>,
    /// Each started turn's recalled memory (`TurnInput::memory`).
    pub(crate) memories: Mutex<Vec<Option<RecalledMemory>>>,
    /// Each started turn's effort and briefing.
    pub(crate) given: Mutex<Vec<(Option<String>, Option<String>)>>,
    /// Runs turns in a worktree (`supports_work_dir`).
    pub(crate) work_dir: bool,
    /// The folder its agents work in by default (`default_work_dir`).
    pub(crate) home: Option<std::path::PathBuf>,
    /// Threads this runtime no longer knows: starting a turn on one fails.
    pub(crate) unknown: Mutex<Vec<ThreadId>>,
    /// Turn starts refused because the thread was unknown.
    pub(crate) refused: Mutex<u32>,
    /// Threads born on another runtime that this one has never seen: their
    /// history and turns fail until [`TurnRuntime::adopt_thread`] (as
    /// IronClaw's loop has no conversation under a CLI thread's id).
    pub(crate) strangers: Mutex<Vec<ThreadId>>,
    /// Every thread [`TurnRuntime::adopt_thread`] was called for.
    pub(crate) adopted: Mutex<Vec<ThreadId>>,
    /// Its provider is not signed in on this computer.
    pub(crate) signed_out: bool,
    /// Can hold an agent to ZLO's own tools (`runs_host_tools_only`).
    pub(crate) closes: bool,
    /// The vendor whose models it runs on, when its name is no vendor's.
    pub(crate) brand: Mutex<Option<&'static str>>,
}

impl FakeRuntime {
    pub(crate) fn steered_on(&self, thread: &ThreadId) -> Vec<String> {
        self.steers
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _, _)| t == thread)
            .map(|(_, _, text)| text.clone())
            .collect()
    }

    pub(crate) fn script_steers(&self, outcomes: &[SteerOutcome]) {
        self.steer_script
            .lock()
            .unwrap()
            .extend(outcomes.iter().copied());
    }

    pub(crate) fn starts_on(&self, thread: &ThreadId) -> Vec<String> {
        self.started
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| t == thread)
            .map(|(_, text)| text.clone())
            .collect()
    }
}

pub(crate) fn msg(role: HistoryRole, text: &str) -> HistoryMessage {
    HistoryMessage {
        role,
        text: text.into(),
        tool_calls: vec![],
        run_id: None,
        hidden: false,
        at: None,
        steer_id: None,
    }
}

#[async_trait]
impl TurnRuntime for FakeRuntime {
    fn garden_policy(&self) -> Option<Arc<crate::placement::GardenPolicy>> {
        self.garden.clone().map(Arc::new)
    }
    async fn garden_subscription(&self) -> Result<bool, RuntimeError> {
        Ok(!self.other_account)
    }
    fn garden_local_provider(&self) -> Option<&str> {
        self.garden.as_ref().map(|_| self.pair.unwrap_or("local"))
    }
    fn garden_model(&self) -> crate::placement::CloudModel {
        self.garden_model.clone()
    }

    fn id(&self) -> RuntimeId {
        RuntimeId::new(self.name.unwrap_or("fake")).unwrap()
    }
    fn supports_work_dir(&self) -> bool {
        self.work_dir
    }
    fn runs_host_tools_only(&self) -> bool {
        self.closes
    }
    fn default_work_dir(&self) -> Option<std::path::PathBuf> {
        self.home.clone()
    }
    async fn catalog(&self, _scope: &ThreadScope) -> Result<Vec<CatalogProvider>, RuntimeError> {
        Ok(self
            .name
            .map(|name| CatalogProvider {
                provider: name.into(),
                name: name.into(),
                authenticated: !self.signed_out,
                current: false,
                models: vec!["m1".into(), "m2".into()],
                efforts: vec!["low".into(), "medium".into(), "high".into()],
                model_efforts: [("m2".to_string(), vec!["low".to_string()])].into(),
                brand: self.brand.lock().unwrap().map(str::to_string),
                launch: None,
            })
            .into_iter()
            .collect())
    }
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            steer_in_turn: true,
            ..Default::default()
        }
    }
    async fn create_thread(&self, _r: CreateThread) -> Result<CreatedThread, RuntimeError> {
        let mut n = self.created.lock().unwrap();
        *n += 1;
        Ok(CreatedThread {
            thread_id: ThreadId::new(format!("{}child-{n}", self.name.unwrap_or(""))).unwrap(),
            native_session_id: self.name.map(|_| format!("session-{n}")),
            provider: None,
            model: None,
        })
    }
    async fn start_turn(
        &self,
        t: &ThreadRecord,
        input: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        if let Some(gate) = &self.start_gate {
            self.entered.notify_one();
            gate.acquire().await.unwrap().forget();
        }
        if self.unknown.lock().unwrap().contains(&t.thread_id)
            || self.strangers.lock().unwrap().contains(&t.thread_id)
        {
            *self.refused.lock().unwrap() += 1;
            return Err(RuntimeError::ThreadNotFound);
        }
        self.started
            .lock()
            .unwrap()
            .push((t.thread_id.clone(), input.text.clone()));
        self.memories.lock().unwrap().push(input.memory.clone());
        self.given
            .lock()
            .unwrap()
            .push((input.effort.clone(), input.briefing.clone()));
        let mut history = self.history.lock().unwrap();
        history
            .entry(t.thread_id.clone())
            .or_default()
            .push(msg(HistoryRole::User, &input.text));
        let pinned = self.next_run.lock().unwrap().take();
        Ok(TurnAdmission::Started {
            run_id: Some(pinned.unwrap_or_else(|| format!("run-{}", now_ms()))),
        })
    }
    async fn steer(
        &self,
        _t: &ThreadRecord,
        _text: &str,
        _h: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        Ok(SteerOutcome::Steered)
    }
    async fn steer_message(
        &self,
        t: &ThreadRecord,
        request: &SteerRequest,
    ) -> Result<SteerOutcome, RuntimeError> {
        let _session = self.session.lock().await;
        if let Some(gate) = &self.steer_gate {
            self.entered.notify_one();
            gate.acquire().await.unwrap().forget();
        }
        let outcome = self
            .steer_script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(SteerOutcome::Steered);
        self.steers.lock().unwrap().push((
            t.thread_id.clone(),
            request.id.clone(),
            request.text.clone(),
        ));
        Ok(outcome)
    }
    fn reports_steer_reads(&self) -> bool {
        self.reads
    }
    fn steer_interrupts_tools(&self) -> bool {
        !self.gentle
    }
    async fn adopt_thread(&self, t: &ThreadRecord) -> Result<(), RuntimeError> {
        self.strangers.lock().unwrap().retain(|s| s != &t.thread_id);
        self.adopted.lock().unwrap().push(t.thread_id.clone());
        Ok(())
    }
    async fn cancel(&self, t: &ThreadRecord, _reason: &str) -> Result<(), RuntimeError> {
        self.cancelled.lock().unwrap().push(t.thread_id.clone());
        Ok(())
    }
    fn compaction(&self) -> RuntimeCompaction {
        RuntimeCompaction {
            manual_prompt: self.name.map(|_| "/compact"),
            automatic: false,
        }
    }
    fn injected_context(
        &self,
        _thread: &ThreadId,
        _profile: Option<&TurnProfile>,
        _goal: Option<&str>,
    ) -> crate::context_report::ContextSample {
        let mut sample = crate::context_report::ContextSample::default();
        if self.name.is_some() {
            sample.add(
                ironclaw_product_contracts::orchestration::ContextCategory::Instructions,
                300,
            );
            sample.add_tool("mcp-ironclaw.t3_delegate", 2_000);
        }
        sample
    }
    async fn history(
        &self,
        t: &ThreadRecord,
        _limit: usize,
    ) -> Result<Vec<HistoryMessage>, RuntimeError> {
        *self.history_reads.lock().unwrap() += 1;
        if self.strangers.lock().unwrap().contains(&t.thread_id) {
            return Err(RuntimeError::ThreadNotFound);
        }
        Ok(self
            .history
            .lock()
            .unwrap()
            .get(&t.thread_id)
            .cloned()
            .unwrap_or_default())
    }
}

pub(crate) struct Harness {
    _dir: tempfile::TempDir,
    pub(crate) db: Arc<libsql::Database>,
    pub(crate) engine: Arc<Engine>,
    pub(crate) rt: Arc<FakeRuntime>,
}

impl Harness {
    /// Its folder by the real path, as a cloud record names a repository.
    fn root(&self) -> std::path::PathBuf {
        self._dir.path().canonicalize().unwrap()
    }
}

pub(crate) fn scope() -> ThreadScope {
    ThreadScope {
        tenant_id: TenantId::new("t1").unwrap(),
        user_id: UserId::new("u1").unwrap(),
        agent_id: None,
        project_id: None,
    }
}

pub(crate) fn tid(raw: &str) -> ThreadId {
    ThreadId::new(raw).unwrap()
}

pub(crate) fn ctx(thread: &str) -> CallContext {
    CallContext {
        thread_id: tid(thread),
        scope: scope(),
        provider: None,
        model: None,
        run_id: None,
        unattended: false,
    }
}

pub(crate) async fn open_engine(db: &Arc<libsql::Database>) -> Arc<Engine> {
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(Arc::clone(db)).unwrap());
    Engine::open(Store::new(runtime), RuntimeId::new("fake").unwrap())
        .await
        .unwrap()
}

pub(crate) async fn harness() -> Harness {
    harness_with(FakeRuntime::default()).await
}

/// [`harness`] over a runtime a test configured.
pub(crate) async fn harness_with(rt: FakeRuntime) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let engine = open_engine(&db).await;
    let rt = Arc::new(rt);
    engine.register_runtime(rt.clone());
    Harness {
        _dir: dir,
        db,
        engine,
        rt,
    }
}

pub(crate) async fn finish(engine: &Engine, thread: &ThreadId, outcome: TurnOutcome) {
    let t = engine.store().thread(thread).await.unwrap().unwrap();
    engine
        .turn_finished(thread, t.active_run_id.clone(), outcome, now_ms())
        .await;
}

async fn task_status(engine: &Engine, id: &str) -> TaskStatus {
    engine
        .store()
        .task(&TaskId::new(id).unwrap())
        .await
        .unwrap()
        .unwrap()
        .status
}

mod delegation_and_queue;
mod games;
mod garden_lanes;
pub(crate) mod nova_elsewhere;
mod nova_model;
mod nova_turns;
mod profile_reach;
mod providers_and_worktrees;
mod recovery_and_profiles;
mod schedule_desktop;
mod schedule_reads;
mod schedules_and_goals;
mod scripts;
mod standin_routes;
mod subagent_anchor;
mod thread_moved;
mod titles_due;
mod unattended_hands_off;

pub(crate) use delegation_and_queue::{delegate_from, delivery_of};
use schedules_and_goals::FakePlanner;
