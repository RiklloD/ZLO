//! The Agents tab's "Everywhere" view: every computer ZLO is connected
//! to and what runs on it, drawn as one line map (the Machines tab,
//! before the Computer tab took its place to show each computer's load).
//! The app is the line's head and each computer a station on it: the
//! station's dot and its branch say how the connection stands, the card
//! beside it what runs there. One station is open at a time (the computer
//! in use until another is picked) and shows its day at a glance, its
//! running and latest threads, and what its agents can reach. Computers
//! found on the tailnet wait at the end of the line.
//!
//! Behaviour lives in `crate::remote`; this tab only reads it (the
//! focused inbox, each peer's own inbox, the registry, tailnet discovery
//! and the peer links), so it adds no requests beyond the discovery and
//! link list the Computers page already makes. The drawing is in `card`
//! (one station) and `line` (the map and the wide layout).

mod card;
mod line;

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use rune::El;
use rune_kit::Kit;
use zlo_client::environments::THIS_MAC;
use zlo_client::inbox::{InboxRow, InboxStatus};

use super::ui;
use crate::icons;
use crate::remote::{self, EnvState, config_sync, peers};
use crate::state::{Page, State};

pub(super) use card::{facts, step_button, tag};
pub(crate) use card::{glyph, why};
pub(super) use line::{offers, view};

const HOUR_MS: i64 = 3_600_000;
/// The activity strip's span: one bar an hour.
pub(super) const DAY_HOURS: usize = 24;

/// What the tab remembers: the station opened by hand (the computer in
/// use is open until then), and whether it was folded shut again.
#[derive(Default)]
pub struct MachinesNav {
    pub picked: Option<String>,
    pub folded: bool,
}

/// Opening the view refreshes what it shows that can go stale: the tailnet's
/// online peers (asleep computers) and the linked environments.
pub(super) fn load(s: &mut State) {
    remote::pairing::discover(s);
    remote::linked::load_links(s);
}

/// The person's Refresh: also tries the computers that were asleep.
fn refresh(s: &mut State) {
    load(s);
    peers::wake_asleep(s);
}

/// The view's buttons in the dock's titlebar.
pub(super) fn actions(k: &Kit) -> Vec<El> {
    vec![
        ui::ibtn(&icons::REFRESH_CW, "Refresh")
            .on_press(refresh)
            .build(k)
            .key("machines-refresh"),
        ui::ibtn(&icons::SETTINGS, "Manage computers")
            .on_press(|s: &mut State| crate::workspace::show(s, Page::Computers))
            .build(k)
            .key("machines-manage"),
    ]
}

/// One computer as the tab draws it.
pub(crate) struct Machine<'a> {
    /// `this-mac` or an environment id.
    pub key: String,
    pub label: String,
    pub in_use: bool,
    pub state: EnvState,
    /// Its threads, each with what it is doing now. `None` while ZLO has
    /// no list from it (not connected, or still loading).
    pub rows: Option<Vec<(&'a InboxRow, Option<InboxStatus>)>>,
    /// Where ZLO reaches it.
    pub address: Option<String>,
    /// "0.41.0 · a1b2c3d".
    pub version: Option<String>,
    /// Unread notifications waiting on it.
    pub unread: usize,
}

fn version_of(d: &zlo_client::environment_access::EnvironmentDescriptor) -> String {
    match d.build_commit.as_deref().and_then(|c| c.get(..7)) {
        Some(commit) => format!("{} · {commit}", d.server_version),
        None => d.server_version.clone(),
    }
}

fn is_running(status: Option<InboxStatus>) -> bool {
    matches!(
        status,
        Some(InboxStatus::Working | InboxStatus::Background | InboxStatus::NeedsInput)
    )
}

impl<'a> Machine<'a> {
    fn new(s: &'a State, key: &str, label: String, address: Option<String>) -> Self {
        let in_use = s.onboarding.computer.key() == key;
        let state = remote::state_of(s, key);
        let connected = matches!(state, EnvState::Connected);
        let (rows, version, unread) = if in_use {
            let inbox = &s.workspace.inbox;
            let rows = connected.then(|| {
                inbox
                    .list
                    .rows
                    .iter()
                    .map(|r| (r, inbox.shown_status(r)))
                    .collect()
            });
            (rows, s.remote.descriptor.as_ref().map(version_of), 0)
        } else if let Some(peer) = peers::get(s, key) {
            let rows = peer
                .inbox
                .as_ref()
                .filter(|_| connected)
                .map(|list| list.rows.iter().map(|r| (r, r.status)).collect());
            (rows, peer.descriptor().map(version_of), peer.unread_count)
        } else {
            (None, None, 0)
        };
        Self {
            key: key.to_string(),
            label,
            in_use,
            state,
            rows,
            address,
            version,
            unread,
        }
    }

    fn all(&self) -> &[(&'a InboxRow, Option<InboxStatus>)] {
        self.rows.as_deref().unwrap_or_default()
    }

    /// What a thread of this computer is doing now.
    pub fn status(&self, thread_id: &str) -> Option<InboxStatus> {
        self.all()
            .iter()
            .find(|(r, _)| r.thread_id == thread_id)
            .and_then(|(_, status)| *status)
    }

    /// Its running threads, longest running first.
    pub fn running(&self) -> Vec<&'a InboxRow> {
        let mut rows: Vec<&InboxRow> = self
            .all()
            .iter()
            .filter(|(_, status)| is_running(*status))
            .map(|(r, _)| *r)
            .collect();
        rows.sort_by_key(|r| (r.working_since.unwrap_or(i64::MAX), r.thread_id.clone()));
        rows
    }

    /// Running threads that wait on the person.
    pub fn needs(&self) -> usize {
        self.all()
            .iter()
            .filter(|(_, status)| *status == Some(InboxStatus::NeedsInput))
            .count()
    }

    /// Threads by the hour they were last active, oldest hour first; the
    /// last bar is the hour up to `now`.
    pub fn pulse(&self, now: i64) -> [usize; DAY_HOURS] {
        let mut out = [0; DAY_HOURS];
        for (r, _) in self.all() {
            // A peer's clock may run a little ahead of this one.
            let ago = (now - r.last_activity_at).max(0);
            if (0..DAY_HOURS as i64 * HOUR_MS).contains(&ago) {
                out[DAY_HOURS - 1 - (ago / HOUR_MS) as usize] += 1;
            }
        }
        out
    }

    /// The threads last active that are not running, latest first.
    pub fn recent(&self, limit: usize) -> Vec<&'a InboxRow> {
        let mut rows: Vec<&InboxRow> = self
            .all()
            .iter()
            .filter(|(_, status)| !is_running(*status))
            .map(|(r, _)| *r)
            .collect();
        rows.sort_by_key(|r| (-r.last_activity_at, r.thread_id.clone()));
        rows.truncate(limit);
        rows
    }

    /// A list of its threads is in hand.
    pub fn known(&self) -> bool {
        self.rows.is_some()
    }
}

/// Every computer on the line: This Mac (unless this is a Light bundle),
/// then the saved ones in the registry's order.
pub(crate) fn fleet(s: &State) -> Vec<Machine<'_>> {
    let mut out = Vec::new();
    if !s.remote.app_only {
        let own = if s.onboarding.computer.key() == THIS_MAC {
            s.remote.descriptor.as_ref()
        } else {
            peers::get(s, THIS_MAC).and_then(|peer| peer.descriptor())
        };
        let shared = own
            .and_then(|d| d.tailnet_url.as_deref())
            .map(|url| zlo_client::environments::host_of(url).to_string());
        out.push(Machine::new(
            s,
            THIS_MAC,
            crate::system::this_computer_label(),
            shared,
        ));
    }
    for env in remote::saved(s) {
        out.push(Machine::new(
            s,
            &env.environment_id,
            env.label.clone(),
            env.routes.first().map(|r| r.caption()),
        ));
    }
    out
}

/// The station that is open: the picked one while it is still on the
/// line, else the computer in use, else the first; none when folded.
pub(super) fn open_key(s: &State, fleet: &[Machine<'_>]) -> Option<String> {
    let nav = &s.workspace.machines;
    if nav.folded {
        return None;
    }
    nav.picked
        .as_ref()
        .filter(|key| fleet.iter().any(|m| m.key == **key))
        .cloned()
        .or_else(|| fleet.iter().find(|m| m.in_use).map(|m| m.key.clone()))
        .or_else(|| fleet.first().map(|m| m.key.clone()))
}

/// Press a station's head: open it, or fold it when it is the open one.
/// `keep_open` (the wide layout, where the open station fills the right
/// half) only ever opens.
pub(super) fn pick(s: &mut State, key: &str, keep_open: bool) {
    let open = {
        let fleet = fleet(s);
        open_key(s, &fleet)
    };
    let nav = &mut s.workspace.machines;
    if open.as_deref() == Some(key) && !keep_open {
        nav.folded = true;
    } else {
        nav.folded = false;
        nav.picked = Some(key.to_string());
    }
}

/// Threads running on every connected computer: the Agents pill's count
/// when the open conversation has no subagents of its own.
pub(super) fn running_count(s: &State) -> Option<usize> {
    Some(fleet(s).iter().map(|m| m.running().len()).sum())
}

/// The dock header's words: the computer in use when it is the only one,
/// else how much of the line is up.
pub(super) fn status(s: &State) -> (String, bool) {
    let fleet = fleet(s);
    let running: usize = fleet.iter().map(|m| m.running().len()).sum();
    let work = match running {
        0 => "idle".to_string(),
        n => format!("{n} running"),
    };
    if fleet.len() < 2 {
        return (
            format!("{} · {work}", remote::computer_label(s)),
            running > 0,
        );
    }
    (format!("{} computers · {work}", fleet.len()), running > 0)
}

/// `running` as a tree: each main thread, then the subagents it delegated
/// that are running too (depth 1, 2, …), so a subagent sits right under
/// its main thread. A subagent whose parent is not running stays at the
/// top level. Keeps `running`'s order within each level.
pub(crate) fn nested<'a>(running: &[&'a InboxRow]) -> Vec<(&'a InboxRow, usize)> {
    let ids: HashSet<&str> = running.iter().map(|r| r.thread_id.as_str()).collect();
    let mut kids: HashMap<&str, Vec<&'a InboxRow>> = HashMap::new();
    let mut roots = Vec::new();
    for r in running {
        match r.parent_thread_id.as_deref() {
            Some(parent) if ids.contains(parent) && parent != r.thread_id => {
                kids.entry(parent).or_default().push(r)
            }
            _ => roots.push(*r),
        }
    }
    let mut out = Vec::with_capacity(running.len());
    let mut seen = HashSet::new();
    let mut stack: Vec<(&'a InboxRow, usize)> = roots.into_iter().rev().map(|r| (r, 0)).collect();
    while let Some((r, depth)) = stack.pop() {
        if !seen.insert(r.thread_id.as_str()) {
            continue;
        }
        out.push((r, depth));
        if let Some(children) = kids.get(r.thread_id.as_str()) {
            stack.extend(children.iter().rev().map(|c| (*c, depth + 1)));
        }
    }
    // A parent cycle has no root: show what is left at the top level.
    for r in running {
        if !seen.contains(r.thread_id.as_str()) {
            out.push((r, 0));
        }
    }
    out
}

/// "3 min" since Unix milliseconds.
fn since(ms: i64) -> String {
    let secs = ((Utc::now().timestamp_millis() - ms) / 1000).max(0);
    match secs {
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min", s / 60),
        s if s < 86_400 => format!("{} h {} min", s / 3600, (s % 3600) / 60),
        s => format!("{} d", s / 86_400),
    }
}

/// What can be done about a station from where it stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Step {
    /// Connected and not in use: work on it.
    Switch,
    /// Its tailnet peer is offline: try it again.
    Wake,
    /// Never tried, or the last try failed: connect.
    Connect,
    /// Needs the person (pair again, update): the Computers page.
    Fix,
}

impl Step {
    pub fn label(self) -> &'static str {
        match self {
            Step::Switch => "Switch",
            Step::Wake => "Wake",
            Step::Connect => "Connect",
            Step::Fix => "Fix",
        }
    }
}

pub(crate) fn step_of(m: &Machine<'_>) -> Option<Step> {
    match &m.state {
        EnvState::Connecting => None,
        EnvState::Connected if m.in_use => None,
        EnvState::Connected => Some(Step::Switch),
        EnvState::Asleep | EnvState::Silent => Some(Step::Wake),
        EnvState::Blocked(_) => Some(Step::Fix),
        EnvState::Saved => Some(Step::Connect),
    }
}

pub(crate) fn take(s: &mut State, key: &str, step: Step) {
    match step {
        Step::Switch | Step::Connect => peers::focus(s, key),
        Step::Wake => {
            remote::pairing::discover(s);
            peers::wake_asleep(s);
            peers::refresh_one(s, key);
            remote::silence::look_now(s);
        }
        Step::Fix => crate::workspace::show(s, Page::Computers),
    }
}

/// A station's right-click menu.
pub(super) fn menu(s: &State, key: &str, at: rune::PointerPress, tx: &mut rune::Tx) {
    use rune::{PopupItem, PopupMenu};
    let fleet = fleet(s);
    let Some(m) = fleet.iter().find(|m| m.key == key) else {
        return;
    };
    let step = step_of(m);
    let address = m.address.clone();
    let sync = config_sync::line(s, key, &m.label).is_some_and(|l| l.can_sync);
    let mut menu = PopupMenu::new();
    if let Some(step) = step {
        let label = match step {
            Step::Switch => format!("Work on {}", m.label),
            Step::Wake => "Try to wake it".to_string(),
            Step::Connect => "Connect".to_string(),
            Step::Fix => "Fix in Settings".to_string(),
        };
        menu = menu.item(PopupItem::new("step", label));
    }
    if address.is_some() {
        menu = menu.item(PopupItem::new("copy", "Copy address"));
    }
    if sync {
        menu = menu.item(PopupItem::new("sync", "Sync settings now"));
    }
    menu = menu.item(PopupItem::new("manage", "Computer settings"));
    let key = key.to_string();
    tx.popup_menu(menu, at, move |s: &mut State, picked, tx| match picked {
        Some("step") => {
            if let Some(step) = step {
                take(s, &key, step);
            }
        }
        Some("copy") => tx.copy(address.unwrap_or_default()),
        Some("sync") => config_sync::sync_now(s, &key),
        Some("manage") => crate::workspace::show(s, Page::Computers),
        _ => {}
    });
}

#[cfg(test)]
#[path = "machines_tests.rs"]
mod tests;
