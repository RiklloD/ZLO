//! Keeping this machine's coding-agent CLIs current: what is installed,
//! how new it is, and updating it (after t3code's provider maintenance:
//! `providerMaintenanceRunner.ts`, `maintenanceResolver.ts`).
//!
//! An update:
//! 1. waits its turn behind any other update of the same installation (one
//!    Homebrew, one npm prefix, one native installer at a time);
//! 2. looks the newest release up again and re-reads the installed version
//!    (already current: done, nothing runs);
//! 3. holds the CLI's runtimes, so no new turn starts on it (new messages
//!    wait in their queues), and waits for the turns running on it to end;
//! 4. runs the updater, never stopped halfway (an installer killed mid-way
//!    can leave the CLI half replaced), its last line shown as progress;
//! 5. verifies the version it left, lets turns start again and looks for
//!    runtimes the update made available.
//!
//! Until the updater starts, the update can be called off.

mod install;
mod latest;
mod probe;
// The agent here is a shell script, which Windows starts as no program.
#[cfg(all(test, unix))]
mod tests;

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use chrono::Utc;
use futures::FutureExt;
use ironclaw_host_os::process::GroupCommand as _;
use ironclaw_network::NetworkHttpEgress;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::engine::cli_maintenance::CliMaintenance;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::RuntimeId;
use ironclaw_product_contracts::cli_updates::{
    CLI_UPDATE_OUTPUT_MAX_BYTES, CliAgentId, CliAgentStatus, CliUpdatePhase, CliUpdateRun,
    CliUpdatesView, CliVersionState,
};
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

use install::{Installation, LatestSource};
use probe::Version;

type Result<T> = std::result::Result<T, OrchestratorError>;

/// A coding-agent CLI this machine keeps current.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CliAgent {
    ClaudeCode,
    Codex,
    Antigravity,
}

impl CliAgent {
    pub const ALL: [CliAgent; 3] = [Self::ClaudeCode, Self::Codex, Self::Antigravity];

    /// The name people know it by.
    pub fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }

    /// The wire id (`claude_code`, `codex`, `antigravity`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude_code",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    pub fn id(self) -> CliAgentId {
        CliAgentId::new(self.as_str()).expect("a literal CLI id is valid") // safety: the three literals in `as_str` are lowercase ASCII; pinned by `every_cli_has_a_valid_wire_id_and_unknown_ids_are_refused`
    }

    pub fn from_id(id: &CliAgentId) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.as_str() == id.as_str())
    }
}

/// How long a looked-up newest release is trusted.
const LATEST_TTL: Duration = Duration::from_secs(60 * 60);
/// How long an installed version read is trusted (the binary unchanged).
const VERSION_TTL: Duration = Duration::from_secs(60);
/// Longest progress line shown.
const PROGRESS_CHARS: usize = 200;

/// Releases ZLO is known not to work with, by CLI: an update to one is
/// offered to nobody until a newer release is out. Empty while every
/// release since the drivers' checked versions works.
const BLOCKED_RELEASES: &[(CliAgent, Version, &str)] = &[];

/// The runtimes each CLI's program serves.
fn runtimes(agent: CliAgent) -> Vec<RuntimeId> {
    let ids: &[&str] = match agent {
        CliAgent::ClaudeCode => &["claude-cli", "claude-cli-2"],
        CliAgent::Codex => &["codex"],
        CliAgent::Antigravity => &["antigravity"],
    };
    ids.iter()
        .filter_map(|id| RuntimeId::new(*id).ok())
        .collect()
}

/// Finds a CLI's program on this machine.
pub type Locate = Arc<dyn Fn(CliAgent) -> Option<PathBuf> + Send + Sync>;
/// Finds a package manager's program (`npm`, `pnpm`, `bun`).
pub type FindTool = Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

/// How often things are looked at while an update waits.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Between two counts of the turns still running.
    pub drain_poll: Duration,
    /// Least time between two progress lines.
    pub progress_every: Duration,
    /// Longest an updater may run before its process group is stopped.
    pub updater_limit: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            drain_poll: Duration::from_secs(2),
            progress_every: Duration::from_secs(1),
            updater_limit: Duration::from_secs(30 * 60),
        }
    }
}

/// The [`CliMaintenance`] of this machine.
#[derive(Clone)]
pub struct CliUpdates {
    inner: Arc<Inner>,
}

/// A cached `--version` read: the binary's mtime, when it was read, what
/// it said.
type VersionRead = (Option<SystemTime>, Instant, Option<Version>);

struct Inner {
    home: PathBuf,
    egress: Arc<dyn NetworkHttpEgress>,
    locate: Locate,
    tools: FindTool,
    timing: Timing,
    latest: Mutex<HashMap<LatestSource, (Option<Version>, Instant)>>,
    checked_at: Mutex<Option<chrono::DateTime<Utc>>>,
    versions: Mutex<HashMap<PathBuf, VersionRead>>,
    runs: Mutex<HashMap<CliAgent, Run>>,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    refreshing: AtomicBool,
}

/// One update, as kept here.
struct Run {
    view: CliUpdateRun,
    /// Set to call it off; seen only before the updater starts.
    cancel: watch::Sender<bool>,
    updater_started: bool,
}

/// One CLI as found now.
struct Found {
    path: PathBuf,
    installation: Installation,
    version: Option<Version>,
}

impl CliUpdates {
    /// The production service: policy-checked egress, the CLIs where the
    /// runtimes find them.
    pub fn for_host(home: &Path) -> Self {
        let egress = Arc::new(ironclaw_network::PolicyNetworkHttpEgress::new(
            ironclaw_network::ReqwestNetworkTransport::default(),
        ));
        let finder_home = home.to_path_buf();
        let locate: Locate = Arc::new(move |agent| match agent {
            CliAgent::ClaudeCode => crate::claude::find_binary(&finder_home),
            CliAgent::Codex => crate::codex::find_binary(&finder_home),
            CliAgent::Antigravity => crate::rpc::find_on_path(&finder_home, "agy"),
        });
        let tool_home = home.to_path_buf();
        let tools: FindTool = Arc::new(move |name| crate::rpc::find_on_path(&tool_home, name));
        Self::new(home.to_path_buf(), egress, locate, tools, Timing::default())
    }

    pub fn new(
        home: PathBuf,
        egress: Arc<dyn NetworkHttpEgress>,
        locate: Locate,
        tools: FindTool,
        timing: Timing,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                home,
                egress,
                locate,
                tools,
                timing,
                latest: Mutex::new(HashMap::new()),
                checked_at: Mutex::new(None),
                versions: Mutex::new(HashMap::new()),
                runs: Mutex::new(HashMap::new()),
                locks: Mutex::new(HashMap::new()),
                refreshing: AtomicBool::new(false),
            }),
        }
    }
}

impl Inner {
    /// `agent` as installed now; `fresh` re-reads its version.
    async fn find(&self, agent: CliAgent, fresh: bool) -> Option<Found> {
        let path = (self.locate)(agent)?;
        let real = ironclaw_host_os::file::real_path(&path).unwrap_or_else(|_| path.clone()); // silent-ok: a path that cannot be resolved is classified as found
        let tools = |name: &str| (self.tools)(name);
        let installation = install::classify(agent, &path, &real, &self.home, &tools);
        let version = self.version(agent, &path, &real, fresh).await;
        Some(Found {
            path,
            installation,
            version,
        })
    }

    async fn version(
        &self,
        agent: CliAgent,
        path: &Path,
        real: &Path,
        fresh: bool,
    ) -> Option<Version> {
        let modified = std::fs::metadata(real).and_then(|m| m.modified()).ok();
        if !fresh
            && let Ok(cache) = self.versions.lock()
            && let Some((at_modified, read_at, version)) = cache.get(path)
            && *at_modified == modified
            && read_at.elapsed() < VERSION_TTL
        {
            return *version;
        }
        let version = probe::installed_version(agent, path).await;
        if let Ok(mut cache) = self.versions.lock() {
            cache.insert(path.to_path_buf(), (modified, Instant::now(), version));
        }
        version
    }

    /// The newest release `source` names: cached, or looked up when `fresh`.
    async fn latest(&self, source: &LatestSource, fresh: bool) -> Option<Version> {
        if !fresh && let Some(known) = self.cached_latest(source) {
            return known;
        }
        let looked_up = latest::lookup(self.egress.as_ref(), source).await;
        if let Ok(mut cache) = self.latest.lock() {
            // A failed lookup keeps the last answer: a blip must not turn
            // an offered update into "unknown".
            let keep = looked_up.or_else(|| cache.get(source).and_then(|(v, _)| *v));
            cache.insert(source.clone(), (keep, Instant::now()));
            return keep;
        }
        looked_up
    }

    /// The cached answer, `None` when there is none.
    fn cached_latest(&self, source: &LatestSource) -> Option<Option<Version>> {
        self.latest
            .lock()
            .ok()
            .and_then(|cache| cache.get(source).map(|(v, _)| *v))
    }

    fn latest_stale(&self, source: &LatestSource) -> bool {
        self.latest
            .lock()
            .map(|cache| {
                cache
                    .get(source)
                    .is_none_or(|(_, at)| at.elapsed() >= LATEST_TTL)
            })
            .unwrap_or(false) // silent-ok: a poisoned cache is never refreshed in the background; check still works
    }

    /// Look every CLI's newest release up again.
    async fn refresh(&self, fresh_versions: bool) {
        let mut found = Vec::new();
        for agent in CliAgent::ALL {
            if let Some(f) = self.find(agent, fresh_versions).await {
                found.push(f.installation.latest);
            }
        }
        futures::future::join_all(found.iter().map(|source| self.latest(source, true))).await;
        if let Ok(mut at) = self.checked_at.lock() {
            *at = Some(Utc::now());
        }
    }

    fn run_view(&self, agent: CliAgent) -> Option<CliUpdateRun> {
        self.runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&agent)
            .map(|run| run.view.clone())
    }

    fn set_run(&self, agent: CliAgent, change: impl FnOnce(&mut CliUpdateRun)) {
        let mut runs = self
            .runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(run) = runs.get_mut(&agent) {
            change(&mut run.view);
        }
    }

    /// A step before the updater starts: the run can still be called off.
    fn waiting(&self, agent: CliAgent, message: impl Into<String>) {
        let message = message.into();
        self.set_run(agent, |run| {
            run.phase = CliUpdatePhase::Queued;
            run.message = message;
        });
    }

    /// A step of the updater or the check after it: it runs to its end.
    fn step(&self, agent: CliAgent, message: impl Into<String>) {
        let message = message.into();
        self.set_run(agent, |run| {
            run.phase = CliUpdatePhase::Running;
            run.message = message;
        });
    }

    fn finish(
        &self,
        agent: CliAgent,
        phase: CliUpdatePhase,
        message: impl Into<String>,
        to: Option<Version>,
        output: Option<String>,
    ) {
        let message = message.into();
        self.set_run(agent, |run| {
            run.phase = phase;
            run.message = message;
            run.finished_at = Some(Utc::now());
            run.to_version = to.map(|v| v.to_string());
            run.output = output;
        });
    }

    fn lock_for(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        // A poisoned map is still the map: the lock must stay shared.
        self.locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    async fn view(self: &Arc<Self>, engine: &Arc<Engine>) -> Result<CliUpdatesView> {
        let mut agents = Vec::new();
        let mut stale = false;
        for agent in CliAgent::ALL {
            let found = self.find(agent, false).await;
            let running_threads = engine.running_threads_on(&runtimes(agent)).await?;
            let update = self.run_view(agent);
            let Some(found) = found else {
                agents.push(CliAgentStatus {
                    agent: agent.id(),
                    label: agent.label().into(),
                    installed: false,
                    version: None,
                    latest: None,
                    state: CliVersionState::Unknown,
                    install: None,
                    update_command: None,
                    can_update: false,
                    manual_reason: None,
                    blocked_reason: None,
                    running_threads,
                    update,
                });
                continue;
            };
            let source = &found.installation.latest;
            stale |= self.latest_stale(source) && *source != LatestSource::Unknown;
            let latest = self.cached_latest(source).flatten();
            agents.push(status_of(agent, &found, latest, running_threads, update));
        }
        // Never waits on the network: a stale answer is refreshed behind it.
        if stale && !self.refreshing.swap(true, Ordering::SeqCst) {
            let me = Arc::clone(self);
            tokio::spawn(async move {
                // Even a panic lets the next view refresh again.
                if std::panic::AssertUnwindSafe(me.refresh(false))
                    .catch_unwind()
                    .await
                    .is_err()
                {
                    tracing::debug!("cli updates: release refresh panicked");
                }
                me.refreshing.store(false, Ordering::SeqCst);
            });
        }
        let checked_at = self.checked_at.lock().ok().and_then(|at| *at);
        Ok(CliUpdatesView { agents, checked_at })
    }
}

/// What the view says about one found CLI.
fn status_of(
    agent: CliAgent,
    found: &Found,
    latest: Option<Version>,
    running_threads: u32,
    update: Option<CliUpdateRun>,
) -> CliAgentStatus {
    let state = match (found.version, latest) {
        (Some(version), Some(latest)) if version >= latest => CliVersionState::Current,
        (Some(_), Some(_)) => CliVersionState::Behind,
        _ => CliVersionState::Unknown,
    };
    let installation = &found.installation;
    CliAgentStatus {
        agent: agent.id(),
        label: agent.label().into(),
        installed: true,
        version: found.version.map(|v| v.to_string()),
        latest: latest.map(|v| v.to_string()),
        state,
        install: Some(installation.install),
        update_command: installation.updater.as_ref().map(|u| u.command.clone()),
        can_update: installation.updater.is_some(),
        manual_reason: installation.manual_reason.clone(),
        blocked_reason: latest.and_then(|latest| blocked(agent, latest)),
        running_threads,
        update,
    }
}

/// Why ZLO does not offer `release` of `agent`, when it is known not to
/// work with it.
fn blocked(agent: CliAgent, release: Version) -> Option<String> {
    BLOCKED_RELEASES
        .iter()
        .find(|(a, v, _)| *a == agent && *v == release)
        .map(|(_, v, why)| format!("{} {v} is not supported by ZLO yet: {why}", agent.label()))
}

#[async_trait::async_trait]
impl CliMaintenance for CliUpdates {
    async fn status(&self, engine: &Arc<Engine>) -> Result<CliUpdatesView> {
        self.inner.view(engine).await
    }

    async fn check(&self, engine: &Arc<Engine>) -> Result<CliUpdatesView> {
        self.inner.refresh(true).await;
        self.inner.view(engine).await
    }

    async fn start(&self, engine: &Arc<Engine>, agent: &CliAgentId) -> Result<CliUpdatesView> {
        let agent = known(agent)?;
        let inner = &self.inner;
        let Some(found) = inner.find(agent, false).await else {
            return Err(OrchestratorError::request(
                "cli_not_installed",
                format!("{} is not installed on this machine.", agent.label()),
            ));
        };
        if found.installation.updater.is_none() {
            return Err(OrchestratorError::request(
                "cli_update_manual",
                found
                    .installation
                    .manual_reason
                    .unwrap_or_else(|| "Update it with the tool that installed it.".into()), // silent-ok: every manual installation carries a reason; this is the wording if one ever does not
            ));
        }
        let (cancel, cancelled) = watch::channel(false);
        {
            let mut runs = inner
                .runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if runs
                .get(&agent)
                .is_some_and(|run| run.view.phase.is_active())
            {
                return Err(OrchestratorError::request(
                    "cli_update_running",
                    format!("{} is already being updated.", agent.label()),
                ));
            }
            runs.insert(
                agent,
                Run {
                    view: CliUpdateRun {
                        id: uuid::Uuid::new_v4().to_string(),
                        phase: CliUpdatePhase::Queued,
                        started_at: Utc::now(),
                        finished_at: None,
                        message: "Starting".into(),
                        from_version: found.version.map(|v| v.to_string()),
                        to_version: None,
                        output: None,
                    },
                    cancel,
                    updater_started: false,
                },
            );
        }
        let me = Arc::clone(inner);
        let engine_for_run = Arc::clone(engine);
        let lock_key = found.installation.lock.clone();
        // Outlives the request: an installer must never be cut off because
        // the client that asked went away.
        tokio::spawn(async move {
            // A panic must not leave the run "running" for good: it would
            // refuse every later update of this CLI.
            let ran =
                std::panic::AssertUnwindSafe(me.run(&engine_for_run, agent, lock_key, cancelled))
                    .catch_unwind()
                    .await;
            if ran.is_err() {
                me.finish(
                    agent,
                    CliUpdatePhase::Failed,
                    "The update stopped unexpectedly; try again.",
                    None,
                    None,
                );
            }
        });
        inner.view(engine).await
    }

    async fn cancel(&self, engine: &Arc<Engine>, agent: &CliAgentId) -> Result<CliUpdatesView> {
        let agent = known(agent)?;
        {
            let runs = self
                .inner
                .runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match runs.get(&agent) {
                Some(run) if run.view.phase.is_active() && !run.updater_started => {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the run task holds the receiver until it ends; a send after that has nothing left to stop"
                    )]
                    let _ = run.cancel.send(true);
                }
                Some(run) if run.view.phase.is_active() => {
                    return Err(OrchestratorError::request(
                        "cli_update_running",
                        format!(
                            "{}'s updater is already running; it cannot be stopped halfway.",
                            agent.label()
                        ),
                    ));
                }
                _ => {
                    return Err(OrchestratorError::request(
                        "cli_update_not_running",
                        format!("No update of {} is running.", agent.label()),
                    ));
                }
            }
        }
        self.inner.view(engine).await
    }
}

/// The CLI `id` names, or the error for one this machine does not manage.
fn known(id: &CliAgentId) -> Result<CliAgent> {
    CliAgent::from_id(id).ok_or_else(|| {
        OrchestratorError::request(
            "cli_unknown",
            format!("No CLI called {id} is managed here."),
        )
    })
}

/// Wait for `cancelled` to turn true; never, when its sender is gone.
async fn called_off(cancelled: &mut watch::Receiver<bool>) {
    loop {
        if *cancelled.borrow() {
            return;
        }
        if cancelled.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

const CALLED_OFF: &str = "Called off before the updater started.";

impl Inner {
    /// One update from queue to verified outcome.
    async fn run(
        self: &Arc<Self>,
        engine: &Arc<Engine>,
        agent: CliAgent,
        lock_key: String,
        mut cancelled: watch::Receiver<bool>,
    ) {
        let lock = self.lock_for(&lock_key);
        let _turn = match lock.clone().try_lock_owned() {
            Ok(guard) => guard,
            Err(_) => {
                self.set_run(agent, |run| {
                    run.phase = CliUpdatePhase::Queued;
                    run.message = "Waiting for another update to finish".into();
                });
                tokio::select! {
                    guard = lock.lock_owned() => guard,
                    () = called_off(&mut cancelled) => {
                        self.finish(agent, CliUpdatePhase::Failed, CALLED_OFF, None, None);
                        return;
                    }
                }
            }
        };
        self.waiting(agent, "Checking for the newest version");
        // Found again: the installation may have changed since the start.
        let Some(found) = self.find(agent, true).await else {
            self.finish(
                agent,
                CliUpdatePhase::Failed,
                format!("{} is no longer installed here.", agent.label()),
                None,
                None,
            );
            return;
        };
        let Some(updater) = found.installation.updater.clone() else {
            self.finish(
                agent,
                CliUpdatePhase::Failed,
                "Its installation changed; check for updates again.",
                None,
                None,
            );
            return;
        };
        if found.installation.lock != lock_key {
            self.finish(
                agent,
                CliUpdatePhase::Failed,
                "Its installation changed; check for updates again.",
                None,
                None,
            );
            return;
        }
        let Some(newest) = self.latest(&found.installation.latest, true).await else {
            self.finish(
                agent,
                CliUpdatePhase::Failed,
                "Could not look up the newest version. Check the internet connection and try again.",
                None,
                None,
            );
            return;
        };
        if let Some(version) = found.version
            && version >= newest
        {
            self.finish(
                agent,
                CliUpdatePhase::Succeeded,
                format!("Already up to date ({version})."),
                Some(version),
                None,
            );
            return;
        }
        if let Some(why) = blocked(agent, newest) {
            self.finish(agent, CliUpdatePhase::Failed, why, None, None);
            return;
        }
        if *cancelled.borrow() {
            self.finish(agent, CliUpdatePhase::Failed, CALLED_OFF, None, None);
            return;
        }
        // From here no turn starts on it; the running ones end first.
        let ids = runtimes(agent);
        let hold = engine.hold_runtimes(ids.clone()).await;
        loop {
            let running = match engine.running_threads_on(&ids).await {
                Ok(n) => n,
                Err(error) => {
                    tracing::debug!(%error, "cli updates: running threads not counted");
                    drop(hold);
                    self.finish(
                        agent,
                        CliUpdatePhase::Failed,
                        "Could not tell which threads are running; try again.",
                        None,
                        None,
                    );
                    return;
                }
            };
            if running == 0 {
                break;
            }
            self.waiting(
                agent,
                format!(
                    "Waiting for {} running thread{} on {} to finish",
                    running,
                    if running == 1 { "" } else { "s" },
                    agent.label()
                ),
            );
            tokio::select! {
                () = tokio::time::sleep(self.timing.drain_poll) => {}
                () = called_off(&mut cancelled) => {
                    drop(hold);
                    self.finish(agent, CliUpdatePhase::Failed, CALLED_OFF, None, None);
                    return;
                }
            }
        }
        // Called off, or started, under the lock `cancel` takes: a cancel
        // that answered "called off" never sees the updater start after it.
        let called_off_now = {
            let mut runs = self
                .runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let off = *cancelled.borrow();
            if !off && let Some(run) = runs.get_mut(&agent) {
                run.updater_started = true;
            }
            off
        };
        if called_off_now {
            drop(hold);
            self.finish(agent, CliUpdatePhase::Failed, CALLED_OFF, None, None);
            return;
        }
        self.step(agent, format!("Running {}", updater.command));
        let outcome = self.run_updater(agent, &updater, &found.path).await;
        self.step(agent, "Verifying the installed version");
        let after = self.find(agent, true).await.and_then(|f| f.version);
        // The program is replaced: turns may start on it again.
        drop(hold);
        let rescan = engine.rediscover_runtimes().await;
        if !rescan.restart_needed.is_empty() {
            tracing::debug!(
                ?rescan,
                "cli updates: a runtime takes the new program after a restart"
            );
        }
        let (phase, message, output) = match outcome {
            Err(UpdaterFailed { message, output }) => {
                (CliUpdatePhase::Failed, message, Some(output))
            }
            Ok(()) => match after {
                Some(after) if after >= newest => (
                    CliUpdatePhase::Succeeded,
                    format!("Updated to {after}."),
                    None,
                ),
                Some(after) => (
                    CliUpdatePhase::Unchanged,
                    format!(
                        "The updater finished, but {} still reports {after} ({newest} is out).",
                        agent.label()
                    ),
                    None,
                ),
                None => (
                    CliUpdatePhase::Unchanged,
                    format!(
                        "The updater finished, but {}'s version could not be read.",
                        agent.label()
                    ),
                    None,
                ),
            },
        };
        self.finish(agent, phase, message, after, output);
    }

    /// Run `updater` to its end, its last line shown as the step.
    async fn run_updater(
        &self,
        agent: CliAgent,
        updater: &install::Updater,
        cli: &Path,
    ) -> std::result::Result<(), UpdaterFailed> {
        let mut command = tokio::process::Command::new(&updater.program);
        command
            .args(&updater.args)
            .env("PATH", updater_path(updater, cli))
            // Nothing answers an update command: one that reads stdin sees
            // the end of it rather than waiting.
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Its own group: a signal meant for the backend never reaches it.
            .lead_group();
        for (key, value) in &updater.env {
            command.env(key, value);
        }
        let mut child = command.spawn().map_err(|error| UpdaterFailed {
            message: format!("Could not start {}: {error}", updater.command),
            output: String::new(),
        })?;
        let group = crate::rpc::group_of(&child);
        // Bounded: progress lines past what is shown are dropped, not kept.
        let (lines_tx, mut lines) = tokio::sync::mpsc::channel::<String>(256);
        let mut readers = Vec::new();
        for stream in [
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
        ]
        .into_iter()
        .flatten()
        {
            readers.push(tokio::spawn(read_lines(stream, lines_tx.clone())));
        }
        drop(lines_tx);
        let mut tail = Tail::default();
        let mut last_shown: Option<Instant> = None;
        let mut show = |line: String, tail: &mut Tail| {
            let Some(line) = clean_line(&line) else {
                return;
            };
            tail.push(&line);
            if last_shown.is_none_or(|at| at.elapsed() >= self.timing.progress_every) {
                last_shown = Some(Instant::now());
                self.step(agent, format!("{}: {line}", updater.command));
            }
        };
        // The updater's own exit ends it: a helper it left behind with the
        // output open never holds the update (and the CLI) open.
        let deadline = tokio::time::sleep(self.timing.updater_limit);
        tokio::pin!(deadline);
        let mut open = true;
        let exited = loop {
            tokio::select! {
                status = child.wait() => break Some(status),
                () = &mut deadline => break None,
                line = lines.recv(), if open => match line {
                    Some(line) => show(line, &mut tail),
                    None => open = false,
                },
            }
        };
        let Some(status) = exited else {
            if let Some(pgid) = group {
                crate::rpc::kill_group(pgid, "cli updates: updater over its limit");
            }
            for reader in &readers {
                reader.abort();
            }
            while let Ok(line) = lines.try_recv() {
                show(line, &mut tail);
            }
            return Err(UpdaterFailed {
                message: format!(
                    "{} did not finish within {} minutes and was stopped.",
                    updater.command,
                    self.timing.updater_limit.as_secs().div_ceil(60)
                ),
                output: tail.text(),
            });
        };
        // What it printed last, for a moment; then the readers let go.
        let grace = tokio::time::sleep(Duration::from_millis(200));
        tokio::pin!(grace);
        while open {
            tokio::select! {
                () = &mut grace => break,
                line = lines.recv() => match line {
                    Some(line) => show(line, &mut tail),
                    None => open = false,
                },
            }
        }
        for reader in &readers {
            reader.abort();
        }
        let status = status.map_err(|error| UpdaterFailed {
            message: format!("{} did not finish: {error}", updater.command),
            output: tail.text(),
        })?;
        if status.success() {
            return Ok(());
        }
        let summary = match status.code() {
            Some(code) => format!("{} exited with code {code}", updater.command),
            None => format!("{} was stopped", updater.command),
        };
        Err(UpdaterFailed {
            message: match tail.reason() {
                Some(reason) => format!("{summary}: {reason}"),
                None => format!("{summary}."),
            },
            output: tail.text(),
        })
    }
}

/// Longest line kept from an updater; the rest of a longer one is dropped.
const LINE_CAP: usize = 1024;

/// Send `stream`'s lines (split at `\n` and at the `\r` progress bars
/// rewrite with), each at most [`LINE_CAP`] bytes, until it ends or nobody
/// listens. A full channel drops lines rather than buffering them.
async fn read_lines(
    mut stream: Box<dyn tokio::io::AsyncRead + Unpin + Send>,
    tx: tokio::sync::mpsc::Sender<String>,
) {
    let mut chunk = [0u8; 4096];
    let mut line: Vec<u8> = Vec::new();
    loop {
        let n = match stream.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(error) => {
                tracing::debug!(%error, "cli updates: updater output not read");
                break;
            }
        };
        for &byte in &chunk[..n] {
            // safety: a byte buffer, not a string
            if byte == b'\n' || byte == b'\r' {
                let text = String::from_utf8_lossy(&line).into_owned();
                line.clear();
                // A full channel drops this progress line by design.
                if let Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) = tx.try_send(text) {
                    return;
                }
            } else if line.len() < LINE_CAP {
                line.push(byte);
            }
        }
    }
    if !line.is_empty()
        && let Err(error) = tx.try_send(String::from_utf8_lossy(&line).into_owned())
    {
        tracing::debug!(%error, "cli updates: last updater line dropped");
    }
}

struct UpdaterFailed {
    message: String,
    output: String,
}

/// The updater's `PATH`: its own folders (where `node` is for npm), the
/// CLI's, then the backend's.
fn updater_path(updater: &install::Updater, cli: &Path) -> OsString {
    let mut dirs: Vec<PathBuf> = updater.path_first.clone();
    if let Some(dir) = cli.parent() {
        dirs.push(dir.to_path_buf());
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| std::env::var_os("PATH").unwrap_or_default()) // silent-ok: a folder with a separator in it keeps the backend's own PATH
}

/// A line as shown: terminal escapes out, spaces folded, bounded.
fn clean_line(line: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // CSI: ESC [ ... final byte in @..~
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            continue;
        }
        if c.is_control() {
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    let folded = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if folded.is_empty() {
        return None;
    }
    Some(if folded.chars().count() > PROGRESS_CHARS {
        let mut cut: String = folded.chars().take(PROGRESS_CHARS - 1).collect();
        cut.push('…');
        cut
    } else {
        folded
    })
}

/// The end of the updater's output, bounded.
#[derive(Default)]
struct Tail {
    lines: std::collections::VecDeque<String>,
    bytes: usize,
}

impl Tail {
    fn push(&mut self, line: &str) {
        self.bytes += line.len() + 1;
        self.lines.push_back(line.to_string());
        while self.bytes > CLI_UPDATE_OUTPUT_MAX_BYTES {
            match self.lines.pop_front() {
                Some(old) => self.bytes -= old.len() + 1,
                None => break,
            }
        }
    }

    fn text(&self) -> String {
        self.lines.iter().cloned().collect::<Vec<_>>().join("\n")
    }

    /// The line that says why: the last naming an error, else the last
    /// (updaters often end with a hint after the error).
    fn reason(&self) -> Option<String> {
        self.lines
            .iter()
            .rev()
            .find(|line| {
                let lower = line.to_ascii_lowercase();
                lower.contains("error") || lower.contains("fail")
            })
            .or_else(|| self.lines.back())
            .cloned()
    }
}
