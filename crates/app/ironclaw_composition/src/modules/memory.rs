//! The Memory vertical's product surface: the Memory page (local documents +
//! Supermemory), Settings → Keys, and the CLI memory tools. The page behavior
//! is `ironclaw_assistant::memory_page`; the parts it reads are built in boot
//! stage 3 (`runtime/stage_loop_memory.rs`). (The Hooks page is owned by the
//! sibling `hooks` vertical module.)

use std::sync::Arc;

use ironclaw_product_contracts::surface::ProductSurface;

use super::{RuntimeModule, SurfaceDecorationContext};
use crate::RebornBuildError;

pub(super) struct MemoryModule;

impl RuntimeModule for MemoryModule {
    fn id(&self) -> &'static str {
        "memory"
    }

    fn decorate_product_surface(
        &self,
        ctx: &SurfaceDecorationContext<'_>,
        surface: Arc<dyn ProductSurface>,
    ) -> Result<Arc<dyn ProductSurface>, RebornBuildError> {
        let Some(runtime) = ctx.runtime else {
            return Ok(surface);
        };
        let parts = runtime.memory_page.clone();
        Ok(ironclaw_assistant::memory_page::wrap(
            surface,
            parts.documents,
            parts.supermemory,
            runtime.orchestrator.clone(),
            crate::RuntimeOperatorSecretValueStore::shared(runtime.secret_store()),
            runtime.cli_bridge.as_deref(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{
        STUB_SURFACE_LABEL, TestModuleHarness, assert_module_conformance,
    };
    use super::*;

    #[tokio::test]
    async fn memory_module_meets_the_conformance_contract() {
        assert_module_conformance(|| Box::new(MemoryModule)).await;
    }

    #[tokio::test]
    async fn without_a_runtime_the_surface_passes_through() {
        let harness = TestModuleHarness::new();
        assert_eq!(
            harness.decorated_trail(&MemoryModule).await,
            vec![STUB_SURFACE_LABEL]
        );
    }
}
