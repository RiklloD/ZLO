use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ironclaw_product_contracts::computer_use::{ComputerUsePluginHost, ComputerUsePluginState};
use sha2::{Digest, Sha256};

use super::*;

/// Serves fixed bytes and records every request.
struct Fake {
    bytes: Vec<u8>,
    asked: Mutex<Vec<(String, u64)>>,
}

#[async_trait]
impl EngineDownloader for Fake {
    async fn download(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
        self.asked
            .lock()
            .unwrap()
            .push((url.to_string(), max_bytes));
        Ok(self.bytes.clone())
    }
}

fn release(sha256: String) -> EngineRelease {
    EngineRelease {
        tag: "engine-test",
        source: "https://github.com/example/engine",
        url: "https://github.com/example/engine/releases/download/engine-test/engine.zip",
        sha256: Box::leak(sha256.into_boxed_str()),
        hosts: &["github.com"],
    }
}

/// A release zip as the real one is laid out: one `.app` at the top.
fn engine_zip(dir: &Path) -> Vec<u8> {
    let app = dir.join("Open Computer Use (Dev).app");
    std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
    std::fs::write(app.join(ENGINE_EXE), b"#!/bin/sh\n").unwrap();
    let zip = dir.join("release.zip");
    let status = std::process::Command::new("/usr/bin/ditto")
        .args(["-c", "-k", "--keepParent"])
        .arg(&app)
        .arg(&zip)
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::read(zip).unwrap()
}

fn plugin(
    home: &Path,
    active: Option<PathBuf>,
    bundled: bool,
    bytes: Vec<u8>,
    sha256: String,
) -> (HostComputerUsePlugin, Arc<Fake>) {
    let fake = Arc::new(Fake {
        bytes,
        asked: Mutex::new(Vec::new()),
    });
    let host = HostComputerUsePlugin::for_test(
        Some(home.to_path_buf()),
        active,
        bundled,
        release(sha256),
        Arc::clone(&fake) as Arc<dyn EngineDownloader>,
    );
    (host, fake)
}

fn plugin_dir_entries(home: &Path) -> Vec<String> {
    std::fs::read_dir(home.join(PLUGIN_DIR))
        .map(|entries| {
            entries
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn install_puts_the_release_engine_in_the_zlo_home_and_asks_for_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let bytes = engine_zip(src.path());
    let sha = hex::encode(Sha256::digest(&bytes));
    let (host, fake) = plugin(home.path(), None, false, bytes, sha);

    let before = host.status();
    assert_eq!(before.state, ComputerUsePluginState::NotInstalled);
    assert!(!before.restart_needed && !before.active);
    assert_eq!(before.release, "engine-test");

    let after = host.install().await.unwrap();
    assert_eq!(after.state, ComputerUsePluginState::Installed);
    assert!(
        after.restart_needed,
        "an engine wired at startup needs a restart"
    );
    assert_eq!(
        *fake.asked.lock().unwrap(),
        [(
            release(String::new()).url.to_string(),
            MAX_ENGINE_DOWNLOAD_BYTES
        )]
    );
    let engine = installed_engine(home.path());
    assert!(engine.is_file());
    // The path the backend finds on its next start, and it counts as the fork.
    assert!(engine.to_string_lossy().contains("ZLO Computer Use.app"));
    // No staging folder is left behind.
    assert_eq!(plugin_dir_entries(home.path()), [ENGINE_APP]);

    // Reinstalling replaces it in place.
    host.install().await.unwrap();
    assert!(engine.is_file());
    assert_eq!(plugin_dir_entries(home.path()), [ENGINE_APP]);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_download_with_the_wrong_checksum_installs_nothing() {
    let home = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let bytes = engine_zip(src.path());
    let (host, _) = plugin(home.path(), None, false, bytes, "00".repeat(32));

    let error = host.install().await.unwrap_err();
    assert!(error.contains("checksum"), "{error}");
    assert_eq!(host.status().state, ComputerUsePluginState::NotInstalled);
    assert!(plugin_dir_entries(home.path()).is_empty());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_release_without_the_engine_app_installs_nothing() {
    let home = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let junk = src.path().join("notes");
    std::fs::create_dir_all(&junk).unwrap();
    std::fs::write(junk.join("readme.txt"), b"hi").unwrap();
    let zip = src.path().join("junk.zip");
    assert!(
        std::process::Command::new("/usr/bin/ditto")
            .args(["-c", "-k", "--keepParent"])
            .arg(&junk)
            .arg(&zip)
            .status()
            .unwrap()
            .success()
    );
    let bytes = std::fs::read(zip).unwrap();
    let sha = hex::encode(Sha256::digest(&bytes));
    let (host, _) = plugin(home.path(), None, false, bytes, sha);

    let error = host.install().await.unwrap_err();
    assert!(error.contains("engine app"), "{error}");
    assert!(plugin_dir_entries(home.path()).is_empty());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn removing_the_running_plugin_engine_asks_for_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let engine = installed_engine(home.path());
    std::fs::create_dir_all(engine.parent().unwrap()).unwrap();
    std::fs::write(&engine, b"x").unwrap();
    // The backend started with the plugin's engine.
    let (host, fake) = plugin(
        home.path(),
        Some(engine.clone()),
        false,
        Vec::new(),
        String::new(),
    );
    let on = host.status();
    assert_eq!(on.state, ComputerUsePluginState::Installed);
    assert!(on.active && !on.restart_needed);

    let off = host.remove().await.unwrap();
    assert_eq!(off.state, ComputerUsePluginState::NotInstalled);
    assert!(off.restart_needed);
    assert!(!engine.exists());
    assert!(fake.asked.lock().unwrap().is_empty());
    // Removing again is fine.
    host.remove().await.unwrap();
}

#[tokio::test]
async fn a_built_in_engine_is_neither_installed_nor_removed_here() {
    let home = tempfile::tempdir().unwrap();
    let (host, fake) = plugin(
        home.path(),
        Some(PathBuf::from("/Applications/ZLO.app/Contents/Helpers/x")),
        false,
        Vec::new(),
        String::new(),
    );
    if !cfg!(target_os = "macos") {
        assert_eq!(host.status().state, ComputerUsePluginState::Unsupported);
        return;
    }
    let status = host.status();
    assert_eq!(status.state, ComputerUsePluginState::BuiltIn);
    assert!(!status.restart_needed);
    assert_eq!(
        host.install().await.unwrap().state,
        ComputerUsePluginState::BuiltIn
    );
    assert!(host.remove().await.is_err());
    assert!(fake.asked.lock().unwrap().is_empty());

    let (bundled, _) = plugin(home.path(), None, true, Vec::new(), String::new());
    assert_eq!(bundled.status().state, ComputerUsePluginState::BuiltIn);
}

#[test]
fn the_installed_engine_is_found_on_the_next_start() {
    let home = tempfile::tempdir().unwrap();
    let engine = installed_engine(home.path());
    std::fs::create_dir_all(engine.parent().unwrap()).unwrap();
    std::fs::write(&engine, b"x").unwrap();
    let found = Some(engine.clone()).filter(|p| p.is_file());
    let config = crate::ComputerUseConfig::from_lookup(|_| None, found)
        .unwrap()
        .unwrap();
    assert_eq!(config.binary, engine);
    assert!(config.fork);
}

#[test]
fn the_pinned_release_is_our_repository_over_https() {
    assert!(ENGINE_RELEASE.url.starts_with(ENGINE_RELEASE.source));
    assert!(ENGINE_RELEASE.url.starts_with("https://github.com/"));
    assert!(ENGINE_RELEASE.url.contains(ENGINE_RELEASE.tag));
    assert_eq!(ENGINE_RELEASE.sha256.len(), 64);
    assert!(ENGINE_RELEASE.hosts.contains(&"github.com"));
}
