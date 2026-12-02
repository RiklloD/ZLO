use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

use async_trait::async_trait;
use ironclaw_event_projections::ProjectionScope;
use ironclaw_host_api::turn::TurnActor;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::{
    error::ProjectionStreamError,
    keys::{ScopeAdmissionKey, scope_key},
    types::{ProductProjectionEnvelope, ProjectionTarget, ProjectionViewClass},
};

#[async_trait]
pub trait ProjectionUpdateSource: Send + Sync {
    async fn subscribe(
        &self,
        request: ProjectionLiveUpdateRequest,
    ) -> Result<broadcast::Receiver<Arc<ProductProjectionEnvelope>>, ProjectionStreamError>;

    async fn replay_after(
        &self,
        _request: ProjectionLiveUpdateRequest,
        _after: Option<ironclaw_event_projections::ProjectionCursor>,
        _limit: usize,
    ) -> Result<Vec<Arc<ProductProjectionEnvelope>>, ProjectionStreamError> {
        Ok(Vec::new())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionLiveUpdateRequest {
    pub actor: TurnActor,
    pub scope: ProjectionScope,
    pub view: ProjectionViewClass,
    pub target: ProjectionTarget,
}

/// Most scopes (threads) whose replay tail is kept in memory. The replay
/// buffer is a reconnect cache over the durable projection, so evicting the
/// least recently published scope only makes a late reconnect fall back to
/// the durable read; without the bound every thread ever streamed stayed
/// resident for the life of the process.
const DEFAULT_MAX_REPLAY_SCOPES: usize = 256;

pub struct InMemoryProjectionUpdateSource {
    capacity: usize,
    max_replay_scopes: usize,
    senders: Mutex<HashMap<ScopeAdmissionKey, broadcast::Sender<Arc<ProductProjectionEnvelope>>>>,
    replay: Mutex<ReplayScopes>,
}

impl InMemoryProjectionUpdateSource {
    pub fn new(capacity: usize) -> Self {
        Self::with_max_replay_scopes(capacity, DEFAULT_MAX_REPLAY_SCOPES)
    }

    /// [`Self::new`] keeping at most `max_replay_scopes` scopes' replay tails
    /// (least recently published evicted first).
    pub fn with_max_replay_scopes(capacity: usize, max_replay_scopes: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            max_replay_scopes: max_replay_scopes.max(1),
            senders: Mutex::new(HashMap::new()),
            replay: Mutex::new(ReplayScopes::default()),
        }
    }

    /// Scopes whose replay tail is currently held.
    pub fn replay_scope_count(&self) -> usize {
        self.replay.lock().buffers.len()
    }

    pub fn publish(
        &self,
        envelope: ProductProjectionEnvelope,
    ) -> Result<usize, ProjectionStreamError> {
        self.publish_shared(Arc::new(envelope))
    }

    pub fn publish_shared(
        &self,
        envelope: Arc<ProductProjectionEnvelope>,
    ) -> Result<usize, ProjectionStreamError> {
        let key = live_update_key_for_envelope(envelope.as_ref())?;
        self.remember(&key, Arc::clone(&envelope))?;
        // Only this key's sender is looked at: a full-map prune on every
        // publish made each event O(open scopes) under the lock. Inactive
        // senders are dropped here (send failure) and on subscribe.
        let sender = self
            .senders
            .lock()
            .get(&key)
            .cloned()
            .ok_or(ProjectionStreamError::Source)?;
        match sender.send(envelope) {
            Ok(count) => Ok(count),
            Err(_) => {
                self.remove_inactive_sender(&key);
                Err(ProjectionStreamError::Source)
            }
        }
    }

    fn remember(
        &self,
        key: &ScopeAdmissionKey,
        envelope: Arc<ProductProjectionEnvelope>,
    ) -> Result<(), ProjectionStreamError> {
        self.replay
            .lock()
            .push(key, envelope, self.capacity, self.max_replay_scopes);
        Ok(())
    }

    fn remove_inactive_sender(&self, key: &ScopeAdmissionKey) {
        let mut senders = self.senders.lock();
        if senders
            .get(key)
            .is_some_and(|sender| sender.receiver_count() == 0)
        {
            senders.remove(key);
        }
    }
}

#[async_trait]
impl ProjectionUpdateSource for InMemoryProjectionUpdateSource {
    async fn subscribe(
        &self,
        request: ProjectionLiveUpdateRequest,
    ) -> Result<broadcast::Receiver<Arc<ProductProjectionEnvelope>>, ProjectionStreamError> {
        let key = scope_key(&request.scope, &request.target);
        let mut senders = self.senders.lock();
        prune_inactive_senders(&mut senders);
        let sender = senders.entry(key).or_insert_with(|| {
            let (sender, _) = broadcast::channel(self.capacity);
            sender
        });
        Ok(sender.subscribe())
    }

    async fn replay_after(
        &self,
        request: ProjectionLiveUpdateRequest,
        after: Option<ironclaw_event_projections::ProjectionCursor>,
        limit: usize,
    ) -> Result<Vec<Arc<ProductProjectionEnvelope>>, ProjectionStreamError> {
        let key = scope_key(&request.scope, &request.target);
        let replay = self.replay.lock();
        let Some(buffer) = replay.buffers.get(&key) else {
            return Ok(Vec::new());
        };
        buffer.replay_after(after, limit)
    }
}

/// Per-scope replay tails, bounded by scope count with LRU-by-publish
/// eviction.
#[derive(Default)]
struct ReplayScopes {
    buffers: HashMap<ScopeAdmissionKey, InMemoryProjectionReplayBuffer>,
    /// Monotonic publish counter; each buffer remembers its last value.
    clock: u64,
}

impl ReplayScopes {
    fn push(
        &mut self,
        key: &ScopeAdmissionKey,
        envelope: Arc<ProductProjectionEnvelope>,
        capacity: usize,
        max_scopes: usize,
    ) {
        self.clock = self.clock.wrapping_add(1);
        let clock = self.clock;
        if !self.buffers.contains_key(key) {
            // Eviction scans only when a new scope arrives at the bound.
            while self.buffers.len() >= max_scopes {
                let Some(oldest) = self
                    .buffers
                    .iter()
                    .min_by_key(|(_, buffer)| buffer.last_published)
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                self.buffers.remove(&oldest);
            }
        }
        let buffer = self
            .buffers
            .entry(key.clone())
            .or_insert_with(|| InMemoryProjectionReplayBuffer::new(capacity));
        buffer.last_published = clock;
        buffer.push(envelope);
    }
}

struct InMemoryProjectionReplayBuffer {
    capacity: usize,
    entries: VecDeque<Arc<ProductProjectionEnvelope>>,
    last_published: u64,
}

impl InMemoryProjectionReplayBuffer {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: VecDeque::new(),
            last_published: 0,
        }
    }

    fn push(&mut self, envelope: Arc<ProductProjectionEnvelope>) {
        self.entries.push_back(envelope);
        while self.entries.len() > self.capacity {
            self.entries.pop_front();
        }
    }

    fn replay_after(
        &self,
        after: Option<ironclaw_event_projections::ProjectionCursor>,
        limit: usize,
    ) -> Result<Vec<Arc<ProductProjectionEnvelope>>, ProjectionStreamError> {
        Ok(self
            .entries
            .iter()
            .filter(|entry| {
                after.as_ref().is_none_or(|after| {
                    entry.scope() == &after.scope && entry.cursor().runtime > after.runtime
                })
            })
            .take(limit)
            .cloned()
            .collect())
    }
}

fn live_update_key_for_envelope(
    envelope: &ProductProjectionEnvelope,
) -> Result<ScopeAdmissionKey, ProjectionStreamError> {
    let scope = envelope.scope();
    let thread_id =
        scope
            .read_scope
            .thread_id
            .clone()
            .ok_or(ProjectionStreamError::InvalidRequest {
                reason: "projection live update is missing thread target",
            })?;
    let target = match envelope {
        ProductProjectionEnvelope::DeliveryStatus(_) => {
            ProjectionTarget::DeliveryStatus { thread_id }
        }
        ProductProjectionEnvelope::ThreadSnapshot(_)
        | ProductProjectionEnvelope::ThreadUpdates(_)
        | ProductProjectionEnvelope::ThreadLiveUpdate(_)
        | ProductProjectionEnvelope::Debug(_) => ProjectionTarget::Thread { thread_id },
    };
    Ok(scope_key(scope, &target))
}

fn prune_inactive_senders(
    senders: &mut HashMap<ScopeAdmissionKey, broadcast::Sender<Arc<ProductProjectionEnvelope>>>,
) {
    senders.retain(|_, sender| sender.receiver_count() > 0);
}
