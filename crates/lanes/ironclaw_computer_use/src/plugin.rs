//! The Computer Use plugin: the patched Open Computer Use engine installed
//! into the ZLO data folder with one click, instead of shipping inside
//! ZLO.app.
//!
//! Layout under `<ZLO_HOME>/plugins/computer-use/`:
//!
//! - `engines/<generation>/ZLO Computer Use.app` — one folder per install,
//!   never changed once in place;
//! - `current` — the generation the next backend start uses, switched by an
//!   atomic rename;
//! - `.lock` — held (`flock`) by whichever backend installs or removes, so two
//!   backends sharing a home never race;
//! - `engines/<generation>/.lease` — every backend holds a shared `flock` on
//!   the generation it started with for as long as it runs; a generation is
//!   deleted only once its lease can be taken exclusively, so no backend ever
//!   loses the engine it runs.
//!
//! Install downloads the pinned engine release from our git repository
//! ([`ENGINE_RELEASE`]) through the injected [`EngineDownloader`] (this lane
//! holds no network path; composition supplies one over the policy-checked
//! egress), checks its SHA-256, unpacks it in-process with every entry checked
//! (no symlinks, no path escaping the folder, bounded size), verifies the
//! app's code signature, and only then points `current` at it. A crash at any
//! point leaves the previous generation in charge. The engine runs as it was
//! signed: it runs in-process under the backend, so macOS charges
//! Accessibility and Screen Recording to ZLO, not to it.
//!
//! The engine is wired when the backend starts and the backend keeps its
//! generation until it restarts, so neither a reinstall nor Remove touches a
//! running engine; [`ComputerUsePluginStatus::restart_needed`] says when the
//! generation the backend runs differs from `current`. Install and remove run
//! in the background (the download async, every disk change in one blocking
//! job that holds the home lock to its end); the status reports them as
//! `busy` and keeps the last failure. An engine bundled into the app or named by `COMPUTER_USE_BINARY`
//! is built in: never installed or removed here.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_product_contracts::computer_use::{
    ComputerUsePluginAction, ComputerUsePluginHost, ComputerUsePluginState, ComputerUsePluginStatus,
};
use sha2::{Digest, Sha256};

/// One engine release of the plugin's git repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineRelease {
    /// The git tag of the release.
    pub tag: &'static str,
    /// The repository it is published from.
    pub source: &'static str,
    /// The release asset (an `https` URL).
    pub url: &'static str,
    /// The asset's SHA-256, lowercase hex.
    pub sha256: &'static str,
    /// The `https` hosts the download may touch: the asset's, and the
    /// storage host it redirects to.
    pub hosts: &'static [&'static str],
}

/// The engine a one-click install downloads. Bump the tag, URL and checksum
/// together (the repository's `scripts/build-engine.py` prints the checksum).
pub const ENGINE_RELEASE: EngineRelease = EngineRelease {
    tag: "engine-v0.7.0",
    source: "https://github.com/RiklloD/better-computer-use-plus",
    url: "https://github.com/RiklloD/better-computer-use-plus/releases/download/engine-v0.7.0/open-computer-use-engine-arm64.zip",
    sha256: "d2322d74910f9d26e97ab2deddbcd0df64ffdd0ba247617f7e37e17591067083",
    hosts: &[
        "github.com",
        "release-assets.githubusercontent.com",
        "objects.githubusercontent.com",
    ],
};

/// The plugin's folder under the ZLO data folder.
const PLUGIN_DIR: &str = "plugins/computer-use";
const ENGINES_DIR: &str = "engines";
const CURRENT_FILE: &str = "current";
const LOCK_FILE: &str = ".lock";
const LEASE_FILE: &str = ".lease";
/// The installed engine app. Its name marks it as the patched fork
/// (`config::is_fork`).
const ENGINE_APP: &str = "ZLO Computer Use.app";
const ENGINE_EXE: &str = "Contents/MacOS/OpenComputerUse";
/// Staging folders are `.staging-<uuid>` inside [`ENGINES_DIR`].
const STAGING_PREFIX: &str = ".staging-";
/// A generation being deleted is first renamed to `.trash-<uuid>`, so a
/// backend starting up can never take a lease on it.
const TRASH_PREFIX: &str = ".trash-";
/// Boot picks `current` again this many times when its pick is swept away
/// while it takes the lease.
const LEASE_ATTEMPTS: usize = 3;
/// The release is about 2 MB; anything this large is not it.
pub const MAX_ENGINE_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
/// Bounds on what the release may unpack to.
const MAX_UNPACKED_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ENTRIES: usize = 10_000;
const VERIFY_TIMEOUT: Duration = Duration::from_secs(60);

/// What failed, in words for the person: stable, with no paths, URLs or tool
/// output (those go to the debug log).
mod say {
    pub(super) const NO_HOME: &str = "This backend has no ZLO data folder to install into.";
    pub(super) const UNSAFE_DIR: &str = "The Computer Use plugin folder is not safe to use (a link, or writable by others). Remove ~/.zlo/plugins/computer-use and try again.";
    pub(super) const STORAGE: &str =
        "Could not write the Computer Use plugin folder. Check free disk space and try again.";
    pub(super) const LOCKED: &str =
        "Another ZLO backend is installing or removing Computer Use. Try again in a minute.";
    pub(super) const TOO_BIG: &str = "The download is larger than an engine release can be.";
    pub(super) const CHECKSUM: &str =
        "The download's checksum does not match the release. Try again.";
    pub(super) const BAD_ARCHIVE: &str =
        "The release archive is not a valid engine (unexpected contents).";
    pub(super) const NO_APP: &str = "The release does not contain the engine app.";
    pub(super) const SIGNATURE: &str = "The engine's code signature does not check out.";
    pub(super) const UNSUPPORTED: &str = "Computer use drives macOS apps only.";
    pub(super) const BUILT_IN: &str = "Computer use is built into this ZLO and cannot be removed.";
}

/// Fetches a release asset's bytes: `url` is an `https` URL of
/// [`ENGINE_RELEASE`], `hosts` the only hosts it may reach, the answer at
/// most `max_bytes` long. The error is a sentence the person can read.
#[async_trait]
pub trait EngineDownloader: Send + Sync {
    async fn download(
        &self,
        url: &str,
        hosts: &'static [&'static str],
        max_bytes: u64,
    ) -> Result<Vec<u8>, String>;
}

/// The engine executable `current` points at under `zlo_home`, when every
/// folder from the home down to it and the file itself are safe to run (see
/// [`safe_dir`], [`Paths::check_engine`]).
#[cfg(test)]
pub(crate) fn installed_engine(zlo_home: &Path) -> Option<PathBuf> {
    let paths = Paths::new(zlo_home);
    let generation = paths.current_generation()?;
    paths.check_engine(&generation).ok()
}

/// A backend's shared hold on the generation it started with: while it
/// lives, no sweep deletes that generation.
#[derive(Debug)]
pub(crate) struct EngineLease {
    _file: std::fs::File,
}

/// [`installed_engine`] for the backend that will run it: the engine, and the
/// lease that keeps it on disk for as long as the backend holds it. `None`
/// when there is none, it is unsafe, or a sweep is deleting it right now.
pub(crate) fn open_installed_engine(zlo_home: &Path) -> Option<(PathBuf, EngineLease)> {
    let paths = Paths::new(zlo_home);
    for _ in 0..LEASE_ATTEMPTS {
        let generation = paths.current_generation()?;
        // Swept by a backend that just switched `current`: read it again.
        if paths.check_engine(&generation).is_err() {
            continue;
        }
        // A sweep renames a generation away while it holds the exclusive
        // lease, so a lease taken here is on a generation still in place;
        // checked again under it. Gone meanwhile: `current` moved on.
        if let Some(lease) = take_lease(&paths.engines().join(&generation), false)
            && let Ok(engine) = paths.check_engine(&generation)
        {
            return Some((engine, lease));
        }
    }
    None
}

/// `binary` lies inside the plugin's managed folder under `zlo_home`, by
/// what it resolves to or by where its own name sits (a link in the managed
/// folder pointing elsewhere is launched through that folder), compared
/// canonically so no alias slips past.
pub(crate) fn is_managed(zlo_home: &Path, binary: &Path) -> bool {
    let plugin = canonical_lenient(&Paths::new(zlo_home).plugin());
    let by_name = match (binary.parent(), binary.file_name()) {
        (Some(parent), Some(name)) => canonical_lenient(parent).join(name),
        _ => binary.to_path_buf(),
    };
    canonical_lenient(binary).starts_with(&plugin) || by_name.starts_with(&plugin)
}

/// `path` with its nearest existing ancestor made canonical and the rest
/// appended, so an alias of a not-yet-existing file still compares equal.
fn canonical_lenient(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if let Ok(real) = std::fs::canonicalize(ancestor) {
            let rest = path.strip_prefix(ancestor).unwrap_or(Path::new(""));
            return real.join(rest);
        }
    }
    path.to_path_buf()
}

/// Open `folder`'s lease and lock it, shared (a running backend) or
/// exclusive (a sweep), without waiting. `None` when it is held the other
/// way (or cannot be opened).
#[cfg(unix)]
fn take_lease(folder: &Path, exclusive: bool) -> Option<EngineLease> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(folder.join(LEASE_FILE))
        .ok()?; // silent-ok: an unopenable lease means no hold; the caller treats it as unavailable
    let operation = if exclusive {
        rustix::fs::FlockOperation::NonBlockingLockExclusive
    } else {
        rustix::fs::FlockOperation::NonBlockingLockShared
    };
    rustix::fs::flock(&file, operation).ok()?; // silent-ok: held the other way
    Some(EngineLease { _file: file })
}

#[cfg(not(unix))]
fn take_lease(_folder: &Path, _exclusive: bool) -> Option<EngineLease> {
    None
}

/// The plugin's paths under one ZLO home.
#[derive(Debug, Clone)]
struct Paths {
    home: PathBuf,
}

impl Paths {
    /// Rooted at the home's canonical path (no links on the way to it), so
    /// every later check and the path the engine is started from agree.
    fn new(home: &Path) -> Self {
        let home = std::fs::canonicalize(home).unwrap_or_else(|_missing| home.to_path_buf()); // silent-ok: a home that does not exist yet is created later and checked then
        Self { home }
    }

    fn plugin(&self) -> PathBuf {
        self.home.join(PLUGIN_DIR)
    }

    fn engines(&self) -> PathBuf {
        self.plugin().join(ENGINES_DIR)
    }

    fn engine(&self, generation: &str) -> PathBuf {
        self.engines()
            .join(generation)
            .join(ENGINE_APP)
            .join(ENGINE_EXE)
    }

    /// The generation `current` names, if it is a well-formed one. Read only
    /// once the folders on the way are trusted, without following a link,
    /// from the opened file itself, and bounded.
    fn current_generation(&self) -> Option<String> {
        self.check_tree().ok()?;
        let file = open_no_follow(&self.plugin().join(CURRENT_FILE))?;
        let meta = file.metadata().ok()?; // silent-ok: no readable `current` means nothing installed
        if !meta.is_file() {
            return None;
        }
        let mut raw = String::new();
        file.take(257).read_to_string(&mut raw).ok()?; // silent-ok: as above
        if raw.len() > 256 {
            return None;
        }
        let generation = raw.trim();
        valid_generation(generation).then(|| generation.to_string())
    }

    /// The generation `binary` runs from, if it is one of this home's.
    fn generation_of(&self, binary: &Path) -> Option<String> {
        let rest = binary.strip_prefix(self.engines()).ok()?;
        let generation = rest.components().next()?.as_os_str().to_str()?;
        (valid_generation(generation) && *binary == self.engine(generation))
            .then(|| generation.to_string())
    }

    /// The plugin folders from `plugins` down to `engines` are real folders
    /// owned by this user and not writable by others.
    fn check_tree(&self) -> Result<(), &'static str> {
        self.check_home()?;
        for dir in [self.home.join("plugins"), self.plugin(), self.engines()] {
            safe_dir(&dir)?;
        }
        Ok(())
    }

    /// The home is this user's and nobody else can write it, and no folder
    /// above it lets anyone but this user or root replace it.
    fn check_home(&self) -> Result<(), &'static str> {
        trusted_ancestry(&self.home)?;
        safe_dir(&self.home)
    }

    /// Every folder from the ZLO home down to the engine's `MacOS` folder is
    /// a real folder of this user that nobody else can write, and the engine
    /// is a non-empty executable regular file of this user (never a link):
    /// nobody but this user can swap anything on the way to it.
    fn check_engine(&self, generation: &str) -> Result<PathBuf, &'static str> {
        self.check_tree()?;
        let app = self.engines().join(generation).join(ENGINE_APP);
        for dir in [
            self.engines().join(generation),
            app.clone(),
            app.join("Contents"),
            app.join("Contents/MacOS"),
        ] {
            safe_dir(&dir)?;
        }
        let engine = app.join(ENGINE_EXE);
        safe_executable(&engine)?;
        Ok(engine)
    }

    /// Create the plugin folders (private to this user), each checked before
    /// anything is made inside it, so nothing is written through a link.
    fn ensure_tree(&self) -> Result<(), &'static str> {
        self.check_home()?;
        for dir in [self.home.join("plugins"), self.plugin(), self.engines()] {
            if std::fs::symlink_metadata(&dir).is_err() {
                create_private_dir(&dir).map_err(|error| {
                    tracing::debug!(%error, path = %dir.display(), "computer-use plugin folder not created");
                    say::STORAGE
                })?;
            }
            safe_dir(&dir)?;
        }
        Ok(())
    }
}

/// Open `path` for reading without following a final link (and without
/// blocking on a pipe).
#[cfg(unix)]
fn open_no_follow(path: &Path) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)
        .ok() // silent-ok: missing or a link both read as "no current"
}

/// The plugin installs on macOS only: elsewhere nothing is ever read.
#[cfg(not(unix))]
fn open_no_follow(_path: &Path) -> Option<std::fs::File> {
    None
}

/// A generation is `<tag>-<id>`: letters, digits, `.`, `_`, `-`; never
/// hidden, never a path.
fn valid_generation(generation: &str) -> bool {
    !generation.is_empty()
        && generation.len() <= 96
        && !generation.starts_with('.')
        && generation
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir(dir)
}

/// `dir` is a folder (not a link to one), owned by this user, and not
/// writable by group or others.
#[cfg(unix)]
fn safe_dir(dir: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(dir).map_err(|error| {
        tracing::debug!(%error, path = %dir.display(), "computer-use plugin folder unreadable");
        say::UNSAFE_DIR
    })?;
    let ours = meta.uid() == rustix::process::getuid().as_raw();
    if !meta.is_dir() || !ours || meta.mode() & 0o022 != 0 {
        tracing::debug!(path = %dir.display(), "computer-use plugin folder refused");
        return Err(say::UNSAFE_DIR);
    }
    Ok(())
}

/// Every folder above `path` belongs to this user or root and nobody else can
/// write it, except a sticky folder (like `/tmp`), where others cannot rename
/// what is ours. `path` is canonical, so none of them is a link. macOS ACLs
/// are not read: like OpenSSH's StrictModes, the check is the POSIX owner and
/// mode, and an ACL granting another account write access to these folders
/// takes a deliberate administrator change. A custom `ZLO_HOME` placed where
/// an ACL lets another account write or delete is outside what this checks.
#[cfg(unix)]
fn trusted_ancestry(path: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::MetadataExt;
    let me = rustix::process::getuid().as_raw();
    for dir in path.ancestors().skip(1) {
        let meta = std::fs::symlink_metadata(dir).map_err(|_unreadable| say::UNSAFE_DIR)?;
        let owner_ok = meta.uid() == me || meta.uid() == 0;
        let writable_by_others = meta.mode() & 0o022 != 0;
        let sticky = meta.mode() & 0o1000 != 0;
        if !meta.is_dir() || !owner_ok || (writable_by_others && !sticky) {
            tracing::debug!(path = %dir.display(), "computer-use plugin ancestry refused");
            return Err(say::UNSAFE_DIR);
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn trusted_ancestry(_path: &Path) -> Result<(), &'static str> {
    Ok(())
}

/// `file` is a non-empty, executable regular file (not a link) of this user
/// that nobody else can write.
#[cfg(unix)]
fn safe_executable(file: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(file).map_err(|_missing| say::NO_APP)?;
    let ours = meta.uid() == rustix::process::getuid().as_raw();
    let writable_by_others = meta.mode() & 0o022 != 0;
    let executable = meta.mode() & 0o100 != 0;
    if !meta.is_file() || !ours || meta.len() == 0 || writable_by_others || !executable {
        tracing::debug!(path = %file.display(), "computer-use engine file refused");
        return Err(say::UNSAFE_DIR);
    }
    Ok(())
}

#[cfg(not(unix))]
fn safe_executable(file: &Path) -> Result<(), &'static str> {
    match std::fs::symlink_metadata(file) {
        Ok(meta) if meta.is_file() && meta.len() > 0 => Ok(()),
        _ => Err(say::NO_APP),
    }
}

#[cfg(not(unix))]
fn safe_dir(dir: &Path) -> Result<(), &'static str> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => Ok(()),
        _ => Err(say::UNSAFE_DIR),
    }
}

/// What the background job is doing, and how the last one ended.
#[derive(Debug, Default)]
struct Progress {
    busy: Option<ComputerUsePluginAction>,
    last_error: Option<String>,
}

/// Everything a background job needs; immutable.
struct Job {
    paths: Option<Paths>,
    /// The generation the backend started with, if it runs the plugin's.
    active_generation: Option<String>,
    release: EngineRelease,
    downloader: Arc<dyn EngineDownloader>,
    /// `codesign --verify` the unpacked app (off only for fake apps in tests).
    verify_signature: bool,
}

/// [`ComputerUsePluginHost`] for the machine the backend runs on.
pub struct HostComputerUsePlugin {
    job: Arc<Job>,
    progress: Arc<Mutex<Progress>>,
    /// Computer use is on (an engine was wired at startup).
    active: bool,
    /// An engine ships inside the app bundle, or `COMPUTER_USE_BINARY` names
    /// one, or the backend runs one that is not the plugin's.
    built_in: bool,
    /// `COMPUTER_USE_ENABLED=false`.
    turned_off: bool,
    macos: bool,
}

/// What the host says about computer use besides its paths.
struct HostFacts {
    /// An engine ships inside the app bundle or `COMPUTER_USE_BINARY` names
    /// one.
    bundled: bool,
    /// `COMPUTER_USE_ENABLED=false`.
    turned_off: bool,
    release: EngineRelease,
    /// `codesign --verify` the unpacked app (off only for fake apps in tests).
    verify_signature: bool,
}

fn turned_off_by_env() -> bool {
    std::env::var("COMPUTER_USE_ENABLED").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
    })
}

impl HostComputerUsePlugin {
    /// For this host: `zlo_home` is the host-resolved ZLO data folder
    /// (`None` without a boot config: nothing can be installed) and
    /// `active_binary` the engine computer use started with.
    pub fn for_host(
        zlo_home: Option<PathBuf>,
        active_binary: Option<PathBuf>,
        downloader: Arc<dyn EngineDownloader>,
    ) -> Self {
        let configured = std::env::var("COMPUTER_USE_BINARY").is_ok_and(|v| !v.trim().is_empty());
        let host = HostFacts {
            bundled: configured || crate::config::bundled_engine().is_some(),
            turned_off: turned_off_by_env(),
            release: ENGINE_RELEASE,
            verify_signature: true,
        };
        Self::build(zlo_home, active_binary, downloader, host)
    }

    fn build(
        zlo_home: Option<PathBuf>,
        active_binary: Option<PathBuf>,
        downloader: Arc<dyn EngineDownloader>,
        host: HostFacts,
    ) -> Self {
        let HostFacts {
            bundled,
            turned_off,
            release,
            verify_signature,
        } = host;
        let paths = zlo_home.as_deref().map(Paths::new);
        let active_generation = match (&paths, &active_binary) {
            (Some(paths), Some(binary)) => paths.generation_of(binary),
            _ => None,
        };
        let built_in = bundled || (active_binary.is_some() && active_generation.is_none());
        Self {
            job: Arc::new(Job {
                paths,
                active_generation,
                release,
                downloader,
                verify_signature,
            }),
            progress: Arc::new(Mutex::new(Progress::default())),
            active: active_binary.is_some(),
            built_in,
            turned_off,
            macos: cfg!(target_os = "macos"),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        zlo_home: Option<PathBuf>,
        active_binary: Option<PathBuf>,
        bundled: bool,
        release: EngineRelease,
        downloader: Arc<dyn EngineDownloader>,
    ) -> Self {
        let host = HostFacts {
            bundled,
            turned_off: false,
            release,
            verify_signature: false,
        };
        Self::build(zlo_home, active_binary, downloader, host)
    }

    fn progress(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn compute_status(&self) -> ComputerUsePluginStatus {
        // Progress first: a job changes the disk before it reports done, so a
        // job not busy here has finished with the disk read below.
        let (busy, last_error) = {
            let progress = self.progress();
            (progress.busy, progress.last_error.clone())
        };
        let desired = self.job.paths.as_ref().and_then(|paths| {
            let generation = paths.current_generation()?;
            paths.check_engine(&generation).ok().map(|_| generation)
        });
        let (state, restart_needed) = if !self.macos {
            (ComputerUsePluginState::Unsupported, false)
        } else if self.built_in {
            (ComputerUsePluginState::BuiltIn, false)
        } else {
            let state = if desired.is_some() {
                ComputerUsePluginState::Installed
            } else {
                ComputerUsePluginState::NotInstalled
            };
            // The engine the backend runs is not the one it would start.
            let owed = !self.turned_off && desired != self.job.active_generation;
            (state, owed)
        };
        ComputerUsePluginStatus {
            state,
            active: self.active,
            restart_needed,
            turned_off: self.turned_off,
            busy,
            last_error,
            release: self.job.release.tag.to_string(),
            source: self.job.release.source.to_string(),
        }
    }

    /// Start `action` in the background unless one is running.
    fn start(&self, action: ComputerUsePluginAction) -> ComputerUsePluginStatus {
        {
            let mut progress = self.progress();
            if progress.busy.is_some() {
                drop(progress);
                return self.compute_status();
            }
            progress.busy = Some(action);
            progress.last_error = None;
        }
        let job = Arc::clone(&self.job);
        let progress = Arc::clone(&self.progress);
        tokio::spawn(async move {
            let result = match action {
                ComputerUsePluginAction::Install => Job::install(job).await,
                ComputerUsePluginAction::Remove => Job::blocking(job, Job::remove).await,
            };
            let mut progress = progress.lock().unwrap_or_else(PoisonError::into_inner);
            progress.busy = None;
            progress.last_error = result.err().map(str::to_string);
        });
        self.compute_status()
    }

    /// Wait for the background job (tests).
    #[cfg(test)]
    pub(crate) async fn settle(&self) -> ComputerUsePluginStatus {
        for _ in 0..500 {
            if self.progress().busy.is_none() {
                return self.compute_status();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("computer-use plugin job did not finish");
    }
}

/// The home lock, held for the life of the value.
struct HomeLock {
    _file: std::fs::File,
}

#[cfg(unix)]
fn lock_home(plugin_dir: &Path) -> Result<HomeLock, &'static str> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = plugin_dir.join(LOCK_FILE);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&path)
        .map_err(|error| {
            tracing::debug!(%error, "computer-use plugin lock not opened");
            say::STORAGE
        })?;
    rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive).map_err(
        |error| {
            tracing::debug!(%error, "computer-use plugin lock held elsewhere");
            say::LOCKED
        },
    )?;
    Ok(HomeLock { _file: file })
}

#[cfg(not(unix))]
fn lock_home(_plugin_dir: &Path) -> Result<HomeLock, &'static str> {
    Err(say::UNSUPPORTED)
}

impl Job {
    fn paths(&self) -> Result<&Paths, &'static str> {
        self.paths.as_ref().ok_or(say::NO_HOME)
    }

    /// Run `work` on a blocking thread. Once started it runs to its end, so a
    /// lock it takes is held until every disk change is done, even when the
    /// task awaiting it is dropped.
    async fn blocking(
        job: Arc<Self>,
        work: fn(&Self) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        tokio::task::spawn_blocking(move || work(&job))
            .await
            .map_err(|_join| say::STORAGE)?
    }

    /// Download and check (async, nothing on disk), then unpack, verify and
    /// commit in one blocking job under the home lock.
    async fn install(job: Arc<Self>) -> Result<(), &'static str> {
        // Fail fast, before downloading: an unsafe folder or another backend
        // at work. The real lock is taken again for the disk changes below.
        Self::blocking(Arc::clone(&job), Self::precheck).await?;
        let bytes = job
            .downloader
            .download(
                job.release.url,
                job.release.hosts,
                MAX_ENGINE_DOWNLOAD_BYTES,
            )
            .await
            .map_err(|error| {
                tracing::debug!(%error, "computer-use engine download failed");
                "Could not download the engine. Check the internet connection and try again."
            })?;
        if bytes.len() as u64 > MAX_ENGINE_DOWNLOAD_BYTES {
            return Err(say::TOO_BIG);
        }
        if hex::encode(Sha256::digest(&bytes)) != job.release.sha256 {
            return Err(say::CHECKSUM);
        }
        tokio::task::spawn_blocking(move || job.install_unpacked(&bytes))
            .await
            .map_err(|_join| say::STORAGE)?
    }

    fn precheck(&self) -> Result<(), &'static str> {
        let paths = self.paths()?;
        paths.ensure_tree()?;
        lock_home(&paths.plugin()).map(drop)
    }

    fn install_unpacked(&self, bytes: &[u8]) -> Result<(), &'static str> {
        let paths = self.paths()?;
        paths.ensure_tree()?;
        let _lock = lock_home(&paths.plugin())?;
        sweep(paths, &[self.active_generation.as_deref()]);
        let generation = format!("{}-{}", self.release.tag, uuid::Uuid::new_v4().simple());
        let staging = paths
            .engines()
            .join(format!("{STAGING_PREFIX}{}", uuid::Uuid::new_v4().simple()));
        create_private_dir(&staging).map_err(|error| {
            tracing::debug!(%error, "computer-use staging folder not created");
            say::STORAGE
        })?;
        let result =
            unpack(bytes, &staging).and_then(|()| self.commit(paths, &staging, &generation));
        if result.is_err()
            && let Err(error) = std::fs::remove_dir_all(&staging)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::debug!(%error, "computer-use staging folder left behind");
        }
        result
    }

    /// Verify the staged app, move it in as `generation`, switch `current`
    /// to it, and drop generations nothing uses any more.
    fn commit(&self, paths: &Paths, staging: &Path, generation: &str) -> Result<(), &'static str> {
        if self.verify_signature {
            verify_signature(&staging.join(ENGINE_APP))?;
        }
        let folder = paths.engines().join(generation);
        std::fs::rename(staging, &folder).map_err(|error| {
            tracing::debug!(%error, "computer-use engine not moved into place");
            say::STORAGE
        })?;
        paths.check_engine(generation)?;
        write_current(paths, Some(generation))?;
        let keep = [Some(generation), self.active_generation.as_deref()];
        sweep(paths, &keep);
        Ok(())
    }

    fn remove(&self) -> Result<(), &'static str> {
        let paths = self.paths()?;
        if std::fs::symlink_metadata(paths.plugin()).is_err() {
            return Ok(());
        }
        paths.check_tree()?;
        let _lock = lock_home(&paths.plugin())?;
        write_current(paths, None)?;
        // An engine this (or any) backend runs stays until it restarts.
        sweep(paths, &[self.active_generation.as_deref()]);
        Ok(())
    }
}

/// Point `current` at `generation` (or nowhere), atomically.
fn write_current(paths: &Paths, generation: Option<&str>) -> Result<(), &'static str> {
    let current = paths.plugin().join(CURRENT_FILE);
    let storage = |error: std::io::Error| {
        tracing::debug!(%error, "computer-use current generation not written");
        say::STORAGE
    };
    match generation {
        Some(generation) => {
            let temp = paths
                .plugin()
                .join(format!(".current-{}", uuid::Uuid::new_v4().simple()));
            std::fs::write(&temp, generation).map_err(storage)?;
            std::fs::rename(&temp, &current).map_err(|error| {
                let _cleanup = std::fs::remove_file(&temp);
                storage(error)
            })
        }
        None => match std::fs::remove_file(&current) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(storage(error)),
        },
    }
}

/// Remove staging folders and every generation not in `keep` and not named
/// by `current` that no backend holds a lease on. Runs only under the home
/// lock.
fn sweep(paths: &Paths, keep: &[Option<&str>]) {
    let current = paths.current_generation();
    let Ok(entries) = std::fs::read_dir(paths.engines()) else {
        return; // silent-ok: nothing to sweep yet
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let stale_staging = name.starts_with(STAGING_PREFIX) || name.starts_with(TRASH_PREFIX);
        let kept = keep.contains(&Some(name)) || current.as_deref() == Some(name);
        if !(stale_staging || (valid_generation(name) && !kept)) {
            continue;
        }
        let doomed = if stale_staging {
            entry.path()
        } else {
            // A generation some backend runs keeps its shared lease: skip it.
            let Some(held) = take_lease(&entry.path(), true) else {
                continue;
            };
            // Out of the startup namespace while the lease is still ours, so
            // a backend starting now cannot take a fresh lease on it.
            let trash = paths
                .engines()
                .join(format!("{TRASH_PREFIX}{}", uuid::Uuid::new_v4().simple()));
            let moved = std::fs::rename(entry.path(), &trash);
            drop(held);
            if let Err(error) = moved {
                tracing::debug!(%error, "computer-use old engine not moved aside");
                continue;
            }
            trash
        };
        if let Err(error) = std::fs::remove_dir_all(&doomed) {
            tracing::debug!(%error, "computer-use old engine not removed");
        }
    }
}

/// Unpack the release zip into `dest`: exactly one top-level `.app`, renamed
/// to [`ENGINE_APP`]. Every entry's name must stay inside the folder; links
/// and special files are refused; size and count are bounded. macOS
/// metadata (`__MACOSX/`) is skipped.
fn unpack(bytes: &[u8], dest: &Path) -> Result<(), &'static str> {
    let bad = |what: &str| {
        tracing::debug!(what, "computer-use release archive refused");
        say::BAD_ARCHIVE
    };
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|_zip| bad("not a zip"))?;
    if archive.len() > MAX_ENTRIES {
        return Err(bad("too many entries"));
    }
    let mut top: Option<std::ffi::OsString> = None;
    let mut written: u64 = 0;
    let mut targets = std::collections::HashSet::new();
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|_zip| bad("unreadable entry"))?;
        let Some(name) = entry.enclosed_name() else {
            return Err(bad("entry escapes the folder"));
        };
        let mut parts = name.components();
        let Some(std::path::Component::Normal(first)) = parts.next() else {
            return Err(bad("entry has no name"));
        };
        if first == "__MACOSX" {
            continue;
        }
        if !first.to_string_lossy().ends_with(".app") {
            return Err(bad("entry outside the app"));
        }
        match &top {
            None => top = Some(first.to_os_string()),
            Some(app) if app == first => {}
            Some(_) => return Err(bad("more than one app")),
        }
        let rest: PathBuf = parts.collect();
        let target = dest.join(ENGINE_APP).join(&rest);
        if entry.is_symlink() {
            return Err(bad("link"));
        }
        if !plain_kind(entry.unix_mode()) {
            return Err(bad("special file"));
        }
        if !targets.insert(rest.clone()) {
            return Err(bad("duplicate entry"));
        }
        if entry.is_dir() {
            std::fs::create_dir_all(&target).map_err(|_io| say::STORAGE)?;
            continue;
        }
        written = written.saturating_add(entry.size());
        if written > MAX_UNPACKED_BYTES {
            return Err(bad("too large"));
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|_io| say::STORAGE)?;
        }
        let mut data = Vec::new();
        (&mut entry)
            .take(MAX_UNPACKED_BYTES + 1)
            .read_to_end(&mut data)
            .map_err(|_io| bad("unreadable data"))?;
        if data.len() as u64 != entry.size() {
            return Err(bad("size mismatch"));
        }
        let mode = entry.unix_mode().unwrap_or(0o644);
        write_file(&target, &data, mode).map_err(|error| {
            tracing::debug!(%error, "computer-use engine file not written");
            say::STORAGE
        })?;
    }
    let engine = dest.join(ENGINE_APP).join(ENGINE_EXE);
    if top.is_none() || safe_executable(&engine).is_err() {
        return Err(say::NO_APP);
    }
    Ok(())
}

/// A zip entry's Unix type is a folder or a regular file (or not recorded):
/// never a device, pipe, socket or link.
fn plain_kind(mode: Option<u32>) -> bool {
    const S_IFMT: u32 = 0o170_000;
    matches!(
        mode.map_or(0, |mode| mode & S_IFMT),
        0 | 0o100_000 | 0o040_000
    )
}

#[cfg(unix)]
fn write_file(path: &Path, data: &[u8], mode: u32) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    // Executable bits only, never setuid/setgid/sticky or group/other write.
    let mode = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)?;
    file.write_all(data)
}

#[cfg(not(unix))]
fn write_file(path: &Path, data: &[u8], _mode: u32) -> std::io::Result<()> {
    std::fs::write(path, data)
}

/// `codesign --verify --strict` the staged app (a fixed host tool, no
/// network), on the blocking job's thread.
fn verify_signature(app: &Path) -> Result<(), &'static str> {
    let mut child = std::process::Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict"])
        .arg(app)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| {
            tracing::debug!(%error, "codesign not started");
            say::SIGNATURE
        })?;
    let deadline = std::time::Instant::now() + VERIFY_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                tracing::debug!(%status, "computer-use engine signature refused");
                return Err(say::SIGNATURE);
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) | Err(_) => {
                if let Err(error) = child.kill() {
                    tracing::debug!(%error, "codesign not stopped");
                }
                let _reaped = child.wait();
                return Err(say::SIGNATURE);
            }
        }
    }
}

#[async_trait]
impl ComputerUsePluginHost for HostComputerUsePlugin {
    fn status(&self) -> ComputerUsePluginStatus {
        self.compute_status()
    }

    async fn install(&self) -> Result<ComputerUsePluginStatus, String> {
        if !self.macos {
            return Err(say::UNSUPPORTED.to_string());
        }
        if self.built_in {
            return Ok(self.compute_status());
        }
        Ok(self.start(ComputerUsePluginAction::Install))
    }

    async fn remove(&self) -> Result<ComputerUsePluginStatus, String> {
        if self.built_in {
            return Err(say::BUILT_IN.to_string());
        }
        Ok(self.start(ComputerUsePluginAction::Remove))
    }
}

#[cfg(test)]
#[path = "plugin_tests.rs"]
mod tests;
