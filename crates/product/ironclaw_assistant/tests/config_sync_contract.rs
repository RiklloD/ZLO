//! Configuration sync at the service seam: two hosts ("mac" and "box") with
//! their own `config.toml` and `SYSTEM.md`, one snapshot exported from the
//! first and applied to the second. Covers the file-backed domains
//! (`config`, `prompts`); the store-backed ones are covered where their
//! stores are assembled.

#![deny(clippy::let_underscore_must_use)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_assistant::config_sync::ConfigSyncService;
use ironclaw_assistant::config_sync::config::ConfigDomainHandler;
use ironclaw_assistant::config_sync::notes::{SettingsNotes, SyncNotes};
use ironclaw_assistant::config_sync::prompts::PromptsDomainHandler;
use ironclaw_assistant::device_roles::DeviceRolesStore;
use ironclaw_host_api::ids::{TenantId, UserId};
use ironclaw_product_contracts::config_sync::{
    ConfigSyncApplyRequest, ConfigSyncDomain, ConfigSyncDomainPayload, ConfigSyncExportRequest,
    DomainApplyStatus,
};
use ironclaw_product_contracts::device_roles::{DeviceRoles, DeviceRolesService};
use ironclaw_product_contracts::environment_access::{
    DeviceGrant, DeviceId, DeviceList, EnvironmentAccessError, EnvironmentAccessService,
    EnvironmentId, EnvironmentIdentity, PairClient, PairedDevice, PairingCodeIssued,
    PairingCodeRequest,
};
use ironclaw_product_contracts::surface::ProductSurfaceCaller;

/// Only the installation's identity is asked of it here.
struct Identity(&'static str);

#[async_trait]
impl EnvironmentAccessService for Identity {
    async fn environment(&self) -> Result<EnvironmentIdentity, EnvironmentAccessError> {
        Ok(EnvironmentIdentity {
            environment_id: EnvironmentId::new(self.0).expect("environment id"),
            label: "test".into(),
        })
    }
    async fn issue_pairing_code(
        &self,
        _: PairingCodeRequest,
    ) -> Result<PairingCodeIssued, EnvironmentAccessError> {
        Err(EnvironmentAccessError::InvalidCode)
    }
    async fn redeem_pairing_code(
        &self,
        _: &str,
        _: PairClient,
    ) -> Result<PairedDevice, EnvironmentAccessError> {
        Err(EnvironmentAccessError::InvalidCode)
    }
    async fn pair_tailnet_owner(
        &self,
        _: &str,
        _: PairClient,
    ) -> Result<PairedDevice, EnvironmentAccessError> {
        Err(EnvironmentAccessError::InvalidCode)
    }
    async fn authenticate_device(
        &self,
        _: &str,
    ) -> Result<Option<DeviceGrant>, EnvironmentAccessError> {
        Ok(None)
    }
    async fn list_devices(
        &self,
        _: Option<&DeviceId>,
    ) -> Result<DeviceList, EnvironmentAccessError> {
        Err(EnvironmentAccessError::DeviceNotFound)
    }
    async fn revoke_device(&self, _: &DeviceId) -> Result<(), EnvironmentAccessError> {
        Err(EnvironmentAccessError::DeviceNotFound)
    }
}

struct Host {
    _dir: tempfile::TempDir,
    config: PathBuf,
    prompt: PathBuf,
    notes: Arc<dyn SyncNotes>,
    service: ConfigSyncService,
}

fn host(environment_id: &'static str, config_toml: &str, system_md: &str) -> Host {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config.toml");
    std::fs::write(&config, config_toml).expect("config");
    let prompt = dir.path().join("system/prompts/default-system.md");
    std::fs::create_dir_all(prompt.parent().expect("parent")).expect("dirs");
    std::fs::write(&prompt, system_md).expect("prompt");
    let notes: Arc<dyn SyncNotes> = Arc::new(SettingsNotes::new(Arc::new(
        ironclaw_filesystem::InMemoryBackend::new(),
    )));
    let service = ConfigSyncService::new(
        Arc::new(Identity(environment_id)),
        dir.path().display().to_string(),
        dir.path().join("home").display().to_string(),
        notes.clone(),
    )
    .with_handler(Arc::new(ConfigDomainHandler::new(config.clone())))
    .with_handler(Arc::new(PromptsDomainHandler::new(
        dir.path().to_path_buf(),
        prompt.clone(),
    )));
    Host {
        _dir: dir,
        config,
        prompt,
        notes,
        service,
    }
}

/// A host whose texts were written after sync first looked at it: they are
/// edits, later than anything another host held before sync.
async fn edited_host(environment_id: &'static str, config_toml: &str, system_md: &str) -> Host {
    let host = host(environment_id, "", "");
    host.service
        .export(caller(), ConfigSyncExportRequest::default())
        .await
        .expect("first look");
    std::fs::write(&host.config, config_toml).expect("config");
    std::fs::write(&host.prompt, system_md).expect("prompt");
    host
}

fn caller() -> ProductSurfaceCaller {
    ProductSurfaceCaller::new(
        TenantId::new("tenant-a").expect("tenant"),
        UserId::new("alice").expect("user"),
        None,
        None,
    )
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).expect("read")
}

const MAC: &str = "0f6c2d0e-3b0a-4a51-9b7e-6b1c8f1f2a10";
const BOX: &str = "1a7d3e1f-4c1b-4b62-8c8f-7c2d9a2a3b21";

#[tokio::test]
async fn a_snapshot_from_one_host_lands_on_the_other_and_keeps_its_local_sections() {
    let boxed = host(
        BOX,
        "[webui]\nlisten_port = 9090\n\n[remote]\nenabled = true\nowner_logins = [\"box@example.com\"]\ntailnet_url = \"https://box.tail0000.ts.net\"\n\n[budget]\nuser_daily_usd = 5.0\n",
        "You are the box's assistant.\n",
    );
    let mac = edited_host(
        MAC,
        "[webui]\nlisten_port = 3000\n\n[budget]\nuser_daily_usd = 25.0\n\n[runner]\nworker_count = 4\n",
        "You are the Mac's assistant.\n",
    )
    .await;

    let before = boxed
        .service
        .manifest(caller(), false)
        .await
        .expect("manifest");
    let source = mac
        .service
        .manifest(caller(), false)
        .await
        .expect("manifest");
    assert_ne!(
        before.domains[&ConfigSyncDomain::Config].hash,
        source.domains[&ConfigSyncDomain::Config].hash
    );
    assert_eq!(source.environment_id, MAC);

    let snapshot = mac
        .service
        .export(caller(), ConfigSyncExportRequest::default())
        .await
        .expect("export");
    assert_eq!(snapshot.source_environment_id, MAC);
    let report = boxed
        .service
        .apply(
            caller(),
            ConfigSyncApplyRequest {
                snapshot: snapshot.clone(),
                domains: Vec::new(),
                merge_back: false,
                primary: None,
                roles: None,
            },
        )
        .await
        .expect("apply");
    assert_eq!(report.target_environment_id, BOX);
    for domain in [ConfigSyncDomain::Config, ConfigSyncDomain::Prompts] {
        assert_eq!(
            report.domains[&domain].status,
            DomainApplyStatus::Applied,
            "{domain}"
        );
    }
    assert!(
        report.restart_required.iter().any(|s| s == "budget"),
        "a changed budget needs a restart: {:?}",
        report.restart_required
    );

    // The portable sections arrived; the box's own listener, remote access
    // and runner (how this machine runs turns) are what they were.
    let text = read(&boxed.config);
    assert!(text.contains("user_daily_usd = 25.0"), "{text}");
    assert!(!text.contains("worker_count = 4"), "{text}");
    assert!(text.contains("listen_port = 9090"), "{text}");
    assert!(text.contains("box@example.com"), "{text}");
    assert!(!text.contains("listen_port = 3000"), "{text}");
    assert_eq!(read(&boxed.prompt), "You are the Mac's assistant.\n");
    // The source is untouched.
    assert!(read(&mac.config).contains("listen_port = 3000"));

    // Now equal: the manifests agree, and a second apply changes nothing.
    let after = boxed
        .service
        .manifest(caller(), false)
        .await
        .expect("manifest");
    for domain in [ConfigSyncDomain::Config, ConfigSyncDomain::Prompts] {
        assert_eq!(after.domains[&domain].hash, source.domains[&domain].hash);
    }
    let again = boxed
        .service
        .apply(
            caller(),
            ConfigSyncApplyRequest {
                snapshot,
                domains: Vec::new(),
                merge_back: false,
                primary: None,
                roles: None,
            },
        )
        .await
        .expect("apply again");
    for domain in [ConfigSyncDomain::Config, ConfigSyncDomain::Prompts] {
        assert_eq!(
            again.domains[&domain].status,
            DomainApplyStatus::SkippedUnchanged,
            "{domain}"
        );
    }
    assert!(again.restart_required.is_empty());
}

/// Each computer runs on the default model it is signed in to, and keeps
/// its own `[runner]`: a Mac on `openai_codex` never moves the box off its
/// working default, other `[llm]` slots still travel, and a stamp left from
/// when `[runner]` still travelled is dropped instead of being sent as a
/// dated removal (which an older peer would act on).
#[tokio::test]
async fn the_default_model_and_formerly_portable_sections_stay_on_each_computer() {
    let boxed = host(
        BOX,
        "[llm.default]\nprovider_id = \"antigravity\"\n\n[runner]\npoll_interval_ms = 7\n",
        "",
    );
    let mac = edited_host(
        MAC,
        "[llm.default]\nprovider_id = \"openai_codex\"\n\n[llm.mission]\nprovider_id = \"anthropic\"\n\n[budget]\nuser_daily_usd = 3.0\n",
        "",
    )
    .await;
    // The Mac's record from an older build, when `[runner]` still travelled.
    mac.notes
        .write(
            &["stamps", "config"],
            br#"{"runner":{"hash":"sha256:old","at":5,"agreed":true}}"#,
        )
        .await
        .expect("legacy record");

    let snapshot = mac
        .service
        .export(
            caller(),
            ConfigSyncExportRequest {
                domains: vec![ConfigSyncDomain::Config],
                ..Default::default()
            },
        )
        .await
        .expect("export");
    let Some(ConfigSyncDomainPayload::Config(payload)) =
        snapshot.domains.get(&ConfigSyncDomain::Config)
    else {
        panic!("config payload: {snapshot:?}");
    };
    assert!(
        !payload.stamps.contains_key("runner"),
        "no removal of a machine-local section is sent: {:?}",
        payload.stamps
    );
    // The default travels; a receiver without its provider set up keeps its own.
    let llm = payload.sections.get("llm").expect("llm travels");
    assert!(llm.get("default").is_some(), "{llm}");
    assert!(llm.get("mission").is_some(), "{llm}");
    let record = mac
        .notes
        .read(&["stamps", "config"])
        .await
        .expect("record")
        .expect("saved");
    assert!(
        !String::from_utf8_lossy(&record).contains("runner"),
        "the stale record is pruned"
    );

    // Even a tombstone sent by a peer that still has one is ignored.
    let mut snapshot = snapshot;
    if let Some(ConfigSyncDomainPayload::Config(payload)) =
        snapshot.domains.get_mut(&ConfigSyncDomain::Config)
    {
        payload.stamps.insert("runner".into(), i64::MAX / 2);
    }
    boxed
        .service
        .apply(
            caller(),
            ConfigSyncApplyRequest {
                snapshot,
                domains: Vec::new(),
                merge_back: false,
                primary: None,
                roles: None,
            },
        )
        .await
        .expect("apply");
    let text = read(&boxed.config);
    assert!(text.contains("antigravity"), "own default kept: {text}");
    assert!(!text.contains("openai_codex"), "{text}");
    assert!(text.contains("anthropic"), "mission slot arrived: {text}");
    assert!(text.contains("user_daily_usd = 3.0"), "{text}");
    assert!(
        text.contains("poll_interval_ms = 7"),
        "own runner kept: {text}"
    );
    let record = boxed
        .notes
        .read(&["stamps", "config"])
        .await
        .expect("record")
        .unwrap_or_default();
    assert!(!String::from_utf8_lossy(&record).contains("runner"));

    // Upgrading a default-only `[llm.default]` node with a legacy `llm` stamp
    // must forget that stamp rather than emitting a dated removal tombstone.
    let default_only = host(
        MAC,
        "[llm.default]\nprovider_id = \"openai_codex\"\nmodel = \"gpt-6.1-sol\"\n",
        "Mac prompt\n",
    );
    default_only
        .notes
        .write(
            &["stamps", "config"],
            br#"{"llm":{"hash":"sha256:old","at":5,"agreed":true}}"#,
        )
        .await
        .expect("seed legacy llm stamp");
    let snap = default_only
        .service
        .export(caller(), ConfigSyncExportRequest::default())
        .await
        .expect("export default-only");
    let ConfigSyncDomainPayload::Config(cfg) = &snap.domains[&ConfigSyncDomain::Config] else {
        panic!("expected config payload");
    };
    assert!(
        !cfg.stamps.contains_key("llm"),
        "default-only [llm.default] must not emit an llm removal tombstone: {:?}",
        cfg.stamps
    );
}

#[tokio::test]
async fn only_the_asked_domains_are_applied() {
    let boxed = host(BOX, "[budget]\nuser_daily_usd = 5.0\n", "Box prompt\n");
    let mac = edited_host(MAC, "[budget]\nuser_daily_usd = 25.0\n", "Mac prompt\n").await;
    let snapshot = mac
        .service
        .export(caller(), ConfigSyncExportRequest::default())
        .await
        .expect("export");
    boxed
        .service
        .apply(
            caller(),
            ConfigSyncApplyRequest {
                snapshot,
                domains: vec![ConfigSyncDomain::Prompts],
                merge_back: false,
                primary: None,
                roles: None,
            },
        )
        .await
        .expect("apply");
    assert_eq!(read(&boxed.prompt), "Mac prompt\n");
    assert!(read(&boxed.config).contains("user_daily_usd = 5.0"));
}

// ── store-backed domains: profiles and orchestrator settings ─────────────

use ironclaw_assistant::config_sync::orchestrator_settings::OrchestratorSettingsDomainHandler;
use ironclaw_assistant::config_sync::profile_files::ProfileFilesDomainHandler;
use ironclaw_assistant::config_sync::profiles::ProfilesDomainHandler;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_product_contracts::profiles::ProfileSettings;

struct StoreHost {
    _dir: tempfile::TempDir,
    home: String,
    engine: Arc<Engine>,
    service: ConfigSyncService,
}

async fn store_host(environment_id: &'static str) -> StoreHost {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .expect("db"),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).expect("runtime"));
    let engine = Engine::open_libsql(runtime, "ironclaw")
        .await
        .expect("engine");
    let home = dir.path().join("home").display().to_string();
    let service = ConfigSyncService::new(
        Arc::new(Identity(environment_id)),
        dir.path().join("zlo").display().to_string(),
        home.clone(),
        std::sync::Arc::new(ironclaw_assistant::config_sync::notes::SettingsNotes::new(
            std::sync::Arc::new(ironclaw_filesystem::InMemoryBackend::new()),
        )),
    )
    .with_handler(Arc::new(ProfilesDomainHandler::new(Arc::clone(&engine))))
    .with_handler(Arc::new(ProfileFilesDomainHandler::new(Arc::clone(
        &engine,
    ))))
    .with_handler(Arc::new(OrchestratorSettingsDomainHandler::new(
        Arc::clone(&engine),
    )));
    StoreHost {
        _dir: dir,
        home,
        engine,
        service,
    }
}

fn owner() -> ProfileOwner {
    ProfileOwner {
        tenant_id: TenantId::new("tenant-a").expect("tenant"),
        user_id: UserId::new("alice").expect("user"),
    }
}

fn profile(name: &str, soul: &str, folder: Option<String>) -> ProfileSettings {
    ProfileSettings {
        display_name: name.into(),
        soul: soul.into(),
        working_folder: folder,
        ..ProfileSettings::default()
    }
}

async fn profile_of(host: &StoreHost, id: &str) -> Option<ProfileSettings> {
    host.engine
        .store()
        .list_profiles_for_sync(&owner())
        .await
        .expect("profiles")
        .into_iter()
        .find(|p| p.profile_id.as_str() == id)
        .map(|p| p.settings)
}

#[tokio::test]
async fn profiles_and_settings_take_the_later_edit_and_keep_what_only_one_side_has() {
    let mac = store_host(MAC).await;
    let boxed = store_host(BOX).await;
    let id = |raw: &str| ironclaw_orchestrator::model::ProfileId::new(raw).expect("profile id");
    // The box: a profile of its own, and the same id with other words.
    boxed
        .engine
        .store()
        .create_profile(&owner(), &id("box-only"), &profile("Box only", "", None))
        .await
        .expect("box profile");
    boxed
        .engine
        .store()
        .create_profile(
            &owner(),
            &id("research"),
            &profile("Old name", "Old.", None),
        )
        .await
        .expect("box research");
    // Sync looks at the Mac, then the person edits there: the Mac's
    // edits are the later ones.
    mac.service
        .export(caller(), ConfigSyncExportRequest::default())
        .await
        .expect("first look");
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;

    // The Mac: a profile working in a folder under its home, and a setting.
    mac.engine
        .store()
        .create_profile(
            &owner(),
            &id("research"),
            &profile(
                "Research",
                "Be thorough.",
                Some(format!("{}/src/research", mac.home)),
            ),
        )
        .await
        .expect("mac profile");
    mac.engine
        .store()
        .set_settings(&serde_json::json!({
            "max_depth": 7,
            "model_picker": {
                "hiddenProviders": ["mac-removed-cli"],
                "favorites": [{"provider": "claude", "model": "opus"}],
            },
        }))
        .await
        .expect("mac settings");
    // Which CLIs the box removed is the box's own.
    boxed
        .engine
        .store()
        .set_settings(&serde_json::json!({
            "model_picker": { "hiddenProviders": ["box-removed-cli"] },
        }))
        .await
        .expect("box settings");

    let snapshot = mac
        .service
        .export(caller(), ConfigSyncExportRequest::default())
        .await
        .expect("export");
    // Nothing of the Mac's own home leaves it.
    let wire = serde_json::to_string(&snapshot).expect("json");
    assert!(
        !wire.contains(&mac.home),
        "home paths are tokens on the wire"
    );
    assert!(
        !wire.contains("mac-removed-cli"),
        "the hidden-provider list is machine-local"
    );

    let report = boxed
        .service
        .apply(
            caller(),
            ConfigSyncApplyRequest {
                snapshot: snapshot.clone(),
                domains: Vec::new(),
                merge_back: false,
                primary: None,
                roles: None,
            },
        )
        .await
        .expect("apply");
    assert_eq!(
        report.domains[&ConfigSyncDomain::Profiles].status,
        DomainApplyStatus::Applied
    );

    // The Mac's version won, with its folder under the box's home.
    let research = profile_of(&boxed, "research").await.expect("research");
    assert_eq!(research.display_name, "Research");
    assert_eq!(research.soul, "Be thorough.");
    assert_eq!(
        research.working_folder.as_deref(),
        Some(format!("{}/src/research", boxed.home).as_str())
    );
    // What only the box had is still there.
    assert!(profile_of(&boxed, "box-only").await.is_some());
    let settings = boxed.engine.store().settings().await.expect("settings");
    assert_eq!(settings.max_depth, 7);
    assert_eq!(settings.model_picker.favorites.len(), 1);
    assert_eq!(
        settings.model_picker.hidden_providers,
        ["box-removed-cli".to_string()]
    );

    // A second apply finds nothing to do.
    let again = boxed
        .service
        .apply(
            caller(),
            ConfigSyncApplyRequest {
                snapshot,
                domains: Vec::new(),
                merge_back: false,
                primary: None,
                roles: None,
            },
        )
        .await
        .expect("apply again");
    for domain in [
        ConfigSyncDomain::Profiles,
        ConfigSyncDomain::OrchestratorSettings,
    ] {
        assert_eq!(
            again.domains[&domain].status,
            DomainApplyStatus::SkippedUnchanged,
            "{domain}"
        );
    }
}

// ── a profile's folder: once, then each computer's own ───────────────────

use ironclaw_product_contracts::config_sync_engine::{PassOptions, SyncEnd, SyncMemo, sync_pair};
use serde_json::{Value, json};

#[async_trait]
impl SyncEnd for StoreHost {
    type Error = String;

    async fn manifest(&self, fresh: bool) -> Result<Value, String> {
        let manifest = self.service.manifest(caller(), fresh).await;
        serde_json::to_value(manifest.map_err(|e| e.to_string())?).map_err(|e| e.to_string())
    }
    async fn export(&self, request: &Value) -> Result<Value, String> {
        let request = serde_json::from_value(request.clone()).map_err(|e| e.to_string())?;
        let snapshot = self.service.export(caller(), request).await;
        serde_json::to_value(snapshot.map_err(|e| e.to_string())?).map_err(|e| e.to_string())
    }
    async fn apply(&self, request: &Value) -> Result<Value, String> {
        let request = serde_json::from_value(request.clone()).map_err(|e| e.to_string())?;
        let report = self.service.apply(caller(), request).await;
        serde_json::to_value(report.map_err(|e| e.to_string())?).map_err(|e| e.to_string())
    }
}

/// Passes from `here` until one finds nothing to carry; every warning said.
async fn settle(here: &StoreHost, other: &StoreHost) -> Vec<String> {
    let mut memo = SyncMemo::new();
    let mut warnings = Vec::new();
    for _ in 0..5 {
        let (report, settled) = sync_pair(here, other, memo, PassOptions::default())
            .await
            .expect("pass");
        memo = settled;
        let Some(report) = report else {
            return warnings;
        };
        warnings.extend(report.warnings);
    }
    panic!("the passes never settled");
}

async fn save(host: &StoreHost, id: &str, settings: &ProfileSettings) {
    let id = ironclaw_orchestrator::model::ProfileId::new(id).expect("profile id");
    let store = host.engine.store();
    if store.update_profile(&owner(), &id, settings).await.is_err() {
        store
            .create_profile(&owner(), &id, settings)
            .await
            .expect("profile");
    }
}

fn put(root: &str, path: &str, bytes: &[u8]) {
    let path = Path::new(root).join(path);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    std::fs::write(path, bytes).expect("file");
}

/// A move to the other garden made on one computer reaches the one that slept,
/// and leaves its own folder for the profile alone.
#[tokio::test]
async fn a_profile_stands_in_the_same_garden_on_both_computers() {
    let mac = store_host(MAC).await;
    let boxed = store_host(BOX).await;
    let on_mac = profile("Luft", "", Some(format!("{}/Luft", mac.home)));
    save(&mac, "luft", &on_mac).await;
    settle(&mac, &boxed).await;
    let own = format!("{}/Dev/Luft", boxed.home);
    for in_games in [true, false] {
        let moved = ProfileSettings {
            in_games,
            ..profile("Luft", "", Some(own.clone()))
        };
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        save(&boxed, "luft", &moved).await;
        settle(&mac, &boxed).await;
        assert_eq!(profile_of(&boxed, "luft").await, Some(moved));
        let there = profile_of(&mac, "luft").await.expect("luft");
        assert_eq!(there.in_games, in_games);
        assert_eq!(there.working_folder, on_mac.working_folder);
    }
}

/// Whichever computer's app carries, the one that lacks the folder is filled.
async fn a_folder_arrives_once(box_carries: bool) {
    let mac = store_host(MAC).await;
    let boxed = store_host(BOX).await;
    let folder = format!("{}/Documents/ESR", mac.home);
    // More than a page holds, in several pieces.
    let large: Vec<u8> = (0..5_000_000u32).map(|i| (i % 251) as u8).collect();
    put(&folder, "sources/large.pdf", &large);
    put(&folder, "sources-old.txt", b"old");
    put(&folder, "proposal/é ü.md", b"text");
    put(&folder, "empty", b"");
    put(&folder, "node_modules/x/index.js", b"made again");
    put(
        &format!("{}/.ironclaw/profiles/esr-2", mac.home),
        "notes.md",
        b"two",
    );
    save(&mac, "esr", &profile("ESR", "", Some(folder.clone()))).await;
    save(&mac, "esr-2", &profile("Second", "", None)).await;

    let (here, other) = if box_carries {
        (&boxed, &mac)
    } else {
        (&mac, &boxed)
    };
    assert_eq!(settle(here, other).await, Vec::<String>::new());
    let there = Path::new(&boxed.home).join("Documents/ESR");
    assert!(std::fs::read(there.join("sources/large.pdf")).expect("large") == large);
    assert_eq!(read(&there.join("sources-old.txt")), "old");
    assert_eq!(read(&there.join("proposal/é ü.md")), "text");
    assert_eq!(read(&there.join("empty")), "");
    assert!(!there.join("node_modules").exists());
    let second = Path::new(&boxed.home).join(".ironclaw/profiles/esr-2/notes.md");
    assert_eq!(read(&second), "two");

    // From here on the files and the folder are each computer's own.
    put(&folder, "later.txt", b"mac only");
    let own = format!("{}/Uni/ESR", boxed.home);
    save(&boxed, "esr", &profile("ESR", "", Some(own.clone()))).await;
    settle(here, other).await;
    let mac_words = profile("ESR", "Be brief.", Some(folder.clone()));
    save(&mac, "esr", &mac_words).await;
    settle(here, other).await;
    let on_box = profile_of(&boxed, "esr").await.expect("esr");
    assert_eq!(on_box.soul, "Be brief.");
    assert_eq!(on_box.working_folder.as_deref(), Some(own.as_str()));
    assert_eq!(profile_of(&mac, "esr").await, Some(mac_words));
    assert!(!there.join("later.txt").exists());
    assert!(!Path::new(&own).exists());
}

#[tokio::test]
async fn a_profile_folder_arrives_once_when_its_own_computer_carries() {
    a_folder_arrives_once(false).await;
}

#[tokio::test]
async fn a_profile_folder_arrives_once_when_the_other_computer_carries() {
    a_folder_arrives_once(true).await;
}

#[tokio::test]
async fn a_profile_uses_the_checkout_that_is_already_there() {
    let mac = store_host(MAC).await;
    let boxed = store_host(BOX).await;
    let config = b"[remote \"origin\"]\n\turl = https://git.invalid/ana/zlo.git\n";
    put(&mac.home, "ironclaw/.git/config", config);
    put(&boxed.home, "ZLO/.git/config", config);
    let folder = format!("{}/ironclaw", mac.home);
    save(&mac, "builder", &profile("Builder", "", Some(folder))).await;
    // On a drive the box does not have: nothing is made up for it.
    let drive = "Library/CloudStorage/GoogleDrive-ana@example.com/My Drive/Thesis";
    put(&mac.home, &format!("{drive}/a.md"), b"a");
    let folder = format!("{}/{drive}", mac.home);
    save(&mac, "thesis", &profile("Thesis", "", Some(folder))).await;

    let warnings = settle(&mac, &boxed).await;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("synced drive"));
    let folder_of = |p: Option<ProfileSettings>| p.expect("profile").working_folder;
    assert_eq!(
        folder_of(profile_of(&boxed, "builder").await),
        Some(format!("{}/ZLO", boxed.home))
    );
    assert!(!Path::new(&boxed.home).join("ironclaw").exists());
    assert_eq!(
        folder_of(profile_of(&boxed, "thesis").await),
        Some(format!("{}/Google Drive/Thesis", boxed.home))
    );
    assert!(!Path::new(&boxed.home).join("Google Drive").exists());
}

#[tokio::test]
async fn an_interrupted_folder_goes_on_and_a_clone_that_fails_is_copied() {
    let mac = store_host(MAC).await;
    let boxed = store_host(BOX).await;
    let folder = format!("{}/Dev/game", mac.home);
    let config = b"[remote \"origin\"]\n\turl = file:///nowhere/at/all.git\n";
    put(&folder, ".git/config", config);
    put(&folder, "a.bin", &vec![7u8; 4_000_000]);
    put(&folder, "z.txt", b"last");
    save(&mac, "game", &profile("Game", "", Some(folder))).await;
    settle(&mac, &boxed).await;
    // The clone fails in the background; then the box waits for the files.
    let marker = format!("game/{}", '\u{10FFFF}');
    let ask = json!({ "domains": ["profile_files"], "index_only": true });
    let held = |index: &Value| {
        index["domains"]["profile_files"]["items"][0]["hash"]
            .as_str()
            .map(str::to_string)
    };
    let mut wanted = None;
    for _ in 0..200 {
        wanted = held(&boxed.export(&ask).await.expect("index"));
        if wanted.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(wanted.as_deref(), Some("wanted:"));
    // One page arrives, then the connection goes.
    let page = mac
        .export(&json!({ "domains": ["profile_files"], "have": { marker: "wanted:" } }))
        .await
        .expect("page");
    assert!(page["domains"]["profile_files"]["next"].is_string());
    let body = json!({ "snapshot": page, "domains": ["profile_files"] });
    boxed.apply(&body).await.expect("apply");
    let there = Path::new(&boxed.home).join("Dev/game");
    assert_eq!(std::fs::read_dir(&there).expect("folder").count(), 0);
    let held = held(&boxed.export(&ask).await.expect("index")).expect("still waits");
    assert!(held.starts_with("wanted:game/a.bin"), "{held:?}");

    settle(&mac, &boxed).await;
    assert!(std::fs::read(there.join("a.bin")).expect("a") == vec![7u8; 4_000_000]);
    assert_eq!(read(&there.join("z.txt")), "last");
    assert!(there.join(".git/config").exists());

    // A copy given up half way leaves nothing behind.
    let folder = format!("{}/Dev/big", mac.home);
    put(&folder, "a.bin", &vec![7u8; 4_000_000]);
    save(&mac, "big", &profile("Big", "", Some(folder))).await;
    let mut memo = SyncMemo::new();
    let (_, settled) = sync_pair(&mac, &boxed, memo, PassOptions::default())
        .await
        .expect("profiles");
    memo = settled;
    assert!(!memo.contains_key(&ConfigSyncDomain::ProfileFiles));
    let marker = format!("big/{}", '\u{10FFFF}');
    let mut page = mac
        .export(&json!({ "domains": ["profile_files"], "have": { marker.clone(): "wanted:" } }))
        .await
        .expect("page");
    let end = json!({ "key": marker, "hash": "left:it grew", "files": [] });
    page["domains"]["profile_files"]["items"]
        .as_array_mut()
        .expect("items")
        .push(end);
    let body = json!({ "snapshot": page, "domains": ["profile_files"] });
    let report = boxed.apply(&body).await.expect("apply");
    assert!(report.to_string().contains("it grew"));
    let there = Path::new(&boxed.home).join("Dev/big");
    assert_eq!(std::fs::read_dir(&there).expect("folder").count(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn a_clone_arrives_whole() {
    let mac = store_host(MAC).await;
    let boxed = store_host(BOX).await;
    let folder = format!("{}/Dev/app", mac.home);
    put(&folder, "main.rs", b"fn main() {}");
    let git = |args: &[&str]| {
        let done = std::process::Command::new("git")
            .args([
                "-C",
                &folder,
                "-c",
                "user.name=a",
                "-c",
                "user.email=a@example.com",
            ])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .status()
            .expect("git");
        assert!(done.success(), "{args:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "main.rs"]);
    git(&["-c", "commit.gpgsign=false", "commit", "-qm", "first"]);
    git(&["remote", "add", "origin", &format!("file://{folder}")]);
    put(&folder, "scratch.txt", b"not committed");
    save(&mac, "app", &profile("App", "", Some(folder.clone()))).await;
    settle(&mac, &boxed).await;
    let there = Path::new(&boxed.home).join("Dev/app");
    for _ in 0..200 {
        if there.join("main.rs").exists() && there.join(".git/HEAD").exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(read(&there.join("main.rs")), "fn main() {}");
    assert!(there.join(".git/HEAD").exists());
    assert!(!there.join("scratch.txt").exists(), "cloned, not copied");
}

/// The roles of the computers travel beside the settings: the later term is
/// kept, and with it, in the same record, whether Nova's one chat is here.
#[tokio::test]
async fn roles_are_kept_by_term_and_carried_with_the_manifest() {
    let id = |raw: &str| EnvironmentId::new(raw).expect("id");
    let with_roles = |raw: &'static str| {
        let mut host = host(raw, "", "");
        let roles = Arc::new(DeviceRolesStore::new(
            host.notes.clone(),
            Arc::new(Identity(raw)),
        ));
        host.service = ConfigSyncService::new(Arc::new(Identity(raw)), "", "", host.notes.clone())
            .with_device_roles(roles.clone());
        (host, roles)
    };
    let held = async |host: &Host| {
        let manifest = host.service.manifest(caller(), false).await;
        manifest.expect("manifest").roles
    };
    let ((mac, on_mac), (boxed, on_box)) = (with_roles(MAC), with_roles(BOX));
    assert_eq!(held(&mac).await, Some(DeviceRoles::default()));
    assert_eq!(held(&host(MAC, "", "")).await, None, "a host without them");
    let mut heard = on_box.changes();

    // The first choice: Nova goes on where she was, on the Mac.
    let first = DeviceRoles::default().next(Some(id(MAC)), None, 900);
    assert!(on_mac.offer(&first).await.expect("offer").taken);
    assert!(
        on_mac.offer(&first).await.expect("again").taken,
        "it is the one held"
    );
    let apply = async |host: &Host, roles: &DeviceRoles| {
        let request = ConfigSyncApplyRequest {
            snapshot: mac
                .service
                .export(caller(), ConfigSyncExportRequest::default())
                .await
                .expect("export"),
            domains: Vec::new(),
            merge_back: false,
            primary: None,
            roles: Some(roles.clone()),
        };
        host.service.apply(caller(), request).await.map(|_| ())
    };
    apply(&boxed, &first).await.expect("apply");
    assert_eq!(held(&boxed).await, Some(first.clone()));
    assert!(
        heard.has_changed().expect("open"),
        "whoever follows it is told"
    );
    assert_eq!(heard.borrow_and_update().term, 1);
    assert!(on_mac.has_novas_chat().await.expect("chat"));
    assert!(!on_box.has_novas_chat().await.expect("chat"));

    // She moves to the box, whose clock is behind: her chat is still here.
    let moved = first.next(Some(id(BOX)), Some(id(MAC)), 100);
    assert!(on_box.offer(&moved).await.expect("offer").taken);
    apply(&boxed, &first)
        .await
        .expect("an older one is no error");
    assert_eq!(held(&boxed).await, Some(moved.clone()));
    let refused = on_box.offer(&first).await.expect("offer");
    assert!(!refused.taken);
    assert_eq!(refused.devices.roles, moved);
    assert!(refused.devices.nova_lives_here());
    apply(&mac, &moved).await.expect("apply");
    assert!(
        on_mac.has_novas_chat().await.expect("chat"),
        "until it is carried"
    );
    assert!(
        !on_box.has_novas_chat().await.expect("chat"),
        "until it arrives"
    );
    let nonsense = DeviceRoles::default();
    assert!(apply(&mac, &nonsense).await.is_err());
}
