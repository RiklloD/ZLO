//! Timelines of CLI-born side chats, which the session thread store never saw.

use super::*;
use ironclaw_product_contracts::surface::ProductSurface;

/// A CLI-born side chat whose stored scope has `agent_id = None` still serves
/// its timeline by falling back to the authenticated caller's `agent_id`.
#[tokio::test]
async fn orchestrator_made_cli_thread_without_stored_agent_id_serves_timeline() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let thread = ThreadId::new("cli-fork-no-agent").unwrap();
    let owner = ProductSurfaceCaller::new(
        TenantId::new("t").unwrap(),
        UserId::new("owner").unwrap(),
        Some(AgentId::new("agent").unwrap()),
        None,
    );
    let mut stored_scope = scope_of(&owner);
    stored_scope.agent_id = None;
    let mut record = ThreadRecord::new(
        thread.clone(),
        stored_scope,
        RuntimeId::new("claude-cli").unwrap(),
    );
    record.title = Some("Side chat".into());
    engine.store().ensure_thread(&record).await.unwrap();
    engine.register_runtime(Arc::new(OneReply));
    let surface = OrchestratedProductSurface::new(Arc::new(Inner), engine, None);

    let page = surface
        .query(
            owner,
            ProductSurfaceQueryRequest {
                view_id: crate::reborn_services::TIMELINE_VIEW.id.to_string(),
                input: json!({"thread_id": thread.as_str(), "limit": 50}),
                cursor: None,
                limit: None,
            },
        )
        .await
        .expect("caller agent_id fallback must avoid 404");
    let response: crate::reborn_services::RebornTimelineResponse =
        serde_json::from_value(page.items[0].clone()).unwrap();
    assert_eq!(response.thread.thread_id.as_str(), "cli-fork-no-agent");
    assert_eq!(response.messages.len(), 1);
}

/// Regression: a CLI-born side chat that switched between CLI runtimes has
/// segments in the orchestrator store but no session thread in `inner`. The
/// stitched timeline must fall back to `bare_timeline` instead of returning 404.
#[tokio::test]
async fn stitched_cli_side_chat_serves_timeline_without_inner_thread() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db.clone()).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let thread = ThreadId::new("cli-side-stitched").unwrap();
    let owner = ProductSurfaceCaller::new(
        TenantId::new("t").unwrap(),
        UserId::new("owner").unwrap(),
        Some(AgentId::new("agent").unwrap()),
        None,
    );
    let mut record = ThreadRecord::new(
        thread.clone(),
        scope_of(&owner),
        RuntimeId::new("claude-cli").unwrap(),
    );
    record.title = Some("Side chat".into());
    engine.store().ensure_thread(&record).await.unwrap();
    db.connect()
        .unwrap()
        .execute(
            // safety: test fixture, one statement
            "INSERT INTO orch_thread_segments \
             (thread_id, ordinal, runtime_id, provider, model, provider_name, native_session_id, start_mark, end_mark, created_at) \
             VALUES (?1, 0, 'claude-cli', 'claude-cli', 'claude-sonnet-4-6', 'Claude', NULL, 0, NULL, 1700000000000)",
            [thread.as_str()],
        )
        .await
        .unwrap();
    engine.register_runtime(Arc::new(OneReply));
    let surface = OrchestratedProductSurface::new(Arc::new(Inner), engine, None);

    let page = surface
        .query(
            owner.clone(),
            ProductSurfaceQueryRequest {
                view_id: crate::reborn_services::TIMELINE_VIEW.id.to_string(),
                input: json!({"thread_id": thread.as_str(), "limit": 50}),
                cursor: None,
                limit: None,
            },
        )
        .await
        .expect("stitched CLI side chat must not 404 when inner has no session thread");
    let response: crate::reborn_services::RebornTimelineResponse =
        serde_json::from_value(page.items[0].clone()).unwrap();
    assert_eq!(response.thread.thread_id.as_str(), "cli-side-stitched");
    assert_eq!(response.messages.len(), 1);
    assert_eq!(response.messages[0].content.as_deref(), Some("Forty-two."));
    // Intruder still gets 404.
    assert!(
        surface
            .query(
                caller("intruder"),
                ProductSurfaceQueryRequest {
                    view_id: crate::reborn_services::TIMELINE_VIEW.id.to_string(),
                    input: json!({"thread_id": thread.as_str(), "limit": 50}),
                    cursor: None,
                    limit: None,
                },
            )
            .await
            .is_err()
    );
}
