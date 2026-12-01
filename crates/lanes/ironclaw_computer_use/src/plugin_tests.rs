use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ironclaw_product_contracts::computer_use::{ComputerUsePluginHost, ComputerUsePluginState};
use sha2::{Digest, Sha256};

use super::*;
use crate::ComputerUseConfig;
use crate::descriptor::EngineAsset;
use crate::test_package::{package_zip, zip_of};

/// Test-only construction and waiting, kept out of the production impl.
impl HostComputerUsePlugin {
    pub(crate) fn for_test(
        host: Arc<ComputerUse>,
        zlo_home: Option<PathBuf>,
        offers: Vec<EngineDescriptor>,
        downloader: Arc<dyn EngineDownloader>,
    ) -> Self {
        Self::build(zlo_home, host, downloader, false, offers)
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

/// Serves fixed bytes per URL and records every request.
#[derive(Default)]
struct Fake {
    files: Mutex<BTreeMap<String, Vec<u8>>>,
    asked: Mutex<Vec<(String, Vec<String>, u64)>>,
}

#[async_trait]
impl EngineDownloader for Fake {
    async fn download(
        &self,
        url: &str,
        hosts: &[String],
        max_bytes: u64,
    ) -> Result<Vec<u8>, String> {
        self.asked
            .lock()
            .unwrap()
            .push((url.to_string(), hosts.to_vec(), max_bytes));
        self.files
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .ok_or_else(|| "no such file".to_string())
    }
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn url(engine: &str, release: &str) -> String {
    format!("https://github.com/example/{engine}/releases/download/{release}/package.zip")
}

/// A descriptor for `engine` whose package for this platform is `bytes`.
fn offer(engine: &str, release: &str, bytes: &[u8]) -> EngineDescriptor {
    let platform = EnginePlatform::current().unwrap();
    EngineDescriptor {
        engine: EngineId::new(engine).unwrap(),
        name: format!("Engine {engine}"),
        summary: "test".to_string(),
        source: format!("https://github.com/example/{engine}"),
        release: release.to_string(),
        assets: BTreeMap::from([(
            platform,
            EngineAsset {
                url: url(engine, release),
                sha256: sha(bytes),
            },
        )]),
        hosts: vec!["github.com".to_string()],
        signing_keys: vec![hex::encode(release_signer().verifying_key().as_bytes())],
    }
}

/// The test engines' release signer.
fn release_signer() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[7u8; 32])
}

/// `raw`'s release signature by `signer`, as the release script writes it.
fn signature(signer: &ed25519_dalek::SigningKey, raw: &[u8]) -> Vec<u8> {
    use ed25519_dalek::Signer;
    let mut message = crate::updates::SIGNATURE_CONTEXT.to_vec();
    message.extend_from_slice(raw);
    format!("{}\n", hex::encode(signer.sign(&message).to_bytes())).into_bytes()
}

struct Rig {
    host: Arc<ComputerUse>,
    plugin: HostComputerUsePlugin,
    fake: Arc<Fake>,
}

/// A backend on `home` offering `offers`, whose downloads serve `files`.
fn rig(home: &Path, offers: Vec<(EngineDescriptor, Vec<u8>)>) -> Rig {
    let host = Arc::new(ComputerUse::new(
        ComputerUseConfig::default().with_zlo_home(home.to_path_buf()),
    ));
    let fake = Arc::new(Fake::default());
    let mut descriptors = Vec::new();
    for (descriptor, bytes) in offers {
        let platform = EnginePlatform::current();
        if let Some(asset) = descriptor.asset(platform) {
            fake.files.lock().unwrap().insert(asset.url.clone(), bytes);
        }
        descriptors.push(descriptor);
    }
    let plugin = HostComputerUsePlugin::for_test(
        Arc::clone(&host),
        Some(home.to_path_buf()),
        descriptors,
        Arc::clone(&fake) as Arc<dyn EngineDownloader>,
    );
    Rig { host, plugin, fake }
}

/// The usual single-engine rig: `alpha` at release `r1`.
fn alpha(home: &Path) -> Rig {
    let bytes = package_zip("alpha", &[]);
    rig(home, vec![(offer("alpha", "r1", &bytes), bytes)])
}

fn engines(home: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(home.join(PLUGIN_DIR).join(ENGINES_DIR))
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn current(home: &Path) -> Option<String> {
    Paths::new(home).current_generation()
}

async fn install(rig: &Rig, engine: Option<&str>) -> ComputerUsePluginStatus {
    rig.plugin.install(engine).await.unwrap();
    rig.plugin.settle().await
}

async fn remove(rig: &Rig) -> ComputerUsePluginStatus {
    rig.plugin.remove().await.unwrap();
    rig.plugin.settle().await
}

#[cfg(unix)]
#[tokio::test]
async fn install_attaches_the_engine_at_once_without_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let rig = alpha(home.path());
    let before = rig.plugin.status();
    assert_eq!(before.state, ComputerUsePluginState::NotInstalled);
    assert!(!before.active);
    assert!(rig.host.tools().is_empty(), "no engine, no tools");
    assert!(rig.host.pointer().is_none());
    assert_eq!(before.engines.len(), 1);
    assert!(before.engines[0].available && !before.engines[0].installed);

    let status = install(&rig, Some("alpha")).await;
    assert_eq!(status.last_error, None);
    assert_eq!(status.state, ComputerUsePluginState::Installed);
    assert!(status.active);
    assert!(!status.restart_needed);
    assert_eq!(status.engine.as_deref(), Some("alpha"));
    assert_eq!(status.release, "r1");
    assert!(status.engines[0].installed);
    assert_eq!(status.engines[0].version.as_deref(), Some("1.0.0-test"));
    assert!(!status.engines[0].update_available);

    // The running backend offers the tools and pointer now.
    assert!(
        rig.host
            .tools()
            .iter()
            .any(|tool| tool.name == "get_app_state")
    );
    assert!(rig.host.pointer().unwrap().contains("alpha"));

    let generation = current(home.path()).unwrap();
    assert!(generation.starts_with("alpha-r1-"), "{generation}");
    assert_eq!(engines(home.path()), std::slice::from_ref(&generation));
    let root = home
        .path()
        .join(PLUGIN_DIR)
        .join(ENGINES_DIR)
        .join(&generation);
    assert!(!root.join("__MACOSX").exists(), "macOS metadata skipped");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&root.join("bin/engine.sh")), 0o755, "no setuid");
        assert_eq!(mode(&root.join("guidance.md")), 0o644, "no world write");
    }

    let asked = rig.fake.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].0, url("alpha", "r1"));
    assert_eq!(asked[0].1, ["github.com"]);
    assert_eq!(asked[0].2, MAX_ENGINE_DOWNLOAD_BYTES);
}

/// Switching engines replaces the attached one at once, and the old
/// generation goes once nothing holds it.
#[cfg(unix)]
#[tokio::test]
async fn switching_engines_replaces_the_attached_one_and_sweeps_the_old() {
    let home = tempfile::tempdir().unwrap();
    let a = package_zip("alpha", &[]);
    let b = package_zip("beta", &[]);
    let rig = rig(
        home.path(),
        vec![(offer("alpha", "r1", &a), a), (offer("beta", "r7", &b), b)],
    );
    install(&rig, Some("alpha")).await;
    let first = current(home.path()).unwrap();
    let held = rig.host.attached().unwrap();
    assert_eq!(held.id().as_str(), "alpha");

    let status = install(&rig, Some("beta")).await;
    assert_eq!(status.last_error, None);
    assert_eq!(status.engine.as_deref(), Some("beta"));
    assert_eq!(rig.host.attached().unwrap().id().as_str(), "beta");
    let installed: Vec<&str> = status
        .engines
        .iter()
        .filter(|offer| offer.installed)
        .map(|offer| offer.engine.as_str())
        .collect();
    assert_eq!(installed, ["beta"]);
    // The old engine is still held here (a session could be using it).
    assert!(engines(home.path()).contains(&first));
    drop(held);
    // The next sweep reclaims it.
    install(&rig, Some("beta")).await;
    assert!(!engines(home.path()).contains(&first));
    assert_eq!(engines(home.path()), [current(home.path()).unwrap()]);
}

#[cfg(unix)]
#[tokio::test]
async fn remove_detaches_at_once_and_reclaims_the_folder() {
    let home = tempfile::tempdir().unwrap();
    let rig = alpha(home.path());
    install(&rig, None).await;
    assert!(rig.host.attached().is_some());
    let status = remove(&rig).await;
    assert_eq!(status.last_error, None);
    assert_eq!(status.state, ComputerUsePluginState::NotInstalled);
    assert!(!status.active);
    assert!(rig.host.attached().is_none());
    assert!(rig.host.tools().is_empty());
    assert!(current(home.path()).is_none());
    assert!(engines(home.path()).is_empty(), "nothing held it any more");
    // Removing twice is fine.
    assert_eq!(remove(&rig).await.last_error, None);
}

/// A second backend on the same home sees the first one's install and
/// removal on its next status read or call.
#[cfg(unix)]
#[tokio::test]
async fn another_backend_sharing_the_home_follows_the_switch() {
    let home = tempfile::tempdir().unwrap();
    let first = alpha(home.path());
    let second = alpha(home.path());
    install(&first, None).await;
    assert!(second.host.attached().is_none());
    assert_eq!(
        second.plugin.status().state,
        ComputerUsePluginState::Installed
    );
    assert!(second.host.attached().is_some());
    remove(&first).await;
    assert_eq!(
        second.plugin.status().state,
        ComputerUsePluginState::NotInstalled
    );
    assert!(second.host.attached().is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_install_keeps_the_engine_in_use() {
    let home = tempfile::tempdir().unwrap();
    let good = package_zip("alpha", &[]);
    let mut wrong = offer("alpha", "r2", &good);
    wrong
        .assets
        .values_mut()
        .for_each(|asset| asset.sha256 = "0".repeat(64));
    let rig = rig(
        home.path(),
        vec![(offer("alpha", "r1", &good), good.clone())],
    );
    install(&rig, None).await;
    let generation = current(home.path()).unwrap();

    let broken = self::rig(home.path(), vec![(wrong, good)]);
    let status = install(&broken, None).await;
    assert_eq!(status.last_error.as_deref(), Some(say::CHECKSUM));
    assert_eq!(current(home.path()), Some(generation.clone()));
    assert_eq!(engines(home.path()), [generation]);
    assert!(
        broken.host.attached().is_some(),
        "the installed engine stays"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_bad_archive_installs_nothing() {
    let other_engine = package_zip("beta", &[]);
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("not a zip", b"not a zip".to_vec(), say::BAD_ARCHIVE),
        (
            "no manifest",
            zip_of(&[("bin/engine.sh", Some(b"#!/bin/sh\n"), 0o755)]),
            say::BAD_ARCHIVE,
        ),
        (
            "a package for another engine",
            other_engine,
            say::BAD_PACKAGE,
        ),
        (
            "a reserved lease file",
            package_zip("alpha", &[(".lease", Some(b"x"), 0o644)]),
            say::BAD_ARCHIVE,
        ),
        (
            "an empty executable",
            zip_of(&[
                (
                    "zlo-engine.json",
                    Some(crate::test_package::manifest("alpha", "generic", &[]).as_bytes()),
                    0o644,
                ),
                (
                    "catalog.json",
                    Some(crate::test_package::OCU_CATALOG.as_bytes()),
                    0o644,
                ),
                ("guidance.md", Some(b"guide"), 0o644),
                ("bin/engine.sh", Some(b""), 0o755),
            ]),
            say::BAD_PACKAGE,
        ),
        (
            "an executable without the executable bit",
            zip_of(&[
                (
                    "zlo-engine.json",
                    Some(crate::test_package::manifest("alpha", "generic", &[]).as_bytes()),
                    0o644,
                ),
                (
                    "catalog.json",
                    Some(crate::test_package::OCU_CATALOG.as_bytes()),
                    0o644,
                ),
                ("guidance.md", Some(b"guide"), 0o644),
                ("bin/engine.sh", Some(b"#!/bin/sh\n"), 0o644),
            ]),
            say::BAD_PACKAGE,
        ),
    ];
    for (what, bytes, error) in cases {
        let home = tempfile::tempdir().unwrap();
        let rig = rig(home.path(), vec![(offer("alpha", "r1", &bytes), bytes)]);
        let status = install(&rig, None).await;
        assert_eq!(status.last_error.as_deref(), Some(error), "{what}");
        assert!(current(home.path()).is_none(), "{what}");
        assert!(engines(home.path()).is_empty(), "{what}: staging cleared");
        assert!(rig.host.attached().is_none(), "{what}");
    }

    // Only folders and regular files are unpacked as such.
    for (mode, plain) in [
        (None, true),
        (Some(0o100_755), true),
        (Some(0o040_755), true),
        (Some(0o755), true),
        (Some(0o010_644), false),
        (Some(0o020_644), false),
        (Some(0o060_644), false),
        (Some(0o140_755), false),
    ] {
        assert_eq!(plain_kind(mode), plain, "{mode:?}");
    }
}

/// Links in a package (macOS frameworks need them) must be relative and stay
/// inside it; nothing is ever written through one.
#[cfg(unix)]
#[tokio::test]
async fn links_stay_inside_the_package() {
    fn with_link(name: &str, target: &str) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        {
            use std::io::Write;
            let mut writer = zip::ZipWriter::new(&mut out);
            let manifest = crate::test_package::manifest("alpha", "generic", &[]);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for (file, body, mode) in [
                ("zlo-engine.json", manifest.as_bytes(), 0o644),
                (
                    "catalog.json",
                    crate::test_package::OCU_CATALOG.as_bytes(),
                    0o644,
                ),
                ("guidance.md", b"guide".as_slice(), 0o644),
                ("bin/engine.sh", b"#!/bin/sh\n".as_slice(), 0o755),
            ] {
                writer
                    .start_file(file, opts.unix_permissions(mode))
                    .unwrap();
                writer.write_all(body).unwrap();
            }
            writer.add_symlink(name, target, opts).unwrap();
            writer.finish().unwrap();
        }
        out.into_inner()
    }
    let inside = with_link("Frameworks/Current", "../bin");
    let home = tempfile::tempdir().unwrap();
    let rig = rig(home.path(), vec![(offer("alpha", "r1", &inside), inside)]);
    assert_eq!(install(&rig, None).await.last_error, None);
    let root = home
        .path()
        .join(PLUGIN_DIR)
        .join(ENGINES_DIR)
        .join(current(home.path()).unwrap());
    assert!(root.join("Frameworks/Current/engine.sh").is_file());

    for (name, target) in [
        ("escape", "../../outside"),
        ("absolute", "/bin"),
        ("deep/up", "../../.."),
        ("dot", "."),
    ] {
        let bytes = with_link(name, target);
        let home = tempfile::tempdir().unwrap();
        let bad = self::rig(home.path(), vec![(offer("alpha", "r1", &bytes), bytes)]);
        let status = install(&bad, None).await;
        assert_eq!(
            status.last_error.as_deref(),
            Some(say::BAD_ARCHIVE),
            "{name}"
        );
    }
    assert!(link_stays_inside(Path::new("a/b/link"), Path::new("../c")));
    assert!(!link_stays_inside(Path::new("link"), Path::new("../c")));
}

/// A plugin folder that is a link (or writable by others) is never written
/// through, and never started from.
#[cfg(unix)]
#[tokio::test]
async fn a_linked_or_shared_plugin_folder_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("plugins")).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), home.path().join(PLUGIN_DIR)).unwrap();
    let rig = alpha(home.path());
    let status = install(&rig, None).await;
    assert_eq!(status.last_error.as_deref(), Some(say::UNSAFE_DIR));
    assert!(
        std::fs::read_dir(elsewhere.path())
            .unwrap()
            .next()
            .is_none()
    );
    assert!(
        rig.fake.asked.lock().unwrap().is_empty(),
        "refused before downloading"
    );

    // A good install whose generation folder later turns world-writable is
    // not started by the next backend.
    let home = tempfile::tempdir().unwrap();
    let rig = alpha(home.path());
    install(&rig, None).await;
    let generation = current(home.path()).unwrap();
    let folder = home
        .path()
        .join(PLUGIN_DIR)
        .join(ENGINES_DIR)
        .join(&generation);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o777)).unwrap();
    let platform = EnginePlatform::current().unwrap();
    assert!(open_generation(home.path(), &generation, platform).is_none());
    let next = alpha(home.path());
    assert_eq!(
        next.plugin.status().state,
        ComputerUsePluginState::NotInstalled
    );
}

/// Another backend holding the home lock: this one refuses, and changes
/// nothing.
#[cfg(unix)]
#[tokio::test]
async fn a_second_backend_cannot_install_at_the_same_time() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths::new(home.path());
    paths.ensure_tree().unwrap();
    let held = lock_home(&paths.plugin()).unwrap();
    let rig = alpha(home.path());
    let status = install(&rig, None).await;
    assert_eq!(status.last_error.as_deref(), Some(say::LOCKED));
    assert!(rig.fake.asked.lock().unwrap().is_empty());
    drop(held);
    assert_eq!(install(&rig, None).await.last_error, None);
}

#[tokio::test]
async fn unknown_unavailable_built_in_and_turned_off_engines_are_refused() {
    let home = tempfile::tempdir().unwrap();
    let rig = alpha(home.path());
    assert_eq!(
        rig.plugin.install(Some("nope")).await.unwrap_err(),
        say::UNKNOWN
    );
    assert_eq!(
        rig.plugin.install(Some("Not An Id")).await.unwrap_err(),
        say::UNKNOWN
    );
    let mut elsewhere = offer("gamma", "r1", b"x");
    elsewhere.assets.clear();
    let rig = self::rig(home.path(), vec![(elsewhere, Vec::new())]);
    assert_eq!(
        rig.plugin.install(Some("gamma")).await.unwrap_err(),
        say::NOT_HERE
    );
    assert!(!rig.plugin.status().engines[0].available);

    // Built in: a package named by the host, never installed or removed here.
    let dir = tempfile::tempdir().unwrap();
    crate::test_package::write_package(dir.path(), "alpha", "generic", "exit 0", &[]);
    let engine = Engine::load(dir.path(), None, EnginePlatform::current().unwrap()).unwrap();
    let host = Arc::new(ComputerUse::from_engine(
        ComputerUseConfig::default(),
        engine,
    ));
    let fake = Arc::new(Fake::default());
    let built_in = HostComputerUsePlugin::for_test(
        Arc::clone(&host),
        Some(home.path().to_path_buf()),
        Vec::new(),
        Arc::clone(&fake) as Arc<dyn EngineDownloader>,
    );
    assert_eq!(built_in.status().state, ComputerUsePluginState::BuiltIn);
    assert!(built_in.status().active);
    assert_eq!(built_in.install(None).await.unwrap_err(), say::BUILT_IN);
    assert_eq!(built_in.remove().await.unwrap_err(), say::BUILT_IN);
    assert!(fake.asked.lock().unwrap().is_empty());
}

#[test]
fn only_well_formed_generations_are_followed() {
    for good in ["alpha-r1-0123456789ab", "a", "x_y.z-1"] {
        assert!(valid_generation(good), "{good}");
    }
    for bad in ["", ".hidden", "../x", "a/b", "a b", &"x".repeat(129)] {
        assert!(!valid_generation(bad), "{bad}");
    }
    let home = tempfile::tempdir().unwrap();
    let plugin_dir = home.path().join(PLUGIN_DIR);
    Paths::new(home.path()).ensure_tree().unwrap();
    // Through the real reader: the tree is trusted, the content is not.
    std::fs::write(plugin_dir.join(CURRENT_FILE), "engine-ok").unwrap();
    assert_eq!(current(home.path()).as_deref(), Some("engine-ok"));
    std::fs::write(plugin_dir.join(CURRENT_FILE), "../../outside").unwrap();
    assert!(current(home.path()).is_none());
    assert!(generation_engine(
        "alpha-r1-x",
        &EngineId::new("alpha").unwrap()
    ));
    assert!(!generation_engine(
        "alphabet-r1-x",
        &EngineId::new("alpha").unwrap()
    ));
}

/// An install from before engine packages (an `.app` without a manifest) is
/// not started: the card offers Install again.
#[cfg(unix)]
#[tokio::test]
async fn an_install_from_before_engine_packages_needs_installing_again() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths::new(home.path());
    paths.ensure_tree().unwrap();
    let legacy = paths.engines().join("engine-v0.7.0-0123");
    std::fs::create_dir_all(legacy.join("ZLO Computer Use.app/Contents/MacOS")).unwrap();
    write_current(&paths, Some("engine-v0.7.0-0123")).unwrap();
    let rig = alpha(home.path());
    assert!(rig.host.attached().is_none());
    assert_eq!(
        rig.plugin.status().state,
        ComputerUsePluginState::NotInstalled
    );
    assert_eq!(install(&rig, None).await.last_error, None);
    assert!(
        !engines(home.path()).contains(&"engine-v0.7.0-0123".to_string()),
        "swept"
    );
}

/// Backend A runs G1 while backend B (same home) moves on: B's installs and
/// removals never delete G1 while A holds its lease; once A lets go, the
/// next sweep does.
#[cfg(unix)]
#[tokio::test]
async fn a_generation_another_backend_runs_is_never_swept() {
    let home = tempfile::tempdir().unwrap();
    let platform = EnginePlatform::current().unwrap();
    let setup = alpha(home.path());
    install(&setup, None).await;
    let g1 = current(home.path()).unwrap();
    // Backend A runs G1 and holds its lease.
    let a_engine = open_generation(home.path(), &g1, platform).unwrap();
    drop(setup);

    let b = alpha(home.path());
    install(&b, None).await;
    assert!(
        engines(home.path()).contains(&g1),
        "A's engine survives B's install"
    );
    remove(&b).await;
    assert!(
        engines(home.path()).contains(&g1),
        "A's engine survives B's removal"
    );
    assert!(a_engine.executable().is_file());

    drop(a_engine);
    let later = alpha(home.path());
    remove(&later).await;
    assert!(engines(home.path()).is_empty());
}

/// Starting follows no link and accepts only this user's folders and a
/// non-empty executable engine, all the way down.
#[cfg(unix)]
#[tokio::test]
async fn a_linked_or_empty_installed_engine_is_never_started() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let platform = EnginePlatform::current().unwrap();
    let rig = alpha(home.path());
    install(&rig, None).await;
    let root = home
        .path()
        .join(PLUGIN_DIR)
        .join(ENGINES_DIR)
        .join(current(home.path()).unwrap());
    let exe = root.join("bin/engine.sh");
    let generation = current(home.path()).unwrap();
    let opens = || open_generation(home.path(), &generation, platform).is_some();
    assert!(opens());

    // The engine replaced by a link to some other program.
    std::fs::remove_file(&exe).unwrap();
    std::os::unix::fs::symlink("/bin/sh", &exe).unwrap();
    assert!(!opens());

    // An empty or non-executable engine.
    std::fs::remove_file(&exe).unwrap();
    std::fs::write(&exe, b"").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!opens());
    std::fs::write(&exe, b"x").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!opens());

    // `bin` as a link to a folder elsewhere.
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(opens());
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::rename(root.join("bin"), elsewhere.path().join("bin")).unwrap();
    std::os::unix::fs::symlink(elsewhere.path().join("bin"), root.join("bin")).unwrap();
    assert!(!opens());
}

/// A sweep moves a generation aside before deleting it, and a leftover from
/// one interrupted mid-delete is cleared by the next.
#[cfg(unix)]
#[tokio::test]
async fn a_half_deleted_generation_is_cleared_and_never_restarted() {
    let home = tempfile::tempdir().unwrap();
    let rig = alpha(home.path());
    install(&rig, None).await;
    let trash = home
        .path()
        .join(PLUGIN_DIR)
        .join(ENGINES_DIR)
        .join(".trash-dead");
    std::fs::create_dir_all(trash.join("bin")).unwrap();
    install(&rig, None).await;
    assert!(!trash.exists());
    assert_eq!(engines(home.path()), [current(home.path()).unwrap()]);
}

#[cfg(unix)]
#[test]
fn an_override_into_the_managed_folder_is_recognised_through_aliases() {
    let home = tempfile::tempdir().unwrap();
    let managed = home.path().join(PLUGIN_DIR).join("engines/g/x");
    std::fs::create_dir_all(&managed).unwrap();
    assert!(is_managed(home.path(), &managed));
    // The same folder reached through a link still counts.
    let alias = tempfile::tempdir().unwrap();
    let link = alias.path().join("cu");
    std::os::unix::fs::symlink(home.path().join(PLUGIN_DIR), &link).unwrap();
    assert!(is_managed(home.path(), &link.join("engines/g/x")));
    assert!(!is_managed(home.path(), Path::new("/usr/bin")));
    // A link in the managed folder to a folder elsewhere is reached through
    // the managed folder: it counts too.
    let outward = managed.join("outward");
    std::os::unix::fs::symlink(alias.path(), &outward).unwrap();
    assert!(is_managed(home.path(), &outward));
}

/// `current` is never read through a link, and an oversized one is ignored.
#[cfg(unix)]
#[tokio::test]
async fn current_is_read_only_as_a_small_plain_file() {
    let home = tempfile::tempdir().unwrap();
    let rig = alpha(home.path());
    install(&rig, None).await;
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

#[test]
fn an_attached_engine_from_an_older_release_offers_an_update() {
    let descriptor = offer("alpha", "r2", b"x");
    assert!(generation_is_release("alpha-r2-abc", &descriptor));
    assert!(!generation_is_release("alpha-r1-abc", &descriptor));
    assert!(!generation_is_release("alpha-r22-abc", &descriptor));
}

/// A zip of a good package plus `extra` entries: `Some(target)` in the
/// third place makes a link.
fn package_with(extra: &[(&str, Option<&str>)]) -> Vec<u8> {
    use std::io::Write;
    let mut out = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut out);
        let manifest = crate::test_package::manifest("alpha", "generic", &[]);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (file, body, mode) in [
            ("zlo-engine.json", manifest.as_bytes(), 0o644),
            (
                "catalog.json",
                crate::test_package::OCU_CATALOG.as_bytes(),
                0o644,
            ),
            ("guidance.md", b"guide".as_slice(), 0o644),
            ("bin/engine.sh", b"#!/bin/sh\n".as_slice(), 0o755),
        ] {
            writer
                .start_file(file, opts.unix_permissions(mode))
                .unwrap();
            writer.write_all(body).unwrap();
        }
        for (name, link) in extra {
            match link {
                Some(target) => writer.add_symlink(*name, *target, opts).unwrap(),
                None => {
                    writer
                        .start_file(*name, opts.unix_permissions(0o644))
                        .unwrap();
                    writer.write_all(b"x").unwrap();
                }
            }
        }
        writer.finish().unwrap();
    }
    out.into_inner()
}

/// Review findings on links and reserved names: a chain of links each
/// inside on paper but resolving out, an entry under a link reached through
/// another case, and the lease name in any form, are all refused.
#[cfg(unix)]
#[tokio::test]
async fn link_chains_case_aliases_and_the_lease_name_are_refused() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "a chain that climbs out once resolved",
            package_with(&[("x/l1", Some("..")), ("x/l2", Some("../x/l1/.."))]),
        ),
        (
            "a file under a link, by another case",
            package_with(&[("Lib", Some("bin")), ("lib/evil", None)]),
        ),
        (
            "a dangling link",
            package_with(&[("gone", Some("nowhere"))]),
        ),
        (
            "the lease name as a folder",
            package_with(&[(".lease/x", None)]),
        ),
        (
            "the lease name in capitals",
            package_with(&[(".LEASE", None)]),
        ),
        (
            "two names that differ only by case",
            package_with(&[("Readme", None), ("README", None)]),
        ),
    ];
    // APFS takes the composed and decomposed spellings of a name as one: a
    // link under the second must not land through a link named by the first.
    #[cfg(target_os = "macos")]
    let cases = {
        let mut cases = cases;
        cases.push((
            "a link under another Unicode spelling of a link",
            package_with(&[("\u{e9}", Some("bin")), ("e\u{301}/x", Some("../bin"))]),
        ));
        cases
    };
    for (what, bytes) in cases {
        let home = tempfile::tempdir().unwrap();
        let outside = home.path().parent().unwrap().to_path_buf();
        let rig = rig(home.path(), vec![(offer("alpha", "r1", &bytes), bytes)]);
        let status = install(&rig, None).await;
        assert_eq!(
            status.last_error.as_deref(),
            Some(say::BAD_ARCHIVE),
            "{what}"
        );
        assert!(current(home.path()).is_none(), "{what}");
        assert!(engines(home.path()).is_empty(), "{what}: staging cleared");
        assert!(
            !outside.join("evil").exists(),
            "{what}: nothing written outside"
        );
    }
}

/// `descriptor` as its repository publishes it with a release.
fn published(descriptor: &EngineDescriptor) -> Vec<u8> {
    let assets: serde_json::Map<String, serde_json::Value> = descriptor
        .assets
        .iter()
        .map(|(platform, asset)| {
            (
                serde_json::to_value(platform)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string(),
                serde_json::json!({"url": asset.url, "sha256": asset.sha256}),
            )
        })
        .collect();
    serde_json::json!({
        "engine": descriptor.engine.as_str(),
        "name": descriptor.name,
        "summary": descriptor.summary,
        "source": descriptor.source,
        "release": descriptor.release,
        "assets": assets,
        "hosts": descriptor.hosts,
    })
    .to_string()
    .into_bytes()
}

/// Publish `release` of `shipped`'s engine in the fake repository: its
/// descriptor as latest, signed by `signer` (unsigned with `None`), and its
/// package.
fn publish(
    rig: &Rig,
    shipped: &EngineDescriptor,
    release: &EngineDescriptor,
    signer: Option<&ed25519_dalek::SigningKey>,
    package: Vec<u8>,
) {
    let raw = published(release);
    let mut files = rig.fake.files.lock().unwrap();
    if let Some(signer) = signer {
        files.insert(
            crate::updates::signature_url(shipped, &release.release),
            signature(signer, &raw),
        );
    }
    files.insert(crate::updates::latest_url(shipped), raw);
    let url = release
        .asset(EnginePlatform::current())
        .unwrap()
        .url
        .clone();
    files.insert(url, package);
}

#[cfg(unix)]
#[tokio::test]
async fn a_newer_release_in_the_engines_repository_is_offered_and_update_installs_it() {
    let home = tempfile::tempdir().unwrap();
    let rig = alpha(home.path());
    install(&rig, Some("alpha")).await;
    assert!(!rig.plugin.status().engines[0].update_available);

    // The repository publishes r2 after this ZLO shipped with r1.
    let bytes = package_zip("alpha", &[]);
    let r1 = offer("alpha", "r1", &bytes);
    let r2 = offer("alpha", "r2", &bytes);
    publish(&rig, &r1, &r2, Some(&release_signer()), bytes);
    rig.plugin.check_for_updates().await;
    let status = rig.plugin.status();
    assert_eq!(status.engines[0].release, "r2");
    assert!(status.engines[0].update_available, "Update shows");
    let asked = rig.fake.asked.lock().unwrap().clone();
    let check = asked
        .iter()
        .find(|(url, _, _)| url.ends_with("/releases/latest/download/alpha.json"))
        .expect("the release was looked up");
    assert_eq!(check.1, r1.hosts, "only the shipped hosts");
    assert_eq!(check.2, crate::updates::MAX_DESCRIPTOR_BYTES);

    // Update is Install of the engine in use.
    let status = install(&rig, Some("alpha")).await;
    assert_eq!(status.last_error, None);
    assert!(current(home.path()).unwrap().starts_with("alpha-r2-"));
    assert_eq!(status.release, "r2");
    assert!(!status.engines[0].update_available);
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_release_check_keeps_the_shipped_release_and_is_not_repeated_at_once() {
    let home = tempfile::tempdir().unwrap();
    let rig = alpha(home.path());
    // Nothing published: the read fails.
    rig.plugin.check_for_updates().await;
    rig.plugin.check_for_updates().await;
    let checks = rig
        .fake
        .asked
        .lock()
        .unwrap()
        .iter()
        .filter(|(url, _, _)| url.contains("/releases/latest/"))
        .count();
    assert_eq!(checks, 1, "a failed check waits before trying again");
    let status = rig.plugin.status();
    assert_eq!(status.engines[0].release, "r1");
    let status = install(&rig, Some("alpha")).await;
    assert_eq!(status.last_error, None);
    assert!(current(home.path()).unwrap().starts_with("alpha-r1-"));
}

#[cfg(unix)]
#[tokio::test]
async fn a_repository_release_for_another_engine_is_never_offered() {
    let home = tempfile::tempdir().unwrap();
    let rig = alpha(home.path());
    let bytes = package_zip("alpha", &[]);
    let r1 = offer("alpha", "r1", &bytes);
    let mut other = offer("beta", "r9", &bytes);
    other.source = r1.source.clone();
    publish(&rig, &r1, &other, Some(&release_signer()), bytes);
    rig.plugin.check_for_updates().await;
    assert_eq!(rig.plugin.status().engines[0].release, "r1");
}

/// Taking over the repository is not enough: a release without the
/// signer's signature, or signed by any other key, is never offered.
#[cfg(unix)]
#[tokio::test]
async fn an_unsigned_or_wrongly_signed_release_is_never_offered() {
    let impostor = ed25519_dalek::SigningKey::from_bytes(&[8u8; 32]);
    for signer in [None, Some(&impostor)] {
        let home = tempfile::tempdir().unwrap();
        let rig = alpha(home.path());
        let bytes = package_zip("alpha", &[]);
        let r1 = offer("alpha", "r1", &bytes);
        publish(&rig, &r1, &offer("alpha", "r2", &bytes), signer, bytes);
        rig.plugin.check_for_updates().await;
        let status = rig.plugin.status();
        assert_eq!(
            status.engines[0].release,
            "r1",
            "signer {:?}",
            signer.is_some()
        );
        assert!(!status.engines[0].update_available);
    }
}

/// An engine that names no signing key updates only with ZLO: its
/// repository is not even asked.
#[cfg(unix)]
#[tokio::test]
async fn an_engine_without_signing_keys_is_not_checked() {
    let home = tempfile::tempdir().unwrap();
    let bytes = package_zip("alpha", &[]);
    let mut r1 = offer("alpha", "r1", &bytes);
    r1.signing_keys.clear();
    let rig = rig(home.path(), vec![(r1, bytes)]);
    rig.plugin.check_for_updates().await;
    let asked = rig.fake.asked.lock().unwrap().len();
    assert_eq!(asked, 0);
}
