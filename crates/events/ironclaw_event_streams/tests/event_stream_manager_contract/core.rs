use super::*;

#[tokio::test]
async fn authorized_subscription_without_cursor_emits_snapshot_then_ordered_updates() {
    let scope = projection_scope("thread-a");
    let manager = manager_with_source(
        scope.clone(),
        Arc::new(InMemoryProjectionUpdateSource::new(8)),
    );

    let mut subscription = manager
        .subscribe(subscribe_request(scope.clone(), None))
        .await
        .expect("authorized subscription");

    let first = subscription.next().await.expect("initial snapshot");
    assert!(matches!(first, ProjectionStreamItem::Snapshot(_)));

    manager
        .update_source
        .publish(ProductProjectionEnvelope::ThreadUpdates(replay(
            &scope, 11, 11,
        )))
        .expect("publish live update");

    let replay = expect_thread_update(subscription.next().await.expect("live update"));
    assert_eq!(replay.updates[0].cursor, EventCursor::new(11));
    assert_eq!(replay.next_cursor.runtime, EventCursor::new(11));
}

#[tokio::test]
async fn subscription_without_cursor_uses_earliest_cursor_as_initial_rebase_baseline() {
    let scope = projection_scope("thread-a");
    let projection = Arc::new(InitialSnapshotRebaseProjectionService::new(scope.clone()));
    let manager = EventStreamManager::new(
        Arc::clone(&projection),
        Arc::new(AllowAllProjectionAccessPolicy),
        Arc::new(InMemoryProjectionStreamAdmissionPolicy::default()),
        Arc::new(InMemoryProjectionUpdateSource::new(8)),
        Arc::new(NoExposureProjectionRedactionValidator),
    );

    let mut subscription = manager
        .subscribe(subscribe_request(scope, None))
        .await
        .expect("initial rebase subscription");

    match subscription.next().await.expect("rebased initial snapshot") {
        ProjectionStreamItem::Snapshot(snapshot) => {
            assert_eq!(snapshot.cursor().runtime, EventCursor::new(10));
        }
        other => panic!("expected rebased snapshot, got {other:?}"),
    }
    assert_eq!(projection.calls(), vec![None, Some(EventCursor::new(4))]);
}

#[tokio::test]
async fn live_fanout_delivers_shared_projection_update_payload() {
    let scope = projection_scope("thread-a");
    let source = Arc::new(PointerUpdateSource::new(8));
    let manager = EventStreamManager::new(
        Arc::new(FakeProjectionService::new(scope.clone())),
        Arc::new(AllowAllProjectionAccessPolicy),
        Arc::new(InMemoryProjectionStreamAdmissionPolicy::default()),
        Arc::clone(&source),
        Arc::new(NoExposureProjectionRedactionValidator),
    );
    let mut subscription = manager
        .subscribe(subscribe_request(scope.clone(), None))
        .await
        .expect("authorized subscription");
    assert!(matches!(
        subscription.next().await,
        Some(ProjectionStreamItem::Snapshot(_))
    ));

    let envelope = Arc::new(ProductProjectionEnvelope::ThreadUpdates(replay(
        &scope, 11, 11,
    )));
    source
        .publish_shared(Arc::clone(&envelope))
        .expect("publish shared update");

    match subscription.next().await.expect("shared live update") {
        ProjectionStreamItem::Update(delivered) => {
            assert!(Arc::ptr_eq(&delivered, &envelope));
        }
        other => panic!("expected shared update, got {other:?}"),
    }
}

#[tokio::test]
async fn valid_cursor_emits_only_replayed_updates() {
    let scope = projection_scope("thread-a");
    let manager = manager(scope.clone());

    let mut subscription = manager
        .subscribe(subscribe_request(
            scope.clone(),
            Some(ProjectionCursor::for_scope(scope, EventCursor::new(1))),
        ))
        .await
        .expect("authorized resume");

    let replay = expect_thread_update(subscription.next().await.expect("replayed update"));
    assert_eq!(replay.updates[0].kind, TimelineEntryKind::DispatchSucceeded);
    assert_eq!(replay.next_cursor.runtime, EventCursor::new(3));
}

#[tokio::test]
async fn initial_snapshot_rejects_initial_rebase_cursor_scope_mismatch() {
    let requested = projection_scope("thread-a");
    let foreign = projection_scope("thread-b");
    let projection = Arc::new(InitialSnapshotRebaseProjectionService::with_earliest_scope(
        foreign,
    ));
    let manager = EventStreamManager::new(
        Arc::clone(&projection),
        Arc::new(AllowAllProjectionAccessPolicy),
        Arc::new(InMemoryProjectionStreamAdmissionPolicy::default()),
        Arc::new(InMemoryProjectionUpdateSource::new(8)),
        Arc::new(NoExposureProjectionRedactionValidator),
    );

    let error = manager
        .subscribe(subscribe_request(requested, None))
        .await
        .expect_err("foreign initial rebase cursor rejected");

    assert_same_error_kind(
        error,
        ProjectionStreamError::InvalidRequest {
            reason: "projection rebase cursor scope mismatch",
        },
    );
    assert_eq!(projection.calls(), vec![None]);
}

#[tokio::test]
async fn initial_snapshot_rejects_projection_scope_mismatch() {
    let requested = projection_scope("thread-a");
    let returned = projection_scope("thread-b");
    let manager = EventStreamManager::new(
        Arc::new(ScopeMismatchProjectionService::new(returned)),
        Arc::new(AllowAllProjectionAccessPolicy),
        Arc::new(InMemoryProjectionStreamAdmissionPolicy::default()),
        Arc::new(InMemoryProjectionUpdateSource::new(8)),
        Arc::new(NoExposureProjectionRedactionValidator),
    );

    let error = manager
        .subscribe(subscribe_request(requested, None))
        .await
        .expect_err("scope mismatch");

    assert!(matches!(error, ProjectionStreamError::AccessDenied));
}

#[tokio::test]
async fn initial_snapshot_rejects_projection_payload_thread_mismatch() {
    let requested = projection_scope("thread-a");
    let manager = EventStreamManager::new(
        Arc::new(PayloadThreadMismatchProjectionService),
        Arc::new(AllowAllProjectionAccessPolicy),
        Arc::new(InMemoryProjectionStreamAdmissionPolicy::default()),
        Arc::new(InMemoryProjectionUpdateSource::new(8)),
        Arc::new(NoExposureProjectionRedactionValidator),
    );

    let error = manager
        .subscribe(subscribe_request(requested, None))
        .await
        .expect_err("foreign thread payload rejected");

    assert!(matches!(error, ProjectionStreamError::AccessDenied));
}

#[tokio::test]
async fn initial_snapshot_rejects_capability_activity_thread_mismatch() {
    let requested = projection_scope("thread-a");
    let manager = EventStreamManager::new(
        Arc::new(ActivityThreadMismatchProjectionService),
        Arc::new(AllowAllProjectionAccessPolicy),
        Arc::new(InMemoryProjectionStreamAdmissionPolicy::default()),
        Arc::new(InMemoryProjectionUpdateSource::new(8)),
        Arc::new(NoExposureProjectionRedactionValidator),
    );

    let error = manager
        .subscribe(subscribe_request(requested, None))
        .await
        .expect_err("foreign activity thread payload rejected");

    assert!(matches!(error, ProjectionStreamError::AccessDenied));
}

/// The in-memory replay tails are a reconnect cache: they stay bounded by
/// scope count, evicting the least recently published scope, instead of
/// keeping every thread ever streamed for the life of the process.
#[tokio::test]
async fn in_memory_replay_tails_are_bounded_by_scope_count() {
    let source = InMemoryProjectionUpdateSource::with_max_replay_scopes(8, 2);
    let publish = |thread: &str| {
        let scope = projection_scope(thread);
        // No subscriber: the send reports `Source`, the tail is still kept.
        let published = source.publish(ProductProjectionEnvelope::ThreadUpdates(replay(
            &scope, 11, 11,
        )));
        assert!(published.is_err(), "no subscriber is listening");
    };
    publish("thread-a");
    publish("thread-b");
    publish("thread-a"); // a is now newer than b
    publish("thread-c");
    assert_eq!(source.replay_scope_count(), 2);

    let tail = |thread: &str| {
        let scope = projection_scope(thread);
        ProjectionLiveUpdateRequest {
            actor: actor("user-a"),
            target: ProjectionTarget::Thread {
                thread_id: scope.read_scope.thread_id.clone().unwrap(),
            },
            scope,
            view: ProjectionViewClass::ProductThread,
        }
    };
    assert!(
        source
            .replay_after(tail("thread-b"), None, 16)
            .await
            .unwrap()
            .envelopes
            .is_empty(),
        "the least recently published scope is evicted"
    );
    assert_eq!(
        source
            .replay_after(tail("thread-a"), None, 16)
            .await
            .unwrap()
            .envelopes
            .len(),
        2
    );
    assert_eq!(
        source
            .replay_after(tail("thread-c"), None, 16)
            .await
            .unwrap()
            .envelopes
            .len(),
        1
    );
}
