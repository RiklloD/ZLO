//! One configuration-sync pass between two backends, whatever carries it.
//!
//! The desktop app carries a pass over the connections it holds; a backend
//! carries one to each environment it has a `Full` peer link to. Both give
//! the two ends as [`SyncEnd`]s and run the same pass from here, so the
//! protocol (what is asked, in what order, how pages are cut) has one
//! definition.
//!
//! A pass ([`sync_pair`], or [`carry`] when the manifests are already
//! read): both manifests, then only the domains whose content hashes
//! differ, in two legs: `here` to `other`, then back. Small domains travel
//! together in one snapshot. An itemized domain (skills, memory, rules
//! files) travels alone in pages: the receiver's index first, then the
//! sender's pages with content only for what the receiver lacks; each
//! later leg names the receiver by what its pages listed on the leg
//! before, so an index is fetched once per domain. Itemized domains are
//! carried side by side, a few at a time.
//!
//! With a main computer ([`SyncPrimary`]) chosen, a pass first hands the
//! later choice to the side that holds an older one; then two computers
//! that are both not the main one carry nothing between them (each mirrors
//! the main computer instead), and a pass with the main computer at one
//! end has it send first, so a mirror settles a clash with it before its
//! own changes go back. The roles of the computers ([`DeviceRoles`]) are
//! handed on the same way, before anything else.
//!
//! Each backend keeps when every item last changed and settles a
//! difference the same way (the later change wins), so a pass is idempotent
//! and two carriers running at once do not fight. Snapshots pass through as
//! JSON this module does not interpret, and replies are read leniently, so
//! a newer backend still syncs the domains both know.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use futures_util::{StreamExt, TryStreamExt, future, stream};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::config_sync::{
    CONFIG_SYNC_FEATURE_SKILL_PARTS, CONFIG_SYNC_SCHEMA_VERSION, ConfigSyncDomain, SyncPrimary,
};
use crate::device_roles::DeviceRoles;

/// Itemized domains carried at the same time.
const PARALLEL_DOMAINS: usize = 3;

/// Item keys and hashes named in one page request, in bytes: well under the
/// export route's 1 MiB body limit however long the keys are.
const HAVE_WINDOW_BYTES: usize = 384 * 1024;

/// One backend taking part in a pass. Replies are the routes' JSON, as
/// sent: the pass reads them.
#[async_trait]
pub trait SyncEnd: Send + Sync {
    /// Why this end could not answer.
    type Error: Send;
    /// `fresh`: the backend reads every domain again instead of answering
    /// from a recent index.
    async fn manifest(&self, fresh: bool) -> Result<Value, Self::Error>;
    async fn export(&self, request: &Value) -> Result<Value, Self::Error>;
    async fn apply(&self, request: &Value) -> Result<Value, Self::Error>;
}

/// The two ends of a pass: `Source` is the carrier's own backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Source,
    Target,
}

/// Why a pass stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PassError<E> {
    /// That end's manifest could not be read.
    Manifest(Side, E),
    /// An end failed an export or an apply.
    End(E),
    /// An end answered, with something a pass cannot go on from.
    Protocol(String),
    /// The pass was told to stop.
    Stopped,
}

impl<E> PassError<E> {
    /// As the ends' own error, `protocol` making one from a message.
    pub fn into_end(self, protocol: impl FnOnce(String) -> E) -> E {
        match self {
            Self::Manifest(_, error) | Self::End(error) => error,
            Self::Protocol(message) => protocol(message),
            Self::Stopped => protocol("configuration sync was stopped".into()),
        }
    }
}

/// Domains that differ and stay that way by design (a side keeps items of
/// its own): the pair of hashes a pass ended on without writing anything.
/// The same pair seen again is not carried again.
pub type SyncMemo = BTreeMap<ConfigSyncDomain, (String, String)>;

/// What a pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Domains in which something was written, on either end.
    pub applied: Vec<ConfigSyncDomain>,
    /// Domains the target left alone, with its reason.
    pub skipped: Vec<(ConfigSyncDomain, String)>,
    pub warnings: Vec<String>,
    /// Config sections that take effect after the target restarts.
    pub restart_required: Vec<String>,
    /// The same, for the source (written by the second leg).
    pub restart_source: Vec<String>,
    /// Nothing was carried: neither end is the main computer (this id),
    /// and each syncs with it instead.
    pub through_main: Option<String>,
}

impl SyncReport {
    fn changed_nothing(&self) -> bool {
        self.applied.is_empty() && self.skipped.is_empty() && self.warnings.is_empty()
    }
}

/// How a pass is run.
#[derive(Clone, Copy, Debug, Default)]
pub struct PassOptions<'a> {
    /// Domains never carried.
    pub excluded: Option<&'a BTreeSet<ConfigSyncDomain>>,
    /// Set to stop the pass: it sends nothing further.
    pub stop: Option<&'a AtomicBool>,
    /// Both manifests are read afresh ([`sync_pair`] only).
    pub fresh: bool,
}

/// A manifest as far as a pass reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncManifest {
    pub environment_id: String,
    pub hashes: BTreeMap<ConfigSyncDomain, String>,
    /// The main computer as that backend knows it; `None`: a backend that
    /// predates main computers (it is never sent one).
    pub primary: Option<SyncPrimary>,
    /// The roles of the computers as that backend knows them; `None`: it
    /// predates them (and is never sent any).
    pub roles: Option<DeviceRoles>,
    /// What the backend can do beyond the schema (empty from an older one).
    pub features: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Digest {
    hash: String,
}

#[derive(Deserialize)]
struct RawManifest {
    environment_id: String,
    #[serde(default)]
    domains: BTreeMap<String, Digest>,
    #[serde(default)]
    primary: Option<SyncPrimary>,
    #[serde(default)]
    roles: Option<Value>,
    #[serde(default)]
    features: BTreeSet<String>,
}

impl SyncManifest {
    /// Whether the backend sends and takes a large skill in parts.
    pub fn skill_parts(&self) -> bool {
        self.features.contains(CONFIG_SYNC_FEATURE_SKILL_PARTS)
    }

    /// Domains this build does not know are dropped, not an error.
    pub fn parse(value: Value) -> Result<Self, serde_json::Error> {
        let raw: RawManifest = serde_json::from_value(value)?;
        Ok(Self {
            environment_id: raw.environment_id,
            hashes: raw
                .domains
                .into_iter()
                .filter_map(|(name, digest)| {
                    Some((ConfigSyncDomain::from_wire(&name)?, digest.hash))
                })
                .collect(),
            primary: raw.primary,
            // silent-ok: roles this build cannot read are left alone, as a
            // domain it does not know is.
            roles: raw
                .roles
                .and_then(|roles| serde_json::from_value(roles).ok()),
            features: raw.features,
        })
    }
}

#[derive(Debug, Default, Deserialize)]
struct RawOutcome {
    #[serde(default)]
    status: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    applied_count: u64,
    #[serde(default)]
    warnings: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawReport {
    #[serde(default)]
    domains: BTreeMap<String, RawOutcome>,
    #[serde(default)]
    restart_required: Vec<String>,
}

/// The domains both backends list that need carrying: those whose content
/// differs (minus `excluded` and those `memo` says are settled as they
/// are), and a two-way itemized domain not yet gone over this session.
pub fn differing(
    source: &SyncManifest,
    target: &SyncManifest,
    excluded: &BTreeSet<ConfigSyncDomain>,
    memo: &SyncMemo,
) -> Vec<ConfigSyncDomain> {
    source
        .hashes
        .iter()
        .filter(|(domain, _)| !excluded.contains(domain))
        .filter_map(|(domain, ours)| {
            let theirs = target.hashes.get(domain)?;
            // "Gone over" means this very pair of hashes was: a pair seen
            // only before an interrupted pass does not count.
            let seen = memo
                .get(domain)
                .is_some_and(|(a, b)| a == ours && b == theirs);
            // A domain both sides write is gone over once per session even
            // when it matches: each side then records what they agree on,
            // which is what later tells an edit from a removal.
            ((ours != theirs || domain.keeps_peer_base()) && !seen).then_some(*domain)
        })
        .collect()
}

/// A reply that is either the result or `{"outcome":"rejected",…}`.
fn accepted<E>(what: &str, reply: Value) -> Result<Value, PassError<E>> {
    if reply.get("outcome").and_then(Value::as_str) == Some("rejected") {
        let field = reply.get("field").and_then(Value::as_str).unwrap_or("");
        let reason = reply.get("reason").and_then(Value::as_str).unwrap_or("");
        return Err(PassError::Protocol(format!(
            "configuration {what} refused ({field}): {reason}"
        )));
    }
    Ok(reply)
}

/// What one or more applies did, gathered per domain.
#[derive(Default)]
struct Tally {
    report: SyncReport,
    /// Domains in which any apply wrote something.
    wrote: BTreeSet<ConfigSyncDomain>,
    /// Domains an apply could not finish (a store error, a document that
    /// changed under it, an item too large): never "settled", so the next
    /// check carries them again.
    unfinished: BTreeSet<ConfigSyncDomain>,
}

fn push_new<T: PartialEq>(into: &mut Vec<T>, from: impl IntoIterator<Item = T>) {
    for one in from {
        if !into.contains(&one) {
            into.push(one);
        }
    }
}

impl Tally {
    /// Another domain's tally folded into this one.
    fn merge(&mut self, other: Tally) {
        self.wrote.extend(other.wrote);
        self.unfinished.extend(other.unfinished);
        let (ours, theirs) = (&mut self.report, other.report);
        push_new(&mut ours.skipped, theirs.skipped);
        push_new(&mut ours.warnings, theirs.warnings);
        push_new(&mut ours.restart_required, theirs.restart_required);
        push_new(&mut ours.restart_source, theirs.restart_source);
    }

    /// `to_target`: the forward leg (restart notes are the target's);
    /// otherwise the second leg, which wrote the source.
    fn add(&mut self, raw: RawReport, to_target: bool) {
        for (name, outcome) in raw.domains {
            let Some(domain) = ConfigSyncDomain::from_wire(&name) else {
                continue;
            };
            let skipped = outcome.status == "skipped_with_reason";
            if outcome.applied_count > 0 || outcome.status == "applied" {
                self.wrote.insert(domain);
            }
            if skipped || !outcome.warnings.is_empty() {
                self.unfinished.insert(domain);
            }
            if skipped {
                let said = (domain, outcome.reason.unwrap_or_default());
                push_new(&mut self.report.skipped, [said]);
            }
            push_new(&mut self.report.warnings, outcome.warnings);
        }
        let restart = if to_target {
            &mut self.report.restart_required
        } else {
            &mut self.report.restart_source
        };
        push_new(restart, raw.restart_required);
    }
}

/// The page of `domain` inside a snapshot.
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

/// The cursor to continue from, `None` at the end. A cursor that is there
/// and is not text cannot be followed, and one that does not move forward
/// would loop forever or skip pages: the pass fails instead of passing for
/// complete.
fn next_after<E>(
    snapshot: &Value,
    domain: ConfigSyncDomain,
    after: &Option<String>,
) -> Result<Option<String>, PassError<E>> {
    let next = match page(snapshot, domain).and_then(|p| p.get("next")) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(next)) => next.clone(),
        Some(_) => {
            return Err(PassError::Protocol(
                "configuration sync: a page cursor was not text".into(),
            ));
        }
    };
    if after.as_ref().is_some_and(|after| next <= *after) {
        return Err(PassError::Protocol(
            "configuration sync: a page cursor did not advance".into(),
        ));
    }
    Ok(Some(next))
}

/// The part of `have` after `after` that fits one request, and the key it
/// is complete up to when it had to be cut (`None`: it reaches the end).
fn have_window(
    have: &BTreeMap<String, String>,
    after: Option<&String>,
) -> (BTreeMap<String, String>, Option<String>) {
    let from = after.map_or(Bound::Unbounded, Bound::Excluded);
    let mut window = BTreeMap::new();
    let mut bytes = 0usize;
    for (key, hash) in have.range::<String, _>((from, Bound::Unbounded)) {
        // As it will be sent: JSON may escape a key to several times its
        // length.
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

/// A pass that was told to stop (its computer's sync was switched off, or
/// its connection went) sends nothing further.
fn live<E>(stop: Option<&AtomicBool>) -> Result<(), PassError<E>> {
    if stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
        return Err(PassError::Stopped);
    }
    Ok(())
}

/// What an itemized leg carries.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Leg {
    /// Content for what the receiver lacks.
    Content,
    /// Keys and hashes only: nothing can be written, and each item both
    /// sides hold alike is recorded by the receiver as agreed.
    Confirm,
}

type End<'a, E> = &'a (dyn SyncEnd<Error = E> + 'a);

/// The two ends of a running pass, each with its installation id.
struct Pass<'a, E> {
    here: End<'a, E>,
    here_id: &'a str,
    other: End<'a, E>,
    other_id: &'a str,
    stop: Option<&'a AtomicBool>,
    /// Both ends send and take a large skill in parts.
    skill_parts: bool,
}

impl<E: Send> Pass<'_, E> {
    /// A snapshot (or one page of an itemized domain), as the backend made
    /// it: handed to [`Self::apply`] untouched.
    async fn export(&self, from: End<'_, E>, request: &Value) -> Result<Value, PassError<E>> {
        live(self.stop)?;
        accepted(
            "export",
            from.export(request).await.map_err(PassError::End)?,
        )
    }

    /// `to_other`: the forward leg; otherwise the leg back, which the
    /// receiver merges (`merge_back`).
    async fn apply(
        &self,
        to_other: bool,
        snapshot: &Value,
        domains: &[ConfigSyncDomain],
        tally: &mut Tally,
    ) -> Result<(), PassError<E>> {
        live(self.stop)?;
        // The export's own tag is not part of a snapshot.
        let mut snapshot = snapshot.clone();
        if let Some(fields) = snapshot.as_object_mut() {
            fields.remove("outcome");
        }
        let mut body = json!({ "snapshot": snapshot, "domains": domains });
        if !to_other {
            body["merge_back"] = Value::Bool(true);
        }
        let to = if to_other { self.other } else { self.here };
        let reply = accepted("apply", to.apply(&body).await.map_err(PassError::End)?)?;
        let report = serde_json::from_value(reply)
            .map_err(|e| PassError::Protocol(format!("configuration apply reply: {e}")))?;
        tally.add(report, to_other);
        Ok(())
    }

    /// The receiver's whole index of one itemized domain, in pages.
    async fn index_of(
        &self,
        to: End<'_, E>,
        domain: ConfigSyncDomain,
    ) -> Result<BTreeMap<String, String>, PassError<E>> {
        let mut have = BTreeMap::new();
        let mut after: Option<String> = None;
        loop {
            let mut request = json!({ "domains": [domain], "index_only": true });
            if let Some(after) = &after {
                request["after"] = Value::String(after.clone());
            }
            let index = self.export(to, &request).await?;
            have.extend(listed(&index, domain));
            match next_after(&index, domain, &after)? {
                Some(next) => after = Some(next),
                None => return Ok(have),
            }
        }
    }

    /// One itemized domain one way (`to_other`: from here to the other
    /// end): the sender's pages until there is no next one, each told what
    /// the receiver holds (`have`, fetched when not known) in the range it
    /// covers. Returns what the sender's pages listed: the sender's index,
    /// which names it as the next leg's receiver. An item a page left out
    /// is only sent again, never lost: each apply decides by its stamps.
    async fn carry_items(
        &self,
        to_other: bool,
        domain: ConfigSyncDomain,
        leg: Leg,
        have: Option<BTreeMap<String, String>>,
        tally: &mut Tally,
    ) -> Result<BTreeMap<String, String>, PassError<E>> {
        let (from, to, to_id) = if to_other {
            (self.here, self.other, self.other_id)
        } else {
            (self.other, self.here, self.here_id)
        };
        let have = match have {
            Some(have) => have,
            None => self.index_of(to, domain).await?,
        };
        let mut sender = BTreeMap::new();
        let mut after: Option<String> = None;
        loop {
            let (window, until) = have_window(&have, after.as_ref());
            // The sender is told whom the page is for, so each item can say
            // what the two last agreed on.
            let mut request = json!({ "domains": [domain], "have": window, "peer": to_id });
            if leg == Leg::Confirm {
                request["index_only"] = Value::Bool(true);
            } else if domain == ConfigSyncDomain::Skills && self.skill_parts {
                request["parts"] = Value::Bool(true);
            }
            if let Some(after) = &after {
                request["after"] = Value::String(after.clone());
            }
            if let Some(until) = &until {
                request["until"] = Value::String(until.clone());
            }
            let snapshot = self.export(from, &request).await?;
            // Checked before the page is applied: a page whose cursor
            // cannot be followed is not half of a pass.
            let next = next_after(&snapshot, domain, &after)?;
            sender.extend(listed(&snapshot, domain));
            self.apply(to_other, &snapshot, &[domain], tally).await?;
            match next {
                Some(next) => after = Some(next),
                None => return Ok(sender),
            }
        }
    }

    /// One itemized domain both ways, and (for a domain that keeps a base,
    /// when something moved) the confirming round.
    async fn carry_domain(&self, domain: ConfigSyncDomain) -> Result<Tally, PassError<E>> {
        let mut tally = Tally::default();
        let ours = self
            .carry_items(true, domain, Leg::Content, None, &mut tally)
            .await?;
        let theirs = self
            .carry_items(false, domain, Leg::Content, Some(ours), &mut tally)
            .await?;
        // Something moved: one more round, of keys and hashes only, lets
        // each side record what both now hold.
        if domain.keeps_peer_base() && tally.wrote.contains(&domain) {
            let ours = self
                .carry_items(true, domain, Leg::Confirm, Some(theirs), &mut tally)
                .await?;
            self.carry_items(false, domain, Leg::Confirm, Some(ours), &mut tally)
                .await?;
        }
        Ok(tally)
    }

    /// The small domains, together: there, then back.
    async fn carry_plain(&self, plain: &[ConfigSyncDomain]) -> Result<Tally, PassError<E>> {
        let mut tally = Tally::default();
        if plain.is_empty() {
            return Ok(tally);
        }
        let request = json!({ "domains": plain });
        let snapshot = self.export(self.here, &request).await?;
        self.apply(true, &snapshot, plain, &mut tally).await?;
        // The second leg, after the first was applied: what the other end
        // changed later comes back.
        let back = self.export(self.other, &request).await?;
        self.apply(false, &back, plain, &mut tally).await?;
        Ok(tally)
    }
}

/// The main computer for a pass: the later choice of the two ends, handed
/// to the end that holds an older one (an end that predates main computers
/// is sent nothing).
async fn settle_primary<'a, E: Send>(
    (here, other): (
        &'a (dyn SyncEnd<Error = E> + 'a),
        &'a (dyn SyncEnd<Error = E> + 'a),
    ),
    (ours, theirs): (&SyncManifest, &SyncManifest),
    stop: Option<&AtomicBool>,
) -> Result<SyncPrimary, PassError<E>> {
    let newest = [&ours.primary, &theirs.primary].into_iter().flatten().fold(
        SyncPrimary::default(),
        |best, one| {
            if one.supersedes(&best) {
                one.clone()
            } else {
                best
            }
        },
    );
    // Each told as if by the other end, so it knows whom it heard it from.
    for (end, held, from) in [
        (here, &ours.primary, &theirs.environment_id),
        (other, &theirs.primary, &ours.environment_id),
    ] {
        let Some(held) = held else { continue };
        if !newest.supersedes(held) {
            continue;
        }
        live(stop)?;
        let body = primary_request(from, &newest);
        accepted("apply", end.apply(&body).await.map_err(PassError::End)?)?;
    }
    Ok(newest)
}

/// The later record of the two ends' roles, handed to the one that holds an
/// older one.
async fn settle_roles<'a, E: Send>(
    (here, other): (
        &'a (dyn SyncEnd<Error = E> + 'a),
        &'a (dyn SyncEnd<Error = E> + 'a),
    ),
    (ours, theirs): (&SyncManifest, &SyncManifest),
    stop: Option<&AtomicBool>,
) -> Result<(), PassError<E>> {
    let (Some(held_here), Some(held_there)) = (&ours.roles, &theirs.roles) else {
        return Ok(());
    };
    let (end, newest, from) = if held_here.supersedes(held_there) {
        (other, held_here, &ours.environment_id)
    } else if held_there.supersedes(held_here) {
        (here, held_there, &theirs.environment_id)
    } else {
        return Ok(());
    };
    live(stop)?;
    let mut body = empty_request(from);
    body["roles"] = json!(newest);
    accepted("apply", end.apply(&body).await.map_err(PassError::End)?)?;
    Ok(())
}

/// An apply that changes only the main computer: `primary`, with an empty
/// snapshot from `from`.
pub fn primary_request(from: &str, primary: &SyncPrimary) -> Value {
    let mut body = empty_request(from);
    body["primary"] = json!(primary);
    body
}

/// An apply from `from` that carries no domain.
fn empty_request(from: &str) -> Value {
    json!({
        "snapshot": {
            "schema_version": CONFIG_SYNC_SCHEMA_VERSION,
            "source_environment_id": from,
            "source_os": "",
            "generated_at": chrono::Utc::now(),
            "domains": {},
        },
        "domains": [],
    })
}

/// One end's manifest, read and parsed. A failure names `side`.
pub async fn manifest_of<'a, E: Send>(
    end: &'a (dyn SyncEnd<Error = E> + 'a),
    side: Side,
    fresh: bool,
) -> Result<SyncManifest, PassError<E>> {
    let value = end
        .manifest(fresh)
        .await
        .map_err(|e| PassError::Manifest(side, e))?;
    SyncManifest::parse(value)
        .map_err(|e| PassError::Protocol(format!("configuration sync manifest: {e}")))
}

/// One pass between `here` (the carrier's own backend) and `other`, both
/// ways. Returns what it did (`None`: nothing had to move) and the memo to
/// pass next time.
pub async fn sync_pair<'a, E: Send>(
    here: &'a (dyn SyncEnd<Error = E> + 'a),
    other: &'a (dyn SyncEnd<Error = E> + 'a),
    memo: SyncMemo,
    options: PassOptions<'a>,
) -> Result<(Option<SyncReport>, SyncMemo), PassError<E>> {
    live(options.stop)?;
    let (ours, theirs) = future::join(
        manifest_of(here, Side::Source, options.fresh),
        manifest_of(other, Side::Target, options.fresh),
    )
    .await;
    carry((here, other), (&ours?, &theirs?), memo, options).await
}

/// [`sync_pair`] from manifests already read: `ours` is `here`'s.
pub async fn carry<'a, E: Send>(
    (here, other): (
        &'a (dyn SyncEnd<Error = E> + 'a),
        &'a (dyn SyncEnd<Error = E> + 'a),
    ),
    (ours, theirs): (&SyncManifest, &SyncManifest),
    mut memo: SyncMemo,
    options: PassOptions<'a>,
) -> Result<(Option<SyncReport>, SyncMemo), PassError<E>> {
    // The same installation on both ends (a tunnel back to this computer):
    // there is nothing to carry.
    if ours.environment_id == theirs.environment_id {
        return Ok((None, memo));
    }
    settle_roles((here, other), (ours, theirs), options.stop).await?;
    let main = settle_primary((here, other), (ours, theirs), options.stop).await?;
    let main_id = main.id();
    if let Some(main_id) = main_id
        && main_id != ours.environment_id
        && main_id != theirs.environment_id
    {
        let report = SyncReport {
            through_main: Some(main_id.to_string()),
            ..SyncReport::default()
        };
        return Ok((Some(report), memo));
    }
    let none = BTreeSet::new();
    let domains = differing(ours, theirs, options.excluded.unwrap_or(&none), &memo);
    if domains.is_empty() {
        return Ok((None, memo));
    }
    let (paged, plain): (Vec<_>, Vec<_>) = domains.iter().copied().partition(|d| d.itemized());
    // The main computer sends first: a mirror settles a clash with it
    // before its own changes go back.
    let main_is_other = main_id == Some(theirs.environment_id.as_str());
    let skill_parts = ours.skill_parts() && theirs.skill_parts();
    let pass = if main_is_other {
        Pass {
            here: other,
            here_id: &theirs.environment_id,
            other: here,
            other_id: &ours.environment_id,
            stop: options.stop,
            skill_parts,
        }
    } else {
        Pass {
            here,
            here_id: &ours.environment_id,
            other,
            other_id: &theirs.environment_id,
            stop: options.stop,
            skill_parts,
        }
    };
    // Each itemized domain is its own store on both sides: carried side by
    // side, a few at a time, reported in order.
    let itemized = stream::iter(paged)
        .map(|domain| pass.carry_domain(domain))
        .buffered(PARALLEL_DOMAINS)
        .try_collect::<Vec<_>>();
    let (mut tally, itemized) = future::try_join(pass.carry_plain(&plain), itemized).await?;
    for other in itemized {
        tally.merge(other);
    }
    for domain in &domains {
        // Settled only when a pass ran clean and still wrote nothing: the
        // difference is then one the handlers keep on purpose.
        if tally.wrote.contains(domain) || tally.unfinished.contains(domain) {
            memo.remove(domain);
        } else if let (Some(a), Some(b)) = (ours.hashes.get(domain), theirs.hashes.get(domain)) {
            memo.insert(*domain, (a.clone(), b.clone()));
        }
    }
    tally.report.applied = tally.wrote.into_iter().collect();
    if main_is_other {
        // The legs ran the other way round: restart notes back to the
        // carrier's sides.
        let report = &mut tally.report;
        std::mem::swap(&mut report.restart_required, &mut report.restart_source);
    }
    let report = (!tally.report.changed_nothing()).then_some(tally.report);
    Ok((report, memo))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(id: &str, hashes: &[(ConfigSyncDomain, &str)]) -> SyncManifest {
        SyncManifest {
            environment_id: id.into(),
            hashes: hashes
                .iter()
                .map(|(domain, hash)| (*domain, (*hash).to_string()))
                .collect(),
            primary: None,
            roles: None,
            features: BTreeSet::new(),
        }
    }

    fn next_of(snapshot: &Value, after: Option<&str>) -> Result<Option<String>, PassError<()>> {
        next_after(
            snapshot,
            ConfigSyncDomain::Memory,
            &after.map(str::to_string),
        )
    }

    #[test]
    fn only_domains_both_know_that_differ_and_are_not_excluded_or_settled_travel() {
        use ConfigSyncDomain::{Approvals, Config, Profiles, Prompts};
        let ours = manifest(
            "a",
            &[
                (Config, "1"),
                (Profiles, "2"),
                (Prompts, "3"),
                (Approvals, "4"),
            ],
        );
        // The target has no approvals domain (an older build), matches on
        // prompts, and differs on config and profiles.
        let theirs = manifest("b", &[(Config, "9"), (Profiles, "8"), (Prompts, "3")]);
        let none = SyncMemo::new();
        assert_eq!(
            differing(&ours, &theirs, &BTreeSet::new(), &none),
            vec![Config, Profiles]
        );
        assert_eq!(
            differing(&ours, &theirs, &BTreeSet::from([Profiles]), &none),
            vec![Config]
        );
        // Profiles differ by design (the target keeps one of its own): the
        // same pair is not carried again, a changed side is.
        let memo = SyncMemo::from([(Profiles, ("2".to_string(), "8".to_string()))]);
        assert_eq!(
            differing(&ours, &theirs, &BTreeSet::new(), &memo),
            vec![Config]
        );
        let stale = SyncMemo::from([(Profiles, ("1".to_string(), "8".to_string()))]);
        assert_eq!(
            differing(&ours, &theirs, &BTreeSet::new(), &stale),
            vec![Config, Profiles]
        );
        // Memory matches, and is still gone over once: until it has an
        // entry in the memo.
        let (ours_m, theirs_m) = (
            manifest("a", &[(ConfigSyncDomain::Memory, "m")]),
            manifest("b", &[(ConfigSyncDomain::Memory, "m")]),
        );
        assert_eq!(
            differing(&ours_m, &theirs_m, &BTreeSet::new(), &none),
            vec![ConfigSyncDomain::Memory]
        );
        let gone_over =
            SyncMemo::from([(ConfigSyncDomain::Memory, ("m".to_string(), "m".to_string()))]);
        assert!(differing(&ours_m, &theirs_m, &BTreeSet::new(), &gone_over).is_empty());
        // A memo from before an interrupted pass names other hashes: the
        // pair there is now has not been gone over.
        let before = SyncMemo::from([(
            ConfigSyncDomain::Memory,
            ("old".to_string(), "old".to_string()),
        )]);
        assert_eq!(
            differing(&ours_m, &theirs_m, &BTreeSet::new(), &before),
            vec![ConfigSyncDomain::Memory]
        );
    }

    #[test]
    fn a_tally_keeps_what_was_written_skipped_and_needs_a_restart() {
        let forward: RawReport = serde_json::from_value(json!({
            "schema_version": 1,
            "target_environment_id": "b",
            "domains": {
                "config": {"status": "applied", "applied_count": 1, "skipped_count": 0},
                "prompts": {"status": "skipped_unchanged", "applied_count": 0, "skipped_count": 1},
                "profiles": {"status": "skipped_with_reason", "reason": "not enabled",
                             "applied_count": 0, "skipped_count": 0},
                "a_domain_from_the_future": {"status": "applied", "applied_count": 3}
            },
            "restart_required": ["budget"]
        }))
        .expect("report");
        let back: RawReport = serde_json::from_value(json!({
            "domains": {
                "memory": {"status": "applied", "applied_count": 2, "skipped_count": 0,
                           "warnings": ["notes/plan.md changed on both computers"]}
            },
            "restart_required": ["providers"]
        }))
        .expect("report");
        // Each itemized domain is tallied on its own and folded in: the
        // same as one tally that saw every report.
        let mut tally = Tally::default();
        tally.add(forward, true);
        let mut other = Tally::default();
        other.add(back, false);
        tally.merge(other);
        assert_eq!(
            tally.wrote,
            BTreeSet::from([ConfigSyncDomain::Config, ConfigSyncDomain::Memory])
        );
        assert_eq!(
            tally.report.skipped,
            vec![(ConfigSyncDomain::Profiles, "not enabled".to_string())]
        );
        assert_eq!(tally.report.restart_required, vec!["budget".to_string()]);
        // The second leg wrote the source: its restart note is the source's.
        assert_eq!(tally.report.restart_source, vec!["providers".to_string()]);
        assert_eq!(tally.report.warnings.len(), 1);
    }

    #[test]
    fn a_failed_or_warned_domain_is_unfinished_so_it_is_carried_again() {
        let report: RawReport = serde_json::from_value(json!({
            "domains": {
                "memory": {"status": "skipped_unchanged", "applied_count": 0,
                           "warnings": ["MEMORY.md changed while syncing; it is taken next time"]},
                "skills": {"status": "skipped_with_reason", "reason": "store is down",
                           "applied_count": 0},
                "prompts": {"status": "skipped_unchanged", "applied_count": 0}
            }
        }))
        .expect("report");
        let mut tally = Tally::default();
        tally.add(report, true);
        assert!(tally.wrote.is_empty());
        assert_eq!(
            tally.unfinished,
            BTreeSet::from([ConfigSyncDomain::Skills, ConfigSyncDomain::Memory])
        );
    }

    #[test]
    fn a_long_receiver_index_is_named_in_windows_that_fit_a_request() {
        let have: BTreeMap<String, String> = (0..3_000)
            .map(|n| {
                (
                    format!("notes/{n:05}-{}", "x".repeat(400)),
                    "sha256:h".to_string(),
                )
            })
            .collect();
        let mut after: Option<String> = None;
        let mut seen = 0;
        let mut windows = 0;
        loop {
            let (window, until) = have_window(&have, after.as_ref());
            let bytes = serde_json::to_string(&window).expect("json").len();
            assert!(bytes <= HAVE_WINDOW_BYTES + 1024, "{bytes}");
            assert!(!window.is_empty());
            seen += window.len();
            windows += 1;
            // The window is complete up to `until`, where the next begins.
            assert_eq!(
                until.as_ref(),
                until.as_ref().and(window.keys().next_back())
            );
            match until {
                Some(until) => after = Some(until),
                None => break,
            }
        }
        assert_eq!(seen, 3_000);
        assert!(windows > 1);
        // A short index is one window with no cut.
        let small = BTreeMap::from([("a".to_string(), "h".to_string())]);
        assert_eq!(have_window(&small, None), (small.clone(), None));
        assert_eq!(
            have_window(&small, Some(&"a".to_string())),
            (BTreeMap::new(), None)
        );
    }

    #[test]
    fn keys_that_json_escapes_are_weighed_as_sent() {
        // Each control character is six bytes on the wire.
        let have: BTreeMap<String, String> = (0..2_000)
            .map(|n| (format!("{n:05}{}", "\u{1}".repeat(300)), "h".to_string()))
            .collect();
        let (window, until) = have_window(&have, None);
        assert!(until.is_some(), "the window was cut");
        let sent = serde_json::to_string(&window).expect("json").len();
        assert!(sent <= HAVE_WINDOW_BYTES + 4096, "{sent}");
    }

    #[test]
    fn a_cursor_that_is_not_text_or_does_not_advance_fails_the_pass() {
        let at = |key: &str| json!({"domains": {"memory": {"next": key}}});
        let end = json!({"domains": {"memory": {"items": []}}});
        assert_eq!(next_of(&end, Some("b")), Ok(None));
        assert_eq!(next_of(&at("c"), Some("b")), Ok(Some("c".to_string())));
        assert_eq!(next_of(&at("a"), None), Ok(Some("a".to_string())));
        assert!(next_of(&at("b"), Some("b")).is_err());
        assert!(next_of(&at("a"), Some("b")).is_err());
        // A cursor that is not text is an error, not the end.
        let odd = json!({"domains": {"memory": {"next": 7}}});
        assert!(next_of(&odd, None).is_err());
    }

    #[test]
    fn a_stopped_pass_sends_nothing_further() {
        let stop = AtomicBool::new(false);
        assert_eq!(live::<()>(Some(&stop)), Ok(()));
        assert_eq!(live::<()>(None), Ok(()));
        stop.store(true, Ordering::Relaxed);
        assert_eq!(live::<()>(Some(&stop)), Err(PassError::Stopped));
        let said = PassError::Stopped.into_end(|message: String| message);
        assert!(said.contains("stopped"), "{said}");
    }

    /// A backend that differs on skills, lists `features`, and records the
    /// export requests it is sent.
    struct Recorder {
        id: &'static str,
        features: Vec<&'static str>,
        exports: std::sync::Mutex<Vec<Value>>,
    }

    impl Recorder {
        fn new(id: &'static str, features: &[&'static str]) -> Self {
            Self {
                id,
                features: features.to_vec(),
                exports: std::sync::Mutex::default(),
            }
        }

        fn asked_for_parts(&self) -> Vec<bool> {
            self.exports
                .lock()
                .expect("exports")
                .iter()
                .filter(|request| request.get("index_only").is_none())
                .map(|request| request.get("parts") == Some(&Value::Bool(true)))
                .collect()
        }
    }

    #[async_trait]
    impl SyncEnd for Recorder {
        type Error = ();
        async fn manifest(&self, _: bool) -> Result<Value, ()> {
            let mut manifest = json!({
                "schema_version": 1,
                "environment_id": self.id,
                "os": "test",
                "domains": {"skills": {"hash": self.id, "item_count": 1}},
            });
            if !self.features.is_empty() {
                manifest["features"] = json!(self.features);
            }
            Ok(manifest)
        }
        async fn export(&self, request: &Value) -> Result<Value, ()> {
            self.exports.lock().expect("exports").push(request.clone());
            Ok(json!({"domains": {"skills": {"hash": self.id, "items": []}}}))
        }
        async fn apply(&self, _: &Value) -> Result<Value, ()> {
            Ok(json!({"domains": {}}))
        }
    }

    #[tokio::test]
    async fn skills_are_asked_for_in_parts_only_when_both_ends_can_take_them() {
        let parts = [CONFIG_SYNC_FEATURE_SKILL_PARTS];
        for (here, there, expected) in [
            (&parts[..], &parts[..], true),
            // An older backend on either end: an item too large for one
            // page is left out, as before.
            (&parts[..], &[][..], false),
            (&[][..], &parts[..], false),
        ] {
            let (a, b) = (Recorder::new("a", here), Recorder::new("b", there));
            sync_pair(&a, &b, SyncMemo::new(), PassOptions::default())
                .await
                .expect("pass");
            let asked: Vec<bool> = a
                .asked_for_parts()
                .into_iter()
                .chain(b.asked_for_parts())
                .collect();
            assert_eq!(asked, [expected, expected], "{here:?} / {there:?}");
        }
        // A manifest from an older backend, with no features, still reads.
        let old =
            SyncManifest::parse(json!({"environment_id": "x", "domains": {}})).expect("manifest");
        assert!(!old.skill_parts());
    }

    #[test]
    fn a_part_cursor_advances_past_its_key_and_before_the_next() {
        // As `items` cuts them: key, separator, zero-padded part number;
        // past the last part, `~`.
        let part = |n: u32| format!("deploy\u{1}{n:06}");
        assert_eq!(
            next_of(
                &json!({"domains": {"memory": {"next": part(0)}}}),
                Some("cut")
            ),
            Ok(Some(part(0)))
        );
        assert!(
            next_of(
                &json!({"domains": {"memory": {"next": part(1)}}}),
                Some(&part(0))
            )
            .is_ok()
        );
        assert!(
            next_of(
                &json!({"domains": {"memory": {"next": part(10)}}}),
                Some(&part(9))
            )
            .is_ok()
        );
        let done = "deploy\u{1}~".to_string();
        assert!(
            next_of(
                &json!({"domains": {"memory": {"next": done}}}),
                Some(&part(999))
            )
            .is_ok()
        );
        assert!(
            next_of(
                &json!({"domains": {"memory": {"next": "deploy-b"}}}),
                Some("deploy\u{1}~")
            )
            .is_ok()
        );
        assert!(
            next_of(
                &json!({"domains": {"memory": {"next": "deploy"}}}),
                Some(&part(0))
            )
            .is_err()
        );
    }

    #[test]
    fn a_rejection_is_an_error_with_its_reason() {
        let error = accepted::<()>(
            "apply",
            json!({"outcome": "rejected", "field": "schema_version", "reason": "too new"}),
        )
        .expect_err("rejected");
        assert!(matches!(&error, PassError::Protocol(said) if said.contains("too new")));
        assert!(accepted::<()>("export", json!({"outcome": "exported"})).is_ok());
    }
}
