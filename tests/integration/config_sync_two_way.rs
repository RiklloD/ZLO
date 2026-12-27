//! Settings sync between two of the owner's computers, both ways, against
//! two fully composed runtimes.
//!
//! Each runtime boots `build_reborn_runtime` with its own `ZLO_HOME` and
//! its own storage root, so each has its own master key (the standalone key
//! file under its storage root). The test carries the way the desktop app
//! does (`sync_pair` in `tools/ironclaw_blood/client/config_sync_engine.blood`, outside this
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
const DOMAINS: &[&str] = &[
    "config",
    "providers",
    "keys",
    "approvals",
    "prompts",
    "automations",
    "mcp_servers",
    "extensions",
    "profiles",
];
const OPENAI_KEY: &str = "llm_provider_openai_api_key";

struct Computer {
    /// The runtime's agent (`<name>-agent`), for operations a chat makes.
    agent: String,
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
    let surface = runtime.product_surface().expect("product surface");
    let secrets = runtime.operator_secret_values();
    Computer {
        agent: format!("{name}-agent"),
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

/// Every carried domain matches, except the two that differ on purpose:
/// `providers` once the other computer holds a loopback provider the Mac
/// refuses, and `extensions`, which are each computer's own.
async fn settled(a: &Computer, b: &Computer) -> bool {
    let (mut ours, mut theirs) = (a.manifest().await, b.manifest().await);
    for own in ["providers", "extensions"] {
        ours.remove(own);
        theirs.remove(own);
    }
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

// ---- automations, MCP servers, extensions -------------------------------

impl Computer {
    async fn invoke(&self, operation: &str, input: Value) -> Value {
        let caller = ProductSurfaceCaller::new(
            TenantId::new(TENANT).expect("tenant"),
            UserId::new(OWNER).expect("user"),
            Some(ironclaw_host_api::ids::AgentId::new(&self.agent).expect("agent")),
            None,
        );
        self.surface
            .invoke(
                caller,
                ProductSurfaceInvokeRequest {
                    operation_id: CapabilityId::new(operation).expect("operation id"),
                    input,
                    activity_id: ActivityId::new(),
                },
            )
            .await
            .unwrap_or_else(|error| panic!("{operation}: {error:?}"))
            .output
    }

    /// A thread of this computer's own, as the desktop makes one.
    async fn thread(&self) -> String {
        self.invoke(
            "profiles.create",
            json!({ "profile_id": "sync-work", "display_name": "Work" }),
        )
        .await;
        let created = self
            .invoke(
                "profiles.thread_create",
                json!({ "profile_id": "sync-work", "client_action_id": uuid::Uuid::new_v4().to_string() }),
            )
            .await;
        created["thread_id"]
            .as_str()
            .unwrap_or_else(|| panic!("thread: {created}"))
            .to_string()
    }

    /// A schedule made on the Automations page, switched on.
    async fn make_schedule(&self, title: &str) -> String {
        let thread = self.thread().await;
        let made = self
            .invoke(
                "orchestrator.schedule_mutate",
                json!({
                    "action": "create", "thread_id": thread, "title": title,
                    "prompt": "Summarise the day's mail.",
                    "schedule": {"type": "interval", "everyMs": 3_600_000},
                }),
            )
            .await;
        made["schedule"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("schedule: {made}"))
            .to_string()
    }

    async fn edit_schedule(&self, id: &str, prompt: &str) {
        let edited = self
            .invoke(
                "orchestrator.schedule_mutate",
                json!({ "action": "update", "schedule_id": id, "prompt": prompt }),
            )
            .await;
        assert!(edited["ok"].as_bool().unwrap_or(false), "{edited}");
    }

    /// Schedule id to (enabled, prompt, next run).
    async fn schedules(&self) -> BTreeMap<String, (bool, String, Option<i64>)> {
        let listed = self.query("orchestrator.schedules", json!({})).await; // safety: product view read, no transaction
        listed["schedules"]
            .as_array()
            .unwrap_or_else(|| panic!("schedules: {listed}"))
            .iter()
            .map(|s| {
                (
                    s["id"].as_str().unwrap_or_default().to_string(),
                    (
                        s["enabled"].as_bool().unwrap_or(false),
                        s["prompt"].as_str().unwrap_or_default().to_string(),
                        s["nextRunAt"].as_i64(),
                    ),
                )
            })
            .collect()
    }

    /// A routine, running (as `builtin.trigger_create` stores one).
    async fn make_routine(&self, name: &str) -> ironclaw_triggers::TriggerId {
        let now = chrono::Utc::now();
        let schedule = ironclaw_triggers::TriggerSchedule::cron_with_timezone("0 * * * *", "UTC")
            .expect("cron");
        let id = ironclaw_triggers::TriggerId::new();
        self.runtime
            .trigger_repository()
            .upsert_trigger(ironclaw_triggers::TriggerRecord {
                trigger_id: id,
                tenant_id: TenantId::new(TENANT).expect("tenant"),
                creator_user_id: UserId::new(OWNER).expect("user"),
                agent_id: None,
                project_id: None,
                name: name.to_string(),
                source: ironclaw_triggers::TriggerSourceKind::Schedule,
                next_run_at: schedule
                    .next_slot_after(now)
                    .expect("slot")
                    .expect("future"),
                schedule,
                prompt: "Check the build.".to_string(),
                execution_spec: None,
                delivery_target: None,
                state: ironclaw_triggers::TriggerState::Scheduled,
                last_run_at: None,
                last_fired_slot: None,
                last_status: None,
                active_fire_slot: None,
                active_run_ref: None,
                created_at: now,
                computer_use_reads: Vec::new(),
            })
            .await
            .expect("routine");
        id
    }

    async fn routine(
        &self,
        id: ironclaw_triggers::TriggerId,
    ) -> Option<ironclaw_triggers::TriggerRecord> {
        self.runtime
            .trigger_repository()
            .get_trigger(TenantId::new(TENANT).expect("tenant"), id)
            .await
            .expect("routine read")
    }

    /// What this computer's poller would fire, given time enough.
    async fn due_routines(&self) -> Vec<ironclaw_triggers::TriggerId> {
        self.runtime
            .trigger_repository()
            .list_due_triggers(chrono::Utc::now() + chrono::Duration::days(2), 100)
            .await
            .expect("due")
            .into_iter()
            .map(|r| r.trigger_id)
            .collect()
    }

    /// Extension id to its caller-visible state (`active`/`setup_needed`).
    async fn extensions(&self) -> BTreeMap<String, String> {
        let listed = self.query("extensions", json!({})).await; // safety: product view read, no transaction
        listed["extensions"]
            .as_array()
            .unwrap_or_else(|| panic!("extensions: {listed}"))
            .iter()
            .map(|e| {
                (
                    e["package_ref"]["id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    e["installation_state"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                )
            })
            .collect()
    }

    /// Every copy sync kept here of an automation a later edit replaced.
    async fn kept_automation_copies(&self) -> Vec<String> {
        use ironclaw_filesystem::FileType;
        use ironclaw_host_api::path::VirtualPath;
        let fs = self
            .runtime
            .standalone_profile_filesystem_for_test()
            .expect("filesystem");
        let mut out = Vec::new();
        let mut folders = vec![
            VirtualPath::new("/system/settings/config-sync/sync-conflicts/automations")
                .expect("path"),
        ];
        while let Some(folder) = folders.pop() {
            for entry in fs.list_dir(&folder).await.unwrap_or_default() {
                match entry.file_type {
                    FileType::Directory => folders.push(entry.path),
                    _ => out.push(
                        String::from_utf8(fs.read_file(&entry.path).await.expect("copy"))
                            .expect("text"),
                    ),
                }
            }
        }
        out
    }

    async fn every_export(&self) -> String {
        let domains: Vec<String> = DOMAINS.iter().map(|d| (*d).to_string()).collect();
        self.export(&domains).await.to_string()
    }
}

#[tokio::test]
async fn automations_cross_both_ways_paused_and_the_original_never_runs_twice() {
    let mac = computer("mac").await;
    let other = computer("box").await;
    // The Mac already has automations; the other computer is new and
    // empty: its first syncs, in either order, take nothing away.
    let mac_schedule = mac.make_schedule("Morning mail").await;
    let mac_routine = mac.make_routine("Hourly build check").await;
    pass(&other, &mac).await;
    pass(&mac, &other).await;
    assert!(settled(&mac, &other).await);
    let on_mac = mac.schedules().await;
    assert!(on_mac[&mac_schedule].0, "the original stays on");
    assert!(on_mac[&mac_schedule].2.is_some(), "and keeps its next run");
    assert_eq!(
        mac.routine(mac_routine).await.expect("original").state,
        ironclaw_triggers::TriggerState::Scheduled
    );
    // The copies arrived switched off, with no run planned.
    let on_box = other.schedules().await;
    assert_eq!(
        on_box[&mac_schedule],
        (false, "Summarise the day's mail.".into(), None)
    );
    assert_eq!(
        other.routine(mac_routine).await.expect("copy").state,
        ironclaw_triggers::TriggerState::Paused
    );

    // One made on the other computer comes the other way, paused on the Mac.
    let box_routine = other.make_routine("Nightly backup").await;
    pass(&mac, &other).await;
    assert_eq!(
        mac.routine(box_routine).await.expect("copy").state,
        ironclaw_triggers::TriggerState::Paused
    );

    // Three more rounds, one of them two carriers at once: each original
    // still runs where it was made and nowhere else, and nothing moves.
    let (_, _) = tokio::join!(pass(&mac, &other), pass(&other, &mac));
    for _ in 0..2 {
        let again = pass(&mac, &other).await;
        assert!(again.values().all(|count| *count == 0), "{again:?}");
    }
    assert_eq!(mac.due_routines().await, vec![mac_routine]);
    assert_eq!(other.due_routines().await, vec![box_routine]);
    assert!(mac.schedules().await[&mac_schedule].0);
    assert!(!other.schedules().await[&mac_schedule].0);

    // The copy cannot be switched on where its thread is not: it says why.
    let refused = other
        .invoke(
            "orchestrator.schedule_mutate",
            json!({ "action": "update", "schedule_id": mac_schedule, "enabled": true }),
        )
        .await;
    assert_eq!(refused["error"], "schedule_thread_elsewhere", "{refused}");
    assert!(!other.schedules().await[&mac_schedule].0);

    // An edit on the paused copy reaches the Mac; the Mac's switch is kept.
    other
        .edit_schedule(&mac_schedule, "Summarise the day's mail and calendar.")
        .await;
    pass(&mac, &other).await;
    let on_mac = mac.schedules().await;
    assert_eq!(
        on_mac[&mac_schedule].1,
        "Summarise the day's mail and calendar."
    );
    assert!(on_mac[&mac_schedule].0, "the Mac's switch is its own");
    assert!(!other.schedules().await[&mac_schedule].0);

    // Edited on both: the later edit wins on both sides.
    mac.edit_schedule(&mac_schedule, "Mac's wording.").await;
    mac.export(&["automations".to_string()]).await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    other
        .edit_schedule(&mac_schedule, "Box's later wording.")
        .await;
    pass(&mac, &other).await;
    for side in [&mac, &other] {
        assert_eq!(
            side.schedules().await[&mac_schedule].1,
            "Box's later wording."
        );
    }
    // The Mac's own wording, which never reached the other computer, is kept.
    let kept = mac.kept_automation_copies().await;
    assert!(
        kept.iter().any(|copy| copy.contains("Mac's wording.")),
        "{kept:?}"
    );
    assert!(mac.schedules().await[&mac_schedule].0);

    // A routine removed on one computer is removed on the other.
    mac.runtime
        .trigger_repository()
        .remove_trigger(TenantId::new(TENANT).expect("tenant"), box_routine)
        .await
        .expect("remove");
    pass(&mac, &other).await;
    assert!(other.routine(box_routine).await.is_none());
    assert!(settled(&mac, &other).await);

    // A finished routine whose cron year has passed still reaches a computer
    // that lacks it: paused, never due, and the two settle.
    let past_year = ironclaw_triggers::TriggerSchedule::Cron {
        expression: "0 0 8 1 1 * 2020".to_string(),
        timezone: "UTC".to_string(),
    };
    let mut finished = mac.routine(mac_routine).await.expect("original");
    finished.trigger_id = ironclaw_triggers::TriggerId::new();
    finished.schedule = past_year.clone();
    finished.state = ironclaw_triggers::TriggerState::Completed;
    let finished_id = finished.trigger_id;
    mac.runtime
        .trigger_repository()
        .upsert_trigger(finished)
        .await
        .expect("finished routine");
    pass(&mac, &other).await;
    let copy = other.routine(finished_id).await.expect("finished copy");
    assert_eq!(copy.state, ironclaw_triggers::TriggerState::Paused);
    assert_eq!(copy.schedule, past_year);
    assert!(other.due_routines().await.is_empty());
    assert!(settled(&mac, &other).await);

    // Such a schedule is not taken as a change: the running original keeps its
    // own schedule and next run.
    let before = mac.routine(mac_routine).await.expect("original");
    let mut used_up = other.routine(mac_routine).await.expect("copy");
    used_up.schedule = past_year;
    other
        .runtime
        .trigger_repository()
        .upsert_trigger(used_up)
        .await
        .expect("used-up schedule stays storable");
    pass(&mac, &other).await;
    assert_eq!(mac.routine(mac_routine).await, Some(before));

    mac.runtime.shutdown().await.expect("shutdown");
    other.runtime.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn mcp_servers_cross_extensions_stay_and_no_secret_leaves() {
    let mac = computer("mac").await;
    let other = computer("box").await;
    pass(&mac, &other).await;

    // On the Mac, through the product surface the Settings page uses: a
    // hosted MCP server, and an extension that needs a sign-in it has.
    mac.invoke(
        "builtin.extension_register_hosted_mcp",
        json!({
            "desired_id": "docs", "desired_name": "Team docs",
            "endpoint": "https://mcp.example.com/mcp", "auth_selection": {"kind": "no_auth"},
        }),
    )
    .await;
    mac.invoke(
        "builtin.extension_install",
        json!({ "extension_id": "nearai" }),
    )
    .await;
    assert!(mac.extensions().await.contains_key("nearai"));
    // Secrets that must never leave: a peer link, and a user OAuth token.
    mac.put_key("peer_link_token_box", "peer-secret-0123456789")
        .await;
    let scope = ironclaw_host_api::resource::ResourceScope::local_default(
        UserId::new(OWNER).expect("user"),
        ironclaw_host_api::ids::InvocationId::new(),
    )
    .expect("scope");
    mac.runtime
        .secret_store_for_test()
        .put(
            scope,
            SecretHandle::new("google_oauth_token").expect("handle"),
            ironclaw_secrets::SecretMaterial::from("ya29.oauth-secret-0123456789".to_string()),
            None,
        )
        .await
        .expect("oauth token");
    let wire = mac.every_export().await;
    assert!(
        !wire.contains("peer-secret") && !wire.contains("oauth-secret"),
        "{wire}"
    );
    assert!(!wire.contains("peer_link_token") && !wire.contains("google_oauth_token"));

    // Hooks are not carried: what may run on the other computer's runs is
    // exactly what it had before.
    let hooks_before = other.query("hooks.catalog", json!({})).await; // safety: product view read, no transaction
    let wrote = pass(&mac, &other).await;
    assert!(wrote["mcp_servers"] > 0, "{wrote:?}");
    // Extensions are each computer's own: named there, never installed.
    assert_eq!(wrote["extensions"], 0, "{wrote:?}");
    assert_eq!(other.query("hooks.catalog", json!({})).await, hooks_before); // safety: product view read, no transaction
    // The server is registered on the other computer, and nothing is
    // installed there.
    let registry = other.query("extension_registry", json!({})).await; // safety: product view read, no transaction
    assert!(registry.to_string().contains("mcp-docs"), "{registry}");
    let on_box = other.extensions().await;
    assert!(!on_box.contains_key("nearai"), "{on_box:?}");
    assert!(!on_box.contains_key("mcp-docs"), "{on_box:?}");
    // Both carriers at once settle, and the next round moves nothing.
    let (_, _) = tokio::join!(pass(&mac, &other), pass(&other, &mac));
    assert!(settled(&mac, &other).await);
    let again = pass(&other, &mac).await;
    assert!(again.values().all(|count| *count == 0), "{again:?}");

    mac.runtime.shutdown().await.expect("shutdown");
    other.runtime.shutdown().await.expect("shutdown");
}

// ---- profiles ------------------------------------------------------------

impl Computer {
    fn data_folder(&self) -> std::path::PathBuf {
        self.home.path().to_path_buf()
    }

    async fn profiles(&self) -> Vec<Value> {
        let list = self.query("profiles.list", json!({})).await; // safety: product view read, no transaction
        list["profiles"].as_array().cloned().unwrap_or_default()
    }
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?}");
}

/// A fresh computer paired with the Mac gets every profile with what it
/// holds (soul, tools, skills, MCP servers, section), its folder mapped
/// from the Mac's home onto its own and made there, without a click: a
/// clone of the folder's git origin, or an empty folder.
#[tokio::test]
async fn profiles_cross_with_everything_and_their_folders_are_made_on_the_new_computer() {
    let mac = computer("mac").await;
    // A checkout whose origin the new computer can reach, and a plain folder.
    let origin = mac.data_folder().join("origin.git");
    let site = mac.data_folder().join("Dev/site");
    let notes = mac.data_folder().join("Notes/uni");
    for dir in [&origin, &site, &notes] {
        std::fs::create_dir_all(dir).expect("mac folder");
    }
    git(&site, &["init", "--quiet"]);
    std::fs::write(site.join("README.md"), "site\n").expect("readme");
    git(&site, &["add", "README.md"]);
    git(&site, &["commit", "--quiet", "-m", "first"]);
    git(&origin, &["init", "--quiet", "--bare"]);
    let origin_url = format!("file://{}", origin.display());
    git(&site, &["remote", "add", "origin", &origin_url]);
    git(&site, &["push", "--quiet", "origin", "HEAD"]);
    mac.invoke(
        "profiles.create",
        json!({
            "profile_id": "client-site", "display_name": "Client site", "section": "Work",
            "soul": "You build the client's site.",
            "allowed_capabilities": ["builtin.shell"], "hidden_skills": ["slides"],
            "enabled_mcp_servers": ["docs"],
            "working_folder": site.display().to_string(),
        }),
    )
    .await;
    mac.invoke(
        "profiles.create",
        json!({ "profile_id": "uni", "display_name": "Uni",
                "working_folder": notes.display().to_string() }),
    )
    .await;
    let new = computer("new").await;

    // The new computer's app carries as soon as the two connect.
    pass(&new, &mac).await;

    let profiles = new.profiles().await;
    let got = |id: &str| {
        profiles
            .iter()
            .find(|p| p["profile_id"] == id)
            .unwrap_or_else(|| panic!("{id} arrived: {profiles:?}"))
            .clone()
    };
    let site_there = got("client-site");
    assert_eq!(site_there["soul"], "You build the client's site.");
    assert_eq!(site_there["section"], "Work");
    assert_eq!(site_there["allowed_capabilities"], json!(["builtin.shell"]));
    assert_eq!(site_there["hidden_skills"], json!(["slides"]));
    assert_eq!(site_there["enabled_mcp_servers"], json!(["docs"]));
    let mapped_site = new.data_folder().join("Dev/site");
    assert_eq!(
        site_there["working_folder"],
        mapped_site.display().to_string()
    );
    let mapped_notes = new.data_folder().join("Notes/uni");
    assert_eq!(
        got("uni")["working_folder"],
        mapped_notes.display().to_string()
    );
    assert!(mapped_notes.is_dir(), "the plain folder is made at once");
    // The checkout is cloned from its origin in the background.
    let cloned = mapped_site.join("README.md");
    for _ in 0..100 {
        if cloned.is_file() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(std::fs::read_to_string(&cloned).expect("cloned"), "site\n");
    assert!(settled(&mac, &new).await);
    // Back on the Mac, its folder is still its own.
    let on_mac = mac.profiles().await;
    let site_here = on_mac
        .iter()
        .find(|p| p["profile_id"] == "client-site")
        .expect("mac profile");
    assert_eq!(site_here["working_folder"], site.display().to_string());

    mac.runtime.shutdown().await.expect("shutdown");
    new.runtime.shutdown().await.expect("shutdown");
}
