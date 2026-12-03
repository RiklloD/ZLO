//! History search over CLI transcripts and on-demand plugin bridge tools on the
//! product surface and CLI MCP bridge.
//!
//! Like `ComputerUseModule`, `decorate_product_surface` also registers this
//! slice's CLI bridge tools once the runtime's `cli_bridge` and `orchestrator`
//! are assembled.

use std::sync::Arc;

use ironclaw_product_contracts::surface::ProductSurface;

use super::{RuntimeModule, SurfaceDecorationContext};
use crate::RebornBuildError;

pub(super) struct HistoryAndPluginsModule;

impl RuntimeModule for HistoryAndPluginsModule {
    fn id(&self) -> &'static str {
        "history_and_plugins"
    }

    fn decorate_product_surface(
        &self,
        ctx: &SurfaceDecorationContext<'_>,
        surface: Arc<dyn ProductSurface>,
    ) -> Result<Arc<dyn ProductSurface>, RebornBuildError> {
        let Some(runtime) = ctx.runtime else {
            return Ok(surface);
        };
        // History search over CLI threads too: indexes their runtime
        // transcripts after each turn and on first search.
        let surface = ironclaw_assistant::orchestration::wrap_history_search(
            surface,
            runtime.orchestrator.clone(),
            runtime.product_thread_service(),
        );
        // ... and offer the history tool to CLI runs on the bridge's MCP route.
        if let (Some(bridge), Some(engine)) =
            (runtime.cli_bridge.as_ref(), runtime.orchestrator.as_ref())
        {
            ironclaw_assistant::orchestration::register_history_bridge_tool(
                bridge,
                engine,
                runtime.product_thread_service(),
            );
        }
        // ... and the installed plugins, found, loaded and run on demand.
        if let (Some(bridge), Some(engine)) =
            (runtime.cli_bridge.as_ref(), runtime.orchestrator.as_ref())
        {
            ironclaw_assistant::orchestration::register_plugin_bridge_tools(
                bridge,
                engine,
                Arc::new(crate::plugin_host::RuntimePluginHost::new(
                    Arc::clone(&runtime.host_runtime),
                    Arc::clone(&runtime.shared_extension_registry),
                    ironclaw_extension_host::capability_surface::ExtensionCapabilitySurfaceSource::new(
                        Some(Arc::clone(&runtime.extension_management)),
                    ),
                )),
            );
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
    async fn history_and_plugins_module_meets_the_conformance_contract() {
        assert_module_conformance(|| Box::new(HistoryAndPluginsModule)).await;
    }

    #[tokio::test]
    async fn without_a_runtime_the_surface_passes_through() {
        let harness = TestModuleHarness::new();
        assert_eq!(
            harness.decorated_trail(&HistoryAndPluginsModule).await,
            vec![STUB_SURFACE_LABEL]
        );
    }
}
