//! Settings sync between two of the owner's computers, both ways, against
//! two fully composed runtimes.
//!
//! Each runtime boots `build_reborn_runtime` with its own `ZLO_HOME` and
//! its own storage root, so each has its own master key (the standalone key
//! file under its storage root). The test carries the way the desktop app
//! does (`zlo_client::config_sync::sync_once`, which lives outside this
//! workspace): both manifests through the composed product surface, then
//! the differing domains in two legs, A to B and back. The seams asserted
//! are the receiver's own files (`config.toml`, `providers.json`) and its
//! encrypted operator secret store, read back through the runtime.
//!
//! Tier note: `build_reborn_runtime` rather than the turn harness, because
//! the config-sync surface is wired only with a boot config (a home to name),
//! which the harness never sets.

use std::collections::BTreeMap;
use std::sync::Arc;

use ironclaw_composition::{
    RebornRuntime, RebornRuntimeIdentity, RebornRuntimeInput, build_reborn_runtime,
    local_filesystem_build_input, standalone_runtime_policy,
};
use ironclaw_config::{RebornBootConfig, RebornHome, RebornProfile};
use ironclaw_host_api::ids::{ActivityId, CapabilityId, SecretHandle, TenantId, UserId};
use ironclaw_product_contracts::config_sync::{
    CONFIG_SYNC_APPLY_COMMAND_ID, CONFIG_SYNC_EXPORT_VIEW_ID, CONFIG_SYNC_MANIFEST_VIEW_ID,
};
use ironclaw_product_contracts::operator_secrets::OperatorSecretValueStore;
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceInvokeRequest, ProductSurfaceQueryRequest,
};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use tempfile::TempDir;

const OWNER: &str = "sync-owner";
const TENANT: &str = "sync-tenant";
/// The domains this test carries. The rules-files domain reads the process
/// `HOME`, which both runtimes share here; it is left out.
const DOMAINS: &[&str] = &["config", "providers", "keys", "approvals", "prompts"];
const OPENAI_KEY: &str = "llm_provider_openai_api_key";

struct Computer {
    _root: TempDir,
    home: RebornHome,
    runtime: RebornRuntime,
    surface: Arc<dyn ProductSurface>,
    secrets: Arc<dyn OperatorSecretValueStore>,
}

async fn computer(name: &str) -> Computer {
    let root = tempfile::tempdir().expect("tempdir");
    let home_dir = root.path().join("zlo-home");
    std::fs::create_dir_all(&home_dir).expect("home dir");
    let home = RebornHome::resolve_from_env_parts(Some(home_dir.into_os_string()), None, None)
        .expect("home");
    let input = RebornRuntimeInput::from_build_input(
        local_filesystem_build_input(OWNER, root.path().join("storage"))
            .with_runtime_policy(standalone_runtime_policy().expect("standalone policy")),
    )
    .with_boot_config(RebornBootConfig::new(
        home.clone(),
        RebornProfile::Standalone,
    ))
    .with_identity(RebornRuntimeIdentity {
        tenant_id: TENANT.to_string(),
        agent_id: format!("{name}-agent"),
        source_binding_id: format!("{name}-source"),
        reply_target_binding_id: format!("{name}-reply"),
    });
    let runtime = build_reborn_runtime(input).await.expect("runtime builds");
    // As `zlo serve` does at start: the installation's permanent id.
    runtime
        .open_environment_access(name)
        .await
        .expect("environment id");
    let surface = runtime.product_surface(None).expect("product surface");
    let secrets = runtime.operator_secret_values();
    Computer {
        _root: root,
        home,
        runtime,
        surface,
        secrets,
    }
}

fn caller() -> ProductSurfaceCaller {
    ProductSurfaceCaller::new(
        TenantId::new(TENANT).expect("tenant"),
        UserId::new(OWNER).expect("user"),
        None,
        None,
    )
}

// safety: `query` here is a product-surface view read, not a database statement.
impl Computer {
    async fn query(&self, view: &str, input: Value) -> Value {
        let page = self
            .surface
            .query(
                // safety: product view read, no transaction
                caller(),
                ProductSurfaceQueryRequest {
                    view_id: view.to_string(),
                    input,
                    cursor: None,
                    limit: None,
                },
            )
            .await
            .expect("query");
        page.items.into_iter().next().expect("one item")
    }

    /// Domain to content hash, for the domains this test carries.
    async fn manifest(&self) -> BTreeMap<String, String> {
        let manifest = self.query(CONFIG_SYNC_MANIFEST_VIEW_ID, json!({})).await; // safety: product view read, no transaction
        DOMAINS
            .iter()
            .filter_map(|domain| {
                let hash = manifest["domains"][*domain]["hash"].as_str()?;
                Some(((*domain).to_string(), hash.to_string()))
            })
            .collect()
    }

    async fn export(&self, domains: &[String]) -> Value {
        let mut snapshot = self
            .query(CONFIG_SYNC_EXPORT_VIEW_ID, json!({ "domains": domains })) // safety: product view read, no transaction
            .await;
        assert_eq!(snapshot["outcome"], "exported", "{snapshot}");
        if let Some(fields) = snapshot.as_object_mut() {
            fields.remove("outcome");
        }
        snapshot
    }

    /// Applied count per domain.
    async fn apply(&self, snapshot: Value, merge_back: bool) -> BTreeMap<String, u64> {
        let reply = self
            .surface
            .invoke(
                caller(),
                ProductSurfaceInvokeRequest {
                    operation_id: CapabilityId::new(CONFIG_SYNC_APPLY_COMMAND_ID)
                        .expect("command id"),
                    input: json!({ "snapshot": snapshot, "merge_back": merge_back }),
                    activity_id: ActivityId::new(),
                },
            )
            .await
            .expect("apply")
            .output;
        assert_eq!(reply["outcome"], "completed", "{reply}");
        reply["domains"]
            .as_object()
            .expect("domains")
            .iter()
            .map(|(domain, outcome)| {
                (
                    domain.clone(),
                    outcome["applied_count"].as_u64().unwrap_or_default(),
                )
            })
            .collect()
    }

    fn config_text(&self) -> String {
        std::fs::read_to_string(self.home.config_file_path()).unwrap_or_default()
    }

    fn write_config(&self, text: &str) {
        std::fs::write(self.home.config_file_path(), text).expect("config.toml");
    }

    fn write_providers(&self, providers: Value) {
        std::fs::write(
            self.home.providers_file_path(),
            serde_json::to_string_pretty(&providers).expect("json"),
        )
        .expect("providers.json");
    }

    fn providers(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.home.providers_file_path()).unwrap_or_default();
        let list: Vec<Value> = serde_json::from_str(&text).unwrap_or_default();
        list.iter()
            .filter_map(|p| p["id"].as_str().map(str::to_string))
            .collect()
    }

    async fn put_key(&self, handle: &str, value: &str) {
        self.secrets
            .put(
                &SecretHandle::new(handle).expect("handle"),
                SecretString::from(value.to_string()),
            )
            .await
            .expect("put key");
    }

    async fn key(&self, handle: &str) -> Option<String> {
        self.secrets
            .read_stored(&SecretHandle::new(handle).expect("handle"))
            .await
            .expect("read key")
            .map(|value| value.expose_secret().to_string())
    }
}

/// One pass the way the app carries it: the differing domains from `a` to
/// `b`, then back. Returns what each leg wrote, per domain.
async fn pass(a: &Computer, b: &Computer) -> BTreeMap<String, u64> {
    let (ours, theirs) = (a.manifest().await, b.manifest().await);
    let differing: Vec<String> = ours
        .iter()
        .filter(|(domain, hash)| theirs.get(*domain).is_some_and(|other| other != *hash))
        .map(|(domain, _)| domain.clone())
        .collect();
    let mut wrote = BTreeMap::new();
    if differing.is_empty() {
        return wrote;
    }
    let forward = b.apply(a.export(&differing).await, false).await;
    let back = a.apply(b.export(&differing).await, true).await;
    for (domain, count) in forward.into_iter().chain(back) {
        *wrote.entry(domain).or_default() += count;
    }
    wrote
}

/// Every carried domain matches, except `providers`, which differs on
/// purpose once the other computer holds a loopback provider the Mac refuses.
async fn settled(a: &Computer, b: &Computer) -> bool {
    let (mut ours, mut theirs) = (a.manifest().await, b.manifest().await);
    ours.remove("providers");
    theirs.remove("providers");
    ours == theirs
}

#[tokio::test]
async fn settings_and_keys_cross_both_ways_and_two_carriers_settle_without_thrashing() {
    let mac = computer("mac").await;
    let other = computer("box").await;
    assert_eq!(
        mac.manifest().await.keys().collect::<Vec<_>>(),
        DOMAINS
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>(),
        "every carried domain is wired"
    );

    // First pass: whatever each side held before sync settles.
    pass(&mac, &other).await;
    assert!(settled(&mac, &other).await);

    // An edit on each side: a budget on the Mac, a provider and keys on the
    // other computer, including a password-manager reference and a peer
    // link token that must never leave.
    mac.write_config("[budget]\nuser_daily_usd = 25.0\n");
    other.write_providers(json!([
        {"id": "studio-llm", "protocol": "open_ai_completions", "default_base_url": "https://llm.example.com/v1",
         "model_env": "STUDIO_MODEL", "default_model": "m", "description": "Studio"},
        {"id": "local-llm", "protocol": "open_ai_completions", "default_base_url": "http://127.0.0.1:11434/v1",
         "model_env": "LOCAL_MODEL", "default_model": "m", "description": "Local"}
    ]));
    other.put_key(OPENAI_KEY, "sk-box-0123456789abcdef").await;
    other
        .put_key(
            "llm_provider_anthropic_api_key",
            "op://Private/Anthropic/credential",
        )
        .await;
    other
        .put_key("peer_link_token_mac", "peer-secret-0123456789")
        .await;

    // The peer link token is not in what leaves the other computer.
    let snapshot = other.export(&["keys".to_string()]).await;
    let wire = snapshot.to_string();
    assert!(!wire.contains("peer_link_token"), "{wire}");
    assert!(!wire.contains("peer-secret"), "{wire}");

    let wrote = pass(&mac, &other).await;
    assert!(
        wrote["config"] > 0 && wrote["keys"] > 0 && wrote["providers"] > 0,
        "{wrote:?}"
    );
    // Each edit reached the other side.
    assert!(
        other.config_text().contains("user_daily_usd = 25.0"),
        "{}",
        other.config_text()
    );
    // The provider served from the other computer's own loopback is not
    // taken: it would point at the Mac itself.
    assert_eq!(mac.providers(), ["studio-llm"]);
    // The key decrypts on the Mac under the Mac's own master key; the
    // reference arrives as its text; the peer link token stays home.
    assert_eq!(
        mac.key(OPENAI_KEY).await.as_deref(),
        Some("sk-box-0123456789abcdef")
    );
    assert_eq!(
        mac.key("llm_provider_anthropic_api_key").await.as_deref(),
        Some("op://Private/Anthropic/credential")
    );
    assert_eq!(mac.key("peer_link_token_mac").await, None);

    // Both edited the same key: the later edit wins on both sides, and the
    // side that lost keeps its own value beside it.
    mac.put_key(OPENAI_KEY, "sk-mac-earlier-0123456789").await;
    // Each backend dates an edit when it first sees it.
    mac.export(&["keys".to_string()]).await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    other.put_key(OPENAI_KEY, "sk-box-later-0123456789").await;
    pass(&mac, &other).await;
    for side in [&mac, &other] {
        assert_eq!(
            side.key(OPENAI_KEY).await.as_deref(),
            Some("sk-box-later-0123456789")
        );
    }
    assert_eq!(
        mac.key(&format!("sync_backup_{OPENAI_KEY}"))
            .await
            .as_deref(),
        Some("sk-mac-earlier-0123456789")
    );

    // Both apps carry at once, each from its own side, over fresh edits on
    // both computers: one round settles it, and the next moves nothing.
    mac.write_config("[budget]\nuser_daily_usd = 30.0\n");
    other
        .put_key("llm_provider_groq_api_key", "gsk-0123456789abcdef")
        .await;
    let (_, _) = tokio::join!(pass(&mac, &other), pass(&other, &mac));
    assert!(
        settled(&mac, &other).await,
        "one round settles both carriers"
    );
    assert!(other.config_text().contains("user_daily_usd = 30.0"));
    assert_eq!(
        mac.key("llm_provider_groq_api_key").await.as_deref(),
        Some("gsk-0123456789abcdef")
    );
    let again = pass(&mac, &other).await;
    assert!(again.values().all(|count| *count == 0), "{again:?}");
    let again = pass(&other, &mac).await;
    assert!(again.values().all(|count| *count == 0), "{again:?}");

    mac.runtime.shutdown().await.expect("shutdown");
    other.runtime.shutdown().await.expect("shutdown");
}

/// The owner pairs a brand-new computer with the Mac that holds his real
/// prompt: the new computer's seeded prompt is newer on disk, and still the
/// Mac's is the one both end up with.
#[tokio::test]
async fn a_new_computers_seeded_prompt_does_not_replace_the_macs_own() {
    fn prompt_file(c: &Computer) -> std::path::PathBuf {
        c._root
            .path()
            .join("storage/system/prompts/default-system.md")
    }
    let mac = computer("mac").await;
    let mac_prompt = prompt_file(&mac);
    std::fs::write(&mac_prompt, "You are my own assistant.\n").expect("mac prompt");
    // Booted after the Mac's prompt was written: its seeded file is later.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let new = computer("new").await;
    let new_prompt = prompt_file(&new);
    let seeded = std::fs::read_to_string(&new_prompt).expect("seeded prompt");
    assert_ne!(seeded, "You are my own assistant.\n");

    pass(&new, &mac).await;
    pass(&mac, &new).await;

    assert_eq!(
        std::fs::read_to_string(&mac_prompt).expect("mac prompt"),
        "You are my own assistant.\n",
        "the Mac keeps its prompt"
    );
    assert_eq!(
        std::fs::read_to_string(&new_prompt).expect("new prompt"),
        "You are my own assistant.\n",
        "the new computer takes the Mac's prompt"
    );
}
