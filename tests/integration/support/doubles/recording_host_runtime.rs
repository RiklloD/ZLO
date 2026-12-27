/// Test double substituting the production `HostRuntime` impl
/// (`DefaultHostRuntime`, `crates/kernel/ironclaw_host_runtime/src/production.rs`).
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use ironclaw_host_api::{ids::ApprovalRequestId, resource::ResourceScope};
use ironclaw_host_runtime::{
    HostRuntime, HostRuntimeError, RuntimeCapabilityOutcome, RuntimeInvocation,
};

pub(crate) struct RecordingHostRuntime {
    inner: Arc<dyn HostRuntime>,
    pending_approval_scopes: Arc<Mutex<HashMap<ApprovalRequestId, ResourceScope>>>,
}

impl RecordingHostRuntime {
    pub(crate) fn new(
        inner: Arc<dyn HostRuntime>,
        pending_approval_scopes: Arc<Mutex<HashMap<ApprovalRequestId, ResourceScope>>>,
    ) -> Self {
        Self {
            inner,
            pending_approval_scopes,
        }
    }
}

#[async_trait]
impl ironclaw_host_runtime::HostRuntimeDouble for RecordingHostRuntime {
    fn inner(&self) -> Option<&dyn HostRuntime> {
        Some(self.inner.as_ref())
    }

    async fn invoke_capability(
        &self,
        request: RuntimeInvocation,
    ) -> Result<RuntimeCapabilityOutcome, HostRuntimeError> {
        let scope = request.0.resource_scope.clone();
        let outcome = self.inner.invoke_capability(request).await?;
        if let RuntimeCapabilityOutcome::ApprovalRequired(gate) = &outcome {
            self.pending_approval_scopes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(gate.approval_request_id, scope);
        }
        Ok(outcome)
    }

    async fn spawn_capability(
        &self,
        request: RuntimeInvocation,
    ) -> Result<RuntimeCapabilityOutcome, HostRuntimeError> {
        let scope = request.0.resource_scope.clone();
        let outcome = self.inner.spawn_capability(request).await?;
        if let RuntimeCapabilityOutcome::ApprovalRequired(gate) = &outcome {
            self.pending_approval_scopes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(gate.approval_request_id, scope);
        }
        Ok(outcome)
    }

    /// C-JOURNEY: forward auth-resume to the real runtime. `auth_resume_capability`
    /// is a DEFAULTED trait method whose default fails loudly, so a wrapper
    /// that forgets to forward it fails visibly — this wrapper's missing
    /// forward was latent until the first auth→resolve→re-dispatch journey
    /// drove it. Mirrors `invoke_capability`'s ApprovalRequired scope
    /// recording because `auth_resume_json` can itself raise an approval gate.
    async fn auth_resume_capability(
        &self,
        request: ironclaw_host_runtime::RuntimeAuthResume,
    ) -> Result<RuntimeCapabilityOutcome, HostRuntimeError> {
        let scope = request.0.resource_scope.clone();
        let outcome = self.inner.auth_resume_capability(request).await?;
        if let RuntimeCapabilityOutcome::ApprovalRequired(gate) = &outcome {
            self.pending_approval_scopes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(gate.approval_request_id, scope);
        }
        Ok(outcome)
    }
}
