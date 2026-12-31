//! `zlo update [--check] [--json]` (also `zlo upgrade`) — update this
//! installation from its source checkout (`[update] method = "source"`).
//! `install.sh` turns this on for the checkout it clones.
//!
//! - `enable [--repo <checkout>] [--branch <name>]`: turn self-update on.
//!   The checkout defaults to the one this binary was built from, so on a
//!   computer that built ZLO from source there is nothing to type. A
//!   running backend follows the change at once.
//! - `disable`: turn it off (the checkout is remembered).
//! - `--check`: fetch the configured branch and report the running build's
//!   commit against the upstream tip (count and subjects, bounded).
//! - no flag: fast-forward the checkout (`git merge --ff-only` after the
//!   fetch, the same effect as `git pull --ff-only`; a dirty or diverged
//!   checkout is refused), rebuild the way this host is installed (ZLO's
//!   `bundle.sh` for the `zlo-backend` inside a ZLO.app, else
//!   `cargo build --release -p ironclaw` and an atomic replace of this
//!   binary), then restart through `zlo service` when it is installed.
//!   For ZLO.app the CLI hands the job to the detached updater and returns:
//!   `bundle.sh` quits and waits for the ZLO that runs from that bundle,
//!   which would include a CLI started from inside it. The run is reserved
//!   first ([`records::reserve`], shared with the app's button), so a second
//!   start is refused and `--json` shows it at once.
//!
//! The backend runs the same job detached for `POST /api/operator/update`
//! (`job.rs`), and its two halves for `POST /api/operator/update/download`
//! (build the new version into a staging folder, install nothing) and
//! `POST /api/operator/update/install` (swap the staged build in, restart); its records live under `<reborn_home>/update/`
//! (`records.rs`). Everything comes from local config: the HTTP routes take
//! no input at all.

mod git;
/// Also validates the triage source cache's commits (`crate::triage::source`).
pub(crate) use git::is_full_hash;
mod job;
mod records;
mod recovery;
mod release;
mod service;

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use clap::{Args, Subcommand};
use ironclaw_config::{
    DEFAULT_RELEASE_REPO, DEFAULT_RELEASE_TAG, RebornConfigFile, ReleaseUpdateSettings,
    SourceUpdateSettings, UpdateMethodSetting, UpdateSection, UpdateSettings, is_safe_branch_name,
    is_safe_release_repo, write_update_section,
};
use ironclaw_product_contracts::self_update::{
    BuildInfo, UpdateCommit, UpdateJob, UpdateMethod, UpdateStatus,
};

use crate::context::RebornCliContext;

pub(crate) use records::UpdatePaths;
pub(crate) use service::{SourceSelfUpdate, auto_check};

/// The bearer-authed self-update routes over `service`.
pub(crate) fn self_update_routes(
    service: std::sync::Arc<SourceSelfUpdate>,
) -> ironclaw_webui::ProtectedRouteMount {
    ironclaw_webui::self_update_route_mount(update_port(service))
}

/// `service` as whoever starts an update sees it: the routes, and Nova.
pub(crate) fn update_port(
    service: std::sync::Arc<SourceSelfUpdate>,
) -> std::sync::Arc<dyn ironclaw_product_contracts::self_update::SelfUpdateService> {
    std::sync::Arc::new(service::SelfUpdateRoutes(service))
}

/// How to turn self-update on, shown wherever it is off.
#[cfg(not(windows))]
pub(crate) const ENABLE_HINT: &str = "Self-update is not set up. Run `zlo update enable` (add `--repo /path/to/checkout` if it does not find its source checkout), or update by running the installer again: curl -fsSL https://raw.githubusercontent.com/RiklloD/ZLO/main/install.sh | sh";
#[cfg(windows)]
pub(crate) const ENABLE_HINT: &str = "Self-update is not set up. Run `zlo update enable --release`, or update by running the installer again: irm https://raw.githubusercontent.com/RiklloD/ZLO/main/install.ps1 | iex";

/// What to do when this binary knows no usable source checkout.
pub(crate) const NO_CHECKOUT_HINT: &str = "This ZLO does not know a source checkout it was built from. On this computer, clone the source and run `zlo update enable --repo /path/to/checkout`.";

#[derive(Debug, Subcommand)]
enum UpdateAction {
    /// Turn self-update on (from prebuilt GitHub Releases with `--release`,
    /// or from the local source checkout this ZLO was built from).
    Enable {
        /// Download prebuilt binaries from GitHub Releases instead of
        /// compiling from source on this machine.
        #[arg(long, conflicts_with_all = ["repo", "branch"])]
        release: bool,
        /// GitHub `owner/name` repository for `--release` (default: RiklloD/ZLO).
        #[arg(long, requires = "release")]
        release_repo: Option<String>,
        /// GitHub Release tag for `--release` (default: zlo-latest).
        #[arg(long, requires = "release")]
        release_tag: Option<String>,
        /// Do not auto-download updates in the background when using `--release`.
        #[arg(long, requires = "release")]
        no_auto_download: bool,
        /// The source checkout to update from (default: the one this
        /// binary was built from).
        #[arg(long, value_name = "CHECKOUT")]
        repo: Option<PathBuf>,
        /// The branch to follow (default: the one the checkout is on).
        #[arg(long)]
        branch: Option<String>,
    },
    /// Turn self-update off.
    Disable,
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct UpdateCommand {
    #[command(subcommand)]
    action: Option<UpdateAction>,
    /// Fetch and report what is available; change nothing.
    #[arg(long)]
    check: bool,
    /// Print the update status as JSON (the `GET /api/operator/update` shape).
    #[arg(long)]
    json: bool,
    /// Run as the detached job the backend starts (internal).
    #[arg(long, hide = true)]
    run_job: bool,
    /// The installed binary the detached job updates (internal; set by the
    /// backend to its own path).
    #[arg(long, hide = true, requires = "run_job")]
    install_path: Option<PathBuf>,
    /// What the detached job does (internal; default: the whole update).
    #[arg(long, hide = true, requires = "run_job", value_enum)]
    job: Option<JobArg>,
    /// The run id the start reserved for this job (internal).
    #[arg(long, hide = true, requires = "run_job")]
    run_id: Option<String>,
    /// Confirmed install commit or pinned background prebuilt target (internal).
    #[arg(long, hide = true, requires = "run_job", value_parser = parse_commit)]
    expect: Option<UpdateCommit>,
}

fn parse_commit(raw: &str) -> Result<UpdateCommit, String> {
    UpdateCommit::new(raw)
}

/// `--job` (`job::job_flag` writes it).
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum JobArg {
    Download,
    Install,
}

impl From<JobArg> for UpdateJob {
    fn from(arg: JobArg) -> Self {
        match arg {
            JobArg::Download => Self::Download,
            JobArg::Install => Self::Install,
        }
    }
}

/// The build this process is.
pub(crate) fn current_build() -> BuildInfo {
    BuildInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        commit: option_env!("IRONCLAW_BUILD_COMMIT")
            .filter(|c| git::is_full_hash(c))
            .map(str::to_string),
    }
}

/// The install this process updates. `~/.zlo/bin/zlo` is a link to
/// `ZLO.app/Contents/MacOS/zlo-backend` (`install.sh`), so the resolved
/// path is used to *detect* a bundle (update rebuilds that app, never
/// replaces the link with a binary). A standalone binary keeps its own
/// path, as invoked; a symlinked standalone is refused at install time
/// ([`job::refuse_symlinked_binary`]).
pub(crate) fn running_binary() -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe().context("resolve the running binary")?;
    Ok(install_path_for(exe))
}

fn install_path_for(exe: PathBuf) -> PathBuf {
    // Windows: `<app>\bin\zlo.exe` is the backend of the app above it.
    if cfg!(windows)
        && exe.ends_with(job::WINDOWS_COMMAND)
        && let Some(app) = exe.parent().and_then(Path::parent)
    {
        let backend = app.join(job::LINUX_BACKEND);
        if job::InstallKind::scope_of(&backend) == git::Scope::App {
            return backend;
        }
    }
    match ironclaw_host_os::file::real_path(&exe) {
        Ok(real) if job::InstallKind::scope_of(&real) == git::Scope::App => real,
        _ => exe, // silent-ok: an unresolvable path is no bundle; update keeps the path as invoked
    }
}

/// Delete what earlier updates had to leave behind because it still ran
/// (see [`job::sweep_replaced_files`]). For the start of a backend.
pub(crate) fn sweep_replaced() {
    if let Ok(exe) = running_binary()
        && let Some(dir) = exe.parent()
    {
        job::sweep_replaced_files(dir);
    }
}

/// The source checkout this binary was built from (`build.rs`), when it was
/// built in one and the folder is still there.
pub(crate) fn build_checkout() -> Option<PathBuf> {
    option_env!("IRONCLAW_BUILD_SOURCE_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute() && dir.is_dir())
}

/// Write `[update] method = "source"` for `repo` into `config_path`, after
/// checking that `repo` is a git checkout on a branch update can follow.
/// No network. A refused checkout is a [`git::GitRefusal`]; nothing is
/// written then.
pub(crate) fn enable_source(
    config_path: &Path,
    repo: &Path,
    branch: Option<String>,
) -> anyhow::Result<(SourceUpdateSettings, git::Tracking)> {
    let repo = ironclaw_host_os::file::real_path(repo)
        .map_err(|_| git::GitRefusal::RepoMissing(repo.to_path_buf()))?;
    let tracking =
        git::Checkout::open(&repo).and_then(|checkout| checkout.tracking(branch.as_deref()))?;
    write_source_section(config_path, repo, branch, tracking)
}

/// [`enable_source`] for the checkout the binary itself names: nobody
/// chose that path just now, so it is vetted first
/// ([`git::Checkout::open_build_checkout`]).
pub(crate) fn enable_from_build_checkout(
    config_path: &Path,
    checkout: &Path,
    build_commit: Option<&str>,
) -> anyhow::Result<(SourceUpdateSettings, git::Tracking)> {
    let (_, tracking) = git::Checkout::open_build_checkout(checkout, build_commit)?;
    let repo = ironclaw_host_os::file::real_path(checkout)
        .map_err(|_| git::GitRefusal::RepoMissing(checkout.to_path_buf()))?;
    write_source_section(config_path, repo, None, tracking)
}

fn write_source_section(
    config_path: &Path,
    repo: PathBuf,
    branch: Option<String>,
    tracking: git::Tracking,
) -> anyhow::Result<(SourceUpdateSettings, git::Tracking)> {
    let existing = RebornConfigFile::load(config_path)?
        .and_then(|file| file.update)
        .unwrap_or_default();
    let auto_download = existing.method == Some(UpdateMethodSetting::Source)
        && existing.auto_download == Some(true);
    write_update_section(
        config_path,
        &UpdateSection {
            method: Some(UpdateMethodSetting::Source),
            auto_download: auto_download.then_some(true),
            repo: Some(repo.clone()),
            branch: branch.clone(),
            ..existing
        },
    )
    .with_context(|| format!("write [update] to {}", config_path.display()))?;
    Ok((
        SourceUpdateSettings {
            repo,
            branch,
            auto_download,
        },
        tracking,
    ))
}

/// Write `[update] method = "release"` into `config_path`.
pub(crate) fn enable_release(
    config_path: &Path,
    release_repo: Option<String>,
    release_tag: Option<String>,
    auto_download: bool,
    build_source: Option<&Path>,
    build_commit: Option<&str>,
) -> anyhow::Result<ReleaseUpdateSettings> {
    let repo = release_repo.unwrap_or_else(|| DEFAULT_RELEASE_REPO.to_string());
    let tag = release_tag.unwrap_or_else(|| DEFAULT_RELEASE_TAG.to_string());
    if !is_safe_release_repo(&repo) {
        anyhow::bail!("invalid --release-repo {repo:?}: expected GitHub owner/name");
    }
    if !is_safe_branch_name(&tag) {
        anyhow::bail!("invalid --release-tag {tag:?}: expected a plain tag name");
    }
    let mut existing = RebornConfigFile::load(config_path)?
        .and_then(|file| file.update)
        .unwrap_or_default();
    // Remember a validated checkout before a prebuilt replaces the binary
    // that knew where it was. A CI build path by itself is never sufficient.
    if existing.repo.is_none()
        && let Some(dir) = build_source
    {
        match git::Checkout::open_build_checkout(dir, build_commit) {
            Ok((checked, tracking)) if checked.follows_release(&tracking, &repo)? => {
                existing.repo = Some(ironclaw_host_os::file::real_path(dir)?);
                existing.branch = Some(tracking.branch);
            }
            Ok(_) => {}
            Err(error) => tracing::debug!(%error,"no matching build checkout for local recovery"),
        }
    }
    write_update_section(
        config_path,
        &UpdateSection {
            method: Some(UpdateMethodSetting::Release),
            release_repo: Some(repo.clone()),
            release_tag: Some(tag.clone()),
            auto_download: Some(auto_download),
            ..existing
        },
    )
    .with_context(|| format!("write [update] to {}", config_path.display()))?;
    Ok(ReleaseUpdateSettings {
        repo,
        tag,
        auto_download,
    })
}

/// Write `[update] method = "none"`, keeping the recorded checkout and
/// branch so turning self-update back on follows the same source.
pub(crate) fn disable_source(config_path: &Path) -> anyhow::Result<()> {
    let existing = RebornConfigFile::load(config_path)
        .with_context(|| format!("read {}", config_path.display()))?
        .and_then(|file| file.update)
        .unwrap_or_default();
    write_update_section(
        config_path,
        &UpdateSection {
            method: Some(UpdateMethodSetting::None),
            ..existing
        },
    )
    .with_context(|| format!("write [update] to {}", config_path.display()))
}

/// The checkout a turned-off `[update]` still records (set earlier on this
/// machine by `zlo update enable`, never by a request).
pub(crate) fn recorded_checkout(config_path: &Path) -> Option<(PathBuf, Option<String>)> {
    let section = RebornConfigFile::load(config_path).ok()??.update?; // silent-ok: an unreadable config records no checkout
    Some((section.repo?, section.branch))
}

/// `[update]` from the home's config.toml, `None` for method none.
pub(crate) fn update_settings(config_file: Option<&RebornConfigFile>) -> Option<UpdateSettings> {
    config_file
        .and_then(|file| file.update.as_ref())
        .and_then(UpdateSection::resolved)
}

impl UpdateCommand {
    pub(crate) fn execute(self, context: RebornCliContext) -> anyhow::Result<()> {
        let home = context.boot_config().home().path().to_path_buf();
        let config_path = context.boot_config().home().config_file_path();
        let config_file = RebornConfigFile::load(&config_path)
            .with_context(|| format!("read {}", config_path.display()))?;
        let settings = update_settings(config_file.as_ref());
        let paths = records::UpdatePaths::new(&home);
        let build = current_build();

        match self.action {
            Some(UpdateAction::Enable {
                release: true,
                release_repo,
                release_tag,
                no_auto_download,
                ..
            }) => {
                let rel = enable_release(
                    &config_path,
                    release_repo,
                    release_tag,
                    !no_auto_download,
                    build_checkout().as_deref(),
                    build.commit.as_deref(),
                )?;
                println!(
                    "Self-update is on (prebuilt releases): {} tag `{}` (auto-download: {}).",
                    rel.repo,
                    rel.tag,
                    if rel.auto_download { "on" } else { "off" }
                );
                println!(
                    "A running backend picks this up by itself. ZLO shows when an update is \
                     ready; `zlo update` installs it from here."
                );
                return Ok(());
            }
            Some(UpdateAction::Enable { repo, branch, .. }) => {
                let (settings, tracking) = match repo {
                    // Named by the person at the keyboard: taken as given.
                    Some(repo) => enable_source(&config_path, &repo, branch)?,
                    None => {
                        let checkout =
                            build_checkout().ok_or_else(|| anyhow::anyhow!(NO_CHECKOUT_HINT))?;
                        match branch {
                            Some(branch) => enable_source(&config_path, &checkout, Some(branch))?,
                            None => enable_from_build_checkout(
                                &config_path,
                                &checkout,
                                build.commit.as_deref(),
                            )
                            .map_err(|e| e.context(NO_CHECKOUT_HINT))?,
                        }
                    }
                };
                println!(
                    "Self-update is on: {} follows {}.",
                    settings.repo.display(),
                    tracking.upstream_name()
                );
                println!(
                    "A running backend picks this up by itself. ZLO shows when an update is \
                     ready; `zlo update` installs it from here."
                );
                return Ok(());
            }
            Some(UpdateAction::Disable) => {
                disable_source(&config_path)?;
                println!("Self-update is off.");
                return Ok(());
            }
            None => {}
        }

        if self.run_job {
            let install_path = self
                .install_path
                .ok_or_else(|| anyhow::anyhow!("--run-job needs --install-path"))?;
            // The lock first, then `[update]`: an installer or `enable`
            // that held the lock a moment ago may just have rewritten it.
            let Some(lock) = records::lock_for_job(&paths)? else {
                // Another job holds the lock; it owns run.json.
                eprintln!("zlo update: another update is already running");
                return Ok(());
            };
            let job = self.job.map_or(UpdateJob::Update, UpdateJob::from);
            let config_file = RebornConfigFile::load(&config_path)
                .with_context(|| format!("read {}", config_path.display()))?;
            let Some(settings) = update_settings(config_file.as_ref()) else {
                drop(lock);
                if let Some(id) = &self.run_id {
                    records::reservation_failed(&paths, id, ENABLE_HINT)?;
                }
                anyhow::bail!("{ENABLE_HINT}");
            };
            let install = job::InstallKind::detect(&install_path);
            // This process is a copy of the installed binary; the backend
            // that started it may be an older build that outlived an
            // install.
            let serving = job::serving_backend(
                (
                    std::env::var(job::RUNNING_COMMIT_ENV).ok(), // silent-ok: unset when an older backend started the job
                    std::env::var(job::BACKEND_PID_ENV).ok(), // silent-ok: unset when an older backend started the job
                ),
                records::read_check(&paths)?.and_then(|check| check.checked_commit),
                job::parent_backend(),
                build.commit.as_deref(),
            );
            job::run_locked(
                &lock,
                job::JobInput {
                    job,
                    run_id: self.run_id.clone(),
                    expect: self.expect.clone(),
                    paths: &paths,
                    settings: &settings,
                    running_commit: serving.commit.as_deref(),
                    installed_commit: build.commit.as_deref(),
                    backend_pid: serving.pid,
                    install,
                },
                &job::SystemUpdateHost,
                &mut |_| {},
            )?;
            return Ok(());
        }

        let exe = running_binary()?;
        let install = job::InstallKind::detect(&exe);
        let service =
            SourceSelfUpdate::new(&home, settings.clone(), build.clone(), install.clone());
        if self.check {
            let Some(settings) = settings else {
                return self.not_configured(&service);
            };
            let (status, not_for_here) = service.check_blocking(&settings)?;
            return self.print(&status, |status| match &status.available {
                Some(a) => {
                    let mut out = format!(
                        "{} commit(s) behind {} (running {}):",
                        a.behind,
                        job::short(&a.commit),
                        status
                            .current
                            .commit
                            .as_deref()
                            .map(job::short)
                            .unwrap_or("unknown")
                    );
                    for subject in &a.subjects {
                        out.push_str(&format!("\n  {subject}"));
                    }
                    if a.behind as usize > a.subjects.len() {
                        out.push_str(&format!(
                            "\n  … and {} more",
                            a.behind as usize - a.subjects.len()
                        ));
                    }
                    out
                }
                None if status.local_changes > 0 => job::local_build_line(status.local_changes),
                None if not_for_here > 0 => format!(
                    "Up to date: {not_for_here} new commit(s) change nothing this computer runs."
                ),
                None => format!(
                    "Up to date ({}).",
                    status
                        .current
                        .commit
                        .as_deref()
                        .map(job::short)
                        .unwrap_or("unknown build")
                ),
            });
        }

        let Some(settings) = settings else {
            return self.not_configured(&service);
        };
        if let UpdateSettings::Source(src) = &settings
            && exe.starts_with(src.repo.join("target"))
        {
            anyhow::bail!(
                "this `zlo` is the checkout's own build output ({}); run the installed binary instead",
                exe.display()
            );
        }
        if matches!(install, job::InstallKind::Zlo { .. }) {
            return self.hand_off(&paths, &exe, &home, &service);
        }
        let json = self.json;
        let outcome = job::run_job(
            job::JobInput {
                job: UpdateJob::Update,
                run_id: None,
                expect: self.expect.clone(),
                paths: &paths,
                settings: &settings,
                running_commit: build.commit.as_deref(),
                installed_commit: None,
                backend_pid: None,
                install,
            },
            &job::SystemUpdateHost,
            &mut |step| {
                if !json {
                    eprintln!("zlo update: {step}");
                }
            },
        )?;
        if outcome.is_err() {
            anyhow::bail!("another update is already running");
        }
        let status = service.status_blocking()?;
        if json {
            println!("{}", serde_json::to_string_pretty(&status)?);
        } else {
            eprintln!("log: {}", paths.log_file().display());
        }
        if status.last_run.state == ironclaw_product_contracts::self_update::UpdateRunState::Failed
        {
            anyhow::bail!(
                "{}",
                status
                    .last_run
                    .message
                    .unwrap_or_else(|| "update failed".into())
            );
        }
        Ok(())
    }

    /// ZLO.app updates run as the detached job the app's own update button
    /// starts: `bundle.sh` quits ZLO and waits until nothing under the
    /// bundle runs, which would include this process when it was started as
    /// `…/ZLO.app/Contents/MacOS/zlo-backend update`.
    fn hand_off(
        &self,
        paths: &records::UpdatePaths,
        exe: &Path,
        home: &Path,
        service: &SourceSelfUpdate,
    ) -> anyhow::Result<()> {
        // Published before returning, so a second `zlo update` (or the
        // app's button) is refused and `--json` shows this run.
        let run_id = match records::reserve(paths, UpdateJob::Update)? {
            records::Reservation::AlreadyRunning => {
                anyhow::bail!("another update is already running")
            }
            records::Reservation::Reserved(id) => id,
        };
        if let Err(error) = job::spawn_detached(
            job::JobOrder {
                run_id: Some(&run_id),
                ..job::JobOrder::UPDATE
            },
            paths,
            exe,
            home,
        ) {
            records::reservation_failed(
                paths,
                &run_id,
                &format!("The update job could not be started: {error:#}"),
            )?;
            return Err(error);
        }
        if self.json {
            let status = service.status_blocking()?;
            println!("{}", serde_json::to_string_pretty(&status)?);
            return Ok(());
        }
        eprintln!(
            "zlo update: updating in the background. ZLO builds (a few minutes), then quits, \
             installs and reopens itself."
        );
        eprintln!("follow along: tail -f {}", paths.log_file().display());
        eprintln!("afterwards: `zlo update --check` shows the installed build");
        Ok(())
    }

    fn not_configured(&self, service: &SourceSelfUpdate) -> anyhow::Result<()> {
        if self.json {
            let status = service.status_blocking()?;
            debug_assert_eq!(status.method, UpdateMethod::None);
            println!("{}", serde_json::to_string_pretty(&status)?);
            return Ok(());
        }
        anyhow::bail!("{ENABLE_HINT}")
    }

    fn print(
        &self,
        status: &UpdateStatus,
        text: impl FnOnce(&UpdateStatus) -> String,
    ) -> anyhow::Result<()> {
        if self.json {
            println!("{}", serde_json::to_string_pretty(status)?);
        } else {
            println!("{}", text(status));
        }
        Ok(())
    }
}
