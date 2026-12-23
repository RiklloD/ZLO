//! The computers ZLO works on (T3 Code's environments, with Tailscale for
//! the relay), and the one switch for "the backend runs on another
//! computer". Features that touch this Mac's disk, shell, git or
//! permissions on the backend's behalf ask [`backend_is_remote`] first and
//! take their remote branch (phase 7 of the remote environments plan).
//!
//! The registry is `~/Library/Application Support/ZLO/environments.json`
//! (no secrets; `zlo_client::environments`), each computer's device token
//! sits in the Keychain (`zlo_client::keychain`), and one computer is
//! active at a time. `connect.rs` resolves and opens a connection (the
//! descriptor first, every time), `pairing.rs` adds computers and runs the
//! Computers page's actions, `tunnel.rs` keeps the SSH route's tunnel.
//!
//! A Light bundle (`bundle.sh --light`, no `zlo-backend` inside) is
//! app-only ([`RemoteState::app_only`]): no backend on this Mac, This Mac
//! is not offered, and with no computer yet the window is "Add a
//! computer" ([`needs_computer`]). Plan:
//! `docs/internal/plans/2026-11-08-zlo-remote-environments.md`.

pub mod agent_links;
pub mod config_sync;
pub(crate) mod connect;
pub mod everything;
pub(crate) mod failback;
pub mod inbox_stream;
pub mod link_tasks;
pub mod linked;
pub mod pairing;
pub mod peers;
pub(crate) mod silence;
pub mod tailnet_offer;
pub mod thread_move;
pub mod tunnel;
pub mod updates;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use zlo_client::environment_access::EnvironmentDescriptor;
use zlo_client::environments::{self, Active, LegacyGateway, Registry, SavedEnvironment, host_of};
use zlo_client::keychain::TokenStore;
use zlo_client::tailnet::Discovery;

use crate::jobs::Generation;
use crate::onboarding::gateway::Computer;
use crate::state::{Conn, State};

/// How long a computer gets to answer with its descriptor.
const DESCRIPTOR_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

pub use connect::{connect, switch_to};

/// Every async gateway completion is tagged with the connection it was
/// asked on; one from an earlier connection (another computer, or before a
/// reconnect) is dropped (`jobs::run`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnTag {
    pub environment: String,
    pub generation: Generation,
}

/// What the Computers page says about one computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvState {
    Connected,
    Connecting,
    /// It gave no answer lately; ZLO keeps looking for it.
    Silent,
    /// Its tailnet peer is offline.
    Asleep,
    /// Not usable until someone acts (re-pair, update a side), or not
    /// reachable on the last try.
    Blocked(String),
    Saved,
}

pub struct RemoteState {
    pub registry: Registry,
    /// `environments.json` could not be read: the connect screen says so
    /// and nothing starts a backend on this Mac.
    pub registry_error: Option<String>,
    /// The old `gateway.json` computer, not moved into the registry yet.
    pub legacy: Option<LegacyGateway>,
    /// ...and it is the computer in use (there was no registry yet).
    pub legacy_active: bool,
    pub tokens: Arc<dyn TokenStore>,
    /// The live connection's tag (`jobs::run`).
    pub tag: ConnTag,
    /// The connected computer's descriptor (`None` for a backend too old
    /// to serve one, this Mac only).
    pub descriptor: Option<EnvironmentDescriptor>,
    /// The last problem per computer (`environment_id`).
    pub problems: HashMap<String, String>,
    /// The thread last open per computer key, reopened on switching back.
    pub last_thread: HashMap<String, String>,
    /// Explicit intent to open a specific thread on a specific computer once
    /// focus lands there (`peers::focus_thread`). Takes precedence over the
    /// draft default computer and `last_thread`, even when absent from inbox.
    pub pending_thread: Option<PendingThread>,
    /// The computer whose landing keeps the Settings page in view
    /// (`peers::focus_settings`): switching from a machine-scoped page shows
    /// the same page for the other computer instead of its last thread.
    pub keep_settings_on: Option<String>,
    /// The inbox push streams open now (`inbox_stream`).
    pub inbox_streams: inbox_stream::InboxStreams,
    /// Configuration sync between this computer and the others (`config_sync`).
    pub config_sync: config_sync::ConfigSync,
    /// Agents linked both ways with every connected computer (`agent_links`).
    pub agent_links: agent_links::AgentLinks,
    /// Bumped by every explicit move of the focus (`peers::focus`,
    /// `peers::focus_thread`): a deferred handover runs only while it is
    /// still the latest one asked. Connect retries do not touch it.
    pub navigation: crate::jobs::Generation,
    /// A switch in flight: the old screen stays until the new one answers.
    pub switching: Option<Switching>,
    pub page: pairing::PageState,
    /// Own computers found on the tailnet: the offer, pairing back
    /// (`tailnet_offer.rs`).
    pub offer: tailnet_offer::TailnetOffer,
    /// The SSH tunnel the connection in use goes through (`tunnel::key`).
    pub tunnel: Option<String>,
    /// The computer in use does not answer (`silence.rs`).
    pub silence: Option<silence::Silence>,
    /// A Light bundle: this Mac never runs a backend and is not offered
    /// as a computer.
    pub app_only: bool,
    /// "Check for updates" / "Update all machines" rows (`updates.rs`).
    pub updates: updates::UpdatesState,
    /// Every computer's CLIs and the "update everything" run (`everything.rs`).
    pub everything: everything::EverythingState,
    /// Which route of the computer in use answered (0 = its first).
    pub route_rank: usize,
    /// Linked environments and agent requests (`linked.rs`).
    pub linked: linked::LinkedState,
    /// What each linked computer runs for this one (`link_tasks.rs`).
    pub link_tasks: link_tasks::LinkTasksState,
    /// Background connections to every non-focused usable computer (`peers.rs`).
    pub peers: peers::Peers,
    /// "Continue on another computer" in flight, and the last failure (`thread_move.rs`).
    pub thread_move: thread_move::ThreadMoveState,
    /// Cached computer-use readiness of the focused backend, when last queried.
    pub focused_computer_readiness: Option<zlo_client::computer_use::ComputerUseReadiness>,
    /// Tests: injectable path for `save_registry` (so tests write to a temp dir
    /// instead of skipping the write or touching the real settings folder).
    #[cfg(test)]
    pub registry_path: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingThread {
    pub computer: String,
    pub thread_id: String,
    /// The connect attempt (`workspace.connect_gen`) this intent rides on;
    /// `None` for a warm handover, which lands in the same step. A newer
    /// attempt makes it stale.
    pub attempt: Option<crate::jobs::Generation>,
}

impl PendingThread {
    /// Still the navigation in flight: a newer connect attempt has not
    /// replaced the one it was asked with.
    pub fn live(&self, s: &State) -> bool {
        self.attempt.is_none_or(|g| g == s.workspace.connect_gen)
    }
}

#[derive(Clone, Debug)]
pub struct Switching {
    pub target: Active,
    pub previous: Active,
}

impl Default for RemoteState {
    fn default() -> Self {
        Self {
            registry: Registry::default(),
            registry_error: None,
            legacy: None,
            legacy_active: false,
            tokens: default_tokens(),
            tag: ConnTag::default(),
            descriptor: None,
            problems: HashMap::new(),
            last_thread: HashMap::new(),
            pending_thread: None,
            keep_settings_on: None,
            inbox_streams: Default::default(),
            config_sync: config_sync::ConfigSync::default(),
            agent_links: agent_links::AgentLinks::default(),
            navigation: Default::default(),
            switching: None,
            page: Default::default(),
            offer: Default::default(),
            tunnel: None,
            silence: None,
            app_only: false,
            updates: Default::default(),
            everything: Default::default(),
            route_rank: 0,
            linked: Default::default(),
            link_tasks: Default::default(),
            peers: Default::default(),
            thread_move: Default::default(),
            focused_computer_readiness: None,
            #[cfg(test)]
            registry_path: None,
        }
    }
}

#[cfg(not(test))]
fn default_tokens() -> Arc<dyn TokenStore> {
    if rune::is_headless() {
        // Scenes and scripts never touch the user's Keychain.
        Arc::new(zlo_client::keychain::MemoryTokens::default())
    } else {
        Arc::new(zlo_client::keychain::Keychain)
    }
}

#[cfg(test)]
fn default_tokens() -> Arc<dyn TokenStore> {
    Arc::new(zlo_client::keychain::MemoryTokens::default())
}

// ── launch ───────────────────────────────────────────────────────────────

/// What `main` reads before the window exists: the registry and any
/// `gateway.json` still to move.
pub struct Launch {
    registry: Result<Option<Registry>, String>,
    legacy: Option<LegacyGateway>,
}

fn config_dir() -> Option<PathBuf> {
    dirs::config_dir()
}

pub fn registry_path() -> Option<PathBuf> {
    config_dir().map(|d| environments::registry_file(&d))
}

fn legacy_path() -> Option<PathBuf> {
    config_dir().map(|d| environments::legacy_file(&d))
}

/// The problem line for an unreadable `gateway.json` with no computers
/// list beside it. "Use this Mac" clears it by saving a list.
fn legacy_unreadable(error: &str) -> String {
    format!("ZLO could not read the computer it was paired with (gateway.json): {error}")
}

impl Launch {
    pub fn read() -> Self {
        let registry = match registry_path() {
            Some(path) => environments::load_registry(&path).map_err(|e| e.0),
            None => Ok(None),
        };
        let legacy = legacy_path().map(|p| environments::load_legacy(&p).map_err(|e| e.0));
        Self::from_files(registry, legacy)
    }

    /// The launch decision from what the two files held.
    fn from_files(
        mut registry: Result<Option<Registry>, String>,
        legacy: Option<Result<Option<LegacyGateway>, String>>,
    ) -> Self {
        let legacy = match legacy {
            Some(Ok(legacy)) => legacy,
            Some(Err(e)) => {
                // Not moved, not deleted: it stays for the next launch.
                tracing::warn!(error = %e, "old paired computer unreadable");
                if matches!(registry, Ok(None)) {
                    // With no computers list yet, that file decides which
                    // computer is in use: unreadable, it is a connection
                    // problem, never a silent "This Mac".
                    registry = Err(legacy_unreadable(&e));
                }
                None
            }
            None => None,
        };
        Self { registry, legacy }
    }

    /// The legacy computer is the one in use: it was paired and there is
    /// no registry yet to say otherwise.
    fn legacy_active(&self) -> bool {
        self.legacy.is_some() && matches!(self.registry, Ok(None))
    }

    /// Whether ZLO may start this Mac's backend at launch.
    pub fn runs_local_backend(&self) -> bool {
        !crate::service::light_bundle()
            && local_backend_allowed(
                self.registry
                    .as_ref()
                    .map(|r| r.clone().unwrap_or_default()),
                self.legacy_active(),
                env_override(),
            )
    }
}

/// The start decision: never with `IRONCLAW_DESKTOP_URL`, an unreadable
/// registry, a computer not yet moved from `gateway.json`, or the switch off.
/// Stays on while another computer has the focus so This Mac runs as a peer.
pub fn local_backend_allowed(
    registry: Result<Registry, &String>,
    legacy_active: bool,
    env_override: bool,
) -> bool {
    !env_override && !legacy_active && registry.is_ok_and(|r| r.runs_local_backend())
}

pub fn env_override() -> bool {
    std::env::var("IRONCLAW_DESKTOP_URL").is_ok_and(|v| !v.trim().is_empty())
}

impl RemoteState {
    /// Take what `main` read.
    pub fn launched(&mut self, launch: Launch) {
        self.legacy_active = launch.legacy_active();
        self.legacy = launch.legacy;
        match launch.registry {
            Ok(registry) => self.registry = registry.unwrap_or_default(),
            Err(e) => self.registry_error = Some(e),
        }
        self.set_app_only(crate::service::light_bundle());
    }

    /// App-only: a list left on This Mac (by the full app, or by default)
    /// starts on the first saved computer instead (in memory; the next pick
    /// is saved).
    pub fn set_app_only(&mut self, app_only: bool) {
        self.app_only = app_only;
        if app_only
            && self.registry.active == Active::ThisMac
            && let Some(first) = self.registry.environments.first()
        {
            self.registry.active = Active::Environment(first.environment_id.clone());
        }
    }
}

/// Whether ZLO may run (start, restart) the backend on this Mac now.
pub fn runs_local_backend(s: &State) -> bool {
    !s.remote.app_only
        && local_backend_allowed(
            match &s.remote.registry_error {
                Some(e) => Err(e),
                None => Ok(s.remote.registry.clone()),
            },
            s.remote.legacy_active,
            env_override(),
        )
}

/// Tell the service supervisor what it may do, and start the backend
/// when it may (it is a no-op when one already runs).
pub fn sync_local_backend(s: &State) {
    let allowed = runs_local_backend(s);
    crate::service::set_allowed(allowed);
    if allowed && !s.fixture {
        crate::service::start();
    }
}

/// Write the registry (small; on the UI thread, so writes stay ordered).
pub fn save_registry(s: &mut State) -> Result<(), String> {
    if s.fixture {
        return Ok(());
    }
    let bytes = s.remote.registry.to_json().map_err(|e| e.to_string())?;
    // Tests write their own temp registry at once, to read it back.
    #[cfg(test)]
    {
        let Some(path) = s.remote.registry_path.clone() else {
            return Ok(());
        };
        crate::persist::atomic_write(&path, &bytes).map_err(|e| {
            tracing::warn!(error = %e, "computers list not saved");
            format!("ZLO could not save its list of computers: {e}")
        })?;
    }
    // The app's ordered writer saves it off the UI thread (a temp file
    // renamed over the old one, retried if it fails; quit flushes it).
    #[cfg(not(test))]
    {
        let path = registry_path().ok_or(zlo_client::mac_or!(
            "No settings folder on this Mac.",
            "No settings folder on this computer."
        ))?;
        crate::persist::global().write(path, bytes);
    }
    // A registry written by hand is the new truth.
    s.remote.registry_error = None;
    Ok(())
}

/// The failed screen's "Use this Mac": an explicit pick, saved. An
/// unreadable computers list is set aside (`environments.json.unreadable`)
/// and a fresh one started; a `gateway.json` computer stays to be moved.
pub fn use_this_mac(s: &mut State) {
    // An explicit pick: a handover still queued for an earlier one is over.
    s.remote.navigation.bump();
    s.remote.pending_thread = None;
    s.remote.keep_settings_on = None;
    if s.remote.registry_error.take().is_some()
        && let Some(path) = registry_path()
    {
        let aside = path.with_extension("json.unreadable");
        if let Err(e) = std::fs::rename(&path, &aside) {
            tracing::warn!(error = %e, "unreadable computers list not set aside");
        }
        s.remote.registry = Registry::default();
    }
    s.remote.legacy_active = false;
    s.remote.registry.active = Active::ThisMac;
    s.remote.switching = None;
    s.remote.pending_thread = None;
    if let Err(e) = save_registry(s) {
        tracing::warn!(error = %e, "computer pick not saved");
    }
    s.workspace.connect_attempt = 0;
    s.launched = std::time::Instant::now();
    connect(s);
}

/// Delete `gateway.json` after its computer was saved in the registry.
fn forget_legacy(s: &mut State) {
    s.remote.legacy = None;
    s.remote.legacy_active = false;
    if s.fixture {
        return;
    }
    if let Some(path) = legacy_path()
        && let Err(e) = std::fs::remove_file(&path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(error = %e, "old paired computer file not removed");
    }
}

/// The shared network runtime for calls made without a connection yet
/// (descriptors, pairing, discovery). `None` if it cannot start.
pub(crate) fn net() -> Option<&'static tokio::runtime::Runtime> {
    static NET: OnceLock<Option<tokio::runtime::Runtime>> = OnceLock::new();
    NET.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("zlo-remote")
            .enable_all()
            .build()
            .map_err(|e| tracing::warn!(error = %e, "remote network runtime did not start"))
            .ok()
    })
    .as_ref()
}

// ── queries ──────────────────────────────────────────────────────────────

/// The backend ZLO talks to is not on this Mac.
pub fn backend_is_remote(s: &State) -> bool {
    matches!(s.onboarding.computer, Computer::Remote(_))
}

/// The computer the backend runs on, for "Runs on <computer>" lines.
pub fn computer_label(s: &State) -> String {
    s.onboarding.computer.label()
}

/// App-only with no computer to work on: the window asks for one.
pub fn needs_computer(s: &State) -> bool {
    s.remote.app_only
        && s.remote.registry.active == Active::ThisMac
        && !s.remote.legacy_active
        && s.remote.registry_error.is_none()
        && !env_override()
}

/// The remote's SSH destination (`user@host` of its SSH route, else its
/// tailnet name or address), `None` on this Mac.
pub fn ssh_host(s: &State) -> Option<String> {
    let Computer::Remote(r) = &s.onboarding.computer else {
        return None;
    };
    let routes = &s.remote.registry.get(&r.environment_id)?.routes;
    if let Some(target) = routes
        .iter()
        .filter(|r| r.kind == environments::RouteKind::Ssh)
        .find_map(|r| zlo_client::ssh::SshTarget::from_url(&r.url).ok())
    {
        return Some(target.destination());
    }
    Some(host_of(&routes.first()?.url).to_string())
}

/// How a file picked from this Mac's disk reaches the backend.
pub fn attachment_backend(s: &State) -> zlo_client::attachments::Backend {
    if backend_is_remote(s) {
        zlo_client::attachments::Backend::Remote
    } else {
        zlo_client::attachments::Backend::Local
    }
}

/// A send to a remote backend refuses files staged by this Mac's path.
pub fn check_outgoing(
    s: &State,
    files: &[zlo_client::attachments::StagedFile],
) -> Result<(), String> {
    if backend_is_remote(s) {
        zlo_client::attachments::local_paths_for_remote(files)
    } else {
        Ok(())
    }
}

/// The one-line reason a local-only feature is off while remote.
pub fn unavailable_line(computer: &str) -> String {
    format!("Runs on {computer} — not available remotely yet")
}

/// The key drafts, the selected thread and caches are scoped by.
pub fn scope(s: &State) -> String {
    s.onboarding.computer.key()
}

/// A completion asked on `tag` still applies.
pub fn lands(s: &State, tag: &ConnTag) -> bool {
    s.remote.tag == *tag
}

/// A completion asked on `tag` came from the computer still in use, over
/// a connection since replaced by another of its routes (a route refresh
/// keeps the environment and takes a new generation, `connect::adopt`).
pub fn same_computer(s: &State, tag: &ConnTag) -> bool {
    s.remote.tag.environment == tag.environment && s.remote.tag.generation != tag.generation
}

/// Keep the focused computer's tunnel and every peer's tunnel open; close
/// all others.
pub(crate) fn retain_tunnels(s: &State) {
    let mut keep = s.remote.peers.tunnel_keys();
    if let Some(t) = s.remote.tunnel.as_deref() {
        keep.push(t);
    }
    tunnel::retain_many(&keep);
}

fn active_key(active: &Active) -> String {
    match active {
        Active::ThisMac => environments::THIS_MAC.to_string(),
        Active::Environment(id) => id.clone(),
    }
}

/// The saved computers, in the registry's order.
pub fn saved(s: &State) -> &[SavedEnvironment] {
    &s.remote.registry.environments
}

/// One computer's state (`key`: `this-mac` or an environment id).
pub fn state_of(s: &State, key: &str) -> EnvState {
    if let Some(sw) = &s.remote.switching
        && active_key(&sw.target) == key
    {
        return EnvState::Connecting;
    }
    let active = s.onboarding.computer.key() == key
        && (key == environments::THIS_MAC || s.rt.backend.is_some() || s.fixture);
    if active {
        match &s.conn {
            Conn::Ready => return silence::state(s).unwrap_or(EnvState::Connected),
            Conn::Connecting => return EnvState::Connecting,
            Conn::Failed { .. } => {}
        }
    }
    if let Some(peer) = peers::get(s, key) {
        return match &peer.conn {
            peers::PeerConn::Ready => EnvState::Connected,
            peers::PeerConn::Connecting if peer.silent() => EnvState::Silent,
            peers::PeerConn::Connecting => EnvState::Connecting,
            peers::PeerConn::Asleep => EnvState::Asleep,
            peers::PeerConn::Failed(why) => EnvState::Blocked(why.clone()),
        };
    }
    if asleep(s, key) {
        return EnvState::Asleep;
    }
    if let Some(problem) = s.remote.problems.get(key) {
        return EnvState::Blocked(problem.clone());
    }
    if active && let Conn::Failed { message, .. } = &s.conn {
        return EnvState::Blocked(first_line(message));
    }
    EnvState::Saved
}

fn first_line(message: &str) -> String {
    message.lines().next().unwrap_or_default().to_string()
}

/// A saved computer whose tailnet peer reports `Online: false`.
fn asleep(s: &State, key: &str) -> bool {
    let (Some(discovery), Some(env)) = (&s.remote.page.discovery, s.remote.registry.get(key))
    else {
        return false;
    };
    asleep_in(discovery, env)
}

fn asleep_in(discovery: &Discovery, env: &SavedEnvironment) -> bool {
    env.routes.iter().any(|route| {
        let host = host_of(&route.url).to_ascii_lowercase();
        discovery
            .peers
            .iter()
            .any(|p| p.dns_name == host && !p.online)
    })
}

#[cfg(test)]
mod tests;
