//! Fixtures several test files of this crate share.
#![allow(dead_code)] // each test binary uses its own subset

use chrono::Utc;
use ironclaw_filesystem::{RootFilesystem, ScopedFilesystem};
use ironclaw_host_api::ids::{
    AgentId, CapabilityId, InvocationId, ProjectId, TenantId, ThreadId, UserId,
};
use ironclaw_host_api::mount::{MountGrant, MountPermissions, MountView};
use ironclaw_host_api::path::{MountAlias, VirtualPath};
use ironclaw_threads::{
    CapabilityDisplayPreviewEnvelope, CapabilityDisplayPreviewEnvelopeInput,
    CapabilityDisplayPreviewStatus, EnsureThreadRequest, ListThreadsForScopeRequest,
    SessionThreadError, SessionThreadRecord, SessionThreadService, ThreadScope,
};
use std::sync::Arc;

pub(crate) fn assert_unknown_thread(error: SessionThreadError, thread_id: &ThreadId) {
    match error {
        SessionThreadError::UnknownThread { thread_id: actual } => assert_eq!(actual, *thread_id),
        other => panic!("expected UnknownThread for {thread_id}, got {other:?}"),
    }
}

/// Ensure a thread as `actor-a`, with `id` or a generated one.
pub(crate) async fn ensure_thread(
    service: &(impl SessionThreadService + ?Sized),
    scope: &ThreadScope,
    id: Option<&str>,
    title: Option<&str>,
) -> SessionThreadRecord {
    service
        .ensure_thread(EnsureThreadRequest {
            scope: scope.clone(),
            thread_id: id.map(|id| ThreadId::new(id).unwrap()),
            created_by_actor_id: "actor-a".into(),
            title: title.map(Into::into),
            metadata_json: None,
        })
        .await
        .unwrap()
}

pub(crate) fn list_threads_for_scope_request(
    scope: ThreadScope,
    limit: Option<u32>,
) -> ListThreadsForScopeRequest {
    ListThreadsForScopeRequest {
        scope,
        limit,
        cursor: None,
    }
}

pub(crate) fn preview_envelope(invocation_id: InvocationId) -> CapabilityDisplayPreviewEnvelope {
    CapabilityDisplayPreviewEnvelope::new(CapabilityDisplayPreviewEnvelopeInput {
        invocation_id,
        capability_id: CapabilityId::new("demo.echo").unwrap(),
        status: CapabilityDisplayPreviewStatus::Completed,
        title: "echo".to_string(),
        subtitle: None,
        input_summary: Some("{\"message\":\"hello\"}".to_string()),
        output_summary: Some("text output".to_string()),
        output_preview: Some("hello".to_string()),
        output_kind: Some("text".to_string()),
        output_bytes: Some(5),
        result_ref: Some("result:demo-preview".to_string()),
        truncated: false,
        updated_at: Utc::now(),
        activity_order: None,
    })
    .unwrap()
}

pub(crate) fn scope(label: &str) -> ThreadScope {
    ThreadScope {
        tenant_id: TenantId::new(format!("tenant-{label}")).unwrap(),
        agent_id: AgentId::new(format!("agent-{label}")).unwrap(),
        project_id: Some(ProjectId::new(format!("project-{label}")).unwrap()),
        owner_user_id: Some(UserId::new(format!("user-{label}")).unwrap()),
        mission_id: None,
    }
}

pub(crate) fn scoped_threads_fs_at<F>(
    backend: Arc<F>,
    tenant: &str,
    user: &str,
) -> Arc<ScopedFilesystem<F>>
where
    F: RootFilesystem,
{
    let target = format!("/tenants/{tenant}/users/{user}/threads");
    let mounts = MountView::new(vec![MountGrant::new(
        MountAlias::new("/threads").expect("alias"),
        VirtualPath::new(target).expect("target"),
        MountPermissions::read_write_list_delete(),
    )])
    .expect("mount view");
    Arc::new(ScopedFilesystem::with_fixed_view(backend, mounts))
}
