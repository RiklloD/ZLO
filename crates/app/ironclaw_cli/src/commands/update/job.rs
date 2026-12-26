//! One update job, and the outcome it records in `run.json`. Three kinds
//! ([`UpdateJob`]):
//!
//! - `update`: lock, fetch, build the fetched commit into the staging folder,
//!   install from it, restart — all in one go (`zlo update`, older clients).
//! - `download`: the same up to the build, then stop: the new version
//!   waits in `<reborn_home>/update/staged/` (`staged.json` names its
//!   commit) while the running one keeps going.
//! - `install`: install the staged build and restart. No fetch, no build:
//!   this is the quick "restart to install" step.
//!
//! The job outlives the backend that starts it. The backend keeps its own
//! binary at start (`<reborn_home>/update/zlo-updater-<pid>`) and runs
//! `zlo-updater-<pid> update --run-job --install-path <its own path>
//! --run-id <reservation>` in a
//! new process group (on Linux under systemd, in its own transient
//! `systemd-run --user` unit), with stdin closed and output appended to
//! `update.log`. So:
//!
//! - quitting ZLO (which `bundle.sh` does, and which stops its backend), a
//!   launchd stop or a `systemctl restart` of the backend's unit does not
//!   reach the job;
//! - `bundle.sh`'s "wait until nothing under ZLO.app runs" never waits on
//!   the job, which runs from outside the bundle;
//! - replacing the installed binary or app does not touch the running job.
//!
//! The backend that comes back reads `run.json`, so a remote caller sees
//! the outcome after the restart.
//!
//! Building, installing and restarting sit behind [`UpdateHost`]; tests
//! never run `bundle.sh` or replace a binary.

use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::Context as _;
use ironclaw_config::{REBORN_HOME_ENV, REBORN_PROFILE_ENV, SourceUpdateSettings, UpdateSettings};
use ironclaw_product_contracts::self_update::{
    StagedUpdate, UpdateCommit, UpdateJob, UpdateRunState,
};

use super::git::{Checkout, Scope};
use super::records::{self, CheckRecord, RunRecord, StagedRecord, UpdatePaths};
use super::release::{self, ReleaseManifest};

/// Where `cargo build --release -p ironclaw --bin zlo` leaves the binary.
const BUILT_BINARY: &str = "target/release/zlo";
/// The script that builds ZLO.app.
const BUNDLE_SCRIPT: &str = "tools/ironclaw_blood/bundle.sh";
/// Where `bundle.sh --no-install` leaves the app.
const BUILT_APP: &str = "tools/ironclaw_blood/build/ZLO.app";
/// The script that builds the Linux window and, with `--stage DIR`, lays
/// its files out in a folder.
const LINUX_WINDOW_SCRIPT: &str = "tools/ironclaw_blood/install-linux.sh";
/// The two programs of a Linux desktop install (`install-linux.sh`): the
/// window and the backend it starts, side by side.
const LINUX_WINDOW: &str = "zlo";
const LINUX_BACKEND: &str = "zlo-backend";
/// The window's fonts and pictures beside it: a folder an install owns whole.
const LINUX_WINDOW_ASSETS: &str = "assets";
/// Where a staged Linux build keeps the window's files.
const STAGED_WINDOW: &str = "window";
/// The scripts that swap a built ZLO.app in (quit, replace, reopen), as
/// this updater was built with them: written next to the staged app at
/// install time, so the install depends neither on the checkout (moved,
/// deleted, or on a branch with older scripts) nor on what it built.
/// macOS only, where a ZLO.app exists (and a container build of the
/// backend, which copies only `crates/`, never reads `tools/`).
#[cfg(target_os = "macos")]
fn install_scripts() -> &'static [(&'static str, &'static str)] {
    &[
        (
            "install_app.sh",
            include_str!("../../../../../../tools/ironclaw_blood/install_app.sh"),
        ),
        (
            "running.sh",
            include_str!("../../../../../../tools/ironclaw_blood/running.sh"),
        ),
    ]
}

#[cfg(not(target_os = "macos"))]
fn install_scripts() -> &'static [(&'static str, &'static str)] {
    &[]
}

/// Tells `running.sh` the pid of the detached updater, where its walk up
/// the process tree stops: the ZLO above it is what the install quits.
const UPDATER_PID_ENV: &str = "ZLO_UPDATER_PID";

/// How this host runs IronClaw, read from the backend binary's path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InstallKind {
    /// `…/ZLO.app/Contents/MacOS/zlo-backend`: rebuilt by the repo's
    /// `tools/ironclaw_blood/bundle.sh`, which installs over `app` (wherever
    /// that bundle lives, `ZLO_INSTALL_DEST`) and reopens it; ZLO then
    /// starts its new backend.
    Zlo { app: PathBuf },
    /// A plain `zlo` binary (or a pre-ZLO `ironclaw` one): `cargo build
    /// --release -p ironclaw` (the package keeps that name; its binary is
    /// `zlo`), then the file at `target` is replaced atomically.
    Binary { target: PathBuf },
    /// `<dir>/zlo-backend` beside a `<dir>/zlo` window, outside any
    /// `.app`: the Linux desktop install `install-linux.sh` lays out
    /// (`~/.local/share/zlo/app/`). Both programs and the files the window
    /// needs are rebuilt from the checkout and each replaced atomically;
    /// the window restarts the backend it supervises and reopens itself.
    LinuxApp { dir: PathBuf },
}

impl InstallKind {
    /// What the binary at `install_path` is part of: ZLO.app, a Linux
    /// desktop install, or a plain backend.
    pub(crate) fn scope_of(install_path: &Path) -> Scope {
        if Self::app_bundle_of(install_path).is_some()
            || Self::linux_app_dir_of(install_path).is_some()
        {
            Scope::App
        } else {
            Scope::Backend
        }
    }

    pub(crate) fn scope(&self) -> Scope {
        match self {
            Self::Zlo { .. } | Self::LinuxApp { .. } => Scope::App,
            Self::Binary { .. } => Scope::Backend,
        }
    }

    pub(crate) fn detect(install_path: &Path) -> Self {
        if let Some(app) = Self::app_bundle_of(install_path) {
            Self::Zlo { app }
        } else if let Some(dir) = Self::linux_app_dir_of(install_path) {
            Self::LinuxApp { dir }
        } else {
            Self::Binary {
                target: install_path.to_path_buf(),
            }
        }
    }

    /// `<app>.app/Contents/MacOS/zlo-backend` → `<app>.app` (path shape only).
    fn app_bundle_of(install_path: &Path) -> Option<PathBuf> {
        if install_path.file_name().is_none_or(|n| n != LINUX_BACKEND) {
            return None;
        }
        install_path
            .parent()
            .filter(|dir| dir.ends_with("Contents/MacOS"))
            .and_then(Path::parent)
            .and_then(Path::parent)
            .filter(|app| app.extension().is_some_and(|ext| ext == "app"))
            .map(Path::to_path_buf)
    }

    /// `<dir>/zlo-backend` with the window `<dir>/zlo` beside it, outside a
    /// `Contents/MacOS` folder → `<dir>`. Unlike the bundle this reads the
    /// disk: a lone `zlo-backend` (or a `--light` install, which has none)
    /// is no desktop install.
    fn linux_app_dir_of(install_path: &Path) -> Option<PathBuf> {
        if install_path.file_name().is_none_or(|n| n != LINUX_BACKEND) {
            return None;
        }
        install_path
            .parent()
            .filter(|dir| !dir.ends_with("Contents/MacOS"))
            .filter(|dir| dir.join(LINUX_WINDOW).is_file())
            .map(Path::to_path_buf)
    }
}

/// After the build: did something restart the backend?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Restarted {
    /// `bundle.sh` reopened ZLO, which starts its new backend.
    ByZlo,
    /// The installed `zlo service` was restarted.
    Service,
    /// Nothing manages the backend here; someone restarts `zlo serve`.
    No,
    /// The Linux window's backend was stopped, and the window started the
    /// new one; the window itself runs its new binary once reopened.
    ByWindow,
    /// A Linux desktop install with no window running its backend here:
    /// opening ZLO runs both new binaries.
    OpenWindow,
}

/// The side-effecting half of a job. The production impl runs `cargo` /
/// `bundle.sh`, replaces the binary or app and restarts the service; tests
/// record.
pub(crate) trait UpdateHost {
    /// Build from `repo` into `staging` (an empty folder), writing tool
    /// output to `log`. Installs nothing: the running version keeps going.
    fn build_staged(
        &self,
        kind: &InstallKind,
        repo: &Path,
        staging: &Path,
        log: &std::fs::File,
    ) -> anyhow::Result<()>;

    /// Install the build [`Self::build_staged`] left in `staging` over
    /// `kind`.
    fn install_staged(
        &self,
        kind: &InstallKind,
        staging: &Path,
        log: &std::fs::File,
    ) -> anyhow::Result<()>;

    /// Restart what runs the backend, after a successful install. `paths`
    /// locates the Reborn home (the desktop window's backend pid file).
    /// `backend_pid`: the backend that was serving when the job started;
    /// wherever something starts the new one, that process must be gone
    /// afterwards (a backend that outlives its install keeps answering as
    /// the old build).
    fn restart(
        &self,
        kind: &InstallKind,
        paths: &UpdatePaths,
        backend_pid: Option<u32>,
    ) -> anyhow::Result<Restarted>;

    /// After a job that succeeded: a Linux window still running the
    /// window binary the install replaced gets [`STALE_WINDOW_GRACE`] to
    /// reopen itself; one that does not (it predates `relaunch.blood`, or
    /// hangs) is reopened from here. Nothing to do elsewhere.
    fn reopen_stale_windows(&self, _kind: &InstallKind) {}
}

/// Everything one job needs, all from local config and the process itself.
pub(crate) struct JobInput<'a> {
    pub job: UpdateJob,
    /// Run id reserved by the caller, if any; `None` mints a fresh id.
    pub run_id: Option<String>,
    /// An install's confirmed staged commit: any other is refused.
    pub expect: Option<UpdateCommit>,
    pub paths: &'a UpdatePaths,
    pub settings: &'a UpdateSettings,
    /// The commit of the backend that is serving now, when known. Not
    /// this process's own build: the job runs a copy of the installed
    /// binary, which is newer than a backend that outlived an install.
    pub running_commit: Option<&'a str>,
    /// The commit of the installed binary (this process's own build), when
    /// it differs in meaning from `running_commit`: `None` reads as "the
    /// same build".
    pub installed_commit: Option<&'a str>,
    /// The serving backend's process, for the restart to replace.
    pub backend_pid: Option<u32>,
    pub install: InstallKind,
}

/// Why a job did not run at all (nothing recorded).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum JobRefused {
    AlreadyRunning,
}

/// Run one job to its end and return the record it left in `run.json`.
pub(crate) fn run_job(
    input: JobInput<'_>,
    host: &dyn UpdateHost,
    progress: &mut dyn FnMut(&str),
) -> anyhow::Result<Result<RunRecord, JobRefused>> {
    let Some(lock) = records::lock_for_job(input.paths)? else {
        return Ok(Err(JobRefused::AlreadyRunning));
    };
    run_locked(&lock, input, host, progress).map(Ok)
}

/// [`run_job`] for a caller that already holds the lock (the detached job,
/// which reads `[update]` only once it has it).
pub(crate) fn run_locked(
    _lock: &records::UpdateLock,
    input: JobInput<'_>,
    host: &dyn UpdateHost,
    progress: &mut dyn FnMut(&str),
) -> anyhow::Result<RunRecord> {
    let mut log = records::fresh_log(input.paths)?;
    let first = match (input.job, input.settings) {
        (UpdateJob::Install, _) => "Installing the downloaded update",
        (UpdateJob::Update | UpdateJob::Download, UpdateSettings::Release(_)) => {
            "Checking the latest release"
        }
        (UpdateJob::Update | UpdateJob::Download, UpdateSettings::Source(_)) => {
            "Fetching the source"
        }
    };
    let mut record = RunRecord::running(first).for_job(input.job);
    // The reservation's id carries on, so a client follows this job.
    if let Some(id) = input.run_id.clone() {
        record.id = Some(id);
    }
    let mut step = |record: &mut RunRecord, message: &str, log: &mut std::fs::File| {
        record.message = Some(message.to_string());
        if let Err(error) = writeln!(log, "== {message}") {
            tracing::debug!(%error, "update: could not append to the run log");
        }
        progress(message);
        records::write_run(input.paths, record)
    };
    step(&mut record, first, &mut log)?;
    let outcome = steps(&input, host, &mut record, &mut log, &mut step);
    let (finished, installed) = match outcome {
        Ok((message, installed)) => (record.finish(UpdateRunState::Succeeded, message), installed),
        Err(error) => {
            if let Err(error) = writeln!(log, "!! {error:#}") {
                tracing::debug!(%error, "update: could not append to the run log");
            }
            (
                record.finish(UpdateRunState::Failed, format!("{error}")),
                false,
            )
        }
    };
    records::write_run(input.paths, &finished)?;
    progress(finished.message.as_deref().unwrap_or_default());
    // After the outcome is written: a window of this install's own run
    // reopens once it reads it, so its grace starts here. Never run after a
    // Download or an Already-up-to-date no-op.
    if installed && finished.state == UpdateRunState::Succeeded {
        host.reopen_stale_windows(&input.install);
    }
    Ok(finished)
}

type Step<'s> = dyn FnMut(&mut RunRecord, &str, &mut std::fs::File) -> anyhow::Result<()> + 's;

fn steps(
    input: &JobInput<'_>,
    host: &dyn UpdateHost,
    record: &mut RunRecord,
    log: &mut std::fs::File,
    step: &mut Step<'_>,
) -> anyhow::Result<(String, bool)> {
    match input.job {
        UpdateJob::Install => return install(input, host, record, log, step).map(|m| (m, true)),
        UpdateJob::Update | UpdateJob::Download => {}
    }
    match fetch(input)? {
        Fetched::Nothing(message) => {
            // The running build is as new as the source: a staged build
            // has nothing left to give.
            records::clear_staged(input.paths)?;
            Ok((message, false))
        }
        // Installed already, by an install the serving backend outlived:
        // nothing to build or swap, only that backend to replace.
        Fetched::Installed(head) => {
            let short = short(&head);
            records::clear_staged(input.paths)?;
            if input.job == UpdateJob::Download {
                let staging = input.paths.staged_dir();
                std::fs::create_dir_all(&staging)
                    .with_context(|| format!("create {}", staging.display()))?;
                records::write_staged(
                    input.paths,
                    &StagedRecord {
                        commit: head.clone(),
                        staged_at: chrono::Utc::now(),
                        base: input.running_commit.map(str::to_string),
                        installed: true,
                    },
                )?;
                return Ok((
                    format!("{short} is already installed here. Restart to run it."),
                    false,
                ));
            }
            restart_into(input, host, record, log, step, short).map(|m| (m, true))
        }
        Fetched::Build(head) => stage_and_finish(input, host, record, log, step, &head, None),
        Fetched::Release(m) => stage_and_finish(input, host, record, log, step, &m.commit, Some(&m)),
    }
}

fn stage_and_finish(
    input: &JobInput<'_>,
    host: &dyn UpdateHost,
    record: &mut RunRecord,
    log: &mut std::fs::File,
    step: &mut Step<'_>,
    head: &str,
    manifest: Option<&ReleaseManifest>,
) -> anyhow::Result<(String, bool)> {
    let short = short(head);
    if input.job == UpdateJob::Download
        && records::read_staged(input.paths)?
            .and_then(|s| s.offer(input.running_commit))
            .is_some_and(|s| s.commit == head)
    {
        return Ok((format!("{short} is downloaded. Restart to install it."), false));
    }
    match (manifest, input.settings) {
        (Some(m), _) => {
            step(record, &format!("Downloading prebuilt {short}"), log)?;
            release::stage_release(input.paths, &input.install, input.running_commit, m, log)
                .map_err(|e| anyhow::anyhow!("The download failed: {e:#}. See the log."))?;
        }
        (None, UpdateSettings::Source(source)) => {
            step(record, &format!("Building {short} (this takes a few minutes)"), log)?;
            stage_source(input, source, host, head, log)
                .map_err(|e| anyhow::anyhow!("The build failed: {e:#}. See the log."))?;
        }
        (None, UpdateSettings::Release(_)) => {
            anyhow::bail!("internal error: source build requested without source settings");
        }
    }
    if input.job == UpdateJob::Download {
        return Ok((format!("Downloaded {short}. Restart to install it."), false));
    }
    install(input, host, record, log, step).map(|m| (m, true))
}

/// What the fetch found.
enum Fetched {
    /// Nothing to build; the outcome line.
    Nothing(String),
    /// The fast-forwarded head, which this computer needs built from source.
    Build(String),
    /// A prebuilt GitHub Release manifest to download and unpack.
    Release(ReleaseManifest),
    /// The upstream head is what is installed here, but an older backend
    /// still serves: restart it.
    Installed(String),
}

fn fetch(input: &JobInput<'_>) -> anyhow::Result<Fetched> {
    match input.settings {
        UpdateSettings::Source(source) => fetch_source(input, source),
        UpdateSettings::Release(rel) => {
            let manifest = release::fetch_manifest(rel, None)?;
            let head = manifest.commit.clone();
            if input.running_commit == Some(head.as_str()) {
                record_nothing_new(input, &head, 0)?;
                return Ok(Fetched::Nothing(format!("Already up to date ({}).", short(&head))));
            }
            if input.running_commit.is_some() && input.installed_commit == Some(head.as_str()) {
                return Ok(Fetched::Installed(head));
            }
            Ok(Fetched::Release(manifest))
        }
    }
}

fn fetch_source(input: &JobInput<'_>, source: &SourceUpdateSettings) -> anyhow::Result<Fetched> {
    let checkout = Checkout::open(&source.repo).map_err(anyhow::Error::new)?;
    let tracking = checkout
        .tracking(source.branch.as_deref())
        .map_err(anyhow::Error::new)?;
    // The update is the fetched upstream commit, built in a tree of its
    // own: what the checkout itself holds (edits, other commits) is never
    // built and never in the way.
    let head = checkout.fetch(&tracking).map_err(anyhow::Error::new)?;
    let short = short(&head);
    if input.running_commit == Some(head.as_str()) {
        record_nothing_new(input, &head, 0)?;
        return Ok(Fetched::Nothing(format!("Already up to date ({short}).")));
    }
    // A build of local work: the upstream would take that work away.
    let local = checkout
        .unpublished(input.running_commit, &head)
        .map_err(anyhow::Error::new)?;
    if local > 0 {
        record_nothing_new(input, &head, local)?;
        return Ok(Fetched::Nothing(local_build_line(local)));
    }
    // Keep a clean checkout in step. One with edits or commits of its own
    // is left exactly as it is.
    if let Err(refusal) = checkout.fast_forward(&tracking) {
        tracing::debug!(target: "ironclaw::reborn::cli::update", %refusal, "update: the checkout stays where it is");
    }
    if input.running_commit.is_some() && input.installed_commit == Some(head.as_str()) {
        return Ok(Fetched::Installed(head));
    }
    // New commits that change nothing this computer runs (the app's sources
    // on a plain backend, docs anywhere): no rebuild, no restart.
    if let Some(running) = input.running_commit
        && !checkout
            .changes_install(input.install.scope(), running, &head)
            .map_err(anyhow::Error::new)?
    {
        record_nothing_new(input, &head, 0)?;
        return Ok(Fetched::Nothing(format!(
            "Up to date: nothing new for this computer (source is at {short})."
        )));
    }
    Ok(Fetched::Build(head))
}

/// A job that found nothing to build answers the check too: the status
/// stops offering the update this job was started for.
fn record_nothing_new(input: &JobInput<'_>, head: &str, local: u32) -> anyhow::Result<()> {
    records::write_check(
        input.paths,
        &CheckRecord {
            upstream: head.to_string(),
            behind: 0,
            subjects: Vec::new(),
            checked_at: chrono::Utc::now(),
            local_changes: local,
            checked_commit: input.running_commit.map(str::to_string),
        },
    )
}

/// The outcome line for a build that carries `local` commits the update
/// source does not have.
pub(crate) fn local_build_line(local: u32) -> String {
    let changes = if local == 1 {
        "1 change".to_string()
    } else {
        format!("{local} changes")
    };
    format!(
        "Nothing to install: this ZLO was built with {changes} of its own that the update source does not have yet."
    )
}

/// Build `head` into a fresh staging folder and record it there. The old
/// staged build (if any) is forgotten first, so a failed build never leaves
/// a record naming a half-built folder. The build runs in the build
/// worktree (`UpdatePaths::build_dir`), so the record's commit is exactly
/// what was built.
fn stage_source(
    input: &JobInput<'_>,
    source: &SourceUpdateSettings,
    host: &dyn UpdateHost,
    head: &str,
    log: &std::fs::File,
) -> anyhow::Result<()> {
    records::clear_staged(input.paths)?;
    let staging = input.paths.staged_dir();
    std::fs::create_dir_all(&staging).with_context(|| format!("create {}", staging.display()))?;
    // Built from a worktree of its own pinned to `head`, never from the
    // checkout: edits there (during the build or not) cannot reach it.
    let tree = Checkout::open(&source.repo)
        .and_then(|c| c.build_tree(&input.paths.build_dir(), head))
        .map_err(anyhow::Error::new)?;
    host.build_staged(&input.install, tree.path(), &staging, log)?;
    // Still exactly `head` after the build, or it is not that build.
    tree.at_clean(head).map_err(anyhow::Error::new)?;
    records::write_staged(
        input.paths,
        &StagedRecord {
            commit: head.to_string(),
            staged_at: chrono::Utc::now(),
            base: input.running_commit.map(str::to_string),
            installed: false,
        },
    )
}

/// Install the staged build and restart.
fn install(
    input: &JobInput<'_>,
    host: &dyn UpdateHost,
    record: &mut RunRecord,
    log: &mut std::fs::File,
    step: &mut Step<'_>,
) -> anyhow::Result<String> {
    let Some(downloaded) = records::read_staged(input.paths)? else {
        anyhow::bail!("Nothing is downloaded to install. Download the update first.");
    };
    // Downloaded over another build (something else got installed since):
    // installing it could go backwards. It is spent either way. A one-go
    // update installs what it built a moment ago under this same lock
    // (the only way a build that does not know its commit updates).
    let offered = if input.job == UpdateJob::Update {
        Some(StagedUpdate {
            commit: downloaded.commit.clone(),
            staged_at: downloaded.staged_at,
        })
    } else {
        downloaded.offer(input.running_commit)
    };
    let Some(staged) = offered else {
        records::clear_staged(input.paths)?;
        anyhow::bail!(
            "The downloaded update ({}) no longer applies to the build running here. Download it again.",
            short(&downloaded.commit)
        );
    };
    let confirmed = input.expect.as_ref().map(|c| short(c.as_str()).to_string());
    let short = short(&staged.commit).to_string();
    // The person confirmed one build; another client may have replaced it
    // since. Checked here, under the lock, right before the swap.
    if let (Some(expect), Some(confirmed)) = (&input.expect, &confirmed)
        && expect.as_str() != staged.commit
    {
        anyhow::bail!(
            "The downloaded update changed to {short} after {confirmed} was confirmed; nothing was installed."
        );
    }
    if downloaded.installed {
        // Recorded as installed, but something else was installed since.
        if input.installed_commit != Some(staged.commit.as_str()) {
            records::clear_staged(input.paths)?;
            anyhow::bail!(
                "{short} is no longer the build installed here. Check for updates again."
            );
        }
        records::clear_staged(input.paths)?;
        return restart_into(input, host, record, log, step, &short);
    }
    step(record, &format!("Installing {short}; restarting"), log)?;
    host.install_staged(&input.install, &input.paths.staged_dir(), log)
        .map_err(|e| anyhow::anyhow!("Installing {short} failed: {e:#}. See the log."))?;
    // Installed: the staged copy is spent (the install copied it).
    records::clear_staged(input.paths)?;
    let restarted = host
        .restart(&input.install, input.paths, input.backend_pid)
        .map_err(|e| anyhow::anyhow!("Installed {short}, but the restart failed: {e:#}"))?;
    Ok(match restarted {
        Restarted::ByZlo => format!("Updated to {short}; ZLO reopened."),
        Restarted::Service => format!("Updated to {short}; ZLO restarted."),
        Restarted::No => {
            format!("Updated to {short}. Restart `zlo serve` on this machine to run it.")
        }
        Restarted::ByWindow => {
            // Neutral: the line also shows on another computer's row. The
            // window there reopens on its new binary by itself (the app's
            // `relaunch.blood`).
            format!("Updated to {short}; ZLO restarted. Its window reopens on the new version.")
        }
        Restarted::OpenWindow => format!("Updated to {short}. Open ZLO to run it."),
    })
}

/// Replace the backend that outlived the install of `short`: nothing is
/// built or swapped in.
fn restart_into(
    input: &JobInput<'_>,
    host: &dyn UpdateHost,
    record: &mut RunRecord,
    log: &mut std::fs::File,
    step: &mut Step<'_>,
    short: &str,
) -> anyhow::Result<String> {
    step(
        record,
        &format!("Restarting into {short}, which is already installed"),
        log,
    )?;
    let restarted = host
        .restart(&input.install, input.paths, input.backend_pid)
        .map_err(|e| anyhow::anyhow!("{short} is installed, but the restart failed: {e:#}"))?;
    Ok(match restarted {
        Restarted::ByZlo | Restarted::Service | Restarted::ByWindow => {
            format!("Updated to {short}: it was already installed, and ZLO restarted to run it.")
        }
        Restarted::No => {
            format!("{short} is installed. Restart `zlo serve` on this machine to run it.")
        }
        Restarted::OpenWindow => format!("{short} is installed. Open ZLO to run it."),
    })
}

pub(crate) fn short(commit: &str) -> &str {
    commit.get(..9).unwrap_or(commit)
}

// ── the detached job ─────────────────────────────────────────────────────

/// The command line that starts a detached job. Every piece comes from the
/// running process (its own path, its Reborn home and profile) — nothing
/// from a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DetachedCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(String, OsString)>,
}

/// What a detached job is asked to do: its kind, for an install the
/// confirmed staged commit, and the reservation id.
#[derive(Debug, Clone, Copy)]
pub(crate) struct JobOrder<'a> {
    pub job: UpdateJob,
    pub expect: Option<&'a UpdateCommit>,
    pub run_id: Option<&'a str>,
    /// The backend that starts the job: the build it runs and its process.
    /// `None` from the CLI, which is no backend.
    pub backend: Option<ServingBackend<'a>>,
}

/// The backend serving while a job runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ServingBackend<'a> {
    pub commit: Option<&'a str>,
    pub pid: u32,
}

/// Names the build the backend that started the job runs. In the
/// environment, not on the command line: the job runs a copy of the
/// installed binary, and an older one ignores what it does not know.
pub(crate) const RUNNING_COMMIT_ENV: &str = "ZLO_UPDATE_RUNNING_COMMIT";
/// The pid of the backend that started the job.
pub(crate) const BACKEND_PID_ENV: &str = "ZLO_UPDATE_BACKEND_PID";

impl JobOrder<'_> {
    /// A whole update, as every updater understands it.
    pub(crate) const UPDATE: JobOrder<'static> = JobOrder {
        job: UpdateJob::Update,
        expect: None,
        run_id: None,
        backend: None,
    };
}

pub(crate) fn detached_command(
    order: JobOrder<'_>,
    updater: &Path,
    install_path: &Path,
    reborn_home: &Path,
    profile: Option<OsString>,
    under_systemd: bool,
) -> DetachedCommand {
    let mut env = vec![(
        REBORN_HOME_ENV.to_string(),
        reborn_home.as_os_str().to_owned(),
    )];
    if let Some(profile) = profile {
        env.push((REBORN_PROFILE_ENV.to_string(), profile));
    }
    if let Some(backend) = order.backend {
        env.push((BACKEND_PID_ENV.to_string(), backend.pid.to_string().into()));
        if let Some(commit) = backend.commit {
            env.push((RUNNING_COMMIT_ENV.to_string(), commit.into()));
        }
    }
    let mut job_args: Vec<OsString> = vec![
        "update".into(),
        "--run-job".into(),
        "--install-path".into(),
        install_path.as_os_str().to_owned(),
    ];
    // A full update keeps the command line older updaters understand.
    if let Some(kind) = job_flag(order.job) {
        job_args.extend(["--job".into(), kind.into()]);
    }
    if let Some(expect) = order.expect {
        job_args.extend(["--expect".into(), expect.as_str().into()]);
    }
    if let Some(id) = order.run_id {
        job_args.extend(["--run-id".into(), id.into()]);
    }
    if under_systemd {
        // A unit of its own, so restarting the backend's unit (whose
        // default KillMode stops its whole cgroup) does not stop the job.
        let mut args: Vec<OsString> = vec![
            "--user".into(),
            "--collect".into(),
            "--quiet".into(),
            format!("--unit=zlo-update-{}", chrono::Utc::now().timestamp()).into(),
        ];
        for (key, value) in &env {
            let mut pair = OsString::from(format!("--setenv={key}="));
            pair.push(value);
            args.push(pair);
        }
        args.push(updater.as_os_str().to_owned());
        args.extend(job_args);
        return DetachedCommand {
            program: PathBuf::from("systemd-run"),
            args,
            env: Vec::new(),
        };
    }
    DetachedCommand {
        program: updater.to_path_buf(),
        args: job_args,
        env,
    }
}

/// `--job`'s value for `job`, `None` for a full update (the default).
/// Which backend a detached job works for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Serving {
    /// The commit of the build that backend runs.
    pub commit: Option<String>,
    pub pid: Option<u32>,
}

/// Work out which backend serves, for a job whose own build is `installed`
/// (the installed binary). `said`: what the backend that started the job
/// put in its environment ([`RUNNING_COMMIT_ENV`], [`BACKEND_PID_ENV`]).
/// A backend from before it said so is, when the job's own code knows to
/// ask, older than the installed binary: its last check names the build it
/// runs (`checked`), and it is the job's parent (`parent`, when that is a
/// backend). With nothing to go by, the installed binary is what runs.
pub(crate) fn serving_backend(
    said: (Option<String>, Option<String>),
    checked: Option<String>,
    parent: Option<u32>,
    installed: Option<&str>,
) -> Serving {
    let (said_commit, said_pid) = said;
    let full = |commit: String| super::git::is_full_hash(&commit).then_some(commit);
    if let Some(pid) = said_pid.and_then(|pid| pid.parse::<u32>().ok()) {
        return Serving {
            commit: said_commit.and_then(full),
            pid: Some(pid),
        };
    }
    Serving {
        commit: checked
            .and_then(full)
            .or_else(|| installed.map(str::to_string)),
        pid: parent,
    }
}

/// The job's parent process, when it is a backend (the one that started
/// it). Under `systemd-run` the parent is systemd: none.
#[cfg(unix)]
pub(crate) fn parent_backend() -> Option<u32> {
    let parent = std::os::unix::process::parent_id();
    process_name(parent)
        .is_some_and(|name| names_backend(&name))
        .then_some(parent)
}

#[cfg(not(unix))]
pub(crate) fn parent_backend() -> Option<u32> {
    None
}

pub(crate) fn job_flag(job: UpdateJob) -> Option<&'static str> {
    match job {
        UpdateJob::Update => None,
        UpdateJob::Download => Some("download"),
        UpdateJob::Install => Some("install"),
    }
}

/// Start the job detached, from a copy of `exe` under the update directory
/// so replacing the installed app never touches the running updater binary.
pub(crate) fn spawn_detached(
    order: JobOrder<'_>,
    paths: &UpdatePaths,
    exe: &Path,
    reborn_home: &Path,
) -> anyhow::Result<()> {
    paths.ensure_dir()?;
    let updater = paths.dir().join("zlo-updater");
    copy_executable(exe, &updater)?;
    let under_systemd = cfg!(target_os = "linux") && std::env::var_os("INVOCATION_ID").is_some();
    let spec = detached_command(
        order,
        &updater,
        exe,
        reborn_home,
        ironclaw_config::profile_env_value(),
        under_systemd,
    );
    let log = records::append_log(paths)?;
    let log_err = log.try_clone().context("clone the update log handle")?;
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .envs(spec.env.iter().map(|(k, v)| (k, v)))
        .current_dir(paths.dir())
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_err);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    command
        .spawn()
        .with_context(|| format!("start the update job ({})", spec.program.display()))?;
    Ok(())
}

/// Copy an executable next to `dest` and rename it into place, mode 0755.
pub(crate) fn copy_executable(src: &Path, dest: &Path) -> anyhow::Result<()> {
    let tmp = copy_beside(src, dest)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("set permissions on {}", tmp.path().display()))?;
    }
    rename_into(tmp, dest)
}

/// Copy a file next to `dest`, in a folder made if need be, and rename it
/// into place with the permissions it has.
fn replace_file(src: &Path, dest: &Path) -> anyhow::Result<()> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    rename_into(copy_beside(src, dest)?, dest)
}

fn copy_beside(src: &Path, dest: &Path) -> anyhow::Result<tempfile::NamedTempFile> {
    let dir = dest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("{} has no parent directory", dest.display()))?;
    let tmp = tempfile::NamedTempFile::new_in(dir)
        .with_context(|| format!("create temp file in {}", dir.display()))?;
    std::fs::copy(src, tmp.path())
        .with_context(|| format!("copy {} to {}", src.display(), tmp.path().display()))?;
    Ok(tmp)
}

fn rename_into(tmp: tempfile::NamedTempFile, dest: &Path) -> anyhow::Result<()> {
    tmp.persist(dest)
        .map_err(|e| e.error)
        .with_context(|| format!("replace {}", dest.display()))?;
    Ok(())
}

// ── the production host ──────────────────────────────────────────────────

/// What `bundle.sh` needs to rebuild `app` in place: its destination (a
/// moved ZLO.app is rebuilt where it is, not into `~/Applications`) and,
/// when the installed app is signed ad-hoc (`install.sh` on a Mac with no
/// Apple Development identity), permission to sign the new one that way.
pub(crate) fn bundle_env(app: &Path, adhoc: bool) -> Vec<(&'static str, OsString)> {
    let mut env = vec![("ZLO_INSTALL_DEST", app.as_os_str().to_owned())];
    if adhoc {
        env.push(("ZLO_ALLOW_ADHOC", "1".into()));
    }
    env
}

/// Whether `codesign -dv` says `app` is signed ad-hoc. Unreadable reads as
/// no: `bundle.sh` then asks for an identity, as it always did.
fn signed_adhoc(app: &Path) -> bool {
    match Command::new("/usr/bin/codesign")
        .arg("-dv")
        .arg(app)
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) => is_adhoc_signature(&String::from_utf8_lossy(&out.stderr)),
        Err(error) => {
            tracing::debug!(%error, "update: could not read the app's signature");
            false
        }
    }
}

/// `codesign -dv` output (on stderr) for an ad-hoc signature carries
/// `Signature=adhoc` and the `adhoc` code-directory flag.
pub(crate) fn is_adhoc_signature(codesign_dv: &str) -> bool {
    codesign_dv.lines().any(|line| {
        let line = line.trim();
        line == "Signature=adhoc" || (line.starts_with("CodeDirectory") && line.contains("(adhoc"))
    })
}

/// A plain binary is replaced at the path it was started from. When that
/// path is itself a symlink, replacing it would turn the link into a copy
/// and leave the binary it pointed at stale, so refuse and name the binary.
pub(crate) fn refuse_symlinked_binary(target: &Path) -> anyhow::Result<()> {
    let is_link = std::fs::symlink_metadata(target)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false); // silent-ok: a missing target is created by the copy; nothing to refuse
    if is_link {
        let real = std::fs::canonicalize(target)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "its target".into()); // silent-ok: only names the target in the message
        anyhow::bail!(
            "{} is a symlink to {real}; update will not replace a link with a copy. \
             Run `{real} update` to update that binary.",
            target.display()
        );
    }
    Ok(())
}

/// `cargo build` for the backend: the lockfile as committed, never one
/// cargo re-resolves on this machine.
const BACKEND_BUILD_ARGS: [&str; 7] = [
    "build",
    "--release",
    "--locked",
    "-p",
    "ironclaw",
    "--bin",
    "zlo",
];

/// Replace a Linux desktop install from `staging`. Both programs are
/// checked (present, no symlink in their place) before anything is touched;
/// then every file is swapped in by rename: what the window needs beside it
/// first, then the backend, the window last. So a window that reopens finds
/// everything of its version, and one still running keeps its open files.
/// `install-linux.sh` does the same.
pub(crate) fn install_linux_app(dir: &Path, staging: &Path) -> anyhow::Result<()> {
    let built_window = staging.join(STAGED_WINDOW);
    for (file, built) in [
        (LINUX_BACKEND, staging.join(LINUX_BACKEND)),
        (LINUX_WINDOW, built_window.join(LINUX_WINDOW)),
    ] {
        refuse_symlinked_binary(&dir.join(file))?;
        if !built.is_file() {
            anyhow::bail!("the downloaded {file} is missing ({})", built.display());
        }
    }
    let files = files_under(&built_window)?;
    for file in files.iter().filter(|file| *file != Path::new(LINUX_WINDOW)) {
        replace_file(&built_window.join(file), &dir.join(file))?;
    }
    copy_executable(&staging.join(LINUX_BACKEND), &dir.join(LINUX_BACKEND))?;
    copy_executable(&built_window.join(LINUX_WINDOW), &dir.join(LINUX_WINDOW))?;
    // The new version is in place; what only the old one had is litter.
    let assets = dir.join(LINUX_WINDOW_ASSETS);
    if !assets.is_dir() {
        return Ok(());
    }
    for file in files_under(&assets)? {
        let gone = Path::new(LINUX_WINDOW_ASSETS).join(&file);
        if !files.contains(&gone)
            && let Err(error) = std::fs::remove_file(dir.join(&gone))
        {
            tracing::debug!(%error, file = %gone.display(), "update: could not remove an old file");
        }
    }
    Ok(())
}

/// Every file under `root`, relative to it. Links are not followed.
fn files_under(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        let at = root.join(&folder);
        let entries = std::fs::read_dir(&at).with_context(|| format!("read {}", at.display()))?;
        for entry in entries {
            let entry = entry.with_context(|| format!("read {}", at.display()))?;
            let kind = entry
                .file_type()
                .with_context(|| format!("look at {}", entry.path().display()))?;
            let name = folder.join(entry.file_name());
            if kind.is_dir() {
                folders.push(name);
            } else {
                files.push(name);
            }
        }
    }
    Ok(files)
}

/// `<dir>/zlo-backend` as the kernel names a running one (`/proc/<pid>/exe`
/// is the resolved path).
fn canonical_backend(dir: &Path) -> PathBuf {
    std::fs::canonicalize(dir)
        .unwrap_or_else(|_| dir.to_path_buf()) // silent-ok: an unresolvable folder is compared as written
        .join(LINUX_BACKEND)
}

/// The pid the desktop window wrote for the backend it runs, when that
/// process still runs `backend` (the file it was started from, which the
/// install has just replaced: the kernel then names it `… (deleted)`).
/// Any other process behind a stale pid file is left alone.
pub(crate) fn window_backend_pid(
    pid_file: &Path,
    backend: &Path,
    exe_of: impl Fn(u32) -> Option<PathBuf>,
) -> Option<u32> {
    let text = std::fs::read_to_string(pid_file).ok()?; // silent-ok: no pid file means no window runs a backend here
    let pid = text.trim().parse::<u32>().ok().filter(|pid| *pid > 1)?;
    let exe = exe_of(pid)?;
    let runs_backend = exe == backend
        || exe
            .to_str()
            .and_then(|exe| exe.strip_suffix(" (deleted)"))
            .is_some_and(|exe| Path::new(exe) == backend);
    runs_backend.then_some(pid)
}

/// What process `pid` runs, from `/proc` (Linux only; elsewhere unknown,
/// so no process is ever stopped on a guess).
fn process_exe(pid: u32) -> Option<PathBuf> {
    if cfg!(target_os = "linux") {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok() // silent-ok: a gone or foreign process is not the window's backend
    } else {
        None
    }
}

/// How long a backend gets to exit by itself after an install (its window
/// was asked to quit, which stops it) before it is stopped from here.
const BACKEND_EXIT_GRACE: Duration = Duration::from_secs(15);
/// How long it gets after SIGTERM before SIGKILL.
const BACKEND_TERM_GRACE: Duration = Duration::from_secs(10);

/// Whether a process named `comm` (`ps -o comm=`: a path on macOS, a name
/// cut to 15 bytes on Linux) is a ZLO backend (`zlo-backend`, or a plain
/// `zlo`), not the detached updater (`zlo-updater`) or whatever else took
/// the pid over.
pub(crate) fn names_backend(comm: &str) -> bool {
    let name = comm.trim().rsplit('/').next().unwrap_or_default();
    matches!(name, "zlo-backend" | "zlo" | "ironclaw")
}

/// What `ps` calls process `pid`; `None` once it is gone.
fn process_name(pid: u32) -> Option<String> {
    let out = Command::new("ps")
        .args(["-o", "comm=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .output()
        .ok()?; // silent-ok: without `ps` nothing is known about the pid, and nothing is stopped
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !name.is_empty()).then_some(name)
}

/// Make sure backend `pid` is gone: wait `grace` for it to exit by itself,
/// then SIGTERM, then SIGKILL. Only ever a process that still is a backend
/// (the pid may have been reused). True when it had to be stopped here.
fn retire_backend(pid: u32, grace: Duration) -> bool {
    retire_backend_with(pid, grace, BACKEND_TERM_GRACE, &|pid| {
        process_name(pid).is_some_and(|name| names_backend(&name))
    })
}

pub(crate) fn retire_backend_with(
    pid: u32,
    grace: Duration,
    term_grace: Duration,
    is_backend: &dyn Fn(u32) -> bool,
) -> bool {
    let gone_within = |limit: Duration| {
        let deadline = std::time::Instant::now() + limit;
        loop {
            if !is_backend(pid) {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    if pid <= 1 || pid == std::process::id() || gone_within(grace) {
        return false;
    }
    if let Err(error) = terminate(pid) {
        tracing::debug!(%error, pid, "update: could not stop the old backend");
    }
    if !gone_within(term_grace) {
        force_kill(pid);
    }
    true
}

#[cfg(unix)]
fn force_kill(pid: u32) {
    if let Ok(raw) = libc::pid_t::try_from(pid) {
        // SAFETY: `kill` takes plain integers.
        unsafe {
            libc::kill(raw, libc::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn force_kill(_pid: u32) {}

#[cfg(unix)]
fn terminate(pid: u32) -> anyhow::Result<()> {
    let raw = libc::pid_t::try_from(pid).context("backend pid out of range")?;
    // SAFETY: `kill` takes plain integers.
    if unsafe { libc::kill(raw, libc::SIGTERM) } != 0 {
        let error = std::io::Error::last_os_error();
        // Exited on its own meanwhile: the window restarts it all the same.
        if error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error).with_context(|| format!("stop the backend (pid {pid})"));
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn terminate(pid: u32) -> anyhow::Result<()> {
    anyhow::bail!("cannot stop the backend (pid {pid}) on this platform")
}

/// Runs the real build, install and restart.
pub(crate) struct SystemUpdateHost;

impl SystemUpdateHost {
    /// A child that writes to the log, with a `PATH` that finds `cargo`
    /// and Node even when the backend was started by a GUI app, and no
    /// inherited `CARGO_*` build variables steering the build elsewhere.
    fn command(program: &str, repo: &Path, log: &std::fs::File) -> anyhow::Result<Command> {
        let mut command = Command::new(program);
        command
            .current_dir(repo)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .env("PATH", build_path());
        for (key, _) in std::env::vars_os() {
            let Some(key) = key.to_str() else { continue };
            let keep = matches!(key, "CARGO_HOME");
            // `ZLO_LIGHT` would build the Light app; `ZLO_BACKEND` would
            // copy some other backend in.
            if (key.starts_with("CARGO_") && !keep) || matches!(key, "ZLO_BACKEND" | "ZLO_LIGHT") {
                command.env_remove(key);
            }
        }
        Ok(command)
    }
}

fn build_path() -> OsString {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".cargo/bin"));
    }
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs.extend(["/usr/bin", "/bin", "/usr/sbin", "/sbin"].map(PathBuf::from));
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    std::env::join_paths(dirs).unwrap_or_default() // silent-ok: a PATH entry with ':' is dropped to the default lookup.
}

fn run_checked(mut command: Command, what: &str) -> anyhow::Result<()> {
    let status = command
        .status()
        .with_context(|| format!("could not run {what}"))?;
    if !status.success() {
        anyhow::bail!("{what} exited with {status}");
    }
    Ok(())
}

impl UpdateHost for SystemUpdateHost {
    fn build_staged(
        &self,
        kind: &InstallKind,
        repo: &Path,
        staging: &Path,
        log: &std::fs::File,
    ) -> anyhow::Result<()> {
        match kind {
            InstallKind::Zlo { app } => {
                let bundle_script = repo.join(BUNDLE_SCRIPT);
                if !bundle_script.is_file() {
                    anyhow::bail!("{} is missing from the source", bundle_script.display());
                }
                // An earlier build's app must never pass for this one.
                let built = repo.join(BUILT_APP);
                if built.exists() {
                    std::fs::remove_dir_all(&built)
                        .with_context(|| format!("remove {}", built.display()))?;
                }
                let mut command = Self::command("/bin/sh", repo, log)?;
                command.arg(bundle_script).arg("--no-install");
                command.envs(bundle_env(app, signed_adhoc(app)));
                run_checked(command, "bundle.sh")?;
                if !built.join("Contents/MacOS/zlo").is_file() {
                    anyhow::bail!("bundle.sh left no app at {}", built.display());
                }
                // A copy of its own: a later build in the checkout must not
                // change what waits to be installed. `ditto` keeps the
                // signature intact.
                let mut copy = Self::command("/usr/bin/ditto", repo, log)?;
                copy.arg(&built).arg(staging.join("ZLO.app"));
                run_checked(copy, "ditto")
            }
            InstallKind::Binary { target } => {
                refuse_symlinked_binary(target)?;
                let mut command = Self::command("cargo", repo, log)?;
                command.args(BACKEND_BUILD_ARGS);
                run_checked(command, "cargo build")?;
                copy_executable(&repo.join(BUILT_BINARY), &staging.join("zlo"))
            }
            InstallKind::LinuxApp { dir } => {
                for file in [LINUX_BACKEND, LINUX_WINDOW] {
                    refuse_symlinked_binary(&dir.join(file))?;
                }
                let window_script = repo.join(LINUX_WINDOW_SCRIPT);
                if !window_script.is_file() {
                    anyhow::bail!("{} is missing from the source", window_script.display());
                }
                // Two compilers with folders of their own, so build both in
                // parallel and wait on both before checking status.
                let mut backend = Self::command("cargo", repo, log)?;
                backend
                    .args(BACKEND_BUILD_ARGS)
                    // The window is the desktop app; the web SPA is not needed.
                    .env("SKIP_FRONTEND_BUILD", "1");
                let mut window = Self::command("/bin/sh", repo, log)?;
                window
                    .arg(window_script)
                    .arg("--stage")
                    .arg(staging.join(STAGED_WINDOW));
                let mut backend_child = backend
                    .spawn()
                    .context("could not run cargo build (backend)")?;
                let mut window_child = match window.spawn() {
                    Ok(child) => child,
                    Err(error) => {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "best-effort cleanup of sibling build after spawn failure"
                        )]
                        let _ = backend_child.kill();
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "reap sibling build after spawn failure"
                        )]
                        let _ = backend_child.wait();
                        return Err(error).context("could not run install-linux.sh");
                    }
                };
                let backend_status = backend_child
                    .wait()
                    .context("wait for cargo build (backend)")?;
                let window_status = window_child.wait().context("wait for install-linux.sh")?;
                if !backend_status.success() {
                    anyhow::bail!("cargo build (backend) exited with {backend_status}");
                }
                if !window_status.success() {
                    anyhow::bail!("install-linux.sh exited with {window_status}");
                }
                copy_executable(&repo.join(BUILT_BINARY), &staging.join(LINUX_BACKEND))
            }
        }
    }

    fn install_staged(
        &self,
        kind: &InstallKind,
        staging: &Path,
        log: &std::fs::File,
    ) -> anyhow::Result<()> {
        match kind {
            InstallKind::Zlo { app, .. } => {
                let built = staging.join("ZLO.app");
                if !built.is_dir() {
                    anyhow::bail!("the downloaded app is missing ({})", built.display());
                }
                // This updater's own scripts, run from the staging folder:
                // nothing here reads the checkout.
                if install_scripts().is_empty() {
                    anyhow::bail!("ZLO.app installs only on macOS");
                }
                for (name, text) in install_scripts() {
                    std::fs::write(staging.join(name), text)
                        .with_context(|| format!("write {name} to {}", staging.display()))?;
                }
                let script = staging.join("install_app.sh");
                let mut command = Self::command("/bin/sh", staging, log)?;
                command
                    .arg(script)
                    .arg(&built)
                    .arg(app)
                    .env(UPDATER_PID_ENV, std::process::id().to_string());
                run_checked(command, "install_app.sh")
            }
            InstallKind::Binary { target } => {
                refuse_symlinked_binary(target)?;
                let built = staging.join("zlo");
                if !built.is_file() {
                    anyhow::bail!("the downloaded binary is missing ({})", built.display());
                }
                copy_executable(&built, target)
            }
            InstallKind::LinuxApp { dir } => install_linux_app(dir, staging),
        }
    }

    fn restart(
        &self,
        kind: &InstallKind,
        paths: &UpdatePaths,
        backend_pid: Option<u32>,
    ) -> anyhow::Result<Restarted> {
        match kind {
            InstallKind::Zlo { app } => {
                // Quitting ZLO stops its backend, and the ZLO that reopens
                // starts the new one. A backend still there after that (it
                // outlived its window, or nothing was reinstalled at all)
                // is stopped here, and ZLO opened so one runs again.
                if let Some(pid) = backend_pid
                    && retire_backend(pid, BACKEND_EXIT_GRACE)
                {
                    let mut open = Command::new("/usr/bin/open");
                    open.arg("-g").arg(app).stdin(Stdio::null());
                    run_checked(open, "open ZLO")?;
                }
                Ok(Restarted::ByZlo)
            }
            InstallKind::Binary { .. } => {
                if crate::commands::service::restart_if_installed()? {
                    Ok(Restarted::Service)
                } else {
                    Ok(Restarted::No)
                }
            }
            InstallKind::LinuxApp { dir } => {
                let backend = canonical_backend(dir);
                let window =
                    window_backend_pid(&paths.desktop_backend_pid_file(), &backend, process_exe);
                restart_linux_app(
                    window,
                    backend_pid,
                    &mut terminate,
                    &mut |pid| retire_backend(pid, Duration::ZERO),
                    &mut crate::commands::service::restart_if_installed,
                )
            }
        }
    }

    fn reopen_stale_windows(&self, kind: &InstallKind) {
        let InstallKind::LinuxApp { dir } = kind else {
            return;
        };
        let window = std::fs::canonicalize(dir)
            .unwrap_or_else(|_| dir.to_path_buf()) // silent-ok: an unresolvable folder is compared as written
            .join(LINUX_WINDOW);
        let reopened = reopen_stale_windows_with(
            STALE_WINDOW_GRACE,
            STALE_WINDOW_POLL,
            &mut || replaced_windows(&window),
            &mut std::thread::sleep,
            &mut |pid| reopen_window(pid, &window),
        );
        if !reopened.is_empty() {
            tracing::debug!(
                ?reopened,
                "update: reopened windows still on the replaced binary"
            );
        }
    }
}

/// The Linux desktop install's restart. `window`: the backend the window
/// supervises, when its pid file names a live one; `serving`: the backend
/// that started this job.
///
/// - When the window supervises a backend, stop it so the window restarts
///   on the new binary, and retire any different `serving` backend that
///   would otherwise keep serving the old build.
/// - Otherwise, let the user service restart if one is installed (without
///   pre-killing its MainPID, which would double-restart).
/// - When neither a window nor a service will replace the backend, leave
///   `serving` alive so a remote updater can still read the outcome and the
///   box does not go dark until someone opens ZLO locally.
pub(crate) fn restart_linux_app(
    window: Option<u32>,
    serving: Option<u32>,
    terminate_window: &mut dyn FnMut(u32) -> anyhow::Result<()>,
    retire: &mut dyn FnMut(u32) -> bool,
    restart_service: &mut dyn FnMut() -> anyhow::Result<bool>,
) -> anyhow::Result<Restarted> {
    if let Some(pid) = window {
        // The window supervises it and starts the (new) binary again once
        // it exits.
        terminate_window(pid)?;
        if let Some(other) = serving.filter(|other| *other != pid) {
            retire(other);
        }
        return Ok(Restarted::ByWindow);
    }
    if restart_service()? {
        Ok(Restarted::Service)
    } else {
        Ok(Restarted::OpenWindow)
    }
}

#[path = "job_stale_windows.rs"]
mod stale_windows;
use stale_windows::{
    STALE_WINDOW_GRACE, STALE_WINDOW_POLL, reopen_stale_windows_with, reopen_window,
    replaced_windows,
};

#[cfg(test)]
#[path = "job_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "job_linux_tests.rs"]
mod linux_tests;
