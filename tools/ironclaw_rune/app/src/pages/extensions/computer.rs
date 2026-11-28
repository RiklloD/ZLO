//! Settings → Plugins → Computer Use: the one-click plugin that installs the
//! patched Open Computer Use engine from our git repository on the
//! backend's machine (`GET/POST /computer-use/plugin`). The backend does the
//! download, checksum and unpack; this card shows its state, Install and
//! Remove, and Restart when the backend must start again to pick the change
//! up. The app never restarts the backend on its own: a restart stops the
//! threads running now, so the person presses it.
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
    /// The reconcile under way; a newer one (or another computer's) ends an
    /// older one: a process-unique value, so a timer queued for one computer
    /// never matches a poll started on the next.
    poll_generation: jobs::Generation,
    /// An action whose outcome this card has not seen yet (its request
    /// timed out or moved to another connection, or its job still runs).
    pending: Option<ComputerUsePluginAction>,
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

pub fn install(s: &mut State) {
    act(s, ComputerUsePluginAction::Install);
}

pub fn remove(s: &mut State) {
    st(s).confirm_remove = false;
    act(s, ComputerUsePluginAction::Remove);
}

pub fn ask_remove(s: &mut State) {
    st(s).confirm_remove = true;
}

fn act(s: &mut State, action: ComputerUsePluginAction) {
    let plugin = st(s);
    if plugin.running().is_some() || plugin.restarting {
        return;
    }
    plugin.busy = Some(action);
    plugin.error = None;
    jobs::run_rerouted(
        s,
        "computer-plugin",
        move |c| async move { c.computer_plugin_action(action).await },
        move |s, reply, tx| {
            // The reply to the person's own action: let it move.
            tx.animated();
            let plugin = st(s);
            plugin.busy = None;
            match reply {
                jobs::Reply::Fresh(Ok(answer)) => {
                    let ComputerUsePluginAnswer { status, error } = answer;
                    let running = status.busy.is_some();
                    plugin.error = error;
                    plugin.status = Some(status);
                    if running {
                        plugin.pending = Some(action);
                        reconcile(s, JOB_POLL);
                    }
                }
                // The backend may have started it anyway (a timeout), or the
                // answer went to another connection: read the status, never
                // ask again.
                jobs::Reply::Fresh(Err(e)) => {
                    plugin.error = Some(e.to_string());
                    plugin.pending = Some(action);
                    reconcile(s, Duration::ZERO);
                }
                jobs::Reply::Rerouted => {
                    plugin.pending = Some(action);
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
                        if let Some(action) = plugin.pending.take()
                            && (outcome_shown(action, &status) || status.last_error.is_some())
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

/// The status shows `action` took effect.
fn outcome_shown(action: ComputerUsePluginAction, status: &ComputerUsePluginStatus) -> bool {
    match action {
        ComputerUsePluginAction::Install => status.state == ComputerUsePluginState::Installed,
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

/// The card's one-line state, for the person.
pub fn summary(status: &ComputerUsePluginStatus) -> &'static str {
    match status.state {
        ComputerUsePluginState::Unsupported => "Computer use drives macOS apps only.",
        _ if status.turned_off => "Turned off on this backend (COMPUTER_USE_ENABLED=false).",
        ComputerUsePluginState::BuiltIn => "Built into this ZLO.",
        ComputerUsePluginState::Installed if status.restart_needed => {
            "Installed. Restart ZLO's backend to turn it on."
        }
        ComputerUsePluginState::Installed if !status.active => "Installed, not running.",
        ComputerUsePluginState::Installed => "Installed and on.",
        ComputerUsePluginState::NotInstalled if status.restart_needed => {
            "Removed. Restart ZLO's backend to turn it off."
        }
        ComputerUsePluginState::NotInstalled => {
            "Lets agents see and use your Mac's apps: clicks, typing and screenshots, with your approval."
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

    fn status(state: ComputerUsePluginState, restart_needed: bool) -> ComputerUsePluginStatus {
        ComputerUsePluginStatus {
            state,
            active: false,
            restart_needed,
            turned_off: false,
            busy: None,
            last_error: None,
            release: "engine-v0.7.0".to_string(),
            source: "https://github.com/RiklloD/better-computer-use-plus".to_string(),
        }
    }

    #[test]
    fn the_card_says_when_a_restart_is_owed() {
        assert!(summary(&status(ComputerUsePluginState::Installed, true)).contains("Restart"));
        assert!(
            summary(&status(ComputerUsePluginState::NotInstalled, true)).contains("turn it off")
        );
        let mut on = status(ComputerUsePluginState::Installed, false);
        assert_eq!(summary(&on), "Installed, not running.");
        on.active = true;
        assert_eq!(summary(&on), "Installed and on.");
        let mut off = status(ComputerUsePluginState::Installed, false);
        off.turned_off = true;
        assert!(summary(&off).contains("COMPUTER_USE_ENABLED"));
    }

    #[test]
    fn a_pending_action_counts_as_done_once_the_status_shows_it() {
        let installed = status(ComputerUsePluginState::Installed, true);
        let removed = status(ComputerUsePluginState::NotInstalled, true);
        assert!(outcome_shown(ComputerUsePluginAction::Install, &installed));
        assert!(!outcome_shown(ComputerUsePluginAction::Install, &removed));
        assert!(outcome_shown(ComputerUsePluginAction::Remove, &removed));
        assert!(!outcome_shown(ComputerUsePluginAction::Remove, &installed));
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
    fn the_plugin_answer_reads_the_backends_wire() {
        let answer: ComputerUsePluginAnswer = serde_json::from_value(serde_json::json!({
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
        assert_eq!(answer.status.state, ComputerUsePluginState::Installed);
        assert!(answer.status.restart_needed);
        assert_eq!(
            answer.error.as_deref(),
            Some("Could not download the engine.")
        );
    }
}
