//! Updates for every computer: a quiet background read for the rows in
//! Settings → General → Updates and Settings → Computers, and the sidebar
//! footer's update button
//! (`workspace::shell::update_button`), "Turn on" for a computer that has
//! updates off, and "Check for updates". An update starts from Settings →
//! General or from the footer button (the same two steps in both places),
//! and nothing is installed before a dialog listing what changes is
//! confirmed: every saved computer, and This Mac, through its own backend's
//! operator self-update routes (`zlo_client::update_calls`). Each machine
//! updates itself from its local `[update]` config; ZLO only says "go" and
//! watches.
//!
//! An install runs the other computers in parallel (start, then poll the
//! status, riding out the backend going away while it restarts and finding
//! it again through its descriptor), then This Mac last: its update
//! reinstalls and reopens ZLO itself.
//!
//! Like a desktop app's updater, an update is split in two
//! (`download_waiting`, then `install_keys`): a download builds the
//! new version on each computer into its staging folder while everything
//! keeps running, and "restart to install" swaps the downloaded builds in
//! (the others first, This Mac last). A backend from before the download
//! route is updated in one go at the install step.
//!
//! The rows live in `State`, so they survive closing the window, not an
//! app restart.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use futures::future::{BoxFuture, join_all};
use zlo_client::cli_update_calls::CliCallError;
use zlo_client::cli_updates::{CliAgentId, CliUpdatesView};
use zlo_client::environment_calls::fetch_descriptor;
use zlo_client::environments::{
    DescriptorProblem, RouteKind, SavedEnvironment, THIS_MAC, check_descriptor, check_transport,
    preferred_routes,
};
use zlo_client::keychain::TokenStore;
use zlo_client::self_update::{
    AvailableUpdate, StagedUpdate, UpdateCommit, UpdateJob, UpdateMethod, UpdateRunState,
    UpdateStatus,
};
use zlo_client::update_calls::UpdateCallError;
use zlo_client::{Client, Connection, Token};

use crate::state::State;

const POLL_EVERY: Duration = Duration::from_secs(3);
/// How long a job may go with no answer and no sign of its own run going
/// on before it counts as failed. Not a cap on the job: every read that
/// shows our job still running starts the window again, so a cold release
/// build that takes longer than this still ends with its real outcome.
const GIVE_UP_AFTER: Duration = Duration::from_secs(45 * 60);
/// How old a computer's last update check may be when the "Update all"
/// dialog opens before it is checked again ([`stale_keys`]).
pub const FRESH_FOR: Duration = Duration::from_secs(15);
/// Per-peer bound for the dialog's stale-peer check so a sleeping or
/// unreachable computer frees the Update button quickly.
const DIALOG_CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// How often the rows are refreshed in the background. Each backend checks
/// its own source every couple of minutes; this only reads the answer.
pub const POLL: Duration = Duration::from_secs(60);

/// How to turn self-update on, for a computer ZLO cannot turn it on for
/// (it was not built from a source checkout that is still there).
pub const ENABLE_COMMAND: &str = "zlo update enable --repo ~/ZLO";

/// What one computer's row says about updates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowState {
    Checking,
    UpToDate,
    /// An update is waiting there.
    Behind(Pending),
    /// Updates are off there. `can_enable`: that backend knows the source
    /// checkout it was built from, so ZLO can turn them on in one click.
    NotSetUp {
        can_enable: bool,
    },
    /// A download (build into the staging folder) is in progress: the step.
    Downloading(String),
    /// A build is downloaded and waits for "restart to install".
    Downloaded(Pending),
    /// That ZLO was built from this many changes its update source does not
    /// have: nothing is offered until they are published there.
    LocalBuild(u32),
    /// The step in progress.
    Updating(String),
    /// The backend's own outcome line.
    Updated(String),
    Failed(String),
}

/// What a computer's last check found upstream, kept for the confirm
/// dialog (what changes, from which build to which).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub behind: u32,
    /// The running build's commit, when its build knew it.
    pub from: Option<String>,
    /// The upstream tip the update goes to.
    pub to: String,
    /// Newest first, at most `MAX_UPDATE_SUBJECTS`.
    pub subjects: Vec<String>,
}

impl Pending {
    fn of(status: &UpdateStatus, available: &AvailableUpdate) -> Self {
        Self {
            behind: available.behind,
            from: status.current.commit.clone(),
            to: available.commit.clone(),
            subjects: available.subjects.clone(),
        }
    }

    /// What a downloaded build brings. The check's subjects describe it
    /// only when the check found the same commit; a newer check (more
    /// commits upstream since the download) says nothing exact about it.
    fn staged(status: &UpdateStatus, staged: &StagedUpdate) -> Self {
        match &status.available {
            Some(a) if a.commit == staged.commit => Self::of(status, a),
            _ => Self {
                behind: 0,
                from: status.current.commit.clone(),
                to: staged.commit.clone(),
                subjects: Vec::new(),
            },
        }
    }
}

/// A commit's short form, as `git log --oneline` shows it.
pub fn short(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

impl RowState {
    /// A row that is `n` commits behind the test fixtures' tip.
    #[cfg(test)]
    pub fn behind(n: u32) -> Self {
        Self::Behind(Pending {
            behind: n,
            from: None,
            to: "b".repeat(40),
            subjects: vec![],
        })
    }

    /// A row whose `n`-commit update is downloaded.
    #[cfg(test)]
    pub fn downloaded(n: u32) -> Self {
        match Self::behind(n) {
            Self::Behind(p) => Self::Downloaded(p),
            other => other,
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Checking => "Checking…".into(),
            Self::UpToDate => "Up to date".into(),
            Self::Behind(p) => format!("Update available · {}", changes(p.behind)),
            Self::LocalBuild(n) => format!(
                "Built here with {} of its own. Updates resume once they are published.",
                changes(*n)
            ),
            Self::NotSetUp { can_enable: true } => "Updates are off".into(),
            Self::NotSetUp { can_enable: false } => {
                "Updates are off. To turn them on, run this on it, with the folder its code is in."
                    .into()
            }
            Self::Downloading(step) => format!("Downloading… {step}"),
            Self::Downloaded(_) => "Update downloaded · restart to install".into(),
            Self::Updating(step) => format!("Updating… {step}"),
            Self::Updated(line) => format!("Updated — {line}"),
            Self::Failed(why) => format!("Update failed: {why}"),
        }
    }
}

/// `n` changes, in words ("1 change", "7 changes").
pub fn changes(n: u32) -> String {
    match n {
        1 => "1 change".into(),
        n => format!("{n} changes"),
    }
}

#[derive(Default)]
pub struct UpdatesState {
    /// Per computer key (`this-mac` or an environment id).
    pub rows: HashMap<String, RowState>,
    pub checking: bool,
    /// A download run started here is going.
    pub downloading: bool,
    pub updating: bool,
    /// Computers whose backend predates the download route: "restart to
    /// install" updates them in one go.
    pub no_download: HashSet<String>,
    /// "Update downloaded" is showing (closes by itself).
    pub downloaded_toast: bool,
    /// The last update run ended with a computer failing; cleared by the
    /// next check or update. The footer button shows it.
    pub failed_run: bool,
    /// An "update everything" run is going (`everything.rs`).
    pub fleet_run: bool,
    /// Linux: an install elsewhere replaced this window's binary; the
    /// notice that reopens it (`relaunch::offer`).
    pub reopen: crate::relaunch::ReopenNotice,
    /// Computers being checked again for the "Update all" dialog
    /// ([`check_stale`]); their rows say "Checking…" meanwhile.
    pub refreshing: HashSet<String>,
    /// When each computer last answered a check from here.
    pub checked_at: HashMap<String, Instant>,
}

// ── decisions (pure) ─────────────────────────────────────────────────────

/// A check's answer as a row.
pub fn from_check(result: Result<&UpdateStatus, &UpdateCallError>) -> RowState {
    match result {
        Ok(status) if status.method == UpdateMethod::None => RowState::NotSetUp {
            can_enable: status.can_enable,
        },
        Ok(status) if status.last_run.state == UpdateRunState::Running => {
            let step = status.last_run.message.clone().unwrap_or_default();
            match status.last_run.job {
                UpdateJob::Download => RowState::Downloading(step),
                UpdateJob::Update | UpdateJob::Install => RowState::Updating(step),
            }
        }
        Ok(status) => match (&status.staged, &status.available) {
            (Some(staged), _) => RowState::Downloaded(Pending::staged(status, staged)),
            (None, Some(a)) if a.behind > 0 => RowState::Behind(Pending::of(status, a)),
            _ if status.local_changes > 0 => RowState::LocalBuild(status.local_changes),
            _ => RowState::UpToDate,
        },
        Err(UpdateCallError::NotSetUp(_)) => RowState::NotSetUp { can_enable: false },
        Err(UpdateCallError::Running) => RowState::Updating(String::new()),
        Err(e) => RowState::Failed(e.to_string()),
    }
}

/// A background status read as a row, or `None` to leave the row alone: a
/// computer that is asleep or offline keeps what it last said, and so does
/// a row showing why the last update failed while that is still the last
/// thing that happened there.
pub fn from_poll(
    shown: Option<&RowState>,
    result: Result<&UpdateStatus, &UpdateCallError>,
) -> Option<RowState> {
    let status = match result {
        Ok(status) => status,
        Err(UpdateCallError::NotSetUp(_)) => return Some(RowState::NotSetUp { can_enable: false }),
        Err(_) => return None,
    };
    let still_failed = matches!(shown, Some(RowState::Failed(_)))
        && status.last_run.state == UpdateRunState::Failed;
    let just_updated = matches!(shown, Some(RowState::Updated(_)))
        && status.last_run.state == UpdateRunState::Succeeded
        && status.available.is_none();
    if still_failed || just_updated {
        return None;
    }
    Some(from_check(Ok(status))).filter(|row| shown != Some(row))
}

/// How many computers have an update waiting (the tests' count; the
/// footer reads `waiting_keys`).
#[cfg(test)]
pub fn waiting(updates: &UpdatesState) -> usize {
    updates
        .rows
        .values()
        .filter(|row| matches!(row, RowState::Behind(_)))
        .count()
}

/// The job a client follows: the one its start was answered with, by id
/// when the backend names jobs, else by start time (older backends).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Since {
    pub at: Option<DateTime<Utc>>,
    pub id: Option<String>,
}

impl Since {
    fn of(status: &UpdateStatus) -> Self {
        Self {
            at: status.last_run.started_at,
            id: status.last_run.id.clone(),
        }
    }

    #[cfg(test)]
    fn at(at: DateTime<Utc>) -> Self {
        Self {
            at: Some(at),
            id: None,
        }
    }
}

/// One job to run on one computer: what, and for an install the staged
/// commit the person confirmed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub job: UpdateJob,
    pub expect: Option<UpdateCommit>,
}

impl From<UpdateJob> for Task {
    fn from(job: UpdateJob) -> Self {
        Self { job, expect: None }
    }
}

/// Keep polling, or the job is over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Poll {
    Continue(RowState),
    Done(RowState),
}

/// One status read while a job runs. `job`: what we started; `since`: when
/// the job we started (or found running) began; an older record is the
/// previous job's.
pub fn after_poll(job: UpdateJob, since: &Since, status: &UpdateStatus) -> Poll {
    let run = &status.last_run;
    // Both name their job: only that job is ours, and one that replaced it
    // (ours ended between two reads, another client's began) ends ours
    // with no outcome to report.
    if let (Some(mine), Some(theirs)) = (&since.id, &run.id)
        && mine != theirs
    {
        return Poll::Done(RowState::Failed(
            "another update job started there; check for updates again".into(),
        ));
    }
    let ours = is_ours(since, status);
    let message = run.message.clone().unwrap_or_default();
    let busy = |step: String| match job {
        UpdateJob::Download => RowState::Downloading(step),
        UpdateJob::Update | UpdateJob::Install => RowState::Updating(step),
    };
    if !ours {
        return Poll::Continue(busy("Starting".into()));
    }
    // A job of another kind started after ours (another client's): its
    // outcome says nothing about ours.
    if run.job != job {
        return Poll::Done(RowState::Failed(
            "another update job started there; check for updates again".into(),
        ));
    }
    match run.state {
        // A download ends as what the machine now says: downloaded, or up
        // to date when there was nothing for it to build.
        UpdateRunState::Succeeded if job == UpdateJob::Download => {
            Poll::Done(from_check(Ok(status)))
        }
        UpdateRunState::Succeeded => Poll::Done(RowState::Updated(message)),
        UpdateRunState::Failed => Poll::Done(RowState::Failed(message)),
        UpdateRunState::Running => Poll::Continue(busy(message)),
        UpdateRunState::Idle => Poll::Continue(busy("Starting".into())),
    }
}

/// The record `status` carries is the run of the job we started (or
/// found running), not an earlier one.
fn is_ours(since: &Since, status: &UpdateStatus) -> bool {
    let run = &status.last_run;
    if let (Some(mine), Some(theirs)) = (&since.id, &run.id)
        && mine != theirs
    {
        return false;
    }
    match (since.at, run.started_at) {
        (Some(since), Some(started)) => started >= since,
        (None, _) => true,
        (Some(_), None) => false,
    }
}

/// The read shows our job still at work: the stall window starts again.
pub fn progressing(job: UpdateJob, since: &Since, status: &UpdateStatus) -> bool {
    status.last_run.state == UpdateRunState::Running
        && status.last_run.job == job
        && is_ours(since, status)
}

// ── machines ─────────────────────────────────────────────────────────────

/// One computer's update routes, found again when its backend comes back.
pub(crate) trait Machine: Send + Sync {
    fn key(&self) -> &str;
    fn start(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>>;
    fn download(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>>;
    fn install(
        &self,
        expect: Option<UpdateCommit>,
    ) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>>;
    fn status(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>>;
    fn check(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>>;
    fn enable(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>>;
    fn disable(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>>;

    /// Its coding-agent CLIs, as its backend knows them (no network there).
    fn cli_status(&self) -> BoxFuture<'_, Result<CliUpdatesView, CliCallError>> {
        Box::pin(async { Err(CliCallError::TooOld) })
    }
    /// Look their newest releases up again.
    fn cli_check(&self) -> BoxFuture<'_, Result<CliUpdatesView, CliCallError>> {
        Box::pin(async { Err(CliCallError::TooOld) })
    }
    fn cli_start(&self, _agent: CliAgentId) -> BoxFuture<'_, Result<CliUpdatesView, CliCallError>> {
        Box::pin(async { Err(CliCallError::TooOld) })
    }
    fn cli_cancel(
        &self,
        _agent: CliAgentId,
    ) -> BoxFuture<'_, Result<CliUpdatesView, CliCallError>> {
        Box::pin(async { Err(CliCallError::TooOld) })
    }
}

pub(crate) type Report = Arc<dyn Fn(String, RowState) + Send + Sync>;

#[derive(Clone, Copy)]
pub(crate) struct Timing {
    pub poll_every: Duration,
    pub give_up_after: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            poll_every: POLL_EVERY,
            give_up_after: GIVE_UP_AFTER,
        }
    }
}

/// Check every machine at once.
pub(crate) async fn check_all(machines: Vec<Arc<dyn Machine>>, report: Report) {
    join_all(machines.into_iter().map(|m| {
        let report = report.clone();
        async move {
            report(m.key().to_string(), RowState::Checking);
            let result = m.check().await;
            report(m.key().to_string(), from_check(result.as_ref()));
        }
    }))
    .await;
}

/// The other computers in parallel, then This Mac: each with the job it
/// runs (a whole update, or installing its download).
pub(crate) async fn update_all(
    remotes: Vec<(Arc<dyn Machine>, Task)>,
    this_mac: Option<(Arc<dyn Machine>, Task)>,
    report: Report,
    timing: Timing,
) {
    join_all(
        remotes
            .into_iter()
            .map(|(m, task)| run_one(m, task, report.clone(), timing)),
    )
    .await;
    if let Some((mac, task)) = this_mac {
        run_one(mac, task, report, timing).await;
    }
}

/// Download on every machine at once. Answers the keys that update in
/// one go at the install step instead: a backend that predates the
/// download route (its row is left as it was), and one whose download
/// ended with it still behind ([`still_behind`]).
pub(crate) async fn download_all(
    machines: Vec<Arc<dyn Machine>>,
    report: Report,
    timing: Timing,
) -> Vec<String> {
    join_all(machines.into_iter().map(|m| {
        let report = report.clone();
        async move {
            let key = m.key().to_string();
            let last = Arc::new(Mutex::new(None));
            let seen = last.clone();
            let tee: Report = Arc::new(move |key: String, row: RowState| {
                if let Ok(mut slot) = seen.lock() {
                    *slot = Some(row.clone());
                }
                report(key, row);
            });
            let too_old = run_one(m, UpdateJob::Download.into(), tee, timing).await;
            let ended = last.lock().ok().and_then(|slot| slot.clone());
            (too_old || still_behind(ended.as_ref())).then_some(key)
        }
    }))
    .await
    .into_iter()
    .flatten()
    .collect()
}

/// A download that ran to its end and left the computer still behind: its
/// backend does not offer what was downloaded (a backend that outlived an
/// install judges the download by another build than the one that made
/// it). Downloading again would end the same way, so the install step
/// updates it in one go, which builds, installs and restarts regardless.
pub(crate) fn still_behind(ended: Option<&RowState>) -> bool {
    matches!(ended, Some(RowState::Behind(_)))
}

/// Run `job` on `m` and watch it to its end. True when the backend
/// predates the job's route and nothing ran (only a download reports
/// that; a whole update or install says so as a failure).
pub(crate) async fn run_one(
    m: Arc<dyn Machine>,
    task: Task,
    report: Report,
    timing: Timing,
) -> bool {
    let Task { job, expect } = task;
    let key = m.key().to_string();
    let say = |state: RowState| report(key.clone(), state);
    let started = match job {
        UpdateJob::Update => {
            say(RowState::Updating("Starting".into()));
            m.start().await
        }
        UpdateJob::Install => {
            say(RowState::Updating("Installing".into()));
            m.install(expect).await
        }
        UpdateJob::Download => match m.download().await {
            Err(UpdateCallError::TooOld) => return true,
            other => {
                say(RowState::Downloading("Starting".into()));
                other
            }
        },
    };
    let since = match started {
        Ok(status) => Since::of(&status),
        // Someone else started a whole update: watch that job, it does
        // what we asked. A download or install of ours cannot be another
        // client's job (it may be the other half): say what the computer
        // says now and stop.
        Err(UpdateCallError::Running) if job == UpdateJob::Update => match m.status().await {
            Ok(status) => Since::of(&status),
            Err(_) => Since::default(),
        },
        Err(UpdateCallError::Running) => {
            say(match m.status().await {
                Ok(status) => from_check(Ok(&status)),
                Err(_) => RowState::Updating(String::new()),
            });
            return false;
        }
        Err(UpdateCallError::NotSetUp(_)) => {
            say(RowState::NotSetUp { can_enable: false });
            return false;
        }
        Err(e) => {
            say(RowState::Failed(e.to_string()));
            return false;
        }
    };
    // A stall deadline, not a wall clock: moved on by every read that
    // shows our job still running, so only silence (or a job that is not
    // ours and never ends) runs it out. Bounded by a hard ceiling (6x the
    // stall window, 4.5 hours in production) so a permanently hung live job
    // cannot block the run forever.
    let started_at = tokio::time::Instant::now();
    let hard_ceiling = started_at + timing.give_up_after * 6;
    let mut deadline = started_at + timing.give_up_after;
    loop {
        tokio::time::sleep(timing.poll_every).await;
        match m.status().await {
            Ok(status) => match after_poll(job, &since, &status) {
                Poll::Continue(state) => {
                    if progressing(job, &since, &status) {
                        deadline =
                            (tokio::time::Instant::now() + timing.give_up_after).min(hard_ceiling);
                    }
                    say(state)
                }
                Poll::Done(state) => {
                    say(state);
                    return false;
                }
            },
            Err(UpdateCallError::Unauthorized) => {
                say(RowState::Failed(UpdateCallError::Unauthorized.to_string()));
                return false;
            }
            // A download never restarts anything: a miss is a blip.
            Err(_) if job == UpdateJob::Download => {}
            // Gone while it restarts: keep asking.
            Err(_) => say(RowState::Updating(
                "Restarting; waiting for it to answer".into(),
            )),
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            let reason = if now >= hard_ceiling {
                format!(
                    "update did not finish after {} minutes",
                    (timing.give_up_after * 6).as_secs() / 60
                )
            } else {
                format!(
                    "no answer or progress for {} minutes",
                    timing.give_up_after.as_secs() / 60
                )
            };
            say(RowState::Failed(reason));
            return false;
        }
    }
}

/// A computer as ZLO reaches it: tailnet or direct routes found through the
/// descriptor (with the Keychain token), else the live connection when it
/// is the one in use (an SSH-only computer), else This Mac's local backend.
enum Reach {
    ThisMac,
    Saved(SavedEnvironment),
}

struct LiveMachine {
    key: String,
    reach: Reach,
    tokens: Arc<dyn TokenStore>,
    /// The connection in use when this computer is the active one.
    live: Option<Client>,
    cached: Mutex<Option<Client>>,
}

impl LiveMachine {
    async fn resolve(&self) -> Result<Client, UpdateCallError> {
        match &self.reach {
            Reach::ThisMac => match Connection::discover() {
                Ok(conn) => Client::new(conn).map_err(|e| UpdateCallError::Other(e.to_string())),
                Err(_) => self.live.clone().ok_or_else(|| {
                    UpdateCallError::Unreachable(
                        zlo_client::mac_or!(
                            "ZLO's backend isn't running on this Mac",
                            "ZLO's backend isn't running on this computer"
                        )
                        .into(),
                    )
                }),
            },
            Reach::Saved(env) => match resolve_saved(env, &self.tokens).await {
                Ok(client) => Ok(client),
                Err(e) => self.live.clone().ok_or(e),
            },
        }
    }

    async fn client(&self, fresh: bool) -> Result<Client, UpdateCallError> {
        if !fresh && let Some(c) = self.cached.lock().ok().and_then(|g| g.clone()) {
            return Ok(c);
        }
        let client = self.resolve().await?;
        if let Ok(mut slot) = self.cached.lock() {
            *slot = Some(client.clone());
        }
        Ok(client)
    }

    /// One call; after a miss, find the backend again (it may have come
    /// back on another route) and retry once.
    async fn call<F>(&self, f: F) -> Result<UpdateStatus, UpdateCallError>
    where
        F: for<'c> Fn(&'c Client) -> BoxFuture<'c, Result<UpdateStatus, UpdateCallError>>
            + Send
            + Sync,
    {
        let client = self.client(false).await?;
        match f(&client).await {
            Err(UpdateCallError::Unreachable(_)) => {
                let client = self.client(true).await?;
                f(&client).await
            }
            other => other,
        }
    }
}

impl LiveMachine {
    /// [`Self::call`] for the CLI routes.
    async fn cli_call<F>(&self, f: F) -> Result<CliUpdatesView, CliCallError>
    where
        F: for<'c> Fn(&'c Client) -> BoxFuture<'c, Result<CliUpdatesView, CliCallError>>
            + Send
            + Sync,
    {
        let client = self
            .client(false)
            .await
            .map_err(|e| CliCallError::Unreachable(e.to_string()))?;
        match f(&client).await {
            Err(CliCallError::Unreachable(_)) => {
                let client = self
                    .client(true)
                    .await
                    .map_err(|e| CliCallError::Unreachable(e.to_string()))?;
                f(&client).await
            }
            other => other,
        }
    }
}

async fn resolve_saved(
    env: &SavedEnvironment,
    tokens: &Arc<dyn TokenStore>,
) -> Result<Client, UpdateCallError> {
    let id = env.environment_id.clone();
    let label = env.label.clone();
    let lookup = {
        let (tokens, id) = (tokens.clone(), id.clone());
        tokio::task::spawn_blocking(move || tokens.get(&id))
            .await
            .map_err(|e| {
                UpdateCallError::Other(format!("{}: {e}", zlo_client::os_words::TOKEN_STORE))
            })?
    };
    let token = match lookup {
        Ok(Some(t)) => Token::new(t).map_err(|e| UpdateCallError::Other(e.to_string()))?,
        Ok(None) => return Err(UpdateCallError::Unauthorized),
        Err(e) => return Err(UpdateCallError::Other(e.to_string())),
    };
    let mut last = UpdateCallError::Unreachable(format!(
        "{label} has no tailnet or direct address (connect to it to update over SSH)"
    ));
    // SSH routes need the one tunnel the connection in use owns.
    for route in preferred_routes(&env.routes) {
        if route.kind == RouteKind::Ssh {
            continue;
        }
        let Ok(origin) = check_transport(&route.url) else {
            continue;
        };
        match fetch_descriptor(&origin, super::DESCRIPTOR_TIMEOUT).await {
            Ok(d) => {
                if let Err(e) = same_computer(&d, &id, &label) {
                    // Another machine answers here now: try the next route.
                    last = UpdateCallError::Other(e.to_string());
                    continue;
                }
                return Client::new(Connection {
                    base_url: origin,
                    token,
                    token_source: zlo_client::mac_or!("Keychain", "token file").into(),
                })
                .map_err(|e| UpdateCallError::Other(e.to_string()));
            }
            Err(e) => last = UpdateCallError::Unreachable(e.to_string()),
        }
    }
    Err(last)
}

/// The update routes' own check of a descriptor: only that it is the
/// saved computer. A protocol mismatch is no reason to stop: the install
/// that is being watched is what moves the protocol (the backend comes
/// back newer than this ZLO), and the update routes outlast it, so
/// refusing it here would lose the computer mid-update.
fn same_computer(
    descriptor: &zlo_client::environment_access::EnvironmentDescriptor,
    id: &str,
    label: &str,
) -> Result<(), DescriptorProblem> {
    match check_descriptor(descriptor, Some((id, label))) {
        Err(problem @ DescriptorProblem::DifferentMachine { .. }) => Err(problem),
        Ok(())
        | Err(DescriptorProblem::UpdateApp { .. } | DescriptorProblem::UpdateBackend { .. }) => {
            Ok(())
        }
    }
}

impl Machine for LiveMachine {
    fn key(&self) -> &str {
        &self.key
    }

    fn start(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
        Box::pin(self.call(|c| Box::pin(c.start_update())))
    }

    fn download(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
        Box::pin(self.call(|c| Box::pin(c.download_update())))
    }

    fn install(
        &self,
        expect: Option<UpdateCommit>,
    ) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
        Box::pin(self.call(move |c| {
            let expect = expect.clone();
            Box::pin(async move { c.install_update(expect.as_ref()).await })
        }))
    }

    fn status(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
        Box::pin(self.call(|c| Box::pin(c.update_status())))
    }

    fn check(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
        Box::pin(self.call(|c| Box::pin(c.check_update())))
    }

    fn enable(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
        Box::pin(self.call(|c| Box::pin(c.enable_update())))
    }

    fn disable(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
        Box::pin(self.call(|c| Box::pin(c.disable_update())))
    }

    fn cli_status(&self) -> BoxFuture<'_, Result<CliUpdatesView, CliCallError>> {
        Box::pin(self.cli_call(|c| Box::pin(c.cli_updates())))
    }

    fn cli_check(&self) -> BoxFuture<'_, Result<CliUpdatesView, CliCallError>> {
        Box::pin(self.cli_call(|c| Box::pin(c.check_cli_updates())))
    }

    fn cli_start(&self, agent: CliAgentId) -> BoxFuture<'_, Result<CliUpdatesView, CliCallError>> {
        Box::pin(self.cli_call(move |c| {
            let agent = agent.clone();
            Box::pin(async move { c.start_cli_update(&agent).await })
        }))
    }

    fn cli_cancel(&self, agent: CliAgentId) -> BoxFuture<'_, Result<CliUpdatesView, CliCallError>> {
        Box::pin(self.cli_call(move |c| {
            let agent = agent.clone();
            Box::pin(async move { c.cancel_cli_update(&agent).await })
        }))
    }
}

// ── the page's actions ───────────────────────────────────────────────────

/// The machines to act on: the saved computers, and This Mac unless this is
/// a Light bundle.
/// The other computers, and This Mac (absent in a Light bundle).
pub(crate) struct Fleet {
    pub remotes: Vec<Arc<dyn Machine>>,
    pub this_mac: Option<Arc<dyn Machine>>,
}

pub(crate) fn machines(s: &State) -> Fleet {
    let live = s.rt.backend.as_ref().map(|b| b.client().clone());
    let active = s.onboarding.computer.key();
    let remote = super::backend_is_remote(s);
    let warm = warm_clients(s);
    // A computer already connected (the one in use, or a ready peer) is
    // asked on that connection first: no Keychain read, descriptor probe or
    // new HTTP client. A miss there finds the computer again (`call`).
    let seeded = |key: &str, live: &Option<Client>| {
        Mutex::new(live.clone().or_else(|| warm.get(key).cloned()))
    };
    let remotes = super::saved(s)
        .iter()
        .map(|env| {
            let live = (remote && active == env.environment_id)
                .then(|| live.clone())
                .flatten();
            Arc::new(LiveMachine {
                key: env.environment_id.clone(),
                reach: Reach::Saved(env.clone()),
                tokens: s.remote.tokens.clone(),
                cached: seeded(&env.environment_id, &live),
                live,
            }) as Arc<dyn Machine>
        })
        .collect();
    let this_mac = (!s.remote.app_only).then(|| {
        let live = (!remote).then(|| live.clone()).flatten();
        Arc::new(LiveMachine {
            key: THIS_MAC.into(),
            reach: Reach::ThisMac,
            tokens: s.remote.tokens.clone(),
            cached: seeded(THIS_MAC, &live),
            live,
        }) as Arc<dyn Machine>
    });
    Fleet { remotes, this_mac }
}

/// The clients of the ready peers, by computer key: already resolved,
/// authenticated and holding warm connections.
fn warm_clients(s: &State) -> HashMap<String, Client> {
    super::peers::stream_targets(s)
        .into_iter()
        .map(|(key, _, backend)| (key, backend.client().clone()))
        .collect()
}

/// Whether `key` is still one of this Mac's computers.
fn is_member(s: &State, key: &str) -> bool {
    if key == THIS_MAC {
        return !s.remote.app_only;
    }
    super::saved(s).iter().any(|env| env.environment_id == key)
}

/// Record `key`'s row, unless that computer was removed while its answer
/// was on the way (its row would count as "Update available" forever).
pub(crate) fn set_row(s: &mut State, key: String, row: RowState) {
    if is_member(s, &key) {
        s.remote.updates.rows.insert(key, row);
    }
    // The footer's dialog closes once none of its computers has an update
    // to install any more (so it never comes back by itself later).
    let gone = s.workspace.confirm_update.as_ref().is_some_and(|keys| {
        let ready = installable_keys(&s.remote.updates);
        !keys.iter().any(|k| ready.contains(k))
    });
    if gone {
        s.workspace.confirm_update = None;
    }
}

/// A computer was removed from this one: its row goes with it, and what it
/// last showed.
pub fn forget(s: &mut State, key: &str) {
    crate::mission::kept::forget(key);
    s.remote.updates.rows.remove(key);
    s.remote.updates.refreshing.remove(key);
    s.remote.updates.checked_at.remove(key);
}

pub(crate) fn reporter(s: &State) -> Report {
    let handle = s.rt.handle.clone();
    Arc::new(move |key: String, state: RowState| {
        handle.update(move |s, _| set_row(s, key, state));
    })
}

/// "Check for updates".
pub fn check(s: &mut State) {
    if s.fixture || s.remote.updates.busy() {
        return;
    }
    let Some(net) = super::net() else {
        return;
    };
    let Fleet {
        remotes: mut all,
        this_mac,
    } = machines(s);
    all.extend(this_mac);
    s.remote.updates.checking = true;
    s.remote.updates.failed_run = false;
    // A backend may have been updated since it could not download.
    s.remote.updates.no_download.clear();
    let report = reporter(s);
    let handle = s.rt.handle.clone();
    // Their CLIs' newest releases are looked up again with it.
    super::everything::read_all(s, true);
    let keys: Vec<String> = all.iter().map(|m| m.key().to_string()).collect();
    net.spawn(async move {
        check_all(all, report).await;
        handle.update(move |s, _| {
            s.remote.updates.checking = false;
            let now = Instant::now();
            for key in keys {
                s.remote.updates.checked_at.insert(key, now);
            }
        });
    });
}

// ── checking stale computers when "Update all" opens ─────────────────────

/// The new build a row offers, if any.
fn offered(row: Option<&RowState>) -> Option<&str> {
    match row {
        Some(RowState::Behind(p) | RowState::Downloaded(p)) => Some(p.to.as_str()),
        _ => None,
    }
}

/// Of `keys`, the computers worth checking again now (pure): one not
/// checked from here within [`FRESH_FOR`], or one that does not offer a
/// build another computer offers (it has not seen the new commit yet).
/// Skips one already being checked, one mid-download or update, and one
/// with updates turned off.
pub fn stale_keys(updates: &UpdatesState, keys: &[String], now: Instant) -> Vec<String> {
    let targets: HashSet<&str> = keys
        .iter()
        .filter_map(|k| offered(updates.rows.get(k)))
        .collect();
    keys.iter()
        .filter(|key| {
            if updates.refreshing.contains(*key) {
                return false;
            }
            let row = updates.rows.get(*key);
            if matches!(
                row,
                Some(
                    RowState::Checking
                        | RowState::Downloading(_)
                        | RowState::Updating(_)
                        | RowState::NotSetUp { .. }
                )
            ) {
                return false;
            }
            let old = updates
                .checked_at
                .get(*key)
                .is_none_or(|at| now.saturating_duration_since(*at) >= FRESH_FOR);
            let mine = offered(row);
            let lags = targets.iter().any(|t| Some(*t) != mine);
            old || lags
        })
        .cloned()
        .collect()
}

impl UpdatesState {
    /// Mark the stale ones of `keys` as being checked and answer them; a
    /// second call before they answer answers none of them again.
    pub fn begin_refresh(&mut self, keys: &[String], now: Instant) -> Vec<String> {
        let stale = stale_keys(self, keys, now);
        self.refreshing.extend(stale.iter().cloned());
        stale
    }

    /// `key`'s check for the dialog answered: the row it now shows, or
    /// `None` to leave it (unreachable, unchanged, or a run took over).
    pub fn refreshed(
        &mut self,
        key: &str,
        result: Result<&UpdateStatus, &UpdateCallError>,
        now: Instant,
    ) -> Option<RowState> {
        self.refreshing.remove(key);
        if self.busy() {
            return None;
        }
        if matches!(result, Ok(_) | Err(UpdateCallError::NotSetUp(_))) {
            self.checked_at.insert(key.to_string(), now);
        }
        from_poll(self.rows.get(key), result)
    }
}

pub(crate) type Checked = Arc<dyn Fn(String, Result<UpdateStatus, UpdateCallError>) + Send + Sync>;

/// Check each of `machines` at once, handing each answer to `done`.
/// Bounded by [`DIALOG_CHECK_TIMEOUT`] per peer so a sleeping computer
/// never stalls the Update button for minutes.
pub(crate) async fn check_each(machines: Vec<Arc<dyn Machine>>, done: Checked) {
    join_all(machines.into_iter().map(|m| {
        let done = done.clone();
        async move {
            let result = match tokio::time::timeout(DIALOG_CHECK_TIMEOUT, m.check()).await {
                Ok(r) => r,
                Err(_) => Err(UpdateCallError::Unreachable("check timed out".into())),
            };
            done(m.key().to_string(), result);
        }
    }))
    .await;
}

/// "Update all" opened: check again, in the background, every computer
/// whose answer is stale ([`stale_keys`]), so one that has not seen the
/// new commit yet catches up before Update is pressed. Never waits, and
/// never checks a computer twice at once.
pub fn check_stale(s: &mut State) {
    if s.fixture || s.remote.updates.busy() {
        return;
    }
    let Some(net) = super::net() else {
        return;
    };
    let keys: Vec<String> = super::everything::members(s)
        .into_iter()
        .map(|m| m.key)
        .collect();
    let stale = s.remote.updates.begin_refresh(&keys, Instant::now());
    if stale.is_empty() {
        return;
    }
    let Fleet { remotes, this_mac } = machines(s);
    let picked: Vec<Arc<dyn Machine>> = remotes
        .into_iter()
        .chain(this_mac)
        .filter(|m| stale.iter().any(|k| k == m.key()))
        .collect();
    let handle = s.rt.handle.clone();
    let done: Checked = Arc::new(move |key: String, result| {
        handle.update(move |s, _| {
            let now = Instant::now();
            if let Some(row) = s.remote.updates.refreshed(&key, result.as_ref(), now) {
                set_row(s, key, row);
            }
        });
    });
    net.spawn(check_each(picked, done));
}

/// The background refresh: read every computer's update status (no fetch
/// on this side; each backend keeps its own answer fresh) and change only
/// the rows that have something new to say.
pub fn poll(s: &mut State) {
    // An install this window did not run (another computer's "Update
    // all", `zlo update`) may have replaced its binary: reopen on it.
    crate::relaunch::offer(s);
    if s.fixture || s.remote.updates.busy() {
        return;
    }
    let Some(net) = super::net() else {
        return;
    };
    let Fleet {
        remotes: mut all,
        this_mac,
    } = machines(s);
    all.extend(this_mac);
    super::everything::read_all(s, false);
    let handle = s.rt.handle.clone();
    net.spawn(async move {
        join_all(all.into_iter().map(|m| {
            let handle = handle.clone();
            async move {
                let result = m.status().await;
                let key = m.key().to_string();
                // Most polls say nothing new: no view run, no redraw.
                handle.update_if(move |s, _| {
                    let u = &s.remote.updates;
                    if u.busy() {
                        return false;
                    }
                    match from_poll(u.rows.get(&key), result.as_ref()) {
                        Some(row) => {
                            set_row(s, key, row);
                            true
                        }
                        None => false,
                    }
                });
            }
        }))
        .await;
    });
}

/// "Turn on" for one computer: its backend turns self-update on from the
/// checkout it was built from, then checks.
pub fn enable(s: &mut State, key: &str) {
    if let Some((net, machine, report)) = one(s, key) {
        net.spawn(enable_one(machine, report));
    }
}

/// "Turn off" for one computer: it stops checking and is left out of
/// "Update all machines" until turned on again.
pub fn disable(s: &mut State, key: &str) {
    if let Some((net, machine, report)) = one(s, key) {
        net.spawn(disable_one(machine, report));
    }
}

/// The machine `key` names, with what a single-computer action needs.
fn one(
    s: &State,
    key: &str,
) -> Option<(&'static tokio::runtime::Runtime, Arc<dyn Machine>, Report)> {
    if s.fixture || s.remote.updates.updating || s.remote.updates.downloading {
        return None;
    }
    let net = super::net()?;
    let Fleet { remotes, this_mac } = machines(s);
    let machine = remotes
        .into_iter()
        .chain(this_mac)
        .find(|m| m.key() == key)?;
    Some((net, machine, reporter(s)))
}

/// Whether "Turn off" is offered on a row: updates are on there and
/// nothing is in flight.
pub fn can_turn_off(row: &RowState) -> bool {
    matches!(
        row,
        RowState::UpToDate
            | RowState::Behind(_)
            | RowState::Downloaded(_)
            | RowState::Updated(_)
            | RowState::LocalBuild(_)
    )
}

pub(crate) async fn disable_one(m: Arc<dyn Machine>, report: Report) {
    let key = m.key().to_string();
    let before = m.status().await;
    report(key.clone(), RowState::Checking);
    let row = match m.disable().await {
        Ok(status) => from_check(Ok(&status)),
        // A backend without the route: nothing changed there.
        Err(UpdateCallError::TooOld) => match before {
            Ok(status) => from_check(Ok(&status)),
            Err(e) => RowState::Failed(e.to_string()),
        },
        Err(e) => RowState::Failed(e.to_string()),
    };
    report(key, row);
}

pub(crate) async fn enable_one(m: Arc<dyn Machine>, report: Report) {
    let key = m.key().to_string();
    report(key.clone(), RowState::Checking);
    let row = match m.enable().await {
        // On now: see whether anything is waiting.
        Ok(_) => from_check(m.check().await.as_ref()),
        Err(UpdateCallError::TooOld) => RowState::NotSetUp { can_enable: false },
        Err(e) => RowState::Failed(e.to_string()),
    };
    report(key, row);
}

impl UpdatesState {
    /// A check, download or update started here is going.
    pub fn busy(&self) -> bool {
        self.checking || self.downloading || self.updating || self.fleet_run
    }
}

/// How long "Update downloaded" stays up.
const TOAST_FOR: Duration = Duration::from_secs(8);

/// The computers that can download an update: behind, on a backend that
/// knows the download route (as far as ZLO has seen), others first.
pub fn waiting_keys(updates: &UpdatesState) -> Vec<String> {
    keys_where(updates, |key, row| {
        matches!(row, RowState::Behind(_)) && !updates.no_download.contains(key)
    })
}

/// The computers "restart to install" runs: those with a downloaded build,
/// and those behind on a backend too old to download (updated in one go),
/// the others by key, This Mac last (the order an update runs them in).
pub fn installable_keys(updates: &UpdatesState) -> Vec<String> {
    keys_where(updates, |key, _| install_job(updates, key).is_some())
}

fn keys_where(updates: &UpdatesState, keep: impl Fn(&str, &RowState) -> bool) -> Vec<String> {
    let mut keys: Vec<String> = updates
        .rows
        .iter()
        .filter(|(key, row)| keep(key, row))
        .map(|(key, _)| key.clone())
        .collect();
    keys.sort_by_key(|key| (key == THIS_MAC, key.clone()));
    keys
}

/// The footer's press with an update waiting: download it on every
/// computer that is behind, all at once, installing nothing. When it is
/// done, "Update downloaded" shows and the button turns into "restart to
/// install".
pub fn download_waiting(s: &mut State) {
    if s.fixture || s.remote.updates.busy() {
        return;
    }
    let Some(net) = super::net() else {
        return;
    };
    let keys = waiting_keys(&s.remote.updates);
    let Fleet {
        remotes: mut all,
        this_mac,
    } = machines(s);
    all.extend(this_mac);
    all.retain(|m| keys.iter().any(|k| k == m.key()));
    if all.is_empty() {
        return;
    }
    s.remote.updates.downloading = true;
    s.remote.updates.failed_run = false;
    let report = reporter(s);
    let handle = s.rt.handle.clone();
    net.spawn(async move {
        let too_old = download_all(all, report, Timing::default()).await;
        handle.update(move |s, tx| {
            // The end of a download the person started: the button's turn
            // to "Restart to update" may move.
            tx.animated();
            let u = &mut s.remote.updates;
            u.downloading = false;
            u.no_download.extend(too_old);
            u.failed_run = keys
                .iter()
                .any(|k| matches!(u.rows.get(k), Some(RowState::Failed(_))));
            let downloaded = keys
                .iter()
                .any(|k| matches!(u.rows.get(k), Some(RowState::Downloaded(_))));
            if downloaded {
                u.downloaded_toast = true;
                crate::jobs::after(s, TOAST_FOR, |s, _| {
                    s.remote.updates.downloaded_toast = false;
                });
            }
        });
    });
}

/// The restart dialog's "Restart and install": exactly the computers it
/// listed, never one whose download finished after the dialog drew. A
/// downloaded build is installed; a backend too old to download updates in
/// one go.
pub fn install_keys(s: &mut State, keys: Vec<String>) {
    let tasks: HashMap<String, Task> = keys
        .iter()
        .filter_map(|key| Some((key.clone(), install_job(&s.remote.updates, key)?)))
        .collect();
    run_update(s, move |key| tasks.get(key).cloned());
}

/// What "restart to install" runs on `key` now, from its current row (the
/// dialog lists exactly the computers this names a job for): a download is
/// installed; a computer behind on a backend too old to download updates in
/// one go; anything else is left alone. An install names the downloaded
/// commit the dialog shows, and the backend refuses any other.
pub fn install_job(updates: &UpdatesState, key: &str) -> Option<Task> {
    match updates.rows.get(key)? {
        RowState::Downloaded(p) => Some(Task {
            job: UpdateJob::Install,
            expect: UpdateCommit::new(p.to.clone()).ok(),
        }),
        RowState::Behind(_) if updates.no_download.contains(key) => Some(UpdateJob::Update.into()),
        _ => None,
    }
}

/// [`run_update`] for "update everything"'s last step (This Mac's install).
pub(crate) fn run_update_with(s: &mut State, job_for: impl Fn(&str) -> Option<Task>) {
    run_update(s, job_for);
}

/// Start `job_for` on each computer it names a job for (the others are
/// left alone): the others in parallel, This Mac last.
fn run_update(s: &mut State, job_for: impl Fn(&str) -> Option<Task>) {
    if s.fixture || s.remote.updates.updating || s.remote.updates.downloading {
        return;
    }
    let Some(net) = super::net() else {
        return;
    };
    let Fleet { remotes, this_mac } = machines(s);
    let with_job = |m: Arc<dyn Machine>| job_for(m.key()).map(|job| (m, job));
    let remotes: Vec<_> = remotes.into_iter().filter_map(with_job).collect();
    let this_mac = this_mac.and_then(with_job);
    let keys: Vec<String> = remotes
        .iter()
        .chain(this_mac.iter())
        .map(|(m, _)| m.key().to_string())
        .collect();
    if keys.is_empty() {
        return;
    }
    s.remote.updates.updating = true;
    s.remote.updates.failed_run = false;
    let report = reporter(s);
    let handle = s.rt.handle.clone();
    net.spawn(async move {
        update_all(remotes, this_mac, report, Timing::default()).await;
        handle.update(move |s, tx| {
            let u = &mut s.remote.updates;
            u.updating = false;
            u.failed_run = keys
                .iter()
                .any(|k| matches!(u.rows.get(k), Some(RowState::Failed(_))));
            // Linux: the install replaced this window's binary too, and
            // nothing else reopens it (`relaunch.rs`).
            if installed_here(&keys, u) && crate::relaunch::arm() {
                tracing::info!("updated; reopening ZLO on the new build");
                crate::workspace::keys::quit(s, tx);
            }
        });
    });
}

/// This computer was part of the run and its install went through.
pub fn installed_here(keys: &[String], updates: &UpdatesState) -> bool {
    keys.iter().any(|k| k == THIS_MAC)
        && matches!(updates.rows.get(THIS_MAC), Some(RowState::Updated(_)))
}

#[cfg(test)]
mod tests {
    use zlo_client::self_update::{BuildInfo, UpdateRun};

    use super::*;

    fn at(min: u32) -> DateTime<Utc> {
        use chrono::TimeZone;
        Utc.with_ymd_and_hms(2026, 11, 8, 21, min, 0).unwrap()
    }

    fn status(state: UpdateRunState, started: Option<u32>, message: &str) -> UpdateStatus {
        UpdateStatus {
            method: UpdateMethod::Source,
            current: BuildInfo {
                version: "1.2.0".into(),
                commit: None,
            },
            available: None,
            last_run: UpdateRun {
                state,
                id: None,
                job: UpdateJob::Update,
                started_at: started.map(at),
                finished_at: None,
                message: Some(message.into()),
                log_tail: String::new(),
            },
            can_enable: false,
            staged: None,
            local_changes: 0,
        }
    }

    #[test]
    fn check_rows() {
        let mut behind = status(UpdateRunState::Idle, None, "");
        behind.available = Some(AvailableUpdate {
            commit: "b".repeat(40),
            behind: 3,
            subjects: vec![],
            checked_at: at(0),
        });
        assert_eq!(from_check(Ok(&behind)), RowState::behind(3));
        assert_eq!(
            from_check(Ok(&status(UpdateRunState::Succeeded, Some(0), "x"))),
            RowState::UpToDate
        );
        let mut off = status(UpdateRunState::Idle, None, "");
        off.method = UpdateMethod::None;
        assert_eq!(
            from_check(Ok(&off)),
            RowState::NotSetUp { can_enable: false }
        );
        off.can_enable = true;
        assert_eq!(
            from_check(Ok(&off)),
            RowState::NotSetUp { can_enable: true }
        );
        assert_eq!(
            from_check(Err(&UpdateCallError::NotSetUp("add [update]".into()))),
            RowState::NotSetUp { can_enable: false }
        );
        assert_eq!(
            from_check(Err(&UpdateCallError::Refused(
                "The checkout has local changes".into()
            ))),
            RowState::Failed("The checkout has local changes".into())
        );
        assert_eq!(RowState::behind(1).label(), "Update available · 1 change");
        assert_eq!(RowState::behind(4).label(), "Update available · 4 changes");
        // Built from work the update source lacks: calm, and nothing to
        // download or install (it could only fail or take that work away).
        let mut local = status(UpdateRunState::Idle, None, "");
        local.local_changes = 9;
        let row = from_check(Ok(&local));
        assert_eq!(row, RowState::LocalBuild(9));
        assert!(
            row.label()
                .starts_with("Built here with 9 changes of its own")
        );
        let mut u = UpdatesState::default();
        u.rows.insert(THIS_MAC.into(), row);
        assert!(waiting_keys(&u).is_empty() && installable_keys(&u).is_empty());
        assert_eq!(
            RowState::NotSetUp { can_enable: true }.label(),
            "Updates are off"
        );
        assert_eq!(
            RowState::Failed("dirty".into()).label(),
            "Update failed: dirty"
        );
    }

    fn behind(n: u32) -> UpdateStatus {
        let mut status = status(UpdateRunState::Idle, None, "");
        status.available = Some(AvailableUpdate {
            commit: "b".repeat(40),
            behind: n,
            subjects: vec![],
            checked_at: at(0),
        });
        status
    }

    #[test]
    fn the_background_read_only_changes_rows_with_something_new() {
        // Nothing shown yet: the first read fills the row.
        assert_eq!(from_poll(None, Ok(&behind(2))), Some(RowState::behind(2)));
        // The same answer again changes nothing (no repaint).
        assert_eq!(from_poll(Some(&RowState::behind(2)), Ok(&behind(2))), None);
        assert_eq!(
            from_poll(Some(&RowState::behind(2)), Ok(&behind(3))),
            Some(RowState::behind(3))
        );
        // Asleep or offline: the row keeps what it last said.
        let asleep = UpdateCallError::Unreachable("no route".into());
        assert_eq!(from_poll(Some(&RowState::behind(2)), Err(&asleep)), None);
        assert_eq!(from_poll(None, Err(&asleep)), None);
        // Why the last update failed stays until something else happens there.
        let mut failed = behind(2);
        failed.last_run.state = UpdateRunState::Failed;
        assert_eq!(
            from_poll(Some(&RowState::Failed("dirty".into())), Ok(&failed)),
            None
        );
        assert_eq!(
            from_poll(Some(&RowState::Failed("dirty".into())), Ok(&behind(2))),
            Some(RowState::behind(2)),
            "a newer check replaces an old failure"
        );
        // "Updated" stays until there is a newer update.
        let done = status(UpdateRunState::Succeeded, Some(1), "Updated to b");
        assert_eq!(
            from_poll(Some(&RowState::Updated("Updated to b".into())), Ok(&done)),
            None
        );
        let mut newer = behind(1);
        newer.last_run.state = UpdateRunState::Succeeded;
        assert_eq!(
            from_poll(Some(&RowState::Updated("Updated to b".into())), Ok(&newer)),
            Some(RowState::behind(1))
        );

        let mut u = UpdatesState::default();
        assert_eq!(waiting(&u), 0);
        u.rows.insert("a".into(), RowState::behind(2));
        u.rows.insert("b".into(), RowState::UpToDate);
        u.rows.insert("c".into(), RowState::behind(1));
        assert_eq!(waiting(&u), 2);
    }

    #[tokio::test]
    async fn turn_off_reads_as_off_and_an_old_backend_keeps_its_row() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (report, seen) = recorder();
        let studio = Arc::new(Fake {
            key: "studio".into(),
            log: log.clone(),
            start: Ok(behind(4)),
            download: None,
            statuses: Mutex::new(vec![Ok(behind(4))]),
            enabled: Ok(status(UpdateRunState::Idle, None, "")),
        });
        disable_one(studio, report.clone()).await;
        assert_eq!(
            last(&seen.lock().unwrap(), "studio"),
            RowState::NotSetUp { can_enable: true },
            "off, and Turn on is offered again"
        );
        assert!(log.lock().unwrap().contains(&"disable:studio".to_string()));
        // Predates the route: still on there, so the row says what it is.
        let old = Fake::machine("old", &log, Ok(behind(2)), vec![Ok(behind(2))]);
        disable_one(old, report).await;
        assert_eq!(last(&seen.lock().unwrap(), "old"), RowState::behind(2));
        // Offered only where updates are on and nothing is in flight.
        assert!(can_turn_off(&RowState::behind(2)));
        assert!(!can_turn_off(&RowState::NotSetUp { can_enable: true }));
        assert!(!can_turn_off(&RowState::Updating(String::new())));
        assert!(!can_turn_off(&RowState::Checking));
    }

    #[tokio::test]
    async fn turn_on_enables_then_checks_and_an_old_backend_keeps_the_hint() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let studio = Arc::new(Fake {
            key: "studio".into(),
            log: log.clone(),
            start: Ok(behind(4)),
            download: None,
            statuses: Mutex::new(vec![Ok(behind(4))]),
            enabled: Ok(status(UpdateRunState::Idle, None, "")),
        });
        let (report, seen) = recorder();
        enable_one(studio, report.clone()).await;
        assert_eq!(*log.lock().unwrap(), vec!["enable:studio", "check:studio"]);
        assert_eq!(last(&seen.lock().unwrap(), "studio"), RowState::behind(4));

        // A backend from before the enable route.
        let old = Fake::machine("old", &log, Ok(behind(1)), vec![Ok(behind(1))]);
        enable_one(old, report).await;
        assert_eq!(
            last(&seen.lock().unwrap(), "old"),
            RowState::NotSetUp { can_enable: false }
        );
    }

    #[test]
    fn polls_ignore_the_previous_job_and_end_on_ours() {
        let since = Since::at(at(10));
        assert_eq!(
            after_poll(
                UpdateJob::Update,
                &since,
                &status(UpdateRunState::Succeeded, Some(1), "old")
            ),
            Poll::Continue(RowState::Updating("Starting".into())),
            "an earlier job's success is not ours"
        );
        assert_eq!(
            after_poll(
                UpdateJob::Update,
                &since,
                &status(UpdateRunState::Running, Some(10), "Building")
            ),
            Poll::Continue(RowState::Updating("Building".into()))
        );
        assert_eq!(
            after_poll(
                UpdateJob::Update,
                &since,
                &status(UpdateRunState::Succeeded, Some(11), "Updated to b")
            ),
            Poll::Done(RowState::Updated("Updated to b".into()))
        );
        assert_eq!(
            after_poll(
                UpdateJob::Update,
                &since,
                &status(UpdateRunState::Failed, Some(11), "dirty")
            ),
            Poll::Done(RowState::Failed("dirty".into()))
        );
    }

    /// Scripted machine: `start` answers, then `status` answers in turn
    /// (the last one repeats). Every call goes into the shared log.
    struct Fake {
        key: String,
        log: Arc<Mutex<Vec<String>>>,
        start: Result<UpdateStatus, UpdateCallError>,
        /// What the download route answers (`None`: the backend predates it).
        download: Option<Result<UpdateStatus, UpdateCallError>>,
        statuses: Mutex<Vec<Result<UpdateStatus, UpdateCallError>>>,
        /// What "Turn on" answers.
        enabled: Result<UpdateStatus, UpdateCallError>,
    }

    impl Fake {
        fn machine(
            key: &str,
            log: &Arc<Mutex<Vec<String>>>,
            start: Result<UpdateStatus, UpdateCallError>,
            statuses: Vec<Result<UpdateStatus, UpdateCallError>>,
        ) -> Arc<dyn Machine> {
            Arc::new(Self {
                key: key.into(),
                log: log.clone(),
                start,
                download: None,
                statuses: Mutex::new(statuses),
                enabled: Err(UpdateCallError::TooOld),
            })
        }

        fn note(&self, what: &str) {
            self.log
                .lock()
                .unwrap()
                .push(format!("{what}:{}", self.key));
        }
    }

    impl Machine for Fake {
        fn key(&self) -> &str {
            &self.key
        }

        fn start(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
            self.note("start");
            let answer = self.start.clone();
            Box::pin(async move { answer })
        }

        fn download(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
            self.note("download");
            let answer = self
                .download
                .clone()
                .unwrap_or(Err(UpdateCallError::TooOld));
            Box::pin(async move { answer })
        }

        fn install(
            &self,
            expect: Option<UpdateCommit>,
        ) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
            self.note("install");
            if let Some(expect) = expect {
                self.note(&format!("expect={}", short(expect.as_str())));
            }
            let answer = self.start.clone();
            Box::pin(async move { answer })
        }

        fn status(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
            let mut q = self.statuses.lock().unwrap();
            let answer = if q.len() > 1 {
                q.remove(0)
            } else {
                q[0].clone()
            };
            if let Ok(s) = &answer
                && s.last_run.state != UpdateRunState::Running
            {
                self.note("done");
            }
            Box::pin(async move { answer })
        }

        fn check(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
            self.note("check");
            let answer = self.start.clone();
            Box::pin(async move { answer })
        }

        fn enable(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
            self.note("enable");
            let answer = self.enabled.clone();
            Box::pin(async move { answer })
        }

        fn disable(&self) -> BoxFuture<'_, Result<UpdateStatus, UpdateCallError>> {
            self.note("disable");
            // The same shape of answer as enable: off, or too old.
            let answer = self.enabled.clone().map(|mut status| {
                status.method = UpdateMethod::None;
                status.can_enable = true;
                status
            });
            Box::pin(async move { answer })
        }
    }

    type Seen = Arc<Mutex<Vec<(String, RowState)>>>;

    fn recorder() -> (Report, Seen) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        (
            Arc::new(move |k: String, s: RowState| sink.lock().unwrap().push((k, s))),
            seen,
        )
    }

    fn fast() -> Timing {
        Timing {
            poll_every: Duration::from_millis(1),
            give_up_after: Duration::from_secs(5),
        }
    }

    fn last(seen: &[(String, RowState)], key: &str) -> RowState {
        seen.iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, s)| s.clone())
            .expect("reported")
    }

    #[tokio::test]
    async fn remotes_update_in_parallel_and_this_mac_goes_last() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let running = |m| Ok(status(UpdateRunState::Running, Some(m), "Building"));
        let studio = Fake::machine(
            "studio",
            &log,
            running(10),
            vec![
                running(10),
                Err(UpdateCallError::Unreachable("restarting".into())),
                Ok(status(
                    UpdateRunState::Succeeded,
                    Some(10),
                    "Updated to b; ZLO restarted.",
                )),
            ],
        );
        let mini = Fake::machine(
            "mini",
            &log,
            running(10),
            vec![Ok(status(
                UpdateRunState::Failed,
                Some(10),
                "The checkout has local changes",
            ))],
        );
        let off = Fake::machine(
            "off",
            &log,
            Err(UpdateCallError::NotSetUp("add [update]".into())),
            vec![],
        );
        let mac = Fake::machine(
            THIS_MAC,
            &log,
            running(12),
            vec![Ok(status(
                UpdateRunState::Succeeded,
                Some(12),
                "Updated to b; ZLO reopened.",
            ))],
        );
        let (report, seen) = recorder();
        let whole = |m| (m, Task::from(UpdateJob::Update));
        update_all(
            vec![whole(studio), whole(mini), whole(off)],
            Some(whole(mac)),
            report,
            fast(),
        )
        .await;

        let log = log.lock().unwrap().clone();
        let mac_start = log
            .iter()
            .position(|e| e == "start:this-mac")
            .expect("mac started");
        for remote in ["studio", "mini", "off"] {
            let started = log
                .iter()
                .position(|e| *e == format!("start:{remote}"))
                .expect("started");
            assert!(
                started < mac_start,
                "{remote} starts before This Mac: {log:?}"
            );
        }
        for remote in ["studio", "mini"] {
            let done = log
                .iter()
                .position(|e| *e == format!("done:{remote}"))
                .expect("finished");
            assert!(
                done < mac_start,
                "{remote} finishes before This Mac starts: {log:?}"
            );
        }
        assert_eq!(
            log[..3],
            ["start:studio", "start:mini", "start:off"],
            "all at once"
        );

        let seen = seen.lock().unwrap().clone();
        assert!(
            seen.contains(&(
                "studio".into(),
                RowState::Updating("Restarting; waiting for it to answer".into())
            )),
            "the restart is ridden out"
        );
        assert_eq!(
            last(&seen, "studio"),
            RowState::Updated("Updated to b; ZLO restarted.".into())
        );
        assert_eq!(
            last(&seen, "mini"),
            RowState::Failed("The checkout has local changes".into())
        );
        assert_eq!(last(&seen, "off"), RowState::NotSetUp { can_enable: false });
        assert_eq!(
            last(&seen, THIS_MAC),
            RowState::Updated("Updated to b; ZLO reopened.".into())
        );
    }

    fn staged(n: u32, commit: &str) -> UpdateStatus {
        let mut status = behind(n);
        status.staged = Some(StagedUpdate {
            commit: commit.into(),
            staged_at: at(1),
        });
        status
    }

    #[test]
    fn a_download_reads_as_downloading_then_downloaded() {
        // Running a download job: downloading, not updating.
        let mut running = status(UpdateRunState::Running, Some(1), "Building b");
        running.last_run.job = UpdateJob::Download;
        assert_eq!(
            from_check(Ok(&running)),
            RowState::Downloading("Building b".into())
        );
        running.last_run.job = UpdateJob::Install;
        assert_eq!(
            from_check(Ok(&running)),
            RowState::Updating("Building b".into())
        );
        // Downloaded wins over behind, and keeps what the check said when
        // it is the same commit.
        let tip = "b".repeat(40);
        assert_eq!(
            from_check(Ok(&staged(3, &tip))),
            RowState::Downloaded(Pending {
                behind: 3,
                from: None,
                to: tip.clone(),
                subjects: vec![],
            })
        );
        // Newer commits upstream since the download: the download's own
        // range is unknown, so no list.
        let older = "c".repeat(40);
        assert!(matches!(
            from_check(Ok(&staged(5, &older))),
            RowState::Downloaded(Pending { behind: 0, ref to, .. }) if *to == older
        ));
        assert_eq!(
            RowState::Downloaded(Pending {
                behind: 1,
                from: None,
                to: tip,
                subjects: vec![]
            })
            .label(),
            "Update downloaded · restart to install"
        );

        // A download job's end reads the machine again.
        let mut done = staged(3, &"b".repeat(40));
        done.last_run = status(UpdateRunState::Succeeded, Some(10), "Downloaded").last_run;
        done.last_run.job = UpdateJob::Download;
        assert!(matches!(
            after_poll(UpdateJob::Download, &Since::at(at(10)), &done),
            Poll::Done(RowState::Downloaded(_))
        ));
        let mut building = status(UpdateRunState::Running, Some(10), "Building");
        building.last_run.job = UpdateJob::Download;
        assert_eq!(
            after_poll(UpdateJob::Download, &Since::at(at(10)), &building),
            Poll::Continue(RowState::Downloading("Building".into()))
        );
    }

    #[tokio::test]
    async fn download_all_builds_everywhere_and_names_backends_too_old_for_it() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut running = status(UpdateRunState::Running, Some(10), "Building");
        running.last_run.job = UpdateJob::Download;
        let mut done = staged(2, &"b".repeat(40));
        done.last_run = status(UpdateRunState::Succeeded, Some(10), "Downloaded").last_run;
        done.last_run.job = UpdateJob::Download;
        let studio = Arc::new(Fake {
            key: "studio".into(),
            log: log.clone(),
            start: Ok(behind(2)),
            download: Some(Ok(running.clone())),
            statuses: Mutex::new(vec![
                Ok(running),
                Err(UpdateCallError::Unreachable("blip".into())),
                Ok(done),
            ]),
            enabled: Err(UpdateCallError::TooOld),
        });
        let old = Fake::machine("old", &log, Ok(behind(2)), vec![Ok(behind(2))]);
        let (report, seen) = recorder();
        let too_old = download_all(vec![studio, old], report, fast()).await;
        assert_eq!(too_old, vec!["old".to_string()]);
        let seen = seen.lock().unwrap().clone();
        assert!(matches!(last(&seen, "studio"), RowState::Downloaded(_)));
        assert!(
            !seen.iter().any(|(k, _)| k == "old"),
            "a backend too old to download keeps its row: {seen:?}"
        );
        assert!(
            !seen.iter().any(|(_, r)| matches!(r, RowState::Updating(_))),
            "a download never reads as an update or restart: {seen:?}"
        );
        let log = log.lock().unwrap().clone();
        assert!(
            !log.iter()
                .any(|e| e.starts_with("start:") || e.starts_with("install:")),
            "nothing installed: {log:?}"
        );

        // What the footer offers next: install studio's download, and
        // update the old backend in one go.
        let mut u = UpdatesState::default();
        u.rows.insert("studio".into(), last(&seen, "studio"));
        u.rows.insert("old".into(), RowState::behind(2));
        u.rows.insert(THIS_MAC.into(), RowState::behind(1));
        u.no_download.extend(too_old);
        assert_eq!(waiting_keys(&u), vec![THIS_MAC.to_string()]);
        assert_eq!(
            installable_keys(&u),
            vec!["old".to_string(), "studio".to_string()]
        );
    }

    /// The MacBook case, from the computer that presses the button: the
    /// download succeeds there, yet its backend still says "behind" (it
    /// outlived an install and does not offer the download). Pressing
    /// "Get update" again would loop; the install step updates it in one go.
    #[tokio::test]
    async fn a_download_that_leaves_a_computer_behind_updates_it_in_one_go() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut running = status(UpdateRunState::Running, Some(10), "Building");
        running.last_run.job = UpdateJob::Download;
        let mut done = behind(4);
        done.last_run = status(UpdateRunState::Succeeded, Some(10), "Downloaded").last_run;
        done.last_run.job = UpdateJob::Download;
        let mac = Arc::new(Fake {
            key: "macbook".into(),
            log: log.clone(),
            start: Ok(behind(4)),
            download: Some(Ok(running)),
            statuses: Mutex::new(vec![Ok(done)]),
            enabled: Err(UpdateCallError::TooOld),
        });
        let (report, seen) = recorder();
        let one_go = download_all(vec![mac], report, fast()).await;
        assert_eq!(one_go, vec!["macbook".to_string()]);
        let row = last(&seen.lock().unwrap(), "macbook");
        assert_eq!(row, RowState::behind(4));

        let mut u = UpdatesState::default();
        u.rows.insert("macbook".into(), row);
        u.no_download.extend(one_go);
        assert!(waiting_keys(&u).is_empty(), "not offered to download again");
        assert_eq!(installable_keys(&u), vec!["macbook".to_string()]);
        assert_eq!(install_job(&u, "macbook"), Some(UpdateJob::Update.into()));
        // A download that ends downloaded, up to date or failed is not one.
        assert!(!still_behind(Some(&RowState::downloaded(4))));
        assert!(!still_behind(Some(&RowState::UpToDate)));
        assert!(!still_behind(Some(&RowState::Failed("x".into()))));
        assert!(!still_behind(None));
    }

    #[tokio::test]
    async fn install_runs_the_download_others_first_this_mac_last() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut ok = status(UpdateRunState::Succeeded, Some(12), "Updated to b");
        ok.last_run.job = UpdateJob::Install;
        let studio = Fake::machine("studio", &log, Ok(ok.clone()), vec![Ok(ok.clone())]);
        let mac = Fake::machine(THIS_MAC, &log, Ok(ok.clone()), vec![Ok(ok)]);
        let (report, seen) = recorder();
        update_all(
            vec![(studio, UpdateJob::Install.into())],
            Some((
                mac,
                Task {
                    job: UpdateJob::Install,
                    expect: UpdateCommit::new("b".repeat(40)).ok(),
                },
            )),
            report,
            fast(),
        )
        .await;
        let log = log.lock().unwrap().clone();
        assert_eq!(log.first().map(String::as_str), Some("install:studio"));
        assert!(log.contains(&"install:this-mac".to_string()));
        assert!(
            log.contains(&"expect=bbbbbbb:this-mac".to_string()),
            "the confirmed commit rides the install: {log:?}"
        );
        assert!(!log.iter().any(|e| e.starts_with("start:")), "{log:?}");
        assert_eq!(
            last(&seen.lock().unwrap(), THIS_MAC),
            RowState::Updated("Updated to b".into())
        );
    }

    #[tokio::test]
    async fn an_install_that_meets_another_clients_download_never_reads_as_updated() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut theirs = status(UpdateRunState::Running, Some(20), "Building c");
        theirs.last_run.job = UpdateJob::Download;
        let mut done = theirs.clone();
        done.last_run.state = UpdateRunState::Succeeded;
        // Install is refused (their download holds the lock).
        let studio = Fake::machine(
            "studio",
            &log,
            Err(UpdateCallError::Running),
            vec![Ok(theirs), Ok(done.clone())],
        );
        let (report, seen) = recorder();
        update_all(
            vec![(studio, UpdateJob::Install.into())],
            None,
            report,
            fast(),
        )
        .await;
        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            last(&seen, "studio"),
            RowState::Downloading("Building c".into()),
            "says what is happening there: {seen:?}"
        );
        assert!(
            !seen.iter().any(|(_, r)| matches!(r, RowState::Updated(_))),
            "{seen:?}"
        );
        // And a poll that finds another kind of job after ours stops there.
        assert!(matches!(
            after_poll(UpdateJob::Install, &Since::at(at(10)), &done),
            Poll::Done(RowState::Failed(_))
        ));
    }

    #[test]
    fn a_poll_follows_its_own_job_by_id() {
        let mut mine = status(UpdateRunState::Running, Some(10), "Building");
        mine.last_run.job = UpdateJob::Download;
        mine.last_run.id = Some("mine".into());
        let since = Since::of(&mine);
        assert_eq!(
            after_poll(UpdateJob::Download, &since, &mine),
            Poll::Continue(RowState::Downloading("Building".into()))
        );
        // Ours ended between two reads and another client's download
        // began: same kind, later start, but not ours.
        let mut theirs = mine.clone();
        theirs.last_run.id = Some("theirs".into());
        theirs.last_run.started_at = Some(at(12));
        theirs.last_run.state = UpdateRunState::Succeeded;
        assert!(matches!(
            after_poll(UpdateJob::Download, &since, &theirs),
            Poll::Done(RowState::Failed(_))
        ));
        // An older backend names no job: the start time decides.
        theirs.last_run.id = None;
        assert!(matches!(
            after_poll(UpdateJob::Download, &since, &theirs),
            Poll::Done(_)
        ));
    }

    #[test]
    fn the_window_reopens_only_after_this_computers_own_install_went_through() {
        let mut u = UpdatesState::default();
        u.rows
            .insert(THIS_MAC.into(), RowState::Updated("Updated to b".into()));
        u.rows
            .insert("studio".into(), RowState::Updated("Updated to b".into()));
        let mine = vec![THIS_MAC.to_string()];
        assert!(installed_here(&mine, &u));
        // Only another computer was installed: this window stays.
        assert!(!installed_here(&["studio".to_string()], &u));
        // This computer's install failed: it stays and shows why.
        u.rows
            .insert(THIS_MAC.into(), RowState::Failed("dirty".into()));
        assert!(!installed_here(&mine, &u));
    }

    #[test]
    fn the_install_dispatches_from_the_current_row() {
        let mut u = UpdatesState::default();
        u.rows.insert("a".into(), RowState::downloaded(2));
        u.rows.insert("b".into(), RowState::behind(2));
        u.rows.insert("c".into(), RowState::behind(2));
        u.no_download.extend(["a".to_string(), "c".to_string()]);
        // A download wins over an old "too old to download" note (the
        // backend was updated since); a plain behind row is not installed.
        assert_eq!(
            install_job(&u, "a"),
            Some(Task {
                job: UpdateJob::Install,
                expect: UpdateCommit::new("b".repeat(40)).ok(),
            }),
            "the install names the commit the dialog shows"
        );
        assert_eq!(install_job(&u, "b"), None);
        assert_eq!(install_job(&u, "c"), Some(UpdateJob::Update.into()));
        assert_eq!(install_job(&u, "gone"), None);
        assert_eq!(installable_keys(&u), vec!["a".to_string(), "c".to_string()]);
    }

    #[tokio::test]
    async fn an_update_already_running_is_watched_not_restarted() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let busy = Fake::machine(
            "studio",
            &log,
            Err(UpdateCallError::Running),
            vec![
                Ok(status(UpdateRunState::Running, Some(5), "Building")),
                Ok(status(UpdateRunState::Succeeded, Some(5), "Updated")),
            ],
        );
        let (report, seen) = recorder();
        update_all(vec![(busy, UpdateJob::Update.into())], None, report, fast()).await;
        assert_eq!(
            last(&seen.lock().unwrap(), "studio"),
            RowState::Updated("Updated".into())
        );
    }

    #[tokio::test]
    async fn a_machine_that_never_comes_back_fails_after_the_deadline() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let gone = Fake::machine(
            "studio",
            &log,
            Ok(status(UpdateRunState::Running, Some(1), "Building")),
            vec![Err(UpdateCallError::Unreachable("down".into()))],
        );
        let (report, seen) = recorder();
        update_all(
            vec![(gone, UpdateJob::Update.into())],
            None,
            report,
            Timing {
                poll_every: Duration::from_millis(1),
                give_up_after: Duration::from_millis(20),
            },
        )
        .await;
        assert!(matches!(
            last(&seen.lock().unwrap(), "studio"),
            RowState::Failed(why) if why.contains("no answer or progress")
        ));
    }

    /// A cold build that runs past the stall window still ends with its
    /// real outcome: each read showing our job running moves the deadline.
    #[tokio::test]
    async fn a_long_build_that_keeps_running_outlives_the_stall_window() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let running = || Ok(status(UpdateRunState::Running, Some(1), "Building"));
        let mut statuses: Vec<_> = (0..40).map(|_| running()).collect();
        statuses.push(Ok(status(UpdateRunState::Succeeded, Some(1), "Updated")));
        let slow = Fake::machine("fedora", &log, running(), statuses);
        let (report, seen) = recorder();
        update_all(
            vec![(slow, UpdateJob::Update.into())],
            None,
            report,
            Timing {
                poll_every: Duration::from_millis(2),
                // 40 reads × 2 ms is well past this.
                give_up_after: Duration::from_millis(30),
            },
        )
        .await;
        assert_eq!(
            last(&seen.lock().unwrap(), "fedora"),
            RowState::Updated("Updated".into())
        );
    }

    /// A computer that comes back from its install on a newer protocol is
    /// still the one being updated; another machine on its address is not.
    #[test]
    fn update_routes_match_the_computer_not_its_protocol() {
        use zlo_client::environment_access::{
            ENVIRONMENT_PROTOCOL_VERSION, EnvironmentDescriptor, PairingMethod,
        };
        let d = |id: &str, protocol: u32| EnvironmentDescriptor {
            environment_id: id.into(),
            label: "Fedora".into(),
            server_version: "0.41.0".into(),
            protocol_version: protocol,
            pairing: vec![PairingMethod::OneTimeCode],
            tailnet_url: None,
            build_commit: None,
            self_update: true,
            addresses: Vec::new(),
            peer_links: false,
            device: Default::default(),
        };
        let v = ENVIRONMENT_PROTOCOL_VERSION;
        assert!(same_computer(&d("env-fedora", v), "env-fedora", "Fedora").is_ok());
        assert!(same_computer(&d("env-fedora", v + 1), "env-fedora", "Fedora").is_ok());
        assert!(
            same_computer(
                &d("env-fedora", v.saturating_sub(1)),
                "env-fedora",
                "Fedora"
            )
            .is_ok()
        );
        assert!(matches!(
            same_computer(&d("env-other", v), "env-fedora", "Fedora"),
            Err(DescriptorProblem::DifferentMachine { .. })
        ));
    }

    #[test]
    fn only_our_running_job_counts_as_progress() {
        let since = Since::at(at(5));
        let running = status(UpdateRunState::Running, Some(5), "Building");
        assert!(progressing(UpdateJob::Update, &since, &running));
        // The previous job's record, a finished run, another kind of job.
        assert!(!progressing(
            UpdateJob::Update,
            &since,
            &status(UpdateRunState::Running, Some(4), "Building")
        ));
        assert!(!progressing(
            UpdateJob::Update,
            &since,
            &status(UpdateRunState::Succeeded, Some(5), "x")
        ));
        assert!(!progressing(UpdateJob::Download, &since, &running));
    }

    #[tokio::test]
    async fn check_all_reports_every_machine() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut behind = status(UpdateRunState::Idle, None, "");
        behind.available = Some(AvailableUpdate {
            commit: "b".repeat(40),
            behind: 2,
            subjects: vec![],
            checked_at: at(0),
        });
        let a = Fake::machine("a", &log, Ok(behind), vec![]);
        let b = Fake::machine(
            "b",
            &log,
            Err(UpdateCallError::NotSetUp("x".into())),
            vec![],
        );
        let (report, seen) = recorder();
        check_all(vec![a, b], report).await;
        let seen = seen.lock().unwrap().clone();
        assert_eq!(last(&seen, "a"), RowState::behind(2));
        assert_eq!(last(&seen, "b"), RowState::NotSetUp { can_enable: false });
        assert!(seen.contains(&("a".into(), RowState::Checking)));
    }
}
