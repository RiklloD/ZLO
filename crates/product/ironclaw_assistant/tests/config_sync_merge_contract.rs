//! Configuration sync at the service seam for the domains both computers
//! write (`memory`, `skill_usage`) and the paged one-way `skills`: two
//! hosts, carried the way the app carries them (the receiver's index, the
//! sender's pages, then the return leg).

#![deny(clippy::let_underscore_must_use)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_assistant::config_sync::ConfigSyncService;
use ironclaw_assistant::config_sync::approvals::ApprovalsDomainHandler;
use ironclaw_assistant::config_sync::memory::{
    BaseChange, MemoryDomainHandler, MemorySyncBaseStore,
};
use ironclaw_assistant::config_sync::notes::{SettingsNotes, SyncNotes};
use ironclaw_assistant::config_sync::skill_usage::SkillUsageDomainHandler;
use ironclaw_assistant::config_sync::skills::SkillsDomainHandler;
use ironclaw_assistant::config_sync::{ConfigSyncError, items};
use ironclaw_filesystem::{
    FaultInjecting, FilesystemOperation, InMemoryBackend, RootFilesystem as _,
};
use ironclaw_host_api::ids::{InvocationId, TenantId, UserId};
use ironclaw_host_api::path::VirtualPath;
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_product_contracts::config_sync::{
    CONFIG_SYNC_SCHEMA_VERSION, ConfigSnapshotV1, ConfigSyncApplyReport, ConfigSyncApplyRequest,
    ConfigSyncDomain, ConfigSyncDomainPayload, ConfigSyncExportRequest, ConfigSyncManifest,
    SyncPrimary,
};
use ironclaw_product_contracts::environment_access::{
    DeviceGrant, DeviceId, DeviceList, EnvironmentAccessError, EnvironmentAccessService,
    EnvironmentId, EnvironmentIdentity, PairClient, PairedDevice, PairingCodeIssued,
    PairingCodeRequest,
};
use ironclaw_product_contracts::memory_page::{
    MemoryArchiveOutcome, MemoryArchiveRequest, MemoryArchiveResponse, MemoryDocument,
    MemoryDocumentEntry, MemoryDocumentsSource, MemoryPageWriteOutcome, MemoryProvenance,
    MemorySearchHit, MemoryWriteRequest, MemoryWriteResponse, memory_document_kind,
};
use ironclaw_product_contracts::surface::{ProductSurfaceCaller, ProductSurfaceError};
use ironclaw_skills::usage::{
    SharedSkillUsage, SkillLedger, SkillPin, SkillUsageDocument, SkillUsageError, SkillUsageName,
    SkillUsageObservation, SkillUsageOwner, SkillUsageSource, SkillUsageStore, SkillUse,
};
use ironclaw_skills::{ScopedSkillManagementPort, build_scoped_skill_management_port};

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

/// Memory documents in a map, with the conditional write the page has.
#[derive(Default)]
struct Documents(Mutex<BTreeMap<String, String>>);

impl Documents {
    fn set(&self, path: &str, content: &str) {
        self.0
            .lock()
            .expect("documents")
            .insert(path.into(), content.into());
    }
    fn remove(&self, path: &str) {
        self.0.lock().expect("documents").remove(path);
    }
    fn get(&self, path: &str) -> Option<String> {
        self.0.lock().expect("documents").get(path).cloned()
    }
    fn paths(&self) -> Vec<String> {
        self.0.lock().expect("documents").keys().cloned().collect()
    }
    fn document(path: &str, content: String) -> MemoryDocument {
        MemoryDocument {
            path: path.into(),
            kind: memory_document_kind(path),
            content_hash: format!("h{}", items::sha256(content.as_bytes())),
            word_count: content.split_whitespace().count(),
            content,
            provenance: MemoryProvenance::default(),
        }
    }
}

#[async_trait]
impl MemoryDocumentsSource for Documents {
    async fn tree(
        &self,
        _: &ProductSurfaceCaller,
    ) -> Result<Vec<MemoryDocumentEntry>, ProductSurfaceError> {
        Ok(self
            .paths()
            .into_iter()
            .map(|path| MemoryDocumentEntry {
                kind: memory_document_kind(&path),
                path,
            })
            .collect())
    }
    async fn read(
        &self,
        _: &ProductSurfaceCaller,
        path: &str,
    ) -> Result<MemoryDocument, ProductSurfaceError> {
        self.get(path)
            .map(|content| Self::document(path, content))
            .ok_or_else(ProductSurfaceError::not_found)
    }
    async fn search(
        &self,
        _: &ProductSurfaceCaller,
        _: &str,
        _: usize,
    ) -> Result<Vec<MemorySearchHit>, ProductSurfaceError> {
        Ok(Vec::new())
    }
    async fn write(
        &self,
        _: &ProductSurfaceCaller,
        request: MemoryWriteRequest,
    ) -> Result<MemoryWriteResponse, ProductSurfaceError> {
        let held = self
            .get(&request.path)
            .map(|content| Self::document(&request.path, content));
        if held.as_ref().map(|d| d.content_hash.clone()) != request.expected_content_hash {
            return Ok(MemoryWriteResponse {
                outcome: MemoryPageWriteOutcome::Conflict,
                document: held,
            });
        }
        self.set(&request.path, &request.content);
        Ok(MemoryWriteResponse {
            outcome: MemoryPageWriteOutcome::Written,
            document: Some(Self::document(&request.path, request.content)),
        })
    }
    async fn archive(
        &self,
        _: &ProductSurfaceCaller,
        request: MemoryArchiveRequest,
    ) -> Result<MemoryArchiveResponse, ProductSurfaceError> {
        let held = self
            .get(&request.path)
            .ok_or_else(ProductSurfaceError::not_found)?;
        let token = Self::document(&request.path, held.clone()).content_hash;
        if token != request.expected_content_hash {
            return Ok(MemoryArchiveResponse {
                outcome: MemoryArchiveOutcome::Conflict,
                archived_path: None,
            });
        }
        let archived_path = format!("archive/20261222T120000Z/{}", request.path);
        self.remove(&request.path);
        self.set(&archived_path, &held);
        Ok(MemoryArchiveResponse {
            outcome: MemoryArchiveOutcome::Archived,
            archived_path: Some(archived_path),
        })
    }
}

#[derive(Default)]
struct Bases(Mutex<BTreeMap<String, BTreeMap<String, String>>>);

#[async_trait]
impl MemorySyncBaseStore for Bases {
    async fn load(
        &self,
        _: &ProductSurfaceCaller,
        peer: &str,
    ) -> Result<BTreeMap<String, String>, ConfigSyncError> {
        Ok(self
            .0
            .lock()
            .expect("bases")
            .get(peer)
            .cloned()
            .unwrap_or_default())
    }
    async fn record(
        &self,
        _: &ProductSurfaceCaller,
        peer: &str,
        changes: &BTreeMap<String, BaseChange>,
    ) -> Result<(), ConfigSyncError> {
        let mut bases = self.0.lock().expect("bases");
        let base = bases.entry(peer.into()).or_default();
        for (path, change) in changes {
            if base.get(path) == change.seen.as_ref() {
                base.insert(path.clone(), change.agreed.clone());
            }
        }
        Ok(())
    }
}

/// One owner's usage document, kept in memory.
#[derive(Debug, Default)]
struct Usage(Mutex<SkillUsageDocument>);

#[async_trait]
impl SkillUsageStore for Usage {
    async fn load(
        &self,
        _: &SkillUsageOwner,
    ) -> Result<Option<SkillUsageDocument>, SkillUsageError> {
        Ok(Some(self.0.lock().expect("usage").clone()))
    }
    async fn record(
        &self,
        _: &SkillUsageOwner,
        source: &SkillUsageSource,
        observation: SkillUsageObservation,
        now_ms: u64,
    ) -> Result<(), SkillUsageError> {
        self.0
            .lock()
            .expect("usage")
            .apply(source, &observation, now_ms)
            .map(|_| ())
    }
    async fn import_ledger(
        &self,
        _: &SkillUsageOwner,
        source: &SkillUsageSource,
        ledger: SkillLedger,
    ) -> Result<(), SkillUsageError> {
        let mut document = self.0.lock().expect("usage");
        let record = document.sources.entry(source.clone()).or_default();
        for (name, used) in ledger {
            let entry = record.ledger.entry(name).or_default();
            *entry = entry.merged(used);
        }
        Ok(())
    }
    async fn set_pin(
        &self,
        _: &SkillUsageOwner,
        name: &SkillUsageName,
        pin: Option<SkillPin>,
    ) -> Result<SkillUsageDocument, SkillUsageError> {
        let mut document = self.0.lock().expect("usage");
        document.set_pin(name, pin)?;
        Ok(document.clone())
    }
}

pub(super) struct Host {
    pub(super) id: &'static str,
    documents: Arc<Documents>,
    usage: Arc<Usage>,
    pub(super) skills: Arc<ScopedSkillManagementPort>,
    /// What the skill store keeps, as written below the store.
    skill_files: Arc<InMemoryBackend>,
    notes: Arc<dyn SyncNotes>,
    /// What the sync records keep, as written.
    note_files: Arc<InMemoryBackend>,
    pub(super) service: ConfigSyncService,
}

pub(super) fn host(id: &'static str) -> Host {
    let documents = Arc::new(Documents::default());
    let usage = Arc::new(Usage::default());
    let skill_files = Arc::new(InMemoryBackend::new());
    let skills = build_scoped_skill_management_port(
        UserId::new("alice").expect("user"),
        skill_files.clone(),
    );
    let note_files = Arc::new(InMemoryBackend::new());
    let notes: Arc<dyn SyncNotes> = Arc::new(SettingsNotes::new(note_files.clone()));
    let service = ConfigSyncService::new(
        Arc::new(Identity(id)),
        "/data",
        "/home/alice",
        notes.clone(),
    )
    .with_handler(Arc::new(
        MemoryDomainHandler::new(
            documents.clone() as Arc<dyn MemoryDocumentsSource>,
            Arc::new(Bases::default()),
        )
        .with_index_ttl(Duration::ZERO),
    ))
    .with_handler(Arc::new(SkillUsageDomainHandler::new(
        SharedSkillUsage::new(usage.clone()),
    )))
    .with_handler(Arc::new(
        SkillsDomainHandler::new(skills.clone(), notes.clone()).with_index_ttl(Duration::ZERO),
    ));
    Host {
        id,
        documents,
        usage,
        skills,
        skill_files,
        notes,
        note_files,
        service,
    }
}

pub(super) fn caller() -> ProductSurfaceCaller {
    ProductSurfaceCaller::new(
        TenantId::new("tenant-a").expect("tenant"),
        UserId::new("alice").expect("user"),
        None,
        None,
    )
}

pub(super) fn scope() -> ResourceScope {
    ResourceScope {
        tenant_id: TenantId::new("tenant-a").expect("tenant"),
        user_id: UserId::new("alice").expect("user"),
        agent_id: None,
        project_id: None,
        mission_id: None,
        thread_id: None,
        invocation_id: InvocationId::new(),
    }
}

/// One leg of `domain` from `from` to `to`, the way the app carries it.
async fn leg(
    from: &Host,
    to: &Host,
    domain: ConfigSyncDomain,
    merge_back: bool,
) -> Vec<ConfigSyncApplyReport> {
    let mut reports = Vec::new();
    let mut have = BTreeMap::new();
    if domain.itemized() {
        let index = to
            .service
            .export(
                caller(),
                ConfigSyncExportRequest {
                    domains: vec![domain],
                    index_only: true,
                    ..Default::default()
                },
            )
            .await
            .expect("index");
        if let Some(ConfigSyncDomainPayload::Memory(page) | ConfigSyncDomainPayload::Skills(page)) =
            index.domains.get(&domain)
        {
            assert!(page.items.iter().all(|item| item.files.is_none()));
            have = page
                .items
                .iter()
                .map(|item| (item.key.clone(), item.hash.clone()))
                .collect();
        }
    }
    let mut after = None;
    loop {
        let snapshot = from
            .service
            .export(
                caller(),
                ConfigSyncExportRequest {
                    domains: vec![domain],
                    index_only: false,
                    have: have.clone(),
                    after: after.clone(),
                    peer: Some(to.id.to_string()),
                    ..Default::default()
                },
            )
            .await
            .expect("export");
        after = match snapshot.domains.get(&domain) {
            Some(ConfigSyncDomainPayload::Memory(page) | ConfigSyncDomainPayload::Skills(page)) => {
                page.next.clone()
            }
            _ => None,
        };
        reports.push(
            to.service
                .apply(
                    caller(),
                    ConfigSyncApplyRequest {
                        snapshot,
                        domains: Vec::new(),
                        merge_back,
                        primary: None,
                        roles: None,
                    },
                )
                .await
                .expect("apply"),
        );
        if after.is_none() {
            return reports;
        }
    }
}

/// A whole pass: there, and back for a two-way domain.
async fn sync(mac: &Host, boxed: &Host, domain: ConfigSyncDomain) -> Vec<String> {
    let mut reports = leg(mac, boxed, domain, false).await;
    if domain != ConfigSyncDomain::Config {
        reports.extend(leg(boxed, mac, domain, true).await);
        // Something moved: one more round, which carries nothing and lets
        // each side record what both now hold.
        if domain.itemized()
            && reports
                .iter()
                .any(|r| r.domains.values().any(|o| o.applied_count > 0))
        {
            reports.extend(leg(mac, boxed, domain, false).await);
            reports.extend(leg(boxed, mac, domain, true).await);
        }
    }
    reports
        .into_iter()
        .flat_map(|report| {
            report
                .domains
                .into_values()
                .flat_map(|outcome| outcome.warnings)
        })
        .collect()
}

async fn hash(host: &Host, domain: ConfigSyncDomain) -> String {
    host.service
        .manifest(caller(), false)
        .await
        .expect("manifest")
        .domains[&domain]
        .hash
        .clone()
}

pub(super) const MAC: &str = "0f6c2d0e-3b0a-4a51-9b7e-6b1c8f1f2a10";
pub(super) const BOX: &str = "1a7d3e1f-4c1b-4b62-8c8f-7c2d9a2a3b21";
const MEMORY: ConfigSyncDomain = ConfigSyncDomain::Memory;

#[tokio::test]
async fn memory_written_on_either_computer_reaches_the_other_and_nothing_is_lost() {
    let (mac, boxed) = (host(MAC), host(BOX));
    mac.documents
        .set("MEMORY.md", "The person prefers short answers.\n");
    mac.documents.set("notes/mac.md", "written on the Mac\n");
    boxed.documents.set("notes/box.md", "written on the box\n");

    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    for host in [&mac, &boxed] {
        assert_eq!(
            host.documents.paths(),
            ["MEMORY.md", "notes/box.md", "notes/mac.md"],
            "{}",
            host.id
        );
    }
    assert_eq!(hash(&mac, MEMORY).await, hash(&boxed, MEMORY).await);

    // An agent on the box changes one, the person changes another on the
    // Mac: each change moves to the other side and neither is undone.
    boxed.documents.set(
        "MEMORY.md",
        "The person prefers short answers.\nThey deploy on Fridays.\n",
    );
    mac.documents.set("notes/mac.md", "rewritten on the Mac\n");
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    for host in [&mac, &boxed] {
        assert_eq!(
            host.documents.get("MEMORY.md").as_deref(),
            Some("The person prefers short answers.\nThey deploy on Fridays.\n"),
            "{}",
            host.id
        );
        assert_eq!(
            host.documents.get("notes/mac.md").as_deref(),
            Some("rewritten on the Mac\n")
        );
    }

    // Removed on the box: it stays removed there and stays on the Mac.
    boxed.documents.remove("notes/mac.md");
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    assert_eq!(boxed.documents.get("notes/mac.md"), None);
    assert!(mac.documents.get("notes/mac.md").is_some());
}

#[tokio::test]
async fn a_document_changed_on_both_computers_is_kept_twice() {
    let (mac, boxed) = (host(MAC), host(BOX));
    mac.documents.set("notes/plan.md", "v1\n");
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());

    mac.documents.set("notes/plan.md", "the Mac's plan\n");
    boxed.documents.set("notes/plan.md", "the box's plan\n");
    let warnings = sync(&mac, &boxed, MEMORY).await;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("changed on both computers"),
        "{warnings:?}"
    );

    for host in [&mac, &boxed] {
        assert_eq!(
            host.documents.get("notes/plan.md").as_deref(),
            Some("the Mac's plan\n"),
            "{}",
            host.id
        );
        let kept: Vec<String> = host
            .documents
            .paths()
            .into_iter()
            .filter(|path| path.starts_with("sync-conflicts/"))
            .collect();
        assert_eq!(kept.len(), 1, "{}: {kept:?}", host.id);
        assert!(kept[0].ends_with("/notes/plan.md"));
        assert_eq!(
            host.documents.get(&kept[0]).as_deref(),
            Some("the box's plan\n")
        );
    }
    assert_eq!(hash(&mac, MEMORY).await, hash(&boxed, MEMORY).await);
    // Settled: another pass changes nothing and warns of nothing.
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    assert_eq!(mac.documents.paths().len(), 2);

    // Both appended to a log before ever agreeing on it: the longer text
    // continues the shorter, so it wins without a copy.
    mac.documents.set("daily/2026-11-26.md", "09:00 started\n");
    boxed
        .documents
        .set("daily/2026-11-26.md", "09:00 started\n10:00 shipped\n");
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    assert_eq!(
        mac.documents.get("daily/2026-11-26.md").as_deref(),
        Some("09:00 started\n10:00 shipped\n")
    );
}

#[tokio::test]
async fn a_large_memory_travels_in_pages() {
    let (mac, boxed) = (host(MAC), host(BOX));
    // Three documents of 900 KiB: more than one page holds.
    for name in ["a", "b", "c"] {
        mac.documents
            .set(&format!("notes/{name}.md"), &name.repeat(900 * 1024));
    }
    let reports = leg(&mac, &boxed, MEMORY, false).await;
    assert!(reports.len() > 1, "one page carried everything");
    assert_eq!(boxed.documents.paths().len(), 3);
    assert_eq!(hash(&mac, MEMORY).await, hash(&boxed, MEMORY).await);
}

fn name(raw: &str) -> SkillUsageName {
    SkillUsageName::new(raw).expect("skill name")
}

#[tokio::test]
async fn skill_uses_and_pins_merge_both_ways() {
    let (mac, boxed) = (host(MAC), host(BOX));
    let harness: SkillUsageSource =
        serde_json::from_value(serde_json::json!("harness")).expect("source");
    let used = |count, last_used_ms| SkillUse {
        count,
        last_used_ms,
    };
    {
        let mut document = mac.usage.0.lock().expect("usage");
        document
            .sources
            .entry(harness.clone())
            .or_default()
            .ledger
            .insert(name("deploy"), used(3, 100));
        document.pins.insert(name("deploy"), SkillPin::AlwaysFull);
    }
    {
        let mut document = boxed.usage.0.lock().expect("usage");
        let ledger = &mut document.sources.entry(harness.clone()).or_default().ledger;
        ledger.insert(name("deploy"), used(7, 50));
        ledger.insert(name("review"), used(2, 300));
        document.pins.insert(name("old"), SkillPin::Off);
    }

    assert!(
        sync(&mac, &boxed, ConfigSyncDomain::SkillUsage)
            .await
            .is_empty()
    );
    for host in [&mac, &boxed] {
        let document = host.usage.0.lock().expect("usage").clone();
        let ledger = &document.sources[&harness].ledger;
        assert_eq!(ledger[&name("deploy")], used(7, 100), "{}", host.id);
        assert_eq!(ledger[&name("review")], used(2, 300), "{}", host.id);
        // Each side's pins reached the other.
        assert_eq!(
            document.pins,
            BTreeMap::from([
                (name("deploy"), SkillPin::AlwaysFull),
                (name("old"), SkillPin::Off)
            ]),
            "{}",
            host.id
        );
    }
    assert_eq!(
        hash(&mac, ConfigSyncDomain::SkillUsage).await,
        hash(&boxed, ConfigSyncDomain::SkillUsage).await
    );
}

const DEPLOY: &str = "---\nname: deploy\ndescription: ship it\n---\n# Deploy\n";

#[tokio::test]
async fn skills_arrive_whole_both_ways_and_the_later_edit_wins() {
    let (mac, boxed) = (host(MAC), host(BOX));
    // Sync looked at the Mac before its skill was written: the Mac's
    // `deploy` is the later edit.
    mac.service
        .export(
            caller(),
            ConfigSyncExportRequest {
                domains: vec![ConfigSyncDomain::Skills],
                index_only: true,
                ..Default::default()
            },
        )
        .await
        .expect("first look");
    mac.skills
        .install_for_scope(scope(), None, DEPLOY)
        .await
        .expect("install on the mac");
    boxed
        .skills
        .install_for_scope(
            scope(),
            None,
            "---\nname: deploy\ndescription: old\n---\n# Old\n",
        )
        .await
        .expect("install on the box");
    boxed
        .skills
        .install_for_scope(
            scope(),
            None,
            "---\nname: box-only\ndescription: local\n---\n# Local\n",
        )
        .await
        .expect("install on the box");

    assert!(
        sync(&mac, &boxed, ConfigSyncDomain::Skills)
            .await
            .is_empty()
    );
    assert_eq!(
        boxed
            .skills
            .read_content_for_scope(scope(), "deploy")
            .await
            .expect("deploy")
            .content,
        DEPLOY
    );
    assert!(
        boxed
            .skills
            .read_content_for_scope(scope(), "box-only")
            .await
            .is_ok(),
        "a skill only the box has is kept"
    );
    // The box's own skill reached the Mac; the Mac's `deploy` stayed.
    assert_eq!(
        mac.skills
            .list_for_scope(scope())
            .await
            .expect("list")
            .len(),
        2
    );
    assert_eq!(
        mac.skills
            .read_content_for_scope(scope(), "deploy")
            .await
            .expect("deploy")
            .content,
        DEPLOY
    );
    // Nothing left to apply.
    let again = leg(&mac, &boxed, ConfigSyncDomain::Skills, false).await;
    assert!(
        again
            .iter()
            .all(|r| r.domains[&ConfigSyncDomain::Skills].applied_count == 0)
    );
}

/// A linked computer asks for the manifest every 40 seconds, all day. Once
/// the skills were read, asking again reads none of them, and an edit made
/// by anything, straight in the store, shows in the very next answer.
#[tokio::test]
async fn an_unchanged_skill_is_not_read_again_and_an_edit_shows_at_once() {
    let files = Arc::new(FaultInjecting::new(InMemoryBackend::new()));
    let skills =
        build_scoped_skill_management_port(UserId::new("alice").expect("user"), files.clone());
    let notes: Arc<dyn SyncNotes> = Arc::new(SettingsNotes::new(Arc::new(InMemoryBackend::new())));
    let service = ConfigSyncService::new(
        Arc::new(Identity(MAC)),
        "/data",
        "/home/alice",
        notes.clone(),
    )
    .with_handler(Arc::new(
        // Long enough that only the store's own mark can tell of the edit.
        SkillsDomainHandler::new(skills.clone(), notes).with_index_ttl(Duration::from_secs(3_600)),
    ));
    let digest = || async {
        service
            .manifest(caller(), false)
            .await
            .expect("manifest")
            .domains[&ConfigSyncDomain::Skills]
            .clone()
    };
    skills
        .install_for_scope(scope(), None, DEPLOY)
        .await
        .expect("install");

    let first = digest().await;
    assert_eq!(first.item_count, 1);
    let read = files.count(FilesystemOperation::ReadFile);
    assert_eq!(digest().await.hash, first.hash);
    assert_eq!(
        files.count(FilesystemOperation::ReadFile),
        read,
        "an unchanged skill was read again"
    );

    let deploy = files
        .recorded_paths(FilesystemOperation::WriteFile)
        .into_iter()
        .find(|path| path.as_str().ends_with("deploy/SKILL.md"))
        .expect("where the skill is kept");
    files
        .write_file(&deploy, format!("{DEPLOY}\nAlso tag it.\n").as_bytes())
        .await
        .expect("edit");
    assert_ne!(digest().await.hash, first.hash, "the edit was missed");
}

/// What the app does every 40 seconds while two computers are linked.
async fn look(host: &Host) {
    host.service
        .manifest(caller(), false)
        .await
        .expect("manifest");
}

async fn install(host: &Host, content: &str) {
    host.skills
        .install_for_scope(scope(), None, content)
        .await
        .expect("install");
}

async fn has_skill(host: &Host, name: &str) -> bool {
    host.skills
        .read_content_for_scope(scope(), name)
        .await
        .is_ok()
}

/// The same skill was on both computers before they ever carried one.
/// Removed on one, it goes from the other as well, which keeps a copy, and
/// it does not come back. Installed again later, it reaches both.
#[tokio::test]
async fn a_skill_removed_on_one_computer_goes_from_the_other_and_stays_gone() {
    let (mac, boxed) = (host(MAC), host(BOX));
    for one in [&mac, &boxed] {
        install(one, DEPLOY).await;
        look(one).await;
    }
    mac.skills
        .remove_for_scope(scope(), "deploy")
        .await
        .expect("remove");
    for _ in 0..2 {
        assert!(
            sync(&mac, &boxed, ConfigSyncDomain::Skills)
                .await
                .is_empty()
        );
        assert!(!has_skill(&mac, "deploy").await, "it came back");
        assert!(!has_skill(&boxed, "deploy").await, "it stayed there");
    }
    let manifests = [&mac, &boxed].map(|h| h.service.manifest(caller(), false));
    let [ours, theirs] = futures::future::join_all(manifests)
        .await
        .try_into()
        .expect("two");
    let hash = |m: Result<ConfigSyncManifest, ConfigSyncError>| {
        m.expect("manifest").domains[&ConfigSyncDomain::Skills]
            .hash
            .clone()
    };
    assert_eq!(hash(ours), hash(theirs), "nothing is left to carry");
    let kept = boxed
        .note_files
        .list_dir(
            &VirtualPath::new("/system/settings/config-sync/skill-backups/tenant-a/alice/deploy")
                .expect("path"),
        )
        .await
        .expect("a copy is kept");
    assert_eq!(kept.len(), 1);

    install(&boxed, DEPLOY).await;
    assert!(
        sync(&mac, &boxed, ConfigSyncDomain::Skills)
            .await
            .is_empty()
    );
    assert!(has_skill(&mac, "deploy").await && has_skill(&boxed, "deploy").await);
}

/// The other computer changed the skill meanwhile: the removal does not
/// take that work away, and the changed skill is back on both.
#[tokio::test]
async fn a_skill_edited_on_the_other_computer_outlives_its_removal() {
    let (mac, boxed) = (host(MAC), host(BOX));
    install(&mac, DEPLOY).await;
    assert!(
        sync(&mac, &boxed, ConfigSyncDomain::Skills)
            .await
            .is_empty()
    );
    let edited = format!("{DEPLOY}\nAnd tag it.\n");
    boxed
        .skills
        .update_for_scope(scope(), "deploy", &edited)
        .await
        .expect("edit");
    look(&boxed).await;
    mac.skills
        .remove_for_scope(scope(), "deploy")
        .await
        .expect("remove");
    look(&mac).await;
    assert!(
        sync(&mac, &boxed, ConfigSyncDomain::Skills)
            .await
            .is_empty()
    );
    for one in [&mac, &boxed] {
        assert_eq!(skill_text(one, "deploy").await, edited, "{}", one.id);
    }
}

/// A skill is only taken for removed when its folder is gone, and only by
/// the person whose it was: one that starts to hold a key, and one of
/// somebody else on the same installation, are left alone.
#[tokio::test]
async fn a_skill_that_cannot_be_carried_any_more_is_not_taken_for_removed() {
    let (mac, boxed) = (host(MAC), host(BOX));
    install(&mac, DEPLOY).await;
    assert!(
        sync(&mac, &boxed, ConfigSyncDomain::Skills)
            .await
            .is_empty()
    );
    mac.skills
        .replace_bundle_for_scope(
            scope(),
            "deploy",
            vec![
                ("SKILL.md".to_string(), DEPLOY.as_bytes().to_vec()),
                (
                    "deploy.pem".to_string(),
                    b"-----BEGIN PRIVATE KEY-----\n".to_vec(),
                ),
            ],
        )
        .await
        .expect("a key beside it");
    look(&mac).await;
    sync(&mac, &boxed, ConfigSyncDomain::Skills).await;
    assert!(has_skill(&boxed, "deploy").await, "taken for removed");

    let bob = ProductSurfaceCaller::new(
        TenantId::new("tenant-a").expect("tenant"),
        UserId::new("bob").expect("user"),
        None,
        None,
    );
    let page = boxed
        .service
        .export(
            bob,
            ConfigSyncExportRequest {
                domains: vec![ConfigSyncDomain::Skills],
                ..Default::default()
            },
        )
        .await
        .expect("bob's page");
    let Some(ConfigSyncDomainPayload::Skills(page)) = page.domains.get(&ConfigSyncDomain::Skills)
    else {
        panic!("no skills page");
    };
    assert!(
        page.items.is_empty(),
        "alice's skill was listed for bob: {:?}",
        page.items
    );
}

/// Tell `host` (as if from `from`) that `main` is the main computer,
/// chosen at `set_at`.
async fn choose_main(host: &Host, from: &str, main: Option<&str>, set_at: i64) {
    host.service
        .apply(
            caller(),
            ConfigSyncApplyRequest {
                snapshot: ConfigSnapshotV1 {
                    schema_version: CONFIG_SYNC_SCHEMA_VERSION,
                    source_environment_id: from.to_string(),
                    source_os: String::new(),
                    generated_at: chrono::Utc::now(),
                    domains: BTreeMap::new(),
                },
                domains: Vec::new(),
                merge_back: false,
                primary: Some(SyncPrimary {
                    environment_id: main.map(str::to_string),
                    set_at,
                }),
                roles: None,
            },
        )
        .await
        .expect("choose the main computer");
}

async fn skill_text(host: &Host, name: &str) -> String {
    host.skills
        .read_content_for_scope(scope(), name)
        .await
        .expect("skill")
        .content
}

#[tokio::test]
async fn with_a_main_computer_its_edit_wins_a_clash_and_a_mirrors_own_edits_still_go_up() {
    let (mac, boxed) = (host(MAC), host(BOX));
    mac.skills
        .install_for_scope(scope(), None, DEPLOY)
        .await
        .expect("install on the mac");
    assert!(
        sync(&mac, &boxed, ConfigSyncDomain::Skills)
            .await
            .is_empty()
    );
    assert_eq!(skill_text(&boxed, "deploy").await, DEPLOY);

    // The Mac is chosen as the main computer; the box hears it from the
    // Mac, and a later choice of none would win over it.
    choose_main(&mac, MAC, Some(MAC), 10).await;
    choose_main(&boxed, MAC, Some(MAC), 10).await;
    choose_main(&boxed, MAC, Some(BOX), 5).await;
    assert_eq!(
        boxed.service.primary().await.expect("primary").id(),
        Some(MAC),
        "an earlier choice does not replace a later one"
    );

    // Both edit `deploy`; the box's edit is the later one.
    let on_mac = "---\nname: deploy\ndescription: mac\n---\n# Mac\n";
    let on_box = "---\nname: deploy\ndescription: box\n---\n# Box\n";
    mac.skills
        .update_for_scope(scope(), "deploy", on_mac)
        .await
        .expect("edit on the mac");
    std::thread::sleep(Duration::from_millis(5));
    boxed
        .skills
        .update_for_scope(scope(), "deploy", on_box)
        .await
        .expect("edit on the box");
    // A skill only the box has goes to the Mac all the same.
    boxed
        .skills
        .install_for_scope(
            scope(),
            None,
            "---\nname: box-only\ndescription: local\n---\n# Local\n",
        )
        .await
        .expect("install on the box");
    // The box's edit is first seen here: it is the later change.
    boxed
        .service
        .manifest(caller(), true)
        .await
        .expect("box looks");

    assert!(
        sync(&mac, &boxed, ConfigSyncDomain::Skills)
            .await
            .is_empty()
    );
    assert_eq!(skill_text(&mac, "deploy").await, on_mac);
    assert_eq!(
        skill_text(&boxed, "deploy").await,
        on_mac,
        "the main computer's edit wins"
    );
    assert_eq!(
        skill_text(&mac, "box-only").await,
        "---\nname: box-only\ndescription: local\n---\n# Local\n"
    );

    // Now only the box edits: that edit reaches the Mac.
    let later = "---\nname: deploy\ndescription: box again\n---\n# Box again\n";
    boxed
        .skills
        .update_for_scope(scope(), "deploy", later)
        .await
        .expect("edit on the box");
    assert!(
        sync(&mac, &boxed, ConfigSyncDomain::Skills)
            .await
            .is_empty()
    );
    assert_eq!(skill_text(&mac, "deploy").await, later);
    assert_eq!(skill_text(&boxed, "deploy").await, later);
}

#[tokio::test]
async fn an_itemized_domain_is_never_part_of_an_everything_export() {
    let mac = host(MAC);
    mac.documents.set("MEMORY.md", "x\n");
    let all = mac
        .service
        .export(caller(), ConfigSyncExportRequest::default())
        .await
        .expect("export");
    assert_eq!(
        all.domains.keys().copied().collect::<Vec<_>>(),
        [ConfigSyncDomain::SkillUsage]
    );
}

#[tokio::test]
async fn an_edit_that_lands_during_a_pass_is_never_written_over() {
    let (mac, boxed) = (host(MAC), host(BOX));
    mac.documents.set("MEMORY.md", "v0\n");
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());

    // The Mac moves on to v1; the page that carries it is cut, and before
    // it is applied an agent on the box writes its own v2.
    mac.documents.set("MEMORY.md", "v1 from the Mac\n");
    let snapshot = mac
        .service
        .export(
            caller(),
            ConfigSyncExportRequest {
                domains: vec![MEMORY],
                ..Default::default()
            },
        )
        .await
        .expect("export");
    boxed.documents.set("MEMORY.md", "v2 from the box\n");
    let report = boxed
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
    // Seen with the edit in view: both changed, so the box's text is kept
    // aside before the Mac's takes the path. Nothing is lost.
    let outcome = &report.domains[&MEMORY];
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.contains("changed on both")),
        "{outcome:?}"
    );
    let kept: Vec<String> = boxed
        .documents
        .paths()
        .into_iter()
        .filter(|path| path.starts_with("sync-conflicts/"))
        .collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(
        boxed.documents.get(&kept[0]).as_deref(),
        Some("v2 from the box\n")
    );
}

#[tokio::test]
async fn an_edited_conflict_copy_is_never_written_over() {
    let (mac, boxed) = (host(MAC), host(BOX));
    mac.documents.set("notes/plan.md", "v1\n");
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    mac.documents.set("notes/plan.md", "the Mac's plan\n");
    boxed.documents.set("notes/plan.md", "the box's plan\n");
    assert_eq!(sync(&mac, &boxed, MEMORY).await.len(), 1);
    let copy = boxed
        .documents
        .paths()
        .into_iter()
        .find(|path| path.starts_with("sync-conflicts/"))
        .expect("copy");

    // An agent rewrites the copy, and later the same conflict happens
    // again with the same losing text.
    for host in [&mac, &boxed] {
        host.documents
            .set(&copy, "the agent's notes on the conflict\n");
    }
    boxed.documents.set("notes/plan.md", "the box's plan\n");
    mac.documents.set("notes/plan.md", "the Mac's newer plan\n");
    let warnings = sync(&mac, &boxed, MEMORY).await;
    assert!(
        warnings.iter().any(|w| w.contains("changed on both")),
        "{warnings:?}"
    );
    assert_eq!(
        boxed.documents.get(&copy).as_deref(),
        Some("the agent's notes on the conflict\n"),
        "the edited copy is theirs"
    );
    let copies: Vec<String> = boxed
        .documents
        .paths()
        .into_iter()
        .filter(|path| path.starts_with("sync-conflicts/"))
        .collect();
    assert_eq!(copies.len(), 2, "{copies:?}");
    assert!(
        copies
            .iter()
            .any(|path| boxed.documents.get(path).as_deref() == Some("the box's plan\n"))
    );
}

#[tokio::test]
async fn a_document_archived_before_the_computers_ever_synced_stays_archived() {
    let (mac, boxed) = (host(MAC), host(BOX));
    // Both already hold the same document; no pass has recorded that yet.
    mac.documents.set("notes/old.md", "old\n");
    // The box archived its copy (the provider keeps it under archive/).
    boxed
        .documents
        .set("archive/20261126T100000Z/notes/old.md", "old\n");

    // Another was edited on the box and then archived there: its archived
    // text is not the Mac's, and it is a removal all the same.
    mac.documents.set("notes/draft.md", "first draft\n");
    boxed
        .documents
        .set("archive/20261126T110000Z/notes/draft.md", "second draft\n");
    // A document elsewhere that merely ends the same way is not confused
    // with it.
    mac.documents.set("old.md", "another document\n");

    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    assert_eq!(boxed.documents.get("notes/old.md"), None, "resurrected");
    assert_eq!(boxed.documents.get("notes/draft.md"), None, "resurrected");
    assert_eq!(
        boxed.documents.get("old.md").as_deref(),
        Some("another document\n")
    );
    // The archive is the box's own: it is not carried to the Mac.
    assert!(
        mac.documents
            .paths()
            .iter()
            .all(|path| !path.starts_with("archive/"))
    );
    // And it stays that way on the next pass.
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    assert_eq!(boxed.documents.get("notes/old.md"), None);
}

#[tokio::test]
async fn a_replaced_skill_loses_its_stale_files_and_keeps_loading() {
    let (mac, boxed) = (host(MAC), host(BOX));
    let files = |extra: &str| {
        vec![
            ("SKILL.md".to_string(), DEPLOY.as_bytes().to_vec()),
            (format!("scripts/{extra}.sh"), b"echo hi\n".to_vec()),
        ]
    };
    boxed
        .skills
        .replace_bundle_for_scope(scope(), "deploy", files("old"))
        .await
        .expect("first bundle");
    mac.skills
        .replace_bundle_for_scope(scope(), "deploy", files("new"))
        .await
        .expect("mac bundle");
    let before = items::files_hash(
        &boxed
            .skills
            .export_bundle_for_scope(scope(), "deploy")
            .await
            .expect("bundle"),
    );
    assert!(
        sync(&mac, &boxed, ConfigSyncDomain::Skills)
            .await
            .is_empty()
    );
    let mut names: Vec<String> = boxed
        .skills
        .export_bundle_for_scope(scope(), "deploy")
        .await
        .expect("bundle")
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    names.sort();
    assert_eq!(names, ["SKILL.md", "scripts/new.sh"]);
    // The box's own bundle, with the file only it had, was kept first.
    let short: String = before
        .trim_start_matches("sha256:")
        .chars()
        .take(16)
        .collect();
    let copy = boxed
        .notes
        .read(&["skill-backups", "tenant-a", "alice", "deploy", &short])
        .await
        .expect("read")
        .expect("a copy of the replaced bundle");
    let copy: Vec<serde_json::Value> = serde_json::from_slice(&copy).expect("json");
    assert!(
        copy.iter().any(|file| file["path"] == "scripts/old.sh"),
        "{copy:?}"
    );
    // A bundle with a path that leaves the skill is refused before anything
    // of the skill in place is touched.
    let bad = vec![
        ("SKILL.md".to_string(), DEPLOY.as_bytes().to_vec()),
        ("../escape.sh".to_string(), b"x".to_vec()),
    ];
    assert!(
        boxed
            .skills
            .replace_bundle_for_scope(scope(), "deploy", bad)
            .await
            .is_err()
    );
    assert_eq!(
        boxed
            .skills
            .export_bundle_for_scope(scope(), "deploy")
            .await
            .expect("bundle")
            .len(),
        2
    );
}

#[tokio::test]
async fn a_change_back_to_an_earlier_text_still_moves() {
    let (mac, boxed) = (host(MAC), host(BOX));
    mac.documents.set("notes/a.md", "X\n");
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    // The box moves to Y, which reaches the Mac.
    boxed.documents.set("notes/a.md", "Y\n");
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    assert_eq!(mac.documents.get("notes/a.md").as_deref(), Some("Y\n"));
    // The Mac goes back to X: a real edit since both agreed on Y, so it
    // moves, although X is also what they agreed on before.
    mac.documents.set("notes/a.md", "X\n");
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    assert_eq!(boxed.documents.get("notes/a.md").as_deref(), Some("X\n"));
    assert_eq!(hash(&mac, MEMORY).await, hash(&boxed, MEMORY).await);
}

#[tokio::test]
async fn a_skill_file_that_would_become_a_folder_is_refused_and_the_skill_stays() {
    let boxed = host(BOX);
    let bundle = |extra: &str| {
        vec![
            ("SKILL.md".to_string(), DEPLOY.as_bytes().to_vec()),
            (extra.to_string(), b"x\n".to_vec()),
        ]
    };
    boxed
        .skills
        .replace_bundle_for_scope(scope(), "deploy", bundle("scripts/tool"))
        .await
        .expect("file");
    for swapped in ["scripts/tool/run.sh", "scripts"] {
        assert!(
            boxed
                .skills
                .replace_bundle_for_scope(scope(), "deploy", bundle(swapped))
                .await
                .is_err(),
            "{swapped}"
        );
        let mut names: Vec<String> = boxed
            .skills
            .export_bundle_for_scope(scope(), "deploy")
            .await
            .expect("bundle")
            .into_iter()
            .map(|(path, _)| path)
            .collect();
        names.sort();
        assert_eq!(names, ["SKILL.md", "scripts/tool"], "untouched");
    }
}

#[tokio::test]
async fn a_pass_cut_short_does_not_strand_the_next_edit() {
    let (mac, boxed) = (host(MAC), host(BOX));
    mac.documents.set("notes/a.md", "v0\n");
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    // The Mac's v1 reaches the box, and the pass ends there: the Mac never
    // records that the box took it.
    mac.documents.set("notes/a.md", "v1\n");
    leg(&mac, &boxed, MEMORY, false).await;
    assert_eq!(boxed.documents.get("notes/a.md").as_deref(), Some("v1\n"));
    // The box then rewrites it (not an append).
    boxed.documents.set("notes/a.md", "rewritten on the box\n");
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    for host in [&mac, &boxed] {
        assert_eq!(
            host.documents.get("notes/a.md").as_deref(),
            Some("rewritten on the box\n"),
            "{}",
            host.id
        );
    }
}

#[tokio::test]
async fn a_document_archived_after_it_was_agreed_stays_archived_when_the_other_side_edits_it() {
    let (mac, boxed) = (host(MAC), host(BOX));
    mac.documents.set("notes/a.md", "v0\n");
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    // Archived on the box, then edited on the Mac.
    boxed.documents.remove("notes/a.md");
    boxed
        .documents
        .set("archive/20261126T120000Z/notes/a.md", "v0\n");
    mac.documents.set("notes/a.md", "v1\n");
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    assert_eq!(boxed.documents.get("notes/a.md"), None, "resurrected");
    assert_eq!(mac.documents.get("notes/a.md").as_deref(), Some("v1\n"));
}

/// What a person removes from memory, the agents on the other computer stop
/// remembering too: it goes to the archive there, with its text. Written
/// again later, on either computer, it is a document like any other.
#[tokio::test]
async fn a_document_removed_on_one_computer_is_archived_on_the_other() {
    let (mac, boxed) = (host(MAC), host(BOX));
    let archived = "archive/20261222T120000Z/notes/a.md";
    let remove = |host: &Host| {
        let text = host.documents.get("notes/a.md").expect("held");
        host.documents.remove("notes/a.md");
        host.documents.set(archived, &text);
    };
    mac.documents.set("notes/a.md", "v0\n");
    mac.documents.set("notes/b.md", "kept\n");
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    remove(&mac);
    for _ in 0..2 {
        assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
        assert_eq!(mac.documents.get("notes/a.md"), None, "it came back");
        assert_eq!(boxed.documents.get("notes/a.md"), None, "it stayed there");
        assert_eq!(boxed.documents.get(archived).as_deref(), Some("v0\n"));
        assert_eq!(boxed.documents.get("notes/b.md").as_deref(), Some("kept\n"));
    }

    // The very same text again, on the computer it was archived on for us.
    boxed.documents.set("notes/a.md", "v0\n");
    for _ in 0..2 {
        assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
        for host in [&mac, &boxed] {
            let text = host.documents.get("notes/a.md");
            assert_eq!(text.as_deref(), Some("v0\n"), "{}", host.id);
        }
    }

    // Removed on the one, edited on the other: the edit stays where it is,
    // however often the two meet.
    remove(&boxed);
    mac.documents.set("notes/a.md", "v1\n");
    for _ in 0..3 {
        assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
        assert_eq!(mac.documents.get("notes/a.md").as_deref(), Some("v1\n"));
        assert_eq!(boxed.documents.get("notes/a.md"), None);
    }
}

#[tokio::test]
async fn a_skill_that_holds_a_key_is_carried_neither_out_nor_over() {
    let (mac, boxed) = (host(MAC), host(BOX));
    let key = b"-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7VJTUt9Us8cKj\n-----END PRIVATE KEY-----\n".to_vec();
    let bundle_of = |name: &str, extra: (&str, Vec<u8>)| {
        let manifest = format!("---\nname: {name}\ndescription: test\n---\n# {name}\n");
        vec![
            ("SKILL.md".to_string(), manifest.into_bytes()),
            (extra.0.to_string(), extra.1),
        ]
    };
    // On the Mac: a skill with a key file is not exported, and says so.
    mac.skills
        .replace_bundle_for_scope(
            scope(),
            "deploy",
            bundle_of("deploy", ("deploy.pem", key.clone())),
        )
        .await
        .expect("mac skill");
    let warnings = sync(&mac, &boxed, ConfigSyncDomain::Skills).await;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("deploy.pem"), "{warnings:?}");
    assert!(
        boxed
            .skills
            .read_content_for_scope(scope(), "deploy")
            .await
            .is_err()
    );

    // On the box: a skill that holds a key of its own is not replaced.
    mac.skills
        .replace_bundle_for_scope(
            scope(),
            "review",
            bundle_of("review", ("notes.md", b"new\n".to_vec())),
        )
        .await
        .expect("mac skill");
    boxed
        .skills
        .replace_bundle_for_scope(
            scope(),
            "review",
            bundle_of("review", ("notes.md", key.clone())),
        )
        .await
        .expect("box skill");
    let warnings = sync(&mac, &boxed, ConfigSyncDomain::Skills).await;
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("the one here holds a key")),
        "{warnings:?}"
    );
    let kept = boxed
        .skills
        .export_bundle_for_scope(scope(), "review")
        .await
        .expect("bundle");
    assert!(
        kept.iter().any(|(_, bytes)| *bytes == key),
        "the key is still there"
    );

    // A bundle that names a path as a file and as a folder is refused
    // before anything of the skill in place is touched.
    let malformed = vec![
        ("SKILL.md".to_string(), DEPLOY.as_bytes().to_vec()),
        ("notes.md".to_string(), b"changed\n".to_vec()),
        ("z".to_string(), b"x".to_vec()),
        ("z/run.sh".to_string(), b"x".to_vec()),
    ];
    assert!(
        boxed
            .skills
            .replace_bundle_for_scope(scope(), "review", malformed)
            .await
            .is_err()
    );
    let after = boxed
        .skills
        .export_bundle_for_scope(scope(), "review")
        .await
        .expect("bundle");
    assert!(after.iter().any(|(_, bytes)| *bytes == key), "untouched");
}

#[tokio::test]
async fn conversation_records_are_each_computers_own() {
    let (mac, boxed) = (host(MAC), host(BOX));
    mac.documents
        .set("threads/t1/run-1.md", "user: hi\nassistant: hello\n");
    mac.documents.set("MEMORY.md", "kept\n");
    assert!(sync(&mac, &boxed, MEMORY).await.is_empty());
    assert_eq!(boxed.documents.paths(), ["MEMORY.md"]);
    assert_eq!(hash(&mac, MEMORY).await, hash(&boxed, MEMORY).await);
}

struct NoTools;

#[async_trait]
impl ironclaw_product_contracts::operator_tools::RebornOperatorToolCatalog for NoTools {
    async fn list_operator_tools(
        &self,
        _: &UserId,
    ) -> Vec<ironclaw_product_contracts::operator_tools::RebornOperatorToolInfo> {
        Vec::new()
    }
}

#[tokio::test]
async fn an_override_reset_on_either_computer_is_reset_on_the_other_and_a_later_change_wins() {
    use ironclaw_approvals::test_support::{
        in_memory_backed_auto_approve_setting_store,
        in_memory_backed_capability_permission_override_store,
        in_memory_backed_persistent_approval_policy_store,
    };
    use ironclaw_approvals::{
        CapabilityPermissionOverride, CapabilityPermissionOverrideInput,
        CapabilityPermissionOverrideKey, CapabilityPermissionOverrideStorePort,
    };
    use ironclaw_host_api::ids::CapabilityId;
    use ironclaw_host_api::scope::Principal;

    const APPROVALS: ConfigSyncDomain = ConfigSyncDomain::Approvals;
    struct Side {
        overrides: Arc<dyn CapabilityPermissionOverrideStorePort>,
        service: ConfigSyncService,
    }
    let side = |id: &'static str| {
        let overrides: Arc<dyn CapabilityPermissionOverrideStorePort> =
            Arc::new(in_memory_backed_capability_permission_override_store());
        let notes: Arc<dyn SyncNotes> =
            Arc::new(SettingsNotes::new(Arc::new(InMemoryBackend::new())));
        let service = ConfigSyncService::new(Arc::new(Identity(id)), "/data", "/home/alice", notes)
            .with_handler(Arc::new(ApprovalsDomainHandler::new(
                Arc::new(in_memory_backed_auto_approve_setting_store()),
                overrides.clone(),
                Arc::new(in_memory_backed_persistent_approval_policy_store()),
                Arc::new(NoTools),
            )));
        Side { overrides, service }
    };
    let (mac, boxed) = (side(MAC), side(BOX));
    let set = |side: &Side, raw: &str, state: Option<CapabilityPermissionOverride>| {
        let overrides = side.overrides.clone();
        let capability_id = CapabilityId::new(raw).expect("capability");
        async move {
            match state {
                Some(state) => {
                    overrides
                        .set(CapabilityPermissionOverrideInput {
                            scope: scope(),
                            capability_id,
                            state,
                            updated_by: Principal::User(UserId::new("alice").expect("user")),
                        })
                        .await
                        .expect("set");
                }
                None => {
                    overrides
                        .clear(&CapabilityPermissionOverrideKey::new(
                            &scope(),
                            capability_id,
                        ))
                        .await
                        .expect("clear");
                }
            }
        }
    };
    let held = |side: &Side| {
        let overrides = side.overrides.clone();
        async move {
            let mut out: Vec<String> = overrides
                .list_for_scope(&scope())
                .await
                .expect("list")
                .into_iter()
                .map(|record| record.key.capability_id.as_str().to_string())
                .collect();
            out.sort();
            out
        }
    };
    let leg = |from: &'static Side, to: &'static Side| async move {
        let snapshot = from
            .service
            .export(
                caller(),
                ConfigSyncExportRequest {
                    domains: vec![APPROVALS],
                    ..Default::default()
                },
            )
            .await
            .expect("export");
        to.service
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
            .expect("apply")
    };
    let (mac, boxed): (&'static Side, &'static Side) =
        (Box::leak(Box::new(mac)), Box::leak(Box::new(boxed)));
    // Both legs, the way each app carries them.
    let pass = || async {
        leg(mac, boxed).await;
        leg(boxed, mac).await;
    };

    let off = Some(CapabilityPermissionOverride::Disabled);
    set(mac, "demo.shared", off).await;
    set(mac, "demo.edited", off).await;
    set(boxed, "demo.box_only", off).await;
    // Computer-use tools act on each computer's own screen: never carried.
    set(mac, "computer_use.cua-driver.click", off).await;
    pass().await;
    // Each side's own reached the other.
    let all = ["demo.box_only", "demo.edited", "demo.shared"];
    assert_eq!(held(boxed).await, all);
    assert_eq!(
        held(mac).await,
        [
            "computer_use.cua-driver.click",
            "demo.box_only",
            "demo.edited",
            "demo.shared"
        ]
    );
    set(mac, "computer_use.cua-driver.click", None).await;

    // Reset on the box: reset on the Mac too.
    tokio::time::sleep(Duration::from_millis(5)).await;
    set(boxed, "demo.box_only", None).await;
    set(mac, "demo.edited", None).await;
    pass().await;
    assert_eq!(held(boxed).await, ["demo.shared"]);
    assert_eq!(held(mac).await, ["demo.shared"]);

    // The box sets one again after the Mac's reset was seen: the later
    // change wins on both.
    tokio::time::sleep(Duration::from_millis(5)).await;
    set(
        boxed,
        "demo.edited",
        Some(CapabilityPermissionOverride::AskEachTime),
    )
    .await;
    pass().await;
    assert_eq!(held(mac).await, ["demo.edited", "demo.shared"]);
    // A second pass moves nothing.
    let quiet = leg(mac, boxed).await;
    assert_eq!(quiet.domains[&APPROVALS].applied_count, 0);
    let quiet = leg(boxed, mac).await;
    assert_eq!(quiet.domains[&APPROVALS].applied_count, 0);
}

/// Skills a plugin or extension package brings are installed with it, as
/// the build's own (system) skills: they are never exported as the
/// person's skills, so another computer gets only the plugin's absence.
#[tokio::test]
async fn plugin_bundled_skills_are_never_synced() {
    use ironclaw_filesystem::RootFilesystem;
    use ironclaw_host_api::path::VirtualPath;
    let (mac, boxed) = (host(MAC), host(BOX));
    let plugin_skill = "---\nname: computer-use\ndescription: drive the screen\n---\n# Use\n";
    mac.skill_files
        .write_file(
            &VirtualPath::new("/projects/system/skills/computer-use/SKILL.md").expect("path"),
            plugin_skill.as_bytes(),
        )
        .await
        .expect("plugin skill");
    mac.skills
        .replace_bundle_for_scope(
            scope(),
            "deploy",
            vec![("SKILL.md".to_string(), DEPLOY.as_bytes().to_vec())],
        )
        .await
        .expect("own skill");
    let listed = mac.skills.list_for_scope(scope()).await.expect("list");
    assert!(
        listed.iter().any(|skill| skill.name == "computer-use"
            && skill.source == ironclaw_skills::ManagedSkillSource::System),
        "the plugin's skill is there on its own computer: {listed:?}"
    );

    let snapshot = mac
        .service
        .export(
            caller(),
            ConfigSyncExportRequest {
                domains: vec![ConfigSyncDomain::Skills],
                ..Default::default()
            },
        )
        .await
        .expect("export");
    let Some(ConfigSyncDomainPayload::Skills(page)) =
        snapshot.domains.get(&ConfigSyncDomain::Skills)
    else {
        panic!("skills page: {snapshot:?}");
    };
    let keys: Vec<&str> = page.items.iter().map(|item| item.key.as_str()).collect();
    assert_eq!(keys, ["deploy"], "only the person's own skill is exported");

    assert!(
        sync(&mac, &boxed, ConfigSyncDomain::Skills)
            .await
            .is_empty()
    );
    assert!(
        boxed
            .skills
            .read_content_for_scope(scope(), "deploy")
            .await
            .is_ok()
    );
    let arrived = boxed.skills.list_for_scope(scope()).await.expect("list");
    assert!(
        arrived.iter().all(|skill| skill.name != "computer-use"),
        "a plugin's skill never arrives: {arrived:?}"
    );
}

/// A manifest answers from a recent index for 30 seconds; `fresh` (the
/// person's "Sync now", a thread move's pre-sync) reads every document
/// again, so an edit made just before is never reported "Up to date".
#[tokio::test]
async fn a_fresh_manifest_sees_an_edit_the_cached_index_does_not() {
    let documents = Arc::new(Documents::default());
    let notes: Arc<dyn SyncNotes> = Arc::new(SettingsNotes::new(Arc::new(InMemoryBackend::new())));
    let service = ConfigSyncService::new(Arc::new(Identity(MAC)), "/data", "/home/alice", notes)
        .with_handler(Arc::new(MemoryDomainHandler::new(
            documents.clone() as Arc<dyn MemoryDocumentsSource>,
            Arc::new(Bases::default()),
        )));
    let memory_hash = |fresh| {
        let service = &service;
        async move {
            service
                .manifest(caller(), fresh)
                .await
                .expect("manifest")
                .domains[&MEMORY]
                .hash
                .clone()
        }
    };
    documents.set("MEMORY.md", "before\n");
    let before = memory_hash(false).await;
    documents.set("MEMORY.md", "after\n");
    assert_eq!(memory_hash(false).await, before, "answered from the index");
    let fresh = memory_hash(true).await;
    assert_ne!(fresh, before, "read afresh");
    assert_eq!(
        memory_hash(false).await,
        fresh,
        "the fresh read refreshed it"
    );
}
