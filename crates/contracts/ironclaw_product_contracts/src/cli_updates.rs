//! Keeping each machine's coding-agent CLIs current ("update all machines
//! and all harnesses", after t3code's provider updates).
//!
//! Every backend answers for the CLIs installed on its own machine: which
//! version runs, the newest release, how it was installed, and whether ZLO
//! can update it in one click. An update runs the CLI's own updater (or the
//! package manager that installed it) on that machine, after the turns
//! running on it have finished; new turns for it wait in their queues
//! meanwhile. Nothing in a request names a command or a path: the client
//! names a [`CliAgentId`], the backend decides everything else.
//!
//! Shared by the product surface that serves these operations, the WebUI
//! transport, and the ZLO desktop client.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::descriptors::{ProductSurfaceCommandDescriptor, ProductView};

/// A coding-agent CLI the backend keeps current, as the backend names it
/// (the backend's own catalog decides which exist). Lowercase letters,
/// digits and `_`, at most 32.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct CliAgentId(String);

impl CliAgentId {
    fn validate(raw: &str) -> Result<(), String> {
        let ok = !raw.is_empty()
            && raw.len() <= 32
            && raw
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if ok {
            Ok(())
        } else {
            Err("a CLI id is 1-32 lowercase letters, digits or `_`".into())
        }
    }

    pub fn new(raw: impl Into<String>) -> Result<Self, String> {
        let raw = raw.into();
        Self::validate(&raw)?;
        Ok(Self(raw))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for CliAgentId {
    type Error = String;
    fn try_from(value: String) -> Result<Self, String> {
        Self::validate(&value)?;
        Ok(Self(value))
    }
}

impl std::fmt::Display for CliAgentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// How the CLI on this machine was installed, as far as its files show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliInstall {
    /// The vendor's own installer, which updates itself.
    Native,
    Npm,
    Pnpm,
    Bun,
    Homebrew,
    /// The copy a desktop app ships; it updates with that app.
    Bundled,
    /// Anything else (a version manager, Nix, a copy in a custom folder).
    Other,
}

/// Where the running version stands against the newest release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliVersionState {
    Current,
    Behind,
    /// The installed or the newest version could not be read.
    Unknown,
}

/// The phase of one CLI update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliUpdatePhase {
    /// Not started yet: waiting for another update of the same
    /// installation, or for the turns running on the CLI. It can still be
    /// called off.
    Queued,
    /// The updater runs, or the version is read after it; it runs to its
    /// end.
    Running,
    Succeeded,
    /// The updater finished, but the CLI still reads as outdated or its
    /// version could not be verified.
    Unchanged,
    Failed,
}

impl CliUpdatePhase {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

/// One update of one CLI, from the moment it was asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliUpdateRun {
    /// Names this run (a client follows its own run by it).
    pub id: String,
    pub phase: CliUpdatePhase,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    /// The step, or the outcome once finished. Plain words, no paths.
    pub message: String,
    /// The version before the update, when it was known.
    pub from_version: Option<String>,
    /// The version after it, once verified.
    pub to_version: Option<String>,
    /// The end of the updater's output when it failed, at most
    /// [`CLI_UPDATE_OUTPUT_MAX_BYTES`].
    pub output: Option<String>,
}

/// The most updater output a failed run keeps.
pub const CLI_UPDATE_OUTPUT_MAX_BYTES: usize = 4_000;

/// One CLI on one machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliAgentStatus {
    pub agent: CliAgentId,
    /// The name people know it by.
    pub label: String,
    /// Found on this machine.
    pub installed: bool,
    /// The version it reports (`--version`), when it answered.
    pub version: Option<String>,
    /// The newest release for how it was installed, when known.
    pub latest: Option<String>,
    pub state: CliVersionState,
    pub install: Option<CliInstall>,
    /// The command an update runs, as people would type it (shown, never
    /// taken from a request).
    pub update_command: Option<String>,
    /// ZLO can update it here in one click.
    pub can_update: bool,
    /// Why not, in words, when it cannot (`Update it with the tool that
    /// installed it`).
    pub manual_reason: Option<String>,
    /// The newest release is one ZLO is known not to work with: it is
    /// offered to nobody until a newer one is out.
    pub blocked_reason: Option<String>,
    /// Threads running on this CLI right now: an update waits for them.
    pub running_threads: u32,
    /// The last update asked for since the backend started.
    pub update: Option<CliUpdateRun>,
}

impl CliAgentStatus {
    /// An update is offered: behind, one-click, not blocked, none running.
    pub fn offers_update(&self) -> bool {
        self.state == CliVersionState::Behind
            && self.can_update
            && self.blocked_reason.is_none()
            && !self
                .update
                .as_ref()
                .is_some_and(|run| run.phase.is_active())
    }
}

/// Every CLI ZLO knows, on the machine that answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliUpdatesView {
    pub agents: Vec<CliAgentStatus>,
    /// When the newest releases were last looked up; `None` before the
    /// first look.
    pub checked_at: Option<DateTime<Utc>>,
}

/// The CLI an update or cancel is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CliUpdateRequest {
    pub agent: CliAgentId,
}

/// Every CLI on this machine, from what is known (no network). Every
/// operation here answers a [`CliUpdatesView`], or the orchestrator's error
/// document (`{error, message}`) when the request cannot be done (already
/// updating, not installed, updated where it came from).
pub const CLI_UPDATES_VIEW: ProductView<serde_json::Value, serde_json::Value> =
    ProductView::unpaginated("cli_updates.status");

/// Look the newest releases up again (and every installed version), then
/// answer the view.
pub const CLI_UPDATES_CHECK_COMMAND_ID: &str = "cli_updates.check";
pub const CLI_UPDATES_CHECK_COMMAND: ProductSurfaceCommandDescriptor<
    serde_json::Value,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(CLI_UPDATES_CHECK_COMMAND_ID);

/// Start updating one CLI (answers at once; the view follows the run).
/// Refused while an update of that CLI runs or when it cannot be updated
/// in one click.
pub const CLI_UPDATE_START_COMMAND_ID: &str = "cli_updates.start";
pub const CLI_UPDATE_START_COMMAND: ProductSurfaceCommandDescriptor<
    CliUpdateRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(CLI_UPDATE_START_COMMAND_ID);

/// Call off an update that has not started its updater yet (queued, or
/// waiting for running turns). An updater that runs is never stopped
/// halfway: that could leave the CLI half replaced.
pub const CLI_UPDATE_CANCEL_COMMAND_ID: &str = "cli_updates.cancel";
pub const CLI_UPDATE_CANCEL_COMMAND: ProductSurfaceCommandDescriptor<
    CliUpdateRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(CLI_UPDATE_CANCEL_COMMAND_ID);

#[cfg(test)]
mod tests {
    use super::*;

    fn id(raw: &str) -> CliAgentId {
        CliAgentId::new(raw).unwrap()
    }

    #[test]
    fn wire_names_are_stable_and_ids_are_checked() {
        assert_eq!(serde_json::to_value(id("alpha_cli")).unwrap(), "alpha_cli");
        assert_eq!(
            serde_json::to_value(CliInstall::Homebrew).unwrap(),
            "homebrew"
        );
        assert_eq!(
            serde_json::to_value(CliUpdatePhase::Unchanged).unwrap(),
            "unchanged"
        );
        let request: CliUpdateRequest =
            serde_json::from_value(serde_json::json!({"agent": "beta"})).unwrap();
        assert_eq!(request.agent, id("beta"));
        for bad in ["", "Beta", "../x", "a b", &"x".repeat(33)] {
            assert!(
                serde_json::from_value::<CliUpdateRequest>(serde_json::json!({"agent": bad}))
                    .is_err(),
                "{bad:?}"
            );
        }
        assert!(
            serde_json::from_value::<CliUpdateRequest>(
                serde_json::json!({"agent": "beta", "command": "rm -rf /"})
            )
            .is_err(),
            "nothing else rides along"
        );
    }

    #[test]
    fn an_update_is_offered_only_when_it_can_run() {
        let mut status = CliAgentStatus {
            agent: id("beta"),
            label: "Beta".into(),
            installed: true,
            version: Some("0.1.0".into()),
            latest: Some("0.2.0".into()),
            state: CliVersionState::Behind,
            install: Some(CliInstall::Native),
            update_command: Some("beta update".into()),
            can_update: true,
            manual_reason: None,
            blocked_reason: None,
            running_threads: 0,
            update: None,
        };
        assert!(status.offers_update());
        status.blocked_reason = Some("0.2.0 is not supported yet".into());
        assert!(!status.offers_update());
        status.blocked_reason = None;
        status.update = Some(CliUpdateRun {
            id: "1".into(),
            phase: CliUpdatePhase::Running,
            started_at: Utc::now(),
            finished_at: None,
            message: "Running beta update".into(),
            from_version: None,
            to_version: None,
            output: None,
        });
        assert!(!status.offers_update());
        status.update = None;
        status.can_update = false;
        assert!(!status.offers_update());
    }
}
