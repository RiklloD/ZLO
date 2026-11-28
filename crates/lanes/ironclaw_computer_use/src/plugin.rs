//! The Computer Use plugin: the patched Open Computer Use engine installed
//! into the ZLO data folder with one click, instead of shipping inside
//! ZLO.app.
//!
//! Install downloads the pinned engine release from our git repository
//! ([`ENGINE_RELEASE`]) through the injected [`EngineDownloader`] (this lane
//! holds no network path of its own; composition supplies one over the
//! policy-checked egress), checks its SHA-256, unpacks it with `ditto` into a
//! staging folder next to the destination and renames it into place, so a
//! half-finished install never looks installed. The release is signed by its
//! builder and runs as it is: the engine runs in-process under the backend,
//! so macOS charges Accessibility and Screen Recording to ZLO, not to it.
//!
//! The engine is wired when the backend starts, so an install or removal
//! takes effect after a restart; [`ComputerUsePluginStatus::restart_needed`]
//! says when one is owed. An engine bundled into the app or named by
//! `COMPUTER_USE_BINARY` is built in: never installed or removed here.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_product_contracts::computer_use::{
    ComputerUsePluginHost, ComputerUsePluginState, ComputerUsePluginStatus,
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

/// The engine a one-click install downloads. Bump all four together (the
/// repository's `scripts/build-engine.py` prints the checksum).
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
/// The installed engine app. Its name marks it as the patched fork
/// (`config::is_fork`).
const ENGINE_APP: &str = "ZLO Computer Use.app";
const ENGINE_EXE: &str = "Contents/MacOS/OpenComputerUse";
/// Staging folders are `.staging-<uuid>` inside [`PLUGIN_DIR`].
const STAGING_PREFIX: &str = ".staging-";
/// The release is about 2 MB; anything this large is not it.
pub const MAX_ENGINE_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
const UNPACK_TIMEOUT: Duration = Duration::from_secs(60);

/// The engine executable the plugin installs under `zlo_home`.
pub(crate) fn installed_engine(zlo_home: &Path) -> PathBuf {
    zlo_home.join(PLUGIN_DIR).join(ENGINE_APP).join(ENGINE_EXE)
}

/// Fetches a release asset's bytes: `url` is an `https` URL of
/// [`ENGINE_RELEASE`], the answer at most `max_bytes` long. The error is a
/// sentence the person can read.
#[async_trait]
pub trait EngineDownloader: Send + Sync {
    async fn download(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>, String>;
}

/// [`ComputerUsePluginHost`] for the machine the backend runs on.
pub struct HostComputerUsePlugin {
    zlo_home: Option<PathBuf>,
    /// The engine the backend started with (`None`: computer use is off).
    active_binary: Option<PathBuf>,
    /// An engine ships inside the app bundle.
    bundled: bool,
    /// `COMPUTER_USE_ENABLED=false`.
    turned_off: bool,
    macos: bool,
    release: EngineRelease,
    downloader: Arc<dyn EngineDownloader>,
    /// One install or removal at a time.
    busy: tokio::sync::Mutex<()>,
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
        let turned_off = std::env::var("COMPUTER_USE_ENABLED").is_ok_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            )
        });
        let configured = std::env::var("COMPUTER_USE_BINARY").is_ok_and(|v| !v.trim().is_empty());
        Self {
            zlo_home,
            active_binary,
            bundled: configured || crate::config::bundled_engine().is_some(),
            turned_off,
            macos: cfg!(target_os = "macos"),
            release: ENGINE_RELEASE,
            downloader,
            busy: tokio::sync::Mutex::new(()),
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
        Self {
            zlo_home,
            active_binary,
            bundled,
            turned_off: false,
            macos: cfg!(target_os = "macos"),
            release,
            downloader,
            busy: tokio::sync::Mutex::new(()),
        }
    }

    fn plugin_dir(&self) -> Option<PathBuf> {
        self.zlo_home.as_ref().map(|home| home.join(PLUGIN_DIR))
    }

    fn engine(&self) -> Option<PathBuf> {
        self.zlo_home.as_deref().map(installed_engine)
    }

    fn built_in(&self) -> bool {
        // An engine the backend started with that is not the plugin's copy
        // came from the bundle or `COMPUTER_USE_BINARY`.
        self.bundled
            || self
                .active_binary
                .as_ref()
                .is_some_and(|active| Some(active) != self.engine().as_ref())
    }

    fn compute_status(&self) -> ComputerUsePluginStatus {
        let installed = self.engine().is_some_and(|engine| engine.is_file());
        let active = self.active_binary.is_some();
        let (state, restart_needed) = if !self.macos {
            (ComputerUsePluginState::Unsupported, false)
        } else if self.built_in() {
            (ComputerUsePluginState::BuiltIn, false)
        } else if installed {
            (
                ComputerUsePluginState::Installed,
                !active && !self.turned_off,
            )
        } else {
            (ComputerUsePluginState::NotInstalled, active)
        };
        ComputerUsePluginStatus {
            state,
            active,
            restart_needed,
            turned_off: self.turned_off,
            release: self.release.tag.to_string(),
            source: self.release.source.to_string(),
        }
    }

    async fn install_engine(&self) -> Result<(), String> {
        let dir = self
            .plugin_dir()
            .ok_or("This backend has no ZLO data folder to install into.")?;
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
        sweep_staging(&dir).await;
        let staging = dir.join(format!("{STAGING_PREFIX}{}", uuid::Uuid::new_v4().simple()));
        tokio::fs::create_dir(&staging)
            .await
            .map_err(|e| format!("Could not create {}: {e}", staging.display()))?;
        let result = self.stage_and_swap(&dir, &staging).await;
        if let Err(error) = tokio::fs::remove_dir_all(&staging).await {
            tracing::debug!(%error, path = %staging.display(), "computer-use staging folder left behind");
        }
        result
    }

    async fn stage_and_swap(&self, dir: &Path, staging: &Path) -> Result<(), String> {
        let bytes = self
            .downloader
            .download(self.release.url, MAX_ENGINE_DOWNLOAD_BYTES)
            .await?;
        if bytes.len() as u64 > MAX_ENGINE_DOWNLOAD_BYTES {
            return Err("The download is larger than an engine release can be.".to_string());
        }
        let actual = hex::encode(Sha256::digest(&bytes));
        if actual != self.release.sha256 {
            tracing::debug!(%actual, "computer-use engine checksum mismatch");
            return Err("The download's checksum does not match the release.".to_string());
        }
        let zip = staging.join("engine.zip");
        tokio::fs::write(&zip, &bytes)
            .await
            .map_err(|e| format!("Could not save the download: {e}"))?;
        let unpacked = staging.join("unpacked");
        run(
            tokio::process::Command::new("/usr/bin/ditto")
                .arg("-x")
                .arg("-k")
                .arg(&zip)
                .arg(&unpacked),
            UNPACK_TIMEOUT,
            "unpack the engine",
        )
        .await?;
        let app = single_engine_app(&unpacked).await?;
        let dest = dir.join(ENGINE_APP);
        let old = staging.join("previous.app");
        let had_old = tokio::fs::symlink_metadata(&dest).await.is_ok();
        if had_old {
            tokio::fs::rename(&dest, &old)
                .await
                .map_err(|e| format!("Could not move the old engine aside: {e}"))?;
        }
        if let Err(error) = tokio::fs::rename(&app, &dest).await {
            if had_old && let Err(back) = tokio::fs::rename(&old, &dest).await {
                tracing::debug!(%back, "computer-use old engine not restored");
            }
            return Err(format!("Could not put the engine in place: {error}"));
        }
        Ok(())
    }

    async fn remove_engine(&self) -> Result<(), String> {
        let Some(dir) = self.plugin_dir() else {
            return Ok(());
        };
        let app = dir.join(ENGINE_APP);
        match tokio::fs::remove_dir_all(&app).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("Could not remove {}: {error}", app.display())),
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
            return Err("Computer use drives macOS apps only.".to_string());
        }
        if self.built_in() {
            return Ok(self.compute_status());
        }
        let _guard = self
            .busy
            .try_lock()
            .map_err(|_| "Computer Use is already being installed or removed.".to_string())?;
        self.install_engine().await?;
        Ok(self.compute_status())
    }

    async fn remove(&self) -> Result<ComputerUsePluginStatus, String> {
        if self.built_in() {
            return Err("Computer use is built into this ZLO and cannot be removed.".to_string());
        }
        let _guard = self
            .busy
            .try_lock()
            .map_err(|_| "Computer Use is already being installed or removed.".to_string())?;
        self.remove_engine().await?;
        Ok(self.compute_status())
    }
}

/// Run a fixed host tool to completion within `timeout`.
async fn run(
    command: &mut tokio::process::Command,
    timeout: Duration,
    what: &str,
) -> Result<(), String> {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let child = command
        .spawn()
        .map_err(|e| format!("Could not {what}: {e}"))?;
    let output = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| format!("Could not {what}: it took too long."))?
        .map_err(|e| format!("Could not {what}: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let last = stderr
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("it failed")
        .chars()
        .take(200)
        .collect::<String>();
    Err(format!("Could not {what}: {}", last.trim()))
}

/// The one engine app the release unpacked to.
async fn single_engine_app(unpacked: &Path) -> Result<PathBuf, String> {
    let mut entries = tokio::fs::read_dir(unpacked)
        .await
        .map_err(|e| format!("Could not read the unpacked engine: {e}"))?;
    let mut apps = Vec::new();
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| format!("Could not read the unpacked engine: {e}"))?
    {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "app") {
            apps.push(path);
        }
    }
    match apps.as_slice() {
        [app] if app.join(ENGINE_EXE).is_file() => Ok(app.clone()),
        _ => Err("The release does not contain the engine app.".to_string()),
    }
}

/// Remove staging folders an interrupted install left behind.
async fn sweep_staging(dir: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(STAGING_PREFIX))
            && let Err(error) = tokio::fs::remove_dir_all(entry.path()).await
        {
            tracing::debug!(%error, "computer-use stale staging folder not removed");
        }
    }
}

#[cfg(test)]
#[path = "plugin_tests.rs"]
mod tests;
