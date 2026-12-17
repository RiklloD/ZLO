//! Configuration sync between two of the person's computers, carried by
//! this client over the connections the app already holds, so neither
//! backend gets a credential that can read the other.
//!
//! Both computers are written: the app on each computer carries between
//! its own backend and the others, and either may be running a pass at the
//! same moment. Each backend keeps when every item last changed, and every
//! domain settles a difference the same way on both sides (the later
//! change wins), so a pass is idempotent and two carriers do not fight.
//!
//! One pass ([`sync_once`]): both manifests (read at once), then only the
//! domains whose content hashes differ, in two legs: `source` to `target`,
//! then back. Small domains travel together in one snapshot. An itemized
//! domain (skills, memory, rules files) travels alone in pages: the
//! receiver's index first, then the sender's pages with content only for
//! what the receiver lacks; each later leg names the receiver by what its
//! pages listed on the leg before, so an index is fetched once per domain.
//! Itemized domains are carried side by side, a few at a time. Unchanged
//! domains cost two small reads and nothing else.
//!
//! The backend decides what a domain holds and how it merges
//! (`ironclaw_assistant::config_sync`). Snapshots pass through here as
//! JSON this client does not interpret, and replies are read leniently, so
//! a backend newer than the app still syncs the domains both know. A
//! backend that predates the routes answers 404
//! ([`SyncOutcome::Unsupported`]).

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::{StreamExt, TryStreamExt};
pub use ironclaw_product_contracts::config_sync::ConfigSyncDomain;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{Client, V2};
use crate::error::ClientError;

/// Which of the two backends lacks the routes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Source,
    Target,
}

/// How one pass ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncOutcome {
    /// Nothing had to move.
    UpToDate,
    /// What the passes over the differing domains did.
    Applied(SyncReport),
    /// That backend is older than configuration sync.
    Unsupported(Side),
}

/// What a pass did, reduced to what the app shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Domains in which something was written, on either computer.
    pub applied: Vec<ConfigSyncDomain>,
    /// Domains the target left alone, with its reason.
    pub skipped: Vec<(ConfigSyncDomain, String)>,
    pub warnings: Vec<String>,
    /// Config sections that take effect after the target restarts.
    pub restart_required: Vec<String>,
    /// The same, for the source (written by the second leg).
    pub restart_source: Vec<String>,
}

impl SyncReport {
    fn changed_nothing(&self) -> bool {
        self.applied.is_empty() && self.skipped.is_empty() && self.warnings.is_empty()
    }
}

/// Itemized domains carried at the same time.
const PARALLEL_DOMAINS: usize = 3;

/// Item keys and hashes named in one page request, in bytes: well under the
/// export route's body limit however long the keys are.
const HAVE_WINDOW_BYTES: usize = 384 * 1024;

/// A pass that was told to stop (its computer's sync was switched off, or
/// its connection went) sends nothing further.
fn live(stop: &AtomicBool) -> Result<(), ClientError> {
    if stop.load(Ordering::Relaxed) {
        return Err(ClientError::Config("configuration sync was stopped".into()));
    }
    Ok(())
}

/// Domains that differ and stay that way by design (the target keeps
/// items of its own): the pair of hashes a pass ended on without writing
/// anything. The same pair seen again is not carried again.
pub type SyncMemo = BTreeMap<ConfigSyncDomain, (String, String)>;

#[derive(Debug, Deserialize)]
struct Digest {
    hash: String,
}

/// A manifest as far as the carrier reads it. Domains this build does not
/// know are dropped, not an error.
#[derive(Debug)]
pub struct Manifest {
    pub environment_id: String,
    pub hashes: BTreeMap<ConfigSyncDomain, String>,
}

#[derive(Debug, Deserialize)]
struct RawManifest {
    environment_id: String,
    #[serde(default)]
    domains: BTreeMap<String, Digest>,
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
    source: &Manifest,
    target: &Manifest,
    excluded: &BTreeSet<ConfigSyncDomain>,
    memo: &SyncMemo,
) -> Vec<ConfigSyncDomain> {
    source
        .hashes
        .iter()
        .filter(|(domain, _)| !excluded.contains(domain))
        .filter_map(|(domain, ours)| {
            let theirs = target.hashes.get(domain)?;
            let settled = memo
                .get(domain)
                .is_some_and(|(a, b)| a == ours && b == theirs);
            // A domain both sides write is gone over once per session even
            // when it matches: each side then records what they agree on,
            // which is what later tells an edit from a removal.
            // "Gone over" means this very pair of hashes was: a pair seen
            // only before an interrupted pass does not count.
            let unrecorded = domain.keeps_peer_base()
                && memo
                    .get(domain)
                    .is_none_or(|(a, b)| a != ours || b != theirs);
            ((ours != theirs && !settled) || unrecorded).then_some(*domain)
        })
        .collect()
}

/// A reply that is either the result or `{"outcome":"rejected",…}`.
fn accepted(what: &str, reply: Value) -> Result<Value, ClientError> {
    if reply.get("outcome").and_then(Value::as_str) == Some("rejected") {
        let field = reply.get("field").and_then(Value::as_str).unwrap_or("");
        let reason = reply.get("reason").and_then(Value::as_str).unwrap_or("");
        return Err(ClientError::Config(format!(
            "configuration {what} refused ({field}): {reason}"
        )));
    }
    Ok(reply)
}

impl Client {
    /// `fresh`: the backend reads every domain again instead of answering
    /// from a recent index (an older backend ignores it).
    pub async fn config_sync_manifest(&self, fresh: bool) -> Result<Manifest, ClientError> {
        let query = if fresh { "?fresh=true" } else { "" };
        let raw: RawManifest = self
            .get(&format!("{V2}/operator/config-sync/manifest{query}"))
            .await?;
        Ok(Manifest {
            environment_id: raw.environment_id,
            hashes: raw
                .domains
                .into_iter()
                .filter_map(|(name, digest)| {
                    Some((ConfigSyncDomain::from_wire(&name)?, digest.hash))
                })
                .collect(),
        })
    }

    /// A snapshot (or one page of an itemized domain), as the backend made
    /// it: handed to [`Self::config_sync_apply`] untouched.
    async fn config_sync_export(&self, request: &Value) -> Result<Value, ClientError> {
        let reply: Value = self
            .post(&format!("{V2}/operator/config-sync/export"), request)
            .await?;
        accepted("export", reply)
    }

    async fn config_sync_apply(
        &self,
        snapshot: &Value,
        domains: &[ConfigSyncDomain],
        merge_back: bool,
    ) -> Result<RawReport, ClientError> {
        // The export's own tag is not part of a snapshot.
        let mut snapshot = snapshot.clone();
        if let Some(fields) = snapshot.as_object_mut() {
            fields.remove("outcome");
        }
        let mut body = json!({ "snapshot": snapshot, "domains": domains });
        if merge_back {
            body["merge_back"] = Value::Bool(true);
        }
        let reply: Value = self
            .post(&format!("{V2}/operator/config-sync/apply"), &body)
            .await?;
        serde_json::from_value(accepted("apply", reply)?)
            .map_err(|e| ClientError::Config(format!("configuration apply reply: {e}")))
    }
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

impl Tally {
    /// Another domain's tally folded into this one.
    fn merge(&mut self, other: Tally) {
        self.wrote.extend(other.wrote);
        self.unfinished.extend(other.unfinished);
        let theirs = other.report;
        for said in theirs.skipped {
            if !self.report.skipped.contains(&said) {
                self.report.skipped.push(said);
            }
        }
        for (ours, theirs) in [
            (&mut self.report.warnings, theirs.warnings),
            (&mut self.report.restart_required, theirs.restart_required),
            (&mut self.report.restart_source, theirs.restart_source),
        ] {
            for line in theirs {
                if !ours.contains(&line) {
                    ours.push(line);
                }
            }
        }
    }

    /// `to_target`: the forward leg (restart notes are the target's);
    /// otherwise the second leg, which wrote the source.
    fn add(&mut self, raw: RawReport, to_target: bool) {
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
            if outcome.status == "skipped_with_reason" {
                let said = (domain, outcome.reason.unwrap_or_default());
                if !self.report.skipped.contains(&said) {
                    self.report.skipped.push(said);
                }
            }
            for warning in outcome.warnings {
                if !self.report.warnings.contains(&warning) {
                    self.report.warnings.push(warning);
                }
            }
        }
        let restart = if to_target {
            &mut self.report.restart_required
        } else {
            &mut self.report.restart_source
        };
        for section in raw.restart_required {
            if !restart.contains(&section) {
                restart.push(section);
            }
        }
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

/// The page's cursor: `None` at the end. A cursor that is there and is
/// not text cannot be followed, and is not taken for the end.
fn next_of(snapshot: &Value, domain: ConfigSyncDomain) -> Result<Option<String>, ClientError> {
    match page(snapshot, domain).and_then(|p| p.get("next")) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(next)) => Ok(Some(next.clone())),
        Some(_) => Err(ClientError::Config(
            "configuration sync: a page cursor was not text".into(),
        )),
    }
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

/// The receiving end of a leg: its connection and its installation id.
struct End<'a> {
    client: &'a Client,
    id: &'a str,
}

/// What a leg carries.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Leg {
    /// Content for what the receiver lacks.
    Content,
    /// Keys and hashes only: nothing can be written, and each item both
    /// sides hold alike is recorded by the receiver as agreed.
    Confirm,
}

/// The receiver's whole index of one itemized domain, in pages.
async fn index_of(
    to: &Client,
    domain: ConfigSyncDomain,
    stop: &AtomicBool,
) -> Result<BTreeMap<String, String>, ClientError> {
    let mut have = BTreeMap::new();
    let mut after: Option<String> = None;
    loop {
        live(stop)?;
        let mut request = json!({ "domains": [domain], "index_only": true });
        if let Some(after) = &after {
            request["after"] = Value::String(after.clone());
        }
        let index = to.config_sync_export(&request).await?;
        have.extend(listed(&index, domain));
        match advanced(next_of(&index, domain)?, &after)? {
            Some(next) => after = Some(next),
            None => return Ok(have),
        }
    }
}

/// One itemized domain from `from` to `to`: the sender's pages until there
/// is no next one, each told what the receiver holds (`have`, fetched when
/// not known) in the range it covers. Returns what the sender's pages
/// listed: the sender's index, which names it as the next leg's receiver
/// (that leg writes the other side, not this one). An item a page left
/// out is only sent again, never lost: each apply decides by its stamps.
async fn carry_items(
    (from, to): (&Client, &End<'_>),
    domain: ConfigSyncDomain,
    (merge_back, leg): (bool, Leg),
    have: Option<BTreeMap<String, String>>,
    stop: &AtomicBool,
    tally: &mut Tally,
) -> Result<BTreeMap<String, String>, ClientError> {
    let (to, to_id) = (to.client, to.id);
    let have = match have {
        Some(have) => have,
        None => index_of(to, domain, stop).await?,
    };
    let mut sender = BTreeMap::new();
    let mut after: Option<String> = None;
    loop {
        live(stop)?;
        let (window, until) = have_window(&have, after.as_ref());
        // The sender is told whom the page is for, so each item can say
        // what the two last agreed on.
        let mut request = json!({ "domains": [domain], "have": window, "peer": to_id });
        if leg == Leg::Confirm {
            request["index_only"] = Value::Bool(true);
        }
        if let Some(after) = &after {
            request["after"] = Value::String(after.clone());
        }
        if let Some(until) = &until {
            request["until"] = Value::String(until.clone());
        }
        let snapshot = from.config_sync_export(&request).await?;
        // Checked before the page is applied: a page whose cursor cannot
        // be followed is not half of a pass.
        let next = advanced(next_of(&snapshot, domain)?, &after)?;
        sender.extend(listed(&snapshot, domain));
        live(stop)?;
        tally.add(
            to.config_sync_apply(&snapshot, &[domain], merge_back)
                .await?,
            !merge_back,
        );
        match next {
            Some(next) => after = Some(next),
            None => return Ok(sender),
        }
    }
}

/// One itemized domain both ways, and (for a domain that keeps a base,
/// when something moved) the confirming round.
async fn carry_domain(
    (here, other): (&End<'_>, &End<'_>),
    domain: ConfigSyncDomain,
    stop: &AtomicBool,
) -> Result<Tally, ClientError> {
    let mut tally = Tally::default();
    let tally_ref = &mut tally;
    let (source, target) = (here.client, other.client);
    let ours = carry_items(
        (source, other),
        domain,
        (false, Leg::Content),
        None,
        stop,
        tally_ref,
    )
    .await?;
    let theirs = carry_items(
        (target, here),
        domain,
        (true, Leg::Content),
        Some(ours),
        stop,
        tally_ref,
    )
    .await?;
    // Something moved: one more round, of keys and hashes only, lets each
    // side record what both now hold.
    if domain.keeps_peer_base() && tally_ref.wrote.contains(&domain) {
        let ours = carry_items(
            (source, other),
            domain,
            (false, Leg::Confirm),
            Some(theirs),
            stop,
            tally_ref,
        )
        .await?;
        carry_items(
            (target, here),
            domain,
            (true, Leg::Confirm),
            Some(ours),
            stop,
            tally_ref,
        )
        .await?;
    }
    Ok(tally)
}

/// The cursor to continue from, `None` at the end. A cursor that is there
/// and does not move forward would loop forever or skip pages: the pass
/// fails instead of passing for complete.
fn advanced(next: Option<String>, after: &Option<String>) -> Result<Option<String>, ClientError> {
    match next {
        Some(next) if after.as_ref().is_some_and(|after| next <= *after) => Err(
            ClientError::Config("configuration sync: a page cursor did not advance".into()),
        ),
        next => Ok(next),
    }
}

/// One pass between `source` (the app's own backend) and `target`, both
/// ways. Returns the memo to pass next time. `fresh`: both manifests are
/// read afresh (a pass asked for by hand never sees a stale "Up to date").
pub async fn sync_once(
    source: &Client,
    target: &Client,
    excluded: &BTreeSet<ConfigSyncDomain>,
    mut memo: SyncMemo,
    stop: &AtomicBool,
    fresh: bool,
) -> Result<(SyncOutcome, SyncMemo), ClientError> {
    live(stop)?;
    let (ours, theirs) = tokio::join!(
        source.config_sync_manifest(fresh),
        target.config_sync_manifest(fresh)
    );
    let ours = match ours {
        Ok(manifest) => manifest,
        Err(e) if e.is_not_found() => return Ok((SyncOutcome::Unsupported(Side::Source), memo)),
        Err(e) => return Err(e),
    };
    let theirs = match theirs {
        Ok(manifest) => manifest,
        Err(e) if e.is_not_found() => return Ok((SyncOutcome::Unsupported(Side::Target), memo)),
        Err(e) => return Err(e),
    };
    // The same installation on both ends (a tunnel back to this computer): there
    // is nothing to carry.
    if ours.environment_id == theirs.environment_id {
        return Ok((SyncOutcome::UpToDate, memo));
    }
    let domains = differing(&ours, &theirs, excluded, &memo);
    if domains.is_empty() {
        return Ok((SyncOutcome::UpToDate, memo));
    }
    let (paged, plain): (Vec<_>, Vec<_>) = domains.iter().copied().partition(|d| d.itemized());
    let here = End {
        client: source,
        id: &ours.environment_id,
    };
    let other = End {
        client: target,
        id: &theirs.environment_id,
    };
    let small = async {
        let mut tally = Tally::default();
        if plain.is_empty() {
            return Ok(tally);
        }
        live(stop)?;
        let snapshot = source
            .config_sync_export(&json!({ "domains": plain }))
            .await?;
        live(stop)?;
        tally.add(
            target.config_sync_apply(&snapshot, &plain, false).await?,
            true,
        );
        // The second leg, after the first was applied: what the target
        // changed later comes back.
        live(stop)?;
        let back = target
            .config_sync_export(&json!({ "domains": plain }))
            .await?;
        live(stop)?;
        tally.add(source.config_sync_apply(&back, &plain, true).await?, false);
        Ok::<_, ClientError>(tally)
    };
    // Each itemized domain is its own store on both sides: carried side by
    // side, a few at a time, reported in order.
    let itemized = futures::stream::iter(paged)
        .map(|domain| carry_domain((&here, &other), domain, stop))
        .buffered(PARALLEL_DOMAINS)
        .try_collect::<Vec<_>>();
    let (mut tally, itemized) = tokio::try_join!(small, itemized)?;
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
    let outcome = if tally.report.changed_nothing() {
        SyncOutcome::UpToDate
    } else {
        SyncOutcome::Applied(tally.report)
    };
    Ok((outcome, memo))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(id: &str, hashes: &[(ConfigSyncDomain, &str)]) -> Manifest {
        Manifest {
            environment_id: id.into(),
            hashes: hashes
                .iter()
                .map(|(domain, hash)| (*domain, (*hash).to_string()))
                .collect(),
        }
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
        // A cursor that is not text is an error, not the end.
        let odd = json!({"domains": {"memory": {"next": 7}}});
        assert!(next_of(&odd, ConfigSyncDomain::Memory).is_err());
        let end = json!({"domains": {"memory": {"items": []}}});
        assert_eq!(next_of(&end, ConfigSyncDomain::Memory).expect("end"), None);
        let stale = SyncMemo::from([(Profiles, ("1".to_string(), "8".to_string()))]);
        assert_eq!(
            differing(&ours, &theirs, &BTreeSet::new(), &stale),
            vec![Config, Profiles]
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
    fn a_cursor_that_does_not_advance_fails_the_pass() {
        let at = |key: &str| Some(key.to_string());
        assert_eq!(advanced(None, &at("b")).expect("end"), None);
        assert_eq!(advanced(at("c"), &at("b")).expect("on"), at("c"));
        assert_eq!(advanced(at("a"), &None).expect("first"), at("a"));
        assert!(advanced(at("b"), &at("b")).is_err());
        assert!(advanced(at("a"), &at("b")).is_err());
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
    fn a_stopped_pass_sends_nothing_further() {
        let stop = AtomicBool::new(false);
        assert!(live(&stop).is_ok());
        stop.store(true, Ordering::Relaxed);
        assert!(live(&stop).is_err());
    }

    #[test]
    fn a_rejection_is_an_error_with_its_reason() {
        let error = accepted(
            "apply",
            json!({"outcome": "rejected", "field": "schema_version", "reason": "too new"}),
        )
        .expect_err("rejected");
        assert!(error.to_string().contains("too new"), "{error}");
        assert!(accepted("export", json!({"outcome": "exported"})).is_ok());
    }
}
