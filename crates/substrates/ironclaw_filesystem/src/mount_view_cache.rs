//! Bounded memo for a [`MountView`] resolver keyed by tenant and user.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use ironclaw_host_api::{error::HostApiError, mount::MountView, resource::ResourceScope};

/// tenant → user → view; nested so lookups borrow both ids.
type Views = HashMap<String, HashMap<String, Arc<MountView>>>;

/// Memoizes validated [`MountView`]s for a resolver whose output depends
/// **only** on the scope's tenant and user ids.
///
/// Every [`crate::ScopedFilesystem`] op resolves a view, and a production
/// resolver rebuilds and revalidates dozens of grants each time. A caller may
/// use this cache only when no other scope field (agent, project, mission,
/// thread, invocation) changes the view; the key is exactly `(tenant, user)`,
/// so one tenant/user is never served another's grants. It is a cache: a miss
/// rebuilds, and the table is dropped whole once it holds
/// [`Self::MAX_ENTRIES`] views.
#[derive(Debug, Default)]
pub struct TenantUserMountViewCache {
    views: Mutex<(Views, usize)>,
}

impl TenantUserMountViewCache {
    pub const MAX_ENTRIES: usize = 4096;

    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, (Views, usize)> {
        // Views are inserted whole, so a poisoned table is still coherent.
        self.views.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The cached shared view for `scope`'s tenant and user, or `build(tenant, user)`
    /// (cached on success). Returns an `Arc<MountView>` without cloning grants on hit.
    pub fn get_or_build_shared(
        &self,
        scope: &ResourceScope,
        build: impl FnOnce(&str, &str) -> Result<MountView, HostApiError>,
    ) -> Result<Arc<MountView>, HostApiError> {
        let (tenant, user) = (scope.tenant_id.as_str(), scope.user_id.as_str());
        let cached = self
            .lock()
            .0
            .get(tenant)
            .and_then(|users| users.get(user))
            .cloned();
        if let Some(view) = cached {
            return Ok(view);
        }
        let view = Arc::new(build(tenant, user)?);
        let mut table = self.lock();
        if table.1 >= Self::MAX_ENTRIES {
            *table = (HashMap::new(), 0);
        }
        let previous = table
            .0
            .entry(tenant.to_string())
            .or_default()
            .insert(user.to_string(), Arc::clone(&view));
        if previous.is_none() {
            table.1 += 1;
        }
        Ok(view)
    }

    /// The cached view for `scope`'s tenant and user, or `build(tenant, user)`
    /// (cached on success).
    pub fn get_or_build(
        &self,
        scope: &ResourceScope,
        build: impl FnOnce(&str, &str) -> Result<MountView, HostApiError>,
    ) -> Result<MountView, HostApiError> {
        self.get_or_build_shared(scope, build)
            .map(|view| MountView::clone(&view))
    }
}

#[cfg(test)]
mod tests {
    use ironclaw_host_api::{
        ids::{InvocationId, TenantId, UserId},
        mount::{MountGrant, MountPermissions},
        path::{MountAlias, VirtualPath},
    };

    use super::*;

    fn scope(tenant: &str, user: &str) -> ResourceScope {
        ResourceScope {
            tenant_id: TenantId::new(tenant).unwrap(),
            user_id: UserId::new(user).unwrap(),
            agent_id: None,
            project_id: None,
            mission_id: None,
            thread_id: None,
            invocation_id: InvocationId::new(),
        }
    }

    fn view_for(tenant: &str, user: &str) -> Result<MountView, HostApiError> {
        MountView::new(vec![MountGrant::new(
            MountAlias::new("/data")?,
            VirtualPath::new(format!("/tenants/{tenant}/users/{user}/data"))?,
            MountPermissions::read_write(),
        )])
    }

    #[test]
    fn views_are_built_once_per_tenant_user_and_never_shared_across_scopes() {
        let cache = TenantUserMountViewCache::new();
        let mut builds = Vec::new();
        for (tenant, user) in [("t1", "alice"), ("t1", "bob"), ("t2", "alice")]
            .into_iter()
            .cycle()
            .take(9)
        {
            let view = cache
                .get_or_build(&scope(tenant, user), |tenant, user| {
                    builds.push((tenant.to_string(), user.to_string()));
                    view_for(tenant, user)
                })
                .unwrap();
            assert_eq!(view, view_for(tenant, user).unwrap());
        }
        assert_eq!(builds.len(), 3, "each (tenant, user) builds exactly once");
    }

    #[test]
    fn build_errors_are_not_cached() {
        let cache = TenantUserMountViewCache::new();
        let failing = cache.get_or_build(&scope("t1", "alice"), |_, _| {
            MountAlias::new("not-absolute").map(|_| MountView::default())
        });
        assert!(failing.is_err());
        let view = cache.get_or_build(&scope("t1", "alice"), view_for).unwrap();
        assert_eq!(view, view_for("t1", "alice").unwrap());
    }
}
