//! "Update everything": every computer's ZLO and every computer's
//! coding-agent CLIs in one confirmed run, after t3code's update-everything
//! (`apps/web/src/components/sidebar/updateEverything*.ts`).
//!
//! The plan ([`plan`]) is one row per computer: its ZLO step (download then
//! install, install what is downloaded, or a whole update on a backend too
//! old to download), the CLIs it updates, how many of its threads run, and
//! why anything there is skipped. Nothing runs before the dialog listing it
//! is confirmed.
//!
//! A run ([`start`]):
//! 1. on every computer at once, updates its CLIs (each backend waits for
//!    the turns running on a CLI before replacing it) while ZLO's new build
//!    downloads there;
//! 2. installs each other computer's build as soon as its own CLIs and
//!    download are done (it restarts its backend);
//! 3. once every other computer is done, counts down five seconds ("Later"
//!    keeps the download for the button's "Update ready") and installs This
//!    Mac's build last: ZLO quits and reopens on it, and says how the run
//!    ended once it is back. When another computer failed, nothing counts
//!    down: the run holds This Mac's install ([`Phase::Held`]) and offers
//!    "Retry" (the failed computers, then This Mac) and "Restart anyway",
//!    so a restart never takes the failure and its Retry with it.
//!
//! While it runs, the sidebar's update button is the run's capsule ("2 of 3
//! updated", the slowest computer after three minutes, "Retry" for the ones
//! that failed); its card lists every computer's step.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::join_all;
use serde::{Deserialize, Serialize};
use zlo_client::cli_update_calls::CliCallError;
use zlo_client::cli_updates::{CliAgentId, CliUpdatePhase, CliUpdatesView};
use zlo_client::environments::THIS_MAC;
use zlo_client::self_update::{UpdateCommit, UpdateJob};

use super::updates::{self, Machine, Pending, RowState, Task, Timing, UpdatesState};
use crate::state::State;

/// How long the run waits before This Mac restarts ("Later" stops it).
pub const RESTART_COUNTDOWN: Duration = Duration::from_secs(5);
/// A step taking this long shows in the capsule as the slow one.
pub const SLOW_AFTER: Duration = Duration::from_secs(3 * 60);
/// How long a saved outcome is still worth telling after ZLO reopens.
const SAVED_FOR: Duration = Duration::from_secs(10 * 60);
/// Longest wait for one CLI update (a backend waits for running turns).
const CLI_GIVE_UP_AFTER: Duration = Duration::from_secs(60 * 60);

// ── each computer's CLIs ─────────────────────────────────────────────────

/// What a computer last said about its CLIs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliRead {
    Known(CliUpdatesView),
    /// Its ZLO predates CLI updates.
    TooOld,
    /// This Mac's token is not an operator's there.
    Forbidden,
}

/// The fleet's CLI answers and the run, kept in `State`.
#[derive(Default)]
pub struct EverythingState {
    /// Per computer key.
    pub clis: HashMap<String, CliRead>,
    /// The confirm dialog is open.
    pub confirming: bool,
    /// The dialog's "not updated" list is open.
    pub skipped_open: bool,
    pub run: Option<Run>,
    /// The last run's outcome, shown as a toast.
    pub outcome: Option<Outcome>,
}

/// A status read as a CLI answer, or `None` to keep the last one (asleep,
/// offline, a blip).
pub fn read_of(result: Result<CliUpdatesView, CliCallError>) -> Option<CliRead> {
    match result {
        Ok(view) => Some(CliRead::Known(view)),
        Err(CliCallError::TooOld) => Some(CliRead::TooOld),
        Err(CliCallError::Forbidden) => Some(CliRead::Forbidden),
        Err(_) => None,
    }
}

/// Record `key`'s CLI answer, unless that computer is gone.
pub(crate) fn set_clis(s: &mut State, key: String, read: CliRead) {
    if key == THIS_MAC && s.remote.app_only {
        return;
    }
    if key != THIS_MAC && !super::saved(s).iter().any(|e| e.environment_id == key) {
        return;
    }
    s.remote.everything.clis.insert(key, read);
}

// ── the plan ─────────────────────────────────────────────────────────────

/// What a run does to one computer's ZLO.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZloStep {
    /// Download the new build, then install it.
    Download(Pending),
    /// Install the build already downloaded.
    Install(Pending),
    /// A backend too old to download: a whole update at the install step.
    OneGo(Pending),
}

impl ZloStep {
    pub fn pending(&self) -> &Pending {
        match self {
            Self::Download(p) | Self::Install(p) | Self::OneGo(p) => p,
        }
    }
}

/// One CLI a run updates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedCli {
    pub id: CliAgentId,
    pub label: String,
    pub from: Option<String>,
    pub to: Option<String>,
    /// Threads running on this CLI there now: its update waits for them.
    pub running: u32,
}

/// One computer in the plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRow {
    pub key: String,
    pub label: String,
    pub zlo: Option<ZloStep>,
    pub clis: Vec<PlannedCli>,
    /// Why something there is not updated (one line each).
    pub skipped: Vec<String>,
    /// Threads running there now.
    pub running: usize,
}

impl PlanRow {
    pub fn updates_anything(&self) -> bool {
        self.zlo.is_some() || !self.clis.is_empty()
    }

    pub fn is_this_mac(&self) -> bool {
        self.key == THIS_MAC
    }
}

/// The whole plan: the other computers first, This Mac last.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub rows: Vec<PlanRow>,
}

impl Plan {
    pub fn has_updates(&self) -> bool {
        self.rows.iter().any(PlanRow::updates_anything)
    }

    pub fn updating(&self) -> impl Iterator<Item = &PlanRow> {
        self.rows.iter().filter(|r| r.updates_anything())
    }

    pub fn skipped(&self) -> impl Iterator<Item = (&PlanRow, &String)> {
        self.rows
            .iter()
            .flat_map(|r| r.skipped.iter().map(move |why| (r, why)))
    }

    /// CLI updates in the run, counted per computer.
    pub fn cli_count(&self) -> usize {
        self.rows.iter().map(|r| r.clis.len()).sum()
    }

    /// Whether This Mac's own ZLO is in it (ZLO restarts at the end).
    pub fn restarts_this_mac(&self) -> bool {
        self.rows.iter().any(|r| r.is_this_mac() && r.zlo.is_some())
    }

    /// Whether the plan is more than This Mac's own ZLO update: then the
    /// footer's press confirms the whole plan instead of downloading.
    pub fn is_more_than_this_mac(&self) -> bool {
        self.rows
            .iter()
            .any(|r| (!r.is_this_mac() && r.updates_anything()) || !r.clis.is_empty())
            || (self.restarts_this_mac() && self.skipped().next().is_some())
    }

    /// The line naming what a run updates ("Update this Mac, 2 computers
    /// and 3 CLIs"); `None` when it updates nothing.
    pub fn summary(&self, done: bool) -> Option<String> {
        let this_mac = self.restarts_this_mac();
        let others = self
            .rows
            .iter()
            .filter(|r| !r.is_this_mac() && r.zlo.is_some())
            .count();
        sentence(
            if done { "Updated" } else { "Update" },
            this_mac,
            others,
            self.cli_count(),
        )
    }
}

/// "Update this computer, 2 computers and 3 CLIs", in every combination.
pub fn sentence(verb: &str, this_mac: bool, computers: usize, clis: usize) -> Option<String> {
    let mut parts = Vec::new();
    if this_mac {
        parts.push("this computer".to_string());
    }
    if computers > 0 {
        parts.push(count(computers, "computer"));
    }
    if clis > 0 {
        parts.push(count(clis, "CLI"));
    }
    let list = match parts.as_slice() {
        [] => return None,
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    Some(format!("{verb} {list}"))
}

pub fn count(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// One computer as the plan sees it: key and name, in run order.
pub struct Member {
    pub key: String,
    pub label: String,
}

/// The plan for `members` from what each computer last said.
pub fn plan(
    members: &[Member],
    updates: &UpdatesState,
    clis: &HashMap<String, CliRead>,
    running: &HashMap<String, usize>,
) -> Plan {
    let mut rows = Vec::new();
    for member in members {
        let mut skipped = Vec::new();
        let zlo = match updates.rows.get(&member.key) {
            Some(RowState::Behind(p)) if updates.no_download.contains(&member.key) => {
                Some(ZloStep::OneGo(p.clone()))
            }
            Some(RowState::Behind(p)) => Some(ZloStep::Download(p.clone())),
            Some(RowState::Downloaded(p)) => Some(ZloStep::Install(p.clone())),
            Some(RowState::NotSetUp { .. }) => {
                skipped.push("ZLO updates are off there".into());
                None
            }
            Some(RowState::LocalBuild(n)) => {
                skipped.push(format!(
                    "ZLO there was built with {} of its own",
                    updates::changes(*n)
                ));
                None
            }
            Some(RowState::Failed(why)) => {
                skipped.push(format!("ZLO's last update failed: {why}"));
                None
            }
            Some(RowState::Downloading(_) | RowState::Updating(_)) => {
                skipped.push("ZLO is already updating there".into());
                None
            }
            Some(RowState::Checking | RowState::UpToDate | RowState::Updated(_)) => None,
            None => {
                skipped.push("not reachable".into());
                None
            }
        };
        let mut planned = Vec::new();
        match clis.get(&member.key) {
            Some(CliRead::Known(view)) => {
                for agent in &view.agents {
                    if agent.offers_update() {
                        planned.push(PlannedCli {
                            id: agent.agent.clone(),
                            label: agent.label.clone(),
                            from: agent.version.clone(),
                            to: agent.latest.clone(),
                            running: agent.running_threads,
                        });
                    } else if agent.state == zlo_client::cli_updates::CliVersionState::Behind {
                        let why = if let Some(blocked) = &agent.blocked_reason {
                            blocked.clone()
                        } else if agent
                            .update
                            .as_ref()
                            .is_some_and(|run| run.phase.is_active())
                        {
                            "already updating".into()
                        } else {
                            agent
                                .manual_reason
                                .clone()
                                .unwrap_or_else(|| "update it where it came from".into()) // silent-ok: a manual install always carries its reason; this words one that does not
                        };
                        skipped.push(format!("{}: {why}", agent.label));
                    }
                }
            }
            Some(CliRead::TooOld) => {
                skipped.push("its ZLO is too old to update CLIs".into());
            }
            Some(CliRead::Forbidden) => {
                skipped.push("CLIs: only its operator can update them".into());
            }
            // Not read yet: the row's own state says whether it answers.
            None => {}
        }
        // An unreachable computer is one line, not one per part.
        if skipped.iter().any(|s| s == "not reachable") {
            skipped.retain(|s| s == "not reachable");
        }
        let row = PlanRow {
            key: member.key.clone(),
            label: member.label.clone(),
            zlo,
            clis: planned,
            skipped,
            running: running.get(&member.key).copied().unwrap_or(0),
        };
        if row.updates_anything() || !row.skipped.is_empty() {
            rows.push(row);
        }
    }
    // This Mac last: it restarts ZLO itself.
    rows.sort_by_key(|r| r.is_this_mac());
    Plan { rows }
}

/// The computers of `s`, in run order (This Mac last).
pub fn members(s: &State) -> Vec<Member> {
    let mut out: Vec<Member> = super::saved(s)
        .iter()
        .map(|env| Member {
            key: env.environment_id.clone(),
            label: env.label.clone(),
        })
        .collect();
    if !s.remote.app_only {
        out.push(Member {
            key: THIS_MAC.into(),
            label: crate::system::this_computer_label(),
        });
    }
    out
}

/// The plan from what `s` knows now.
pub fn plan_of(s: &State) -> Plan {
    plan(
        &members(s),
        &s.remote.updates,
        &s.remote.everything.clis,
        &crate::workspace::inbox::merged::running_by_computer(s),
    )
}

// ── the run ──────────────────────────────────────────────────────────────

/// Where one computer is in a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MachineStatus {
    /// Its CLIs are updating.
    Clis,
    /// ZLO's new build is downloading there.
    Downloading,
    /// Waiting for its turn (This Mac: until the others are done).
    Waiting,
    /// Installing; its backend restarts.
    Installing,
    Done,
    Failed,
}

impl MachineStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Clis => "updating CLIs",
            Self::Downloading => "downloading",
            Self::Waiting => "waiting",
            Self::Installing => "restarting",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    pub fn active(&self) -> bool {
        !matches!(self, Self::Done | Self::Failed | Self::Waiting)
    }

    pub fn settled(&self) -> bool {
        matches!(self, Self::Done | Self::Failed)
    }
}

/// One computer in a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunMachine {
    pub key: String,
    pub label: String,
    /// What it was asked to do (kept for Retry).
    pub plan: PlanRow,
    pub status: MachineStatus,
    pub since: Instant,
    /// What went wrong, one line each.
    pub failures: Vec<String>,
    /// CLIs updated there so far.
    pub clis_updated: usize,
    /// Its ZLO was installed.
    pub zlo_updated: bool,
}

/// The run's phase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The computers are updating.
    Running,
    /// Every other computer is done: This Mac restarts at `at`.
    Countdown { at: Instant },
    /// Every other computer settled but one failed: This Mac's install
    /// (`task`) waits for "Retry" or "Restart anyway", never a countdown.
    Held { task: Task },
    /// This Mac's install is under way: ZLO quits and reopens.
    Installing,
    /// Over; the rows say how.
    Finished,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub phase: Phase,
    pub machines: Vec<RunMachine>,
    /// Bumped by every phase change; a countdown from an older one does
    /// nothing.
    pub generation: u64,
}

impl Run {
    pub fn machine(&mut self, key: &str) -> Option<&mut RunMachine> {
        self.machines.iter_mut().find(|m| m.key == key)
    }

    /// The other computers have all settled.
    pub fn others_settled(&self) -> bool {
        self.machines
            .iter()
            .filter(|m| m.key != THIS_MAC)
            .all(|m| m.status.settled())
    }

    /// Another computer than This Mac failed.
    pub fn others_failed(&self) -> bool {
        self.machines
            .iter()
            .any(|m| m.key != THIS_MAC && m.status == MachineStatus::Failed)
    }

    pub fn done(&self) -> usize {
        self.machines
            .iter()
            .filter(|m| m.status == MachineStatus::Done)
            .count()
    }

    pub fn failed(&self) -> Vec<&RunMachine> {
        self.machines
            .iter()
            .filter(|m| m.status == MachineStatus::Failed)
            .collect()
    }

    /// Nothing is running any more.
    pub fn settled(&self) -> bool {
        self.machines.iter().all(|m| m.status.settled())
    }
}

/// What the capsule says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capsule {
    pub tone: Tone,
    pub label: String,
    /// The slow computer's step and how long it has taken.
    pub slow: Option<(String, String)>,
    pub action: Option<CapsuleAction>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Default,
    Slow,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapsuleAction {
    /// Keep This Mac's download for later.
    Later,
    Retry,
    /// Install This Mac's held build although another computer failed.
    RestartAnyway,
    Dismiss,
}

/// `5m`, `1h 3m`, `<1m`.
pub fn elapsed(d: Duration) -> String {
    let minutes = d.as_secs() / 60;
    match minutes {
        0 => "<1m".into(),
        m if m < 60 => format!("{m}m"),
        m => format!("{}h {}m", m / 60, m % 60),
    }
}

/// The capsule for `run` at `now` (t3code's `describeUpdateCapsule`).
pub fn capsule(run: &Run, now: Instant) -> Capsule {
    match run.phase {
        Phase::Countdown { at } => {
            let seconds = at.saturating_duration_since(now).as_secs_f32().ceil() as u64;
            return Capsule {
                tone: Tone::Default,
                label: format!("Restart in {seconds}s"),
                slow: None,
                action: Some(CapsuleAction::Later),
            };
        }
        Phase::Installing => {
            return Capsule {
                tone: Tone::Default,
                label: "Restarting…".into(),
                slow: None,
                action: None,
            };
        }
        Phase::Held { .. } => {
            let failed = run.failed();
            let label = match failed.as_slice() {
                [one] => format!("{} failed", one.label),
                many => format!("{} failed", many.len()),
            };
            return Capsule {
                tone: Tone::Failed,
                label,
                slow: None,
                action: Some(CapsuleAction::Retry),
            };
        }
        Phase::Running | Phase::Finished => {}
    }
    let total = run.machines.len();
    let slowest = run
        .machines
        .iter()
        .filter(|m| m.status.active())
        .min_by_key(|m| m.since);
    if let Some(slow) = slowest
        && now.saturating_duration_since(slow.since) >= SLOW_AFTER
    {
        return Capsule {
            tone: Tone::Slow,
            label: slow.label.clone(),
            slow: Some((
                slow.status.label().to_string(),
                elapsed(now.saturating_duration_since(slow.since)),
            )),
            action: None,
        };
    }
    if !run.settled() {
        return Capsule {
            tone: Tone::Default,
            label: format!("{} of {total} updated", run.done()),
            slow: None,
            action: None,
        };
    }
    let failed = run.failed();
    match failed.as_slice() {
        [] => Capsule {
            tone: Tone::Default,
            label: format!("{} of {total} updated", run.done()),
            slow: None,
            action: Some(CapsuleAction::Dismiss),
        },
        [one] => Capsule {
            tone: Tone::Failed,
            label: format!("{} failed", one.label),
            slow: None,
            action: Some(CapsuleAction::Retry),
        },
        many => Capsule {
            tone: Tone::Failed,
            label: format!("{} failed", many.len()),
            slow: None,
            action: Some(CapsuleAction::Retry),
        },
    }
}

/// How a run ended, for the toast.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub this_mac: bool,
    pub computers: usize,
    pub clis: usize,
    pub failures: Vec<String>,
}

impl Outcome {
    pub fn of(run: &Run) -> Self {
        Self {
            this_mac: run
                .machines
                .iter()
                .any(|m| m.key == THIS_MAC && m.zlo_updated),
            computers: run
                .machines
                .iter()
                .filter(|m| m.key != THIS_MAC && m.zlo_updated)
                .count(),
            clis: run.machines.iter().map(|m| m.clis_updated).sum(),
            failures: run
                .machines
                .iter()
                .flat_map(|m| m.failures.iter().map(move |f| format!("{}: {f}", m.label)))
                .collect(),
        }
    }

    /// The toast's title ("Updated 2 computers and 3 CLIs", or "Update
    /// failed" when nothing went through).
    pub fn title(&self) -> String {
        sentence("Updated", self.this_mac, self.computers, self.clis)
            .unwrap_or_else(|| "Update failed".into()) // silent-ok: nothing updated is the failure title
    }

    pub fn failed(&self) -> bool {
        !self.failures.is_empty()
    }
}

// ── running it ───────────────────────────────────────────────────────────

/// Applies a change to the run in `State` (or a test's copy).
pub(crate) type Note = Arc<dyn Fn(Box<dyn FnOnce(&mut Run) + Send>) + Send + Sync>;

/// One computer's part of a run.
pub(crate) struct Part {
    pub machine: Arc<dyn Machine>,
    pub row: PlanRow,
}

/// Run every part: CLIs and downloads at once everywhere, each other
/// computer's install after its own, This Mac's install left to the caller
/// (it restarts ZLO). Answers This Mac's install task, when it has one
/// ready.
pub(crate) async fn run_parts(
    parts: Vec<Part>,
    report_row: updates::Report,
    note: Note,
    timing: Timing,
) -> Option<Task> {
    let outcomes = join_all(parts.into_iter().map(|part| {
        let report_row = report_row.clone();
        let note = note.clone();
        async move {
            let key = part.row.key.clone();
            let this_mac = key == THIS_MAC;
            let task = run_part(&part, report_row.clone(), note.clone(), timing).await;
            match task {
                // The others install now; This Mac waits for them.
                Some(task) if !this_mac => {
                    install(&part, task, report_row, note.clone(), timing).await;
                    None
                }
                Some(task) => Some(task),
                None => None,
            }
        }
    }))
    .await;
    outcomes.into_iter().flatten().next()
}

/// Install `task` on a computer other than This Mac and settle it.
async fn install(part: &Part, task: Task, report_row: updates::Report, note: Note, timing: Timing) {
    let key = part.row.key.clone();
    let say = |status: MachineStatus| {
        let key = key.clone();
        note(Box::new(move |run| {
            if let Some(m) = run.machine(&key) {
                m.status = status;
                m.since = Instant::now();
            }
        }));
    };
    say(MachineStatus::Installing);
    let (capture, seen) = capturing(report_row);
    updates::run_one(part.machine.clone(), task, capture, timing).await;
    let last = last_row(&seen);
    let failure = match last {
        Some(RowState::Updated(_) | RowState::UpToDate) => None,
        Some(RowState::Failed(why)) => Some(format!("ZLO: {why}")),
        Some(other) => Some(format!("ZLO: {}", other.label())),
        None => Some("ZLO: no answer".into()),
    };
    let key = part.row.key.clone();
    note(Box::new(move |run| {
        if let Some(m) = run.machine(&key) {
            match failure {
                None => m.zlo_updated = true,
                Some(why) => m.failures.push(why),
            }
            m.status = if m.failures.is_empty() {
                MachineStatus::Done
            } else {
                MachineStatus::Failed
            };
            m.since = Instant::now();
        }
    }));
}

/// The last row `report` reported, kept.
type Seen = Arc<std::sync::Mutex<Option<RowState>>>;

/// `report`, also keeping the last row it was given.
fn capturing(report: updates::Report) -> (updates::Report, Seen) {
    let seen: Seen = Arc::new(std::sync::Mutex::new(None));
    let keep = seen.clone();
    let capture = Arc::new(move |key: String, row: RowState| {
        *keep.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(row.clone());
        report(key, row);
    }) as updates::Report;
    (capture, seen)
}

fn last_row(seen: &Seen) -> Option<RowState> {
    seen.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// One computer's CLIs and download. Answers its install task once its
/// build is ready (or a whole update for an old backend); settles it as
/// done or failed when there is nothing left to install.
async fn run_part(
    part: &Part,
    report_row: updates::Report,
    note: Note,
    timing: Timing,
) -> Option<Task> {
    let key = part.row.key.clone();
    let m = part.machine.clone();
    let set = {
        let note = note.clone();
        let key = key.clone();
        move |change: Box<dyn FnOnce(&mut RunMachine) + Send>| {
            let key = key.clone();
            note(Box::new(move |run| {
                if let Some(machine) = run.machine(&key) {
                    change(machine);
                }
            }));
        }
    };
    let clis = async {
        if part.row.clis.is_empty() {
            return Vec::new();
        }
        update_clis(m.clone(), &part.row.clis, timing).await
    };
    let download = async {
        match &part.row.zlo {
            Some(ZloStep::Download(_)) => {
                let (capture, seen) = capturing(report_row.clone());
                let too_old =
                    updates::run_one(m.clone(), UpdateJob::Download.into(), capture, timing).await;
                if too_old {
                    return Ok(Some(Task::from(UpdateJob::Update)));
                }
                // What this download ended on: never an older staged build
                // that a failed download left in place.
                match last_row(&seen) {
                    Some(RowState::Downloaded(p)) => Ok(Some(Task {
                        job: UpdateJob::Install,
                        expect: UpdateCommit::new(p.to).ok(),
                    })),
                    // Nothing to build after all (already current).
                    Some(RowState::UpToDate) => Ok(None),
                    // Downloaded, but its backend does not offer it
                    // (`updates::still_behind`): in one go.
                    Some(RowState::Behind(_)) => Ok(Some(Task::from(UpdateJob::Update))),
                    Some(RowState::Failed(why)) => Err(why),
                    Some(other) => Err(other.label().to_string()),
                    None => Err("no answer".into()),
                }
            }
            Some(ZloStep::Install(p)) => Ok(Some(Task {
                job: UpdateJob::Install,
                expect: UpdateCommit::new(p.to.clone()).ok(),
            })),
            Some(ZloStep::OneGo(_)) => Ok(Some(Task::from(UpdateJob::Update))),
            None => Ok(None),
        }
    };
    let (cli_results, task) = futures::join!(clis, download);
    let mut failures = Vec::new();
    let mut updated = 0;
    for (label, result) in cli_results {
        match result {
            Ok(()) => updated += 1,
            Err(why) => failures.push(format!("{label}: {why}")),
        }
    }
    let task = match task {
        Ok(task) => task,
        Err(why) => {
            failures.push(format!("ZLO: {why}"));
            None
        }
    };
    let settles = task.is_none();
    let is_this_mac = key == THIS_MAC;
    set(Box::new(move |machine| {
        machine.clis_updated += updated;
        machine.failures.extend(failures);
        machine.since = Instant::now();
        machine.status = if settles {
            if machine.failures.is_empty() {
                MachineStatus::Done
            } else {
                MachineStatus::Failed
            }
        } else if is_this_mac {
            MachineStatus::Waiting
        } else {
            MachineStatus::Installing
        };
    }));
    task
}

/// Update `clis` on `m` and follow each run to its end: `(label, outcome)`.
pub(crate) async fn update_clis(
    m: Arc<dyn Machine>,
    clis: &[PlannedCli],
    timing: Timing,
) -> Vec<(String, Result<(), String>)> {
    let mut followed: Vec<(PlannedCli, Option<String>)> = Vec::new();
    let mut out = Vec::new();
    for cli in clis {
        match m.cli_start(cli.id.clone()).await {
            Ok(view) => followed.push((cli.clone(), run_id(&view, &cli.id))),
            // Someone already updates it: follow that run.
            Err(CliCallError::Refused { code, .. }) if code == "cli_update_running" => {
                let id = m.cli_status().await.ok().and_then(|v| run_id(&v, &cli.id));
                followed.push((cli.clone(), id));
            }
            Err(e) => out.push((cli.label.clone(), Err(e.to_string()))),
        }
    }
    let deadline = tokio::time::Instant::now() + CLI_GIVE_UP_AFTER;
    while !followed.is_empty() {
        tokio::time::sleep(timing.poll_every).await;
        let view = match m.cli_status().await {
            Ok(view) => view,
            Err(CliCallError::Unauthorized) => {
                for (cli, _) in followed.drain(..) {
                    out.push((cli.label, Err(CliCallError::Unauthorized.to_string())));
                }
                break;
            }
            // Asleep or a blip: ask again.
            Err(_) => {
                if tokio::time::Instant::now() >= deadline {
                    break;
                }
                continue;
            }
        };
        followed.retain(|(cli, id)| {
            let Some(agent) = view.agents.iter().find(|a| a.agent == cli.id) else {
                out.push((cli.label.clone(), Err("no longer installed there".into())));
                return false;
            };
            let Some(run) = &agent.update else {
                out.push((
                    cli.label.clone(),
                    Err("its update was lost (the backend restarted?)".into()),
                ));
                return false;
            };
            if id.as_ref().is_some_and(|id| *id != run.id) {
                out.push((
                    cli.label.clone(),
                    Err("another update of it started".into()),
                ));
                return false;
            }
            match run.phase {
                CliUpdatePhase::Queued | CliUpdatePhase::Running => true,
                CliUpdatePhase::Succeeded => {
                    out.push((cli.label.clone(), Ok(())));
                    false
                }
                CliUpdatePhase::Unchanged | CliUpdatePhase::Failed => {
                    out.push((cli.label.clone(), Err(run.message.clone())));
                    false
                }
            }
        });
        if tokio::time::Instant::now() >= deadline {
            break;
        }
    }
    for (cli, _) in followed {
        out.push((
            cli.label,
            Err(format!(
                "no outcome after {} minutes",
                CLI_GIVE_UP_AFTER.as_secs() / 60
            )),
        ));
    }
    out
}

fn run_id(view: &CliUpdatesView, agent: &CliAgentId) -> Option<String> {
    view.agents
        .iter()
        .find(|a| a.agent == *agent)
        .and_then(|a| a.update.as_ref())
        .map(|run| run.id.clone())
}

// ── the run in State ─────────────────────────────────────────────────────

pub(crate) fn new_machine(row: &PlanRow) -> RunMachine {
    RunMachine {
        key: row.key.clone(),
        label: row.label.clone(),
        plan: row.clone(),
        status: if !row.clis.is_empty() {
            MachineStatus::Clis
        } else if matches!(row.zlo, Some(ZloStep::Download(_))) {
            MachineStatus::Downloading
        } else if row.is_this_mac() {
            MachineStatus::Waiting
        } else {
            MachineStatus::Installing
        },
        since: Instant::now(),
        failures: Vec::new(),
        clis_updated: 0,
        zlo_updated: false,
    }
}

/// Whether a run started here is going (or waiting to restart This Mac).
pub fn running(s: &State) -> bool {
    s.remote
        .everything
        .run
        .as_ref()
        .is_some_and(|run| !matches!(run.phase, Phase::Finished | Phase::Held { .. }))
}

/// The confirm dialog's "Update": run `rows` (the plan the dialog showed).
pub fn start(s: &mut State, rows: Vec<PlanRow>) {
    if s.fixture || running(s) || s.remote.updates.busy() {
        return;
    }
    let Some(net) = super::net() else {
        return;
    };
    let rows: Vec<PlanRow> = rows.into_iter().filter(PlanRow::updates_anything).collect();
    if rows.is_empty() {
        return;
    }
    let fleet = updates::machines(s);
    let mut parts = Vec::new();
    for row in &rows {
        let machine = fleet
            .remotes
            .iter()
            .chain(fleet.this_mac.iter())
            .find(|m| m.key() == row.key)
            .cloned();
        if let Some(machine) = machine {
            parts.push(Part {
                machine,
                row: row.clone(),
            });
        }
    }
    let previous = s.remote.everything.run.take();
    let generation = previous.map_or(1, |r| r.generation + 1);
    s.remote.everything.run = Some(Run {
        phase: Phase::Running,
        machines: parts.iter().map(|p| new_machine(&p.row)).collect(),
        generation,
    });
    s.remote.everything.outcome = None;
    s.remote.updates.fleet_run = true;
    s.remote.updates.failed_run = false;
    let report_row = updates::reporter(s);
    let handle = s.rt.handle.clone();
    let note_handle = handle.clone();
    let note: Note = Arc::new(move |change| {
        note_handle.update(move |s, _| {
            if let Some(run) = &mut s.remote.everything.run {
                change(run);
            }
        });
    });
    // The capsule's minutes and slow computer move without any event.
    redraw_while_running(s, generation);
    net.spawn(async move {
        let this_mac = run_parts(parts, report_row, note, Timing::default()).await;
        handle.update(move |s, tx| {
            // The end of a run the person started: the capsule may move.
            tx.animated();
            after_parts(s, this_mac);
        });
    });
}

/// Every part has run: count down to This Mac's install, or finish.
fn after_parts(s: &mut State, this_mac: Option<Task>) {
    // `fleet_run` stays set through the countdown and This Mac's install:
    // nothing else may start an update meanwhile. `finish` clears it.
    let Some(run) = &mut s.remote.everything.run else {
        s.remote.updates.fleet_run = false;
        return;
    };
    match next_step(run, this_mac) {
        NextStep::Hold(task) => {
            // Nothing runs while it waits: the person decides.
            run.generation += 1;
            run.phase = Phase::Held { task };
            s.remote.updates.fleet_run = false;
            s.remote.updates.failed_run = true;
        }
        NextStep::Countdown(task) => {
            run.generation += 1;
            run.phase = Phase::Countdown {
                at: Instant::now() + RESTART_COUNTDOWN,
            };
            let generation = run.generation;
            crate::jobs::after(s, RESTART_COUNTDOWN, move |s, tx| {
                tx.animated();
                restart_this_mac(s, generation, task);
            });
            // The countdown's seconds.
            tick(s, generation);
        }
        NextStep::Finish => finish(s),
    }
}

/// What follows the parts of a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NextStep {
    /// Every other computer went through: count down to This Mac's install.
    Countdown(Task),
    /// Another computer failed: hold This Mac's install for the person.
    Hold(Task),
    Finish,
}

pub(crate) fn next_step(run: &Run, this_mac: Option<Task>) -> NextStep {
    match this_mac {
        Some(task) if run.others_settled() && run.others_failed() => NextStep::Hold(task),
        Some(task) if run.others_settled() => NextStep::Countdown(task),
        _ => NextStep::Finish,
    }
}

/// Redraw every 30 seconds while run `generation` is running.
fn redraw_while_running(s: &State, generation: u64) {
    crate::jobs::after_if(s, Duration::from_secs(30), move |s, _| {
        let running = s
            .remote
            .everything
            .run
            .as_ref()
            .is_some_and(|r| r.generation == generation && r.phase == Phase::Running);
        if running {
            redraw_while_running(s, generation);
        }
        running
    });
}

/// Redraw the countdown each second while it lasts.
fn tick(s: &State, generation: u64) {
    crate::jobs::after_if(s, Duration::from_secs(1), move |s, _| {
        let counting = s.remote.everything.run.as_ref().is_some_and(|r| {
            r.generation == generation && matches!(r.phase, Phase::Countdown { .. })
        });
        if counting {
            tick(s, generation);
        }
        counting
    });
}

/// The countdown ran out: install This Mac's build (ZLO restarts). The
/// outcome so far is saved, so the relaunched ZLO can tell it.
fn restart_this_mac(s: &mut State, generation: u64, task: Task) {
    let Some(run) = &mut s.remote.everything.run else {
        return;
    };
    if run.generation != generation || !matches!(run.phase, Phase::Countdown { .. }) {
        return;
    }
    install_this_mac(s, task);
}

/// Install This Mac's build now (ZLO restarts), saving the outcome so far.
fn install_this_mac(s: &mut State, task: Task) {
    let Some(run) = &mut s.remote.everything.run else {
        return;
    };
    run.phase = Phase::Installing;
    if let Some(m) = run.machine(THIS_MAC) {
        m.status = MachineStatus::Installing;
        m.since = Instant::now();
        // Assumed for the saved outcome; a failed install clears it.
        m.zlo_updated = true;
    }
    let outcome = Outcome::of(run);
    save_outcome(s, &outcome);
    let job_for = move |key: &str| (key == THIS_MAC).then(|| task.clone());
    updates::run_update_with(s, job_for);
    watch_install(s);
}

/// While This Mac installs: a failure (ZLO did not restart) ends the run
/// with it, and the saved outcome is dropped.
fn watch_install(s: &State) {
    crate::jobs::after_if(s, Duration::from_secs(2), |s, tx| {
        let installing = s
            .remote
            .everything
            .run
            .as_ref()
            .is_some_and(|r| r.phase == Phase::Installing);
        if !installing {
            return false;
        }
        if s.remote.updates.updating {
            watch_install(s);
            return false;
        }
        // Still here after the install: it did not restart ZLO.
        let why = match s.remote.updates.rows.get(THIS_MAC) {
            Some(RowState::Failed(why)) => why.clone(),
            _ => "ZLO did not restart".into(),
        };
        clear_saved_outcome(s);
        if let Some(run) = &mut s.remote.everything.run
            && let Some(m) = run.machine(THIS_MAC)
        {
            m.zlo_updated = false;
            m.failures.push(format!("ZLO: {why}"));
            m.status = MachineStatus::Failed;
        }
        tx.animated();
        finish(s);
        true
    });
}

/// "Restart anyway": install This Mac's held build although another
/// computer failed. Its failure is in the saved outcome the relaunched ZLO
/// tells.
pub fn restart_anyway(s: &mut State) {
    if s.remote.updates.busy() {
        return;
    }
    let Some(run) = &mut s.remote.everything.run else {
        return;
    };
    let Phase::Held { task } = &run.phase else {
        return;
    };
    let task = task.clone();
    run.generation += 1;
    s.remote.updates.fleet_run = true;
    install_this_mac(s, task);
}

/// "Later": keep This Mac's download; the button offers it again.
pub fn later(s: &mut State) {
    let Some(run) = &mut s.remote.everything.run else {
        return;
    };
    if !matches!(run.phase, Phase::Countdown { .. } | Phase::Held { .. }) {
        return;
    }
    run.generation += 1;
    if let Some(m) = run.machine(THIS_MAC) {
        // Its CLIs may have failed before the countdown.
        m.status = if m.failures.is_empty() {
            MachineStatus::Done
        } else {
            MachineStatus::Failed
        };
    }
    finish(s);
}

/// The run is over: tell how it went, and keep failed rows for Retry.
fn finish(s: &mut State) {
    s.remote.updates.fleet_run = false;
    let Some(run) = &mut s.remote.everything.run else {
        return;
    };
    run.phase = Phase::Finished;
    let outcome = Outcome::of(run);
    let failed = outcome.failed();
    let anything = outcome.this_mac || outcome.computers > 0 || outcome.clis > 0;
    s.remote.updates.failed_run = failed;
    if failed || anything {
        show_outcome(s, outcome);
    }
    // A run with nothing left to retry closes by itself.
    if !failed {
        s.remote.everything.run = None;
    }
    // What each computer says now (CLIs updated, builds installed).
    refresh(s);
}

/// Retry the computers that failed, from what they say now. A run that
/// holds This Mac's install retries the failed computers with This Mac's
/// install last, so it counts down once they went through.
pub fn retry(s: &mut State) {
    let Some(run) = &s.remote.everything.run else {
        return;
    };
    if !matches!(run.phase, Phase::Finished | Phase::Held { .. }) {
        return;
    }
    let now = plan_of(s);
    let rows = retry_rows(run, &now.rows);
    if rows.is_empty() {
        // Nothing left to do there (it went through after all).
        s.remote.everything.run = None;
        s.remote.updates.failed_run = false;
        return;
    }
    start(s, rows);
}

/// Retry's rows: each failed computer's, and when the run holds This Mac's
/// install, This Mac's with that install (its CLIs as it says now).
pub fn retry_rows(run: &Run, now: &[PlanRow]) -> Vec<PlanRow> {
    let mut rows: Vec<PlanRow> = run
        .failed()
        .into_iter()
        .filter_map(|m| retry_row(m, now.iter().find(|r| r.key == m.key)))
        .collect();
    if let Phase::Held { task } = &run.phase
        && let Some(mac) = run.machines.iter().find(|m| m.key == THIS_MAC)
        && !rows.iter().any(|r| r.key == THIS_MAC)
    {
        let mut row = now
            .iter()
            .find(|r| r.key == THIS_MAC)
            .cloned()
            .unwrap_or_else(|| PlanRow {
                key: mac.key.clone(),
                label: mac.label.clone(),
                zlo: None,
                clis: Vec::new(),
                skipped: Vec::new(),
                running: 0,
            });
        if row.zlo.is_none() {
            row.zlo = held_step(mac, task);
        }
        if row.updates_anything() {
            rows.push(row);
        }
    }
    rows
}

/// This Mac's ZLO step for the install a run held.
fn held_step(mac: &RunMachine, task: &Task) -> Option<ZloStep> {
    let mut pending = mac.plan.zlo.as_ref()?.pending().clone();
    Some(match (&task.job, &task.expect) {
        (UpdateJob::Install, Some(commit)) => {
            pending.to = commit.as_str().to_string();
            ZloStep::Install(pending)
        }
        (UpdateJob::Install, None) => ZloStep::Install(pending),
        _ => ZloStep::OneGo(pending),
    })
}

/// What a failed computer gets on Retry: its ZLO step when ZLO did not go
/// through (a failed row no longer offers one; what is downloaded now is
/// installed rather than downloaded again), and the CLIs it still offers.
pub fn retry_row(m: &RunMachine, now: Option<&PlanRow>) -> Option<PlanRow> {
    let mut row = now.cloned().unwrap_or_else(|| PlanRow {
        key: m.key.clone(),
        label: m.label.clone(),
        zlo: None,
        clis: Vec::new(),
        skipped: Vec::new(),
        running: 0,
    });
    if row.zlo.is_none() && !m.zlo_updated {
        row.zlo = m.plan.zlo.clone();
    }
    row.updates_anything().then_some(row)
}

/// Close a finished run's capsule (a held one keeps This Mac's download
/// for later, as "Later" does).
pub fn dismiss(s: &mut State) {
    if s.remote
        .everything
        .run
        .as_ref()
        .is_some_and(|r| matches!(r.phase, Phase::Held { .. }))
    {
        later(s);
        // `later` calls `finish`, which keeps a failed run around for Retry;
        // clicking `×` explicitly dismisses the capsule in one click (the
        // outcome toast already reports the failure).
        s.remote.everything.run = None;
        s.remote.updates.failed_run = false;
        return;
    }
    if s.remote
        .everything
        .run
        .as_ref()
        .is_some_and(|r| r.phase == Phase::Finished)
    {
        s.remote.everything.run = None;
        s.remote.updates.failed_run = false;
    }
}

/// How long the outcome toast stays when nothing failed.
const OUTCOME_FOR: Duration = Duration::from_secs(8);

fn show_outcome(s: &mut State, outcome: Outcome) {
    let failed = outcome.failed();
    s.remote.everything.outcome = Some(outcome.clone());
    if !failed {
        crate::jobs::after(s, OUTCOME_FOR, move |s, _| {
            if s.remote.everything.outcome.as_ref() == Some(&outcome) {
                s.remote.everything.outcome = None;
            }
        });
    }
}

// ── reading every computer's CLIs ────────────────────────────────────────

/// Read every computer's CLIs (no network on their side); `check` looks
/// their newest releases up again.
pub(crate) fn read_all(s: &State, check: bool) {
    let Some(net) = super::net() else {
        return;
    };
    if s.fixture {
        return;
    }
    let fleet = updates::machines(s);
    let handle = s.rt.handle.clone();
    let all: Vec<Arc<dyn Machine>> = fleet.remotes.into_iter().chain(fleet.this_mac).collect();
    net.spawn(async move {
        join_all(all.into_iter().map(|m| {
            let handle = handle.clone();
            async move {
                let result = if check {
                    m.cli_check().await
                } else {
                    m.cli_status().await
                };
                let key = m.key().to_string();
                if let Some(read) = read_of(result) {
                    handle.update_if(move |s, _| {
                        if s.remote.everything.clis.get(&key) == Some(&read) {
                            return false;
                        }
                        set_clis(s, key, read);
                        true
                    });
                }
            }
        }))
        .await;
    });
}

/// After a run: what every computer says now.
fn refresh(s: &mut State) {
    read_all(s, false);
    updates::poll(s);
}

/// "Update" on one CLI of one computer (Settings): starts it and follows it
/// in the background; the row shows its run.
pub fn update_one(s: &mut State, key: &str, agent: CliAgentId) {
    if s.fixture {
        return;
    }
    let Some(net) = super::net() else {
        return;
    };
    let fleet = updates::machines(s);
    let Some(m) = fleet
        .remotes
        .into_iter()
        .chain(fleet.this_mac)
        .find(|m| m.key() == key)
    else {
        return;
    };
    let handle = s.rt.handle.clone();
    let key = key.to_string();
    net.spawn(async move {
        let started = m.cli_start(agent).await;
        let store = |handle: &rune::AppHandle<State>, key: String, result| {
            if let Some(read) = read_of(result) {
                handle.update(move |s, _| set_clis(s, key, read));
            }
        };
        match started {
            Ok(view) => store(&handle, key.clone(), Ok(view)),
            Err(e) => {
                let why = e.to_string();
                handle.update(move |s, _| s.remote.page.error = Some(why));
                return;
            }
        }
        // Follow it until it ends, so the row shows each step; a computer
        // that stays away (or refuses this Mac) is left after a while.
        let deadline = tokio::time::Instant::now() + CLI_GIVE_UP_AFTER;
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let result = m.cli_status().await;
            let refused = matches!(
                result,
                Err(CliCallError::Unauthorized | CliCallError::Forbidden | CliCallError::TooOld)
            );
            let active = result.as_ref().is_ok_and(|view| {
                view.agents
                    .iter()
                    .any(|a| a.update.as_ref().is_some_and(|r| r.phase.is_active()))
            });
            let unreachable = result.is_err();
            store(&handle, key.clone(), result);
            if refused || (!active && !unreachable) {
                break;
            }
        }
    });
}

/// "Cancel" on one CLI update still waiting for its turns (Settings).
pub fn cancel_one(s: &mut State, key: &str, agent: CliAgentId) {
    if s.fixture {
        return;
    }
    let Some(net) = super::net() else {
        return;
    };
    let fleet = updates::machines(s);
    let Some(m) = fleet
        .remotes
        .into_iter()
        .chain(fleet.this_mac)
        .find(|m| m.key() == key)
    else {
        return;
    };
    let handle = s.rt.handle.clone();
    let key = key.to_string();
    net.spawn(async move {
        match m.cli_cancel(agent).await {
            Ok(view) => handle.update(move |s, _| set_clis(s, key, CliRead::Known(view))),
            Err(e) => {
                let why = e.to_string();
                handle.update(move |s, _| s.remote.page.error = Some(why));
            }
        }
    });
}

// ── the outcome across ZLO's own restart ─────────────────────────────────

#[derive(Serialize, Deserialize)]
struct Saved {
    /// Unix seconds.
    saved_at: u64,
    outcome: Outcome,
}

fn saved_path() -> Option<std::path::PathBuf> {
    super::registry_path().map(|p| p.with_file_name("update-run.json"))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn save_outcome(s: &State, outcome: &Outcome) {
    if s.fixture || cfg!(test) {
        return;
    }
    let Some(path) = saved_path() else {
        return;
    };
    let saved = Saved {
        saved_at: now_secs(),
        outcome: outcome.clone(),
    };
    match serde_json::to_vec(&saved) {
        // Written now, not by the ordered writer: ZLO quits right after.
        Ok(bytes) => {
            if let Err(e) = crate::persist::atomic_write(&path, &bytes) {
                tracing::warn!(error = %e, "update outcome not saved");
            }
        }
        Err(e) => tracing::warn!(error = %e, "update outcome not encoded"),
    }
}

fn clear_saved_outcome(s: &State) {
    if s.fixture || cfg!(test) {
        return;
    }
    if let Some(path) = saved_path()
        && let Err(e) = std::fs::remove_file(&path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(error = %e, "saved update outcome not removed");
    }
}

/// At launch: tell how the run that restarted ZLO ended (once, and only
/// when it is recent).
pub fn after_launch(s: &mut State) {
    // Once per process: a reconnect while This Mac installs must not read
    // (and remove) the outcome the relaunched ZLO is to tell.
    static READ: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if s.fixture || cfg!(test) || READ.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let Some(path) = saved_path() else {
        return;
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return;
    };
    clear_saved_outcome(s);
    let Ok(saved) = serde_json::from_slice::<Saved>(&bytes) else {
        return;
    };
    if now_secs().saturating_sub(saved.saved_at) > SAVED_FOR.as_secs() {
        return;
    }
    show_outcome(s, saved.outcome);
}

#[cfg(test)]
#[path = "everything_tests.rs"]
mod tests;
