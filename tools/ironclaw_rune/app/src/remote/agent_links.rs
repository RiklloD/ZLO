//! Agents linked both ways between This Mac and every other connected
//! computer, with no addresses or codes to copy (t3code's `linkBackOffer`).
//!
//! The app holds an operator session on This Mac's backend and on each
//! other computer's, so once both answer it runs
//! `zlo_client::peer_link_pair::link_both_ways`: each side that holds no
//! live link to the other redeems a peer-link code made there, at the
//! other's advertised tailnet address. A working link is never replaced.
//! A direction that cannot be linked says why on the computer's card in
//! Settings → Computers (`line`), with "Link both ways" to try again.
//!
//! Consent: links are made on their own only with the owner's own
//! computers (the app's session there was paired by tailnet identity). A
//! friend's box or a VPS paired by code is only checked; its card offers
//! "Link both ways". A computer whose link the person removed here, or
//! that was removed, is never linked again on its own
//! (`Prefs::agent_links_declined`) until the person clicks "Link both ways".
//!
//! No timer (README rule 4): a computer is checked once per connection
//! pair, again on "Link both ways", and, while a direction is blocked,
//! when the window comes back after a wait that grows with each failure.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use zlo_client::ClientError;
use zlo_client::environment_access::PeerLinkAccess;
use zlo_client::environments::THIS_MAC;
use zlo_client::os_words::THIS_COMPUTER;
use zlo_client::peer_link_pair::{
    Blocker, BothWays, LinkState, check_both_ways, link_both_ways, owner_paired,
};

use crate::state::State;

/// What a link made here may do: supervised, the Computers page's default.
const NEW_LINK_ACCESS: PeerLinkAccess = PeerLinkAccess::Operate;
/// A blocked computer is tried again no sooner than this, doubling.
const RETRY_FIRST: Duration = Duration::from_secs(60);
const RETRY_MAX: Duration = Duration::from_secs(30 * 60);

/// What the last pass for one computer came to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    /// Not checked on this connection yet.
    #[default]
    Pending,
    Done(BothWays),
    /// A side's descriptor could not be read.
    Failed(String),
}

impl Phase {
    fn blocked(&self) -> bool {
        match self {
            Self::Pending => false,
            Self::Done(both) => blocked(&both.here_to_there) || blocked(&both.there_to_here),
            Self::Failed(_) => true,
        }
    }
}

/// A direction that a retry could fix (a check that found no link is not).
fn blocked(state: &LinkState) -> bool {
    !state.is_linked() && *state != LinkState::Blocked(Blocker::NotLinked)
}

/// Whether a pass may make links, or only check them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MakeLinks {
    /// The person clicked "Link both ways".
    Yes,
    /// Only when the other computer is the owner's own.
    IfOwnComputer,
    /// The person unlinked it: check only.
    No,
}

pub(crate) fn make_links(manual: bool, declined: bool) -> MakeLinks {
    match (manual, declined) {
        (true, _) => MakeLinks::Yes,
        (false, true) => MakeLinks::No,
        (false, false) => MakeLinks::IfOwnComputer,
    }
}

#[derive(Default)]
struct Row {
    phase: Phase,
    /// The pass in flight; a reply from any other pass is dropped.
    running: Option<u64>,
    /// The connections the pass in flight runs on: This Mac's generation
    /// and this computer's.
    on: Option<(u64, u64)>,
    due: bool,
    /// The person asked ("Link both ways"): the next pass may make links.
    manual: bool,
    failures: u32,
    retry_at: Option<Instant>,
}

/// `State::remote.agent_links`: one row per connected computer.
#[derive(Default)]
pub struct AgentLinks {
    rows: HashMap<String, Row>,
    next_run: u64,
}

impl AgentLinks {
    pub fn phase(&self, key: &str) -> Option<&Phase> {
        self.rows.get(key).map(|r| &r.phase)
    }

    pub fn running(&self, key: &str) -> bool {
        self.rows.get(key).is_some_and(|r| r.running.is_some())
    }

    /// Scenes and tests: what the last pass for `key` came to.
    pub fn set_fixture(&mut self, key: &str, phase: Phase) {
        self.rows.entry(key.to_string()).or_default().phase = phase;
    }
}

/// The person's "Link both ways": links may be made with this computer
/// again, from now on.
pub fn link_now(s: &mut State, key: &str) {
    let row = s
        .remote
        .agent_links
        .rows
        .entry(key.to_string())
        .or_default();
    row.due = true;
    row.manual = true;
    row.retry_at = None;
    if s.prefs.agent_links_declined.iter().any(|d| d == key) {
        let id = key.to_string();
        s.update_prefs(move |p| p.agent_links_declined.retain(|d| d != &id));
    }
    sync(s);
}

/// The person removed an agent link with `key` (or the computer itself):
/// never linked again on its own.
pub fn unlinked_by_user(s: &mut State, key: &str) {
    if key == THIS_MAC || s.prefs.agent_links_declined.iter().any(|d| d == key) {
        return;
    }
    let id = key.to_string();
    s.update_prefs(move |p| p.agent_links_declined.push(id));
}

/// A link to `forgotten` was removed on the focused computer: the computer
/// on the other side of This Mac's pair, if This Mac is one end.
pub fn forgotten_link(s: &mut State, forgotten: &str) {
    match &s.remote.registry.active {
        zlo_client::environments::Active::ThisMac => unlinked_by_user(s, forgotten),
        zlo_client::environments::Active::Environment(focused) => {
            let this_mac = super::tailnet_offer::this_mac_environment_id(s);
            if this_mac.as_deref() == Some(forgotten) {
                let focused = focused.clone();
                unlinked_by_user(s, &focused);
            }
        }
    }
}

/// The window came to the front: a blocked computer whose wait is over is
/// tried again.
pub fn window_active(s: &mut State) {
    let now = Instant::now();
    for row in s.remote.agent_links.rows.values_mut() {
        if row.running.is_none() && row.phase.blocked() && row.retry_at.is_none_or(|at| at <= now) {
            row.due = true;
        }
    }
}

/// Start the passes that are due and forget computers that went away.
/// Cheap when nothing is due; called from the app's poll.
pub fn sync(s: &mut State) {
    if s.fixture || s.remote.app_only {
        return;
    }
    let mut connections = super::config_sync::connections(s);
    let source = connections
        .iter()
        .position(|(key, _, _)| key == THIS_MAC)
        .map(|at| connections.swap_remove(at));
    let connected: HashSet<&str> = connections.iter().map(|(key, _, _)| key.as_str()).collect();
    s.remote
        .agent_links
        .rows
        .retain(|key, _| connected.contains(key.as_str()));
    let Some((_, source_generation, source)) = source else {
        return;
    };
    for (key, generation, target) in &connections {
        let state = &mut s.remote.agent_links;
        let row = state.rows.entry(key.clone()).or_default();
        let on = Some((source_generation, *generation));
        // A connection was replaced (even under the same computer's name):
        // what was learned on the old one is checked again on the new one.
        if row.on != on {
            row.running = None;
            row.phase = Phase::Pending;
        }
        if row.running.is_some() || !(row.phase == Phase::Pending || row.due) {
            continue;
        }
        let declined = s.prefs.agent_links_declined.iter().any(|d| d == key);
        let state = &mut s.remote.agent_links;
        let Some(row) = state.rows.get_mut(key) else {
            continue;
        };
        let make = make_links(row.manual, declined);
        row.manual = false;
        state.next_run += 1;
        let run = state.next_run;
        row.running = Some(run);
        row.on = on;
        row.due = false;
        let delivery = s.rt.delivery();
        let here = source.client().clone();
        let key = key.clone();
        // Only clients travel: no backend is dropped off the UI thread.
        target.spawn(move |there| async move {
            let make = match make {
                MakeLinks::Yes => true,
                MakeLinks::IfOwnComputer => owner_paired(&there).await,
                MakeLinks::No => false,
            };
            let result = if make {
                link_both_ways(&here, &there, NEW_LINK_ACCESS).await
            } else {
                check_both_ways(&here, &there).await
            };
            delivery.deliver(move |s, _| finished(s, &key, run, result));
        });
    }
}

pub(crate) fn finished(
    s: &mut State,
    key: &str,
    run: u64,
    result: Result<BothWays, ClientError>,
) -> bool {
    crate::energy::hit(crate::energy::C::UpdateJob);
    let Some(row) = s.remote.agent_links.rows.get_mut(key) else {
        return false;
    };
    if row.running != Some(run) {
        return false;
    }
    row.running = None;
    let made = matches!(&result, Ok(both)
        if both.here_to_there == LinkState::Linked || both.there_to_here == LinkState::Linked);
    row.phase = match result {
        Ok(both) => Phase::Done(both),
        Err(e) => {
            tracing::debug!(computer = %key, error = %e, "agent links not checked");
            Phase::Failed(super::first_line(&e.to_string()))
        }
    };
    if row.phase.blocked() {
        row.failures += 1;
        let wait = RETRY_FIRST
            .saturating_mul(1u32 << (row.failures - 1).min(16))
            .min(RETRY_MAX);
        row.retry_at = Some(Instant::now() + wait);
    } else {
        row.failures = 0;
        row.retry_at = None;
    }
    if made {
        // The Computers page shows the new links at once.
        super::linked::load_links(s);
    }
    true
}

/// How the Computers page words a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Quiet,
    Good,
    Warn,
}

/// One computer's agent-link line on the Computers page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    pub tone: Tone,
    /// "Link both ways" is offered.
    pub can_link: bool,
    /// The fix is "Turn on Tailscale access" here, in one click.
    pub access_here: bool,
}

/// The line under a saved computer, or `None` when there is nothing to
/// say (a Light install, This Mac itself, a computer not connected).
pub fn line(s: &State, key: &str, label: &str) -> Option<Line> {
    if s.remote.app_only || key == THIS_MAC {
        return None;
    }
    if !matches!(super::state_of(s, key), super::EnvState::Connected) {
        return None;
    }
    let here = zlo_client::os_words::THIS_COMPUTER_UPPER;
    let source_ready =
        s.fixture || matches!(super::state_of(s, THIS_MAC), super::EnvState::Connected);
    if !source_ready {
        return Some(Line {
            text: format!("Agent links need IronClaw running on {THIS_COMPUTER}"),
            tone: Tone::Quiet,
            can_link: false,
            access_here: false,
        });
    }
    let links = &s.remote.agent_links;
    if links.running(key) {
        return Some(Line {
            text: format!("Linking agents with {label}…"),
            tone: Tone::Quiet,
            can_link: false,
            access_here: false,
        });
    }
    let line = match links.phase(key) {
        None | Some(Phase::Pending) => Line {
            text: format!("Agents not linked with {label} yet"),
            tone: Tone::Quiet,
            can_link: true,
            access_here: false,
        },
        Some(Phase::Failed(why)) => Line {
            text: format!("Agent links with {label} not checked: {why}"),
            tone: Tone::Warn,
            can_link: true,
            access_here: false,
        },
        Some(Phase::Done(both)) => {
            let there_linux = target_is_linux(s, key);
            let here_linux = cfg!(target_os = "linux");
            let out = direction(
                &both.here_to_there,
                here,
                label,
                label,
                THIS_COMPUTER,
                there_linux,
            );
            let back = direction(
                &both.there_to_here,
                label,
                here,
                THIS_COMPUTER,
                label,
                here_linux,
            );
            let ok = both.here_to_there.is_linked() && both.there_to_here.is_linked();
            let warn = blocked(&both.here_to_there) || blocked(&both.there_to_here);
            Line {
                text: format!("{out} · {back}"),
                tone: if ok {
                    Tone::Good
                } else if warn {
                    Tone::Warn
                } else {
                    Tone::Quiet
                },
                can_link: !ok,
                access_here: matches!(
                    both.there_to_here,
                    LinkState::Blocked(Blocker::TargetUnreachableAddress)
                ) && super::tailnet_offer::access_offer(s),
            }
        }
    };
    Some(line)
}

/// Whether the computer `key` runs Linux, as the tailnet scan saw it.
pub(crate) fn target_is_linux(s: &State, key: &str) -> bool {
    s.remote.page.discovery.as_ref().is_some_and(|d| {
        d.found
            .iter()
            .any(|f| f.descriptor.environment_id == key && f.peer.os.eq_ignore_ascii_case("linux"))
    })
}

/// One direction, `from → to ✓` or what blocks it. `target_place` and
/// `holder_place` name the two computers inside a sentence; `target_linux`
/// adds the Linux-only Tailscale operator step.
fn direction(
    state: &LinkState,
    from: &str,
    to: &str,
    target_place: &str,
    holder_place: &str,
    target_linux: bool,
) -> String {
    match state {
        LinkState::Kept | LinkState::Linked => format!("{from} → {to} ✓"),
        LinkState::Blocked(Blocker::TargetUnreachableAddress) if target_linux => format!(
            "{from} can't reach {target_place} yet: turn on Tailscale access on {target_place} \
             (run `sudo tailscale set --operator=$USER` there first)"
        ),
        LinkState::Blocked(Blocker::TargetUnreachableAddress) => format!(
            "{from} can't reach {target_place} yet: turn on Tailscale access on {target_place}"
        ),
        LinkState::Blocked(Blocker::NotLinked) => format!("{from} → {to} not linked"),
        LinkState::Blocked(Blocker::HolderNeedsUpdate) => {
            format!("{from} → {to}: update IronClaw on {holder_place}")
        }
        LinkState::Blocked(Blocker::TargetNeedsUpdate) => {
            format!("{from} → {to}: update IronClaw on {target_place}")
        }
        LinkState::Blocked(Blocker::Failed(why)) => {
            format!("{from} → {to} failed: {}", super::first_line(why))
        }
    }
}

/// Tests outside this module: what the last pass for `key` came to.
#[cfg(test)]
pub(crate) fn set_phase_for_test(s: &mut State, key: &str, phase: Phase) {
    s.remote.agent_links.set_fixture(key, phase);
}

#[cfg(test)]
#[path = "agent_links_tests.rs"]
mod tests;
