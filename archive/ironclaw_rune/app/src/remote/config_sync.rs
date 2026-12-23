//! Configuration sync: settings, profiles, prompts, approvals, skills,
//! memory, rules files, providers and keys kept the same on this computer
//! and every other connected one, so a thread runs with what the person set
//! up on either.
//!
//! The app is the carrier (`zlo_client::config_sync::sync_once`): it reads
//! and writes this computer's backend and the other one over connections it
//! already holds, both ways. The app on the other computer does the same
//! from its side; the backends settle every difference alike (the later
//! change wins), so the two carriers agree. A computer is synced while it
//! is connected and its switch is on (on by default, `Prefs::
//! config_sync_off` lists the ones turned off). Coding-agent CLI sign-ins
//! are never carried.
//!
//! The person may name a main computer (`Main`): every other computer then
//! mirrors it, syncing only with it, and where both changed the same item
//! the main computer's version wins. The choice is kept by this computer's
//! backend and handed on by every pass.
//!
//! No timer (README rule 4). A target is checked when it connects, when
//! the window comes to the front, when the person leaves a page (a setting
//! may have changed), and on "Sync now". A check is two small reads; data
//! moves only for what differs. Plan:
//! `docs/internal/plans/2026-11-26-zlo-config-sync.md`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use zlo_client::config_sync::{Side, SyncMemo, SyncOutcome, SyncPrimary, SyncReport, sync_once};
use zlo_client::environments::THIS_MAC;
use zlo_client::{Backend, ClientError};

use crate::state::{Conn, Page, State};

/// The window coming back checks again after this long.
const ACTIVATION_GAP: Duration = Duration::from_secs(60);
/// Leaving a page checks again after this long.
const PAGE_GAP: Duration = Duration::from_secs(10);

/// What the last pass to one computer came to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    /// Not checked on this connection yet.
    #[default]
    Pending,
    /// Everything already matched.
    Matches,
    Synced(SyncReport),
    /// That side's IronClaw is older than configuration sync.
    NeedsUpdate(Side),
    Failed(String),
}

#[derive(Default)]
struct Row {
    phase: Phase,
    /// The pass in flight; a reply from any other pass is dropped.
    running: Option<u64>,
    /// The connections the pass in flight runs on: This Mac's generation
    /// and this computer's.
    on: Option<(u64, u64)>,
    /// Tells the pass in flight to send nothing further (set when this
    /// row goes: sync switched off, or the computer disconnected).
    stop: Arc<AtomicBool>,
    checked_at: Option<Instant>,
    /// Checked again on the next [`sync`].
    due: bool,
    /// The next pass reads both manifests afresh ("Sync now").
    read_afresh: bool,
    /// Domains that differ by design and need no carrying
    /// (`zlo_client::config_sync::SyncMemo`).
    memo: SyncMemo,
    /// Config sections waiting for that computer's IronClaw to restart.
    /// Kept across later passes; forgotten when its connection goes.
    restart: Vec<String>,
    /// The same, for this computer's IronClaw.
    restart_here: Vec<String>,
}

/// `State::remote.config_sync`: one row per connected target.
#[derive(Default)]
pub struct ConfigSync {
    rows: HashMap<String, Row>,
    next_run: u64,
    last_page: Option<Page>,
    pub main: Main,
}

/// The main computer, as this computer's backend knows it.
#[derive(Default)]
pub struct Main {
    /// This computer's environment id (its backend's manifest).
    pub here: Option<String>,
    /// `None`: not read yet, or a backend that predates main computers.
    pub primary: Option<SyncPrimary>,
    /// A read or a change in flight.
    busy: bool,
    /// Read again when nothing is in flight.
    stale: bool,
    /// Why the last change did not take.
    pub error: Option<String>,
    /// The picker on the Computers page is open.
    pub menu: bool,
}

impl ConfigSync {
    /// A row as a scene shows it.
    pub fn set_fixture(&mut self, key: &str, phase: Phase, restart: &[&str]) {
        self.rows.insert(
            key.to_string(),
            Row {
                phase,
                restart: restart.iter().map(|s| (*s).to_string()).collect(),
                ..Row::default()
            },
        );
    }
}

/// Whether `key` is synced with this computer.
pub fn enabled(s: &State, key: &str) -> bool {
    !s.prefs.config_sync_off.iter().any(|k| k == key)
}

/// Whether a periodic sync pass for `key` is currently in flight.
pub(super) fn is_running(s: &State, key: &str) -> bool {
    s.remote
        .config_sync
        .rows
        .get(key)
        .is_some_and(|r| r.running.is_some())
}

pub fn set_enabled(s: &mut State, key: &str, on: bool) {
    let key = key.to_string();
    let k = key.clone();
    s.update_prefs(move |p| {
        p.config_sync_off.retain(|x| x != &k);
        if !on {
            p.config_sync_off.push(k);
        }
    });
    if on {
        sync_now(s, &key);
    } else if let Some(row) = s.remote.config_sync.rows.remove(&key) {
        row.stop.store(true, Ordering::Relaxed);
    }
}

/// The person's "Sync now".
pub fn sync_now(s: &mut State, key: &str) {
    let row = s
        .remote
        .config_sync
        .rows
        .entry(key.to_string())
        .or_default();
    row.due = true;
    // Asked for by hand: everything is compared again, read afresh.
    row.read_afresh = true;
    row.memo.clear();
    sync(s);
}

/// The main computer's environment id, when one is chosen.
pub fn main_id(s: &State) -> Option<&str> {
    s.remote.config_sync.main.primary.as_ref()?.id()
}

/// The local backend, when it is up.
fn local(s: &State) -> Option<zlo_client::Backend> {
    connections(s)
        .into_iter()
        .find(|(key, _, _)| key == THIS_MAC)
        .map(|(_, _, backend)| backend)
}

/// Read the main computer from this computer's backend again.
fn refresh_main(s: &mut State) {
    if s.fixture || s.remote.app_only {
        return;
    }
    let Some(backend) = local(s) else { return };
    let main = &mut s.remote.config_sync.main;
    if main.busy {
        main.stale = true;
        return;
    }
    main.busy = true;
    main.stale = false;
    let delivery = s.rt.delivery();
    backend.spawn(move |client| async move {
        let read = client.config_sync_manifest(false).await;
        delivery.deliver(move |s, _| {
            let main = &mut s.remote.config_sync.main;
            main.busy = false;
            match read {
                Ok(manifest) => {
                    main.here = Some(manifest.environment_id);
                    main.primary = manifest.primary;
                }
                Err(e) => tracing::debug!(error = %e, "main computer unreadable"),
            }
            if std::mem::take(&mut main.stale) {
                refresh_main(s);
            }
            true
        });
    });
}

/// The person chose `environment_id` as the main computer (`None`: no main
/// computer). Kept by this computer's backend, then handed to every other
/// computer by a pass to each, started now.
pub fn choose_main(s: &mut State, environment_id: Option<String>) {
    let backend = local(s);
    let main = &mut s.remote.config_sync.main;
    main.menu = false;
    if main.primary.as_ref().map(|p| p.environment_id.clone()) == Some(environment_id.clone()) {
        return;
    }
    let (Some(here), Some(backend)) = (main.here.clone(), backend) else {
        main.error = Some("ZLO's backend is not running on this computer".into());
        return;
    };
    let chosen = SyncPrimary {
        environment_id,
        set_at: chrono::Utc::now().timestamp_millis(),
    };
    main.busy = true;
    main.error = None;
    let delivery = s.rt.delivery();
    backend.spawn(move |client| async move {
        let done = client.config_sync_choose_main(&here, &chosen).await;
        delivery.deliver(move |s, _| {
            let main = &mut s.remote.config_sync.main;
            main.busy = false;
            match done {
                Ok(()) => {
                    main.primary = Some(chosen);
                    // Every computer hears of it now, not on the next check.
                    let keys: Vec<String> = s.remote.config_sync.rows.keys().cloned().collect();
                    for key in keys {
                        sync_now(s, &key);
                    }
                }
                Err(e) => main.error = Some(super::first_line(&e.to_string())),
            }
            true
        });
    });
}

/// The window came to the front.
pub fn window_active(s: &mut State) {
    mark_due(s, ACTIVATION_GAP);
}

fn mark_due(s: &mut State, gap: Duration) {
    for row in s.remote.config_sync.rows.values_mut() {
        if row.checked_at.is_none_or(|at| at.elapsed() >= gap) {
            row.due = true;
        }
    }
}

/// Every ready connection, with the generation that names it: the focused
/// computer, then the peers.
pub(super) fn connections(s: &State) -> Vec<(String, u64, Backend)> {
    let mut out = Vec::new();
    if matches!(s.conn, Conn::Ready)
        && let Some(backend) = s.rt.backend.as_ref()
    {
        let generation = s.remote.tag.generation.0;
        out.push((s.onboarding.computer.key(), generation, backend.clone()));
    }
    for (key, generation, backend) in super::peers::stream_targets(s) {
        out.push((key, generation.0, backend));
    }
    out
}

/// Start the passes that are due and forget computers that went away.
/// Cheap when nothing is due; called from the app's poll.
pub fn sync(s: &mut State) {
    if s.fixture {
        return;
    }
    if s.remote.config_sync.last_page != Some(s.page) {
        s.remote.config_sync.last_page = Some(s.page);
        mark_due(s, PAGE_GAP);
        // The main computer is shown on the Computers page only: read
        // when it opens.
        if s.page == Page::Computers {
            refresh_main(s);
        }
    }
    let mut connections = connections(s);
    let source = connections
        .iter()
        .position(|(key, _, _)| key == THIS_MAC)
        .map(|at| connections.swap_remove(at));
    let source_generation = source.as_ref().map(|(_, generation, _)| *generation);
    let source = source.map(|(_, _, backend)| backend);
    let connected: HashSet<&str> = connections.iter().map(|(key, _, _)| key.as_str()).collect();
    // A computer whose connection went is checked afresh when it is back,
    // and by then it has restarted or not: the note goes with it.
    s.remote.config_sync.rows.retain(|key, row| {
        let stays = connected.contains(key.as_str());
        if !stays {
            row.stop.store(true, Ordering::Relaxed);
        }
        stays
    });
    // A pass belongs to the two connections it was started on. When
    // either is replaced (even under the same computer's name) or This Mac
    // goes, it is stopped, its reply will find no pass waiting, and the
    // computer is checked again on the connections there are now.
    for (key, generation, _) in &connections {
        if let Some(row) = s.remote.config_sync.rows.get_mut(key)
            && row.running.is_some()
            && row.on != source_generation.map(|source| (source, *generation))
        {
            row.stop.store(true, Ordering::Relaxed);
            row.running = None;
            row.due = true;
        }
    }
    let (Some(source), Some(source_generation)) = (source, source_generation) else {
        return;
    };
    for (key, generation, target) in &connections {
        if !enabled(s, key) {
            continue;
        }
        let state = &mut s.remote.config_sync;
        let fresh = !state.rows.contains_key(key);
        let row = state.rows.entry(key.clone()).or_default();
        if row.running.is_some() || !(fresh || row.due) {
            continue;
        }
        state.next_run += 1;
        let run = state.next_run;
        row.running = Some(run);
        row.on = Some((source_generation, *generation));
        row.due = false;
        let read_afresh = std::mem::take(&mut row.read_afresh);
        let memo = row.memo.clone();
        row.stop = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&row.stop);
        let delivery = s.rt.delivery();
        let from = source.client().clone();
        let key = key.clone();
        // Only clients travel: no backend is dropped off the UI thread.
        target.spawn(move |to| async move {
            let result = sync_once(&from, &to, &BTreeSet::new(), memo, &stop, read_afresh).await;
            delivery.deliver(move |s, _| finished(s, &key, run, result));
        });
    }
}

fn finished(
    s: &mut State,
    key: &str,
    run: u64,
    result: Result<(SyncOutcome, SyncMemo), ClientError>,
) -> bool {
    crate::energy::hit(crate::energy::C::UpdateJob);
    if s.fixture {
        return false;
    }
    // The connections there are now, as a pass on them would be named.
    let live = connections(s);
    let generation = |wanted: &str| {
        live.iter()
            .find(|(key, _, _)| key == wanted)
            .map(|(_, generation, _)| *generation)
    };
    let now = generation(THIS_MAC).zip(generation(key));
    let Some(row) = s.remote.config_sync.rows.get_mut(key) else {
        return false;
    };
    if row.running != Some(run) {
        return false;
    }
    // A reply that arrives after either connection was replaced, before
    // the poll has seen it: not taken, and the computer is checked again.
    if row.on != now {
        row.running = None;
        row.due = true;
        row.memo.clear();
        return true;
    }
    row.running = None;
    row.checked_at = Some(Instant::now());
    let result = result.map(|(outcome, memo)| {
        row.memo = memo;
        outcome
    });
    // Profiles written here (or there) show in the pickers and the sidebar
    // now, not on the next refocus.
    let profiles = matches!(&result, Ok(SyncOutcome::Applied(report))
        if report.applied.contains(&zlo_client::config_sync::ConfigSyncDomain::Profiles));
    row.phase = match result {
        Ok(SyncOutcome::UpToDate) => Phase::Matches,
        Ok(SyncOutcome::Applied(report)) => {
            for section in &report.restart_required {
                if !row.restart.contains(section) {
                    row.restart.push(section.clone());
                }
            }
            for section in &report.restart_source {
                if !row.restart_here.contains(section) {
                    row.restart_here.push(section.clone());
                }
            }
            Phase::Synced(report)
        }
        Ok(SyncOutcome::Unsupported(side)) => Phase::NeedsUpdate(side),
        Err(e) => {
            // What an interrupted pass left behind is unknown: nothing is
            // taken for settled until a whole pass says so. A pass cut off
            // by a busy or briefly unreachable side keeps what earlier
            // passes settled, so the retry picks up where it stood.
            if !e.is_retryable() {
                row.memo.clear();
            }
            tracing::debug!(computer = %key, error = %e, "configuration sync failed");
            Phase::Failed(super::first_line(&e.to_string()))
        }
    };
    if profiles {
        crate::workspace::inbox::refresh(s);
    }
    // A pass may have brought a main computer chosen elsewhere.
    if s.page == Page::Computers {
        refresh_main(s);
    }
    true
}

/// How the Computers page words one computer's line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Quiet,
    Good,
    Warn,
    Bad,
}

/// One computer's line on the Computers page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    /// Everything the last pass had to say, when that is more than
    /// [`Self::text`] has room for (it then names the first).
    pub notes: Vec<String>,
    pub tone: Tone,
    pub on: bool,
    /// "Sync now" is offered.
    pub can_sync: bool,
}

/// The line under a saved computer, or `None` when there is nothing to
/// say (a Light install has no settings of its own to send; a computer
/// that is not connected and has sync on).
pub fn line(s: &State, key: &str, label: &str) -> Option<Line> {
    if s.remote.app_only || key == THIS_MAC {
        return None;
    }
    let on = enabled(s, key);
    if !on {
        return Some(Line {
            text: format!("Settings sync with {label} is off"),
            notes: Vec::new(),
            tone: Tone::Quiet,
            on,
            can_sync: false,
        });
    }
    if !matches!(super::state_of(s, key), super::EnvState::Connected) {
        return None;
    }
    let source_ready =
        s.fixture || matches!(super::state_of(s, THIS_MAC), super::EnvState::Connected);
    if !source_ready {
        return Some(Line {
            text: "Settings sync needs ZLO's backend running on this computer".into(),
            notes: Vec::new(),
            tone: Tone::Quiet,
            on,
            can_sync: false,
        });
    }
    let row = s.remote.config_sync.rows.get(key);
    let running = row.is_some_and(|r| r.running.is_some());
    let restart = row.map(|r| r.restart.as_slice()).unwrap_or_default();
    let restart_here = row.map(|r| r.restart_here.as_slice()).unwrap_or_default();
    let (text, tone) = if running {
        (format!("Syncing settings with {label}…"), Tone::Quiet)
    } else {
        match row.map(|r| &r.phase) {
            None | Some(Phase::Pending) => {
                (format!("Settings sync with {label} is on"), Tone::Quiet)
            }
            Some(Phase::NeedsUpdate(Side::Target)) => (
                format!("Update ZLO on {label} to sync settings"),
                Tone::Warn,
            ),
            Some(Phase::NeedsUpdate(Side::Source)) => (
                "Update ZLO on this computer to sync settings".into(),
                Tone::Warn,
            ),
            Some(Phase::Failed(why)) => (format!("Settings sync failed: {why}"), Tone::Bad),
            // Neither this computer nor that one is the main computer.
            Some(Phase::Synced(report)) if report.through_main.is_some() => (
                format!(
                    "{label} and this computer each sync with the main computer, {}",
                    computer_label(s, report.through_main.as_deref().unwrap_or_default())
                ),
                Tone::Quiet,
            ),
            Some(Phase::Synced(report)) if !report.skipped.is_empty() => {
                let (domain, why) = &report.skipped[0];
                (
                    format!("Settings synced, except {}: {why}", domain_name(*domain)),
                    Tone::Warn,
                )
            }
            // Something could not be carried, or was kept twice: say which.
            Some(Phase::Synced(report)) if !report.warnings.is_empty() => {
                let more = report.warnings.len() - 1;
                let rest = if more == 0 {
                    String::new()
                } else {
                    format!(" (and {more} more)")
                };
                (
                    format!("Settings synced. Note: {}{rest}", report.warnings[0]),
                    Tone::Warn,
                )
            }
            Some(Phase::Matches | Phase::Synced(_)) if !restart.is_empty() => (
                format!(
                    "Settings synced. Restart ZLO's backend on {label} to finish ({})",
                    restart.join(", ")
                ),
                Tone::Warn,
            ),
            Some(Phase::Matches | Phase::Synced(_)) if !restart_here.is_empty() => (
                format!(
                    "Settings synced. Restart ZLO's backend on this computer to finish ({})",
                    restart_here.join(", ")
                ),
                Tone::Warn,
            ),
            // Sign-ins and channel connections are each computer's own:
            // said where all is well.
            Some(Phase::Matches | Phase::Synced(_)) => (
                format!(
                    "In sync with {label}. Sign in to coding CLIs and plugins, and connect channels, on each computer"
                ),
                Tone::Good,
            ),
        }
    };
    let notes = match row.map(|r| &r.phase) {
        Some(Phase::Synced(report)) if !running && report.through_main.is_none() => report
            .skipped
            .iter()
            .map(|(domain, why)| format!("{}: {why}", domain_name(*domain)))
            .chain(report.warnings.iter().cloned())
            .collect(),
        _ => Vec::new(),
    };
    Some(Line {
        text,
        notes: if notes.len() > 1 { notes } else { Vec::new() },
        tone,
        on,
        can_sync: !running,
    })
}

/// A computer's name by its environment id, as the Computers page shows it.
pub fn computer_label(s: &State, environment_id: &str) -> String {
    if s.remote.config_sync.main.here.as_deref() == Some(environment_id) {
        return crate::system::this_computer_label();
    }
    super::saved(s)
        .iter()
        .find(|env| env.environment_id == environment_id)
        .map(|env| env.label.clone())
        .unwrap_or_else(|| "a computer not saved here".into())
}

/// What removing something that syncs does elsewhere, said while the person
/// is asked to confirm it. `None`: no other computer shares its settings
/// with the one in use.
pub fn removed_there_too(s: &State) -> Option<String> {
    let used = s.onboarding.computer.key();
    let rows = &s.remote.config_sync.rows;
    if !rows.keys().any(|key| enabled(s, key)) {
        return None;
    }
    let mut names: Vec<String> = super::saved(s)
        .iter()
        .filter(|env| env.environment_id != used)
        .filter(|env| rows.contains_key(&env.environment_id) && enabled(s, &env.environment_id))
        .map(|env| env.label.clone())
        .collect();
    if used != THIS_MAC {
        names.insert(0, crate::system::this_computer_label());
    }
    let (which, keeps) = match names.as_slice() {
        [] => return None,
        [one] => (one.clone(), "keeps"),
        [one, two] => (format!("{one} and {two}"), "keep"),
        [one, rest @ ..] => (format!("{one} and {} others", rest.len()), "keep"),
    };
    Some(format!("It goes from {which} too, which {keeps} a copy."))
}

fn domain_name(domain: zlo_client::config_sync::ConfigSyncDomain) -> String {
    serde_json::to_value(domain)
        .ok()
        .and_then(|v| v.as_str().map(|s| s.replace('_', " ")))
        .unwrap_or_else(|| "one part".into())
}

#[cfg(test)]
#[path = "config_sync_tests.rs"]
pub(in crate::remote) mod tests;
