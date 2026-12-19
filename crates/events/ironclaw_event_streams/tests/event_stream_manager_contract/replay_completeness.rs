//! Replay completeness: a retained-tail replay says whether it is complete,
//! has more pages, or has a gap the caller must rebase over.

use std::collections::VecDeque;

use super::*;

fn cursor(scope: &ProjectionScope, runtime: u64) -> ProjectionCursor {
    ProjectionCursor::for_scope(scope.clone(), EventCursor::new(runtime))
}

fn live_request(scope: &ProjectionScope) -> ProjectionLiveUpdateRequest {
    ProjectionLiveUpdateRequest {
        actor: actor("user-a"),
        target: ProjectionTarget::Thread {
            thread_id: scope.read_scope.thread_id.clone().unwrap(),
        },
        scope: scope.clone(),
        view: ProjectionViewClass::ProductThread,
    }
}

/// Publish durable updates with no subscriber: the send reports `Source`,
/// the replay tail still keeps them.
fn publish_updates(
    source: &InMemoryProjectionUpdateSource,
    scope: &ProjectionScope,
    cursors: std::ops::RangeInclusive<u64>,
) {
    for runtime in cursors {
        let published = source.publish(ProductProjectionEnvelope::ThreadUpdates(replay(
            scope, runtime, runtime,
        )));
        assert!(published.is_err(), "no subscriber is listening");
    }
}

fn runtimes(envelopes: &[Arc<ProductProjectionEnvelope>]) -> Vec<u64> {
    envelopes
        .iter()
        .map(|envelope| envelope.cursor().runtime.as_u64())
        .collect()
}

/// Snapshot cursor advances per call (the last one repeats), like a durable
/// projection catching up between two reads.
struct AdvancingSnapshotProjectionService {
    snapshot_cursors: Mutex<VecDeque<u64>>,
}

impl AdvancingSnapshotProjectionService {
    fn new(snapshot_cursors: impl IntoIterator<Item = u64>) -> Self {
        Self {
            snapshot_cursors: Mutex::new(snapshot_cursors.into_iter().collect()),
        }
    }
}

#[async_trait]
impl EventProjectionService for AdvancingSnapshotProjectionService {
    async fn snapshot(
        &self,
        request: ProjectionRequest,
    ) -> Result<ProjectionSnapshot, ProjectionError> {
        let mut cursors = self.snapshot_cursors.lock().unwrap();
        let runtime = if cursors.len() > 1 {
            cursors.pop_front().unwrap()
        } else {
            *cursors.front().expect("test supplies a snapshot cursor")
        };
        Ok(snapshot(&request.scope, runtime))
    }

    async fn updates(
        &self,
        request: ProjectionRequest,
    ) -> Result<ProjectionReplay, ProjectionError> {
        Ok(replay(&request.scope, 2, 3))
    }
}

fn manager_over(
    projection: impl EventProjectionService + 'static,
    source: &Arc<InMemoryProjectionUpdateSource>,
) -> EventStreamManager {
    EventStreamManager::new(
        Arc::new(projection),
        Arc::new(AllowAllProjectionAccessPolicy),
        Arc::new(InMemoryProjectionStreamAdmissionPolicy::default()),
        Arc::clone(source),
        Arc::new(NoExposureProjectionRedactionValidator),
    )
}

async fn next_item(
    subscription: &mut ironclaw_event_streams::ProjectionSubscription,
) -> ProjectionStreamItem {
    timeout(Duration::from_secs(1), subscription.next())
        .await
        .expect("stream item arrives")
        .expect("stream is open")
}

#[tokio::test]
async fn replay_is_complete_when_everything_after_the_cursor_fits() {
    let scope = projection_scope("thread-a");
    let source = InMemoryProjectionUpdateSource::new(8);
    publish_updates(&source, &scope, 11..=13);

    let page = source
        .replay_after(live_request(&scope), Some(cursor(&scope, 11)), 16)
        .await
        .unwrap();

    assert_eq!(page.outcome, ProjectionReplayOutcome::Complete);
    assert_eq!(runtimes(&page.envelopes), vec![12, 13]);

    let exact_fit = source
        .replay_after(live_request(&scope), Some(cursor(&scope, 11)), 2)
        .await
        .unwrap();
    assert_eq!(
        exact_fit.outcome,
        ProjectionReplayOutcome::Complete,
        "a page that exactly fits the limit has nothing left behind it"
    );
}

#[tokio::test]
async fn replay_pages_report_more_available_and_yield_every_envelope_once() {
    let scope = projection_scope("thread-a");
    let source = InMemoryProjectionUpdateSource::new(8);
    publish_updates(&source, &scope, 11..=17);

    let mut after = cursor(&scope, 10);
    let mut seen = Vec::new();
    let mut outcomes = Vec::new();
    loop {
        let page = source
            .replay_after(live_request(&scope), Some(after.clone()), 3)
            .await
            .unwrap();
        seen.extend(runtimes(&page.envelopes));
        outcomes.push(page.outcome.clone());
        if page.outcome != ProjectionReplayOutcome::MoreAvailable {
            break;
        }
        after = page.envelopes.last().expect("a full page").cursor();
    }

    assert_eq!(seen, (11..=17).collect::<Vec<_>>());
    assert_eq!(
        outcomes,
        vec![
            ProjectionReplayOutcome::MoreAvailable,
            ProjectionReplayOutcome::MoreAvailable,
            ProjectionReplayOutcome::Complete,
        ]
    );
}

#[tokio::test]
async fn replay_requires_rebase_when_the_ring_evicted_past_the_cursor() {
    let scope = projection_scope("thread-a");
    let source = InMemoryProjectionUpdateSource::new(2);
    publish_updates(&source, &scope, 11..=14);

    let gapped = source
        .replay_after(live_request(&scope), Some(cursor(&scope, 11)), 16)
        .await
        .unwrap();
    assert_eq!(
        gapped.outcome,
        ProjectionReplayOutcome::RebaseRequired {
            earliest_available: Some(cursor(&scope, 13)),
        },
        "update 12 was evicted, so the retained tail is not contiguous with cursor 11"
    );
    assert!(gapped.envelopes.is_empty());

    let at_floor = source
        .replay_after(live_request(&scope), Some(cursor(&scope, 12)), 16)
        .await
        .unwrap();
    assert_eq!(at_floor.outcome, ProjectionReplayOutcome::Complete);
    assert_eq!(runtimes(&at_floor.envelopes), vec![13, 14]);

    let retained = source
        .replay_after(live_request(&scope), None, 16)
        .await
        .unwrap();
    assert_eq!(
        retained.outcome,
        ProjectionReplayOutcome::Complete,
        "no cursor asks for the retained window, not for history"
    );
    assert_eq!(runtimes(&retained.envelopes), vec![13, 14]);
}

/// Live progress is an ephemeral hint on its own synthetic cursor rail.
/// Evicting one loses no reconstructible state, so it must not turn every
/// subscribe to a busy thread into a rebase.
#[tokio::test]
async fn evicted_ephemeral_live_updates_are_not_a_replay_gap() {
    let scope = projection_scope("thread-a");
    let source = InMemoryProjectionUpdateSource::new(2);
    let thread_id = scope.read_scope.thread_id.clone().unwrap();
    let run_id = TurnRunId::new();
    for runtime in 100..=103 {
        let published = source.publish(ProductProjectionEnvelope::ThreadLiveUpdate(
            ThreadLiveProjectionUpdate {
                cursor: cursor(&scope, runtime),
                thread_id: thread_id.clone(),
                items: vec![ThreadLiveProjectionItem::Text {
                    id: "text:active-run".to_string(),
                    run_id,
                    body: format!("partial {runtime}"),
                    narration: false,
                }],
            },
        ));
        assert!(published.is_err(), "no subscriber is listening");
    }

    let page = source
        .replay_after(live_request(&scope), Some(cursor(&scope, 10)), 16)
        .await
        .unwrap();

    assert_eq!(page.outcome, ProjectionReplayOutcome::Complete);
    assert_eq!(runtimes(&page.envelopes), vec![102, 103]);
}

#[tokio::test]
async fn evicting_a_whole_scope_keeps_its_replay_floor() {
    let scope_a = projection_scope("thread-a");
    let scope_b = projection_scope("thread-b");
    let source = InMemoryProjectionUpdateSource::with_max_replay_scopes(8, 1);
    publish_updates(&source, &scope_a, 11..=11);
    publish_updates(&source, &scope_b, 11..=11); // evicts thread-a's tail

    let gapped = source
        .replay_after(live_request(&scope_a), Some(cursor(&scope_a, 10)), 16)
        .await
        .unwrap();
    assert_eq!(
        gapped.outcome,
        ProjectionReplayOutcome::RebaseRequired {
            earliest_available: None,
        },
        "an evicted scope must not read as an empty, complete tail"
    );
    let caught_up = source
        .replay_after(live_request(&scope_a), Some(cursor(&scope_a, 11)), 16)
        .await
        .unwrap();
    assert_eq!(caught_up.outcome, ProjectionReplayOutcome::Complete);

    publish_updates(&source, &scope_a, 12..=12); // thread-a's tail starts over
    let still_gapped = source
        .replay_after(live_request(&scope_a), Some(cursor(&scope_a, 10)), 16)
        .await
        .unwrap();
    assert_eq!(
        still_gapped.outcome,
        ProjectionReplayOutcome::RebaseRequired {
            earliest_available: Some(cursor(&scope_a, 12)),
        },
        "the floor survives the scope's tail being rebuilt"
    );
    let resumed = source
        .replay_after(live_request(&scope_a), Some(cursor(&scope_a, 11)), 16)
        .await
        .unwrap();
    assert_eq!(resumed.outcome, ProjectionReplayOutcome::Complete);
    assert_eq!(runtimes(&resumed.envelopes), vec![12]);
}

/// The retained tail is larger than the request limit: the manager pages
/// through it instead of keeping only the oldest `limit` envelopes.
#[tokio::test]
async fn subscribe_pages_through_a_replay_tail_larger_than_the_limit() {
    let scope = projection_scope("thread-a");
    let source = Arc::new(InMemoryProjectionUpdateSource::new(8));
    publish_updates(&source, &scope, 11..=17);
    let manager = manager_with_source(scope.clone(), Arc::clone(&source));

    let mut subscription = manager
        .subscribe(ProjectionSubscribeRequest {
            limit: 3,
            ..subscribe_request(scope.clone(), None)
        })
        .await
        .expect("authorized subscription");

    assert!(matches!(
        next_item(&mut subscription).await,
        ProjectionStreamItem::Snapshot(_)
    ));
    let mut delivered = Vec::new();
    for _ in 11..=17 {
        delivered.push(
            expect_thread_update(next_item(&mut subscription).await)
                .next_cursor
                .runtime
                .as_u64(),
        );
    }
    assert_eq!(delivered, (11..=17).collect::<Vec<_>>());
}

/// The ring evicted updates 11..=13 past the first snapshot's cursor 10. The
/// manager reloads the durable snapshot (now at 14) and replays from there,
/// so the subscriber never sees update 14 follow a cursor-10 baseline.
#[tokio::test]
async fn fresh_subscribe_reloads_the_snapshot_over_a_replay_gap() {
    let scope = projection_scope("thread-a");
    let source = Arc::new(InMemoryProjectionUpdateSource::new(2));
    publish_updates(&source, &scope, 11..=15);
    let manager = manager_over(AdvancingSnapshotProjectionService::new([10, 14]), &source);

    let mut subscription = manager
        .subscribe(subscribe_request(scope.clone(), None))
        .await
        .expect("authorized subscription");

    match next_item(&mut subscription).await {
        ProjectionStreamItem::Snapshot(snapshot) => {
            assert_eq!(snapshot.cursor(), cursor(&scope, 14));
        }
        other => panic!("expected the reloaded snapshot, got {other:?}"),
    }
    let update = expect_thread_update(next_item(&mut subscription).await);
    assert_eq!(update.next_cursor, cursor(&scope, 15));
}

#[tokio::test]
async fn resumed_subscribe_signals_rebase_over_a_replay_gap() {
    let scope = projection_scope("thread-a");
    let source = Arc::new(InMemoryProjectionUpdateSource::new(2));
    publish_updates(&source, &scope, 11..=15);
    // Durable updates resume to cursor 3; the reloaded snapshot is at 14.
    let manager = manager_over(AdvancingSnapshotProjectionService::new([14]), &source);

    let mut subscription = manager
        .subscribe(subscribe_request(scope.clone(), Some(cursor(&scope, 1))))
        .await
        .expect("authorized subscription");

    match next_item(&mut subscription).await {
        ProjectionStreamItem::RebaseRequired {
            snapshot,
            rebased_from,
            snapshot_cursor,
        } => {
            assert_eq!(snapshot.cursor(), cursor(&scope, 14));
            assert_eq!(snapshot_cursor, cursor(&scope, 14));
            assert_eq!(rebased_from, Some(cursor(&scope, 1)));
        }
        other => panic!("expected an explicit rebase, got {other:?}"),
    }
    let update = expect_thread_update(next_item(&mut subscription).await);
    assert_eq!(update.next_cursor, cursor(&scope, 15));
}

/// The durable projection never catches up with what the ring lost (snapshot
/// stays at 10). The stream ends with an explicit lag instead of delivering
/// the retained updates 14 and 15 as if they followed cursor 10.
#[tokio::test]
async fn unrecoverable_replay_gap_ends_the_stream_with_explicit_lag() {
    let scope = projection_scope("thread-a");
    let source = Arc::new(InMemoryProjectionUpdateSource::new(2));
    publish_updates(&source, &scope, 11..=15);
    let manager = manager_with_source(scope.clone(), Arc::clone(&source));

    let mut subscription = manager
        .subscribe(subscribe_request(scope.clone(), Some(cursor(&scope, 1))))
        .await
        .expect("authorized subscription");

    assert!(matches!(
        next_item(&mut subscription).await,
        ProjectionStreamItem::RebaseRequired { .. }
    ));
    match next_item(&mut subscription).await {
        ProjectionStreamItem::Lagged {
            reason,
            snapshot_cursor,
        } => {
            assert_eq!(reason, LagReason::SourceLagged);
            assert_eq!(snapshot_cursor, cursor(&scope, 10));
        }
        other => panic!("expected an explicit lag, got {other:?}"),
    }
    assert!(subscription.next().await.is_none());
}
