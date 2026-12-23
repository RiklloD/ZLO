//! What Settings → Computers (and setup's Connect step) do: find IronClaw
//! on the tailnet, pair a computer (one click, a code, a link, or over SSH
//! with `user@host`), remove one,
//! the "Run IronClaw on this Mac" switch, and for the active computer its
//! pairing codes, paired devices and remote access.
//!
//! Gateway calls on the active computer go through `jobs::run`, so a reply
//! that lands after a switch is dropped; pairing and discovery run on the
//! shared network runtime (`remote::net`) since there is no token yet.

use std::time::Duration;

use rune::TextEdit;
use serde::Deserialize;
use zlo_client::environment_access::{DeviceSummary, PairClient};
use zlo_client::environments::{self, Active, PairingInput, Route, parse_pairing_input};
use zlo_client::pairing::{PairError, Paired};
use zlo_client::tailnet::{self, Discovery, Found, TailscaleState};
use zlo_client::{Backend, ClientError};

use crate::jobs::{self, Generation};
use crate::state::State;

/// Which secondary manual-pairing tab is open under "Other ways".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AddVia {
    #[default]
    Link,
    Ssh,
}

/// Access level for a newly paired device / phone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PairingScope {
    /// Full operator control (chat, tools, approvals, settings).
    #[default]
    Full,
    /// Read-only observer (watch threads, runs, notifications).
    ReadOnly,
}

impl PairingScope {
    pub fn request(self) -> zlo_client::environment_access::PairingCodeRequest {
        match self {
            Self::Full => zlo_client::environment_access::PairingCodeRequest::default(),
            Self::ReadOnly => zlo_client::environment_access::PairingCodeRequest {
                scopes: Some(vec![
                    zlo_client::environment_access::DeviceScope::OrchestrationRead,
                ]),
                peer_link: None,
            },
        }
    }
}

/// A pairing code on screen, with the link it is shared as and its rasterized
/// QR code ready for phone cameras.
#[derive(Clone)]
pub struct Issued {
    pub code: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub link: String,
    pub scope: PairingScope,
    /// Cached RGBA QR code of `link` (rendered once when issued).
    pub qr: Option<rune::Pixels>,
}

impl Issued {
    pub fn new(
        code: String,
        expires_at: chrono::DateTime<chrono::Utc>,
        link: String,
        scope: PairingScope,
    ) -> Self {
        let qr = if link.is_empty() {
            None
        } else {
            crate::pages::computers::qr::render_pixels(&link)
        };
        Self {
            code,
            expires_at,
            link,
            scope,
            qr,
        }
    }

    pub fn is_fresh_for(&self, origin: &str, scope: PairingScope) -> bool {
        let margin = chrono::Duration::seconds(30);
        self.scope == scope
            && self.expires_at > chrono::Utc::now() + margin
            && self.link.starts_with(origin)
    }
}

impl std::fmt::Debug for Issued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Issued")
            .field("code", &self.code)
            .field("expires_at", &self.expires_at)
            .field("link", &self.link)
            .field("scope", &self.scope)
            .field("has_qr", &self.qr.is_some())
            .finish()
    }
}

#[derive(Default)]
pub struct RemoteAccess {
    pub busy: bool,
    pub error: Option<String>,
    pub note: Option<String>,
}

#[derive(Default)]
pub struct PageState {
    /// "Pairing link or code".
    pub input: TextEdit,
    /// "Over SSH": `user@host[:port]`.
    pub ssh_input: TextEdit,
    /// Pairing in flight: the computer's label or origin.
    pub busy: Option<String>,
    pub error: Option<String>,
    pub notice: Option<String>,
    /// Where a bare code goes: (origin, label), picked from the tailnet or
    /// set by a one-click refusal.
    pub pair_target: Option<(String, String)>,
    pub discovery: Option<Discovery>,
    pub discovering: bool,
    /// The running scan is one the person asked for (Refresh): what it
    /// finds arrives with motion. A scan on its own lands at once.
    pub scan_shown: bool,
    /// `false` when Tailscale is missing or stopped (discovery hidden).
    pub tailscale: Option<bool>,
    /// Detailed Tailscale state (NotInstalled / NeedsLogin / Stopped / Running + self info).
    pub tailscale_state: Option<TailscaleState>,
    discovery_gen: Generation,
    pub devices: Option<Result<Vec<DeviceSummary>, String>>,
    pub devices_loading: bool,
    pub issued: Option<Issued>,
    pub pair_scope: PairingScope,
    pub issuing: bool,
    pub issue_error: Option<String>,
    pub revoking: Option<String>,
    pub remote_access: RemoteAccess,
    /// Expand secondary manual pairing (link/code & SSH) when desired.
    pub manual_open: bool,
    /// The computer whose sync notes are listed in full.
    pub sync_notes: Option<String>,
    /// Active tab inside "Other ways" (Link/code vs SSH).
    pub add_via: AddVia,
    /// The person's own choice for the pairing QR/code panel; `None`
    /// follows [`pair_panel_open`]'s default.
    pub pair_open: Option<bool>,
    /// Show revoked devices under Paired devices (collapsed by default).
    pub show_revoked: bool,
    /// Device waiting for two-step Revoke confirmation.
    pub confirm_revoke: Option<String>,
    /// Expand linked-environments form & details when desired.
    pub linked_form_open: bool,
    /// The computer whose Remove waits for a confirm.
    pub confirm_remove: Option<String>,
    /// A connect's new backend handle until its first answer
    /// (`connect::open`).
    pub(crate) pending_backend: Option<(crate::jobs::Generation, Backend)>,
}

/// The Computers page (or setup's Connect step) opened.
pub fn opened(s: &mut State) {
    discover(s);
    load_devices(s);
    super::linked::opened(s);
    ensure_auto_pair_code(s);
}

/// A new computer answered: the page's per-computer parts reload.
pub fn connected(s: &mut State) {
    if s.page == crate::state::Page::Computers {
        load_devices(s);
        super::linked::opened(s);
        ensure_auto_pair_code(s);
    }
}

// ── discovery ────────────────────────────────────────────────────────────

/// `tailscale status --json` off the UI thread, then every online peer's
/// descriptor in parallel.
pub fn discover(s: &mut State) {
    if s.fixture || s.remote.page.discovering {
        return;
    }
    let Some(net) = super::net() else {
        return;
    };
    s.remote.page.discovering = true;
    let generation = s.remote.page.discovery_gen.bump();
    let handle = s.rt.handle.clone();
    net.spawn(async move {
        let snap = tokio::task::spawn_blocking(tailnet::status_snapshot)
            .await
            .unwrap_or(tailnet::TailnetSnapshot {
                state: TailscaleState::Stopped {
                    state: "Unavailable".into(),
                },
                peers: Vec::new(),
            });
        let running = snap.state.is_running();
        let discovery = if running {
            Some(tailnet::probe(snap.peers).await)
        } else {
            None
        };
        let ts_state = snap.state;
        handle.update(move |s, tx| {
            let page = &mut s.remote.page;
            if page.discovery_gen != generation {
                return;
            }
            if std::mem::take(&mut page.scan_shown) {
                tx.animated();
            }
            page.discovering = false;
            page.tailscale = Some(running);
            page.tailscale_state = Some(ts_state);
            page.discovery = discovery;
            super::peers::sync(s);
            super::tailnet_offer::discovered(s);
        });
    });
}

/// Found computers not saved yet.
pub fn found_unsaved(s: &State) -> Vec<&Found> {
    let Some(d) = &s.remote.page.discovery else {
        return Vec::new();
    };
    d.found
        .iter()
        .filter(|f| {
            s.remote
                .registry
                .get(&f.descriptor.environment_id)
                .is_none()
        })
        .collect()
}

// ── pairing ──────────────────────────────────────────────────────────────

/// What this Mac tells a computer about itself when pairing.
pub(crate) fn me() -> PairClient {
    let name =
        crate::system::computer_name().unwrap_or_else(|| crate::system::FALLBACK_NAME.to_string());
    PairClient {
        label: name,
        os: crate::system::OS_NAME.into(),
        app_version: env!("CARGO_PKG_VERSION").into(),
        environment_id: None,
    }
}

/// "Pair": a pasted link or code.
pub fn submit(s: &mut State) {
    let page = &mut s.remote.page;
    if page.busy.is_some() {
        return;
    }
    let input = match parse_pairing_input(&page.input.text) {
        Ok(i) => i,
        Err(e) => {
            page.error = Some(e.to_string());
            return;
        }
    };
    match input {
        PairingInput::Code {
            origin: Some(origin),
            code,
        } => run_pair(s, origin.clone(), move |me| async move {
            zlo_client::pairing::with_code(&origin, &code, me).await
        }),
        PairingInput::Code { origin: None, code } => {
            let target = page.pair_target.clone().or_else(|| {
                // One computer found on the tailnet: the code is for it.
                match found_unsaved(s).as_slice() {
                    [only] => Some((only.origin.clone(), only.descriptor.label.clone())),
                    _ => None,
                }
            });
            let Some((origin, label)) = target else {
                s.remote.page.error = Some(
                    "Pick the computer the code is for (Use a code, next to it above), or paste the whole link."
                        .into(),
                );
                return;
            };
            run_pair(s, label, move |me| async move {
                zlo_client::pairing::with_code(&origin, &code, me).await
            })
        }
        PairingInput::LegacyToken { origin, token } => {
            run_pair(s, origin.clone(), move |_| async move {
                zlo_client::pairing::with_legacy_token(&origin, &token).await
            })
        }
    }
}

/// "Connect" over SSH: `ssh user@host zlo pair --json` makes a code
/// with the person's own key, a tunnel opens to the computer's loopback
/// backend, and the code is redeemed through it (`zlo_client::ssh`).
pub fn submit_ssh(s: &mut State) {
    let page = &mut s.remote.page;
    if page.busy.is_some() {
        return;
    }
    let target = match zlo_client::ssh::parse_target(&page.ssh_input.text) {
        Ok(t) => t,
        Err(e) => {
            page.error = Some(e.to_string());
            return;
        }
    };
    run_pair(s, target.destination(), move |me| async move {
        use zlo_client::ssh;
        let t = target.clone();
        let opened = tokio::task::spawn_blocking(move || {
            let code = match ssh::remote_pair_code(&t, ssh::run_ssh) {
                // Nothing runs there yet: start it (ZLO then owns it, and
                // removing the computer stops it), and ask again.
                Err(e) if ssh::backend_not_running(&e) => {
                    ssh::start_backend(&t, ssh::run_ssh)?;
                    let mut last = e;
                    let mut found = None;
                    for _ in 0..10 {
                        std::thread::sleep(std::time::Duration::from_secs(2));
                        match ssh::remote_pair_code(&t, ssh::run_ssh) {
                            Ok(code) => {
                                found = Some(code);
                                break;
                            }
                            Err(e) if ssh::backend_not_running(&e) => last = e,
                            Err(e) => return Err(e),
                        }
                    }
                    found.ok_or(last)?
                }
                // Not installed: start building it there.
                Err(ssh::SshError::NotInstalled(host)) => {
                    return Err(match ssh::install_backend(&t, ssh::run_ssh)? {
                        true => ssh::SshError::PairFailed {
                            host: host.clone(),
                            line: format!(
                                "ZLO isn't installed on {host} yet, so ZLO started building it there \
                                 (10 to 20 minutes; log in ~/.zlo/run/install.log). Pair again when it is done."
                            ),
                        },
                        false => ssh::SshError::PairFailed {
                            host: host.clone(),
                            line: format!(
                                "ZLO isn't installed on {host}, and it has no Rust to build it. Install \
                                 Rust there (rustup.rs) and pair again, or install ZLO there yourself."
                            ),
                        },
                    });
                }
                other => other?,
            };
            let port = code.backend_port.unwrap_or(ssh::DEFAULT_BACKEND_PORT);
            let (local, tunnel_lease) = super::tunnel::open(&t, port)?;
            Ok::<_, ssh::SshError>((code, port, local, tunnel_lease))
        })
        .await
        .map_err(|e| PairError::Other(format!("SSH: {e}")))?
        .map_err(|e| PairError::Other(e.to_string()))?;
        let (code, port, local, _tunnel_lease) = opened;
        let host = target.host.clone();
        zlo_client::pairing::over_ssh(
            &ssh::tunnel_origin(local),
            &code.code,
            Route::ssh(&target, port),
            me,
        )
        .await
        .map_err(|e| match e {
            // The tunnel's own address means nothing to the person.
            PairError::Unreachable(_) | PairError::NotIronClaw(_) => PairError::Other(format!(
                "The SSH tunnel to {host} is open, but ZLO isn't answering there. Check that `zlo serve` runs on {host}."
            )),
            e => e,
        })
    });
}

/// One click on a computer found on the tailnet.
pub fn one_click(s: &mut State, origin: String, label: String) {
    one_click_with(s, origin, label, After::Switch);
}

/// What a finished pairing does with its computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    /// Save it and switch to it (Settings → Computers, setup).
    Switch,
    /// Save it and keep the focus (the main window's offer).
    Stay,
    /// Save it quietly, failures to the log only (pairing back).
    Back,
}

pub(crate) fn one_click_with(s: &mut State, origin: String, label: String, after: After) {
    if s.remote.page.busy.is_some() {
        return;
    }
    if after == After::Switch {
        s.remote.page.pair_target = Some((origin.clone(), label.clone()));
    }
    run_pair_then(s, label, after, move |me| async move {
        zlo_client::pairing::by_tailnet(&origin, me).await
    });
}

/// A bare code will go to this computer.
pub fn use_code_for(s: &mut State, origin: String, label: String) {
    let page = &mut s.remote.page;
    page.pair_target = Some((origin, label));
    page.manual_open = true;
    page.add_via = AddVia::Link;
    page.error = None;
    page.input.focused = true;
}

fn run_pair<F, Fut>(s: &mut State, what: String, pair: F)
where
    F: FnOnce(PairClient) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<Paired, PairError>> + Send + 'static,
{
    run_pair_then(s, what, After::Switch, pair);
}

fn run_pair_then<F, Fut>(s: &mut State, what: String, after: After, pair: F)
where
    F: FnOnce(PairClient) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<Paired, PairError>> + Send + 'static,
{
    // The other computer's app pairs back by this (`tailnet_offer`). Not
    // read yet (This Mac's backend answered no descriptor so far): asked of
    // its connection below, so pairing back never depends on timing.
    let own_environment = super::tailnet_offer::this_mac_environment_id(s);
    let this_mac = own_environment
        .is_none()
        .then(|| super::tailnet_offer::this_mac_client(s))
        .flatten();
    let Some(net) = super::net() else {
        s.remote.page.error = Some("ZLO could not start its network runtime.".into());
        return;
    };
    let page = &mut s.remote.page;
    page.busy = Some(what);
    page.error = None;
    page.notice = None;
    if s.fixture {
        return;
    }
    let tokens = s.remote.tokens.clone();
    let handle = s.rt.handle.clone();
    net.spawn(async move {
        let me = tokio::task::spawn_blocking(me)
            .await
            .unwrap_or_else(|_| PairClient {
                label: crate::system::FALLBACK_NAME.into(),
                os: crate::system::OS_NAME.into(),
                app_version: env!("CARGO_PKG_VERSION").into(),
                environment_id: None,
            });
        let own_environment = match (own_environment, this_mac) {
            (Some(id), _) => Some(id),
            (None, Some(client)) => match client.descriptor().await {
                Ok(d) => Some(d.environment_id),
                Err(e) => {
                    tracing::debug!(error = %e, "this computer's environment id not read for pairing");
                    None
                }
            },
            (None, None) => None,
        };
        let me = PairClient {
            environment_id: own_environment,
            ..me
        };
        let result = match pair(me).await {
            // The token goes to the Keychain before anything is saved.
            Ok(paired) => {
                let (id, token) = (
                    paired.environment.environment_id.clone(),
                    paired.token.clone(),
                );
                match tokio::task::spawn_blocking(move || tokens.set(&id, &token)).await {
                    Ok(Ok(())) => Ok(paired),
                    Ok(Err(e)) => Err(PairError::Other(e.to_string())),
                    Err(e) => Err(PairError::Other(format!(
                        "{}: {e}",
                        zlo_client::os_words::TOKEN_STORE
                    ))),
                }
            }
            Err(e) => Err(e),
        };
        handle.update(move |s, _| paired_with(s, result, after));
    });
}

/// A pairing finished: save the computer and switch to it.
#[cfg(test)]
pub(crate) fn paired(s: &mut State, result: Result<Paired, PairError>) {
    paired_with(s, result, After::Switch);
}

/// A pairing finished: save the computer, then do what `after` says.
pub(crate) fn paired_with(s: &mut State, result: Result<Paired, PairError>, after: After) {
    s.remote.page.busy = None;
    let paired = match result {
        Ok(p) => p,
        Err(e) => {
            // A tunnel opened for this pairing is not needed any more.
            super::retain_tunnels(s);
            if after != After::Switch {
                super::tailnet_offer::failed(s, e.to_string(), after);
                return;
            }
            if matches!(e, PairError::NotOwner(_) | PairError::TailnetDisabled(_)) {
                // The code field is the way on: it goes to that computer.
                s.remote.page.manual_open = true;
                s.remote.page.add_via = AddVia::Link;
                s.remote.page.input.focused = true;
            }
            s.remote.page.error = Some(e.to_string());
            return;
        }
    };
    let id = paired.environment.environment_id.clone();
    let label = paired.environment.label.clone();
    let was_active =
        |s: &State, key: &str| s.remote.registry.active == Active::Environment(key.into());
    // The same machine under a new environment id (IronClaw reinstalled
    // there): it takes the old entry's place instead of sitting beside a
    // dead duplicate.
    let replaced_active = s
        .remote
        .registry
        .same_host(&paired.environment)
        .is_some_and(|old| was_active(s, &old.environment_id));
    let replaced = s.remote.registry.upsert_replacing(paired.environment);
    if let Err(e) = super::save_registry(s) {
        s.remote.page.error = Some(e);
        return;
    }
    if let Some(old) = replaced {
        forget_replaced(s, old);
    }
    if after != After::Back {
        // Connected by the person: a past dismissal or removal is undone.
        super::tailnet_offer::undismiss(s, &id);
    }
    if after != After::Switch && !replaced_active {
        // The focus stays; the computer joins as a warm peer.
        s.remote.problems.remove(&id);
        super::tailnet_offer::succeeded(s, &id);
        super::peers::sync(s);
        return;
    }
    let page = &mut s.remote.page;
    // A link or code is single use: clear it from the field.
    page.input.clear();
    page.ssh_input.clear();
    page.pair_target = None;
    page.notice = Some(format!("Paired with {label}."));
    s.onboarding.connect.pairing_open = false;
    s.remote.problems.remove(&id);
    if s.page == crate::state::Page::Computers {
        // Added from the list: the list stays, with the new computer in it.
        s.remote.keep_settings_on = Some(id.clone());
    }
    super::switch_to(s, Active::Environment(id));
}

/// A reinstalled computer's old entry was replaced: its token, problems
/// and per-computer state go (its peer connection goes with the next sync).
fn forget_replaced(s: &mut State, old: String) {
    tracing::debug!(computer = %old, "replaced by the same machine's new environment");
    s.remote.problems.remove(&old);
    s.remote.last_thread.remove(&old);
    super::updates::forget(s, &old);
    if s.fixture {
        return;
    }
    let tokens = s.remote.tokens.clone();
    jobs::blocking(
        s,
        move || tokens.delete(&old),
        |_, result, _| {
            if let Err(e) = result {
                tracing::debug!(error = %e, "replaced computer's token not removed");
            }
        },
    );
}

/// Remove a saved computer from this Mac: its entry and its Keychain
/// token. Nothing on that computer is touched (revoke it there, or from
/// its Paired devices).
pub fn remove(s: &mut State, environment_id: String) {
    s.remote.page.confirm_remove = None;
    // Removed on purpose: no offer for it, no pairing back with it, and no
    // agent link made with it on its own.
    super::tailnet_offer::dismiss(s, &environment_id);
    super::agent_links::unlinked_by_user(s, &environment_id);
    let removed = Active::Environment(environment_id.clone());
    let was_active = s.remote.registry.active == removed;
    // A switch to or from it ends here: its late answer must not install
    // (or roll back to) a computer that is no longer saved.
    if was_active
        || s.remote
            .switching
            .as_ref()
            .is_some_and(|sw| sw.target == removed)
    {
        s.workspace.connect_gen.bump();
        s.remote.page.pending_backend = None;
        s.remote.switching = None;
        s.remote.pending_thread = None;
        s.remote.keep_settings_on = None;
        s.workspace.carried_draft = None;
    }
    let removed_routes = s
        .remote
        .registry
        .get(&environment_id)
        .map(|e| e.routes.clone())
        .unwrap_or_default();
    s.remote
        .registry
        .environments
        .retain(|e| e.environment_id != environment_id);
    s.remote.problems.remove(&environment_id);
    s.remote.last_thread.remove(&environment_id);
    super::updates::forget(s, &environment_id);
    // A server ZLO launched over SSH stops with its computer; one it found
    // running is left alone (the host's pid file says which).
    if !s.fixture {
        let ssh_targets: Vec<zlo_client::ssh::SshTarget> = removed_routes
            .iter()
            .filter(|r| r.kind == zlo_client::environments::RouteKind::Ssh)
            .filter_map(|r| zlo_client::ssh::SshTarget::from_url(&r.url).ok())
            .collect();
        if !ssh_targets.is_empty() {
            jobs::blocking(
                s,
                move || {
                    for t in &ssh_targets {
                        if let Err(e) =
                            zlo_client::ssh::stop_launched_backend(t, zlo_client::ssh::run_ssh)
                        {
                            tracing::debug!(error = %e, "launched backend not stopped");
                        }
                    }
                    Ok::<(), String>(())
                },
                |_, _, _| {},
            );
        }
    }
    if !s.fixture {
        let tokens = s.remote.tokens.clone();
        let id = environment_id.clone();
        jobs::blocking(
            s,
            move || tokens.delete(&id),
            |s, result, _| {
                if let Err(e) = result {
                    tracing::warn!(error = %e, "computer's token not removed from the Keychain");
                    s.remote.page.error = Some(format!(
                        "{e}. Its token may still be in {}.",
                        zlo_client::mac_or!("the Keychain", "the token file")
                    ));
                }
            },
        );
    }
    if was_active {
        // Its tunnel (an SSH route) has no owner any more.
        s.remote.tunnel = None;
        super::retain_tunnels(s);
        use super::peers::{self, PeerConn};
        // Where the focus goes: a computer that is already connected (This
        // Mac first), else This Mac when it may run a backend, else the
        // first computer still saved; a Light install with none left shows
        // "Add a computer".
        let this_mac = zlo_client::environments::THIS_MAC;
        let ready: Vec<String> = peers::list(s)
            .into_iter()
            .filter(|p| p.conn == PeerConn::Ready)
            .map(|p| p.computer.key())
            .collect();
        let warm = ready
            .iter()
            .find(|k| k.as_str() == this_mac)
            .or(ready.first())
            .cloned()
            .filter(|_| matches!(s.conn, crate::state::Conn::Ready));
        let next = match &warm {
            Some(key) if key != this_mac => Active::Environment(key.clone()),
            Some(_) => Active::ThisMac,
            None if !s.remote.app_only && s.remote.registry.run_local_backend => Active::ThisMac,
            None => s
                .remote
                .registry
                .environments
                .first()
                .map_or(Active::ThisMac, |e| {
                    Active::Environment(e.environment_id.clone())
                }),
        };
        // The saved pick never names the removed entry, whatever happens next.
        s.remote.registry.active = next;
        s.remote.legacy_active = false;
        if let Err(e) = super::save_registry(s) {
            s.remote.page.error = Some(e);
        }
        match warm {
            Some(key) => peers::focus(s, &key),
            None => {
                s.workspace.connect_attempt = 0;
                s.launched = std::time::Instant::now();
                super::connect(s);
            }
        }
    } else {
        if let Err(e) = super::save_registry(s) {
            s.remote.page.error = Some(e);
        }
        super::peers::sync(s);
    }
}

/// "Run IronClaw on this Mac".
pub fn set_run_local(s: &mut State, on: bool) {
    s.remote.registry.run_local_backend = on;
    if let Err(e) = super::save_registry(s) {
        s.remote.page.error = Some(e);
    }
    let stopped_managed = if !on && !s.fixture {
        // Stops only the backend this app started.
        crate::service::set_allowed(false);
        crate::service::stop()
    } else {
        false
    };
    let focused_local = !super::backend_is_remote(s) && !super::env_override();
    let ready_peer = super::peers::list(s)
        .into_iter()
        .find(|p| p.conn == super::peers::PeerConn::Ready)
        .map(|p| p.computer.key());
    if !on
        && stopped_managed
        && focused_local
        && matches!(s.conn, crate::state::Conn::Ready)
        && let Some(key) = ready_peer
    {
        // Its backend is gone, and another computer is connected: work
        // goes on there (a warm handover), never on a dead client.
        super::peers::focus(s, &key);
    } else if !on && stopped_managed && focused_local {
        // The managed process was stopped and nothing else is connected:
        // drop its dead client; the failed screen offers turning it back on.
        s.workspace.connect_gen.bump();
        s.remote.page.pending_backend = None;
        s.rt.backend = None;
        s.remote.tag = super::ConnTag::default();
        s.conn = crate::state::Conn::Failed {
            message: zlo_client::mac_or!(
                "\"Run ZLO on this Mac\" is off. Turn it back on here, \
                      or start `zlo serve` yourself and try again.",
                "\"Run ZLO on this computer\" is off. Turn it back on here, \
                      or start `zlo serve` yourself and try again."
            )
            .into(),
            retry_in: None,
        };
    }
    super::sync_local_backend(s);
    super::peers::sync(s);
    if on && !super::backend_is_remote(s) && !matches!(s.conn, crate::state::Conn::Ready) {
        crate::workspace::reconnect(s);
    }
}

// ── the active computer: pairing codes, devices ─────────────────────────

/// Where a pairing link should point: the tailnet URL, else the address
/// ZLO reaches the computer at.
pub fn link_origin(s: &State) -> Option<String> {
    s.remote
        .descriptor
        .as_ref()
        .and_then(|d| d.tailnet_url.clone())
        .or_else(|| {
            s.rt.backend
                .as_ref()
                .map(|b| b.client().connection().base_url.clone())
        })
}

/// Reachable Tailscale HTTPS origin for the active computer, if any.
/// Used for phone QR pairing (a phone cannot reach `127.0.0.1`).
pub fn tailnet_link_origin(s: &State) -> Option<String> {
    if let Some(url) = s
        .remote
        .descriptor
        .as_ref()
        .and_then(|d| d.tailnet_url.as_ref())
        .filter(|u| u.starts_with("https://"))
    {
        return Some(url.clone());
    }
    if super::backend_is_remote(s)
        && let Some(base) =
            s.rt.backend
                .as_ref()
                .map(|b| b.client().connection().base_url.clone())
        && base.starts_with("https://")
    {
        return Some(base);
    }
    None
}

/// Automatically mint a fresh pairing code + QR when the active computer is
/// reachable over Tailscale and no fresh code for the selected scope is on
/// screen yet.
pub fn ensure_auto_pair_code(s: &mut State) {
    // No code is made for a panel nobody is looking at.
    if s.fixture || s.rt.backend.is_none() || s.remote.page.issuing || !pair_panel_open(s) {
        return;
    }
    let Some(origin) = tailnet_link_origin(s) else {
        return;
    };
    let scope = s.remote.page.pair_scope;
    if s.remote
        .page
        .issued
        .as_ref()
        .is_some_and(|i| i.is_fresh_for(&origin, scope))
    {
        return;
    }
    issue_code_for_scope(s, scope);
}

/// Whether the pairing QR/code panel is unfolded: the person's choice,
/// else open only on a computer with nothing paired yet (no saved
/// computer, no live device). Folded while the devices are still loading,
/// so the QR never flashes on a computer that has some.
pub fn pair_panel_open(s: &State) -> bool {
    if let Some(open) = s.remote.page.pair_open {
        return open;
    }
    super::saved(s).is_empty()
        && matches!(
            &s.remote.page.devices,
            Some(Ok(list)) if list.iter().all(|d| d.revoked_at.is_some())
        )
}

/// "Show QR / code" / "Hide": unfolding makes the code it shows.
pub fn toggle_pair_panel(s: &mut State) {
    let open = !pair_panel_open(s);
    s.remote.page.pair_open = Some(open);
    if open {
        ensure_auto_pair_code(s);
    }
}

/// Switch the phone/device pairing scope (`Full` vs `ReadOnly`) and mint a
/// fresh QR code for it.
pub fn set_pair_scope(s: &mut State, scope: PairingScope) {
    if s.remote.page.pair_scope == scope {
        return;
    }
    s.remote.page.pair_scope = scope;
    if s.fixture {
        if let Some(issued) = &mut s.remote.page.issued {
            issued.scope = scope;
        }
        return;
    }
    if s.rt.backend.is_some() {
        issue_code_for_scope(s, scope);
    }
}

pub fn issue_code(s: &mut State) {
    let scope = s.remote.page.pair_scope;
    issue_code_for_scope(s, scope);
}

pub fn issue_code_for_scope(s: &mut State, scope: PairingScope) {
    let page = &mut s.remote.page;
    if page.issuing {
        return;
    }
    page.issuing = true;
    page.issue_error = None;
    let request = scope.request();
    jobs::run(
        s,
        "pairing code",
        move |c| async move { c.issue_scoped_code(&request).await },
        move |s, result, tx| {
            // The person's Make a code: the code wipes in.
            tx.animated();
            let origin = link_origin(s);
            let page = &mut s.remote.page;
            page.issuing = false;
            match result {
                Ok(issued) => {
                    let link = origin
                        .map(|o| environments::pairing_link(&o, &issued.code))
                        .unwrap_or_default();
                    page.issued = Some(Issued::new(
                        issued.code.clone(),
                        issued.expires_at,
                        link,
                        scope,
                    ));
                }
                Err(e) => page.issue_error = Some(backend_feature_error(&e)),
            }
        },
    );
}

/// A route the computer's IronClaw does not have yet.
fn backend_feature_error(e: &ClientError) -> String {
    if e.is_not_found() {
        "This computer's ZLO is too old for pairing. Update it.".into()
    } else {
        e.to_string()
    }
}

pub fn load_devices(s: &mut State) {
    if s.rt.backend.is_none() || s.remote.page.devices_loading {
        return;
    }
    s.remote.page.devices_loading = true;
    jobs::run(
        s,
        "devices",
        |c| async move { c.devices().await },
        |s, result, _| {
            let page = &mut s.remote.page;
            page.devices_loading = false;
            page.devices = Some(
                result
                    .map(|l| l.devices)
                    .map_err(|e| backend_feature_error(&e)),
            );
            // Nothing paired: the panel opens by itself and needs its code.
            if s.page == crate::state::Page::Computers {
                ensure_auto_pair_code(s);
            }
        },
    );
}

pub fn revoke(s: &mut State, device_id: String) {
    s.remote.page.confirm_revoke = None;
    if s.remote.page.revoking.is_some() {
        return;
    }
    s.remote.page.revoking = Some(device_id.clone());
    jobs::run(
        s,
        "revoke device",
        move |c| async move { c.revoke_device(&device_id).await },
        |s, result, _| {
            s.remote.page.revoking = None;
            match result {
                Ok(()) => load_devices(s),
                Err(e) => {
                    s.remote.page.devices = Some(Err(backend_feature_error(&e)));
                }
            }
        },
    );
}

// ── this Mac: let other devices in ───────────────────────────────────────

/// `remote enable --json`'s answer (wire contract v1, CLI).
#[derive(Debug, Deserialize)]
struct EnableReport {
    tailnet_url: Option<String>,
    #[serde(default)]
    one_click: bool,
    #[serde(default)]
    restart_required: bool,
}

/// Remote access is on for this Mac (its descriptor names a tailnet URL).
pub fn remote_access_on(s: &State) -> bool {
    !super::backend_is_remote(s)
        && s.remote
            .descriptor
            .as_ref()
            .is_some_and(|d| d.tailnet_url.is_some())
}

/// "Let my other devices use this Mac": `remote enable --json` /
/// `remote disable` with the backend binary ZLO runs.
pub fn set_remote_access(s: &mut State, on: bool) {
    let access = &mut s.remote.page.remote_access;
    if access.busy {
        return;
    }
    access.busy = true;
    access.error = None;
    access.note = None;
    if s.fixture {
        return;
    }
    jobs::blocking(
        s,
        move || run_remote_command(on),
        move |s, result, _| {
            let access = &mut s.remote.page.remote_access;
            access.busy = false;
            match result {
                Ok(report) => {
                    let restart = report.as_ref().is_some_and(|r| r.restart_required);
                    access.note = Some(match &report {
                        Some(r) => match (&r.tailnet_url, r.one_click) {
                            (Some(url), true) => format!(
                                "On at {url}. Your other devices on this tailnet can connect in one click."
                            ),
                            (Some(url), false) => format!(
                                "On at {url}. Other devices pair with a code (Pair a device)."
                            ),
                            (None, _) => "Remote access is on.".into(),
                        },
                        None => "Remote access is off.".into(),
                    });
                    if restart && !crate::service::restart() {
                        access.note = Some(
                            zlo_client::mac_or!("Restart ZLO's backend on this Mac to finish (it was not started by ZLO).", "Restart ZLO's backend on this computer to finish (it was not started by ZLO).")
                                .into(),
                        );
                    }
                    refresh_descriptor_until(s, on, if restart { 1 } else { 0 }, 3);
                }
                Err(e) => access.error = Some(e),
            }
        },
    );
}

/// `Ok(Some)` after an enable, `Ok(None)` after a disable.
fn run_remote_command(on: bool) -> Result<Option<EnableReport>, String> {
    let binary = crate::service::backend_binary().ok_or(zlo_client::mac_or!(
        "ZLO cannot find its backend program on this Mac.",
        "ZLO cannot find its backend program on this computer."
    ))?;
    let args: &[&str] = if on {
        &["remote", "enable", "--json"]
    } else {
        &["remote", "disable"]
    };
    let mut cmd = std::process::Command::new(&binary);
    cmd.args(args).stdin(std::process::Stdio::null());
    let home = zlo_client::prepare_reborn_home().map_err(|e| e.to_string())?;
    crate::service::set_home_env(&mut cmd, &home);
    let out = cmd
        .output()
        .map_err(|e| format!("Could not run ZLO's backend ({}): {e}", binary.display()))?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let line = stderr.lines().rev().find(|l| !l.trim().is_empty());
        return Err(match line {
            Some(l)
                if l.contains("unrecognized subcommand") || l.contains("unexpected argument") =>
            {
                zlo_client::mac_or!(
                    "This ZLO has no `remote` command yet. Update ZLO on this Mac.",
                    "This ZLO has no `remote` command yet. Update ZLO on this computer."
                )
                .into()
            }
            Some(l) => l.trim().to_string(),
            None => format!("`ironclaw {}` failed ({}).", args.join(" "), out.status),
        });
    }
    if !on {
        return Ok(None);
    }
    serde_json::from_slice::<EnableReport>(&out.stdout)
        .map(Some)
        .map_err(|e| format!("ZLO's backend answered `remote enable` in an unexpected way: {e}"))
}

/// Read the connected computer's descriptor again (after remote access
/// changed), retrying up to `retries_left` times while the backend restarts.
/// Once the descriptor reflects `expected_on`, re-runs tailnet discovery and
/// auto-generates the phone QR code if enabled.
fn refresh_descriptor_until(s: &mut State, expected_on: bool, after_secs: u64, retries_left: u8) {
    let Some(origin) =
        s.rt.backend
            .as_ref()
            .map(|b| b.client().connection().base_url.clone())
    else {
        return;
    };
    let tag = s.remote.tag.clone();
    jobs::after(s, Duration::from_secs(after_secs), move |s, _| {
        let Some(net) = super::net() else {
            return;
        };
        let handle = s.rt.handle.clone();
        net.spawn(async move {
            let result =
                zlo_client::environment_calls::fetch_descriptor(&origin, super::DESCRIPTOR_TIMEOUT)
                    .await;
            handle.update(move |s, _| {
                if !super::lands(s, &tag) {
                    return;
                }
                match result {
                    Ok(d) => {
                        let matches = d.tailnet_url.is_some() == expected_on;
                        s.remote.descriptor = Some(d);
                        if matches {
                            discover(s);
                            if expected_on {
                                ensure_auto_pair_code(s);
                            } else {
                                s.remote.page.issued = None;
                            }
                        } else if retries_left > 0 {
                            refresh_descriptor_until(s, expected_on, 2, retries_left - 1);
                        }
                    }
                    Err(e) => {
                        tracing::debug!(error = %e, "descriptor not refreshed");
                        if retries_left > 0 {
                            refresh_descriptor_until(s, expected_on, 2, retries_left - 1);
                        }
                    }
                }
            });
        });
    });
}

/// Ask Tailscale to start / connect on this machine (`tailscale up`, or
/// launching `Tailscale.app` on macOS if installed), then re-scan.
pub fn start_tailscale(s: &mut State) {
    let access = &mut s.remote.page.remote_access;
    if access.busy {
        return;
    }
    access.busy = true;
    access.error = None;
    if s.fixture {
        return;
    }
    jobs::blocking(
        s,
        || {
            #[cfg(target_os = "macos")]
            if std::path::Path::new("/Applications/Tailscale.app").exists() {
                let _ = std::process::Command::new("open")
                    .args(["-a", "Tailscale"])
                    .stdin(std::process::Stdio::null())
                    .output();
            }
            if let Some(cli) = tailnet::find_cli() {
                let out = tailnet::command(&cli)
                    .args(["up"])
                    .stdin(std::process::Stdio::null())
                    .output()
                    .map_err(|e| format!("Could not start Tailscale: {e}"))?;
                if !out.status.success() {
                    let msg = String::from_utf8_lossy(&out.stderr);
                    let line = msg.lines().rev().find(|l| !l.trim().is_empty());
                    if let Some(l) = line {
                        return Err(l.trim().to_string());
                    }
                }
            }
            Ok::<(), String>(())
        },
        |s, result, _| {
            s.remote.page.remote_access.busy = false;
            if let Err(e) = result {
                s.remote.page.remote_access.error = Some(e);
            }
            discover(s);
        },
    );
}
