use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};

use futures::{StreamExt as _, TryStreamExt as _, stream};

use chrono::Utc;
use ironclaw_filesystem::{
    CasExpectation, ContentType, Entry, FileType, FilesystemError, RecordVersion, RootFilesystem,
    ScopedFilesystem,
};
use ironclaw_host_api::{
    ids::{AgentId, ProjectId, TenantId, UserId},
    path::ScopedPath,
    resource::ResourceScope,
};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    AuthContinuationRef, AuthFlowId, AuthFlowOwnerScope, AuthFlowRecord, AuthProductError,
    AuthSessionId, AuthSurface, CredentialAccount, CredentialAccountId,
    CredentialAccountOwnerScope, CredentialAccountStatus, NewCredentialAccount,
};
use ironclaw_host_api::path::VirtualPath;

use self::paths::{
    account_path, account_root, flow_path, flow_root, fs_error, join_scoped, surface_sessions_root,
};
use crate::domain::validate_new_credential_account;

mod accounts;
mod cleanup;
mod flows;
mod interactions;
mod paths;
mod provider;
#[cfg(test)]
mod tests;

const MAX_OWNER_SESSION_ROOTS_PER_SURFACE: usize = 1024;
const MAX_OWNER_RECORDS_PER_ROOT: usize = 1024;

fn flow_requires_lifecycle_cleanup(flow: &AuthFlowRecord) -> bool {
    !crate::is_terminal_status(flow.status)
        || (flow.continuation_emitted_at.is_none()
            && matches!(
                flow.continuation,
                AuthContinuationRef::TurnGateResume { .. }
            ))
}

pub use provider::UnavailableAuthProviderClient;

/// The subdirectories of `dir` whose names parse as an id. The account sweep
/// must survive one bad subtree, so anything unreadable or unparseable is
/// skipped (silent-ok).
async fn directories<F: RootFilesystem + ?Sized, T, E>(
    root: &Arc<F>,
    dir: &str,
    parse: impl Fn(String) -> Result<T, E>,
) -> Vec<T> {
    let listed = match VirtualPath::new(dir) {
        Ok(path) => root.list_dir(&path).await,
        Err(error) => {
            tracing::debug!(dir, %error, "account sweep: not a valid virtual path; skipping");
            return Vec::new();
        }
    };
    match listed {
        Ok(entries) => entries
            .into_iter()
            .filter(|entry| entry.file_type == FileType::Directory)
            .filter_map(|entry| parse(entry.name).ok())
            .collect(),
        Err(FilesystemError::NotFound { .. } | FilesystemError::Unsupported { .. }) => Vec::new(),
        Err(error) => {
            tracing::debug!(dir, %error, "account sweep: failed to list directory; skipping");
            Vec::new()
        }
    }
}

/// Durable production implementation of the product-auth ports.
///
/// Records live under the caller's scoped `/secrets/product-auth` tree. Raw
/// provider tokens and manual token values are stored only through
/// [`SecretStore`] and represented here by opaque secret handles.
//
// TODO(#4175 follow-up): project completed product-auth accounts into
// `ironclaw_secrets::CredentialAccountStore` so the runtime credential
// broker shares one source of truth with the product-auth UX layer.
//
// Today two `CredentialAccount` records coexist:
//   * `crate::CredentialAccount` — product-auth UX record stored
//     here (provider id, label, owner_extension, grants, status,
//     provider_scopes, access/refresh secret handles). Read/written by
//     setup, OAuth callback, manual-token submit, uninstall cleanup.
//   * `ironclaw_secrets::CredentialAccount` — runtime broker record
//     consumed on every extension HTTP call to issue
//     `CredentialSessionRequest`s (invocation_id, capability_id,
//     extension_id, method, url, expires_at, max_uses).
//
// They are deliberately separate stores (see
// `docs/internal/reborn/contracts/auth-product.md` → "Durable Production Slice")
// because their consumers, lifecycles, and access patterns differ. The
// missing link is a one-way projection product-auth → broker on flow
// completion / account update / cleanup, so the two universes cannot
// drift. Until that lands, broker-account population stays the caller's
// responsibility and drift is not policed here.
pub struct FilesystemAuthProductServices<F>
where
    F: RootFilesystem,
{
    filesystem: Arc<ScopedFilesystem<F>>,
    /// Raw root filesystem held separately for deployment-wide scans (B1).
    ///
    /// `ScopedFilesystem` does not expose its inner `RootFilesystem`, so
    /// this field is wired explicitly by the factory (`new_with_root`).
    /// `None` in test/standalone paths that do not need cross-tenant listing —
    /// `list_refresh_candidates` returns an empty vec in that case (safe: no
    /// accounts are refreshed, which is benign for local/test deployments).
    root: Option<Arc<F>>,
    secret_store: Arc<dyn ironclaw_secrets::SecretStorePort>,
    locks: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
}

impl<F> FilesystemAuthProductServices<F>
where
    F: RootFilesystem,
{
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(
        filesystem: Arc<ScopedFilesystem<F>>,
        secret_store: Arc<dyn ironclaw_secrets::SecretStorePort>,
    ) -> Self {
        Self {
            filesystem,
            root: None,
            secret_store,
            locks: Mutex::new(HashMap::new()),
        }
    }

    /// Create the service with explicit access to the backing `RootFilesystem`.
    ///
    /// Production composition calls this so `list_refresh_candidates` (B1) can
    /// enumerate accounts across all owners without going through the per-user
    /// `ResourceScope` resolution layer. Pass the same `Arc<F>` that was used
    /// to construct the `ScopedFilesystem`.
    pub fn new_with_root(
        filesystem: Arc<ScopedFilesystem<F>>,
        root: Arc<F>,
        secret_store: Arc<dyn ironclaw_secrets::SecretStorePort>,
    ) -> Self {
        Self {
            filesystem,
            root: Some(root),
            secret_store,
            locks: Mutex::new(HashMap::new()),
        }
    }

    fn lock_for(&self, key: String) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(key, Arc::downgrade(&lock));
        lock
    }

    /// Best-effort secret deletion for rotation/cleanup paths: the handle is
    /// already unreachable via the account record, so a failure only leaves
    /// orphaned material — log it instead of dropping the error silently.
    async fn purge_secret_handle(
        &self,
        scope: &ironclaw_host_api::resource::ResourceScope,
        handle: &ironclaw_host_api::ids::SecretHandle,
    ) {
        if let Err(error) = self.secret_store.delete(scope, handle).await {
            tracing::debug!(
                secret_store_reason = error.stable_reason(),
                "best-effort secret cleanup failed"
            );
        }
    }

    async fn read_record<T>(
        &self,
        scope: &ResourceScope,
        path: &ScopedPath,
    ) -> Result<Option<(T, RecordVersion)>, AuthProductError>
    where
        T: DeserializeOwned,
    {
        let Some(versioned) = self.filesystem.get(scope, path).await.map_err(fs_error)? else {
            return Ok(None);
        };
        let value = serde_json::from_slice(&versioned.entry.body)
            .map_err(|_| AuthProductError::BackendUnavailable)?;
        Ok(Some((value, versioned.version)))
    }

    async fn read_account_record_for_scan(
        &self,
        scope: &ResourceScope,
        path: &ScopedPath,
    ) -> Result<Option<CredentialAccount>, AuthProductError> {
        let Some(versioned) = self.filesystem.get(scope, path).await.map_err(fs_error)? else {
            return Ok(None);
        };
        serde_json::from_slice(&versioned.entry.body)
            .map(Some)
            .map_err(|_| AuthProductError::BackendUnavailable)
    }

    async fn write_record<T>(
        &self,
        scope: &ResourceScope,
        path: &ScopedPath,
        value: &T,
        cas: CasExpectation,
    ) -> Result<RecordVersion, AuthProductError>
    where
        T: Serialize,
    {
        let body = serde_json::to_vec(value).map_err(|_| AuthProductError::BackendUnavailable)?;
        let entry = Entry::bytes(body).with_content_type(ContentType::json());
        self.filesystem
            .put(scope, path, entry, cas)
            .await
            .map_err(fs_error)
    }

    async fn read_flow(
        &self,
        scope: &crate::AuthProductScope,
        flow_id: AuthFlowId,
    ) -> Result<Option<(AuthFlowRecord, RecordVersion)>, AuthProductError> {
        self.read_record(&scope.resource, &flow_path(scope, flow_id)?)
            .await
    }

    async fn write_flow(
        &self,
        scope: &crate::AuthProductScope,
        record: &AuthFlowRecord,
        cas: CasExpectation,
    ) -> Result<RecordVersion, AuthProductError> {
        self.write_record(&scope.resource, &flow_path(scope, record.id)?, record, cas)
            .await
    }

    async fn flows_for_scope(
        &self,
        scope: &crate::AuthProductScope,
    ) -> Result<Vec<(AuthFlowRecord, RecordVersion)>, AuthProductError> {
        let mut flows = self.flow_records_under_scope_root(scope).await?;
        flows.retain(|(flow, _)| scope_matches(scope, &flow.scope));
        flows.sort_by_key(|(flow, _)| flow.id);
        Ok(flows)
    }

    async fn flow_records_under_scope_root(
        &self,
        scope: &crate::AuthProductScope,
    ) -> Result<Vec<(AuthFlowRecord, RecordVersion)>, AuthProductError> {
        let root = flow_root(scope)?;
        let entries = match self.filesystem.list_dir(&scope.resource, &root).await {
            Ok(entries) => entries,
            Err(FilesystemError::NotFound { .. }) => return Ok(Vec::new()),
            Err(error) => return Err(fs_error(error)),
        };
        const MAX_CONCURRENT_READS: usize = 16;
        let mut flows: Vec<(AuthFlowRecord, RecordVersion)> = stream::iter(
            entries
                .into_iter()
                .filter(|e| e.name.ends_with(".json"))
                .map(|entry| {
                    let path = join_scoped(&root, &entry.name);
                    async move {
                        let path = path?;
                        self.read_record::<AuthFlowRecord>(&scope.resource, &path)
                            .await
                    }
                }),
        )
        .buffer_unordered(MAX_CONCURRENT_READS)
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .flatten()
        .collect();
        flows.sort_by_key(|(flow, _)| flow.id);
        Ok(flows)
    }

    async fn flow_records_for_owner(
        &self,
        owner: &AuthFlowOwnerScope,
    ) -> Result<Vec<AuthFlowRecord>, AuthProductError> {
        let resource = ResourceScope {
            tenant_id: owner.tenant_id.clone(),
            user_id: owner.user_id.clone(),
            agent_id: owner.agent_id.clone(),
            project_id: owner.project_id.clone(),
            mission_id: None,
            thread_id: Some(owner.thread_id.clone()),
            invocation_id: ironclaw_host_api::ids::InvocationId::new(),
        };
        self.flow_records_for_resource_filtered(&resource, |flow| owner.matches(flow))
            .await
    }

    /// Walks every auth-flow record for a credential owner across all surfaces
    /// and their session sub-roots, returning the ones matching `predicate`.
    ///
    /// Flow storage is keyed by agent/project/surface/session (see `flow_root`),
    /// so an owner-granularity read must enumerate each surface's flow root and
    /// each bounded session sub-root. Extracted so both the owner-scoped read
    /// (`flow_records_for_owner`) and the provider-scoped lifecycle read
    /// (`lifecycle_flows_for_owner_provider`) share one enumeration and differ
    /// only in the predicate — the walk is the security-critical part (a missed
    /// surface/session leaves a pending flow that can mint on a late callback).
    async fn flow_records_for_resource_filtered<P>(
        &self,
        resource: &ResourceScope,
        predicate: P,
    ) -> Result<Vec<AuthFlowRecord>, AuthProductError>
    where
        P: Fn(&AuthFlowRecord) -> bool + Sync,
    {
        let mut flows = Vec::new();
        for surface in AuthSurface::ALL {
            let scope = crate::AuthProductScope::new(resource.clone(), surface);
            flows.extend(
                self.flow_records_under_scope_root(&scope)
                    .await?
                    .into_iter()
                    .map(|(flow, _)| flow)
                    .filter(|flow| predicate(flow)),
            );
            let sessions_root = surface_sessions_root(resource, surface)?;
            let mut entries = match self
                .filesystem
                .list_dir_bounded(
                    resource,
                    &sessions_root,
                    MAX_OWNER_SESSION_ROOTS_PER_SURFACE.saturating_add(1),
                )
                .await
            {
                Ok(entries) => entries,
                Err(FilesystemError::NotFound { .. }) => continue,
                Err(error) => return Err(fs_error(error)),
            };
            if entries.len() > MAX_OWNER_SESSION_ROOTS_PER_SURFACE {
                return Err(AuthProductError::BackendUnavailable);
            }
            entries.sort_by(|left, right| left.name.cmp(&right.name));
            for entry in entries {
                if entry.file_type != FileType::Directory {
                    continue;
                }
                let Ok(session_id) = AuthSessionId::new(entry.name) else {
                    // silent-ok: ignore an unexpected non-session directory under the bounded root.
                    continue;
                };
                let mut session_scope = crate::AuthProductScope::new(resource.clone(), surface);
                session_scope.session_id = Some(session_id);
                flows.extend(
                    self.flow_records_under_scope_root(&session_scope)
                        .await?
                        .into_iter()
                        .map(|(flow, _)| flow)
                        .filter(|flow| predicate(flow)),
                );
            }
        }
        flows.sort_by_key(|flow| flow.id);
        flows.dedup_by_key(|flow| flow.id);
        Ok(flows)
    }

    /// Auth-flow records still requiring lifecycle cleanup for a credential
    /// owner + provider, walked across surfaces/sessions but not one thread
    /// (A3 + F2).
    ///
    /// The lifecycle/disconnect analogue of [`Self::account_records_for_owner`]:
    /// flow storage is keyed by agent/project/surface/session (see `flow_root`)
    /// and never by thread, so a removal or channel disconnect — which arrives on
    /// the `Callback` surface with no thread — can still reach every pending flow
    /// a connect created, including thread-less setup flows and thread-scoped
    /// turn-gate flows. Used by lifecycle cleanup to cancel the removed
    /// provider's non-terminal flows so a late provider callback cannot mint a
    /// credential for a torn-down extension. Provider-agnostic by construction.
    ///
    /// Beyond the non-terminal test, `flow_requires_lifecycle_cleanup` also
    /// re-enumerates terminal flows whose `TurnGateResume` continuation was
    /// never acknowledged, so cleanup can report them for gate denial instead
    /// of leaving their blocked turns parked.
    async fn lifecycle_flows_for_owner_provider(
        &self,
        resource: &ResourceScope,
        provider: &crate::AuthProviderId,
    ) -> Result<Vec<AuthFlowRecord>, AuthProductError> {
        let resource = ResourceScope {
            tenant_id: resource.tenant_id.clone(),
            user_id: resource.user_id.clone(),
            agent_id: resource.agent_id.clone(),
            project_id: resource.project_id.clone(),
            mission_id: None,
            thread_id: None,
            invocation_id: ironclaw_host_api::ids::InvocationId::new(),
        };
        self.flow_records_for_resource_filtered(&resource, |flow| {
            &flow.provider == provider && flow_requires_lifecycle_cleanup(flow)
        })
        .await
    }

    /// The removed package's own auth flows, walked across surfaces/sessions
    /// like [`Self::lifecycle_flows_for_owner_provider`] but keyed by the
    /// `LifecycleActivation` continuation instead of the provider. Uninstall
    /// deliberately skips the provider selector when the provider is still
    /// used by another installed extension; this selector cancels the removed
    /// extension's own connect flows anyway, so a late callback cannot mint
    /// against — and its failure compensation cannot revoke — the shared
    /// credential.
    async fn lifecycle_flows_for_owner_package(
        &self,
        resource: &ResourceScope,
        package: &crate::LifecyclePackageRef,
    ) -> Result<Vec<AuthFlowRecord>, AuthProductError> {
        let resource = ResourceScope {
            tenant_id: resource.tenant_id.clone(),
            user_id: resource.user_id.clone(),
            agent_id: resource.agent_id.clone(),
            project_id: resource.project_id.clone(),
            mission_id: None,
            thread_id: None,
            invocation_id: ironclaw_host_api::ids::InvocationId::new(),
        };
        self.flow_records_for_resource_filtered(&resource, |flow| {
            matches!(
                &flow.continuation,
                AuthContinuationRef::LifecycleActivation { package_ref } if package_ref == package
            ) && flow_requires_lifecycle_cleanup(flow)
        })
        .await
    }

    async fn read_account(
        &self,
        scope: &crate::AuthProductScope,
        account_id: CredentialAccountId,
    ) -> Result<Option<(CredentialAccount, RecordVersion)>, AuthProductError> {
        self.read_record(&scope.resource, &account_path(scope, account_id)?)
            .await
    }

    async fn write_account(
        &self,
        account: &CredentialAccount,
        cas: CasExpectation,
    ) -> Result<RecordVersion, AuthProductError> {
        self.write_record(
            &account.scope.resource,
            &account_path(&account.scope, account.id)?,
            account,
            cas,
        )
        .await
    }

    /// Returns all credential accounts for `scope`, reading records concurrently.
    async fn accounts_for_scope(
        &self,
        scope: &crate::AuthProductScope,
    ) -> Result<Vec<CredentialAccount>, AuthProductError> {
        let mut accounts = self
            .account_records_under_scope_root(scope)
            .await?
            .into_iter()
            .filter(|account| scope_matches(scope, &account.scope))
            .collect::<Vec<_>>();
        accounts.sort_by_key(|account| account.id);
        Ok(accounts)
    }

    /// Returns all credential accounts stored under `scope`'s durable root.
    ///
    /// Normal product-auth lookups still apply exact `AuthProductScope`
    /// filtering through `accounts_for_scope`; runtime credential selection uses
    /// this lower-level scan because setup and runtime invocations necessarily
    /// carry different invocation ids.
    async fn account_records_under_scope_root(
        &self,
        scope: &crate::AuthProductScope,
    ) -> Result<Vec<CredentialAccount>, AuthProductError> {
        self.account_records_under_scope_root_with_limit(scope, None)
            .await
    }

    async fn account_records_under_scope_root_with_limit(
        &self,
        scope: &crate::AuthProductScope,
        max_records: Option<usize>,
    ) -> Result<Vec<CredentialAccount>, AuthProductError> {
        let root = account_root(scope)?;
        let entries = match max_records {
            Some(max_records) => {
                self.filesystem
                    .list_dir_bounded(&scope.resource, &root, max_records.saturating_add(1))
                    .await
            }
            None => self.filesystem.list_dir(&scope.resource, &root).await,
        };
        let entries = match entries {
            Ok(entries) => entries,
            Err(FilesystemError::NotFound { .. }) => return Ok(Vec::new()),
            Err(error) => return Err(fs_error(error)),
        };
        if max_records.is_some_and(|max_records| entries.len() > max_records) {
            return Err(AuthProductError::BackendUnavailable);
        }
        // Read records concurrently, capped at 16 in-flight ops to avoid
        // exhausting file-descriptor or connection limits on large scopes.
        const MAX_CONCURRENT_READS: usize = 16;
        let mut accounts: Vec<CredentialAccount> = stream::iter(
            entries
                .into_iter()
                .filter(|e| e.name.ends_with(".json"))
                .map(|entry| {
                    let path = join_scoped(&root, &entry.name);
                    async move {
                        let path = path?;
                        self.read_account_record_for_scan(&scope.resource, &path)
                            .await
                    }
                }),
        )
        .buffer_unordered(MAX_CONCURRENT_READS)
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .flatten()
        .collect();
        accounts.sort_by_key(|account| account.id);
        Ok(accounts)
    }

    async fn account_scopes_for_owner(
        &self,
        owner: &CredentialAccountOwnerScope,
    ) -> Result<Vec<crate::AuthProductScope>, AuthProductError> {
        let resource = ResourceScope {
            tenant_id: owner.tenant_id.clone(),
            user_id: owner.user_id.clone(),
            agent_id: owner.agent_id.clone(),
            project_id: owner.project_id.clone(),
            mission_id: owner.mission_id.clone(),
            thread_id: owner.thread_id.clone(),
            invocation_id: ironclaw_host_api::ids::InvocationId::new(),
        };
        let mut scopes = Vec::new();
        for surface in AuthSurface::ALL {
            scopes.push(crate::AuthProductScope::new(resource.clone(), surface));
            if let Some(session_id) = &owner.session_id {
                scopes.push(
                    crate::AuthProductScope::new(resource.clone(), surface)
                        .with_session_id(session_id.clone()),
                );
                continue;
            }
            let sessions_root = surface_sessions_root(&resource, surface)?;
            let mut entries = match self
                .filesystem
                .list_dir_bounded(
                    &resource,
                    &sessions_root,
                    MAX_OWNER_SESSION_ROOTS_PER_SURFACE.saturating_add(1),
                )
                .await
            {
                Ok(entries) => entries,
                Err(FilesystemError::NotFound { .. }) => continue,
                Err(error) => return Err(fs_error(error)),
            };
            if entries.len() > MAX_OWNER_SESSION_ROOTS_PER_SURFACE {
                return Err(AuthProductError::BackendUnavailable);
            }
            entries.sort_by(|left, right| left.name.cmp(&right.name));
            for entry in entries {
                if entry.file_type != FileType::Directory {
                    continue;
                }
                let Ok(session_id) = AuthSessionId::new(entry.name) else {
                    continue;
                };
                scopes.push(
                    crate::AuthProductScope::new(resource.clone(), surface)
                        .with_session_id(session_id),
                );
            }
        }
        Ok(scopes)
    }

    async fn account_records_for_owner(
        &self,
        owner: &CredentialAccountOwnerScope,
    ) -> Result<Vec<CredentialAccount>, AuthProductError> {
        let mut accounts = Vec::new();
        for scope in self.account_scopes_for_owner(owner).await? {
            accounts.extend(
                self.account_records_under_scope_root_with_limit(
                    &scope,
                    Some(MAX_OWNER_RECORDS_PER_ROOT),
                )
                .await?
                .into_iter()
                .filter(|account| owner.matches(account)),
            );
        }
        accounts.sort_by_key(|account| account.id);
        accounts.dedup_by_key(|account| account.id);
        Ok(accounts)
    }

    /// Enumerate all durable credential accounts across all tenants, users,
    /// agents, and projects.
    ///
    /// Eligibility filtering (status, refresh handle) lives in
    /// `list_refresh_candidates`; idle-threshold filtering (by `updated_at`
    /// against the vendor's recipe-declared lifetime) is the engine keepalive
    /// sweep's job. Returns an empty vec when the root filesystem was not
    /// wired (standalone / test path). The returned `CredentialAccount` records
    /// carry the `access_secret`/`refresh_secret` *handles* (opaque
    /// references, never the raw token material) because the refresh path
    /// needs them. Callers MUST NOT log or serialize these records; only the
    /// handle is ever present, and it must stay internal to the refresh path.
    ///
    /// # Owner-scope enumeration
    ///
    /// The method mirrors every path shape that `product_auth_base_root` in
    /// `paths.rs` can produce, ensuring no subtree is missed:
    ///
    /// - plain:           `/secrets/product-auth`
    /// - agent-only:      `/secrets/agents/<a>/product-auth`
    /// - agent+project:   `/secrets/agents/<a>/projects/<p>/product-auth`
    /// - project-only:    `/secrets/projects/<p>/product-auth`
    ///
    /// For each discovered owner scope, the canonical `account_records_for_owner`
    /// reader is reused (it already enumerates surfaces + sessions, applies the
    /// per-root record cap, and deduplicates). This function deduplicates the
    /// combined set; callers apply eligibility filters on top.
    ///
    /// Per-directory and per-owner errors are silently skipped (annotated below)
    /// so one bad subtree never aborts the sweep.
    pub(crate) async fn sweep_all_accounts(&self) -> Vec<CredentialAccount> {
        let Some(root) = &self.root else {
            // Standalone/test path: no root wired, nothing to enumerate.
            return Vec::new();
        };

        let mut candidates = Vec::new();
        for tenant_id in directories(root, "/tenants", TenantId::new).await {
            let users_dir = format!("/tenants/{tenant_id}/users");
            for user_id in directories(root, &users_dir, UserId::new).await {
                let owner_scope = |agent_id, project_id| CredentialAccountOwnerScope {
                    tenant_id: tenant_id.clone(),
                    user_id: user_id.clone(),
                    agent_id,
                    project_id,
                    mission_id: None,
                    thread_id: None,
                    session_id: None,
                };
                let secrets_dir = format!("{users_dir}/{user_id}/secrets");
                let mut owner_scopes = vec![owner_scope(None, None)];
                let agents_dir = format!("{secrets_dir}/agents");
                for agent_id in directories(root, &agents_dir, AgentId::new).await {
                    owner_scopes.push(owner_scope(Some(agent_id.clone()), None));
                    let projects_dir = format!("{agents_dir}/{agent_id}/projects");
                    for project_id in directories(root, &projects_dir, ProjectId::new).await {
                        owner_scopes.push(owner_scope(Some(agent_id.clone()), Some(project_id)));
                    }
                }
                let projects_dir = format!("{secrets_dir}/projects");
                for project_id in directories(root, &projects_dir, ProjectId::new).await {
                    owner_scopes.push(owner_scope(None, Some(project_id)));
                }

                for owner in owner_scopes {
                    match self.account_records_for_owner(&owner).await {
                        Ok(records) => candidates.extend(records),
                        // silent-ok: one bad owner subtree must not abort the sweep
                        Err(error) => tracing::debug!(
                            tenant = %tenant_id,
                            user = %user_id,
                            %error,
                            "account sweep: account_records_for_owner failed; skipping owner"
                        ),
                    }
                }
            }
        }
        // Stable ordering by account id; dedup in case the same account appeared
        // under multiple enumerated owner scopes (e.g. plain + agent-scoped read).
        candidates.sort_by_key(|a| a.id);
        candidates.dedup_by_key(|a| a.id);
        candidates
    }

    /// Keepalive candidates: Configured accounts with a refresh secret
    /// handle, filtered from the full durable-account sweep. Vendor-blind by
    /// design — idle lifetimes are per-vendor recipe data
    /// (`refresh.keepalive_idle_seconds`) applied by the engine-owned sweep,
    /// never a hardcoded vendor filter here.
    pub(crate) async fn list_refresh_candidates(&self) -> Vec<CredentialAccount> {
        self.sweep_all_accounts()
            .await
            .into_iter()
            .filter(|account| {
                account.status == CredentialAccountStatus::Configured
                    && account.refresh_secret.is_some()
            })
            .collect()
    }

    async fn create_account_with_id(
        &self,
        account_id: CredentialAccountId,
        request: NewCredentialAccount,
        cas: CasExpectation,
    ) -> Result<CredentialAccount, AuthProductError> {
        self.create_account_with_id_and_provider_identity(account_id, request, None, cas)
            .await
    }

    async fn create_account_with_id_and_provider_identity(
        &self,
        account_id: CredentialAccountId,
        request: NewCredentialAccount,
        provider_identity: Option<crate::OAuthProviderIdentity>,
        cas: CasExpectation,
    ) -> Result<CredentialAccount, AuthProductError> {
        validate_new_credential_account(&request)?;
        let now = Utc::now();
        let account = CredentialAccount {
            id: account_id,
            scope: request.scope,
            provider: request.provider,
            label: request.label,
            status: request.status,
            ownership: request.ownership,
            owner_extension: request.owner_extension,
            granted_extensions: request.granted_extensions,
            access_secret: request.access_secret,
            refresh_secret: request.refresh_secret,
            scopes: request.scopes,
            provider_identity,
            // A newly minted account has never been linked as a device; the
            // revision is advanced by `bump_link_revision`, never set here.
            link_revision: 0,
            created_at: now,
            updated_at: now,
        };
        self.write_account(&account, cas).await?;
        Ok(account)
    }
}

use crate::{credential_status_for_completed_flow, is_terminal_status, scope_matches};

/// Production candidate source for the engine keepalive sweep
/// (`crate::keepalive`): the durable store enumerates every
/// `Configured`+refresh account across all owners; the sweep applies each
/// vendor's recipe-declared idle lifetime.
#[async_trait::async_trait]
impl<F> crate::KeepaliveCandidateSource for FilesystemAuthProductServices<F>
where
    F: ironclaw_filesystem::RootFilesystem + Send + Sync + 'static,
{
    async fn list_keepalive_candidates(&self) -> Vec<CredentialAccount> {
        FilesystemAuthProductServices::list_refresh_candidates(self).await
    }
}
