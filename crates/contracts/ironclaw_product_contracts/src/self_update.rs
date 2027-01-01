//! "Update all machines": the operator routes a client uses to see whether
//! one installation is behind its source checkout and to start its
//! self-update (`docs/internal/plans/2026-11-08-zlo-remote-environments.md`,
//! "Self-update").
//!
//! Two consumers share these shapes: the WebUI transport that serves them
//! and the ZLO desktop client that calls them. Everything the update runs
//! (repository, branch, build and install steps) comes from the backend's
//! local `[update]` config; no request field names a command, path or
//! branch, so no route takes a body at all.
//!
//! An update runs in one go ([`OPERATOR_UPDATE_PATH`]) or in two steps, the
//! way a desktop app downloads an update and installs it on restart:
//! [`OPERATOR_UPDATE_DOWNLOAD_PATH`] fetches and builds the new version into
//! a staging folder while the running one keeps going, and
//! [`OPERATOR_UPDATE_INSTALL_PATH`] later swaps the staged build in and
//! restarts. [`UpdateStatus::staged`] says what is downloaded.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// `GET` reads [`UpdateStatus`]; `POST` starts an update (`202`).
pub const OPERATOR_UPDATE_PATH: &str = "/api/operator/update";
/// `POST` fetches the source and answers the refreshed [`UpdateStatus`].
pub const OPERATOR_UPDATE_CHECK_PATH: &str = "/api/operator/update/check";

/// `POST` turns self-update on from the checkout this backend was built
/// from (no body: the path comes from the binary, never from a request) and
/// answers the refreshed [`UpdateStatus`].
pub const OPERATOR_UPDATE_ENABLE_PATH: &str = "/api/operator/update/enable";
/// `POST` turns self-update off (no body; already off: a no-op) and answers
/// the refreshed [`UpdateStatus`]. The checkout stays recorded, so enable
/// turns the same one back on.
pub const OPERATOR_UPDATE_DISABLE_PATH: &str = "/api/operator/update/disable";
/// `POST` starts a download job: fetch, fast-forward and build the new
/// version into the backend's staging folder; nothing running changes
/// (`202`).
pub const OPERATOR_UPDATE_DOWNLOAD_PATH: &str = "/api/operator/update/download";
/// `POST` starts an install job: swap the downloaded build in and restart
/// (`202`; `409 nothing_staged` when nothing is downloaded). The optional
/// query parameter [`INSTALL_EXPECT_PARAM`] names the staged commit the
/// person confirmed; another one answers `409 staged_changed`.
pub const OPERATOR_UPDATE_INSTALL_PATH: &str = "/api/operator/update/install";
/// The install route's query parameter: a [`UpdateCommit`].
pub const INSTALL_EXPECT_PARAM: &str = "expect";
/// The enable route's optional query parameter: `"release"` or `"source"`.
pub const ENABLE_METHOD_PARAM: &str = "method";

/// A full git commit hash (40 or 64 lowercase hex characters): the only
/// request input any update route takes, and only to compare.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct UpdateCommit(String);

impl UpdateCommit {
    pub fn new(raw: impl Into<String>) -> Result<Self, String> {
        let raw = raw.into();
        let hex = raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if hex && matches!(raw.len(), 40 | 64) {
            Ok(Self(raw))
        } else {
            Err("not a full commit hash".into())
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for UpdateCommit {
    type Error = String;
    fn try_from(value: String) -> Result<Self, String> {
        Self::new(value)
    }
}
/// Most commit subjects an [`AvailableUpdate`] carries.
pub const MAX_UPDATE_SUBJECTS: usize = 20;
/// Most characters of one commit subject.
pub const MAX_UPDATE_SUBJECT_CHARS: usize = 200;
/// Most lines of [`UpdateRun::log_tail`].
pub const MAX_UPDATE_LOG_TAIL_LINES: usize = 40;

/// How this installation updates itself (`[update] method`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateMethod {
    /// Fast-forward a local source checkout, rebuild, reinstall.
    Source,
    /// Download prebuilt binaries from the configured release, verify SHA-256, reinstall.
    Release,
    /// Not set up: updates are refused.
    #[default]
    None,
}

/// The build that is running now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildInfo {
    pub version: String,
    /// Full commit hash the binary was built from, when the build knew it.
    pub commit: Option<String>,
}

/// What the last check found upstream of the running build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableUpdate {
    /// Full hash of the upstream branch tip.
    pub commit: String,
    /// Commits between the running build and `commit`.
    pub behind: u32,
    /// Newest first, at most [`MAX_UPDATE_SUBJECTS`].
    pub subjects: Vec<String>,
    pub checked_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateRunState {
    /// No update has run here.
    #[default]
    Idle,
    Running,
    Succeeded,
    Failed,
}

/// What an update job does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateJob {
    /// Fetch, build, install and restart in one go. Older backends only
    /// run this, so a record without the field reads as it.
    #[default]
    Update,
    /// Fetch and build into the staging folder; install nothing.
    Download,
    /// Install the downloaded build and restart.
    Install,
}

/// A build that is downloaded and waits to be installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedUpdate {
    /// Full hash of the commit the staged build was built from.
    pub commit: String,
    pub staged_at: DateTime<Utc>,
}

/// The last (or current) update job. Kept on disk by the backend, so it
/// reads the same after the backend restarted itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateRun {
    pub state: UpdateRunState,
    /// Names this job from its reservation to its outcome, so a client
    /// follows the job its own start returned and no other. Absent from
    /// older backends (a client falls back to the start time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// What the job does. Absent from older backends (reads as
    /// [`UpdateJob::Update`]).
    #[serde(default)]
    pub job: UpdateJob,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    /// One line: the step in progress, or the outcome.
    pub message: Option<String>,
    /// The end of the job's log, at most [`MAX_UPDATE_LOG_TAIL_LINES`] lines.
    #[serde(default)]
    pub log_tail: String,
}

/// The prebuilt channel's decision for this installation. Only Ready may
/// trigger an unattended download. Building and Fallback need a user action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseState {
    Unchecked,
    Ready,
    Building,
    Fallback,
    Failed,
}

/// `GET /api/operator/update`, and the body of the check and start replies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_state: Option<ReleaseState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_error: Option<String>,
    pub method: UpdateMethod,
    pub current: BuildInfo,
    /// `None` until a check ran, or when the check found nothing newer.
    pub available: Option<AvailableUpdate>,
    pub last_run: UpdateRun,
    /// Self-update is off, and this backend knows the source checkout it was
    /// built from: [`OPERATOR_UPDATE_ENABLE_PATH`] can turn it on. Absent
    /// from older backends (reads as `false`).
    #[serde(default)]
    pub can_enable: bool,
    /// A downloaded build waiting for [`OPERATOR_UPDATE_INSTALL_PATH`].
    /// Absent from older backends, which cannot download.
    #[serde(default)]
    pub staged: Option<StagedUpdate>,
    /// Commits in the running build that the update source does not have:
    /// this installation was built from local work, so no update is offered
    /// (`available` is `None`) until that work is published. Absent from
    /// older backends and when zero.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub local_changes: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// The `error` code of a refused update call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateErrorCode {
    /// `[update] method` is `none` (or the section is missing).
    NotConfigured,
    /// Another update holds the lock.
    UpdateRunning,
    /// The fetch or the checkout's state refused the check; `message` says why.
    CheckFailed,
    /// Self-update could not be turned on from here: this backend was not
    /// built from a checkout that is still there; `message` says what to do.
    NoCheckout,
    /// An install was asked for, but nothing is downloaded.
    NothingStaged,
    /// This build cannot download and install later (it does not know its
    /// own commit); it updates in one go ([`OPERATOR_UPDATE_PATH`]).
    DownloadUnsupported,
    /// The staged build is not the one the install named.
    StagedChanged,
    /// The install's `expect` is not a full commit hash (`400`).
    InvalidExpect,
}

impl UpdateErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotConfigured => "not_configured",
            Self::UpdateRunning => "update_running",
            Self::CheckFailed => "check_failed",
            Self::NoCheckout => "no_checkout",
            Self::NothingStaged => "nothing_staged",
            Self::DownloadUnsupported => "download_unsupported",
            Self::StagedChanged => "staged_changed",
            Self::InvalidExpect => "invalid_expect",
        }
    }
}

/// Why a self-update call was refused. The transport maps each variant to a
/// fixed status and code; detail for the operator travels in `message`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SelfUpdateError {
    /// `[update] method` is `none`.
    #[error("self-update is not set up on this machine")]
    NotConfigured,
    /// Another update holds the lock.
    #[error("an update is already running")]
    AlreadyRunning,
    /// The fetch or the checkout refused the check (dirty, diverged,
    /// unreachable remote). The message is operator-facing and holds no
    /// secret; the implementor logged the rest.
    #[error("update check failed: {0}")]
    CheckFailed(String),
    /// Self-update cannot be turned on from here: no source checkout this
    /// backend was built from, or it is not a usable checkout. The message
    /// is operator-facing and holds no secret.
    #[error("self-update cannot be turned on: {0}")]
    NoCheckout(String),
    /// An install was asked for, but nothing is downloaded.
    #[error("no downloaded update to install")]
    NothingStaged,
    /// This build cannot download now and install later.
    #[error("this build updates in one go")]
    DownloadUnsupported,
    /// The staged build is not the one the install named.
    #[error("the downloaded update changed")]
    StagedChanged,
    /// The update records or the job could not be read or started; the
    /// implementor logged the cause.
    #[error("self-update is unavailable")]
    Unavailable,
}

/// The host's self-update machinery: config, git, the detached job and its
/// records. Called by the WebUI routes and by Nova's
/// tools; implemented by the `ironclaw` binary, which alone knows how this host was installed. No
/// method takes request input.
#[async_trait]
pub trait SelfUpdateService: Send + Sync {
    /// Current state, from the records on disk. No network.
    async fn status(&self) -> Result<UpdateStatus, SelfUpdateError>;
    /// Fetch the configured branch and record what is available.
    async fn check(&self) -> Result<UpdateStatus, SelfUpdateError>;
    /// Start the update job, detached from this process, and answer the
    /// status with `last_run.state = running`.
    async fn start(&self) -> Result<UpdateStatus, SelfUpdateError>;
    /// Start a download job (fetch and build into the staging folder,
    /// install nothing), detached like [`Self::start`].
    async fn download(&self) -> Result<UpdateStatus, SelfUpdateError>;
    /// Start an install job for the downloaded build, detached like
    /// [`Self::start`]; [`SelfUpdateError::NothingStaged`] when nothing is
    /// downloaded.
    async fn install(&self, expect: Option<UpdateCommit>) -> Result<UpdateStatus, SelfUpdateError>;
    /// Turn self-update on (or switch between `source` and `release`) and
    /// answer the status. `None` keeps the default behavior (source checkout,
    /// no-op if already on).
    async fn enable(&self, method: Option<UpdateMethod>) -> Result<UpdateStatus, SelfUpdateError>;
    /// Turn self-update off (already off: a no-op) and answer the status.
    /// A job that is already running finishes.
    async fn disable(&self) -> Result<UpdateStatus, SelfUpdateError>;
}

/// Bound one commit subject to [`MAX_UPDATE_SUBJECT_CHARS`] characters
/// (by characters, never bytes), dropping control characters.
pub fn bound_subject(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(MAX_UPDATE_SUBJECT_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_matches_the_wire_contract() {
        let json = serde_json::json!({
            "method": "source",
            "current": { "version": "1.2.0", "commit": "aaaa" },
            "available": {
                "commit": "bbbb", "behind": 2,
                "subjects": ["Fix it", "Add it"],
                "checked_at": "2026-11-08T21:00:00Z"
            },
            "last_run": {
                "state": "failed",
                "job": "download",
                "started_at": "2026-11-08T21:01:00Z",
                "finished_at": "2026-11-08T21:02:00Z",
                "message": "The checkout has local changes.",
                "log_tail": "git status\n M a.rs"
            },
            "can_enable": false,
            "staged": { "commit": "bbbb", "staged_at": "2026-11-08T21:02:00Z" }
        });
        let parsed: UpdateStatus = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(parsed.last_run.state, UpdateRunState::Failed);
        assert_eq!(parsed.last_run.job, UpdateJob::Download);
        assert_eq!(
            parsed.staged.as_ref().map(|s| s.commit.as_str()),
            Some("bbbb")
        );
        assert_eq!(serde_json::to_value(&parsed).unwrap(), json);
        assert_eq!(UpdateErrorCode::UpdateRunning.as_str(), "update_running");
        assert_eq!(
            serde_json::to_value(UpdateErrorCode::NoCheckout).unwrap(),
            UpdateErrorCode::NoCheckout.as_str()
        );
        // An older backend's status has no `can_enable`.
        let mut older = json;
        older.as_object_mut().unwrap().remove("can_enable");
        older.as_object_mut().unwrap().remove("staged");
        older["last_run"].as_object_mut().unwrap().remove("job");
        let parsed: UpdateStatus = serde_json::from_value(older).unwrap();
        assert!(!parsed.can_enable);
        assert_eq!(parsed.staged, None, "an older backend downloads nothing");
        assert_eq!(parsed.local_changes, 0);
        let mut local = serde_json::to_value(&parsed).unwrap();
        assert!(local.get("local_changes").is_none(), "left out when zero");
        local["local_changes"] = 9.into();
        let parsed_local: UpdateStatus = serde_json::from_value(local).unwrap();
        assert_eq!(parsed_local.local_changes, 9);
        assert_eq!(parsed.last_run.job, UpdateJob::Update);
        assert_eq!(UpdateErrorCode::NothingStaged.as_str(), "nothing_staged");
        assert_eq!(parsed.last_run.id, None, "an older backend names no run");
        assert!(UpdateCommit::new("b".repeat(40)).is_ok());
        assert!(UpdateCommit::new("b".repeat(64)).is_ok());
        for bad in [
            "bbbb",
            "B".repeat(40).as_str(),
            "g".repeat(40).as_str(),
            "../x",
        ] {
            assert!(UpdateCommit::new(bad).is_err(), "{bad}");
        }
        assert_eq!(
            serde_json::to_value(UpdateErrorCode::NotConfigured).unwrap(),
            UpdateErrorCode::NotConfigured.as_str()
        );
    }

    #[test]
    fn subjects_are_bounded_by_characters() {
        let long = "é".repeat(MAX_UPDATE_SUBJECT_CHARS + 5);
        assert_eq!(
            bound_subject(&long).chars().count(),
            MAX_UPDATE_SUBJECT_CHARS
        );
        assert_eq!(bound_subject("a\u{1b}[31mb"), "a[31mb");
    }
}
