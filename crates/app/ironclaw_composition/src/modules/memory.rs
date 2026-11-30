//! The Memory vertical's product surface: the Memory page (local documents +
//! Supermemory), Settings → Keys, the CLI memory tools, and the hooks page
//! that lists the memory upkeep hook. The page behavior is
//! `ironclaw_assistant::memory_page` / `hooks_page`; the parts it reads are
//! built in boot stage 3 (`runtime/stage_loop_memory.rs`).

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
        // A context without memory inputs (a module harness) serves the
        // inner surface unchanged.
        let Some(memory) = ctx.memory.as_ref() else {
            return Ok(surface);
        };
        let parts = memory.parts.clone();
        let surface = ironclaw_assistant::memory_page::wrap(
            surface,
            parts.documents,
            parts.supermemory,
            memory.profiles.clone(),
            Arc::clone(&memory.secrets),
            memory.cli_bridge,
        );
        Ok(Arc::new(
            ironclaw_assistant::hooks_page::HooksPageSurface::new(surface, parts.hooks),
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
    async fn without_memory_inputs_the_surface_passes_through() {
        let harness = TestModuleHarness::new();
        assert_eq!(
            harness.decorated_trail(&MemoryModule).await,
            vec![STUB_SURFACE_LABEL]
        );
    }
}
