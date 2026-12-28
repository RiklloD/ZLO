//! Backend-to-backend automatic config sync over `Full` peer links.
//!
//! The same pass the desktop app carries
//! (`ironclaw_product_contracts::config_sync_engine`), run here between
//! this backend (in process, through `ProductSurface`) and each environment
//! it holds a `Full` link to (over `/api/peer/v1/config-sync/*`). This
//! module is the two ends and the schedule. Plugins never travel:
//! `ConfigSyncDomain` has no plugin domain and `keys` refuses plugin and
//! channel secrets.
//!
//! [`tick`] decides when: on first sight of a link, when this machine's
//! manifest changed and held still for one tick, and every
//! [`REMOTE_CHECK_EVERY`] (edits made on the other computer). A peer that
//! cannot be reached backs off; one that predates the routes (404) is left
//! alone for [`UNSUPPORTED_PAUSE`]. The due peers' manifests are read a few
//! at a time, so one that cannot be reached holds up no other; the passes
//! themselves run one after another, so two never write this backend at
//! once.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::Utc;
use futures::StreamExt;
use ironclaw_host_api::ids::ActivityId;
use ironclaw_product_contracts::config_sync::{
    CONFIG_SYNC_APPLY_COMMAND, CONFIG_SYNC_EXPORT_VIEW_ID, CONFIG_SYNC_MANIFEST_VIEW_ID,
    ConfigSyncDomain,
};
use ironclaw_product_contracts::config_sync_engine::{
    PassError, PassOptions, Side, SyncEnd, SyncMemo, carry, manifest_of,
};
use ironclaw_product_contracts::environment_access::PeerLinkAccess;
use ironclaw_product_contracts::peer::{
    PEER_CONFIG_SYNC_APPLY_PATH, PEER_CONFIG_SYNC_EXPORT_PATH, PEER_CONFIG_SYNC_MANIFEST_PATH,
    PeerLinkService,
};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceQueryRequest,
};
use serde_json::{Value, json};

use crate::peer_client::{HttpPeerLinkService, PeerSendError};

/// Every peer is checked this often for edits made over there.
const REMOTE_CHECK_EVERY: Duration = Duration::from_secs(5 * 60);
/// A peer whose routes answer 404 (an older build) is left alone this long.
const UNSUPPORTED_PAUSE: Duration = Duration::from_secs(6 * 60 * 60);
/// Back-off after consecutive failed passes to one peer, in seconds.
const BACKOFF_SECS: [u64; 5] = [30, 60, 120, 300, 600];
/// Due peers whose manifests are read at the same time.
const PEER_CHECKS: usize = 4;

type Hashes = BTreeMap<ConfigSyncDomain, String>;

/// Why one end could not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SyncError {
    /// The route is not there (a peer older than backend-to-backend sync).
    NotFound,
    Failed(String),
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("config sync route not found"),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

impl SyncError {
    fn of(error: PassError<Self>) -> Self {
        error.into_end(Self::Failed)
    }
}

/// One end of a pass run from here.
type End<'a> = dyn SyncEnd<Error = SyncError> + 'a;

/// This backend, through its own `ProductSurface`. Also what the peer
/// routes forward to on the receiving side.
pub(crate) struct HereEnd {
    surface: Arc<dyn ProductSurface>,
    caller: ProductSurfaceCaller,
}

impl HereEnd {
    pub(crate) fn new(surface: Arc<dyn ProductSurface>, caller: ProductSurfaceCaller) -> Self {
        Self { surface, caller }
    }

    async fn view(&self, view_id: &str, input: Value) -> Result<Value, ProductSurfaceError> {
        let page = self
            .surface
            .query(
                self.caller.clone(),
                ProductSurfaceQueryRequest {
                    view_id: view_id.to_string(),
                    input,
                    cursor: None,
                    limit: None,
                },
            )
            .await?;
        page.items
            .into_iter()
            .next()
            .ok_or_else(ProductSurfaceError::internal)
    }

    pub(crate) async fn read_manifest(&self, fresh: bool) -> Result<Value, ProductSurfaceError> {
        self.view(CONFIG_SYNC_MANIFEST_VIEW_ID, json!({ "fresh": fresh }))
            .await
    }

    pub(crate) async fn read_export(&self, request: Value) -> Result<Value, ProductSurfaceError> {
        self.view(CONFIG_SYNC_EXPORT_VIEW_ID, request).await
    }

    pub(crate) async fn run_apply(&self, request: Value) -> Result<Value, ProductSurfaceError> {
        // A fresh activity each time: a recorded activity replays its old
        // outcome, and the same snapshot may need applying again.
        let response = self
            .surface
            .invoke(
                self.caller.clone(),
                ProductSurfaceInvokeRequest {
                    operation_id: CONFIG_SYNC_APPLY_COMMAND.capability_id()?,
                    input: request,
                    activity_id: ActivityId::new(),
                },
            )
            .await?;
        Ok(response.output)
    }
}

fn local_failed(error: ProductSurfaceError) -> SyncError {
    SyncError::Failed(format!("local config sync failed: {error}"))
}

#[async_trait]
impl SyncEnd for HereEnd {
    type Error = SyncError;

    async fn manifest(&self, fresh: bool) -> Result<Value, SyncError> {
        self.read_manifest(fresh).await.map_err(local_failed)
    }
    async fn export(&self, request: &Value) -> Result<Value, SyncError> {
        self.read_export(request.clone())
            .await
            .map_err(local_failed)
    }
    async fn apply(&self, request: &Value) -> Result<Value, SyncError> {
        self.run_apply(request.clone()).await.map_err(local_failed)
    }
}

/// A linked environment, over its peer link.
struct PeerEnd<'a> {
    links: &'a HttpPeerLinkService,
    environment_id: String,
}

fn peer_failed(error: PeerSendError) -> SyncError {
    match error {
        PeerSendError::NotFound(_) => SyncError::NotFound,
        PeerSendError::NotTaken(error) | PeerSendError::Other(error) => {
            SyncError::Failed(error.to_string())
        }
    }
}

#[async_trait]
impl SyncEnd for PeerEnd<'_> {
    type Error = SyncError;

    async fn manifest(&self, fresh: bool) -> Result<Value, SyncError> {
        let path = if fresh {
            format!("{PEER_CONFIG_SYNC_MANIFEST_PATH}?fresh=true")
        } else {
            PEER_CONFIG_SYNC_MANIFEST_PATH.to_string()
        };
        self.links
            .send_json::<Value>(&self.environment_id, &path, None)
            .await
            .map_err(peer_failed)
    }
    async fn export(&self, request: &Value) -> Result<Value, SyncError> {
        self.links
            .send_json(
                &self.environment_id,
                PEER_CONFIG_SYNC_EXPORT_PATH,
                Some(request),
            )
            .await
            .map_err(peer_failed)
    }
    async fn apply(&self, request: &Value) -> Result<Value, SyncError> {
        self.links
            .send_json(
                &self.environment_id,
                PEER_CONFIG_SYNC_APPLY_PATH,
                Some(request),
            )
            .await
            .map_err(peer_failed)
    }
}

// ---------------------------------------------------------------------------
// Scheduling, per link.
// ---------------------------------------------------------------------------

/// What the background loop keeps between ticks.
#[derive(Default)]
pub(crate) struct PeerSyncState {
    /// This machine's manifest as last synced from.
    last_local_manifest: Option<Hashes>,
    /// A changed manifest seen once: carried when it holds still a tick.
    pending_local_change: Option<Hashes>,
    peers: HashMap<String, PeerSyncPeer>,
}

#[derive(Default)]
struct PeerSyncPeer {
    memo: SyncMemo,
    /// Not before this (back-off or an older peer's pause).
    next_allowed_at: Option<Instant>,
    failures: usize,
    last_remote_check: Option<Instant>,
}

impl PeerSyncState {
    /// Take this machine's current manifest; `true` when a change has held
    /// still for one tick and should be carried now.
    fn observe_local(&mut self, hashes: Hashes) -> bool {
        match &self.last_local_manifest {
            None => {
                // First sight: every link is new, so due anyway.
                self.last_local_manifest = Some(hashes);
                self.pending_local_change = None;
                false
            }
            Some(last) if *last == hashes => {
                self.pending_local_change = None;
                false
            }
            Some(_) if self.pending_local_change.as_ref() == Some(&hashes) => {
                self.last_local_manifest = Some(hashes);
                self.pending_local_change = None;
                true
            }
            Some(_) => {
                self.pending_local_change = Some(hashes);
                false
            }
        }
    }

    /// Forget links no longer eligible.
    fn keep_only(&mut self, ids: &BTreeSet<&str>) {
        self.peers.retain(|id, _| ids.contains(id.as_str()));
    }

    /// One pass to every peer that is due. Returns whether any wrote.
    async fn run_due<'a>(
        &mut self,
        local: &'a End<'a>,
        peers: &[(String, &'a End<'a>)],
        local_changed: bool,
        now: Instant,
    ) -> bool {
        let due: Vec<(String, &'a End<'a>)> = peers
            .iter()
            .filter(|(id, _)| {
                let peer = self.peers.entry(id.clone()).or_default();
                let remote_due = peer
                    .last_remote_check
                    .is_none_or(|at| now.saturating_duration_since(at) >= REMOTE_CHECK_EVERY);
                peer.next_allowed_at.is_none_or(|at| now >= at) && (local_changed || remote_due)
            })
            .map(|(id, end)| (id.clone(), *end))
            .collect();
        // Reads only, a few at once, taken as they answer: a peer that
        // cannot be reached delays no pass but its own.
        let checks: Vec<_> = due
            .into_iter()
            .map(|(id, end)| Box::pin(check_peer(id, end)))
            .collect();
        let mut answers = futures::stream::iter(checks).buffer_unordered(PEER_CHECKS);
        let mut wrote = false;
        // One pass at a time: each may write this backend.
        while let Some((id, end, theirs)) = answers.next().await {
            let peer = self.peers.entry(id.clone()).or_default();
            let pass_result = match theirs {
                Ok(theirs) => match manifest_of(local, Side::Source, false).await {
                    Ok(ours) => {
                        carry(
                            (local, end),
                            (&ours, &theirs),
                            peer.memo.clone(),
                            PassOptions::default(),
                        )
                        .await
                    }
                    Err(e) => Err(e),
                },
                Err(e) => Err(e),
            };
            match pass_result.map_err(SyncError::of) {
                Ok((report, memo)) => {
                    peer.memo = memo;
                    peer.failures = 0;
                    peer.next_allowed_at = None;
                    peer.last_remote_check = Some(now);
                    match report {
                        None => tracing::debug!(peer = %id, "peer config sync: up to date"),
                        Some(report) => {
                            wrote |= !report.applied.is_empty();
                            tracing::debug!(
                                peer = %id,
                                domains = ?report.applied,
                                warnings = report.warnings.len(),
                                "peer config sync applied"
                            );
                        }
                    }
                }
                Err(SyncError::NotFound) => {
                    // An older peer: try again much later, keep what we know.
                    peer.next_allowed_at = Some(now + UNSUPPORTED_PAUSE);
                    peer.last_remote_check = Some(now);
                    tracing::debug!(peer = %id, "peer predates config sync; pausing it");
                }
                Err(SyncError::Failed(reason)) => {
                    let wait = BACKOFF_SECS[peer.failures.min(BACKOFF_SECS.len() - 1)];
                    peer.failures += 1;
                    peer.next_allowed_at = Some(now + Duration::from_secs(wait));
                    tracing::debug!(peer = %id, %reason, wait, "peer config sync failed; backing off");
                }
            }
        }
        wrote
    }
}

async fn check_peer<'a>(
    id: String,
    end: &'a End<'a>,
) -> (
    String,
    &'a End<'a>,
    Result<ironclaw_product_contracts::config_sync_engine::SyncManifest, PassError<SyncError>>,
) {
    let manifest = manifest_of(end, Side::Target, false).await;
    (id, end, manifest)
}

async fn local_hashes(local: &HereEnd) -> Option<Hashes> {
    match manifest_of(local, Side::Source, false)
        .await
        .map_err(SyncError::of)
    {
        Ok(manifest) => Some(manifest.hashes),
        Err(error) => {
            tracing::debug!(%error, "peer config sync: local manifest unreadable");
            None
        }
    }
}

/// Periodic tick driven by [`crate::peer_background`].
pub(crate) async fn tick(links: &HttpPeerLinkService, state: &mut PeerSyncState) {
    let Some((surface, owner)) = links.local() else {
        return;
    };
    let local = HereEnd::new(Arc::clone(surface), owner.clone());
    let all = match links.links().await {
        Ok(all) => all,
        Err(error) => {
            tracing::debug!(%error, "peer config sync: links unreadable");
            return;
        }
    };
    let now_utc = Utc::now();
    let eligible: Vec<String> = all
        .into_iter()
        .filter(|l| !l.revoked && l.expires_at > now_utc && l.access == PeerLinkAccess::Full)
        .map(|l| l.environment_id)
        .collect();
    state.keep_only(&eligible.iter().map(String::as_str).collect());
    if eligible.is_empty() {
        return;
    }
    let Some(hashes) = local_hashes(&local).await else {
        return;
    };
    let local_changed = state.observe_local(hashes);
    let ends: Vec<PeerEnd<'_>> = eligible
        .into_iter()
        .map(|environment_id| PeerEnd {
            links,
            environment_id,
        })
        .collect();
    let peers: Vec<(String, &End<'_>)> = ends
        .iter()
        .map(|end| (end.environment_id.clone(), end as &End<'_>))
        .collect();
    if state
        .run_due(&local, &peers, local_changed, Instant::now())
        .await
    {
        // What the passes wrote here is not a local edit to carry again.
        if let Some(hashes) = local_hashes(&local).await {
            state.last_local_manifest = Some(hashes);
            state.pending_local_change = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// An in-memory backend: small domains hold one value with the time it
    /// changed; `skills` holds items. A later stamp wins; `sticky` domains
    /// are never written (a machine-local value kept on purpose).
    struct Fake {
        id: &'static str,
        small: Mutex<BTreeMap<ConfigSyncDomain, (String, i64)>>,
        items: Mutex<BTreeMap<String, (String, i64)>>,
        sticky: BTreeSet<ConfigSyncDomain>,
        exports: Mutex<usize>,
        applies: Mutex<usize>,
        manifests: Mutex<usize>,
        missing: std::sync::atomic::AtomicBool,
        /// The main computer it knows (`None`: predates main computers).
        primary: Mutex<Option<Value>>,
        /// The roles of the computers it knows (`None`: predates them).
        roles: Mutex<Option<Value>>,
        /// When it first exported, on the clock all fakes share.
        first_export: Mutex<Option<usize>>,
    }

    /// One clock for every fake: which exported first.
    static CLOCK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    impl Fake {
        fn new(id: &'static str) -> Self {
            Self {
                id,
                small: Mutex::default(),
                items: Mutex::default(),
                sticky: BTreeSet::new(),
                exports: Mutex::new(0),
                applies: Mutex::new(0),
                manifests: Mutex::new(0),
                missing: std::sync::atomic::AtomicBool::new(false),
                primary: Mutex::new(None),
                roles: Mutex::new(None),
                first_export: Mutex::new(None),
            }
        }
        fn main_computer(self, id: Option<&str>, set_at: i64) -> Self {
            *self.primary.lock().unwrap() = Some(json!({"environment_id": id, "set_at": set_at}));
            self
        }
        fn main_id(&self) -> Option<String> {
            self.primary
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|p| p["environment_id"].as_str().map(str::to_string))
        }
        fn set(self, domain: ConfigSyncDomain, value: &str, stamp: i64) -> Self {
            self.small
                .lock()
                .unwrap()
                .insert(domain, (value.into(), stamp));
            self
        }
        fn item(self, key: &str, value: &str, stamp: i64) -> Self {
            self.items
                .lock()
                .unwrap()
                .insert(key.into(), (value.into(), stamp));
            self
        }
        fn transfers(&self) -> usize {
            *self.exports.lock().unwrap() + *self.applies.lock().unwrap()
        }
        fn skills_hash(&self) -> String {
            let items = self.items.lock().unwrap();
            items
                .iter()
                .map(|(k, (v, _))| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(",")
        }
        fn hashes(&self) -> Hashes {
            let mut hashes: Hashes = self
                .small
                .lock()
                .unwrap()
                .iter()
                .map(|(d, (v, _))| (*d, v.clone()))
                .collect();
            hashes.insert(ConfigSyncDomain::Skills, self.skills_hash());
            hashes
        }
    }

    fn domains_of(request: &Value) -> Vec<ConfigSyncDomain> {
        serde_json::from_value(request["domains"].clone()).unwrap()
    }

    /// A pass with no options, its error as the ends'.
    async fn sync_pair(
        here: &End<'_>,
        other: &End<'_>,
        memo: SyncMemo,
    ) -> Result<(Vec<ConfigSyncDomain>, SyncMemo), SyncError> {
        let (report, memo) = ironclaw_product_contracts::config_sync_engine::sync_pair(
            here,
            other,
            memo,
            PassOptions::default(),
        )
        .await
        .map_err(SyncError::of)?;
        Ok((report.map(|r| r.applied).unwrap_or_default(), memo))
    }

    #[async_trait]
    impl SyncEnd for Fake {
        type Error = SyncError;

        async fn manifest(&self, _fresh: bool) -> Result<Value, SyncError> {
            *self.manifests.lock().unwrap() += 1;
            if self.missing.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(SyncError::NotFound);
            }
            let domains: BTreeMap<String, Value> = self
                .hashes()
                .into_iter()
                .map(|(d, h)| (d.as_str().to_string(), json!({"hash": h, "item_count": 1})))
                .collect();
            let mut manifest = json!({"schema_version": 1, "environment_id": self.id, "os": "test", "domains": domains});
            if let Some(primary) = self.primary.lock().unwrap().clone() {
                manifest["primary"] = primary;
            }
            if let Some(roles) = self.roles.lock().unwrap().clone() {
                manifest["roles"] = roles;
            }
            Ok(manifest)
        }

        async fn export(&self, request: &Value) -> Result<Value, SyncError> {
            *self.exports.lock().unwrap() += 1;
            self.first_export
                .lock()
                .unwrap()
                .get_or_insert_with(|| CLOCK.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
            let mut out = serde_json::Map::new();
            for domain in domains_of(request) {
                if domain == ConfigSyncDomain::Skills {
                    let index_only = request["index_only"].as_bool().unwrap_or(false);
                    let items: Vec<Value> = self
                        .items
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|(key, (value, stamp))| {
                            let held = request["have"].get(key).and_then(Value::as_str);
                            if index_only || held == Some(value.as_str()) {
                                json!({"key": key, "hash": value})
                            } else {
                                json!({"key": key, "hash": value, "stamp": stamp,
                                       "files": [{"data_b64": value}]})
                            }
                        })
                        .collect();
                    out.insert(
                        domain.as_str().into(),
                        json!({"kind": "skills", "hash": self.skills_hash(), "items": items}),
                    );
                } else if let Some((value, stamp)) = self.small.lock().unwrap().get(&domain) {
                    out.insert(
                        domain.as_str().into(),
                        json!({"kind": domain.as_str(), "hash": value, "value": value, "stamp": stamp}),
                    );
                }
            }
            Ok(json!({"outcome": "exported", "schema_version": 1, "domains": out}))
        }

        async fn apply(&self, request: &Value) -> Result<Value, SyncError> {
            *self.applies.lock().unwrap() += 1;
            assert!(request["snapshot"].get("outcome").is_none());
            if let Some(offered) = request.get("primary") {
                let mut held = self.primary.lock().unwrap();
                let held = held
                    .as_mut()
                    .expect("only a backend that knows main computers is sent one");
                if offered["set_at"].as_i64() > held["set_at"].as_i64() {
                    *held = offered.clone();
                }
            }
            if let Some(offered) = request.get("roles") {
                let mut held = self.roles.lock().unwrap();
                let held = held
                    .as_mut()
                    .expect("only a backend that knows roles is sent any");
                *held = offered.clone();
            }
            let mut report = serde_json::Map::new();
            for domain in domains_of(request) {
                let payload = &request["snapshot"]["domains"][domain.as_str()];
                let mut applied = 0u64;
                if domain == ConfigSyncDomain::Skills {
                    let mut own = self.items.lock().unwrap();
                    for item in payload["items"].as_array().cloned().unwrap_or_default() {
                        let Some(files) = item["files"].as_array() else {
                            continue;
                        };
                        let key = item["key"].as_str().unwrap().to_string();
                        let stamp = item["stamp"].as_i64().unwrap();
                        if own.get(&key).is_none_or(|(_, s)| stamp > *s) {
                            let value = files[0]["data_b64"].as_str().unwrap().to_string();
                            own.insert(key, (value, stamp));
                            applied += 1;
                        }
                    }
                } else if !self.sticky.contains(&domain) {
                    let stamp = payload["stamp"].as_i64().unwrap();
                    let mut own = self.small.lock().unwrap();
                    if own.get(&domain).is_none_or(|(_, s)| stamp > *s) {
                        let value = payload["value"].as_str().unwrap().to_string();
                        own.insert(domain, (value, stamp));
                        applied = 1;
                    }
                }
                let status = if applied > 0 {
                    "applied"
                } else {
                    "skipped_unchanged"
                };
                report.insert(
                    domain.as_str().into(),
                    json!({"status": status, "applied_count": applied, "skipped_count": 0}),
                );
            }
            Ok(json!({"outcome": "completed", "schema_version": 1,
                      "target_environment_id": self.id, "domains": report}))
        }
    }

    use ConfigSyncDomain::{Config, Prompts};

    #[tokio::test]
    async fn two_way_changes_converge_and_a_second_pass_moves_nothing() {
        // A changed config (newer there), B changed prompts; each has a
        // skill the other lacks.
        let a = Fake::new("env_a")
            .set(Config, "config-a", 20)
            .set(Prompts, "prompts-old", 1)
            .item("alpha", "skill-a", 5);
        let b = Fake::new("env_b")
            .set(Config, "config-old", 1)
            .set(Prompts, "prompts-b", 30)
            .item("beta", "skill-b", 7);

        let (outcome, memo) = sync_pair(&a, &b, SyncMemo::new()).await.unwrap();
        assert_eq!(outcome, vec![Config, Prompts, ConfigSyncDomain::Skills]);
        assert_eq!(a.hashes(), b.hashes());
        assert_eq!(a.hashes()[&Config], "config-a");
        assert_eq!(a.hashes()[&Prompts], "prompts-b");
        assert_eq!(a.skills_hash(), "alpha=skill-a,beta=skill-b");
        assert!(memo.is_empty(), "{memo:?}");

        let before = (a.transfers(), b.transfers());
        let (outcome, _) = sync_pair(&a, &b, memo).await.unwrap();
        assert!(outcome.is_empty(), "{outcome:?}");
        assert_eq!(
            (a.transfers(), b.transfers()),
            before,
            "a no-op pass exports nothing"
        );
    }

    #[tokio::test]
    async fn a_main_computer_chosen_anywhere_reaches_every_computer_and_mirrors_sync_only_with_it()
    {
        let mac =
            Fake::new("env_mac")
                .main_computer(Some("env_mac"), 10)
                .set(Config, "config-mac", 1);
        let linux = Fake::new("env_linux")
            .main_computer(None, 0)
            .set(Config, "config-linux", 5);
        let third = Fake::new("env_third")
            .main_computer(None, 0)
            .set(Config, "config-third", 9);
        let old = Fake::new("env_old").set(Config, "config-old", 1);

        // Carried from the Linux box: the Mac's choice reaches it, and the
        // Mac (the main computer) sends first.
        let (report, _) = ironclaw_product_contracts::config_sync_engine::sync_pair(
            &linux as &End<'_>,
            &mac as &End<'_>,
            SyncMemo::new(),
            PassOptions::default(),
        )
        .await
        .map_err(SyncError::of)
        .unwrap();
        assert_eq!(linux.main_id().as_deref(), Some("env_mac"));
        assert!(report.unwrap().through_main.is_none());
        assert!(
            mac.first_export.lock().unwrap().unwrap() < linux.first_export.lock().unwrap().unwrap(),
            "the main computer sends first"
        );

        // Two mirrors: the choice passes on, and nothing else moves.
        let before = third.transfers();
        let (report, _) = ironclaw_product_contracts::config_sync_engine::sync_pair(
            &linux as &End<'_>,
            &third as &End<'_>,
            SyncMemo::new(),
            PassOptions::default(),
        )
        .await
        .map_err(SyncError::of)
        .unwrap();
        assert_eq!(third.main_id().as_deref(), Some("env_mac"));
        assert_eq!(report.unwrap().through_main.as_deref(), Some("env_mac"));
        assert_eq!(
            third.transfers(),
            before + 1,
            "only the main computer was handed over"
        );
        assert_eq!(third.hashes()[&Config], "config-third");

        // A backend that predates main computers is sent no choice, and
        // still syncs with the main computer.
        let (applied, _) = sync_pair(&mac, &old, SyncMemo::new()).await.unwrap();
        assert_eq!(applied, vec![Config]);
        assert!(old.primary.lock().unwrap().is_none());

        // Choosing none later, on any computer, puts every pair back.
        let third = third.main_computer(None, 20);
        let (applied, _) = sync_pair(&third, &linux, SyncMemo::new()).await.unwrap();
        assert_eq!(linux.main_id(), None);
        assert_eq!(applied, vec![Config]);
    }

    /// Which computer Nova runs on reaches one that was off when it was
    /// chosen, whichever side carries the pass, and an older one is spared it.
    #[tokio::test]
    async fn the_roles_of_the_computers_go_to_whoever_holds_older_ones() {
        let id = |n: u8| format!("00000000-0000-0000-0000-0000000000{n:02x}");
        let roles = |coo: u8, term: u64| json!({"coo": id(coo), "term": term, "set_at": 5});
        let knows = |name: &'static str, roles: Value| {
            let fake = Fake::new(name).set(Config, "same", 1);
            *fake.roles.lock().unwrap() = Some(roles);
            fake
        };
        let held = |fake: &Fake| fake.roles.lock().unwrap().clone().unwrap();
        let mac = knows("env_mac", roles(1, 1));
        let linux = knows("env_linux", roles(2, 2));
        let new = knows("env_new", json!({"term": 0, "set_at": 0}));
        sync_pair(&mac, &linux, SyncMemo::new()).await.unwrap();
        assert_eq!(
            held(&mac),
            roles(2, 2),
            "the later term, though carried from here"
        );
        sync_pair(&linux, &new, SyncMemo::new()).await.unwrap();
        assert_eq!(held(&new), roles(2, 2));
        let before = (mac.transfers(), linux.transfers());
        sync_pair(&mac, &linux, SyncMemo::new()).await.unwrap();
        assert_eq!((mac.transfers(), linux.transfers()), before);

        let old = Fake::new("env_old").set(Config, "same", 1);
        sync_pair(&linux, &old, SyncMemo::new()).await.unwrap();
        assert_eq!(old.transfers(), 0);
    }

    #[tokio::test]
    async fn a_difference_kept_on_purpose_is_not_carried_again() {
        // B keeps its own (unready) `[llm.default]`: config never converges.
        let a = Fake::new("env_a").set(Config, "llm-ready", 9);
        let mut b = Fake::new("env_b").set(Config, "llm-unready", 1);
        b.sticky.insert(Config);

        let (outcome, memo) = sync_pair(&a, &b, SyncMemo::new()).await.unwrap();
        assert!(outcome.is_empty(), "{outcome:?}");
        assert_eq!(
            memo.get(&Config),
            Some(&("llm-ready".to_string(), "llm-unready".to_string()))
        );
        let before = (a.transfers(), b.transfers());
        let (_, memo) = sync_pair(&a, &b, memo).await.unwrap();
        assert_eq!((a.transfers(), b.transfers()), before);

        // A real edit on either side is a new pair: carried again.
        a.small
            .lock()
            .unwrap()
            .insert(Config, ("llm-ready-2".into(), 10));
        sync_pair(&a, &b, memo).await.unwrap();
        assert!(a.transfers() > before.0);
    }

    #[tokio::test]
    async fn an_older_peer_is_paused_without_touching_the_others() {
        let local = Fake::new("env_local").set(Config, "here", 5);
        let old = Fake::new("env_old");
        old.missing
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let current = Fake::new("env_new").set(Config, "there", 1);
        let mut state = PeerSyncState::default();
        state.peers.entry("env_old".into()).or_default().memo =
            SyncMemo::from([(Prompts, ("x".to_string(), "y".to_string()))]);
        let now = Instant::now();
        let peers: Vec<(String, &End<'_>)> = vec![
            ("env_old".into(), &old as &End<'_>),
            ("env_new".into(), &current as &End<'_>),
        ];

        let wrote = state.run_due(&local, &peers, false, now).await;
        assert!(wrote, "the current peer still synced");
        assert_eq!(current.hashes()[&Config], "here");
        let paused = &state.peers["env_old"];
        assert_eq!(paused.next_allowed_at, Some(now + UNSUPPORTED_PAUSE));
        assert_eq!(paused.memo.len(), 1, "state kept");
        let fine = &state.peers["env_new"];
        assert_eq!(fine.next_allowed_at, None);
        assert_eq!(fine.failures, 0);

        // Even a local change does not reach the paused peer before 6h.
        old.missing
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let later = now + Duration::from_secs(60 * 60);
        state.run_due(&local, &peers, true, later).await;
        assert_eq!(*old.manifests.lock().unwrap(), 1, "not asked again");
        assert_eq!(old.transfers(), 0);
        // After the pause it is tried again.
        state
            .run_due(&local, &peers, false, now + UNSUPPORTED_PAUSE)
            .await;
        assert_eq!(*old.manifests.lock().unwrap(), 2);
    }

    #[tokio::test]
    async fn a_peer_that_does_not_answer_holds_up_no_other() {
        /// Answers its manifest only once `after` has been written to.
        struct Late<'a> {
            after: &'a Fake,
            answered: tokio::sync::Notify,
        }
        #[async_trait]
        impl SyncEnd for Late<'_> {
            type Error = SyncError;

            async fn manifest(&self, _: bool) -> Result<Value, SyncError> {
                while *self.after.applies.lock().unwrap() == 0 {
                    tokio::task::yield_now().await;
                }
                self.answered.notify_one();
                Err(SyncError::Failed("unreachable".into()))
            }
            async fn export(&self, _: &Value) -> Result<Value, SyncError> {
                unreachable!()
            }
            async fn apply(&self, _: &Value) -> Result<Value, SyncError> {
                unreachable!()
            }
        }
        let local = Fake::new("env_local").set(Config, "here", 5);
        let current = Fake::new("env_new").set(Config, "there", 1);
        let late = Late {
            after: &current,
            answered: tokio::sync::Notify::new(),
        };
        let mut state = PeerSyncState::default();
        // The late peer is first in line: taken in turn, the pass to the
        // other would wait for it for ever.
        let peers: Vec<(String, &End<'_>)> = vec![
            ("env_late".into(), &late as &End<'_>),
            ("env_new".into(), &current as &End<'_>),
        ];
        let now = Instant::now();
        let wrote = tokio::time::timeout(
            Duration::from_secs(10),
            state.run_due(&local, &peers, false, now),
        )
        .await
        .expect("the reachable peer was not held up");
        assert!(wrote);
        assert_eq!(current.hashes()[&Config], "here");
        late.answered.notified().await;
        assert_eq!(state.peers["env_late"].failures, 1);
        assert_eq!(state.peers["env_new"].failures, 0);
    }

    #[tokio::test]
    async fn an_unreachable_peer_backs_off_and_a_local_edit_waits_one_tick() {
        struct Down;
        #[async_trait]
        impl SyncEnd for Down {
            type Error = SyncError;

            async fn manifest(&self, _: bool) -> Result<Value, SyncError> {
                Err(SyncError::Failed("unreachable".into()))
            }
            async fn export(&self, _: &Value) -> Result<Value, SyncError> {
                unreachable!()
            }
            async fn apply(&self, _: &Value) -> Result<Value, SyncError> {
                unreachable!()
            }
        }
        let local = Fake::new("env_local");
        let mut state = PeerSyncState::default();
        let peers: Vec<(String, &End<'_>)> = vec![("down".into(), &Down as &End<'_>)];
        let mut now = Instant::now();
        let mut waits = Vec::new();
        for _ in 0..6 {
            state.run_due(&local, &peers, true, now).await;
            let at = state.peers["down"].next_allowed_at.unwrap();
            waits.push(at.duration_since(now).as_secs());
            now = at;
        }
        assert_eq!(waits, vec![30, 60, 120, 300, 600, 600]);

        // Debounce: a change is carried once it held still for a tick.
        let one = Hashes::from([(Config, "1".to_string())]);
        let two = Hashes::from([(Config, "2".to_string())]);
        let three = Hashes::from([(Config, "3".to_string())]);
        assert!(!state.observe_local(one.clone()));
        assert!(!state.observe_local(one));
        assert!(!state.observe_local(two));
        assert!(!state.observe_local(three.clone()), "still moving");
        assert!(state.observe_local(three.clone()));
        assert!(!state.observe_local(three));
    }
}
