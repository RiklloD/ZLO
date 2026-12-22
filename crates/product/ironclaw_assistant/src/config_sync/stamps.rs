//! Change stamps: how both computers write every domain without either
//! side's edits being lost.
//!
//! Each installation keeps, per domain, what every item held when it last
//! looked and when that last changed (`stamps/<domain>` in the sync notes).
//! An item whose content differs from the record changed here: it is
//! stamped then (or with the store's own change time, when it has one).
//! On a difference between the two computers the later stamp wins, on both
//! sides alike, so a pass is idempotent and two carriers running at once
//! settle on the same result. An item is "agreed" once it came from the
//! other computer or was seen to match it; replacing an item that is not
//! agreed replaces an edit made here, and the caller keeps a copy of it.
//!
//! With a main computer (`SyncPrimary`) the later change still wins,
//! except where both sides changed an item since they last agreed: then
//! the main computer's version wins on both sides, and the other's is kept
//! as a copy ([`Authority`]). Each record keeps the stamp of the version
//! last agreed (`base`), which is how a mirror tells "the main computer
//! moved on" from "only I changed it".
//!
//! Removal travels only for domains where removing is a plain value (a
//! config section, an override, a pin, a provider, a key) and for skills:
//! there the record keeps a removed item as a dated removal. A skill's also
//! says which content was removed, and never beats another version of it
//! ([`Ledger::decide_removal`]). Elsewhere (profiles, rules files) an item
//! missing here is forgotten and comes back from the other computer.

use std::collections::{BTreeMap, BTreeSet};

use ironclaw_product_contracts::config_sync::ConfigSyncDomain;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ConfigSyncContext, ConfigSyncError, canonical_json_sha256};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    /// `None`: removed here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hash: Option<String>,
    at: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    agreed: bool,
    /// The stamp of the version last agreed with the other computer, kept
    /// while this one is an edit made here (`None`: never agreed, or a
    /// record from before this was kept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base: Option<i64>,
    /// Removed: the digest of what was removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    was: Option<String>,
}

/// What an item in the record that is not among those held now means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    /// It was removed here: kept as a dated removal, which travels.
    Removed,
    /// Removal does not travel for it: the record forgets it.
    Forgotten,
    /// It is here and could not be listed: the record stays as it was.
    Unlisted,
}

impl Entry {
    /// The stamp last agreed: this one's when it is agreed.
    fn agreed_at(&self) -> Option<i64> {
        if self.agreed {
            Some(self.at)
        } else {
            self.base
        }
    }
}

/// Which side's version wins where both changed an item since they last
/// agreed (the pass's `SyncPrimary`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Authority {
    /// No main computer, or neither side is it: the later change wins.
    #[default]
    Equal,
    /// The other computer is the main one.
    Theirs,
    /// This computer is the main one.
    Ours,
}

/// What to do with one incoming item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Both hold the same.
    Same,
    /// The incoming one is later. `own_edit`: what it replaces was changed
    /// here and never reached the other computer; keep a copy of it.
    Take { own_edit: bool },
    /// This side's is later (the other leg carries it over).
    Keep,
}

/// One domain's record on this installation.
#[derive(Clone)]
pub struct Ledger {
    domain: ConfigSyncDomain,
    authority: Authority,
    entries: BTreeMap<String, Entry>,
    /// No record existed: what is held now predates sync and is stamped
    /// with the store's own time, or as the oldest change.
    fresh: bool,
    dirty: bool,
}

/// The hint for an item that still holds what a new installation starts
/// with (the seeded prompt, the untouched default profile, a default
/// setting): on the first sync with a computer that has real values, the
/// real values win, whatever the clocks and file times say.
pub const STOCK: i64 = -1;

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// An item's digest, as both computers compute it.
pub fn item_hash(domain: ConfigSyncDomain, value: &Value) -> Result<String, ConfigSyncError> {
    canonical_json_sha256(domain, value)
}

/// Every item's digest.
pub fn hashes(
    domain: ConfigSyncDomain,
    items: &BTreeMap<String, Value>,
) -> Result<BTreeMap<String, String>, ConfigSyncError> {
    items
        .iter()
        .map(|(key, value)| Ok((key.clone(), item_hash(domain, value)?)))
        .collect()
}

impl Ledger {
    /// Where the record is. Skills are each person's own, and one missing
    /// here is a removal that travels: the record names whose they are, so
    /// one person's skills are never taken for another's removed ones.
    fn record(ctx: &ConfigSyncContext, domain: ConfigSyncDomain) -> Vec<String> {
        match domain {
            ConfigSyncDomain::Skills => vec![
                "stamps-of".to_string(),
                ctx.caller.tenant_id.as_str().to_string(),
                ctx.caller.user_id.as_str().to_string(),
                domain.as_str().to_string(),
            ],
            _ => vec!["stamps".to_string(), domain.as_str().to_string()],
        }
    }

    pub async fn load(
        ctx: &ConfigSyncContext,
        domain: ConfigSyncDomain,
    ) -> Result<Self, ConfigSyncError> {
        let own = Self::record(ctx, domain);
        let own: Vec<&str> = own.iter().map(String::as_str).collect();
        let bytes = match ctx.notes.read(&own).await? {
            Some(bytes) => Some(bytes),
            // Written before a person's skills had a record of their own.
            None if domain == ConfigSyncDomain::Skills => {
                ctx.notes.read(&["stamps", domain.as_str()]).await?
            }
            None => None,
        };
        let (entries, fresh) = match bytes {
            Some(bytes) => (
                serde_json::from_slice(&bytes)
                    .map_err(|source| ConfigSyncError::Serialization { domain, source })?,
                false,
            ),
            None => (BTreeMap::new(), true),
        };
        Ok(Self {
            domain,
            authority: ctx.authority,
            entries,
            fresh,
            dirty: false,
        })
    }

    /// Load and bring up to date with what is held now (see [`Self::observe`]).
    pub async fn observed(
        ctx: &ConfigSyncContext,
        domain: ConfigSyncDomain,
        held: &BTreeMap<String, String>,
        hints: &BTreeMap<String, i64>,
        removals: bool,
    ) -> Result<Self, ConfigSyncError> {
        let mut ledger = Self::load(ctx, domain).await?;
        ledger.observe(held, hints, removals);
        Ok(ledger)
    }

    /// Record what is held now (item key to digest). `hints`: when the
    /// store itself says an item last changed. `removals`: an item gone
    /// from here is kept as a dated removal that travels; otherwise it is
    /// forgotten.
    pub fn observe(
        &mut self,
        held: &BTreeMap<String, String>,
        hints: &BTreeMap<String, i64>,
        removals: bool,
    ) {
        let missing = if removals {
            Missing::Removed
        } else {
            Missing::Forgotten
        };
        self.observe_each(held, hints, |_| missing);
    }

    /// [`Self::observe`], `missing` saying of each recorded item that is
    /// not held what that means.
    pub fn observe_each(
        &mut self,
        held: &BTreeMap<String, String>,
        hints: &BTreeMap<String, i64>,
        missing: impl Fn(&str) -> Missing,
    ) {
        let now = now_ms();
        for (key, hash) in held {
            let prior = self.entries.get(key);
            if prior.is_some_and(|e| e.hash.as_deref() == Some(hash.as_str())) {
                continue;
            }
            let hint = hints.get(key).map(|at| (*at).min(now));
            let at = match (prior, hint) {
                // What a new installation starts with ([`STOCK`]) is older
                // than anything a person set, on the first look only: put
                // back later, it is a change like any other.
                (None, Some(STOCK)) if self.fresh => STOCK,
                (_, Some(STOCK)) => now,
                (_, Some(at)) => at,
                (None, None) if self.fresh => 0,
                _ => now,
            };
            // A change always comes after what it replaced.
            let at = prior.map_or(at, |e| at.max(e.at + 1));
            let base = prior.and_then(Entry::agreed_at);
            self.entries.insert(
                key.clone(),
                Entry {
                    hash: Some(hash.clone()),
                    at,
                    agreed: false,
                    base,
                    was: None,
                },
            );
            self.dirty = true;
        }
        let gone: Vec<String> = self
            .entries
            .iter()
            .filter(|(key, e)| e.hash.is_some() && !held.contains_key(*key))
            .map(|(key, _)| key.clone())
            .collect();
        for key in gone {
            match missing(&key) {
                Missing::Removed => {
                    if let Some(entry) = self.entries.get_mut(&key) {
                        entry.base = entry.agreed_at();
                        entry.at = now.max(entry.at + 1);
                        entry.was = entry.hash.take();
                        entry.agreed = false;
                    }
                }
                Missing::Forgotten => {
                    self.entries.remove(&key);
                }
                Missing::Unlisted => continue,
            }
            self.dirty = true;
        }
    }

    /// Drop every record whose key matches `stale` (an item this domain no
    /// longer carries), so no dated removal of it is ever sent.
    pub fn forget_where(&mut self, stale: impl Fn(&str) -> bool) {
        let before = self.entries.len();
        self.entries.retain(|key, _| !stale(key));
        if self.entries.len() != before {
            self.dirty = true;
        }
    }

    /// Every item's stamp, removals included: what an export sends.
    pub fn stamps(&self) -> BTreeMap<String, i64> {
        self.entries
            .iter()
            .map(|(k, e)| (k.clone(), e.at))
            .collect()
    }

    pub fn stamp(&self, key: &str) -> Option<i64> {
        self.entries.get(key).map(|e| e.at)
    }

    /// Judge one incoming item: `local` and `incoming` are digests (`None`:
    /// not held, or removed), `at` its stamp on the sender. Records an
    /// agreement; a take is recorded by [`Self::took`] once written.
    pub fn decide(
        &mut self,
        key: &str,
        local: Option<&str>,
        incoming: Option<&str>,
        at: i64,
    ) -> Decision {
        if local == incoming {
            self.agree(key, incoming, at);
            return Decision::Same;
        }
        let own = self.entries.get(key);
        if local.is_none() && own.is_none() {
            return Decision::Take { own_edit: false };
        }
        // Changed (or removed) here since the two last agreed.
        let edited_here = own.is_some_and(|e| !e.agreed);
        if edited_here {
            match self.authority {
                // The main computer keeps its own edit; the mirror, which
                // sees the same, takes it (below).
                Authority::Ours => return Decision::Keep,
                // Only this side changed it since they agreed: it goes to
                // the main computer. The main computer changed it too (or
                // the two never agreed, as on a first sync): its version
                // wins, and this side's edit is kept as a copy.
                Authority::Theirs => {
                    let moved_on = own.and_then(|e| e.base).is_none_or(|base| at > base);
                    return if moved_on {
                        Decision::Take {
                            own_edit: local.is_some(),
                        }
                    } else {
                        Decision::Keep
                    };
                }
                Authority::Equal => {}
            }
        }
        let own_at = own.map_or(0, |e| e.at);
        // Equal stamps: the larger digest wins, the same on both sides.
        if (at, incoming) > (own_at, local) {
            Decision::Take {
                own_edit: local.is_some() && !own.is_some_and(|e| e.agreed),
            }
        } else {
            Decision::Keep
        }
    }

    fn agree(&mut self, key: &str, hash: Option<&str>, at: i64) {
        let entry = self.entries.entry(key.to_string()).or_insert(Entry {
            hash: hash.map(str::to_string),
            at,
            agreed: false,
            base: None,
            was: None,
        });
        if !entry.agreed || entry.at < at {
            entry.agreed = true;
            entry.at = entry.at.max(at);
            entry.base = None;
            self.dirty = true;
        }
    }

    /// The incoming item (digest `hash`, `None` for a removal) was written.
    pub fn took(&mut self, key: &str, hash: Option<&str>, at: i64) {
        self.entries.insert(
            key.to_string(),
            Entry {
                hash: hash.map(str::to_string),
                at,
                agreed: true,
                base: None,
                was: None,
            },
        );
        self.dirty = true;
    }

    /// The items removed here, as far as the record goes back.
    pub fn removed(&self) -> impl Iterator<Item = &str> {
        self.entries
            .iter()
            .filter(|(_, e)| e.hash.is_none())
            .map(|(key, _)| key.as_str())
    }

    /// The digest of what was removed under `key`.
    pub fn removed_content(&self, key: &str) -> Option<&str> {
        self.entries.get(key)?.was.as_deref()
    }

    /// Judge one incoming removal of `key`, which had the content `was` on
    /// the sender and went at `at`. It is taken only from a computer that
    /// still holds exactly that content and did not put it there since. Any
    /// other version here outlives it, and goes back to the sender, unless
    /// the sender is the main computer.
    pub fn decide_removal(
        &mut self,
        key: &str,
        local: Option<&str>,
        was: Option<&str>,
        at: i64,
    ) -> Decision {
        let Some(local) = local else {
            self.agree(key, None, at);
            if let Some(entry) = self.entries.get_mut(key)
                && entry.hash.is_none()
                && entry.was.is_none()
            {
                entry.was = was.map(str::to_string);
            }
            return Decision::Same;
        };
        let own_at = self.entries.get(key).map_or(0, |e| e.at);
        if was == Some(local) {
            return if at > own_at {
                Decision::Take { own_edit: false }
            } else {
                Decision::Keep
            };
        }
        if self.authority == Authority::Theirs {
            return Decision::Take { own_edit: true };
        }
        if let Some(entry) = self.entries.get_mut(key)
            && entry.at <= at
        {
            entry.base = entry.agreed_at();
            entry.at = at.saturating_add(1);
            entry.agreed = false;
            self.dirty = true;
        }
        Decision::Keep
    }

    /// The incoming removal of `key` was carried out; `was`: what it held.
    pub fn took_removal(&mut self, key: &str, was: &str, at: i64) {
        self.took(key, None, at);
        if let Some(entry) = self.entries.get_mut(key) {
            entry.was = Some(was.to_string());
        }
    }

    /// The receiver could not take `key` after all (it keeps its own for a
    /// reason of its own): the record goes back to what `prior` said, so
    /// what stayed is not taken for a new edit here.
    pub fn restore(&mut self, prior: &Ledger, key: &str) {
        match prior.entries.get(key) {
            Some(entry) => self.entries.insert(key.to_string(), entry.clone()),
            None => self.entries.remove(key),
        };
        self.dirty = true;
    }

    pub async fn save(&mut self, ctx: &ConfigSyncContext) -> Result<(), ConfigSyncError> {
        // A first look is written even when empty: what appears after it
        // is a change, not something that predates sync.
        if !self.dirty && !self.fresh {
            return Ok(());
        }
        let bytes =
            serde_json::to_vec(&self.entries).map_err(|source| ConfigSyncError::Serialization {
                domain: self.domain,
                source,
            })?;
        let own = Self::record(ctx, self.domain);
        let own: Vec<&str> = own.iter().map(String::as_str).collect();
        ctx.notes.write(&own, &bytes).await?;
        self.dirty = false;
        self.fresh = false;
        Ok(())
    }
}

/// What a merge of a plain-valued domain decided.
#[derive(Debug, Default)]
pub struct Merge {
    /// Item key to its new value; `None` removes it.
    pub changes: BTreeMap<String, Option<Value>>,
    /// Edits made here that lost to a later one there: copy before writing.
    pub replaced: Vec<(String, Value)>,
}

/// Judge every incoming item of a plain-valued domain against `local`.
/// The ledger must have observed `local`. A key in `stamps` with no item
/// is a removal on the sender.
pub fn merge(
    ledger: &mut Ledger,
    local: &BTreeMap<String, Value>,
    incoming: &BTreeMap<String, Value>,
    stamps: &BTreeMap<String, i64>,
) -> Result<Merge, ConfigSyncError> {
    let domain = ledger.domain;
    let keys: BTreeSet<&String> = incoming.keys().chain(stamps.keys()).collect();
    let mut out = Merge::default();
    for key in keys {
        let theirs = incoming.get(key);
        let ours = local.get(key);
        let their_hash = theirs.map(|v| item_hash(domain, v)).transpose()?;
        let our_hash = ours.map(|v| item_hash(domain, v)).transpose()?;
        let at = stamps.get(key).copied().unwrap_or(0);
        match ledger.decide(key, our_hash.as_deref(), their_hash.as_deref(), at) {
            Decision::Same | Decision::Keep => {}
            Decision::Take { own_edit } => {
                if own_edit && let Some(ours) = ours {
                    out.replaced.push((key.clone(), ours.clone()));
                }
                ledger.took(key, their_hash.as_deref(), at);
                out.changes.insert(key.clone(), theirs.cloned());
            }
        }
    }
    Ok(out)
}

/// Keep copies of edits made here that a later change replaces, under
/// `sync-conflicts/<domain>/<key digest>/<value digest>` in the sync notes
/// (create-only: the same value is kept once).
pub async fn keep_replaced(
    ctx: &ConfigSyncContext,
    domain: ConfigSyncDomain,
    replaced: &[(String, Value)],
) -> Result<(), ConfigSyncError> {
    for (key, value) in replaced {
        let short = |text: &str| -> String {
            super::items::sha256(text.as_bytes())
                .trim_start_matches("sha256:")
                .chars()
                .take(16)
                .collect()
        };
        let body = serde_json::json!({ "key": key, "value": value, "replaced_at": now_ms() });
        let bytes = serde_json::to_vec(&body)
            .map_err(|source| ConfigSyncError::Serialization { domain, source })?;
        let value_text = serde_json::to_string(value)
            .map_err(|source| ConfigSyncError::Serialization { domain, source })?;
        ctx.notes
            .create(
                &[
                    "sync-conflicts",
                    domain.as_str(),
                    &short(key),
                    &short(&value_text),
                ],
                &bytes,
            )
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger() -> Ledger {
        Ledger {
            domain: ConfigSyncDomain::Config,
            authority: Authority::Equal,
            entries: BTreeMap::new(),
            fresh: true,
            dirty: false,
        }
    }

    fn held(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn a_removal_takes_only_the_very_content_that_was_removed() {
        let here = |at: i64, authority: Authority| {
            let mut ledger = ledger();
            ledger.authority = authority;
            ledger.took("x", Some("one"), at);
            ledger
        };
        let take = Decision::Take { own_edit: false };
        for authority in [Authority::Equal, Authority::Ours, Authority::Theirs] {
            // The same content, removed there later than it came here.
            let mut held = here(10, authority);
            assert_eq!(held.decide_removal("x", Some("one"), Some("one"), 20), take);
            held.took_removal("x", "one", 20);
            assert_eq!(held.removed().collect::<Vec<_>>(), ["x"]);
            assert_eq!(held.removed_content("x"), Some("one"));
            // Put here again since: that removal is over.
            let mut again = here(30, authority);
            let judged = again.decide_removal("x", Some("one"), Some("one"), 20);
            assert_eq!(judged, Decision::Keep);
            // Not here at all: the removal is noted, to be passed on.
            let mut never = ledger();
            never.authority = authority;
            let judged = never.decide_removal("x", None, Some("one"), 20);
            assert_eq!(judged, Decision::Same);
            assert_eq!(never.removed_content("x"), Some("one"));
        }
        // Another version here outlives it and is now the later change; so
        // does one whose sender cannot say what it removed.
        for was in [Some("one"), None] {
            let mut edited = here(10, Authority::Equal);
            let judged = edited.decide_removal("x", Some("two"), was, 20);
            assert_eq!(judged, Decision::Keep);
            assert_eq!(edited.stamp("x"), Some(21));
        }
        // The main computer's removal wins over an edit here, which is kept
        // as a copy; an edit on the main computer outlives a mirror's.
        let judged = here(10, Authority::Theirs).decide_removal("x", Some("two"), Some("one"), 20);
        assert_eq!(judged, Decision::Take { own_edit: true });
        let judged = here(10, Authority::Ours).decide_removal("x", Some("two"), Some("one"), 20);
        assert_eq!(judged, Decision::Keep);
    }

    #[test]
    fn a_new_installations_stock_value_loses_the_first_sync_to_a_real_one() {
        // The Mac: an old, customised value. The new computer: the stock
        // value, written minutes ago.
        let mut mac = ledger();
        let mut new = ledger();
        mac.observe(
            &held(&[("x", "mine")]),
            &BTreeMap::from([("x".into(), 1_000)]),
            false,
        );
        new.observe(
            &held(&[("x", "stock")]),
            &BTreeMap::from([("x".into(), STOCK)]),
            false,
        );
        let (mac_at, new_at) = (mac.stamp("x").unwrap(), new.stamp("x").unwrap());
        assert_eq!(
            new.decide("x", Some("stock"), Some("mine"), mac_at),
            Decision::Take { own_edit: true }
        );
        assert_eq!(
            mac.decide("x", Some("mine"), Some("stock"), new_at),
            Decision::Keep
        );
        // An untimed real value (stamp 0) wins too, whatever the digests.
        let mut untimed = ledger();
        untimed.observe(&held(&[("x", "a")]), &BTreeMap::new(), false);
        assert_eq!(
            untimed.decide("x", Some("a"), Some("zzz"), STOCK),
            Decision::Keep
        );
        // Put back to stock later: a change dated now, which travels.
        new.took("x", Some("mine"), mac_at);
        new.fresh = false;
        new.observe(
            &held(&[("x", "stock")]),
            &BTreeMap::from([("x".into(), STOCK)]),
            false,
        );
        assert!(new.stamp("x").unwrap() > mac_at);
    }

    #[test]
    fn a_later_edit_wins_on_both_sides_and_only_an_unshared_edit_is_kept_as_a_copy() {
        // Both sides start with `x` = a (predating sync: stamp 0).
        let (mut here, mut there) = (ledger(), ledger());
        here.observe(&held(&[("x", "a")]), &BTreeMap::new(), false);
        there.observe(&held(&[("x", "a")]), &BTreeMap::new(), false);
        here.fresh = false;
        there.fresh = false;
        // Edited here to b, then there to c (later).
        here.observe(&held(&[("x", "b")]), &BTreeMap::new(), false);
        std::thread::sleep(std::time::Duration::from_millis(3));
        there.observe(&held(&[("x", "c")]), &BTreeMap::new(), false);
        let (b_at, c_at) = (here.stamp("x").unwrap_or(0), there.stamp("x").unwrap_or(0));
        assert!(c_at > b_at);
        // Here's b reaches there: kept there (c is later).
        assert_eq!(
            there.decide("x", Some("c"), Some("b"), b_at),
            Decision::Keep
        );
        // There's c reaches here: taken, and b (never shared) is a conflict.
        assert_eq!(
            here.decide("x", Some("b"), Some("c"), c_at),
            Decision::Take { own_edit: true }
        );
        here.took("x", Some("c"), c_at);
        // Again: nothing moves.
        assert_eq!(here.decide("x", Some("c"), Some("c"), c_at), Decision::Same);
        assert_eq!(
            there.decide("x", Some("c"), Some("c"), c_at),
            Decision::Same
        );
        // A later edit over an agreed value replaces nothing of this side's.
        assert_eq!(
            there.decide("x", Some("c"), Some("d"), c_at + 10),
            Decision::Take { own_edit: false }
        );
    }

    #[test]
    fn a_removal_travels_only_where_removals_are_kept() {
        let mut here = ledger();
        here.observe(&held(&[("x", "a"), ("y", "b")]), &BTreeMap::new(), true);
        here.fresh = false;
        here.observe(&held(&[("y", "b")]), &BTreeMap::new(), true);
        let removed_at = here.stamp("x").expect("kept as a removal");
        assert!(removed_at > 0);
        // The other side still holds x from before: the removal is later.
        let mut there = ledger();
        there.observe(&held(&[("x", "a")]), &BTreeMap::new(), true);
        assert_eq!(
            there.decide("x", Some("a"), None, removed_at),
            Decision::Take { own_edit: true }
        );
        // Without removals the item is forgotten, and comes back.
        let mut other = ledger();
        other.observe(&held(&[("x", "a")]), &BTreeMap::new(), false);
        other.observe(&held(&[]), &BTreeMap::new(), false);
        assert_eq!(other.stamp("x"), None);
        assert_eq!(
            other.decide("x", None, Some("a"), 0),
            Decision::Take { own_edit: false }
        );
    }

    #[test]
    fn equal_stamps_settle_the_same_way_on_both_sides() {
        let (mut a, mut b) = (ledger(), ledger());
        a.observe(&held(&[("x", "h1")]), &BTreeMap::new(), false);
        b.observe(&held(&[("x", "h2")]), &BTreeMap::new(), false);
        // Both predate sync (stamp 0): the larger digest wins everywhere.
        assert_eq!(
            a.decide("x", Some("h1"), Some("h2"), 0),
            Decision::Take { own_edit: true }
        );
        assert_eq!(b.decide("x", Some("h2"), Some("h1"), 0), Decision::Keep);
    }

    /// The main computer and a mirror, both holding `x` = a, agreed.
    fn agreed_pair() -> (Ledger, Ledger) {
        let (mut main, mut mirror) = (ledger(), ledger());
        main.authority = Authority::Ours;
        mirror.authority = Authority::Theirs;
        for side in [&mut main, &mut mirror] {
            side.observe(&held(&[("x", "a")]), &BTreeMap::new(), false);
            side.fresh = false;
            assert_eq!(side.decide("x", Some("a"), Some("a"), 0), Decision::Same);
        }
        (main, mirror)
    }

    fn tick() {
        std::thread::sleep(std::time::Duration::from_millis(3));
    }

    #[test]
    fn where_both_changed_an_item_the_main_computers_version_wins_on_both_sides() {
        let (mut main, mut mirror) = agreed_pair();
        main.observe(&held(&[("x", "m")]), &BTreeMap::new(), false);
        tick();
        // The mirror's edit is the later one: by time alone it would win.
        mirror.observe(&held(&[("x", "r")]), &BTreeMap::new(), false);
        let (m_at, r_at) = (main.stamp("x").unwrap(), mirror.stamp("x").unwrap());
        assert!(r_at > m_at);
        assert_eq!(main.decide("x", Some("m"), Some("r"), r_at), Decision::Keep);
        assert_eq!(
            mirror.decide("x", Some("r"), Some("m"), m_at),
            Decision::Take { own_edit: true }
        );
        mirror.took("x", Some("m"), m_at);
        assert_eq!(main.decide("x", Some("m"), Some("m"), m_at), Decision::Same);
        assert_eq!(
            mirror.decide("x", Some("m"), Some("m"), m_at),
            Decision::Same
        );
    }

    #[test]
    fn an_edit_made_only_on_a_mirror_still_reaches_the_main_computer() {
        let (mut main, mut mirror) = agreed_pair();
        mirror.observe(&held(&[("x", "r")]), &BTreeMap::new(), false);
        let r_at = mirror.stamp("x").unwrap();
        let a_at = main.stamp("x").unwrap();
        // The main computer has not moved on: the mirror keeps its edit…
        assert_eq!(
            mirror.decide("x", Some("r"), Some("a"), a_at),
            Decision::Keep
        );
        // …and the main computer takes it.
        assert_eq!(
            main.decide("x", Some("a"), Some("r"), r_at),
            Decision::Take { own_edit: false }
        );
        // An edit made only on the main computer reaches the mirror.
        let (mut main, mut mirror) = agreed_pair();
        main.observe(&held(&[("x", "m")]), &BTreeMap::new(), false);
        let m_at = main.stamp("x").unwrap();
        assert_eq!(
            mirror.decide("x", Some("a"), Some("m"), m_at),
            Decision::Take { own_edit: false }
        );
    }

    #[test]
    fn a_mirrors_edit_based_on_an_older_version_loses_even_after_the_main_computer_agreed_with_another()
     {
        let (mut main, mut mirror) = agreed_pair();
        main.observe(&held(&[("x", "m")]), &BTreeMap::new(), false);
        let m_at = main.stamp("x").unwrap();
        // A third computer took m: the main computer's record is agreed now.
        assert_eq!(main.decide("x", Some("m"), Some("m"), m_at), Decision::Same);
        tick();
        mirror.observe(&held(&[("x", "r")]), &BTreeMap::new(), false);
        // The mirror's edit was made over `a`, before it saw m.
        assert_eq!(
            mirror.decide("x", Some("r"), Some("m"), m_at),
            Decision::Take { own_edit: true }
        );
    }

    #[test]
    fn a_new_mirror_takes_the_main_computers_items_and_sends_up_only_its_own_new_ones() {
        let mut main = ledger();
        main.authority = Authority::Ours;
        main.observe(
            &held(&[("x", "old")]),
            &BTreeMap::from([("x".into(), 5)]),
            false,
        );
        let mut mirror = ledger();
        mirror.authority = Authority::Theirs;
        // Edited on the new computer before pairing, after the main's.
        mirror.observe(
            &held(&[("x", "mine"), ("y", "only-here")]),
            &BTreeMap::from([("x".into(), 9), ("y".into(), 9)]),
            false,
        );
        assert_eq!(
            mirror.decide("x", Some("mine"), Some("old"), 5),
            Decision::Take { own_edit: true }
        );
        assert_eq!(
            main.decide("x", Some("old"), Some("mine"), 9),
            Decision::Keep
        );
        // What only the mirror has goes to the main computer.
        assert_eq!(
            main.decide("y", None, Some("only-here"), 9),
            Decision::Take { own_edit: false }
        );
    }

    #[test]
    fn a_removal_on_the_main_computer_wins_over_a_mirrors_edit() {
        let (mut main, mut mirror) = agreed_pair();
        main.observe(&held(&[]), &BTreeMap::new(), true);
        let gone_at = main.stamp("x").unwrap();
        tick();
        mirror.observe(&held(&[("x", "r")]), &BTreeMap::new(), true);
        assert_eq!(
            mirror.decide("x", Some("r"), None, gone_at),
            Decision::Take { own_edit: true }
        );
        let r_at = mirror.stamp("x").unwrap();
        assert_eq!(main.decide("x", None, Some("r"), r_at), Decision::Keep);
    }
}
