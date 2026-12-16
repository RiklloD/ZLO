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
//! Removal travels only for domains where removing is a plain value (a
//! config section, an override, a pin, a provider, a key): there the record
//! keeps a removed item as a dated removal. Elsewhere (profiles, skills,
//! rules files) an item missing here is forgotten and comes back from the
//! other computer.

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
    pub async fn load(
        ctx: &ConfigSyncContext,
        domain: ConfigSyncDomain,
    ) -> Result<Self, ConfigSyncError> {
        let bytes = ctx.notes.read(&["stamps", domain.as_str()]).await?;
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
            self.entries.insert(
                key.clone(),
                Entry {
                    hash: Some(hash.clone()),
                    at,
                    agreed: false,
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
            if removals {
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.at = now.max(entry.at + 1);
                    entry.hash = None;
                    entry.agreed = false;
                }
            } else {
                self.entries.remove(&key);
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
        });
        if !entry.agreed || entry.at < at {
            entry.agreed = true;
            entry.at = entry.at.max(at);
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
            },
        );
        self.dirty = true;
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
        ctx.notes
            .write(&["stamps", self.domain.as_str()], &bytes)
            .await?;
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
}
