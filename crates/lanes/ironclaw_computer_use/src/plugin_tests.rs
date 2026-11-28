use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ironclaw_product_contracts::computer_use::{ComputerUsePluginHost, ComputerUsePluginState};
use sha2::{Digest, Sha256};

use super::*;

/// Test-only construction and waiting, kept out of the production impl.
impl HostComputerUsePlugin {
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

    /// Wait for the background job (tests).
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

/// Serves fixed bytes and records every request.
struct Fake {
    bytes: Vec<u8>,
    asked: Mutex<Vec<(String, Vec<String>, u64)>>,
}

#[async_trait]
impl EngineDownloader for Fake {
    async fn download(
        &self,
        url: &str,
        hosts: &'static [&'static str],
        max_bytes: u64,
    ) -> Result<Vec<u8>, String> {
        self.asked.lock().unwrap().push((
            url.to_string(),
            hosts.iter().map(|h| h.to_string()).collect(),
            max_bytes,
        ));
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

/// A zip with `entries` (name, contents, unix mode); a `None` body is a dir.
fn zip_of(entries: &[(&str, Option<&[u8]>, u32)]) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut out);
        for (name, body, mode) in entries {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
                .unix_permissions(*mode);
            match body {
                Some(body) => {
                    writer.start_file(*name, options).unwrap();
                    writer.write_all(body).unwrap();
                }
                None => writer.add_directory(*name, options).unwrap(),
            }
        }
        writer.finish().unwrap();
    }
    out.into_inner()
}

/// A release zip as the real one is laid out: one `.app` at the top.
fn engine_zip() -> Vec<u8> {
    zip_of(&[
        ("Open Computer Use (Dev).app/", None, 0o755),
        ("Open Computer Use (Dev).app/Contents/", None, 0o755),
        ("Open Computer Use (Dev).app/Contents/MacOS/", None, 0o755),
        (
            "Open Computer Use (Dev).app/Contents/MacOS/OpenComputerUse",
            Some(b"#!/bin/sh\n"),
            0o4755,
        ),
        (
            "Open Computer Use (Dev).app/Contents/Info.plist",
            Some(b"<plist/>"),
            0o666,
        ),
        (
            "__MACOSX/._Open Computer Use (Dev).app",
            Some(b"meta"),
            0o644,
        ),
    ])
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn plugin(
    home: &Path,
    active: Option<PathBuf>,
    bytes: Vec<u8>,
) -> (HostComputerUsePlugin, Arc<Fake>) {
    let digest = sha(&bytes);
    plugin_with(home, active, false, bytes, digest)
}

fn plugin_with(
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

fn engines(home: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(home.join(PLUGIN_DIR).join(ENGINES_DIR))
        .map(|entries| {
            entries
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn current(home: &Path) -> Option<String> {
    Paths::new(home).current_generation()
}

async fn install(host: &HostComputerUsePlugin) -> ComputerUsePluginStatus {
    let started = host.install().await.unwrap();
    assert_eq!(started.busy, Some(ComputerUsePluginAction::Install));
    host.settle().await
}

async fn remove(host: &HostComputerUsePlugin) -> ComputerUsePluginStatus {
    host.remove().await.unwrap();
    host.settle().await
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn install_unpacks_a_new_generation_and_asks_for_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let (host, fake) = plugin(home.path(), None, engine_zip());

    let before = host.status();
    assert_eq!(before.state, ComputerUsePluginState::NotInstalled);
    assert!(!before.restart_needed && !before.active && before.busy.is_none());
    assert_eq!(before.release, "engine-test");

    let after = install(&host).await;
    assert_eq!(after.last_error, None);
    assert_eq!(after.state, ComputerUsePluginState::Installed);
    assert!(
        after.restart_needed,
        "an engine wired at startup needs a restart"
    );
    assert_eq!(
        *fake.asked.lock().unwrap(),
        [(
            release(String::new()).url.to_string(),
            vec!["github.com".to_string()],
            MAX_ENGINE_DOWNLOAD_BYTES
        )]
    );
    let generation = current(home.path()).unwrap();
    assert!(generation.starts_with("engine-test-"));
    assert_eq!(engines(home.path()), std::slice::from_ref(&generation));
    let engine = installed_engine(home.path()).unwrap();
    assert_eq!(engine, Paths::new(home.path()).engine(&generation));
    // Found on the next start, and it counts as the fork.
    let config = crate::ComputerUseConfig::from_lookup(|_| None, Some(engine.clone()))
        .unwrap()
        .unwrap();
    assert!(config.fork);

    use std::os::unix::fs::PermissionsExt;
    // Executable, but never setuid; nothing writable by others.
    assert_eq!(
        std::fs::metadata(&engine).unwrap().permissions().mode() & 0o7777,
        0o755
    );
    let plist = engine
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("Info.plist");
    assert_eq!(
        std::fs::metadata(plist).unwrap().permissions().mode() & 0o7777,
        0o644
    );
    // macOS metadata is not unpacked.
    assert!(!engine.ancestors().nth(3).unwrap().join("__MACOSX").exists());
}

/// The backend keeps the generation it started with: a reinstall adds a new
/// one (restart owed), and earlier ones nothing runs are dropped.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn reinstalling_never_touches_the_running_engine() {
    let home = tempfile::tempdir().unwrap();
    let (first, _) = plugin(home.path(), None, engine_zip());
    install(&first).await;
    install(&first).await;
    let running = current(home.path()).unwrap();
    assert_eq!(engines(home.path()).len(), 1, "the unused one is swept");
    let running_engine = Paths::new(home.path()).engine(&running);

    // A backend started on `running`.
    let (host, _) = plugin(home.path(), Some(running_engine.clone()), engine_zip());
    let on = host.status();
    assert_eq!(on.state, ComputerUsePluginState::Installed);
    assert!(on.active && !on.restart_needed);

    let replaced = install(&host).await;
    assert!(
        replaced.restart_needed,
        "a new generation waits for a restart"
    );
    let next = current(home.path()).unwrap();
    assert_ne!(next, running);
    assert!(running_engine.is_file(), "the running engine stays");
    assert_eq!(engines(home.path()), {
        let mut both = vec![running.clone(), next.clone()];
        both.sort();
        both
    });
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn remove_clears_current_but_keeps_the_running_engine_until_restart() {
    let home = tempfile::tempdir().unwrap();
    let (setup, _) = plugin(home.path(), None, engine_zip());
    install(&setup).await;
    let running = current(home.path()).unwrap();
    let running_engine = Paths::new(home.path()).engine(&running);

    let (host, fake) = plugin(home.path(), Some(running_engine.clone()), Vec::new());
    let off = remove(&host).await;
    assert_eq!(off.last_error, None);
    assert_eq!(off.state, ComputerUsePluginState::NotInstalled);
    assert!(off.restart_needed);
    assert!(current(home.path()).is_none());
    assert!(
        running_engine.is_file(),
        "sessions keep their engine until restart"
    );
    assert!(
        installed_engine(home.path()).is_none(),
        "the next start has none"
    );
    assert!(fake.asked.lock().unwrap().is_empty());

    // After the restart nothing runs it, and the next removal sweeps it.
    let (restarted, _) = plugin(home.path(), None, Vec::new());
    let settled = remove(&restarted).await;
    assert!(!settled.restart_needed);
    assert!(engines(home.path()).is_empty());
}

/// A crash mid-install leaves a staging folder and the old `current`: the old
/// engine still starts, and the next install clears the leftover.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn an_interrupted_install_keeps_the_previous_engine() {
    let home = tempfile::tempdir().unwrap();
    let (host, _) = plugin(home.path(), None, engine_zip());
    install(&host).await;
    let old = current(home.path()).unwrap();
    let leftover = home
        .path()
        .join(PLUGIN_DIR)
        .join(ENGINES_DIR)
        .join(".staging-dead");
    std::fs::create_dir_all(leftover.join("ZLO Computer Use.app")).unwrap();

    assert_eq!(current(home.path()).as_deref(), Some(old.as_str()));
    assert!(installed_engine(home.path()).is_some());

    install(&host).await;
    assert!(!leftover.exists());
    assert_eq!(engines(home.path()), [current(home.path()).unwrap()]);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_bad_download_or_archive_installs_nothing() {
    let wrong_sum = tempfile::tempdir().unwrap();
    let (host, _) = plugin_with(wrong_sum.path(), None, false, engine_zip(), "00".repeat(32));
    let status = install(&host).await;
    assert_eq!(status.last_error.as_deref(), Some(say::CHECKSUM));
    assert_eq!(status.state, ComputerUsePluginState::NotInstalled);

    let cases: [(&str, Vec<u8>, &str); 5] = [
        ("not a zip", b"not a zip".to_vec(), say::BAD_ARCHIVE),
        (
            "escaping path",
            zip_of(&[(
                "../evil.app/Contents/MacOS/OpenComputerUse",
                Some(b"x"),
                0o755,
            )]),
            say::BAD_ARCHIVE,
        ),
        (
            "two apps",
            zip_of(&[
                ("A.app/Contents/MacOS/OpenComputerUse", Some(b"x"), 0o755),
                ("B.app/Contents/MacOS/OpenComputerUse", Some(b"x"), 0o755),
            ]),
            say::BAD_ARCHIVE,
        ),
        (
            "outside the app",
            zip_of(&[("readme.txt", Some(b"x"), 0o644)]),
            say::BAD_ARCHIVE,
        ),
        (
            "no engine",
            zip_of(&[("A.app/Contents/Info.plist", Some(b"x"), 0o644)]),
            say::NO_APP,
        ),
    ];
    for (what, bytes, expected) in cases {
        let home = tempfile::tempdir().unwrap();
        let (host, _) = plugin(home.path(), None, bytes);
        let status = install(&host).await;
        assert_eq!(status.last_error.as_deref(), Some(expected), "{what}");
        assert!(current(home.path()).is_none(), "{what}");
        assert!(engines(home.path()).is_empty(), "{what}: staging cleaned");
        assert!(!home.path().join("plugins/computer-use/evil.app").exists());
    }

    // A link inside the app is refused too.
    let mut out = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut out);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer
            .start_file("A.app/Contents/MacOS/OpenComputerUse", options)
            .unwrap();
        writer.write_all(b"x").unwrap();
        writer
            .add_symlink("A.app/Contents/escape", "/etc", options)
            .unwrap();
        writer.finish().unwrap();
    }
    let home = tempfile::tempdir().unwrap();
    let (host, _) = plugin(home.path(), None, out.into_inner());
    assert_eq!(
        install(&host).await.last_error.as_deref(),
        Some(say::BAD_ARCHIVE)
    );
}

/// A plugin folder that is a link (or writable by others) is never written
/// through, and never started from.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_linked_or_shared_plugin_folder_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("plugins")).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), home.path().join(PLUGIN_DIR)).unwrap();
    let (host, fake) = plugin(home.path(), None, engine_zip());
    let status = install(&host).await;
    assert_eq!(status.last_error.as_deref(), Some(say::UNSAFE_DIR));
    assert!(
        std::fs::read_dir(elsewhere.path())
            .unwrap()
            .next()
            .is_none()
    );
    assert!(
        fake.asked.lock().unwrap().is_empty(),
        "refused before downloading"
    );

    // A good install whose generation folder later turns world-writable is
    // not started.
    let home = tempfile::tempdir().unwrap();
    let (host, _) = plugin(home.path(), None, engine_zip());
    install(&host).await;
    let generation = current(home.path()).unwrap();
    let folder = home
        .path()
        .join(PLUGIN_DIR)
        .join(ENGINES_DIR)
        .join(&generation);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(installed_engine(home.path()).is_none());
    assert_eq!(host.status().state, ComputerUsePluginState::NotInstalled);
}

/// Another backend holding the home lock: this one refuses, and changes
/// nothing.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_second_backend_cannot_install_at_the_same_time() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths::new(home.path());
    paths.ensure_tree().unwrap();
    let held = lock_home(&paths.plugin()).unwrap();
    let (host, fake) = plugin(home.path(), None, engine_zip());
    let status = install(&host).await;
    assert_eq!(status.last_error.as_deref(), Some(say::LOCKED));
    assert!(fake.asked.lock().unwrap().is_empty());
    drop(held);
    assert_eq!(install(&host).await.last_error, None);
}

#[tokio::test]
async fn a_built_in_engine_is_neither_installed_nor_removed_here() {
    let home = tempfile::tempdir().unwrap();
    let (host, fake) = plugin(
        home.path(),
        Some(PathBuf::from("/Applications/ZLO.app/Contents/Helpers/x")),
        Vec::new(),
    );
    if !cfg!(target_os = "macos") {
        assert_eq!(host.status().state, ComputerUsePluginState::Unsupported);
        return;
    }
    let status = host.status();
    assert_eq!(status.state, ComputerUsePluginState::BuiltIn);
    assert!(!status.restart_needed);
    let again = host.install().await.unwrap();
    assert_eq!(again.state, ComputerUsePluginState::BuiltIn);
    assert!(again.busy.is_none());
    assert_eq!(host.remove().await.unwrap_err(), say::BUILT_IN);
    assert!(fake.asked.lock().unwrap().is_empty());

    let (bundled, _) = plugin_with(home.path(), None, true, Vec::new(), String::new());
    assert_eq!(bundled.status().state, ComputerUsePluginState::BuiltIn);
}

#[test]
fn only_well_formed_generations_are_followed() {
    for good in ["engine-v0.7.0-0123456789ab", "a", "x_y.z-1"] {
        assert!(valid_generation(good), "{good}");
    }
    for bad in ["", ".hidden", "../x", "a/b", "a b", &"x".repeat(97)] {
        assert!(!valid_generation(bad), "{bad}");
    }
    let home = tempfile::tempdir().unwrap();
    let plugin_dir = home.path().join(PLUGIN_DIR);
    Paths::new(home.path()).ensure_tree().unwrap();
    // Through the real reader: the tree is trusted, the content is not.
    std::fs::write(plugin_dir.join(CURRENT_FILE), "engine-ok").unwrap();
    assert_eq!(
        Paths::new(home.path()).current_generation().as_deref(),
        Some("engine-ok")
    );
    std::fs::write(plugin_dir.join(CURRENT_FILE), "../../outside").unwrap();
    assert!(Paths::new(home.path()).current_generation().is_none());
    assert!(installed_engine(home.path()).is_none());
}

#[test]
fn the_pinned_release_is_our_repository_over_https() {
    assert!(ENGINE_RELEASE.url.starts_with(ENGINE_RELEASE.source));
    assert!(ENGINE_RELEASE.url.starts_with("https://github.com/"));
    assert!(ENGINE_RELEASE.url.contains(ENGINE_RELEASE.tag));
    assert_eq!(ENGINE_RELEASE.sha256.len(), 64);
    assert!(ENGINE_RELEASE.hosts.contains(&"github.com"));
}

/// Backend A runs G1 while backend B (same home) moves on: B's installs and
/// removals never delete G1 while A holds its lease; once A is gone, the
/// next sweep does.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_generation_another_backend_runs_is_never_swept() {
    let home = tempfile::tempdir().unwrap();
    let (setup, _) = plugin(home.path(), None, engine_zip());
    install(&setup).await;
    let g1 = current(home.path()).unwrap();
    // Backend A starts on G1 and holds its lease.
    let (a_engine, a_lease) = open_installed_engine(home.path()).unwrap();
    let (a, _) = plugin(home.path(), Some(a_engine.clone()), engine_zip());
    install(&a).await;
    let g2 = current(home.path()).unwrap();

    // Backend B starts on G2, installs G3 and then removes it.
    let (b_engine, b_lease) = open_installed_engine(home.path()).unwrap();
    let (b, _) = plugin(home.path(), Some(b_engine), engine_zip());
    install(&b).await;
    assert!(a_engine.is_file(), "A's engine survives B's install");
    remove(&b).await;
    assert!(a_engine.is_file(), "A's engine survives B's removal");
    assert!(engines(home.path()).contains(&g1));
    assert!(
        engines(home.path()).contains(&g2),
        "B's own running engine stays too"
    );

    // A and B stop; the next sweep finds nothing in use.
    drop(a_lease);
    drop(b_lease);
    let (later, _) = plugin(home.path(), None, Vec::new());
    remove(&later).await;
    assert!(engines(home.path()).is_empty());
}

/// Startup follows no link and accepts only this user's folders and a
/// non-empty executable engine, all the way down.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn startup_refuses_a_linked_or_empty_engine() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let (host, _) = plugin(home.path(), None, engine_zip());
    install(&host).await;
    let engine = installed_engine(home.path()).unwrap();
    let macos = engine.parent().unwrap().to_path_buf();

    // The engine replaced by a link to some other program.
    std::fs::remove_file(&engine).unwrap();
    std::os::unix::fs::symlink("/bin/sh", &engine).unwrap();
    assert!(installed_engine(home.path()).is_none());
    assert!(open_installed_engine(home.path()).is_none());

    // An empty or non-executable engine.
    std::fs::remove_file(&engine).unwrap();
    std::fs::write(&engine, b"").unwrap();
    std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(installed_engine(home.path()).is_none());
    std::fs::write(&engine, b"x").unwrap();
    std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(installed_engine(home.path()).is_none());

    // `Contents/MacOS` as a link to a folder elsewhere.
    std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(installed_engine(home.path()).is_some());
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::rename(&macos, elsewhere.path().join("MacOS")).unwrap();
    std::os::unix::fs::symlink(elsewhere.path().join("MacOS"), &macos).unwrap();
    assert!(installed_engine(home.path()).is_none());
    assert_eq!(host.status().state, ComputerUsePluginState::NotInstalled);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn special_or_empty_entries_are_refused() {
    let exe = "A.app/Contents/MacOS/OpenComputerUse";
    let cases: [(&str, Vec<u8>); 2] = [
        ("empty engine", zip_of(&[(exe, Some(b""), 0o755)])),
        ("engine not executable", zip_of(&[(exe, Some(b"x"), 0o644)])),
    ];
    for (what, bytes) in cases {
        let home = tempfile::tempdir().unwrap();
        let (host, _) = plugin(home.path(), None, bytes);
        let status = install(&host).await;
        assert!(status.last_error.is_some(), "{what}");
        assert!(current(home.path()).is_none(), "{what}");
    }

    // Only folders and regular files are unpacked.
    for (mode, plain) in [
        (None, true),
        (Some(0o100_755), true),
        (Some(0o040_755), true),
        (Some(0o755), true),
        (Some(0o010_644), false),
        (Some(0o020_644), false),
        (Some(0o060_644), false),
        (Some(0o120_777), false),
        (Some(0o140_755), false),
    ] {
        assert_eq!(plain_kind(mode), plain, "{mode:?}");
    }
}

/// A sweep moves a generation aside before deleting it, and a leftover from
/// one interrupted mid-delete is cleared by the next.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_half_deleted_generation_is_cleared_and_never_restarted() {
    let home = tempfile::tempdir().unwrap();
    let (host, _) = plugin(home.path(), None, engine_zip());
    install(&host).await;
    let trash = home
        .path()
        .join(PLUGIN_DIR)
        .join(ENGINES_DIR)
        .join(".trash-dead");
    std::fs::create_dir_all(trash.join("ZLO Computer Use.app")).unwrap();
    install(&host).await;
    assert!(!trash.exists());
    let left = engines(home.path());
    assert_eq!(
        left,
        [current(home.path()).unwrap()],
        "no trash, no old generation"
    );
}

#[cfg(unix)]
#[test]
fn an_override_into_the_managed_folder_is_recognised_through_aliases() {
    let home = tempfile::tempdir().unwrap();
    let managed = home.path().join(PLUGIN_DIR).join("engines/g/x");
    std::fs::create_dir_all(&managed).unwrap();
    assert!(is_managed(home.path(), &managed.join("OpenComputerUse")));
    // The same folder reached through a link still counts.
    let alias = tempfile::tempdir().unwrap();
    let link = alias.path().join("cu");
    std::os::unix::fs::symlink(home.path().join(PLUGIN_DIR), &link).unwrap();
    assert!(is_managed(home.path(), &link.join("engines/g/x")));
    assert!(!is_managed(home.path(), Path::new("/bin/sh")));
    // A link in the managed folder to a program elsewhere is launched
    // through the managed folder: it counts too.
    let outward = managed.join("outward");
    std::os::unix::fs::symlink("/bin/sh", &outward).unwrap();
    assert!(is_managed(home.path(), &outward));
}

/// `current` is never read through a link, and an oversized one is ignored.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn current_is_read_only_as_a_small_plain_file() {
    let home = tempfile::tempdir().unwrap();
    let (host, _) = plugin(home.path(), None, engine_zip());
    install(&host).await;
    let generation = current(home.path()).unwrap();
    let file = home.path().join(PLUGIN_DIR).join(CURRENT_FILE);

    let elsewhere = tempfile::tempdir().unwrap();
    let target = elsewhere.path().join("current");
    std::fs::write(&target, &generation).unwrap();
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();
    assert!(current(home.path()).is_none(), "a link is not followed");

    std::fs::remove_file(&file).unwrap();
    std::fs::write(&file, format!("{generation}{}", " ".repeat(300))).unwrap();
    assert!(current(home.path()).is_none(), "oversized");

    std::fs::write(&file, &generation).unwrap();
    assert_eq!(current(home.path()), Some(generation));
}

/// A home below a folder another account could write is never trusted: that
/// account could swap the home after the checks.
#[cfg(unix)]
#[test]
fn a_home_under_a_folder_others_can_write_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let outer = tempfile::tempdir().unwrap();
    let shared = outer.path().join("shared");
    std::fs::create_dir(&shared).unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
    let home = shared.join("home");
    std::fs::create_dir(&home).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(Paths::new(&home).check_home(), Err(say::UNSAFE_DIR));
    assert_eq!(Paths::new(&home).ensure_tree(), Err(say::UNSAFE_DIR));
    assert!(!home.join("plugins").exists(), "nothing created under it");
    // Sticky (like /tmp): others cannot rename what is ours.
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o1777)).unwrap();
    assert_eq!(Paths::new(&home).check_home(), Ok(()));
}
