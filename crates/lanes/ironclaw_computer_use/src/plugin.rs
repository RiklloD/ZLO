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
//! - `.lock` — held by whichever backend installs or removes, so two
//!   backends sharing a home never race;
//! - `engines/<generation>/.lease` — every backend holds a shared lock on the
//!   generation it runs for as long as it runs it; a generation is deleted
//!   only once its lease can be taken exclusively, so no backend ever loses
//!   the engine it runs.
//!
//! Install downloads the engine's pinned package for this platform through
//! the injected [`EngineDownloader`] (this lane holds no network path;
//! composition supplies one over the policy-checked egress), checks its
//! SHA-256, unpacks it in-process with every entry checked (nothing outside
//! the folder, links only relative and inside it, bounded size), reads and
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
const LEASE_FILE: &str = ".lease";
/// Staging folders are `.staging-<uuid>` inside [`ENGINES_DIR`].
const STAGING_PREFIX: &str = ".staging-";
/// A generation being deleted is first renamed to `.trash-<uuid>`, so a
/// backend starting up can never take a lease on it.
const TRASH_PREFIX: &str = ".trash-";
/// Bounds from `ENGINE_PACKAGE.md`.
pub const MAX_ENGINE_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 20_000;
const MAX_LINK_TARGET_BYTES: u64 = 1024;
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

/// A backend's shared hold on the generation it runs: while it lives, no
/// sweep deletes that generation.
#[derive(Debug)]
pub(crate) struct EngineLease {
    _file: std::fs::File,
}

/// The engine of `generation` under `zlo_home`, read, checked and leased
/// for the backend that will run it. `None` when it is missing, unsafe or
/// unreadable (an older package without a manifest included), or a sweep is
/// deleting it right now.
pub(crate) fn open_generation(
    zlo_home: &Path,
    generation: &str,
    platform: EnginePlatform,
) -> Option<Engine> {
    if !valid_generation(generation) {
        return None;
    }
    let paths = Paths::new(zlo_home);
    // A sweep renames a generation away while it holds the exclusive lease,
    // so a lease taken here is on a generation still in place; checked
    // under it.
    paths.check_package(generation, platform).ok()?; // silent-ok: refused or swept; the debug log has why
    let lease = take_lease(&paths.engines().join(generation), false)?;
    let mut engine = paths.check_package(generation, platform).ok()?; // silent-ok: as above
    engine.generation = Some(generation.to_string());
    engine.lease = Some(lease);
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

/// `dir` lies inside the plugin's managed folder under `zlo_home`, by what
/// it resolves to or by where its own name sits (a link in the managed
/// folder pointing elsewhere is reached through that folder), compared
/// canonically so no alias slips past.
pub(crate) fn is_managed(zlo_home: &Path, dir: &Path) -> bool {
    let plugin = canonical_lenient(&Paths::new(zlo_home).plugin());
    let by_name = match (dir.parent(), dir.file_name()) {
        (Some(parent), Some(name)) => canonical_lenient(parent).join(name),
        _ => dir.to_path_buf(),
    };
    canonical_lenient(dir).starts_with(&plugin) || by_name.starts_with(&plugin)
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

/// Open (creating) `path` for locking, without following a final link.
fn open_lock_file(path: &Path) -> std::io::Result<std::fs::File> {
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

/// Open `folder`'s lease and lock it, shared (a running backend) or
/// exclusive (a sweep), without waiting. `None` when it is held the other
/// way (or cannot be opened).
fn take_lease(folder: &Path, exclusive: bool) -> Option<EngineLease> {
    let file = open_lock_file(&folder.join(LEASE_FILE)).ok()?; // silent-ok: an unopenable lease means no hold; the caller treats it as unavailable
    let locked = if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    };
    locked.ok()?; // silent-ok: held the other way
    Some(EngineLease { _file: file })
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

    /// The home is this user's and nobody else can write it, and no folder
    /// above it lets anyone but this user or root replace it.
    fn check_home(&self) -> Result<(), &'static str> {
        trusted_ancestry(&self.home)?;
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
        let root = std::fs::canonicalize(&root)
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

/// Off Unix: a real folder, never a link or junction. Who may write it is
/// left to the profile folder it must sit in (see [`trusted_ancestry`]),
/// which Windows keeps private to its user by default; ACLs are not read.
#[cfg(not(unix))]
fn safe_dir(dir: &Path) -> Result<(), &'static str> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() && !is_reparse_point(&meta) => Ok(()),
        _ => Err(say::UNSAFE_DIR),
    }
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
        let meta = std::fs::symlink_metadata(dir)
            .map_err(|error| traced(&error, "unreadable", say::UNSAFE_DIR))?;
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

/// Off Unix the ZLO home must sit inside this user's profile folder
/// (`USERPROFILE`), with no link or junction between the two: a home a
/// shared folder could reach would let another account swap installed code.
#[cfg(not(unix))]
fn trusted_ancestry(path: &Path) -> Result<(), &'static str> {
    let profile = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .and_then(|profile| std::fs::canonicalize(profile).ok())
        .ok_or(say::UNSAFE_DIR)?;
    if !path.starts_with(&profile) {
        tracing::debug!(path = %path.display(), "computer-use home is outside the profile");
        return Err(say::UNSAFE_DIR);
    }
    for dir in path.ancestors().skip(1) {
        if !dir.starts_with(&profile) {
            break;
        }
        let meta = std::fs::symlink_metadata(dir)
            .map_err(|error| traced(&error, "unreadable", say::UNSAFE_DIR))?;
        if !meta.is_dir() || is_reparse_point(&meta) {
            return Err(say::UNSAFE_DIR);
        }
    }
    Ok(())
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
                            read.push(read_latest(downloader.as_ref(), descriptor).await);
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

/// `shipped`'s newest release as its repository publishes it: `Ok(None)`
/// when that is no newer than the shipped one. The error is for the debug
/// log.
async fn read_latest(
    downloader: &dyn EngineDownloader,
    shipped: &EngineDescriptor,
) -> Result<Option<EngineDescriptor>, String> {
    let url = updates::latest_url(shipped);
    let download = downloader.download(&url, &shipped.hosts, updates::MAX_DESCRIPTOR_BYTES);
    let raw = tokio::time::timeout(updates::FETCH_TIMEOUT, download)
        .await
        .map_err(|elapsed| elapsed.to_string())??;
    updates::adopt(shipped, &raw)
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
        // `current` (which now names it). Its lease is taken there, and the
        // sessions of the engine it replaces are retired.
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
        // The engine replaced is no longer held here (unless a session still
        // runs it): reclaim its folder now rather than on the next install.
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
        // `current` goes first, so nothing (another call following `current`,
        // another backend) can attach the engine again; following it then
        // detaches the engine here and retires its sessions, so this
        // backend's lease goes and the sweep reclaims the folder now rather
        // than on the next install.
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
                // An engine another backend runs stays until it lets go.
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
    // The generation must be one a backend can lease before `current` names
    // it, or every backend would be left without an engine.
    let placed = paths
        .check_package(generation, platform)
        .and_then(|_engine| take_lease(&folder, false).ok_or(say::BAD_PACKAGE))
        .and_then(|_lease| write_current(paths, Some(generation)));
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

/// Remove staging folders and every generation not named by `current` that
/// no backend holds a lease on. Runs only under the home lock.
fn sweep(paths: &Paths) {
    let current = paths.current_generation();
    let Ok(entries) = std::fs::read_dir(paths.engines()) else {
        return; // silent-ok: nothing to sweep yet
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let stale_staging = name.starts_with(STAGING_PREFIX) || name.starts_with(TRASH_PREFIX);
        let kept = current.as_deref() == Some(name);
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

/// What one zip entry becomes.
enum EntryKind {
    Dir,
    File,
    Link(PathBuf),
}

/// `path` folded for comparison the way a case-insensitive filesystem
/// (macOS, Windows) compares names.
fn folded(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// The public answer for a failed step, with its cause kept in the debug
/// log (the answer never carries paths or OS errors).
fn traced(error: &dyn std::fmt::Display, step: &str, answer: &'static str) -> &'static str {
    tracing::debug!(%error, step, "computer-use plugin step failed");
    answer
}

/// Unpack the package zip into `dest`, in passes:
///
/// 1. read every entry's name and kind: each must stay inside the folder
///    (no `..`, no absolute path), be unique even case-insensitively, not be
///    or sit under the reserved `.lease`, and not be a device or pipe; a
///    link must be relative and stay inside lexically. No entry may sit
///    under a link (also case-insensitively), so nothing is ever written
///    through one;
/// 2. folders and files are written (no link exists yet);
/// 3. links are made;
/// 4. every link is resolved for real and must land inside the folder, so a
///    chain of links cannot climb out either.
///
/// Size and count are bounded; macOS metadata (`__MACOSX/`) is skipped. The
/// manifest must be at the root.
fn unpack(bytes: &[u8], dest: &Path) -> Result<(), &'static str> {
    let bad = |what: &str| {
        tracing::debug!(what, "computer-use release archive refused");
        say::BAD_ARCHIVE
    };
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|error| traced(&error, "zip", bad("not a zip")))?;
    if archive.len() > MAX_ENTRIES {
        return Err(bad("too many entries"));
    }
    // Pass 1: names and kinds.
    let mut entries: Vec<(usize, PathBuf, EntryKind)> = Vec::new();
    let mut names = std::collections::HashSet::new();
    let mut links = std::collections::HashSet::new();
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| traced(&error, "zip", bad("unreadable entry")))?;
        let Some(name) = entry.enclosed_name() else {
            return Err(bad("entry escapes the folder"));
        };
        let Some(Component::Normal(first)) = name.components().next() else {
            return Err(bad("entry has no name"));
        };
        if first == "__MACOSX" {
            continue;
        }
        if first.to_string_lossy().eq_ignore_ascii_case(LEASE_FILE) {
            return Err(bad("reserved name"));
        }
        if !names.insert(folded(&name)) {
            return Err(bad("duplicate entry"));
        }
        let kind = if entry.is_symlink() {
            let mut raw = Vec::new();
            (&mut entry)
                .take(MAX_LINK_TARGET_BYTES + 1)
                .read_to_end(&mut raw)
                .map_err(|error| traced(&error, "io", bad("unreadable link")))?;
            let target = PathBuf::from(
                String::from_utf8(raw)
                    .map_err(|error| traced(&error, "utf8", bad("link not text")))?,
            );
            if !link_stays_inside(&name, &target) {
                return Err(bad("link leaves the folder"));
            }
            links.insert(folded(&name));
            EntryKind::Link(target)
        } else if !plain_kind(entry.unix_mode()) {
            return Err(bad("special file"));
        } else if entry.is_dir() {
            EntryKind::Dir
        } else {
            EntryKind::File
        };
        entries.push((index, name, kind));
    }
    for (_, name, _) in &entries {
        if name
            .ancestors()
            .skip(1)
            .any(|ancestor| links.contains(&folded(ancestor)))
        {
            return Err(bad("entry under a link"));
        }
    }
    // Pass 2: folders and files.
    let mut written: u64 = 0;
    for (index, name, kind) in &entries {
        let target = dest.join(name);
        match kind {
            EntryKind::Link(_) => continue,
            EntryKind::Dir => {
                std::fs::create_dir_all(&target)
                    .map_err(|error| traced(&error, "io", say::STORAGE))?;
                continue;
            }
            EntryKind::File => {}
        }
        let mut entry = archive
            .by_index(*index)
            .map_err(|error| traced(&error, "zip", bad("unreadable entry")))?;
        written = written.saturating_add(entry.size());
        if written > MAX_UNPACKED_BYTES {
            return Err(bad("too large"));
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| traced(&error, "io", say::STORAGE))?;
        }
        let mut data = Vec::new();
        (&mut entry)
            .take(MAX_UNPACKED_BYTES + 1)
            .read_to_end(&mut data)
            .map_err(|error| traced(&error, "io", bad("unreadable data")))?;
        if data.len() as u64 != entry.size() {
            return Err(bad("size mismatch"));
        }
        let mode = entry.unix_mode().unwrap_or(0o644);
        write_file(&target, &data, mode).map_err(|error| {
            tracing::debug!(%error, "computer-use engine file not written");
            say::STORAGE
        })?;
    }
    // Pass 3: links. Every link's parent folders are made while no link
    // exists yet, and each link is made only when every folder on the way
    // to it is a real folder: a name an earlier link aliases (another case,
    // another Unicode spelling of it) cannot carry a link out.
    for (_, name, kind) in &entries {
        if matches!(kind, EntryKind::Link(_))
            && let Some(parent) = dest.join(name).parent()
        {
            std::fs::create_dir_all(parent).map_err(|error| traced(&error, "io", say::STORAGE))?;
        }
    }
    for (_, name, kind) in &entries {
        let EntryKind::Link(target) = kind else {
            continue;
        };
        let mut folder = dest.to_path_buf();
        let parents: Vec<_> = name.components().collect();
        for part in parents.iter().take(parents.len().saturating_sub(1)) {
            folder.push(part);
            let real = std::fs::symlink_metadata(&folder)
                .is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink());
            if !real {
                return Err(bad("link under a link"));
            }
        }
        let link = dest.join(name);
        make_link(target, &link).map_err(|error| {
            tracing::debug!(%error, "computer-use package link not made");
            bad("link")
        })?;
    }
    // Pass 4: every link resolves inside the folder (a dangling one fails).
    let root = std::fs::canonicalize(dest).map_err(|error| traced(&error, "io", say::STORAGE))?;
    for (_, name, kind) in &entries {
        if matches!(kind, EntryKind::Link(_)) {
            let resolved = std::fs::canonicalize(dest.join(name))
                .map_err(|error| traced(&error, "io", bad("dangling link")))?;
            if !resolved.starts_with(&root) {
                return Err(bad("link resolves outside the folder"));
            }
        }
    }
    let manifest = std::fs::symlink_metadata(dest.join(MANIFEST_FILE));
    if !manifest.is_ok_and(|meta| meta.is_file()) {
        return Err(bad("no manifest at the root"));
    }
    Ok(())
}

/// A link at `name` (relative to the package root) pointing at `target`
/// stays inside the package: `target` is relative, and walking it from the
/// link's folder never climbs above the root.
fn link_stays_inside(name: &Path, target: &Path) -> bool {
    let mut depth: usize = name.components().count().saturating_sub(1);
    let mut any = false;
    for component in target.components() {
        match component {
            Component::Normal(_) => {
                depth += 1;
                any = true;
            }
            Component::CurDir => {}
            Component::ParentDir => match depth.checked_sub(1) {
                Some(up) => depth = up,
                None => return false,
            },
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    any
}

#[cfg(unix)]
fn make_link(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

/// Windows packages carry no links.
#[cfg(not(unix))]
fn make_link(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("links are not supported here"))
}

/// A zip entry's Unix type is a folder or a regular file (or not recorded):
/// never a device, pipe or socket. Links are handled before this.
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
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(data)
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
        self.check_releases().await;
    }

    async fn remove(&self) -> Result<ComputerUsePluginStatus, String> {
        if self.host.built_in() {
            return Err(say::BUILT_IN.to_string());
        }
        Ok(self.start(ComputerUsePluginAction::Remove, None))
    }
}

#[cfg(test)]
#[path = "plugin_tests.rs"]
mod tests;
