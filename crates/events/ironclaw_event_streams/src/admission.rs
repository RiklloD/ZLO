use std::{collections::HashMap, hash::Hash, sync::Arc};

use async_trait::async_trait;
use ironclaw_event_projections::ProjectionScope;
use ironclaw_host_api::ids::{TenantId, UserId};
use ironclaw_host_api::turn::TurnActor;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::{
    error::ProjectionStreamError,
    keys::{ScopeAdmissionKey, scope_key},
    types::{ProjectionTarget, ProjectionViewClass},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionAccessRequest {
    pub actor: TurnActor,
    pub scope: ProjectionScope,
    pub view: ProjectionViewClass,
    pub target: ProjectionTarget,
}

#[async_trait]
pub trait ProjectionAccessPolicy: Send + Sync {
    async fn authorize(
        &self,
        request: ProjectionAccessRequest,
    ) -> Result<(), ProjectionStreamError>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionStreamAdmissionRequest {
    pub actor: TurnActor,
    pub tenant_id: TenantId,
    pub scope: ProjectionScope,
    pub view: ProjectionViewClass,
    pub target: ProjectionTarget,
}

#[async_trait]
pub trait ProjectionStreamAdmissionPolicy: Send + Sync {
    async fn admit(
        &self,
        request: ProjectionStreamAdmissionRequest,
    ) -> Result<ProjectionStreamAdmissionPermit, ProjectionStreamError>;
}

pub struct ProjectionStreamAdmissionPermit {
    release: Option<AdmissionRelease>,
}

impl ProjectionStreamAdmissionPermit {
    pub fn detached() -> Self {
        Self { release: None }
    }
}

impl Drop for ProjectionStreamAdmissionPermit {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release.release();
        }
    }
}

struct AdmissionRelease {
    state: Arc<Mutex<AdmissionState>>,
    tenant_key: TenantAdmissionKey,
    actor_key: ActorAdmissionKey,
    scope_key: ScopeAdmissionKey,
}

impl AdmissionRelease {
    fn release(self) {
        let mut state = self.state.lock();
        release_admission_state(
            &mut state,
            &self.tenant_key,
            &self.actor_key,
            &self.scope_key,
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectionStreamLimits {
    pub per_tenant: usize,
    pub per_actor: usize,
    pub per_scope: usize,
    pub global: usize,
}

impl Default for ProjectionStreamLimits {
    fn default() -> Self {
        Self {
            per_tenant: 64,
            per_actor: 16,
            per_scope: 8,
            global: 512,
        }
    }
}

#[derive(Default)]
pub struct InMemoryProjectionStreamAdmissionPolicy {
    limits: ProjectionStreamLimits,
    state: Arc<Mutex<AdmissionState>>,
}

#[derive(Default)]
struct AdmissionState {
    global: usize,
    by_tenant: HashMap<TenantAdmissionKey, usize>,
    by_actor: HashMap<ActorAdmissionKey, usize>,
    by_scope: HashMap<ScopeAdmissionKey, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TenantAdmissionKey(TenantId);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ActorAdmissionKey {
    tenant_id: TenantId,
    user_id: UserId,
}

impl InMemoryProjectionStreamAdmissionPolicy {
    pub fn new(limits: ProjectionStreamLimits) -> Self {
        Self {
            limits,
            state: Arc::new(Mutex::new(AdmissionState::default())),
        }
    }
}

#[async_trait]
impl ProjectionStreamAdmissionPolicy for InMemoryProjectionStreamAdmissionPolicy {
    async fn admit(
        &self,
        request: ProjectionStreamAdmissionRequest,
    ) -> Result<ProjectionStreamAdmissionPermit, ProjectionStreamError> {
        let tenant_key = TenantAdmissionKey(request.tenant_id.clone());
        let actor_key = ActorAdmissionKey {
            tenant_id: request.tenant_id.clone(),
            user_id: request.actor.user_id.clone(),
        };
        let scope_key = scope_key(&request.scope, &request.target);
        let mut state = self.state.lock();
        if state.global >= self.limits.global
            || count(&state.by_tenant, &tenant_key) >= self.limits.per_tenant
            || count(&state.by_actor, &actor_key) >= self.limits.per_actor
            || count(&state.by_scope, &scope_key) >= self.limits.per_scope
        {
            return Err(ProjectionStreamError::AdmissionDenied);
        }
        state.global += 1;
        increment(&mut state.by_tenant, &tenant_key);
        increment(&mut state.by_actor, &actor_key);
        increment(&mut state.by_scope, &scope_key);
        Ok(ProjectionStreamAdmissionPermit {
            release: Some(AdmissionRelease {
                state: Arc::clone(&self.state),
                tenant_key,
                actor_key,
                scope_key,
            }),
        })
    }
}

#[derive(Default)]
pub struct AllowAllProjectionAccessPolicy;

#[async_trait]
impl ProjectionAccessPolicy for AllowAllProjectionAccessPolicy {
    async fn authorize(
        &self,
        _request: ProjectionAccessRequest,
    ) -> Result<(), ProjectionStreamError> {
        Ok(())
    }
}

/// Default production access policy: the requesting actor must own the
/// stream partition of the requested scope.
///
/// `TurnActor` carries only `user_id`, so ownership is verified against
/// `ProjectionScope::stream.user_id` — the user component of the
/// `(tenant, user, agent)` stream partition key. A request whose actor does
/// not match the scope's stream user (cross-user access, including another
/// user's stream in a different tenant) is denied with
/// [`ProjectionStreamError::AccessDenied`]. Tenant isolation beyond that
/// relies on the stream partition key itself: the actor type has no tenant
/// field, so a same-user-id scope in another tenant cannot be distinguished
/// at this layer and must be prevented by the caller's tenancy boundary.
///
/// Valid callers never trip this check: product paths derive the scope's
/// stream user from the actor itself. [`AllowAllProjectionAccessPolicy`]
/// remains available for contract tests that deliberately exercise
/// mismatched actor/scope combinations.
#[derive(Default)]
pub struct ScopeMatchingProjectionAccessPolicy;

#[async_trait]
impl ProjectionAccessPolicy for ScopeMatchingProjectionAccessPolicy {
    async fn authorize(
        &self,
        request: ProjectionAccessRequest,
    ) -> Result<(), ProjectionStreamError> {
        if request.actor.user_id != request.scope.stream.user_id {
            return Err(ProjectionStreamError::AccessDenied);
        }
        Ok(())
    }
}

fn count<K>(map: &HashMap<K, usize>, key: &K) -> usize
where
    K: Eq + Hash,
{
    map.get(key).copied().unwrap_or(0)
}

fn increment<K>(map: &mut HashMap<K, usize>, key: &K)
where
    K: Clone + Eq + Hash,
{
    *map.entry(key.clone()).or_insert(0) += 1;
}

fn decrement<K>(map: &mut HashMap<K, usize>, key: &K)
where
    K: Eq + Hash,
{
    if let Some(value) = map.get_mut(key) {
        *value = value.saturating_sub(1);
        if *value == 0 {
            map.remove(key);
        }
    }
}

fn release_admission_state(
    state: &mut AdmissionState,
    tenant_key: &TenantAdmissionKey,
    actor_key: &ActorAdmissionKey,
    scope_key: &ScopeAdmissionKey,
) {
    decrement(&mut state.by_tenant, tenant_key);
    decrement(&mut state.by_actor, actor_key);
    decrement(&mut state.by_scope, scope_key);
    state.global = state.global.saturating_sub(1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironclaw_event_log::{EventStreamKey, ReadScope};
    use ironclaw_host_api::ids::{ProjectId, TenantId, ThreadId, UserId};

    fn scope_for(tenant: &str, user: &str, thread: &str) -> ProjectionScope {
        ProjectionScope {
            stream: EventStreamKey::new(
                TenantId::new(tenant).expect("valid test tenant id"),
                UserId::new(user).expect("valid test user id"),
                None,
            ),
            read_scope: ReadScope {
                project_id: Some(ProjectId::new("project-a").expect("valid test project id")),
                mission_id: None,
                thread_id: Some(ThreadId::new(thread).expect("valid test thread id")),
                process_id: None,
            },
        }
    }

    fn access_request(actor_user: &str, scope: ProjectionScope) -> ProjectionAccessRequest {
        ProjectionAccessRequest {
            actor: TurnActor::new(UserId::new(actor_user).expect("valid test user id")),
            scope,
            view: ProjectionViewClass::ProductThread,
            target: ProjectionTarget::Thread {
                thread_id: ThreadId::new("thread-a").expect("valid test thread id"),
            },
        }
    }

    #[tokio::test]
    async fn same_actor_same_scope_is_allowed() {
        let policy = ScopeMatchingProjectionAccessPolicy;
        let scope = scope_for("tenant-a", "user-a", "thread-a");
        let result = policy.authorize(access_request("user-a", scope)).await;
        assert!(
            result.is_ok(),
            "same-actor request must be allowed: {result:?}"
        );
    }

    #[tokio::test]
    async fn cross_user_access_is_denied() {
        let policy = ScopeMatchingProjectionAccessPolicy;
        let scope = scope_for("tenant-a", "user-b", "thread-a");
        let result = policy.authorize(access_request("user-a", scope)).await;
        assert!(
            matches!(result, Err(ProjectionStreamError::AccessDenied)),
            "cross-user request must be denied, got: {result:?}"
        );
    }

    #[tokio::test]
    async fn cross_tenant_cross_user_access_is_denied() {
        let policy = ScopeMatchingProjectionAccessPolicy;
        let scope = scope_for("tenant-b", "user-b", "thread-a");
        let result = policy.authorize(access_request("user-a", scope)).await;
        assert!(
            matches!(result, Err(ProjectionStreamError::AccessDenied)),
            "cross-tenant/cross-user request must be denied, got: {result:?}"
        );
    }

    #[tokio::test]
    async fn allow_all_policy_still_permits_mismatched_requests_for_contract_tests() {
        let policy = AllowAllProjectionAccessPolicy;
        let scope = scope_for("tenant-b", "user-b", "thread-a");
        let result = policy.authorize(access_request("user-a", scope)).await;
        assert!(
            result.is_ok(),
            "AllowAllProjectionAccessPolicy must keep permitting contract-test requests"
        );
    }
}
