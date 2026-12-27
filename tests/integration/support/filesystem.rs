use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use ironclaw_product_contracts::binding::ResolvedBinding;

use async_trait::async_trait;
use ironclaw_filesystem::{
    CasExpectation, DiskFilesystem, Entry, FilesystemError, RecordVersion, RootFilesystem,
};
use ironclaw_host_api::path::{HostPath, VirtualPath};

/// Turn-state scope path for `binding` (isolated by tenant/agent/project/
/// owner user), with `root_prefix` prepended before `/tenants/...`. Shared by
/// `scoped_turns_fs` (harness.rs) and `scoped_turns_fs_composite` (builder.rs)
/// so both tiers derive turn paths from one source of truth.
pub fn turns_scope_path(root_prefix: &str, binding: &ResolvedBinding) -> String {
    // A run acts as the user who invoked it: the actor owns the turn scope.
    let owner_user_id = &binding.actor_user_id;
    match (binding.agent_id.as_ref(), binding.project_id.as_ref()) {
        (Some(agent_id), Some(project_id)) => format!(
            "{root_prefix}/tenants/{}/agents/{}/projects/{}/users/{}/turns",
            binding.tenant_id, agent_id, project_id, owner_user_id
        ),
        (Some(agent_id), None) => format!(
            "{root_prefix}/tenants/{}/agents/{}/users/{}/turns",
            binding.tenant_id, agent_id, owner_user_id
        ),
        (None, Some(project_id)) => format!(
            "{root_prefix}/tenants/{}/projects/{}/users/{}/turns",
            binding.tenant_id, project_id, owner_user_id
        ),
        (None, None) => format!(
            "{root_prefix}/tenants/{}/users/{}/turns",
            binding.tenant_id, owner_user_id
        ),
    }
}

pub fn local_filesystem(root: &Path) -> Result<DiskFilesystem, FilesystemError> {
    let mut fs = DiskFilesystem::new();
    fs.mount_local(
        VirtualPath::new("/engine").expect("valid test virtual path"),
        HostPath::from_path_buf(root.to_path_buf()),
    )?;
    Ok(fs)
}

pub struct BlockingTurnStatePutFilesystem<F> {
    inner: F,
    block_next_put: AtomicBool,
    put_blocked: AtomicBool,
    put_started: tokio::sync::Notify,
    release_put: tokio::sync::Notify,
}

impl<F> BlockingTurnStatePutFilesystem<F> {
    pub fn new(inner: F) -> Self {
        Self {
            inner,
            block_next_put: AtomicBool::new(false),
            put_blocked: AtomicBool::new(false),
            put_started: tokio::sync::Notify::new(),
            release_put: tokio::sync::Notify::new(),
        }
    }

    pub fn block_next_put(&self) {
        self.block_next_put.store(true, Ordering::SeqCst);
    }

    pub async fn wait_for_blocked_put(&self) {
        while !self.put_blocked.load(Ordering::SeqCst) {
            self.put_started.notified().await;
        }
    }

    pub fn release_blocked_put(&self) {
        self.release_put.notify_one();
    }
}

#[async_trait]
impl<F> ironclaw_filesystem::RootFilesystemDouble for BlockingTurnStatePutFilesystem<F>
where
    F: RootFilesystem,
{
    fn inner(&self) -> Option<&dyn RootFilesystem> {
        Some(&self.inner)
    }

    async fn put(
        &self,
        path: &VirtualPath,
        entry: Entry,
        cas: CasExpectation,
    ) -> Result<RecordVersion, FilesystemError> {
        if self.block_next_put.swap(false, Ordering::SeqCst) {
            self.put_blocked.store(true, Ordering::SeqCst);
            self.put_started.notify_one();
            self.release_put.notified().await;
            self.put_blocked.store(false, Ordering::SeqCst);
        }
        self.inner.put(path, entry, cas).await
    }
}
