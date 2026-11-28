//! Settings → Plugins → Computer Use: the one-click plugin that installs the
//! patched Open Computer Use engine from our git repository on the
//! backend's machine (`GET/POST /computer-use/plugin`). The backend does the
//! download, checksum and unpack; this card shows its state, Install and
//! Remove, and Restart when the backend must start again to pick the change
//! up. The app never restarts the backend on its own: a restart stops the
//! threads running now, so the person presses it.

use std::time::{Duration, Instant};

use zlo_client::ClientError;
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

#[derive(Default)]
pub struct ComputerPlugin {
    /// `None` until the backend answered (and while it is not an operator's,
    /// or too old to know the plugin: the card is hidden then).
    pub status: Option<ComputerUsePluginStatus>,
    /// The action running now.
    pub busy: Option<ComputerUsePluginAction>,
    pub confirm_remove: bool,
    /// Waiting for the restarted backend.
    pub restarting: bool,
    pub error: Option<String>,
}

impl ComputerPlugin {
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
            Ok(answer) => st(s).status = Some(answer.status),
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
    if plugin.busy.is_some() || plugin.restarting {
        return;
    }
    plugin.busy = Some(action);
    plugin.error = None;
    jobs::run(
        s,
        "computer-plugin",
        move |c| async move { c.computer_plugin_action(action).await },
        |s, result: Result<ComputerUsePluginAnswer, ClientError>, tx| {
            // The reply to the person's own action: let it move.
            tx.animated();
            let plugin = st(s);
            plugin.busy = None;
            match result {
                Ok(answer) => {
                    plugin.error = answer.error;
                    plugin.status = Some(answer.status);
                }
                Err(e) => plugin.error = Some(e.to_string()),
            }
        },
    );
}

/// The backend can be restarted from here: this Mac's, started by this app.
pub fn can_restart_here(s: &State) -> bool {
    crate::cli_install::backend_on_this_mac(s)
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
        assert_eq!(
            summary(&status(ComputerUsePluginState::Installed, false)),
            "Installed and on."
        );
        let mut off = status(ComputerUsePluginState::Installed, false);
        off.turned_off = true;
        assert!(summary(&off).contains("COMPUTER_USE_ENABLED"));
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
