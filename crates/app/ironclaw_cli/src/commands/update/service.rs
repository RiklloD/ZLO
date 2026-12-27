//! The backend's [`SelfUpdateService`]: status from the records on disk,
//! a check that fetches and records, a start (whole update, download or
//! install) that spawns the detached job,
//! and turning self-update on from the checkout this binary was built from.
//! Wired into `zlo serve` by `serve.rs`, which also runs [`auto_check`].
//!
//! `[update]` is read from `config.toml` on every call, so `zlo update
//! enable` (or the enable route) takes effect at once, without a restart —
//! the detached job reads the same file when it starts.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use ironclaw_config::{RebornConfigFile, UpdateSettings};
use ironclaw_product_contracts::self_update::{
    BuildInfo, UpdateCommit, UpdateJob, UpdateMethod, UpdateStatus,
};
use ironclaw_webui::{SelfUpdateError, SelfUpdateService};

use super::git::{Checkout, GitRefusal};
use super::job::{self, InstallKind};
use super::records::{self, CheckRecord, UpdatePaths};
use ironclaw_product_contracts::self_update::ReleaseState;

/// A backend that just started checks its source this soon.
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(20);
/// And then this often (one `git fetch` of one branch).
const CHECK_EVERY: Duration = Duration::from_secs(600);

/// Starts the detached job. The production spawner copies the running
/// binary and launches it (`job::spawn_detached`); tests record instead.
pub(crate) trait JobSpawner: Send + Sync {
    fn spawn(
        &self,
        job: UpdateJob,
        expect: Option<&UpdateCommit>,
        run_id: Option<&str>,
        paths: &UpdatePaths,
    ) -> anyhow::Result<()>;
}

/// Launches `<running binary> update --run-job --install-path <running binary>`.
struct DetachedSpawner {
    exe: PathBuf,
    reborn_home: PathBuf,
    /// The commit this backend runs: the job is told, because the binary
    /// it runs (a copy of the installed one) may be a newer build.
    commit: Option<String>,
}

impl JobSpawner for DetachedSpawner {
    fn spawn(
        &self,
        job: UpdateJob,
        expect: Option<&UpdateCommit>,
        run_id: Option<&str>,
        paths: &UpdatePaths,
    ) -> anyhow::Result<()> {
        job::spawn_detached(
            job::JobOrder {
                job,
                expect,
                run_id,
                backend: Some(job::ServingBackend {
                    commit: self.commit.as_deref(),
                    pid: std::process::id(),
                }),
            },
            paths,
            &self.exe,
            &self.reborn_home,
        )
    }
}

/// Where `[update]` comes from.
enum Settings {
    /// Read from this `config.toml` on every call.
    File(PathBuf),
    /// Given once (the CLI's own run, tests).
    Fixed(Option<UpdateSettings>),
}

pub(crate) struct SourceSelfUpdate {
    paths: UpdatePaths,
    settings: Settings,
    build: BuildInfo,
    /// What this installation is (macOS app, Linux desktop, or plain binary).
    install: InstallKind,
    /// The checkout this binary was built from, when it knows one.
    build_checkout: Option<PathBuf>,
    spawner: Option<Arc<dyn JobSpawner>>,
    /// Serializes mode changes and job reservations without blocking a
    /// button behind network I/O. The file lock serializes jobs across
    /// processes.
    starting: tokio::sync::Mutex<()>,
}

impl SourceSelfUpdate {
    /// For the CLI: reads and checks, never spawns.
    pub(crate) fn new(
        reborn_home: &Path,
        settings: Option<UpdateSettings>,
        build: BuildInfo,
        install: InstallKind,
    ) -> Self {
        Self {
            paths: UpdatePaths::new(reborn_home),
            settings: Settings::Fixed(settings),
            build,
            install,
            build_checkout: None,
            spawner: None,
            starting: tokio::sync::Mutex::new(()),
        }
    }

    /// For `serve`: `[update]` is followed live from `config_path`, the
    /// detached job runs this process's own binary, and self-update can be
    /// turned on from `build_checkout`.
    pub(crate) fn for_serve(
        reborn_home: &Path,
        config_path: PathBuf,
        build: BuildInfo,
        build_checkout: Option<PathBuf>,
    ) -> anyhow::Result<Self> {
        let exe = super::running_binary()?;
        Ok(Self {
            settings: Settings::File(config_path),
            build_checkout,
            spawner: Some(Arc::new(DetachedSpawner {
                exe: exe.clone(),
                reborn_home: reborn_home.to_path_buf(),
                commit: build.commit.clone(),
            })),
            ..Self::new(reborn_home, None, build, InstallKind::detect(&exe))
        })
    }

    /// `[update]` as it is now. An unreadable `config.toml` reads as "not
    /// set up" (and is logged): nothing updates from a file that does not
    /// parse.
    fn settings(&self) -> Option<UpdateSettings> {
        match &self.settings {
            Settings::Fixed(settings) => settings.clone(),
            Settings::File(path) => match RebornConfigFile::load(path) {
                Ok(file) => super::update_settings(file.as_ref()),
                Err(error) => {
                    tracing::debug!(target: "ironclaw::reborn::cli::update", %error, "config.toml unreadable; self-update reads as off");
                    None
                }
            },
        }
    }

    /// Whether `[update]` is set up (the descriptor's `self_update`).
    pub(crate) fn configured(&self) -> bool {
        self.settings().is_some()
    }

    /// The config file and checkout the enable route would use.
    fn enable_target(&self) -> Option<(&Path, &Path)> {
        let Settings::File(config_path) = &self.settings else {
            return None;
        };
        Some((config_path, self.build_checkout.as_deref()?))
    }

    /// Whether the enable route would work right now: the same vetting
    /// enable itself does (a few local git reads, no network).
    fn can_enable(&self) -> bool {
        if let Some((repo, branch)) = self.recorded_checkout() {
            return Checkout::open(&repo)
                .and_then(|c| c.tracking(branch.as_deref()))
                .is_ok();
        }
        self.enable_target().is_some_and(|(_, checkout)| {
            Checkout::open_build_checkout(checkout, self.build.commit.as_deref()).is_ok()
        })
    }

    /// The checkout a turned-off `[update]` still names: the one this
    /// machine followed before, which enable turns back on.
    fn recorded_checkout(&self) -> Option<(PathBuf, Option<String>)> {
        match &self.settings {
            Settings::File(config_path) => super::recorded_checkout(config_path),
            Settings::Fixed(_) => None,
        }
    }

    /// Turn self-update off, keeping the checkout on record. A job that is
    /// already running finishes: it read its settings when it started.
    fn disable_blocking(&self) -> Result<UpdateStatus, SelfUpdateError> {
        if self.configured() {
            let Settings::File(config_path) = &self.settings else {
                return Err(SelfUpdateError::Unavailable);
            };
            super::disable_source(config_path).map_err(unavailable)?;
        }
        self.status_blocking().map_err(unavailable)
    }

    pub(crate) fn status_blocking(&self) -> anyhow::Result<UpdateStatus> {
        let active = self.settings();
        let configured = active.is_some();
        let method = match active {
            Some(UpdateSettings::Source(_)) => UpdateMethod::Source,
            Some(UpdateSettings::Release(_)) => UpdateMethod::Release,
            None => UpdateMethod::None,
        };
        let locked = records::is_locked(&self.paths)?;
        let origin = active.as_ref().map(records::origin);
        let check = records::read_check(&self.paths)?
            .filter(|c| configured && c.origin == origin && c.checked_commit == self.build.commit);
        let release_state = (method == UpdateMethod::Release).then(|| {
            check
                .as_ref()
                .and_then(|c| c.release_state)
                .unwrap_or(ReleaseState::Unchecked)
        });
        let check_error = check.as_ref().and_then(|c| c.check_error.clone());
        let local_changes = check
            .as_ref()
            .map_or(0, |check| check.local_changes(self.build.commit.as_deref()));
        let available = check.and_then(|check| check.available(self.build.commit.as_deref()));
        Ok(UpdateStatus {
            release_state,
            check_error,
            method,
            current: self.build.clone(),
            available,
            last_run: records::last_run(&self.paths, locked, Utc::now())?,
            can_enable: !configured && self.can_enable(),
            local_changes,
            // Only a build downloaded over the one running now: not what
            // already runs, and not one older than something installed since.
            staged: records::read_staged(&self.paths)?
                .filter(|s| configured && s.origin == origin)
                .and_then(|staged| staged.offer(self.build.commit.as_deref())),
        })
    }

    /// Fetch and record. Returns the status and how many new commits
    /// change nothing this installation is built from.
    pub(crate) fn check_blocking(
        &self,
        settings: &UpdateSettings,
    ) -> anyhow::Result<(UpdateStatus, u32)> {
        self.check_within(settings, None)
    }

    /// [`Self::check_blocking`], with the fetch cut off after `fetch_timeout`.
    fn check_within(
        &self,
        settings: &UpdateSettings,
        fetch_timeout: Option<std::time::Duration>,
    ) -> anyhow::Result<(UpdateStatus, u32)> {
        match settings {
            UpdateSettings::Source(source) => {
                let outcome = Checkout::open(&source.repo).and_then(|c| {
                    let c = match fetch_timeout {
                        Some(timeout) => c.fetching_within(timeout),
                        None => c,
                    };
                    c.check(
                        source.branch.as_deref(),
                        self.build.commit.as_deref(),
                        self.install.scope(),
                    )
                })?;
                records::write_check(
                    &self.paths,
                    &CheckRecord {
                        origin: Some(records::origin(settings)),
                        release_state: None,
                        check_error: None,
                        upstream: outcome.upstream,
                        behind: outcome.behind,
                        subjects: outcome.subjects,
                        checked_at: Utc::now(),
                        local_changes: outcome.local_changes,
                        checked_commit: self.build.commit.clone(),
                    },
                )?;
                Ok((self.status_blocking()?, outcome.not_for_this_install))
            }
            UpdateSettings::Release(rel) => {
                let plan = super::recovery::resolve(
                    &self.paths,
                    rel,
                    &self.install,
                    self.build.commit.as_deref(),
                    fetch_timeout,
                );
                let mut check = CheckRecord {
                    origin: Some(records::origin(settings)),
                    release_state: Some(ReleaseState::Failed),
                    check_error: None,
                    upstream: String::new(),
                    behind: 0,
                    subjects: vec![],
                    checked_at: Utc::now(),
                    local_changes: 0,
                    checked_commit: self.build.commit.clone(),
                };
                match plan {
                    Ok(plan) => {
                        check.release_state = Some(plan.state);
                        check.upstream = plan.upstream;
                        check.behind = plan.behind;
                        check.subjects = plan.subjects;
                        check.local_changes = plan.local_changes;
                    }
                    Err(error) => {
                        check.check_error = Some(error.to_string());
                        records::write_check(&self.paths, &check)?;
                        return Err(error);
                    }
                }
                records::write_check(&self.paths, &check)?;
                Ok((self.status_blocking()?, 0))
            }
        }
    }

    fn start_blocking(
        &self,
        job: UpdateJob,
        expect: Option<&UpdateCommit>,
    ) -> Result<UpdateStatus, SelfUpdateError> {
        if !self.configured() {
            return Err(SelfUpdateError::NotConfigured);
        }
        let spawner = self.spawner.as_ref().ok_or(SelfUpdateError::Unavailable)?;
        // A download is installed only over the build it was made for
        // (`StagedRecord::offer`); a build that does not know its commit
        // could never be matched, so it updates in one go.
        if job == UpdateJob::Download && self.build.commit.is_none() {
            return Err(SelfUpdateError::DownloadUnsupported);
        }
        if job == UpdateJob::Install {
            let staged = self.status_blocking().map_err(unavailable)?.staged;
            let Some(staged) = staged else {
                return Err(SelfUpdateError::NothingStaged);
            };
            // Answered at once when it is already another build; the job
            // checks again under the lock, right before the swap.
            if expect.is_some_and(|expect| expect.as_str() != staged.commit) {
                return Err(SelfUpdateError::StagedChanged);
            }
        }
        // The job is told which reservation is its own (the id written
        // under the lock).
        let run_id = match records::reserve(&self.paths, job).map_err(unavailable)? {
            records::Reservation::AlreadyRunning => return Err(SelfUpdateError::AlreadyRunning),
            records::Reservation::Reserved(id) => id,
        };
        if let Err(error) = spawner.spawn(job, expect, Some(&run_id), &self.paths) {
            tracing::error!(target: "ironclaw::reborn::cli::update", error = %format!("{error:#}"), "update job did not start");
            let message = "The update job could not be started. See the backend log.";
            records::reservation_failed(&self.paths, &run_id, message).map_err(unavailable)?;
        }
        self.status_blocking().map_err(unavailable)
    }

    /// Turn self-update on (or switch between `release` and `source`).
    /// Nothing here comes from an untrusted URL or path: `release` uses the
    /// built-in release repo/tag defaults; `source` uses the recorded or
    /// build checkout.
    fn enable_blocking(
        &self,
        method: Option<UpdateMethod>,
    ) -> Result<UpdateStatus, SelfUpdateError> {
        if method == Some(UpdateMethod::Release) {
            let Settings::File(config_path) = &self.settings else {
                return Err(SelfUpdateError::Unavailable);
            };
            super::enable_release(
                config_path,
                None,
                None,
                true,
                self.build_checkout.as_deref(),
                self.build.commit.as_deref(),
            )
            .map_err(unavailable)?;
            return self.status_blocking().map_err(unavailable);
        }
        if method.is_none() && self.configured() {
            return self.status_blocking().map_err(unavailable);
        }
        let refused = |error: anyhow::Error| match error.downcast::<GitRefusal>() {
            Ok(refusal) => {
                SelfUpdateError::NoCheckout(format!("{refusal} {}", super::NO_CHECKOUT_HINT))
            }
            Err(other) => unavailable(other),
        };
        // Turned off earlier (or switching back from release): use the
        // checkout it followed before.
        if let (Settings::File(config_path), Some((repo, branch))) =
            (&self.settings, self.recorded_checkout())
        {
            super::enable_source(config_path, &repo, branch).map_err(refused)?;
            return self.status_blocking().map_err(unavailable);
        }
        let Some((config_path, checkout)) = self.enable_target() else {
            return Err(SelfUpdateError::NoCheckout(super::NO_CHECKOUT_HINT.into()));
        };
        super::enable_from_build_checkout(config_path, checkout, self.build.commit.as_deref())
            .map_err(|error| match error.downcast::<GitRefusal>() {
                Ok(refusal) => {
                    SelfUpdateError::NoCheckout(format!("{refusal} {}", super::NO_CHECKOUT_HINT))
                }
                Err(other) => unavailable(other),
            })?;
        self.status_blocking().map_err(unavailable)
    }
}

fn unavailable(error: anyhow::Error) -> SelfUpdateError {
    tracing::error!(target: "ironclaw::reborn::cli::update", error = %format!("{error:#}"), "update records unavailable");
    SelfUpdateError::Unavailable
}

/// Run blocking file/git work off the async runtime.
async fn blocking<T: Send + 'static>(
    this: &Arc<SourceSelfUpdate>,
    work: impl FnOnce(&SourceSelfUpdate) -> Result<T, SelfUpdateError> + Send + 'static,
) -> Result<T, SelfUpdateError> {
    let this = Arc::clone(this);
    tokio::task::spawn_blocking(move || work(&this))
        .await
        .map_err(|join| unavailable(anyhow::anyhow!("update task failed: {join}")))?
}

/// One background check: skipped while self-update is off or a job runs.
/// On its own thread, so a slow fetch never holds up the backend's
/// shutdown. Failures (a dirty checkout, no network) are for the debug log:
/// the next explicit check or update reports them to the person.
async fn check_in_background(this: &Arc<SourceSelfUpdate>) {
    let (done, finished) = tokio::sync::oneshot::channel();
    let worker = Arc::clone(this);
    let spawned = std::thread::Builder::new()
        .name("zlo-update-check".into())
        .spawn(move || {
            let outcome = (|| -> anyhow::Result<()> {
                let Some(settings) = worker.settings() else {
                    return Ok(());
                };
                if records::is_locked(&worker.paths)? {
                    return Ok(());
                }
                // Bound each background fetch separately.
                let (status, _) =
                    worker.check_within(&settings, Some(super::git::BACKGROUND_FETCH_TIMEOUT))?;
                // Auto-download in the background when enabled (default on for
                // prebuilt releases): by the time the user clicks Update, the
                // new version is already staged and ready for a quick restart.
                // Never queue a build behind a slow check, or follow a mode switch
                // that happened during the network requests.
                let Ok(_guard) = worker.starting.try_lock() else {return Ok(())};
                if settings.auto_download()
                    && worker.settings().as_ref() == Some(&settings)
                    && matches!(status.release_state, None | Some(ReleaseState::Ready))
                    && worker.spawner.is_some()
                    && worker.build.commit.is_some()
                    && let Some(available) = &status.available
                    && status.staged.as_ref().map(|s| s.commit.as_str())
                        != Some(available.commit.as_str())
                    && !records::is_locked(&worker.paths)?
                    && let Ok(target) = UpdateCommit::new(available.commit.clone())
                    && let Err(error) = worker.start_blocking(UpdateJob::Download,
                        status.release_state.map(|_| &target))
                {
                    tracing::debug!(target: "ironclaw::reborn::cli::update", ?error, "background auto-download did not start");
                }
                Ok(())
            })();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the backend is shutting down and no longer listens."
            )]
            let _ = done.send(outcome);
        });
    if let Err(error) = spawned {
        tracing::debug!(target: "ironclaw::reborn::cli::update", %error, "update check thread did not start");
        return;
    }
    match finished.await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::debug!(target: "ironclaw::reborn::cli::update", error = %format!("{error:#}"), "background update check failed");
        }
        Err(_closed) => {
            tracing::debug!(target: "ironclaw::reborn::cli::update", "background update check ended without an answer");
        }
    }
}

/// Keep what `GET /api/operator/update` answers fresh: check the source
/// soon after start, then every [`CHECK_EVERY`], for as long as the backend
/// runs. A client then only has to read the status.
pub(crate) async fn auto_check(this: Arc<SourceSelfUpdate>) {
    tokio::time::sleep(FIRST_CHECK_AFTER).await;
    loop {
        check_in_background(&this).await;
        tokio::time::sleep(CHECK_EVERY).await;
    }
}

/// The port over a shared instance (the handlers hold it as `Arc<dyn …>`).
pub(crate) struct SelfUpdateRoutes(pub Arc<SourceSelfUpdate>);

#[async_trait]
impl SelfUpdateService for SelfUpdateRoutes {
    async fn status(&self) -> Result<UpdateStatus, SelfUpdateError> {
        blocking(&self.0, |s| s.status_blocking().map_err(unavailable)).await
    }

    async fn check(&self) -> Result<UpdateStatus, SelfUpdateError> {
        blocking(&self.0, |s| {
            let settings = s.settings().ok_or(SelfUpdateError::NotConfigured)?;
            let is_release = matches!(settings, UpdateSettings::Release(_));
            s.check_blocking(&settings)
                .map(|(status, _)| status)
                .map_err(|error| match error.downcast::<GitRefusal>() {
                    Ok(refusal) => SelfUpdateError::CheckFailed(refusal.to_string()),
                    Err(other) if is_release => SelfUpdateError::CheckFailed(other.to_string()),
                    Err(other) => unavailable(other),
                })
        })
        .await
    }

    async fn start(&self) -> Result<UpdateStatus, SelfUpdateError> {
        let _guard = self.0.starting.lock().await;
        blocking(&self.0, |s| s.start_blocking(UpdateJob::Update, None)).await
    }

    async fn download(&self) -> Result<UpdateStatus, SelfUpdateError> {
        let _guard = self.0.starting.lock().await;
        blocking(&self.0, |s| s.start_blocking(UpdateJob::Download, None)).await
    }

    async fn install(&self, expect: Option<UpdateCommit>) -> Result<UpdateStatus, SelfUpdateError> {
        let _guard = self.0.starting.lock().await;
        blocking(&self.0, move |s| {
            s.start_blocking(UpdateJob::Install, expect.as_ref())
        })
        .await
    }

    async fn enable(&self, method: Option<UpdateMethod>) -> Result<UpdateStatus, SelfUpdateError> {
        let _guard = self.0.starting.lock().await;
        blocking(&self.0, move |s| s.enable_blocking(method)).await
    }

    async fn disable(&self) -> Result<UpdateStatus, SelfUpdateError> {
        let _guard = self.0.starting.lock().await;
        blocking(&self.0, SourceSelfUpdate::disable_blocking).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use ironclaw_product_contracts::self_update::UpdateRunState;

    use super::super::git::tests::{commit, push_upstream, repos, sh};
    use super::super::records::RunRecord;
    use super::*;

    use ironclaw_config::SourceUpdateSettings;

    fn app_install() -> InstallKind {
        InstallKind::Zlo {
            app: PathBuf::from("/Applications/ZLO.app"),
        }
    }

    fn src(repo: PathBuf, branch: Option<String>) -> Option<UpdateSettings> {
        Some(UpdateSettings::Source(SourceUpdateSettings {
            repo,
            branch,
            auto_download: false,
        }))
    }

    impl SourceSelfUpdate {
        fn with_spawner(
            reborn_home: &Path,
            settings: Option<UpdateSettings>,
            build: BuildInfo,
            spawner: Arc<dyn JobSpawner>,
        ) -> Self {
            Self {
                spawner: Some(spawner),
                ..Self::new(reborn_home, settings, build, app_install())
            }
        }
    }

    #[derive(Default)]
    struct RecordingSpawner {
        spawned: Mutex<u32>,
        jobs: Mutex<Vec<UpdateJob>>,
        fail: bool,
    }

    impl JobSpawner for RecordingSpawner {
        fn spawn(
            &self,
            job: UpdateJob,
            _expect: Option<&UpdateCommit>,
            _run_id: Option<&str>,
            _paths: &UpdatePaths,
        ) -> anyhow::Result<()> {
            *self.spawned.lock().expect("lock") += 1;
            self.jobs.lock().expect("lock").push(job);
            if self.fail {
                anyhow::bail!("exec failed");
            }
            Ok(())
        }
    }

    fn build(commit: Option<String>) -> BuildInfo {
        BuildInfo {
            version: "1.2.0".into(),
            commit,
        }
    }

    #[tokio::test]
    async fn status_check_and_start_through_the_port() {
        let r = repos();
        let head = sh(&r.checkout, &["rev-parse", "HEAD"]);
        let tip = push_upstream(&r, &["Second", "Third"]);
        let home = tempfile::tempdir().expect("home");
        let spawner = Arc::new(RecordingSpawner::default());
        let routes = SelfUpdateRoutes(Arc::new(SourceSelfUpdate::with_spawner(
            home.path(),
            src(r.checkout.clone(), None),
            build(Some(head)),
            spawner.clone(),
        )));

        let idle = routes.status().await.expect("status");
        assert_eq!(idle.method, UpdateMethod::Source);
        assert_eq!(idle.available, None, "no check yet");
        assert_eq!(idle.last_run.state, UpdateRunState::Idle);

        let checked = routes.check().await.expect("check");
        let available = checked.available.expect("behind");
        assert_eq!(
            (available.commit.as_str(), available.behind),
            (tip.as_str(), 2)
        );
        assert_eq!(available.subjects, vec!["Third", "Second"]);
        assert_eq!(
            routes
                .status()
                .await
                .expect("status")
                .available
                .map(|a| a.behind),
            Some(2),
            "the check is recorded"
        );

        let started = routes.start().await.expect("start");
        assert_eq!(started.last_run.state, UpdateRunState::Running);
        assert_eq!(*spawner.spawned.lock().expect("lock"), 1);
        assert_eq!(
            routes.start().await.expect_err("second start"),
            SelfUpdateError::AlreadyRunning,
            "a job that is still starting counts"
        );
        let _job = records::try_lock(&UpdatePaths::new(home.path()))
            .expect("lock")
            .expect("free");
        assert_eq!(
            routes.start().await.expect_err("locked"),
            SelfUpdateError::AlreadyRunning
        );
        assert_eq!(*spawner.spawned.lock().expect("lock"), 1);
    }

    #[tokio::test]
    async fn download_then_install_through_the_port() {
        let home = tempfile::tempdir().expect("home");
        let paths = UpdatePaths::new(home.path());
        let spawner = Arc::new(RecordingSpawner::default());
        let running = "a".repeat(40);
        let routes = SelfUpdateRoutes(Arc::new(SourceSelfUpdate::with_spawner(
            home.path(),
            src(home.path().to_path_buf(), None),
            build(Some(running.clone())),
            spawner.clone(),
        )));

        // Nothing downloaded: install is refused before anything starts.
        assert_eq!(routes.status().await.expect("status").staged, None);
        assert_eq!(
            routes.install(None).await.expect_err("nothing staged"),
            SelfUpdateError::NothingStaged
        );
        assert_eq!(*spawner.spawned.lock().expect("lock"), 0);

        let started = routes.download().await.expect("download");
        assert_eq!(started.last_run.state, UpdateRunState::Running);
        assert_eq!(started.last_run.job, UpdateJob::Download);
        // The download job finishes and leaves its build.
        let tip = "b".repeat(40);
        std::fs::create_dir_all(paths.staged_dir().join("ZLO.app")).expect("build");
        records::write_staged(
            &paths,
            &records::StagedRecord {
                origin: routes.0.settings().as_ref().map(records::origin),
                commit: tip.clone(),
                staged_at: Utc::now(),
                base: Some(running.clone()),
                installed: false,
            },
        )
        .expect("staged");
        records::write_run(
            &paths,
            &RunRecord::running("Building")
                .for_job(UpdateJob::Download)
                .finish(UpdateRunState::Succeeded, "Downloaded".into()),
        )
        .expect("done");
        let status = routes.status().await.expect("status");
        assert_eq!(status.staged.map(|s| s.commit), Some(tip.clone()));

        assert_eq!(
            routes
                .install(Some(UpdateCommit::new("c".repeat(40)).expect("commit")))
                .await
                .expect_err("another build"),
            SelfUpdateError::StagedChanged
        );
        let installing = routes
            .install(Some(UpdateCommit::new(tip.clone()).expect("commit")))
            .await
            .expect("install");
        assert_eq!(installing.last_run.job, UpdateJob::Install);
        assert_eq!(
            *spawner.jobs.lock().expect("lock"),
            vec![UpdateJob::Download, UpdateJob::Install]
        );

        // A staged build of what already runs is not offered, nor one
        // downloaded over a build that is no longer the one running.
        for (commit, base) in [(running.clone(), running.clone()), (tip, "c".repeat(40))] {
            records::write_staged(
                &paths,
                &records::StagedRecord {
                    origin: routes.0.settings().as_ref().map(records::origin),
                    commit,
                    staged_at: Utc::now(),
                    base: Some(base),
                    installed: false,
                },
            )
            .expect("staged");
            assert_eq!(routes.status().await.expect("status").staged, None);
        }
    }

    #[tokio::test]
    async fn a_build_without_its_commit_updates_in_one_go() {
        let home = tempfile::tempdir().expect("home");
        let spawner = Arc::new(RecordingSpawner::default());
        let routes = SelfUpdateRoutes(Arc::new(SourceSelfUpdate::with_spawner(
            home.path(),
            src(home.path().to_path_buf(), None),
            build(None),
            spawner.clone(),
        )));
        assert_eq!(
            routes.download().await.expect_err("no commit"),
            SelfUpdateError::DownloadUnsupported
        );
        assert_eq!(*spawner.spawned.lock().expect("lock"), 0);
        routes.start().await.expect("a whole update still starts");
    }

    #[tokio::test]
    async fn a_finished_job_reads_back_from_a_new_backend() {
        let home = tempfile::tempdir().expect("home");
        let paths = UpdatePaths::new(home.path());
        let done = RunRecord::running("Building").finish(
            UpdateRunState::Succeeded,
            "Updated to bbbbbbbbb; ZLO restarted.".into(),
        );
        records::write_run(&paths, &done).expect("job wrote");
        // A fresh instance, as after the restart.
        let routes = SelfUpdateRoutes(Arc::new(SourceSelfUpdate::new(
            home.path(),
            src(home.path().to_path_buf(), None),
            build(None),
            app_install(),
        )));
        let status = routes.status().await.expect("status");
        assert_eq!(status.last_run.state, UpdateRunState::Succeeded);
        assert_eq!(status.last_run.finished_at, done.finished_at);
        assert_eq!(status.last_run.message, done.message);
    }

    #[tokio::test]
    async fn method_none_refuses_check_and_start() {
        let home = tempfile::tempdir().expect("home");
        let spawner = Arc::new(RecordingSpawner::default());
        let routes = SelfUpdateRoutes(Arc::new(SourceSelfUpdate::with_spawner(
            home.path(),
            None,
            build(None),
            spawner.clone(),
        )));
        assert_eq!(
            routes.status().await.expect("status").method,
            UpdateMethod::None
        );
        assert_eq!(
            routes.check().await.expect_err("check"),
            SelfUpdateError::NotConfigured
        );
        assert_eq!(
            routes.start().await.expect_err("start"),
            SelfUpdateError::NotConfigured
        );
        assert_eq!(*spawner.spawned.lock().expect("lock"), 0);
    }

    /// A backend as `serve` builds it: `[update]` followed from a config
    /// file, built from `checkout`.
    fn served(home: &Path, checkout: Option<PathBuf>) -> SelfUpdateRoutes {
        // Built from the checkout's HEAD when it is one.
        let checkout_head = checkout
            .as_deref()
            .filter(|dir| dir.join(".git").exists())
            .map(|dir| sh(dir, &["rev-parse", "HEAD"]));
        SelfUpdateRoutes(Arc::new(SourceSelfUpdate {
            settings: Settings::File(home.join("config.toml")),
            build_checkout: checkout,
            ..SourceSelfUpdate::with_spawner(
                home,
                None,
                build(checkout_head),
                Arc::new(RecordingSpawner::default()),
            )
        }))
    }

    #[tokio::test]
    async fn enable_turns_updates_on_from_the_build_checkout_without_a_restart() {
        let r = repos();
        let home = tempfile::tempdir().expect("home");
        std::fs::write(
            home.path().join("config.toml"),
            "# mine\n[webui]\nlisten_port = 3000\n",
        )
        .expect("config");
        let routes = served(home.path(), Some(r.checkout.clone()));

        let off = routes.status().await.expect("status");
        assert_eq!(off.method, UpdateMethod::None);
        assert!(off.can_enable, "it knows its checkout");
        assert_eq!(
            routes.start().await.expect_err("off"),
            SelfUpdateError::NotConfigured
        );

        let on = routes.enable(None).await.expect("enable");
        assert_eq!(on.method, UpdateMethod::Source);
        assert!(!on.can_enable);
        let config = std::fs::read_to_string(home.path().join("config.toml")).expect("config");
        assert!(config.contains("# mine"), "{config}");
        let file = RebornConfigFile::load(&home.path().join("config.toml"))
            .expect("load")
            .expect("present");
        assert_eq!(
            file.update
                .as_ref()
                .and_then(ironclaw_config::UpdateSection::source)
                .map(|s| s.repo),
            Some(ironclaw_host_os::file::real_path(&r.checkout).expect("canonical"))
        );
        // The same running backend now checks and starts.
        push_upstream(&r, &["Second"]);
        let checked = routes.check().await.expect("check");
        assert_eq!(checked.available.map(|a| a.behind), Some(1));
        assert_eq!(
            routes.start().await.expect("start").last_run.state,
            UpdateRunState::Running
        );
        // Enabling again changes nothing.
        assert_eq!(
            routes.enable(None).await.expect("again").method,
            UpdateMethod::Source
        );
        // Turned off through the port: off at once, the checkout stays on
        // record, and turning it on again follows the same one.
        let off = routes.disable().await.expect("disable");
        assert_eq!(off.method, UpdateMethod::None);
        assert!(
            off.can_enable,
            "the recorded checkout can be turned back on"
        );
        assert_eq!(
            routes.start().await.expect_err("off"),
            SelfUpdateError::NotConfigured
        );
        assert_eq!(
            routes.disable().await.expect("again").method,
            UpdateMethod::None,
            "turning off twice changes nothing"
        );
        let config = std::fs::read_to_string(home.path().join("config.toml")).expect("config");
        assert!(config.contains("# mine"), "{config}");
        assert_eq!(
            routes.enable(None).await.expect("back on").method,
            UpdateMethod::Source
        );
        let paths = &routes.0.paths;
        std::fs::create_dir_all(paths.staged_dir()).expect("stage");
        records::write_staged(
            paths,
            &records::StagedRecord {
                origin: routes.0.settings().as_ref().map(records::origin),
                commit: "b".repeat(40),
                base: routes.0.build.commit.clone(),
                installed: false,
                staged_at: Utc::now(),
            },
        )
        .expect("stage");
        assert!(routes.status().await.expect("source").staged.is_some());
        // Switch directly from source to prebuilt releases and back via the button route.
        assert_eq!(
            routes
                .enable(Some(UpdateMethod::Release))
                .await
                .expect("release")
                .method,
            UpdateMethod::Release
        );
        let switched = routes.status().await.expect("release");
        assert!(switched.available.is_none() && switched.staged.is_none());
        assert_eq!(switched.release_state, Some(ReleaseState::Unchecked));
        assert_eq!(
            routes
                .enable(Some(UpdateMethod::Source))
                .await
                .expect("source")
                .method,
            UpdateMethod::Source
        );
        assert!(
            !routes.0.settings().expect("source").auto_download(),
            "switching back must not start unattended source builds"
        );
        // Turned off by hand: the running backend follows the file.
        ironclaw_config::write_update_section(
            &home.path().join("config.toml"),
            &ironclaw_config::UpdateSection {
                method: Some(ironclaw_config::UpdateMethodSetting::None),
                ..file.update.expect("section")
            },
        )
        .expect("off");
        assert_eq!(
            routes.status().await.expect("status").method,
            UpdateMethod::None
        );
    }

    #[tokio::test]
    async fn enable_is_refused_without_a_usable_checkout() {
        let home = tempfile::tempdir().expect("home");
        // No checkout known to the build.
        let none = served(home.path(), None);
        assert!(!none.status().await.expect("status").can_enable);
        match none.enable(None).await.expect_err("no checkout") {
            SelfUpdateError::NoCheckout(message) => {
                assert!(message.contains("zlo update enable --repo"), "{message}")
            }
            other => panic!("expected NoCheckout, got {other:?}"),
        }
        // The build's checkout is gone.
        let gone = served(home.path(), Some(home.path().join("deleted")));
        assert!(!gone.status().await.expect("status").can_enable);
        assert!(matches!(
            gone.enable(None).await.expect_err("gone"),
            SelfUpdateError::NoCheckout(_)
        ));
        // A folder that is not a git checkout.
        let plain = tempfile::tempdir().expect("plain");
        let not_git = served(home.path(), Some(plain.path().to_path_buf()));
        assert!(
            !not_git.status().await.expect("status").can_enable,
            "Turn on is only offered when it would work"
        );
        match not_git.enable(None).await.expect_err("not git") {
            SelfUpdateError::NoCheckout(message) => {
                assert!(message.contains("not a git checkout"), "{message}")
            }
            other => panic!("expected NoCheckout, got {other:?}"),
        }
        // The folder was replaced by another repository since the build:
        // same path, but it does not hold the commit this binary came from.
        let r = repos();
        let other = repos();
        let replaced = SelfUpdateRoutes(Arc::new(SourceSelfUpdate {
            settings: Settings::File(home.path().join("config.toml")),
            build_checkout: Some(other.checkout.clone()),
            ..SourceSelfUpdate::with_spawner(
                home.path(),
                None,
                build(Some(commit(
                    &r.checkout,
                    "only-here.txt",
                    "x",
                    "Only in the original",
                ))),
                Arc::new(RecordingSpawner::default()),
            )
        }));
        assert!(!replaced.status().await.expect("status").can_enable);
        match replaced.enable(None).await.expect_err("replaced") {
            SelfUpdateError::NoCheckout(message) => {
                assert!(
                    message.contains("not the checkout this ZLO was built from"),
                    "{message}"
                )
            }
            other => panic!("expected NoCheckout, got {other:?}"),
        }
        // A link to a real checkout where the folder used to be.
        #[cfg(unix)]
        {
            let link = home.path().join("linked");
            std::os::unix::fs::symlink(&r.checkout, &link).expect("symlink");
            let linked = served(home.path(), Some(link));
            assert!(!linked.status().await.expect("status").can_enable);
            assert!(matches!(
                linked.enable(None).await.expect_err("link"),
                SelfUpdateError::NoCheckout(_)
            ));
        }
        // On a branch with no remote: not offered, and refused.
        let lone = tempfile::tempdir().expect("lone");
        sh(lone.path(), &["init", "-q", "-b", "main"]);
        commit(lone.path(), "a.txt", "a", "First");
        let no_remote = served(home.path(), Some(lone.path().to_path_buf()));
        assert!(!no_remote.status().await.expect("status").can_enable);
        assert!(
            !home.path().join("config.toml").exists(),
            "a refused enable writes nothing"
        );
    }

    #[tokio::test]
    async fn the_background_check_records_what_is_new_and_stays_out_of_a_jobs_way() {
        let r = repos();
        let head = sh(&r.checkout, &["rev-parse", "HEAD"]);
        let home = tempfile::tempdir().expect("home");
        let service = Arc::new(SourceSelfUpdate::with_spawner(
            home.path(),
            src(r.checkout.clone(), None),
            build(Some(head)),
            Arc::new(RecordingSpawner::default()),
        ));
        push_upstream(&r, &["Second"]);
        check_in_background(&service).await;
        let status = service.status_blocking().expect("status");
        assert_eq!(status.available.map(|a| a.behind), Some(1));

        // While a job holds the lock the check does not fetch.
        push_upstream(&r, &["Third"]);
        let job = records::try_lock(&UpdatePaths::new(home.path()))
            .expect("lock")
            .expect("free");
        check_in_background(&service).await;
        drop(job);
        let status = service.status_blocking().expect("status");
        assert_eq!(status.available.map(|a| a.behind), Some(1), "unchanged");

        // Off: nothing is fetched or recorded.
        let off_home = tempfile::tempdir().expect("home");
        let off = Arc::new(SourceSelfUpdate::new(
            off_home.path(),
            None,
            build(None),
            app_install(),
        ));
        check_in_background(&off).await;
        assert!(!off_home.path().join("update").exists());
    }

    #[tokio::test]
    async fn background_check_auto_downloads_when_enabled() {
        let r = repos();
        let head = sh(&r.checkout, &["rev-parse", "HEAD"]);
        let home = tempfile::tempdir().expect("home");
        let spawner = Arc::new(RecordingSpawner::default());
        let service = Arc::new(SourceSelfUpdate::with_spawner(
            home.path(),
            Some(UpdateSettings::Source(SourceUpdateSettings {
                repo: r.checkout.clone(),
                branch: None,
                auto_download: true,
            })),
            build(Some(head)),
            spawner.clone(),
        ));
        push_upstream(&r, &["Ready to pre-download"]);
        check_in_background(&service).await;
        assert_eq!(
            *spawner.jobs.lock().expect("lock"),
            vec![UpdateJob::Download],
            "background check with auto_download=true should spawn a Download job"
        );
    }

    /// The screenshot case: ZLO built from commits the source does not
    /// have, with newer commits upstream. No update is offered (it could
    /// only fail or take the local work away); the status says why.
    #[tokio::test]
    async fn a_build_of_local_work_reads_as_such_and_is_offered_nothing() {
        let r = repos();
        push_upstream(&r, &["Upstream"]);
        let local = commit(&r.checkout, "mine.txt", "x", "Local work");
        let home = tempfile::tempdir().expect("home");
        let routes = SelfUpdateRoutes(Arc::new(SourceSelfUpdate::with_spawner(
            home.path(),
            src(r.checkout.clone(), None),
            build(Some(local)),
            Arc::new(RecordingSpawner::default()),
        )));
        let checked = routes.check().await.expect("check");
        assert_eq!(checked.available, None);
        assert_eq!(checked.local_changes, 1);
        assert_eq!(routes.status().await.expect("status").local_changes, 1);
        // Rebuilt from the published commit: the record of the local build
        // says nothing about this one, even before the next check.
        let published = sh(&r.checkout, &["rev-parse", "origin/main"]);
        let rebuilt = SourceSelfUpdate::new(
            home.path(),
            src(r.checkout.clone(), None),
            build(Some(published)),
            app_install(),
        );
        assert_eq!(rebuilt.status_blocking().expect("status").local_changes, 0);
    }

    #[tokio::test]
    async fn a_refused_check_carries_the_reason() {
        let r = repos();
        std::fs::write(r.checkout.join("README"), "edited").expect("edit");
        sh(&r.checkout, &["checkout", "-q", "-b", "other"]);
        let home = tempfile::tempdir().expect("home");
        let routes = SelfUpdateRoutes(Arc::new(SourceSelfUpdate::new(
            home.path(),
            src(r.checkout.clone(), Some("main".into())),
            build(None),
            app_install(),
        )));
        match routes.check().await.expect_err("refused") {
            SelfUpdateError::CheckFailed(message) => {
                assert!(
                    message.contains("`other`") && message.contains("`main`"),
                    "{message}"
                )
            }
            other => panic!("expected CheckFailed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_job_that_cannot_start_is_recorded_as_failed() {
        let home = tempfile::tempdir().expect("home");
        let routes = SelfUpdateRoutes(Arc::new(SourceSelfUpdate::with_spawner(
            home.path(),
            src(home.path().to_path_buf(), None),
            build(None),
            Arc::new(RecordingSpawner {
                fail: true,
                ..Default::default()
            }),
        )));
        let status = routes.start().await.expect("answered");
        assert_eq!(status.last_run.state, UpdateRunState::Failed);
        assert!(
            routes.start().await.is_ok(),
            "a failed start does not block the next"
        );
    }
}
