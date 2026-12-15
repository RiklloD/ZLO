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
//!   it on the device record. So when computer A paired with this one by
//!   tailnet identity, this app sees A among its own backend's devices and,
//!   on its next scan, pairs back with A through A's normal tailnet-identity
//!   route. Never for code, link, SSH or peer-link devices, and never for a
//!   computer that is not the owner's own.
//! - **Tailscale access.** [`access_offer`] says when This Mac could accept
//!   Tailscale connections in one click (setup's Connect step offers it).
//!
//! No timer (README rule 4): a scan runs at launch (the first connection),
//! when the window comes back to the front after [`ACTIVATION_GAP`], and
//! when Settings → Computers opens (`pairing::opened`). Every scan lands in
//! [`discovered`].

use std::collections::HashSet;
use std::time::{Duration, Instant};

use zlo_client::environment_access::{DevicePairedBy, DeviceSummary, PairingMethod};
use zlo_client::environments::THIS_MAC;
use zlo_client::tailnet::Found;

use super::pairing::{self, After};
use crate::state::{Conn, Page, State};

/// The window coming back scans again after this long.
pub const ACTIVATION_GAP: Duration = Duration::from_secs(60);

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
    /// Computers this launch already tried to pair back with.
    tried: HashSet<String>,
    /// The computer the offer's Connect is pairing with.
    pub connecting: Option<String>,
    /// The offer's last failure: (environment id, what went wrong).
    pub error: Option<(String, String)>,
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
    s.remote.offer.tried.insert(target.environment_id.clone());
    pairing::one_click_with(s, target.origin, target.label, After::Back);
}

/// The computer to pair back with: one of the owner's, unsaved, one-click,
/// that holds a live tailnet-identity device on This Mac's backend.
pub(crate) fn pair_back_target(s: &State, devices: &[DeviceSummary]) -> Option<Offer> {
    let now = chrono::Utc::now();
    let paired_here: HashSet<&str> = devices
        .iter()
        .filter(|d| d.paired_by == DevicePairedBy::TailnetIdentity)
        .filter(|d| d.peer_link.is_none() && d.revoked_at.is_none())
        .filter(|d| d.expires_at.is_none_or(|at| at > now))
        .filter_map(|d| d.environment_id.as_deref())
        .collect();
    // A computer closed in the offer or removed here stays away until the
    // person connects it again from Settings → Computers.
    let dismissed = &s.prefs.tailnet_offer_dismissed;
    candidates(s).into_iter().find(|o| {
        paired_here.contains(o.environment_id.as_str())
            && !s.remote.offer.tried.contains(&o.environment_id)
            && !dismissed.contains(&o.environment_id)
    })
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
            && (!s.remote.offer.tried.contains(&o.environment_id)
                || s.remote.offer.connecting.as_deref() == Some(o.environment_id.as_str()))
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
        After::Back => tracing::debug!(error = %message, "pairing back failed"),
        After::Switch => {}
    }
}

/// A pairing started here saved its computer.
pub(crate) fn succeeded(s: &mut State, environment_id: &str) {
    let offer = &mut s.remote.offer;
    if offer.connecting.as_deref() == Some(environment_id) {
        offer.connecting = None;
    }
    offer.error = None;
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
