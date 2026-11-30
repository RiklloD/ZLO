//! The host consumers of the bound memory provider, derived from the provider
//! and its DECLARED lifecycle set. One derivation, shared by runtime assembly
//! and the integration harness, so the lifecycle gating cannot fork between
//! production and its tests. Provider-neutral: which concrete provider is bound
//! is composition's choice; this only sees `Arc<dyn MemoryService>`.

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_extension_contracts::memory::{MemoryDescriptor, MemoryLifecycleHook};
use ironclaw_host_runtime::MemoryBackedUserProfileSource;
use ironclaw_host_runtime::memory_context::ProductionMemoryPromptContextService;
use ironclaw_loop_contracts::{LoopRunContext, MemoryPromptContextService, UserProfileContext};
use ironclaw_memory::MemoryService;

use crate::HostUserProfileSource;

#[async_trait]
impl HostUserProfileSource for MemoryBackedUserProfileSource {
    async fn resolve_user_profile(
        &self,
        run_context: &LoopRunContext,
    ) -> Option<UserProfileContext> {
        MemoryBackedUserProfileSource::resolve_user_profile(self, run_context).await
    }
}

/// - `memory_context_service` — the prompt-context adapter (itself queries
///   only the declared retrieval lanes; `None` when no provider is bound).
/// - `after_turn_memory_writer` — `None` unless `record_interaction` is
///   declared, so the after-turn seam is skipped entirely.
/// - `user_profile_source` — `None` unless `profile_read` is declared; the
///   caller substitutes the empty source.
pub struct MemoryLifecycleConsumers {
    pub memory_context_service: Option<Arc<dyn MemoryPromptContextService>>,
    pub after_turn_memory_writer: Option<Arc<dyn MemoryService>>,
    pub user_profile_source: Option<Arc<dyn HostUserProfileSource>>,
}

/// Derive the host-side memory consumers from the resolved provider + its
/// declared lifecycle. An undeclared hook is never wired, so it is never
/// called (F3/F8).
pub fn memory_lifecycle_consumers(
    provider: Option<Arc<dyn MemoryService>>,
    lifecycle: &MemoryDescriptor,
) -> MemoryLifecycleConsumers {
    let memory_context_service = provider.clone().map(|provider| {
        Arc::new(ProductionMemoryPromptContextService::new(
            provider,
            lifecycle.clone(),
        )) as Arc<dyn MemoryPromptContextService>
    });
    let after_turn_memory_writer = provider
        .clone()
        .filter(|_| lifecycle.declares(MemoryLifecycleHook::RecordInteraction));
    let user_profile_source = provider
        .filter(|_| lifecycle.declares(MemoryLifecycleHook::ProfileRead))
        .map(|provider| {
            Arc::new(MemoryBackedUserProfileSource::new(provider)) as Arc<dyn HostUserProfileSource>
        });
    MemoryLifecycleConsumers {
        memory_context_service,
        after_turn_memory_writer,
        user_profile_source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct InertMemoryService;
    impl MemoryService for InertMemoryService {}

    fn inert_provider() -> Arc<dyn MemoryService> {
        Arc::new(InertMemoryService)
    }

    /// F3/F8 regression at the production wiring seam: a lifecycle hook the
    /// bound provider's manifest does not declare is never WIRED — the
    /// after-turn writer and profile source exist only when their hooks are
    /// declared, and no provider wires nothing at all. (The context adapter
    /// is wired whenever a provider exists; it gates its two retrieval lanes
    /// internally — covered by the host-runtime caller tests.)
    #[test]
    fn lifecycle_consumers_wire_only_declared_hooks() {
        let unbound = memory_lifecycle_consumers(None, &MemoryDescriptor::default());
        assert!(unbound.memory_context_service.is_none());
        assert!(unbound.after_turn_memory_writer.is_none());
        assert!(unbound.user_profile_source.is_none());

        let empty =
            memory_lifecycle_consumers(Some(inert_provider()), &MemoryDescriptor::default());
        assert!(
            empty.memory_context_service.is_some(),
            "the context adapter self-gates its lanes"
        );
        assert!(empty.after_turn_memory_writer.is_none());
        assert!(empty.user_profile_source.is_none());

        let full = memory_lifecycle_consumers(
            Some(inert_provider()),
            &MemoryDescriptor {
                lifecycle: MemoryLifecycleHook::ALL.to_vec(),
                ..MemoryDescriptor::default()
            },
        );
        assert!(full.memory_context_service.is_some());
        assert!(full.after_turn_memory_writer.is_some());
        assert!(full.user_profile_source.is_some());
    }
}
