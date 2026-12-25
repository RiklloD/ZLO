use std::{cmp::Ordering, collections::HashSet};

use ironclaw_event_log::EventCursor;
use ironclaw_event_projections::{
    CapabilityActivityProjection, CapabilityActivityStatus, ProjectionReplay, ProjectionSnapshot,
    RunProjectionStatus, RunStatusProjection,
};
use ironclaw_host_api::ids::InvocationId;
use ironclaw_host_api::product_adapter::ProductAdapterError;
use ironclaw_product_contracts::outbound::ProductOutboundPayload;

use super::{PRODUCT_BASELINE_FINISHED_RUNS, PRODUCT_RUNTIME_ITEM_MAX_PAYLOADS};

pub enum RuntimePayloadCandidate {
    State { runs: Vec<RunStatusProjection> },
    CapabilityActivity(CapabilityActivityProjection),
    CapabilityDisplayPreview(CapabilityActivityProjection),
}

pub enum RuntimePayloadResolution {
    Payload(Box<ProductOutboundPayload>),
    Pending,
    Empty,
}

pub struct RuntimePayloads {
    slots: Vec<RuntimePayloadSlot>,
}

enum RuntimePayloadSlot {
    Payload(Box<ProductOutboundPayload>),
    Pending,
}

impl RuntimePayloads {
    pub fn from_resolutions(
        resolutions: Vec<Result<RuntimePayloadResolution, ProductAdapterError>>,
    ) -> Result<Self, ProductAdapterError> {
        let mut slots = Vec::new();
        for resolution in resolutions {
            match resolution? {
                RuntimePayloadResolution::Payload(payload) => {
                    slots.push(RuntimePayloadSlot::Payload(payload));
                }
                RuntimePayloadResolution::Pending => {
                    slots.push(RuntimePayloadSlot::Pending);
                    break;
                }
                RuntimePayloadResolution::Empty => {}
            }
        }
        Ok(Self { slots })
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn total(&self) -> usize {
        self.slots.len()
    }

    /// Whether every payload before the last slot is there and that slot waits
    /// for a preview (nothing is resolved behind a pending slot).
    pub fn ends_in_pending(&self) -> bool {
        matches!(self.slots.last(), Some(RuntimePayloadSlot::Pending))
    }

    pub fn deliver_after(
        self,
        already_delivered: usize,
        capacity: usize,
    ) -> Vec<DeliveredRuntimePayload> {
        self.slots
            .into_iter()
            .enumerate()
            .skip(already_delivered)
            .filter_map(|(index, slot)| match slot {
                RuntimePayloadSlot::Payload(payload) => Some(DeliveredRuntimePayload {
                    delivered: index + 1,
                    payload: *payload,
                }),
                RuntimePayloadSlot::Pending => None,
            })
            .take(capacity)
            .collect()
    }
}

#[derive(Debug)]
pub struct DeliveredRuntimePayload {
    pub delivered: usize,
    pub payload: ProductOutboundPayload,
}

pub fn snapshot_payload_candidates(snapshot: ProjectionSnapshot) -> Vec<RuntimePayloadCandidate> {
    let (runs, capability_activities) = baseline_state(snapshot);
    runtime_payload_candidates(
        runs,
        capability_activities,
        PRODUCT_RUNTIME_ITEM_MAX_PAYLOADS,
    )
}

/// What of a snapshot a subscriber cannot read from the thread timeline: the
/// runs still going and the newest finished ones with their activity, and how
/// the other runs ended that did not end well (the transcript does not say).
fn baseline_state(
    snapshot: ProjectionSnapshot,
) -> (Vec<RunStatusProjection>, Vec<CapabilityActivityProjection>) {
    let ProjectionSnapshot {
        mut runs,
        mut capability_activities,
        ..
    } = snapshot;
    let mut finished = runs
        .iter()
        .filter(|run| run.status != RunProjectionStatus::Running)
        .map(|run| (run.last_cursor, run.invocation_id))
        .collect::<Vec<_>>();
    finished.sort_by_key(|(last_cursor, _)| std::cmp::Reverse(*last_cursor));
    let left_out = finished
        .into_iter()
        .skip(PRODUCT_BASELINE_FINISHED_RUNS)
        .map(|(_, invocation_id)| invocation_id)
        .collect::<HashSet<_>>();
    runs.retain(|run| {
        run.status != RunProjectionStatus::Completed || !left_out.contains(&run.invocation_id)
    });
    capability_activities.retain(|activity| {
        activity
            .run_id
            .is_none_or(|run_id| !left_out.contains(&run_id))
    });
    (runs, capability_activities)
}

pub fn replay_payload_candidates(replay: &ProjectionReplay) -> Vec<RuntimePayloadCandidate> {
    let state_payloads = usize::from(!replay.runs.is_empty());
    let activity_payloads = PRODUCT_RUNTIME_ITEM_MAX_PAYLOADS.saturating_sub(state_payloads);
    let mut candidates = Vec::with_capacity(replay_candidate_capacity(
        state_payloads,
        activity_payloads,
        replay,
    ));

    if !replay.runs.is_empty() {
        candidates.push(RuntimePayloadCandidate::State {
            runs: replay.runs.clone(),
        });
    }

    append_activity_replay_candidates(replay, activity_payloads, &mut candidates);
    candidates
}

fn runtime_payload_candidates(
    runs: Vec<RunStatusProjection>,
    capability_activities: Vec<CapabilityActivityProjection>,
    max_payloads: usize,
) -> Vec<RuntimePayloadCandidate> {
    let state_payloads = usize::from(!runs.is_empty());
    let activity_payloads = max_payloads.saturating_sub(state_payloads);
    let activities = newest_activity_window(capability_activities, activity_payloads);
    let mut candidates =
        Vec::with_capacity(state_payloads.saturating_add(activities.len().saturating_mul(2)));
    if !runs.is_empty() {
        candidates.push(RuntimePayloadCandidate::State { runs });
    }
    // Stream lifecycle metadata before preview slots. A pending preview may
    // hold the cursor, but it must not hide later OK/ERR activity rows.
    for activity in activities.iter().cloned() {
        candidates.push(RuntimePayloadCandidate::CapabilityActivity(activity));
    }
    for activity in activities {
        candidates.push(RuntimePayloadCandidate::CapabilityDisplayPreview(activity));
    }
    candidates
}

fn replay_candidate_capacity(
    state_payloads: usize,
    activity_payloads: usize,
    replay: &ProjectionReplay,
) -> usize {
    let transition_count = replay.capability_activity_transitions.len();
    state_payloads
        .saturating_add(activity_payloads.min(transition_count).saturating_mul(2))
        .saturating_add(replay.capability_activities.len().saturating_mul(2))
}

fn append_activity_replay_candidates(
    replay: &ProjectionReplay,
    max_activities: usize,
    candidates: &mut Vec<RuntimePayloadCandidate>,
) {
    let transitions = &replay.capability_activity_transitions;
    let transition_keys = transitions
        .iter()
        .map(activity_event_key)
        .collect::<HashSet<_>>();
    let mut activities = transitions.clone();

    for activity in replay.capability_activities.iter() {
        if transition_keys.contains(&activity_event_key(activity)) {
            continue;
        }
        activities.push(activity.clone());
    }
    let activities = newest_activity_window(activities, max_activities);

    // Stream lifecycle metadata before preview slots. A pending preview may
    // hold the cursor, but it must not hide later OK/ERR activity rows.
    for activity in activities.iter().cloned() {
        candidates.push(RuntimePayloadCandidate::CapabilityActivity(activity));
    }
    for activity in activities {
        candidates.push(RuntimePayloadCandidate::CapabilityDisplayPreview(activity));
    }
}

fn newest_activity_window(
    mut activities: Vec<CapabilityActivityProjection>,
    max_activities: usize,
) -> Vec<CapabilityActivityProjection> {
    if max_activities == 0 || activities.is_empty() {
        return Vec::new();
    }
    if activities.len() > max_activities {
        activities.sort_by(compare_capability_activity_recency_order);
        let drop_count = activities.len() - max_activities;
        activities.drain(0..drop_count);
    }
    activities.sort_by(compare_capability_activity_projection_order);
    activities
}

fn compare_capability_activity_projection_order(
    left: &CapabilityActivityProjection,
    right: &CapabilityActivityProjection,
) -> Ordering {
    left.activity_order_cursor()
        .cmp(&right.activity_order_cursor())
        .then_with(|| {
            left.invocation_id
                .as_uuid()
                .cmp(&right.invocation_id.as_uuid())
        })
}

fn compare_capability_activity_recency_order(
    left: &CapabilityActivityProjection,
    right: &CapabilityActivityProjection,
) -> Ordering {
    left.updated_at
        .cmp(&right.updated_at)
        .then_with(|| left.last_cursor.cmp(&right.last_cursor))
        .then_with(|| {
            left.invocation_id
                .as_uuid()
                .cmp(&right.invocation_id.as_uuid())
        })
}

fn activity_event_key(
    activity: &CapabilityActivityProjection,
) -> (InvocationId, CapabilityActivityStatus, EventCursor) {
    (
        activity.invocation_id,
        activity.status,
        activity.last_cursor,
    )
}
