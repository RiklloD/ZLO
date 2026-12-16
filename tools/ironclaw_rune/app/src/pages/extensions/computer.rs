//! Settings → Plugins → Computer Use: the one-click plugins that install a
//! computer-use engine (Open Computer Use, Cua Driver, …) on the backend's
//! machine (`GET/POST /computer-use/plugin`). The backend does the download,
//! checksum, unpack and attach; this card lists the engines on offer, which
//! one is in use, and Install / Switch / Update / Remove. A current backend
//! attaches the engine at once. An older one needs a restart, which this
//! card still offers then (the app never restarts the backend on its own: a
//! restart stops the threads running now, so the person presses it).
//!
//! Install and Remove run in the backend's background: the POST answers at
//! once with `busy`, and the card reads the status again every second until
//! the job is done. A reply lost to a timeout or a computer switch is never
//! resent; the card just reads the status again.

use std::time::{Duration, Instant};

use zlo_client::computer_use::{
    ComputerUsePluginAction, ComputerUsePluginAnswer, ComputerUsePluginState,
    ComputerUsePluginStatus,
};

use crate::jobs;
use crate::state::State;

/// How long a restarted backend gets to come back with the change.
#[cfg(not(test))]
const RESTART_WAIT: Duration = Duration::from_secs(45);
#[cfg(test)]
const RESTART_WAIT: Duration = Duration::from_millis(300);
const RESTART_POLL: Duration = Duration::from_secs(1);
/// How often a running install or removal is read again.
const JOB_POLL: Duration = Duration::from_secs(1);
/// Failed status reads a reconcile retries before it gives up.
const RECONCILE_TRIES: u32 = 10;

#[derive(Default)]
pub struct ComputerPlugin {
    /// `None` until the backend answered (and while it is not an operator's,
    /// or too old to know the plugin: the card is hidden then).
    pub status: Option<ComputerUsePluginStatus>,
    /// The action the person just asked for, until the backend answered.
    pub busy: Option<ComputerUsePluginAction>,
    /// The engine that action is for.
    pub busy_engine: Option<String>,
    /// The reconcile under way; a newer one (or another computer's) ends an
    /// older one: a process-unique value, so a timer queued for one computer
    /// never matches a poll started on the next.
    poll_generation: jobs::Generation,
    /// An action whose outcome this card has not seen yet (its request
    /// timed out or moved to another connection, or its job still runs),
    /// and the engine it is for.
    pending: Option<(ComputerUsePluginAction, Option<String>)>,
    pub confirm_remove: bool,
    /// Waiting for the restarted backend.
    pub restarting: bool,
    pub error: Option<String>,
}

impl ComputerPlugin {
    /// The action running now: asked here and not answered yet, or running
    /// on the backend.
    pub fn running(&self) -> Option<ComputerUsePluginAction> {
        self.busy
            .or_else(|| self.status.as_ref().and_then(|status| status.busy))
    }

    /// The engine an install running now is for, if one is.
    pub fn running_engine(&self) -> Option<&str> {
        if self.busy.is_some() {
            return self.busy_engine.as_deref();
        }
        self.status
            .as_ref()
            .and_then(|status| status.busy_engine.as_deref())
    }

    /// What to tell the person went wrong: this card's own failure, else the
    /// backend's last job failure.
    pub fn failure(&self) -> Option<&str> {
        self.error.as_deref().or_else(|| {
            self.status
                .as_ref()
                .and_then(|status| status.last_error.as_deref())
        })
    }

    /// Shown in the Installed list (otherwise under Available).
    pub fn installed(&self) -> bool {
        self.status.as_ref().is_some_and(|s| {
            matches!(
                s.state,
                ComputerUsePluginState::Installed | ComputerUsePluginState::BuiltIn
            )
        })
    }
}

fn st(s: &mut State) -> &mut ComputerPlugin {
    &mut s.pages.extensions.computer
}

/// Read the plugin's state with the rest of the page.
pub fn refresh(s: &mut State) {
    refresh_readiness(s);
    jobs::run(
        s,
        "computer-plugin",
        |c| async move { c.computer_plugin().await },
        |s, result, _| match result {
            Ok(answer) => {
                let running = answer.status.busy.is_some();
                let plugin = st(s);
                // A fresh answer replaces a stale "lost touch" (unless an
                // action of this card is still being reconciled).
                if plugin.pending.is_none() && plugin.busy.is_none() {
                    plugin.error = None;
                }
                plugin.status = Some(answer.status);
                if running {
                    reconcile(s, JOB_POLL);
                }
            }
            // Not an operator, or a backend without the plugin route: no card.
            Err(e) => {
                tracing::debug!(error = %e, "computer-use plugin status unavailable");
                st(s).status = None;
            }
        },
    );
}

/// The focused backend's readiness, for the guidance under the card (what a
/// Linux desktop still needs). Read where the app cannot check itself: a
/// backend on another computer, or this computer's when it is not a Mac.
fn refresh_readiness(s: &mut State) {
    let remote = crate::remote::backend_is_remote(s);
    if !crate::chat::computer::remote::reads_backend_readiness(remote) {
        return;
    }
    jobs::run(
        s,
        "computer use readiness",
        |c| async move { c.computer_readiness().await },
        |s, result, _| match result {
            Ok(readiness) => s.remote.focused_computer_readiness = Some(readiness),
            // silent-ok: an older backend has no readiness route, or this
            // device is not an operator there; the card shows no guidance.
            Err(e) => tracing::debug!(error = %e, "computer-use readiness unavailable"),
        },
    );
}

/// What the focused computer's desktop still needs before computer use can
/// see and drive it, when the backend said so (Linux only).
pub fn guidance(s: &State) -> Option<&'static str> {
    s.remote
        .focused_computer_readiness
        .as_ref()
        .and_then(|r| r.linux_guidance())
}

/// Install `engine` (switching to it when another one is in use), or the
/// backend's default engine when `None` (a backend that lists no engines).
pub fn install(s: &mut State, engine: Option<String>) {
    act(s, ComputerUsePluginAction::Install, engine);
}

pub fn remove(s: &mut State) {
    st(s).confirm_remove = false;
    act(s, ComputerUsePluginAction::Remove, None);
}

pub fn ask_remove(s: &mut State) {
    st(s).confirm_remove = true;
}

fn act(s: &mut State, action: ComputerUsePluginAction, engine: Option<String>) {
    let plugin = st(s);
    if plugin.running().is_some() || plugin.restarting {
        return;
    }
    plugin.busy = Some(action);
    plugin.busy_engine = engine.clone();
    plugin.error = None;
    let asked = engine.clone();
    jobs::run_rerouted(
        s,
        "computer-plugin",
        move |c| async move { c.computer_plugin_action(action, asked).await },
        move |s, reply, tx| {
            // The reply to the person's own action: let it move.
            tx.animated();
            let plugin = st(s);
            plugin.busy = None;
            plugin.busy_engine = None;
            match reply {
                jobs::Reply::Fresh(Ok(answer)) => {
                    let ComputerUsePluginAnswer { status, error } = answer;
                    let running = status.busy.is_some();
                    plugin.error = error;
                    plugin.status = Some(status);
                    if running {
                        plugin.pending = Some((action, engine.clone()));
                        reconcile(s, JOB_POLL);
                    }
                }
                // The backend may have started it anyway (a timeout), or the
                // answer went to another connection: read the status, never
                // ask again.
                jobs::Reply::Fresh(Err(e)) => {
                    plugin.error = Some(e.to_string());
                    plugin.pending = Some((action, engine.clone()));
                    reconcile(s, Duration::ZERO);
                }
                jobs::Reply::Rerouted => {
                    plugin.pending = Some((action, engine.clone()));
                    reconcile(s, Duration::ZERO);
                }
            }
            true
        },
    );
}

/// The one way this card catches up with the backend: read the status after
/// `delay`, again every second while a job runs, retrying failed reads, and
/// across a computer switch. Once the job is over, the backend's result
/// speaks for a pending action (and clears this card's own error about it).
fn reconcile(s: &mut State, delay: Duration) {
    let generation = st(s).poll_generation.bump();
    read_status(s, generation, delay, RECONCILE_TRIES);
}

fn read_status(s: &mut State, generation: jobs::Generation, delay: Duration, tries: u32) {
    jobs::after_if(s, delay, move |s, _| {
        if st(s).poll_generation != generation {
            return false;
        }
        jobs::run_rerouted(
            s,
            "computer-plugin",
            |c| async move { c.computer_plugin().await },
            move |s, reply, tx| {
                if st(s).poll_generation != generation {
                    return false;
                }
                match reply {
                    jobs::Reply::Fresh(Ok(answer)) => {
                        let status = answer.status;
                        if status.busy.is_some() {
                            st(s).status = Some(status);
                            read_status(s, generation, JOB_POLL, RECONCILE_TRIES);
                            return true;
                        }
                        tx.animated();
                        let plugin = st(s);
                        if let Some((action, engine)) = plugin.pending.take()
                            && (outcome_shown(action, engine.as_deref(), &status)
                                || status.last_error.is_some())
                        {
                            plugin.error = None;
                        }
                        plugin.status = Some(status);
                        true
                    }
                    // A blip: read again, a bounded number of times.
                    jobs::Reply::Fresh(Err(e)) if tries > 0 => {
                        tracing::debug!(error = %e, "computer-use plugin status read failed");
                        read_status(s, generation, JOB_POLL, tries - 1);
                        false
                    }
                    jobs::Reply::Fresh(Err(_)) => {
                        tx.animated();
                        let plugin = st(s);
                        plugin.pending = None;
                        // Not known to be running any more: let the person act
                        // (and see why) instead of a spinner nothing updates.
                        if let Some(status) = plugin.status.as_mut() {
                            status.busy = None;
                        }
                        plugin.error = Some(
                            "Lost touch with ZLO's backend. Reopen Plugins to see where Computer Use stands."
                                .to_string(),
                        );
                        true
                    }
                    // Another connection now: the same reconcile reads there.
                    jobs::Reply::Rerouted => {
                        read_status(s, generation, Duration::ZERO, tries);
                        false
                    }
                }
            },
        );
        false
    });
}

/// The status shows `action` (on `engine`, for an install) took effect.
fn outcome_shown(
    action: ComputerUsePluginAction,
    engine: Option<&str>,
    status: &ComputerUsePluginStatus,
) -> bool {
    match action {
        ComputerUsePluginAction::Install => {
            status.state == ComputerUsePluginState::Installed
                && engine.is_none_or(|engine| status.engine.as_deref() == Some(engine))
        }
        ComputerUsePluginAction::Remove => status.state == ComputerUsePluginState::NotInstalled,
    }
}

/// The backend can be restarted from here: this Mac's, and run by this app
/// (a loopback backend started some other way is not).
pub fn can_restart_here(s: &State) -> bool {
    crate::cli_install::backend_on_this_mac(s) && (s.fixture || crate::service::runs_backend())
}

/// The person pressed Restart: restart this Mac's backend once, then wait
/// for it to answer with the change in effect.
pub fn restart(s: &mut State) {
    if st(s).restarting || crate::cli_install::restarting(s) || !can_restart_here(s) {
        return;
    }
    if !crate::service::restart() {
        st(s).error = Some(
            "This app did not start ZLO's backend, so restart it yourself to finish.".to_string(),
        );
        return;
    }
    crate::cli_install::note_restart(s);
    let plugin = st(s);
    plugin.restarting = true;
    plugin.error = None;
    poll_restarted(s, Instant::now() + RESTART_WAIT);
}

fn poll_restarted(s: &mut State, deadline: Instant) {
    jobs::after(s, RESTART_POLL, move |s, _| {
        if !st(s).restarting {
            return;
        }
        jobs::run_rerouted(
            s,
            "computer-plugin",
            |c| async move { c.computer_plugin().await },
            move |s, reply, tx| {
                if !st(s).restarting {
                    return false;
                }
                let settled = match reply {
                    jobs::Reply::Fresh(Ok(answer)) => {
                        let done = !answer.status.restart_needed;
                        st(s).status = Some(answer.status);
                        done
                    }
                    // Still coming back, or reconnecting.
                    jobs::Reply::Fresh(Err(_)) | jobs::Reply::Rerouted => false,
                };
                if !settled && Instant::now() < deadline {
                    poll_restarted(s, deadline);
                    return false;
                }
                tx.animated();
                let plugin = st(s);
                plugin.restarting = false;
                if !settled {
                    plugin.error =
                        Some("ZLO's backend did not come back in time. Try again.".to_string());
                }
                true
            },
        );
    });
}

/// Which computer the card acts on: "Installs on Fedora", "Running on
/// This Mac". The engine runs on the focused backend's computer, never
/// necessarily the one the app is open on.
pub fn target_line(status: &ComputerUsePluginStatus, computer: &str) -> String {
    match status.state {
        ComputerUsePluginState::Unsupported => format!("Not available on {computer}"),
        ComputerUsePluginState::Installed | ComputerUsePluginState::BuiltIn if status.active => {
            format!("Running on {computer}")
        }
        ComputerUsePluginState::Installed | ComputerUsePluginState::BuiltIn => {
            format!("Installed on {computer}")
        }
        ComputerUsePluginState::NotInstalled => format!("Installs on {computer}"),
    }
}

/// The card's one-line state, for the person.
pub fn summary(status: &ComputerUsePluginStatus) -> String {
    let engine = status.engine_name.as_deref();
    match status.state {
        ComputerUsePluginState::Unsupported => {
            "No computer-use engine runs on this computer yet.".to_string()
        }
        _ if status.turned_off => {
            "Turned off on this backend (COMPUTER_USE_ENABLED=false).".to_string()
        }
        ComputerUsePluginState::BuiltIn => match engine {
            Some(name) => format!("Built into this ZLO: {name}."),
            None => "Built into this ZLO.".to_string(),
        },
        ComputerUsePluginState::Installed if status.restart_needed => {
            "Installed. Restart ZLO's backend to turn it on.".to_string()
        }
        ComputerUsePluginState::Installed if !status.active => {
            "Installed, not running.".to_string()
        }
        ComputerUsePluginState::Installed => match engine {
            Some(name) => format!("On, with {name}."),
            None => "Installed and on.".to_string(),
        },
        ComputerUsePluginState::NotInstalled if status.restart_needed => {
            "Removed. Restart ZLO's backend to turn it off.".to_string()
        }
        ComputerUsePluginState::NotInstalled => {
            "Lets agents see and use this computer's apps: clicks, typing and screenshots, with your approval. Pick an engine."
                .to_string()
        }
    }
}

/// Fixture: the card in one state.
pub fn fixture(s: &mut State, status: ComputerUsePluginStatus) {
    st(s).status = Some(status);
}

#[cfg(test)]
mod tests {
    use super::*;
    use zlo_client::computer_use::ComputerUseEngineOffer;

    fn status(state: ComputerUsePluginState, restart_needed: bool) -> ComputerUsePluginStatus {
        ComputerUsePluginStatus {
            state,
            active: false,
            restart_needed,
            turned_off: false,
            busy: None,
            busy_engine: None,
            last_error: None,
            release: "engine-v0.8.0".to_string(),
            source: "https://github.com/RiklloD/better-computer-use-plus".to_string(),
            engine: None,
            engine_name: None,
            engines: Vec::new(),
        }
    }

    fn offer(engine: &str, installed: bool) -> ComputerUseEngineOffer {
        ComputerUseEngineOffer {
            engine: engine.to_string(),
            name: engine.to_string(),
            summary: String::new(),
            release: "r1".to_string(),
            source: String::new(),
            available: true,
            installed,
            version: None,
            update_available: false,
        }
    }

    /// The card says which computer it installs on or runs on: the
    /// backend's, not necessarily the one the app is open on.
    #[test]
    fn the_card_names_the_computer_it_acts_on() {
        let not = status(ComputerUsePluginState::NotInstalled, false);
        assert_eq!(target_line(&not, "Fedora"), "Installs on Fedora");
        let mut on = status(ComputerUsePluginState::Installed, false);
        on.active = true;
        assert_eq!(target_line(&on, "This Mac"), "Running on This Mac");
        on.active = false;
        assert_eq!(target_line(&on, "Fedora"), "Installed on Fedora");
    }

    #[test]
    fn the_card_names_the_engine_in_use_and_an_older_backends_restart() {
        assert!(summary(&status(ComputerUsePluginState::Installed, true)).contains("Restart"));
        assert!(
            summary(&status(ComputerUsePluginState::NotInstalled, true)).contains("turn it off")
        );
        let mut on = status(ComputerUsePluginState::Installed, false);
        assert_eq!(summary(&on), "Installed, not running.");
        on.active = true;
        assert_eq!(summary(&on), "Installed and on.");
        on.engine_name = Some("Cua Driver".to_string());
        assert_eq!(summary(&on), "On, with Cua Driver.");
        let mut off = status(ComputerUsePluginState::Installed, false);
        off.turned_off = true;
        assert!(summary(&off).contains("COMPUTER_USE_ENABLED"));
        assert!(
            summary(&status(ComputerUsePluginState::NotInstalled, false))
                .contains("Pick an engine")
        );
    }

    #[test]
    fn a_pending_install_counts_as_done_once_its_engine_is_the_one_in_use() {
        let mut installed = status(ComputerUsePluginState::Installed, false);
        installed.engine = Some("open-computer-use".to_string());
        installed.engines = vec![offer("open-computer-use", true), offer("cua-driver", false)];
        let removed = status(ComputerUsePluginState::NotInstalled, false);
        let install = ComputerUsePluginAction::Install;
        assert!(outcome_shown(install, None, &installed));
        assert!(outcome_shown(
            install,
            Some("open-computer-use"),
            &installed
        ));
        assert!(
            !outcome_shown(install, Some("cua-driver"), &installed),
            "a switch is not done while the old engine is still in use"
        );
        assert!(!outcome_shown(install, None, &removed));
        assert!(outcome_shown(
            ComputerUsePluginAction::Remove,
            None,
            &removed
        ));
        assert!(!outcome_shown(
            ComputerUsePluginAction::Remove,
            None,
            &installed
        ));
    }

    #[test]
    fn installed_and_built_in_engines_list_as_installed() {
        let mut plugin = ComputerPlugin::default();
        assert!(!plugin.installed());
        plugin.status = Some(status(ComputerUsePluginState::NotInstalled, false));
        assert!(!plugin.installed());
        plugin.status = Some(status(ComputerUsePluginState::Installed, true));
        assert!(plugin.installed());
        plugin.status = Some(status(ComputerUsePluginState::BuiltIn, false));
        assert!(plugin.installed());
    }

    #[test]
    fn the_plugin_answer_reads_the_backends_wire_old_and_new() {
        // A backend from before engine choice: no engines, a restart owed.
        let old: ComputerUsePluginAnswer = serde_json::from_value(serde_json::json!({
            "state": "installed",
            "active": false,
            "restart_needed": true,
            "turned_off": false,
            "release": "engine-v0.7.0",
            "source": "https://github.com/RiklloD/better-computer-use-plus",
            "ok": false,
            "error": "Could not download the engine.",
        }))
        .unwrap();
        assert_eq!(old.status.state, ComputerUsePluginState::Installed);
        assert!(old.status.restart_needed);
        assert!(old.status.engines.is_empty());
        assert_eq!(old.error.as_deref(), Some("Could not download the engine."));
        let new: ComputerUsePluginAnswer = serde_json::from_value(serde_json::json!({
            "state": "installed",
            "active": true,
            "turned_off": false,
            "release": "engine-v1.0.0",
            "source": "https://github.com/RiklloD/zlo-cua-driver",
            "engine": "cua-driver",
            "engine_name": "Cua Driver",
            "busy_engine": "open-computer-use",
            "engines": [{
                "engine": "cua-driver", "name": "Cua Driver", "summary": "s",
                "release": "engine-v1.0.0", "source": "x", "available": true,
                "installed": true, "version": "0.69.1"
            }],
        }))
        .unwrap();
        assert!(!new.status.restart_needed);
        assert_eq!(new.status.engine.as_deref(), Some("cua-driver"));
        assert_eq!(new.status.busy_engine.as_deref(), Some("open-computer-use"));
        assert!(new.status.engines[0].installed);
    }

    /// The Computer Use card says what a Linux desktop still needs, from
    /// the focused backend's readiness, and nothing once it is ready.
    #[test]
    fn the_card_shows_the_linux_desktop_guidance() {
        use rune::{App, AppSpec, Runtime};
        use zlo_client::computer_use::{
            ComputerUseDisplayServer, ComputerUseEngineState, ComputerUseLinuxDesktop,
            ComputerUsePermissionState, ComputerUsePlatform, ComputerUseReadiness,
            ComputerUseWaylandHelper,
        };
        fn no_init() -> State {
            unreachable!("the test builds its own state")
        }
        let app = App::new(AppSpec::new(
            "ZLO test",
            (1280., 820.),
            no_init,
            crate::view,
        ));
        let fedora = |helper| ComputerUseReadiness {
            platform: ComputerUsePlatform::Linux,
            engine: ComputerUseEngineState::Present,
            accessibility: ComputerUsePermissionState::NotApplicable,
            screen_recording: ComputerUsePermissionState::NotApplicable,
            linux: Some(ComputerUseLinuxDesktop {
                display_server: ComputerUseDisplayServer::Wayland,
                gnome: true,
                wayland_helper: helper,
            }),
        };
        let page = |helper| {
            let mut s = State::new(crate::jobs::Rt::new(app.handle()));
            fixture(&mut s, status(ComputerUsePluginState::Installed, false));
            s.remote.focused_computer_readiness = Some(fedora(helper));
            s.fixture = true;
            s.conn = crate::state::Conn::Ready;
            s.page = crate::state::Page::Extensions;
            let mut rt = Runtime::new(s, crate::view, (1280., 820.), rune::Env::new(true, 1.));
            rt.frame(0.);
            rt.elements()
                .into_iter()
                .any(|e| !e.exiting && e.key.as_deref() == Some("computer-use-guidance"))
        };
        assert!(
            page(ComputerUseWaylandHelper::Missing),
            "the helper is missing: the card says so"
        );
        assert!(
            page(ComputerUseWaylandHelper::Unsupported),
            "GNOME 50+: the card says the helper cannot run there"
        );
        assert!(
            !page(ComputerUseWaylandHelper::Active),
            "a ready desktop needs no guidance"
        );
    }
}
