//! The CLI manager and linked-computer tools on the CLI MCP bridge: what
//! coding-agent CLIs ZLO runs threads on (and each thread's route), and the
//! computers this ZLO links to.
//!
//! Like `HistoryAndPluginsModule`, `decorate_product_surface` registers this
//! slice's CLI bridge tools once the runtime's `cli_bridge` and
//! `orchestrator` are assembled; the surface passes through unchanged.

use std::sync::Arc;

use ironclaw_product_contracts::surface::ProductSurface;

use super::{RuntimeModule, SurfaceDecorationContext};
use crate::RebornBuildError;

pub(super) struct HostManagementModule;

impl RuntimeModule for HostManagementModule {
    fn id(&self) -> &'static str {
        "host_management"
    }

    fn decorate_product_surface(
        &self,
        ctx: &SurfaceDecorationContext<'_>,
        surface: Arc<dyn ProductSurface>,
    ) -> Result<Arc<dyn ProductSurface>, RebornBuildError> {
        let Some(runtime) = ctx.runtime else {
            return Ok(surface);
        };
        if let (Some(bridge), Some(engine)) =
            (runtime.cli_bridge.as_ref(), runtime.orchestrator.as_ref())
        {
            ironclaw_assistant::orchestration::register_cli_manager_bridge_tool(bridge, engine);
            ironclaw_assistant::orchestration::register_environments_bridge_tool(bridge, engine);
        }
        Ok(surface)
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{
        STUB_SURFACE_LABEL, TestModuleHarness, assert_module_conformance,
    };
    use super::*;

    #[tokio::test]
    async fn host_management_module_meets_the_conformance_contract() {
        assert_module_conformance(|| Box::new(HostManagementModule)).await;
    }

    #[tokio::test]
    async fn without_a_runtime_the_surface_passes_through() {
        let harness = TestModuleHarness::new();
        assert_eq!(
            harness.decorated_trail(&HostManagementModule).await,
            vec![STUB_SURFACE_LABEL]
        );
    }
}
