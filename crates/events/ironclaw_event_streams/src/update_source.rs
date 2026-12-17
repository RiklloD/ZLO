use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

use async_trait::async_trait;
use ironclaw_event_projections::{EventCursor, ProjectionCursor, ProjectionScope};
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

    /// One page of retained envelopes after `after`, with explicit
    /// completeness. Envelopes of one scope are published in increasing
    /// cursor order, so a caller pages by passing the last returned
    /// envelope's cursor as the next `after`.
    ///
    /// The default is a source that retains nothing to replay.
    async fn replay_after(
        &self,
        _request: ProjectionLiveUpdateRequest,
        _after: Option<ProjectionCursor>,
        _limit: usize,
    ) -> Result<ProjectionReplayPage, ProjectionStreamError> {
        Ok(ProjectionReplayPage::complete(Vec::new()))
    }
}

/// Whether a replay page is everything the source holds after the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionReplayOutcome {
    /// Every retained envelope after the cursor is in the page, with no gap.
    Complete,
    /// The page hit `limit`; more retained envelopes follow its last cursor.
    MoreAvailable,
    /// Reconstructible envelopes after the cursor are no longer retained, so
    /// the page is empty and the caller must reload a durable baseline
    /// instead of treating the retained tail as contiguous.
    /// `earliest_available` is the oldest cursor still retained, when any is.
    RebaseRequired {
        earliest_available: Option<ProjectionCursor>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionReplayPage {
    pub envelopes: Vec<Arc<ProductProjectionEnvelope>>,
    pub outcome: ProjectionReplayOutcome,
}

impl ProjectionReplayPage {
    pub fn complete(envelopes: Vec<Arc<ProductProjectionEnvelope>>) -> Self {
        Self {
            envelopes,
            outcome: ProjectionReplayOutcome::Complete,
        }
    }

    fn rebase_required(earliest_available: Option<ProjectionCursor>) -> Self {
        Self {
            envelopes: Vec::new(),
            outcome: ProjectionReplayOutcome::RebaseRequired { earliest_available },
        }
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
        after: Option<ProjectionCursor>,
        limit: usize,
    ) -> Result<ProjectionReplayPage, ProjectionStreamError> {
        let key = scope_key(&request.scope, &request.target);
        let replay = self.replay.lock();
        let Some(buffer) = replay.buffers.get(&key) else {
            let lost_through = replay.evicted_scope_floors.get(&key).copied();
            return Ok(if cursor_is_behind(after.as_ref(), lost_through) {
                ProjectionReplayPage::rebase_required(None)
            } else {
                ProjectionReplayPage::complete(Vec::new())
            });
        };
        Ok(buffer.replay_after(after.as_ref(), limit))
    }
}

/// Per-scope replay tails, bounded by scope count with LRU-by-publish
/// eviction.
#[derive(Default)]
struct ReplayScopes {
    buffers: HashMap<ScopeAdmissionKey, InMemoryProjectionReplayBuffer>,
    /// Loss floor of each evicted scope that had published reconstructible
    /// envelopes: one cursor per such scope, so a caller holding an older
    /// cursor is told to rebase instead of reading an empty tail as complete.
    /// Ephemeral-only scopes (all of production's live progress) leave no
    /// entry, so this stays empty unless durable updates are published here.
    evicted_scope_floors: HashMap<ScopeAdmissionKey, EventCursor>,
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
                if let Some(lost_through) = self
                    .buffers
                    .remove(&oldest)
                    .and_then(|buffer| buffer.reconstructible_high_water())
                {
                    self.evicted_scope_floors.insert(oldest, lost_through);
                }
            }
        }
        let evicted_scope_floors = &mut self.evicted_scope_floors;
        let buffer = self.buffers.entry(key.clone()).or_insert_with(|| {
            InMemoryProjectionReplayBuffer::new(capacity, evicted_scope_floors.remove(key))
        });
        buffer.last_published = clock;
        buffer.push(envelope);
    }
}

struct InMemoryProjectionReplayBuffer {
    capacity: usize,
    entries: VecDeque<Arc<ProductProjectionEnvelope>>,
    last_published: u64,
    /// Highest cursor of a reconstructible envelope this scope published and
    /// no longer retains. A replay from a cursor below it has a gap.
    lost_through: Option<EventCursor>,
}

impl InMemoryProjectionReplayBuffer {
    fn new(capacity: usize, lost_through: Option<EventCursor>) -> Self {
        Self {
            capacity,
            entries: VecDeque::new(),
            last_published: 0,
            lost_through,
        }
    }

    fn push(&mut self, envelope: Arc<ProductProjectionEnvelope>) {
        self.entries.push_back(envelope);
        while self.entries.len() > self.capacity {
            if let Some(evicted) = self.entries.pop_front()
                && is_reconstructible(evicted.as_ref())
            {
                self.lost_through = self.lost_through.max(Some(evicted.cursor().runtime));
            }
        }
    }

    /// Highest reconstructible cursor ever published to this buffer.
    fn reconstructible_high_water(&self) -> Option<EventCursor> {
        self.entries
            .iter()
            .filter(|entry| is_reconstructible(entry.as_ref()))
            .map(|entry| entry.cursor().runtime)
            .max()
            .max(self.lost_through)
    }

    fn replay_after(&self, after: Option<&ProjectionCursor>, limit: usize) -> ProjectionReplayPage {
        if cursor_is_behind(after, self.lost_through) {
            return ProjectionReplayPage::rebase_required(
                self.entries.front().map(|entry| entry.cursor()),
            );
        }
        let mut matching = self.entries.iter().filter(|entry| {
            after.is_none_or(|after| {
                entry.scope() == &after.scope && entry.cursor().runtime > after.runtime
            })
        });
        let envelopes = matching.by_ref().take(limit).cloned().collect();
        let outcome = if matching.next().is_some() {
            ProjectionReplayOutcome::MoreAvailable
        } else {
            ProjectionReplayOutcome::Complete
        };
        ProjectionReplayPage { envelopes, outcome }
    }
}

/// Only reconstructible envelopes count toward the loss floor. A
/// `ThreadLiveUpdate` is an ephemeral hint on its own synthetic cursor rail:
/// it claims no durable state, subscribers get whatever window is retained,
/// and a durable baseline cannot bring an evicted one back.
fn is_reconstructible(envelope: &ProductProjectionEnvelope) -> bool {
    !matches!(envelope, ProductProjectionEnvelope::ThreadLiveUpdate(_))
}

/// A replay from `after` is gapped when a reconstructible envelope past it
/// was lost. `after: None` asks for the retained window and claims nothing
/// about what came before it.
fn cursor_is_behind(after: Option<&ProjectionCursor>, lost_through: Option<EventCursor>) -> bool {
    match (after, lost_through) {
        (Some(after), Some(lost_through)) => lost_through > after.runtime,
        _ => false,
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
