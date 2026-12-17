//! Backend-to-backend automatic config sync over `Full` peer links.
//!
//! The same pass the desktop app carries (`ironclaw_rune` client
//! `config_sync::sync_once`), run here between this backend (in process,
//! through `ProductSurface`) and each environment it holds a `Full` link
//! to (over `/api/peer/v1/config-sync/*`). Both manifests are read at once;
//! only domains whose hashes differ move, in two legs (here to there, then
//! back with `merge_back`). Each backend stamps when every item last
//! changed and settles a difference by the later change, so a pass is
//! idempotent and two backends syncing each other at once do not fight.
//!
//! Snapshots pass through as JSON this module does not interpret, and
//! replies are read leniently, so a newer peer still syncs the domains both
//! know. Plugins never travel: [`ConfigSyncDomain`] has no plugin domain
//! and `keys` refuses plugin and channel secrets.
//!
//! [`tick`] decides when: on first sight of a link, when this machine's
//! manifest changed and held still for one tick, and every
//! [`REMOTE_CHECK_EVERY`] (edits made on the other computer). A peer that
//! cannot be reached backs off; one that predates the routes (404) is left
//! alone for [`UNSUPPORTED_PAUSE`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Bound;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::Utc;
use ironclaw_host_api::ids::ActivityId;
use ironclaw_product_contracts::config_sync::{
    CONFIG_SYNC_APPLY_COMMAND, CONFIG_SYNC_EXPORT_VIEW_ID, CONFIG_SYNC_MANIFEST_VIEW_ID,
    ConfigSyncDomain,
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
use serde::Deserialize;
use serde_json::{Value, json};

use crate::peer_client::{HttpPeerLinkService, PeerSendError};

/// Every peer is checked this often for edits made over there.
const REMOTE_CHECK_EVERY: Duration = Duration::from_secs(5 * 60);
/// A peer whose routes answer 404 (an older build) is left alone this long.
const UNSUPPORTED_PAUSE: Duration = Duration::from_secs(6 * 60 * 60);
/// Back-off after consecutive failed passes to one peer, in seconds.
const BACKOFF_SECS: [u64; 5] = [30, 60, 120, 300, 600];
/// Item keys and hashes named in one page request, in bytes: well under the
/// export route's 1 MiB body limit however long the keys are.
const HAVE_WINDOW_BYTES: usize = 384 * 1024;

/// Domains that differ and stay that way by design (a side keeps items of
/// its own, such as an unready `[llm.default]`): the pair of hashes a pass
/// ended on without writing anything. The same pair is not carried again.
pub(crate) type SyncMemo = BTreeMap<ConfigSyncDomain, (String, String)>;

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

/// One backend taking part in a pass.
#[async_trait]
pub(crate) trait SyncEnd: Send + Sync {
    async fn manifest(&self, fresh: bool) -> Result<Value, SyncError>;
    async fn export(&self, request: &Value) -> Result<Value, SyncError>;
    async fn apply(&self, request: &Value) -> Result<Value, SyncError>;
}

/// This backend, through its own `ProductSurface`. Also what the peer
/// routes forward to on the receiving side.
pub(crate) struct LocalEnd {
    surface: Arc<dyn ProductSurface>,
    caller: ProductSurfaceCaller,
}

impl LocalEnd {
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
impl SyncEnd for LocalEnd {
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
        PeerSendError::Other(error) => SyncError::Failed(error.to_string()),
    }
}

#[async_trait]
impl SyncEnd for PeerEnd<'_> {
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
// One pass (ported from the desktop client's `sync_once`).
// ---------------------------------------------------------------------------

/// How one pass ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SyncOutcome {
    UpToDate,
    /// Domains in which something was written, on either side, and the
    /// warnings the applies reported.
    Applied {
        domains: Vec<ConfigSyncDomain>,
        warnings: usize,
    },
}

#[derive(Debug)]
struct Manifest {
    environment_id: String,
    hashes: Hashes,
}

#[derive(Debug, Deserialize)]
struct Digest {
    hash: String,
}

#[derive(Debug, Deserialize)]
struct RawManifest {
    environment_id: String,
    #[serde(default)]
    domains: BTreeMap<String, Digest>,
}

fn parse_manifest(value: Value) -> Result<Manifest, SyncError> {
    let raw: RawManifest = serde_json::from_value(value)
        .map_err(|e| SyncError::Failed(format!("unreadable config-sync manifest: {e}")))?;
    Ok(Manifest {
        environment_id: raw.environment_id,
        // Domains this build does not know are dropped, not an error.
        hashes: raw
            .domains
            .into_iter()
            .filter_map(|(name, digest)| Some((ConfigSyncDomain::from_wire(&name)?, digest.hash)))
            .collect(),
    })
}

#[derive(Debug, Default, Deserialize)]
struct RawOutcome {
    #[serde(default)]
    status: String,
    #[serde(default)]
    applied_count: u64,
    #[serde(default)]
    warnings: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawReport {
    #[serde(default)]
    domains: BTreeMap<String, RawOutcome>,
}

/// The domains both backends list that need carrying: those whose content
/// differs (minus those `memo` says are settled as they are), and a domain
/// that keeps a per-peer base not yet gone over for this pair of hashes.
fn differing(ours: &Manifest, theirs: &Manifest, memo: &SyncMemo) -> Vec<ConfigSyncDomain> {
    ours.hashes
        .iter()
        .filter_map(|(domain, a)| {
            let b = theirs.hashes.get(domain)?;
            let seen = memo.get(domain).is_some_and(|(x, y)| x == a && y == b);
            ((a != b && !seen) || (domain.keeps_peer_base() && !seen)).then_some(*domain)
        })
        .collect()
}

/// A reply that is either the result or `{"outcome":"rejected",…}`.
fn accepted(what: &str, reply: Value) -> Result<Value, SyncError> {
    if reply.get("outcome").and_then(Value::as_str) == Some("rejected") {
        let field = reply.get("field").and_then(Value::as_str).unwrap_or("");
        let reason = reply.get("reason").and_then(Value::as_str).unwrap_or("");
        return Err(SyncError::Failed(format!(
            "config {what} refused ({field}): {reason}"
        )));
    }
    Ok(reply)
}

async fn export_from(end: &dyn SyncEnd, request: &Value) -> Result<Value, SyncError> {
    accepted("export", end.export(request).await?)
}

async fn apply_to(
    end: &dyn SyncEnd,
    snapshot: &Value,
    domains: &[ConfigSyncDomain],
    merge_back: bool,
) -> Result<RawReport, SyncError> {
    // The export's own tag is not part of a snapshot.
    let mut snapshot = snapshot.clone();
    if let Some(fields) = snapshot.as_object_mut() {
        fields.remove("outcome");
    }
    let mut body = json!({ "snapshot": snapshot, "domains": domains });
    if merge_back {
        body["merge_back"] = Value::Bool(true);
    }
    let reply = accepted("apply", end.apply(&body).await?)?;
    serde_json::from_value(reply)
        .map_err(|e| SyncError::Failed(format!("unreadable config apply reply: {e}")))
}

/// What the applies of one pass did, per domain.
#[derive(Default)]
struct Tally {
    wrote: BTreeSet<ConfigSyncDomain>,
    /// Domains an apply could not finish: never settled, carried again.
    unfinished: BTreeSet<ConfigSyncDomain>,
    warnings: usize,
}

impl Tally {
    fn add(&mut self, raw: RawReport) {
        for (name, outcome) in raw.domains {
            let Some(domain) = ConfigSyncDomain::from_wire(&name) else {
                continue;
            };
            if outcome.applied_count > 0 || outcome.status == "applied" {
                self.wrote.insert(domain);
            }
            if outcome.status == "skipped_with_reason" || !outcome.warnings.is_empty() {
                self.unfinished.insert(domain);
            }
            self.warnings += outcome.warnings.len();
        }
    }
}

fn page(snapshot: &Value, domain: ConfigSyncDomain) -> Option<&Value> {
    snapshot.get("domains")?.get(domain.as_str())
}

/// The item keys and hashes in one page of an itemized domain.
fn listed(snapshot: &Value, domain: ConfigSyncDomain) -> Vec<(String, String)> {
    page(snapshot, domain)
        .and_then(|p| p.get("items"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    Some((
                        item.get("key")?.as_str()?.to_string(),
                        item.get("hash")?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The page's cursor: `None` at the end; a cursor that is not text, or
/// that does not move forward, fails the pass instead of looping.
fn next_after(
    snapshot: &Value,
    domain: ConfigSyncDomain,
    after: &Option<String>,
) -> Result<Option<String>, SyncError> {
    let next = match page(snapshot, domain).and_then(|p| p.get("next")) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(next)) => next.clone(),
        Some(_) => return Err(SyncError::Failed("a page cursor was not text".into())),
    };
    if after.as_ref().is_some_and(|after| next <= *after) {
        return Err(SyncError::Failed("a page cursor did not advance".into()));
    }
    Ok(Some(next))
}

/// The part of `have` after `after` that fits one request, and the key it
/// is complete up to when it had to be cut.
fn have_window(
    have: &BTreeMap<String, String>,
    after: Option<&String>,
) -> (BTreeMap<String, String>, Option<String>) {
    let from = after.map_or(Bound::Unbounded, Bound::Excluded);
    let mut window = BTreeMap::new();
    let mut bytes = 0usize;
    for (key, hash) in have.range::<String, _>((from, Bound::Unbounded)) {
        bytes += serde_json::to_string(key).map_or(6 * key.len(), |s| s.len())
            + serde_json::to_string(hash).map_or(6 * hash.len(), |s| s.len())
            + 2;
        if bytes > HAVE_WINDOW_BYTES && !window.is_empty() {
            let until = window.keys().next_back().cloned();
            return (window, until);
        }
        window.insert(key.clone(), hash.clone());
    }
    (window, None)
}

/// One end of a pass: the backend and its installation id.
#[derive(Clone, Copy)]
struct End<'a> {
    end: &'a dyn SyncEnd,
    id: &'a str,
}

/// What an itemized leg carries.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Leg {
    /// Content for what the receiver lacks.
    Content,
    /// Keys and hashes only, so each side records what both hold.
    Confirm,
}

/// The receiver's whole index of one itemized domain, in pages.
async fn index_of(
    to: &dyn SyncEnd,
    domain: ConfigSyncDomain,
) -> Result<BTreeMap<String, String>, SyncError> {
    let mut have = BTreeMap::new();
    let mut after: Option<String> = None;
    loop {
        let mut request = json!({ "domains": [domain], "index_only": true });
        if let Some(after) = &after {
            request["after"] = Value::String(after.clone());
        }
        let index = export_from(to, &request).await?;
        have.extend(listed(&index, domain));
        match next_after(&index, domain, &after)? {
            Some(next) => after = Some(next),
            None => return Ok(have),
        }
    }
}

/// One itemized domain from `from` to `to`, page by page. Returns what the
/// sender's pages listed (the sender's index, for the next leg).
async fn carry_items(
    (from, to): (End<'_>, End<'_>),
    domain: ConfigSyncDomain,
    (merge_back, leg): (bool, Leg),
    have: Option<BTreeMap<String, String>>,
    tally: &mut Tally,
) -> Result<BTreeMap<String, String>, SyncError> {
    let have = match have {
        Some(have) => have,
        None => index_of(to.end, domain).await?,
    };
    let mut sender = BTreeMap::new();
    let mut after: Option<String> = None;
    loop {
        let (window, until) = have_window(&have, after.as_ref());
        let mut request = json!({ "domains": [domain], "have": window, "peer": to.id });
        if leg == Leg::Confirm {
            request["index_only"] = Value::Bool(true);
        }
        if let Some(after) = &after {
            request["after"] = Value::String(after.clone());
        }
        if let Some(until) = &until {
            request["until"] = Value::String(until.clone());
        }
        let snapshot = export_from(from.end, &request).await?;
        let next = next_after(&snapshot, domain, &after)?;
        sender.extend(listed(&snapshot, domain));
        tally.add(apply_to(to.end, &snapshot, &[domain], merge_back).await?);
        match next {
            Some(next) => after = Some(next),
            None => return Ok(sender),
        }
    }
}

/// One itemized domain both ways, and (for a domain that keeps a base,
/// when something moved) the confirming round.
async fn carry_domain(
    (here, other): (End<'_>, End<'_>),
    domain: ConfigSyncDomain,
    tally: &mut Tally,
) -> Result<(), SyncError> {
    let ours = carry_items((here, other), domain, (false, Leg::Content), None, tally).await?;
    let theirs = carry_items(
        (other, here),
        domain,
        (true, Leg::Content),
        Some(ours),
        tally,
    )
    .await?;
    if domain.keeps_peer_base() && tally.wrote.contains(&domain) {
        let ours = carry_items(
            (here, other),
            domain,
            (false, Leg::Confirm),
            Some(theirs),
            tally,
        )
        .await?;
        carry_items(
            (other, here),
            domain,
            (true, Leg::Confirm),
            Some(ours),
            tally,
        )
        .await?;
    }
    Ok(())
}

/// One pass between `here` (this backend) and `other`, both ways. Returns
/// the memo to pass next time.
pub(crate) async fn sync_pair(
    here: &dyn SyncEnd,
    other: &dyn SyncEnd,
    mut memo: SyncMemo,
    fresh: bool,
) -> Result<(SyncOutcome, SyncMemo), SyncError> {
    let (ours, theirs) = tokio::join!(here.manifest(fresh), other.manifest(fresh));
    let (ours, theirs) = (parse_manifest(ours?)?, parse_manifest(theirs?)?);
    // The same installation on both ends: nothing to carry.
    if ours.environment_id == theirs.environment_id {
        return Ok((SyncOutcome::UpToDate, memo));
    }
    let domains = differing(&ours, &theirs, &memo);
    if domains.is_empty() {
        return Ok((SyncOutcome::UpToDate, memo));
    }
    let (paged, plain): (Vec<_>, Vec<_>) = domains.iter().copied().partition(|d| d.itemized());
    let mut tally = Tally::default();
    if !plain.is_empty() {
        let request = json!({ "domains": plain });
        let snapshot = export_from(here, &request).await?;
        tally.add(apply_to(other, &snapshot, &plain, false).await?);
        // The second leg, after the first was applied: what the other side
        // changed later comes back.
        let back = export_from(other, &request).await?;
        tally.add(apply_to(here, &back, &plain, true).await?);
    }
    let (here_end, other_end) = (
        End {
            end: here,
            id: &ours.environment_id,
        },
        End {
            end: other,
            id: &theirs.environment_id,
        },
    );
    for domain in paged {
        carry_domain((here_end, other_end), domain, &mut tally).await?;
    }
    for domain in &domains {
        // Settled only when a pass ran clean and still wrote nothing: the
        // difference is then one a side keeps on purpose.
        if tally.wrote.contains(domain) || tally.unfinished.contains(domain) {
            memo.remove(domain);
        } else if let (Some(a), Some(b)) = (ours.hashes.get(domain), theirs.hashes.get(domain)) {
            memo.insert(*domain, (a.clone(), b.clone()));
        }
    }
    if tally.wrote.is_empty() && tally.unfinished.is_empty() && tally.warnings == 0 {
        return Ok((SyncOutcome::UpToDate, memo));
    }
    Ok((
        SyncOutcome::Applied {
            domains: tally.wrote.into_iter().collect(),
            warnings: tally.warnings,
        },
        memo,
    ))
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
    async fn run_due(
        &mut self,
        local: &dyn SyncEnd,
        peers: &[(String, &dyn SyncEnd)],
        local_changed: bool,
        now: Instant,
    ) -> bool {
        let mut wrote = false;
        for (id, end) in peers {
            let peer = self.peers.entry(id.clone()).or_default();
            if peer.next_allowed_at.is_some_and(|at| now < at) {
                continue;
            }
            let remote_due = peer
                .last_remote_check
                .is_none_or(|at| now.saturating_duration_since(at) >= REMOTE_CHECK_EVERY);
            if !local_changed && !remote_due {
                continue;
            }
            match sync_pair(local, *end, peer.memo.clone(), false).await {
                Ok((outcome, memo)) => {
                    peer.memo = memo;
                    peer.failures = 0;
                    peer.next_allowed_at = None;
                    peer.last_remote_check = Some(now);
                    match outcome {
                        SyncOutcome::UpToDate => {
                            tracing::debug!(peer = %id, "peer config sync: up to date");
                        }
                        SyncOutcome::Applied { domains, warnings } => {
                            wrote |= !domains.is_empty();
                            tracing::debug!(peer = %id, ?domains, warnings, "peer config sync applied");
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

async fn local_hashes(local: &LocalEnd) -> Option<Hashes> {
    match SyncEnd::manifest(local, false)
        .await
        .and_then(parse_manifest)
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
    let local = LocalEnd::new(Arc::clone(surface), owner.clone());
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
    let peers: Vec<(String, &dyn SyncEnd)> = ends
        .iter()
        .map(|end| (end.environment_id.clone(), end as &dyn SyncEnd))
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
    }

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
            }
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

    #[async_trait]
    impl SyncEnd for Fake {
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
            Ok(
                json!({"schema_version": 1, "environment_id": self.id, "os": "test", "domains": domains}),
            )
        }

        async fn export(&self, request: &Value) -> Result<Value, SyncError> {
            *self.exports.lock().unwrap() += 1;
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

        let (outcome, memo) = sync_pair(&a, &b, SyncMemo::new(), false).await.unwrap();
        assert_eq!(
            outcome,
            SyncOutcome::Applied {
                domains: vec![Config, Prompts, ConfigSyncDomain::Skills],
                warnings: 0
            }
        );
        assert_eq!(a.hashes(), b.hashes());
        assert_eq!(a.hashes()[&Config], "config-a");
        assert_eq!(a.hashes()[&Prompts], "prompts-b");
        assert_eq!(a.skills_hash(), "alpha=skill-a,beta=skill-b");
        assert!(memo.is_empty(), "{memo:?}");

        let before = (a.transfers(), b.transfers());
        let (outcome, _) = sync_pair(&a, &b, memo, false).await.unwrap();
        assert_eq!(outcome, SyncOutcome::UpToDate);
        assert_eq!(
            (a.transfers(), b.transfers()),
            before,
            "a no-op pass exports nothing"
        );
    }

    #[tokio::test]
    async fn a_difference_kept_on_purpose_is_not_carried_again() {
        // B keeps its own (unready) `[llm.default]`: config never converges.
        let a = Fake::new("env_a").set(Config, "llm-ready", 9);
        let mut b = Fake::new("env_b").set(Config, "llm-unready", 1);
        b.sticky.insert(Config);

        let (outcome, memo) = sync_pair(&a, &b, SyncMemo::new(), false).await.unwrap();
        assert_eq!(outcome, SyncOutcome::UpToDate);
        assert_eq!(
            memo.get(&Config),
            Some(&("llm-ready".to_string(), "llm-unready".to_string()))
        );
        let before = (a.transfers(), b.transfers());
        let (_, memo) = sync_pair(&a, &b, memo, false).await.unwrap();
        assert_eq!((a.transfers(), b.transfers()), before);

        // A real edit on either side is a new pair: carried again.
        a.small
            .lock()
            .unwrap()
            .insert(Config, ("llm-ready-2".into(), 10));
        sync_pair(&a, &b, memo, false).await.unwrap();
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
        let peers: Vec<(String, &dyn SyncEnd)> = vec![
            ("env_old".into(), &old as &dyn SyncEnd),
            ("env_new".into(), &current as &dyn SyncEnd),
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
    async fn an_unreachable_peer_backs_off_and_a_local_edit_waits_one_tick() {
        struct Down;
        #[async_trait]
        impl SyncEnd for Down {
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
        let peers: Vec<(String, &dyn SyncEnd)> = vec![("down".into(), &Down as &dyn SyncEnd)];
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
