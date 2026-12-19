//! The inbox read model: one join of the stores per caller (`T`, the rows
//! and profiles `inbox.list` answers from), kept until something says it
//! changed. What only this process or the disk knows (a title being
//! written, a profile folder's branch and logo) is not in it: the reader
//! adds that on every read.
//!
//! A snapshot is served again only while all of these hold:
//!
//! - no inbox hint was published since its build began
//!   ([`InboxHintBus::revision`]: runs starting and ending, marks, titles,
//!   imports, notifications);
//! - its owner was not [`InboxCache::invalidate`]d since (every command the
//!   owner sends through the orchestrating surface does that);
//! - no snooze in it has come due (the list classifies against the clock);
//! - it is younger than [`MAX_AGE`], which bounds what a change nobody
//!   announced (a branch checked out in a terminal, an engine tick) can cost.
//!
//! Rebuilds are single-flight per caller: readers that arrive during a
//! build wait for it and share its answer when it is still current for
//! them, so a burst of refreshes is one scan of the stores, not one each.
//! The cache holds nothing the stores do not: dropping it loses no data.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use ironclaw_host_api::ids::{AgentId, ProjectId, TenantId, UserId};
use ironclaw_orchestrator::model::{Millis, now_ms};
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_product_contracts::surface::{ProductSurfaceCaller, ProductSurfaceError};
use tokio::time::Instant;

use crate::inbox_hints::InboxHintBus;

/// The longest a snapshot is served with no invalidation at all.
const MAX_AGE: Duration = Duration::from_secs(1);

/// A fresh join, and the earliest time its classification changes by the
/// clock alone (the next snooze to come due).
pub(super) struct Built<T> {
    pub joined: T,
    pub wakes_at: Option<Millis>,
}

/// What was current when a build began: the slot's epoch and the hint
/// bus's revision. A snapshot is stale as soon as either has moved on.
type Stamp = (u64, u64);

struct Snapshot<T> {
    joined: Arc<T>,
    stamp: Stamp,
    built_at: Instant,
    wakes_at: Option<Millis>,
}

impl<T> Snapshot<T> {
    fn current(&self, stamp: Stamp) -> bool {
        self.stamp == stamp
            && self.built_at.elapsed() < MAX_AGE
            && self.wakes_at.is_none_or(|at| now_ms() < at)
    }
}

struct Slot<T> {
    /// Bumped by [`InboxCache::invalidate`].
    epoch: AtomicU64,
    /// Held across a rebuild: that is the single flight. It guards a read
    /// model only, never a write to a store.
    snapshot: tokio::sync::Mutex<Option<Snapshot<T>>>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            snapshot: tokio::sync::Mutex::new(None),
        }
    }
}

/// Whose list a slot holds: the session and automation reads are scoped to
/// the whole caller, not only to its user.
#[derive(Clone, PartialEq, Eq, Hash)]
struct SlotKey {
    tenant_id: TenantId,
    user_id: UserId,
    agent_id: Option<AgentId>,
    project_id: Option<ProjectId>,
    operator_config: bool,
}

impl From<&ProductSurfaceCaller> for SlotKey {
    fn from(caller: &ProductSurfaceCaller) -> Self {
        Self {
            tenant_id: caller.tenant_id.clone(),
            user_id: caller.user_id.clone(),
            agent_id: caller.agent_id.clone(),
            project_id: caller.project_id.clone(),
            operator_config: caller.operator_config,
        }
    }
}

fn owner_of(caller: &ProductSurfaceCaller) -> ProfileOwner {
    ProfileOwner {
        tenant_id: caller.tenant_id.clone(),
        user_id: caller.user_id.clone(),
    }
}

pub(super) struct InboxCache<T> {
    slots: StdMutex<HashMap<SlotKey, Arc<Slot<T>>>>,
}

impl<T> Default for InboxCache<T> {
    fn default() -> Self {
        Self {
            slots: StdMutex::default(),
        }
    }
}

impl<T> InboxCache<T> {
    fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<SlotKey, Arc<Slot<T>>>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Drop every snapshot of `owner`'s inbox: the next read rebuilds, and
    /// so does a read already waiting on a build that began before this.
    pub(super) fn invalidate(&self, owner: &ProfileOwner) {
        for (key, slot) in self.slots().iter() {
            if key.tenant_id == owner.tenant_id && key.user_id == owner.user_id {
                slot.epoch.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    /// [`Self::invalidate`] when the returned guard drops: held across a
    /// command, it covers every way the command ends (cancellation too).
    pub(super) fn invalidate_when_done(
        &self,
        caller: &ProductSurfaceCaller,
    ) -> InvalidateOnDrop<'_, T> {
        InvalidateOnDrop {
            cache: self,
            owner: owner_of(caller),
        }
    }

    /// `caller`'s join: the snapshot when it is current, else `build`'s
    /// answer, which becomes the snapshot. A failed build caches nothing.
    pub(super) async fn get_or_build<F, Fut>(
        &self,
        caller: &ProductSurfaceCaller,
        hints: &InboxHintBus,
        build: F,
    ) -> Result<Arc<T>, ProductSurfaceError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Built<T>, ProductSurfaceError>>,
    {
        let slot = Arc::clone(self.slots().entry(SlotKey::from(caller)).or_default());
        let mut held = slot.snapshot.lock().await;
        // Read before the build reads the stores: a change that lands while
        // it runs moves the stamp on and the result is not served again.
        let stamp = (slot.epoch.load(Ordering::SeqCst), hints.revision());
        if let Some(snapshot) = held.as_ref().filter(|s| s.current(stamp)) {
            return Ok(Arc::clone(&snapshot.joined));
        }
        *held = None;
        let built = build().await?;
        let joined = Arc::new(built.joined);
        *held = Some(Snapshot {
            joined: Arc::clone(&joined),
            stamp,
            built_at: Instant::now(),
            wakes_at: built.wakes_at,
        });
        Ok(joined)
    }
}

pub(super) struct InvalidateOnDrop<'a, T> {
    cache: &'a InboxCache<T>,
    owner: ProfileOwner,
}

impl<T> Drop for InvalidateOnDrop<'_, T> {
    fn drop(&mut self) {
        self.cache.invalidate(&self.owner);
    }
}

#[cfg(test)]
#[path = "inbox_cache_tests.rs"]
mod tests;
