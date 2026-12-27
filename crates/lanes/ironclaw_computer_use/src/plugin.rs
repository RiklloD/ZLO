//! The Computer Use plugins: the engines ZLO offers (`descriptor`), one of
//! which the person installs into the ZLO data folder with one click. The
//! installed engine is attached to the running backend at once: no restart.
//!
//! Layout under `<ZLO_HOME>/plugins/computer-use/`:
//!
//! - `engines/<generation>/` — one unpacked engine package per install
//!   (`zlo-engine.json` at its root), never changed once in place.
//!   `<generation>` is `<engine>-<release>-<uuid>`;
//! - `current` — the generation in use, switched by an atomic rename;
//! - `.lock` — held while installing or removing;
//! - an install or removal deletes every generation but the current one.
//!
//! Install downloads the engine's pinned package for this platform through
//! the injected [`EngineDownloader`] (this lane holds no network path;
//! composition supplies one over the policy-checked egress), checks its
//! SHA-256, unpacks it in-process (nothing outside the folder, links only
//! relative and resolving inside it, bounded size), reads and
//! checks its manifest (`Engine::load`), verifies a macOS app's code
//! signature, and only then points `current` at it and attaches it. A crash
//! at any point leaves the previous generation in charge. Remove detaches the
//! engine (its sessions end) and clears `current`. An engine bundled into the
//! app or named by `COMPUTER_USE_ENGINE_DIR` is built in: never installed or
//! removed here.
//!
//! Update is Install of the engine in use when a newer release is on offer:
//! the shipped descriptor's, or a newer one its repository published since
//! (`crate::updates`), looked for when the Plugins page reads the status.

use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ironclaw_product_contracts::computer_use::{
    ComputerUseEngineOffer, ComputerUsePluginAction, ComputerUsePluginHost, ComputerUsePluginState,
    ComputerUsePluginStatus,
};
use sha2::{Digest, Sha256};

use crate::descriptor::{DEFAULT_ENGINE, EngineDescriptor, engine_descriptors};
use crate::engine::{Engine, EngineId, EnginePlatform, MANIFEST_FILE};
use crate::session::ComputerUse;
use crate::updates;

/// The plugin's folder under the ZLO data folder.
const PLUGIN_DIR: &str = "plugins/computer-use";
const ENGINES_DIR: &str = "engines";
const CURRENT_FILE: &str = "current";
const LOCK_FILE: &str = ".lock";
/// Staging folders are `.staging-<uuid>` inside [`ENGINES_DIR`].
const STAGING_PREFIX: &str = ".staging-";
/// Bounds from `ENGINE_PACKAGE.md`.
pub const MAX_ENGINE_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
const VERIFY_TIMEOUT: Duration = Duration::from_secs(120);

/// What failed, in words for the person: stable, with no paths, URLs or tool
/// output (those go to the debug log).
mod say {
    pub(super) const NO_HOME: &str = "This backend has no ZLO data folder to install into.";
    pub(super) const UNSAFE_DIR: &str = "The Computer Use plugin folder is not safe to use (a link, or writable by others). Remove ~/.zlo/plugins/computer-use and try again.";
    pub(super) const STORAGE: &str =
        "Could not write the Computer Use plugin folder. Check free disk space and try again.";
    pub(super) const LOCKED: &str =
        "Another ZLO backend is installing or removing Computer Use. Try again in a minute.";
    pub(super) const TOO_BIG: &str = "The download is larger than an engine package can be.";
    pub(super) const CHECKSUM: &str =
        "The download's checksum does not match the release. Try again.";
    pub(super) const BAD_ARCHIVE: &str =
        "The release archive is not a valid engine package (unexpected contents).";
    pub(super) const BAD_PACKAGE: &str =
        "The engine package does not work with this ZLO (its manifest was refused).";
    pub(super) const SIGNATURE: &str = "The engine's code signature does not check out.";
    pub(super) const UNSUPPORTED: &str = "Computer use has no engine for this computer yet.";
    pub(super) const NOT_HERE: &str = "That engine is not available for this computer.";
    pub(super) const UNKNOWN: &str = "ZLO does not offer that computer-use engine.";
    pub(super) const BUILT_IN: &str =
        "Computer use is built into this ZLO and cannot be changed here.";
    pub(super) const TURNED_OFF: &str =
        "Computer use is turned off on this backend (COMPUTER_USE_ENABLED=false).";
    pub(super) const REMOVED_ELSEWHERE: &str =
        "Installed, but another ZLO backend on this computer removed computer use right after.";
    pub(super) const SUPERSEDED: &str = "Installed, but another ZLO backend on this computer switched engines right after; that one is in use now.";
    pub(super) const DOWNLOAD: &str =
        "Could not download the engine. Check the internet connection and try again.";
}

/// Fetches a release asset's bytes: `url` is an `https` URL of an engine
/// descriptor, `hosts` the only hosts it may reach, the answer at most
/// `max_bytes` long. The error is a sentence the person can read.
#[async_trait]
pub trait EngineDownloader: Send + Sync {
    async fn download(
        &self,
        url: &str,
        hosts: &[String],
        max_bytes: u64,
    ) -> Result<Vec<u8>, String>;
}

/// The engine of `generation` under `zlo_home`, read and checked. `None`
/// when it is missing, unsafe or unreadable (an older package without a
/// manifest included).
pub(crate) fn open_generation(
    zlo_home: &Path,
    generation: &str,
    platform: EnginePlatform,
) -> Option<Engine> {
    if !valid_generation(generation) {
        return None;
    }
    let paths = Paths::new(zlo_home);
    let mut engine = paths.check_package(generation, platform).ok()?; // silent-ok: refused or swept; the debug log has why
    engine.generation = Some(generation.to_string());
    let stamped: Vec<_> = engine
        .tools
        .iter()
        .cloned()
        .map(|mut tool| {
            tool.generation = Some(generation.to_string());
            tool
        })
        .collect();
    engine.tools = stamped.into();
    Some(engine)
}

/// The generation `current` names under `zlo_home`, without opening it.
pub(crate) fn current_generation(zlo_home: &Path) -> Option<String> {
    Paths::new(zlo_home).current_generation()
}

/// [`current_generation`], or `None` when `current` could not be read for a
/// passing reason (no file handles left, a read error): that says nothing
/// about what is installed, so a follower keeps what it has. Missing, a
/// link, or not a well-formed generation all read as nothing installed.
pub(crate) fn read_current(zlo_home: &Path) -> Option<Option<String>> {
    Paths::new(zlo_home).read_current()
}

/// The plugin's folder under `zlo_home` for a small state file kept beside
/// the engines, created private and checked as an install checks it (no
/// link, this user's, nobody else can write it). An error is a sentence the
/// person can read.
pub(crate) fn state_folder(zlo_home: &Path) -> Result<PathBuf, &'static str> {
    let paths = Paths::new(zlo_home);
    paths.ensure_tree()?;
    Ok(paths.plugin())
}

/// Where a state file in the plugin's folder lives (nothing is checked or
/// created): for noticing that another backend rewrote it.
pub(crate) fn state_file_path(zlo_home: &Path, name: &str) -> PathBuf {
    Paths::new(zlo_home).plugin().join(name)
}

/// Open a state file in the plugin's folder for reading: `Ok(None)` when
/// neither it nor the folder exists yet; an error when a folder on the way
/// is not safe or the file cannot be opened (a link is refused).
pub(crate) fn open_state_file(
    zlo_home: &Path,
    name: &str,
) -> Result<Option<std::fs::File>, &'static str> {
    let paths = Paths::new(zlo_home);
    if std::fs::symlink_metadata(paths.plugin()).is_err() {
        return Ok(None);
    }
    paths.check_home()?;
    for dir in [paths.home.join("plugins"), paths.plugin()] {
        safe_dir(&dir)?;
    }
    match open_no_follow_io(&paths.plugin().join(name)) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(traced(&error, "state file unreadable", say::STORAGE)),
    }
}

/// Open (creating) `path` for locking, without following a final link.
pub(crate) fn open_lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    #[cfg(not(unix))]
    if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(std::io::Error::other("lock file is a link"));
    }
    options.open(path)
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
        let home =
            ironclaw_host_os::file::real_path(home).unwrap_or_else(|_missing| home.to_path_buf()); // silent-ok: a home that does not exist yet is created later and checked then
        Self { home }
    }

    fn plugin(&self) -> PathBuf {
        self.home.join(PLUGIN_DIR)
    }

    fn engines(&self) -> PathBuf {
        self.plugin().join(ENGINES_DIR)
    }

    /// The generation `current` names, if it is a well-formed one. Read only
    /// once the folders on the way are trusted, without following a link,
    /// from the opened file itself, and bounded.
    fn current_generation(&self) -> Option<String> {
        self.read_current().flatten()
    }

    /// See [`read_current`].
    fn read_current(&self) -> Option<Option<String>> {
        // An untrusted folder on the way names nothing.
        if self.check_tree().is_err() {
            return Some(None);
        }
        let passing = |error: std::io::Error| {
            tracing::debug!(%error, "computer-use current not read");
        };
        let file = match open_no_follow_io(&self.plugin().join(CURRENT_FILE)) {
            Ok(file) => file,
            Err(error) if names_nothing(&error) => return Some(None),
            Err(error) => {
                passing(error);
                return None;
            }
        };
        let meta = match file.metadata() {
            Ok(meta) => meta,
            Err(error) => {
                passing(error);
                return None;
            }
        };
        if !meta.is_file() {
            return Some(None);
        }
        let mut raw = String::new();
        if let Err(error) = file.take(257).read_to_string(&mut raw) {
            // Not UTF-8 is a malformed `current`, not a passing failure.
            if error.kind() == std::io::ErrorKind::InvalidData {
                return Some(None);
            }
            passing(error);
            return None;
        }
        if raw.len() > 256 {
            return Some(None);
        }
        let generation = raw.trim();
        Some(valid_generation(generation).then(|| generation.to_string()))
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

    /// The home is this user's and nobody else can write it.
    fn check_home(&self) -> Result<(), &'static str> {
        safe_dir(&self.home)
    }

    /// The package of `generation`, read and checked: every folder from the
    /// ZLO home down to its executable is a real folder of this user that
    /// nobody else can write, and the executable is a non-empty executable
    /// regular file of this user. Nobody but this user can swap anything on
    /// the way to it.
    fn check_package(
        &self,
        generation: &str,
        platform: EnginePlatform,
    ) -> Result<Engine, &'static str> {
        self.check_tree()?;
        let root = self.engines().join(generation);
        safe_dir(&root)?;
        let engine = Engine::load(&root, None, platform).map_err(|error| {
            tracing::debug!(%error, "computer-use installed engine refused");
            say::BAD_PACKAGE
        })?;
        let root = ironclaw_host_os::file::real_path(&root)
            .map_err(|error| traced(&error, "gone", say::UNSAFE_DIR))?;
        let exe = engine.executable();
        let rel = exe
            .strip_prefix(&root)
            .map_err(|error| traced(&error, "outside", say::UNSAFE_DIR))?;
        let mut dir = root.clone();
        let parts: Vec<_> = rel.components().collect();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            dir.push(part);
            safe_dir(&dir)?;
        }
        safe_executable(exe)?;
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
/// Open `path` for reading without following a final link; a link is
/// refused (see [`names_nothing`]).
fn open_no_follow_io(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags.bits() as i32)
            .open(path)
    }
    #[cfg(not(unix))]
    {
        let meta = std::fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "a link is never followed",
            ));
        }
        std::fs::File::open(path)
    }
}

/// An open refused because the file is missing or is a link: it names
/// nothing (any other failure is a passing one).
fn names_nothing(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    let link = error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error());
    #[cfg(not(unix))]
    let link = error.kind() == std::io::ErrorKind::InvalidInput;
    link || error.kind() == std::io::ErrorKind::NotFound
}

/// A generation is `<engine>-<release>-<id>`: letters, digits, `.`, `_`,
/// `-`; never hidden, never a path.
fn valid_generation(generation: &str) -> bool {
    !generation.is_empty()
        && generation.len() <= 128
        && !generation.starts_with('.')
        && generation
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The engine a generation folder belongs to, by its name.
fn generation_engine(generation: &str, engine: &EngineId) -> bool {
    generation
        .strip_prefix(engine.as_str())
        .is_some_and(|rest| rest.starts_with('-'))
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

/// A link, junction or other reparse point (Windows).
#[cfg(windows)]
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(all(not(unix), not(windows)))]
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Off Unix: a real folder, never a link or junction; ACLs are not read.
#[cfg(not(unix))]
fn safe_dir(dir: &Path) -> Result<(), &'static str> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() && !is_reparse_point(&meta) => Ok(()),
        _ => Err(say::UNSAFE_DIR),
    }
}

/// `file` is a non-empty, executable regular file of this user that nobody
/// else can write. `file` is canonical (links already resolved inside the
/// package).
#[cfg(unix)]
fn safe_executable(file: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(file)
        .map_err(|error| traced(&error, "missing", say::BAD_PACKAGE))?;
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
        Ok(meta) if meta.is_file() && meta.len() > 0 && !is_reparse_point(&meta) => Ok(()),
        _ => Err(say::BAD_PACKAGE),
    }
}

/// What the background job is doing, and how the last one ended.
#[derive(Debug, Default)]
struct Progress {
    busy: Option<(ComputerUsePluginAction, Option<EngineId>)>,
    last_error: Option<String>,
}

/// Newer releases found in the engines' own repositories, and when to look
/// again.
#[derive(Debug, Default)]
struct Releases {
    /// A release newer than the shipped one, per engine that has one.
    newer: Vec<EngineDescriptor>,
    /// No check before this.
    next_check: Option<Instant>,
    /// The check under way; it turns `true` once done.
    running: Option<tokio::sync::watch::Receiver<bool>>,
}

/// Everything a background job needs; immutable.
struct Job {
    paths: Option<Paths>,
    platform: Option<EnginePlatform>,
    downloader: Arc<dyn EngineDownloader>,
    /// `codesign --verify` a package's macOS app (off only for fake packages
    /// in tests).
    verify_signature: bool,
}

/// [`ComputerUsePluginHost`] for the machine the backend runs on.
pub struct HostComputerUsePlugin {
    job: Arc<Job>,
    progress: Arc<Mutex<Progress>>,
    host: Arc<ComputerUse>,
    /// The engines shipped with this ZLO (`engines/*.json`).
    offers: Vec<EngineDescriptor>,
    releases: Arc<Mutex<Releases>>,
    /// [`Self::replace_refused_engine`] has looked once in this process.
    replace_checked: AtomicBool,
}

impl HostComputerUsePlugin {
    /// For this host: `zlo_home` is the host-resolved ZLO data folder
    /// (`None` without a boot config: nothing can be installed) and `host`
    /// the computer-use host an installed engine is attached to.
    pub fn for_host(
        zlo_home: Option<PathBuf>,
        host: Arc<ComputerUse>,
        downloader: Arc<dyn EngineDownloader>,
    ) -> Self {
        Self::build(
            zlo_home,
            host,
            downloader,
            true,
            engine_descriptors().to_vec(),
        )
    }

    fn build(
        zlo_home: Option<PathBuf>,
        host: Arc<ComputerUse>,
        downloader: Arc<dyn EngineDownloader>,
        verify_signature: bool,
        offers: Vec<EngineDescriptor>,
    ) -> Self {
        Self {
            job: Arc::new(Job {
                paths: zlo_home.as_deref().map(Paths::new),
                platform: host.platform(),
                downloader,
                verify_signature,
            }),
            progress: Arc::new(Mutex::new(Progress::default())),
            host,
            offers,
            releases: Arc::new(Mutex::new(Releases::default())),
            replace_checked: AtomicBool::new(false),
        }
    }

    /// On Fedora, an installed engine this desktop refuses (Cua Driver on
    /// GNOME 50+ Wayland, whose Shell helper disables itself there) is
    /// replaced with the default engine, Open Computer Use, which needs no
    /// helper: no login or reinstall would make the old one work. Looks
    /// once per process; a failed switch is left to the Plugins page.
    pub async fn replace_refused_engine(&self) {
        if self.replace_checked.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(platform) = self.job.platform else {
            return;
        };
        if platform.is_macos() || self.host.built_in() || self.host.turned_off() {
            return;
        }
        let Some(engine) = self.host.attached() else {
            return;
        };
        let Some(target) = self.default_offer() else {
            return;
        };
        if engine.id() == &target.engine || target.asset(Some(platform)).is_none() {
            return;
        }
        let root = engine.root.clone();
        let refused = tokio::task::spawn_blocking(move || {
            crate::desktop::host_is_fedora()
                && crate::desktop::engine_helper_refused(
                    crate::desktop::Session::current(),
                    &root,
                    &crate::desktop::run_bounded,
                )
        })
        .await;
        match refused {
            Ok(true) => {
                tracing::debug!(
                    from = %engine.id(),
                    to = %target.engine,
                    "computer-use engine refused by this GNOME Shell; switching"
                );
                self.start(ComputerUsePluginAction::Install, Some(target));
            }
            Ok(false) => {}
            Err(error) => tracing::debug!(%error, "computer-use engine check not run"),
        }
    }

    fn releases(&self) -> std::sync::MutexGuard<'_, Releases> {
        self.releases.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The engines on offer now, in the shipped order: each one's newest
    /// release known here.
    fn offers_now(&self) -> Vec<EngineDescriptor> {
        let releases = self.releases();
        self.offers
            .iter()
            .map(|shipped| {
                releases
                    .newer
                    .iter()
                    .find(|newer| newer.engine == shipped.engine)
                    .unwrap_or(shipped)
                    .clone()
            })
            .collect()
    }

    fn offer(&self, engine: &EngineId) -> Option<EngineDescriptor> {
        self.offers_now()
            .into_iter()
            .find(|descriptor| descriptor.engine == *engine)
    }

    fn default_offer(&self) -> Option<EngineDescriptor> {
        let offers = self.offers_now();
        let default = EngineId::new(DEFAULT_ENGINE).ok();
        offers
            .iter()
            .find(|descriptor| Some(&descriptor.engine) == default.as_ref())
            .or_else(|| offers.first())
            .cloned()
    }

    /// Look for newer releases in the engines' repositories, at most once an
    /// hour (ten minutes after a failed read), waiting a few seconds for the
    /// answer; a slower check finishes in the background and the next status
    /// read shows what it found. Never a failure: without an answer the
    /// releases known already stay on offer.
    async fn check_releases(&self) {
        if self.job.platform.is_none() || self.host.built_in() || self.host.turned_off() {
            return;
        }
        let mut done = {
            let mut releases = self.releases();
            match &releases.running {
                Some(running) => running.clone(),
                None if releases
                    .next_check
                    .is_some_and(|next| Instant::now() < next) =>
                {
                    return;
                }
                None => {
                    let (tx, rx) = tokio::sync::watch::channel(false);
                    releases.running = Some(rx.clone());
                    let downloader = Arc::clone(&self.job.downloader);
                    let shipped = self.offers.clone();
                    let state = Arc::clone(&self.releases);
                    tokio::spawn(async move {
                        let mut read = Vec::with_capacity(shipped.len());
                        for descriptor in &shipped {
                            read.push(updates::read_latest(downloader.as_ref(), descriptor).await);
                        }
                        let mut releases = state.lock().unwrap_or_else(PoisonError::into_inner);
                        let mut complete = true;
                        for (descriptor, result) in shipped.iter().zip(read) {
                            match result {
                                Ok(found) => {
                                    releases.newer.retain(|d| d.engine != descriptor.engine);
                                    releases.newer.extend(found);
                                }
                                // A failed read keeps what an earlier check found.
                                Err(error) => {
                                    complete = false;
                                    tracing::debug!(
                                        engine = %descriptor.engine,
                                        %error,
                                        "computer-use engine release check failed"
                                    );
                                }
                            }
                        }
                        let wait = if complete {
                            updates::CHECK_EVERY
                        } else {
                            updates::RETRY_AFTER
                        };
                        releases.next_check = Some(Instant::now() + wait);
                        releases.running = None;
                        drop(releases);
                        tx.send_replace(true);
                    });
                    rx
                }
            }
        };
        let waited = tokio::time::timeout(updates::CHECK_WAIT, done.wait_for(|done| *done)).await;
        if let Err(elapsed) = waited {
            tracing::debug!(%elapsed, "computer-use engine release check still running");
        }
    }

    fn progress(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn compute_status(&self) -> ComputerUsePluginStatus {
        // Progress first: a job changes the disk before it reports done, so a
        // job not busy here has finished with the disk read below.
        let (busy, last_error) = {
            let progress = self.progress();
            (progress.busy.clone(), progress.last_error.clone())
        };
        // Another backend sharing this home may have switched engines.
        self.host.refresh_from_disk();
        let platform = self.job.platform;
        let current = self.job.paths.as_ref().and_then(Paths::current_generation);
        let attached = self.host.attached();
        let state = if platform.is_none() {
            ComputerUsePluginState::Unsupported
        } else if self.host.built_in() {
            ComputerUsePluginState::BuiltIn
        } else if attached.is_some() {
            ComputerUsePluginState::Installed
        } else {
            ComputerUsePluginState::NotInstalled
        };
        let offers = self.offers_now();
        let engines: Vec<ComputerUseEngineOffer> = offers
            .iter()
            .map(|descriptor| {
                let running = attached
                    .as_ref()
                    .filter(|engine| engine.id() == &descriptor.engine);
                ComputerUseEngineOffer {
                    engine: descriptor.engine.to_string(),
                    name: descriptor.name.clone(),
                    summary: descriptor.summary.clone(),
                    release: descriptor.release.clone(),
                    source: descriptor.source.clone(),
                    available: descriptor.asset(platform).is_some(),
                    installed: running.is_some()
                        || current.as_deref().is_some_and(|generation| {
                            generation_engine(generation, &descriptor.engine)
                        }),
                    version: running.map(|engine| engine.version().to_string()),
                    update_available: running.is_some_and(|engine| {
                        engine.generation.as_deref().is_some_and(|generation| {
                            !generation_is_release(generation, descriptor)
                        })
                    }),
                }
            })
            .collect();
        let shown = attached
            .as_ref()
            .and_then(|engine| self.offer(engine.id()))
            .or_else(|| self.default_offer());
        let shown = shown.as_ref();
        ComputerUsePluginStatus {
            state,
            active: attached.is_some(),
            restart_needed: false,
            turned_off: self.host.turned_off(),
            busy: busy.as_ref().map(|(action, _)| *action),
            busy_engine: busy.and_then(|(_, engine)| engine.map(|engine| engine.to_string())),
            last_error,
            release: shown.map(|d| d.release.clone()).unwrap_or_default(),
            source: shown.map(|d| d.source.clone()).unwrap_or_default(),
            engine: attached.as_ref().map(|engine| engine.id().to_string()),
            engine_name: attached.as_ref().map(|engine| engine.name().to_string()),
            engines,
        }
    }

    /// Start `action` in the background unless one is running.
    fn start(
        &self,
        action: ComputerUsePluginAction,
        engine: Option<EngineDescriptor>,
    ) -> ComputerUsePluginStatus {
        {
            let mut progress = self.progress();
            if progress.busy.is_some() {
                drop(progress);
                return self.compute_status();
            }
            progress.busy = Some((action, engine.as_ref().map(|d| d.engine.clone())));
            progress.last_error = None;
        }
        let job = Arc::clone(&self.job);
        let progress = Arc::clone(&self.progress);
        let host = Arc::clone(&self.host);
        tokio::spawn(async move {
            let result = match (action, engine) {
                (ComputerUsePluginAction::Install, Some(descriptor)) => {
                    Job::install(job, &host, Arc::new(descriptor)).await
                }
                (ComputerUsePluginAction::Install, None) => Err(say::UNKNOWN),
                (ComputerUsePluginAction::Remove, _) => Job::remove(job, &host).await,
            };
            let mut progress = progress.lock().unwrap_or_else(PoisonError::into_inner);
            progress.busy = None;
            progress.last_error = result.err().map(str::to_string);
        });
        self.compute_status()
    }
}

/// `generation` came from `descriptor`'s current release.
fn generation_is_release(generation: &str, descriptor: &EngineDescriptor) -> bool {
    generation
        .strip_prefix(descriptor.engine.as_str())
        .and_then(|rest| rest.strip_prefix('-'))
        .and_then(|rest| rest.strip_prefix(descriptor.release.as_str()))
        .is_some_and(|rest| rest.starts_with('-'))
}

/// The home lock, held for the life of the value.
struct HomeLock {
    _file: std::fs::File,
}

fn lock_home(plugin_dir: &Path) -> Result<HomeLock, &'static str> {
    let file = open_lock_file(&plugin_dir.join(LOCK_FILE)).map_err(|error| {
        tracing::debug!(%error, "computer-use plugin lock not opened");
        say::STORAGE
    })?;
    file.try_lock().map_err(|error| {
        tracing::debug!(%error, "computer-use plugin lock held elsewhere");
        say::LOCKED
    })?;
    Ok(HomeLock { _file: file })
}

impl Job {
    fn paths(&self) -> Result<&Paths, &'static str> {
        self.paths.as_ref().ok_or(say::NO_HOME)
    }

    fn platform(&self) -> Result<EnginePlatform, &'static str> {
        self.platform.ok_or(say::UNSUPPORTED)
    }

    /// Run `work` on a blocking thread. Once started it runs to its end, so a
    /// lock it takes is held until every disk change is done, even when the
    /// task awaiting it is dropped.
    async fn blocking<T: Send + 'static>(
        job: Arc<Self>,
        work: impl FnOnce(&Self) -> Result<T, &'static str> + Send + 'static,
    ) -> Result<T, &'static str> {
        tokio::task::spawn_blocking(move || work(&job))
            .await
            .map_err(|error| traced(&error, "join", say::STORAGE))?
    }

    /// Download and check (async, nothing on disk), then unpack, verify and
    /// commit in one blocking job under the home lock, then attach.
    async fn install(
        job: Arc<Self>,
        host: &ComputerUse,
        descriptor: Arc<EngineDescriptor>,
    ) -> Result<(), &'static str> {
        let platform = job.platform()?;
        let asset = descriptor.asset(Some(platform)).ok_or(say::NOT_HERE)?;
        // Fail fast, before downloading: an unsafe folder or another backend
        // at work. The real lock is taken again for the disk changes below.
        Self::blocking(Arc::clone(&job), Self::precheck).await?;
        let bytes = job
            .downloader
            .download(&asset.url, &descriptor.hosts, MAX_ENGINE_DOWNLOAD_BYTES)
            .await
            .map_err(|error| {
                tracing::debug!(%error, "computer-use engine download failed");
                say::DOWNLOAD
            })?;
        if bytes.len() as u64 > MAX_ENGINE_DOWNLOAD_BYTES {
            return Err(say::TOO_BIG);
        }
        if hex::encode(Sha256::digest(&bytes)) != asset.sha256 {
            return Err(say::CHECKSUM);
        }
        let generation = Self::blocking(Arc::clone(&job), move |job| {
            job.install_unpacked(&descriptor, platform, &bytes)
        })
        .await?;
        // Publish it the one way every engine change is published: follow
        // `current` (which now names it); the sessions of the engine it
        // replaces are retired.
        host.refresh_from_disk();
        let attached = host.attached().and_then(|engine| engine.generation.clone());
        if attached.as_deref() != Some(generation.as_str()) {
            let current = job.paths().ok().and_then(Paths::current_generation);
            // Current here but would not load; or, committed, then removed or
            // replaced by another backend.
            return Err(match current {
                Some(current) if current == generation => say::BAD_PACKAGE,
                Some(_) => say::SUPERSEDED,
                None => say::REMOVED_ELSEWHERE,
            });
        }
        // On GNOME Wayland, the engine's Shell helper (once per person;
        // GNOME Shell loads it at the next login, which readiness reports).
        if !platform.is_macos()
            && let Some(engine) = host.attached()
            && let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from)
        {
            let root = engine.root.clone();
            let helper = tokio::task::spawn_blocking(move || {
                crate::desktop::install_helper(
                    crate::desktop::Session::current(),
                    &home,
                    &root,
                    &crate::desktop::run_bounded,
                )
            })
            .await;
            match helper {
                Ok(outcome) => tracing::debug!(?outcome, "computer-use Wayland helper"),
                Err(error) => tracing::debug!(%error, "computer-use Wayland helper not run"),
            }
        }
        // Reclaim the replaced engine's folder now rather than on the next
        // install.
        let swept = Self::blocking(job, |job| {
            let paths = job.paths()?;
            let _lock = lock_home(&paths.plugin())?;
            sweep(paths);
            Ok(())
        })
        .await;
        if let Err(error) = swept {
            tracing::debug!(error, "computer-use sweep after install skipped");
        }
        Ok(())
    }

    fn precheck(&self) -> Result<(), &'static str> {
        let paths = self.paths()?;
        paths.ensure_tree()?;
        lock_home(&paths.plugin()).map(drop)
    }

    /// The new generation's name, once `current` names it.
    fn install_unpacked(
        &self,
        descriptor: &EngineDescriptor,
        platform: EnginePlatform,
        bytes: &[u8],
    ) -> Result<String, &'static str> {
        let paths = self.paths()?;
        paths.ensure_tree()?;
        let _lock = lock_home(&paths.plugin())?;
        sweep(paths);
        let generation = format!(
            "{}-{}-{}",
            descriptor.engine,
            descriptor.release,
            uuid::Uuid::new_v4().simple()
        );
        let staging = paths
            .engines()
            .join(format!("{STAGING_PREFIX}{}", uuid::Uuid::new_v4().simple()));
        create_private_dir(&staging).map_err(|error| {
            tracing::debug!(%error, "computer-use staging folder not created");
            say::STORAGE
        })?;
        let result = unpack(bytes, &staging)
            .and_then(|()| self.verify(&staging, &descriptor.engine, platform))
            .and_then(|()| commit(paths, &staging, &generation, platform));
        if result.is_err()
            && let Err(error) = std::fs::remove_dir_all(&staging)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::debug!(%error, "computer-use staging folder left behind");
        }
        result.map(|()| generation)
    }

    /// The staged package is the engine asked for, built for this platform,
    /// and (on macOS) its app's signature checks out.
    fn verify(
        &self,
        staging: &Path,
        engine: &EngineId,
        platform: EnginePlatform,
    ) -> Result<(), &'static str> {
        let staged = Engine::load(staging, Some(engine), platform).map_err(|error| {
            tracing::debug!(%error, "computer-use downloaded package refused");
            say::BAD_PACKAGE
        })?;
        safe_executable(staged.executable())
            .map_err(|error| traced(&error, "refused", say::BAD_PACKAGE))?;
        if self.verify_signature
            && platform.is_macos()
            && let Some(app) = &staged.macos_app
        {
            verify_signature(app)?;
        }
        Ok(())
    }

    async fn remove(job: Arc<Self>, host: &ComputerUse) -> Result<(), &'static str> {
        // `current` goes first, so nothing following `current` can attach
        // the engine again; following it then detaches the engine here and
        // retires its sessions, and the sweep reclaims the folder.
        let cleared = Self::blocking(Arc::clone(&job), |job| {
            let paths = job.paths()?;
            if std::fs::symlink_metadata(paths.plugin()).is_err() {
                return Ok(false);
            }
            paths.check_tree()?;
            let _lock = lock_home(&paths.plugin())?;
            write_current(paths, None)?;
            Ok(true)
        })
        .await?;
        host.refresh_from_disk();
        if cleared {
            // Done already: reclaiming the folder now is a bonus (another
            // backend may hold the lock; the next install or removal sweeps).
            let swept = Self::blocking(job, |job| {
                let paths = job.paths()?;
                let _lock = lock_home(&paths.plugin())?;
                sweep(paths);
                Ok(())
            })
            .await;
            if let Err(error) = swept {
                tracing::debug!(error, "computer-use sweep after removal skipped");
            }
        }
        Ok(())
    }
}

/// Move the verified staging folder in as `generation`, check it again in
/// place, switch `current` to it, and drop generations nothing uses.
fn commit(
    paths: &Paths,
    staging: &Path,
    generation: &str,
    platform: EnginePlatform,
) -> Result<(), &'static str> {
    let folder = paths.engines().join(generation);
    std::fs::rename(staging, &folder).map_err(|error| {
        tracing::debug!(%error, "computer-use engine not moved into place");
        say::STORAGE
    })?;
    // Checked in place before `current` names it, or the backend would be
    // left without an engine.
    let placed = paths
        .check_package(generation, platform)
        .and_then(|_engine| write_current(paths, Some(generation)));
    if let Err(error) = placed {
        if let Err(cleanup) = std::fs::remove_dir_all(&folder) {
            tracing::debug!(%cleanup, "computer-use refused generation left behind");
        }
        return Err(error);
    }
    sweep(paths);
    Ok(())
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

/// Remove staging folders and every generation not named by `current`.
/// Runs only under the home lock.
fn sweep(paths: &Paths) {
    let current = paths.current_generation();
    let Ok(entries) = std::fs::read_dir(paths.engines()) else {
        return; // silent-ok: nothing to sweep yet
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let staging = name.starts_with(STAGING_PREFIX);
        let kept = current.as_deref() == Some(name);
        if !(staging || (valid_generation(name) && !kept)) {
            continue;
        }
        if let Err(error) = std::fs::remove_dir_all(entry.path()) {
            tracing::debug!(%error, "computer-use old engine not removed");
        }
    }
}

/// The public answer for a failed step, with its cause kept in the debug
/// log (the answer never carries paths or OS errors).
fn traced(error: &dyn std::fmt::Display, step: &str, answer: &'static str) -> &'static str {
    tracing::debug!(%error, step, "computer-use plugin step failed");
    answer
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

    async fn install(&self, engine: Option<&str>) -> Result<ComputerUsePluginStatus, String> {
        if self.job.platform.is_none() {
            return Err(say::UNSUPPORTED.to_string());
        }
        if self.host.built_in() {
            return Err(say::BUILT_IN.to_string());
        }
        if self.host.turned_off() {
            return Err(say::TURNED_OFF.to_string());
        }
        let descriptor = match engine {
            Some(raw) => EngineId::new(raw).ok().and_then(|id| self.offer(&id)),
            None => self.default_offer(),
        }
        .ok_or_else(|| say::UNKNOWN.to_string())?;
        if descriptor.asset(self.job.platform).is_none() {
            return Err(say::NOT_HERE.to_string());
        }
        Ok(self.start(ComputerUsePluginAction::Install, Some(descriptor)))
    }

    async fn check_for_updates(&self) {
        self.replace_refused_engine().await;
        self.check_releases().await;
    }

    async fn remove(&self) -> Result<ComputerUsePluginStatus, String> {
        if self.host.built_in() {
            return Err(say::BUILT_IN.to_string());
        }
        Ok(self.start(ComputerUsePluginAction::Remove, None))
    }
}

mod unpack;
use unpack::unpack;
#[cfg(all(test, unix))]
use unpack::{link_stays_inside, plain_kind};

#[cfg(test)]
#[path = "plugin_tests.rs"]
#[cfg_attr(
    windows,
    allow(
        dead_code,
        unused_imports,
        reason = "the engines most of these tests start are shell scripts, which Windows does not run"
    )
)]
mod tests;
