//! Your own computers find each other on the tailnet without a trip to
//! Settings.
//!
//! - **The offer.** A ZLO computer of the same Tailscale owner that is not
//!   saved yet and takes one-click pairing shows as one quiet toast in the
//!   main window ("Studio is on your tailnet · Connect"). Connect pairs in
//!   that click and keeps the focus where it is (the computer joins as a
//!   warm peer, ready for "Runs on"); dismiss is remembered per computer
//!   (`Prefs::tailnet_offer_dismissed`).
//! - **Pairing back.** A pairing app names its own environment (the
//!   backend it runs) in `PairClient::environment_id`, and the backend keeps
//!   it on the device record. So when computer A's app paired with this one
//!   (one click, a code, a link or SSH), this app sees A among its own
//!   backend's devices and, on its next scan, pairs back with A through A's
//!   tailnet-identity route. Never for a peer-link device (a backend, not an
//!   app), and never for a computer that is not the owner's own. A failed
//!   pair-back is tried again on a later scan, waiting longer each time
//!   ([`BACK_OFF_FIRST`] doubling up to [`BACK_OFF_MAX`]).
//! - **Agents both ways.** Once a computer is saved and This Mac's backend
//!   runs, `agent_links` links their agents in both directions.
//! - **Tailscale access.** [`access_offer`] says when This Mac could accept
//!   Tailscale connections in one click (setup's Connect step offers it).
//!
//! No timer (README rule 4): a scan runs at launch (the first connection),
//! when the window comes back to the front after [`ACTIVATION_GAP`], and
//! when Settings → Computers opens (`pairing::opened`). Every scan lands in
//! [`discovered`].

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use zlo_client::environment_access::{DevicePairedBy, DeviceScope, DeviceSummary, PairingMethod};
use zlo_client::environments::THIS_MAC;
use zlo_client::tailnet::Found;

use super::pairing::{self, After};
use crate::state::{Conn, Page, State};

/// The window coming back scans again after this long.
pub const ACTIVATION_GAP: Duration = Duration::from_secs(60);
/// A failed pair-back waits this long before the next scan tries again,
/// doubling with each failure up to [`BACK_OFF_MAX`].
pub const BACK_OFF_FIRST: Duration = Duration::from_secs(30);
pub const BACK_OFF_MAX: Duration = Duration::from_secs(30 * 60);

/// One computer's failed pair-backs.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BackOff {
    pub(crate) failures: u32,
    pub(crate) retry_at: Instant,
}

impl BackOff {
    fn after(failures: u32, now: Instant) -> Self {
        let wait = BACK_OFF_FIRST
            .saturating_mul(1u32 << failures.saturating_sub(1).min(16))
            .min(BACK_OFF_MAX);
        Self {
            failures,
            retry_at: now + wait,
        }
    }
}

/// `State::remote.offer`.
#[derive(Default)]
pub struct TailnetOffer {
    launch_scanned: bool,
    scanned_at: Option<Instant>,
    /// Scans asked for (tests read the moments from it).
    pub(crate) scans: u32,
    /// This Mac's own devices are being read: the offer waits, so a
    /// computer about to be paired back never flashes up as an offer.
    pub(crate) checking: bool,
    /// The computer being paired back with now.
    pub(crate) backing: Option<String>,
    /// Computers whose pair-back failed, and when to try again.
    pub(crate) back_off: HashMap<String, BackOff>,
    /// The computer the offer's Connect is pairing with.
    pub connecting: Option<String>,
    /// The offer's last failure: (environment id, what went wrong).
    pub error: Option<(String, String)>,
    /// Computers whose turned-down token was quietly re-paired by tailnet
    /// identity this launch (`connect`): once each, then "Pair again".
    pub(crate) repaired: HashSet<String>,
}

/// One computer the main window offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub environment_id: String,
    pub label: String,
    pub origin: String,
}

// ── scan moments ─────────────────────────────────────────────────────────

/// The app connected: the first time this launch, scan.
pub fn connected(s: &mut State) {
    if std::mem::replace(&mut s.remote.offer.launch_scanned, true) {
        return;
    }
    scan(s);
}

/// The window came to the front: scan again once the last one is old.
pub fn window_active(s: &mut State) {
    if s.remote
        .offer
        .scanned_at
        .is_none_or(|at| at.elapsed() >= ACTIVATION_GAP)
    {
        scan(s);
    }
}

fn scan(s: &mut State) {
    let offer = &mut s.remote.offer;
    offer.scans += 1;
    offer.scanned_at = Some(Instant::now());
    // Tests never run `tailscale status` on the machine running them.
    if cfg!(test) {
        return;
    }
    pairing::discover(s);
}

/// A tailnet scan landed (`pairing::discover`): read This Mac's devices
/// when an unsaved computer of the owner is there, to pair back with it.
pub fn discovered(s: &mut State) {
    s.remote.offer.scanned_at = Some(Instant::now());
    if candidates(s).is_empty() || s.fixture {
        return;
    }
    let done =
        |s: &mut State,
         result: Result<zlo_client::environment_access::DeviceList, zlo_client::ClientError>,
         _: &mut rune::Tx| {
            s.remote.offer.checking = false;
            match result {
                Ok(list) => devices_read(s, &list.devices),
                Err(e) => {
                    tracing::debug!(error = %e, "this computer's devices not read for pairing back")
                }
            }
        };
    if !super::backend_is_remote(s) && matches!(s.conn, Conn::Ready) && s.rt.backend.is_some() {
        s.remote.offer.checking = true;
        crate::jobs::run(
            s,
            "devices for pairing back",
            |c| async move { c.devices().await },
            done,
        );
    } else if super::peers::get(s, THIS_MAC).is_some() {
        s.remote.offer.checking = true;
        super::peers::run(
            s,
            THIS_MAC,
            "devices for pairing back",
            |c| async move { c.devices().await },
            done,
        );
    }
}

/// This Mac's devices, read after a scan: pair back with the first
/// computer that paired here by tailnet identity.
pub(crate) fn devices_read(s: &mut State, devices: &[DeviceSummary]) {
    if s.remote.page.busy.is_some() {
        // Another pairing runs; the next scan tries again.
        return;
    }
    let Some(target) = pair_back_target(s, devices) else {
        return;
    };
    tracing::debug!(computer = %target.environment_id, "pairing back with a computer that paired here");
    s.remote.offer.backing = Some(target.environment_id.clone());
    pairing::one_click_with(s, target.origin, target.label, After::Back);
}

/// The computer to pair back with: one of the owner's, unsaved, one-click,
/// that holds a live app device on This Mac's backend with the owner's
/// authority, and whose last failed pair-back has waited long enough.
///
/// The environment id on a device record is what the pairing app claimed,
/// so only a device the owner trusts fully vouches for it: one paired by
/// tailnet identity, or by a code with every scope (`access:manage`
/// included). A narrower code's device never triggers a pair-back.
pub(crate) fn pair_back_target(s: &State, devices: &[DeviceSummary]) -> Option<Offer> {
    let now = chrono::Utc::now();
    let paired_here: HashSet<&str> = devices
        .iter()
        .filter(|d| d.peer_link.is_none() && d.revoked_at.is_none())
        .filter(|d| d.expires_at.is_none_or(|at| at > now))
        .filter(|d| vouches_for_pair_back(d))
        .filter_map(|d| d.environment_id.as_deref())
        .collect();
    // A computer closed in the offer or removed here stays away until the
    // person connects it again from Settings → Computers.
    let dismissed = &s.prefs.tailnet_offer_dismissed;
    let at = Instant::now();
    candidates(s).into_iter().find(|o| {
        paired_here.contains(o.environment_id.as_str())
            && s.remote
                .offer
                .back_off
                .get(&o.environment_id)
                .is_none_or(|b| b.retry_at <= at)
            && !dismissed.contains(&o.environment_id)
    })
}

/// Whether a device on This Mac's backend speaks for its computer with the
/// owner's authority (see [`pair_back_target`]).
fn vouches_for_pair_back(device: &DeviceSummary) -> bool {
    match device.paired_by {
        DevicePairedBy::TailnetIdentity => true,
        DevicePairedBy::OneTimeCode => DeviceScope::ALL
            .iter()
            .all(|scope| device.scopes.contains(scope)),
    }
}

// ── the offer ────────────────────────────────────────────────────────────

/// Unsaved computers of the owner that take one-click pairing.
fn candidates(s: &State) -> Vec<Offer> {
    let own = this_mac_environment_id(s);
    pairing::found_unsaved(s)
        .into_iter()
        .filter(|f| one_click_own(f))
        .filter(|f| own.as_deref() != Some(f.descriptor.environment_id.as_str()))
        .map(|f| Offer {
            environment_id: f.descriptor.environment_id.clone(),
            label: f.descriptor.label.clone(),
            origin: f.origin.clone(),
        })
        .collect()
}

fn one_click_own(f: &Found) -> bool {
    f.peer.is_self_owner
        && f.descriptor
            .pairing
            .contains(&PairingMethod::TailnetIdentity)
}

/// What the main window offers now, if anything: not on Settings →
/// Computers (its own list is there), not over setup, not while This Mac's
/// devices are read, and never a computer dismissed or being paired back.
pub fn offer(s: &State) -> Option<Offer> {
    if s.page == Page::Computers || s.remote.offer.checking || crate::onboarding::wizard_shown(s) {
        return None;
    }
    let dismissed = &s.prefs.tailnet_offer_dismissed;
    candidates(s).into_iter().find(|o| {
        !dismissed.contains(&o.environment_id)
            && s.remote.offer.backing.as_deref() != Some(o.environment_id.as_str())
    })
}

/// The offer's Connect.
pub fn connect(s: &mut State, environment_id: &str) {
    if s.remote.page.busy.is_some() {
        return;
    }
    let Some(o) = candidates(s)
        .into_iter()
        .find(|o| o.environment_id == environment_id)
    else {
        return;
    };
    let offer = &mut s.remote.offer;
    offer.connecting = Some(o.environment_id.clone());
    offer.error = None;
    pairing::one_click_with(s, o.origin, o.label, After::Stay);
}

/// The offer's close: never offered again on this computer.
pub fn dismiss(s: &mut State, environment_id: &str) {
    let id = environment_id.to_string();
    if s.remote.offer.connecting.as_deref() == Some(id.as_str()) {
        return;
    }
    s.remote.offer.error = None;
    s.update_prefs(move |p| {
        if !p.tailnet_offer_dismissed.contains(&id) {
            p.tailnet_offer_dismissed.push(id);
        }
    });
}

/// A pairing started here (`After::Stay` or `After::Back`) failed.
pub(crate) fn failed(s: &mut State, message: String, after: After) {
    match after {
        After::Stay => {
            if let Some(id) = s.remote.offer.connecting.take() {
                s.remote.offer.error = Some((id, message));
            }
        }
        After::Back => {
            tracing::debug!(error = %message, "pairing back failed");
            let offer = &mut s.remote.offer;
            if let Some(id) = offer.backing.take() {
                let failures = offer.back_off.get(&id).map_or(0, |b| b.failures) + 1;
                offer
                    .back_off
                    .insert(id, BackOff::after(failures, Instant::now()));
            }
        }
        After::Switch => {}
    }
}

/// A pairing started here saved its computer.
pub(crate) fn succeeded(s: &mut State, environment_id: &str) {
    let offer = &mut s.remote.offer;
    if offer.connecting.as_deref() == Some(environment_id) {
        offer.connecting = None;
    }
    if offer.backing.as_deref() == Some(environment_id) {
        offer.backing = None;
    }
    offer.back_off.remove(environment_id);
    offer.error = None;
}

/// A computer was paired again by hand: a past dismissal or removal no
/// longer keeps it away (removing a computer is reversible).
pub(crate) fn undismiss(s: &mut State, environment_id: &str) {
    if !s
        .prefs
        .tailnet_offer_dismissed
        .iter()
        .any(|id| id == environment_id)
    {
        return;
    }
    let id = environment_id.to_string();
    s.update_prefs(move |p| p.tailnet_offer_dismissed.retain(|d| d != &id));
}

/// This Mac's own environment id (its backend's descriptor), sent when
/// pairing so the other computer's app can pair back.
pub fn this_mac_environment_id(s: &State) -> Option<String> {
    if !super::backend_is_remote(s) && !super::env_override() {
        return s
            .remote
            .descriptor
            .as_ref()
            .map(|d| d.environment_id.clone());
    }
    super::peers::get(s, THIS_MAC)
        .and_then(|p| p.descriptor())
        .map(|d| d.environment_id.clone())
}

/// A client for This Mac's own backend, when one is connected (focused or
/// as a peer).
pub(crate) fn this_mac_client(s: &State) -> Option<zlo_client::Client> {
    super::config_sync::connections(s)
        .into_iter()
        .find(|(key, _, _)| key == THIS_MAC)
        .map(|(_, _, backend)| backend.client().clone())
}

// ── Tailscale access in one click ────────────────────────────────────────

/// This Mac runs its backend with Tailscale up and HTTPS ready, but does
/// not accept Tailscale connections yet: one click (`remote enable`) would.
pub fn access_offer(s: &State) -> bool {
    use zlo_client::tailnet::TailscaleState;
    let ready = matches!(
        s.remote.page.tailscale_state.as_ref(),
        Some(TailscaleState::Running(info))
            if info.https_ready && !info.dns_name.is_empty() && !info.tailnet_name.is_empty()
    );
    ready
        && !s.remote.app_only
        && s.remote.registry.run_local_backend
        && !super::backend_is_remote(s)
        && (s.rt.backend.is_some() || s.fixture)
        && !pairing::remote_access_on(s)
}

#[cfg(test)]
#[path = "tailnet_offer_tests.rs"]
mod tests;
