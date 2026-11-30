//! The extensions-UI vertical: plugin UI slots (listed from the live active
//! set, rendered through the product-origin capability path) and the
//! package-declared settings (`[[settings]]`) of active extensions.

use std::sync::Arc;

use ironclaw_assistant::extension_settings_page::ExtensionSettingsSurface;
use ironclaw_assistant::plugin_ui::PluginUiSurface;
use ironclaw_extension_manager::extension_settings_product_service::ExtensionSettingsProductService;
use ironclaw_extension_manager::plugin_ui_host::ExtensionPluginUiHost;
use ironclaw_product_contracts::surface::ProductSurface;

use super::{RuntimeModule, SurfaceDecorationContext};
use crate::RebornBuildError;
use crate::product_capability::RuntimeProductCapabilityInvoker;

pub(super) struct ExtensionsUiModule;

impl RuntimeModule for ExtensionsUiModule {
    fn id(&self) -> &'static str {
        "extensions_ui"
    }

    /// Plugin UI slots inside, extension settings outside.
    fn decorate_product_surface(
        &self,
        ctx: &SurfaceDecorationContext<'_>,
        surface: Arc<dyn ProductSurface>,
    ) -> Result<Arc<dyn ProductSurface>, RebornBuildError> {
        let Some(runtime) = ctx.runtime else {
            return Ok(surface);
        };
        let plugin_ui = ExtensionPluginUiHost::new(
            Arc::clone(&runtime.shared_extension_registry),
            Arc::clone(&runtime.extension_management),
            RuntimeProductCapabilityInvoker::from_runtime(runtime),
        );
        let surface = Arc::new(PluginUiSurface::new(surface, Arc::new(plugin_ui)));
        let settings = ExtensionSettingsProductService::new(
            Arc::clone(&runtime.shared_extension_registry),
            Arc::clone(&runtime.extension_settings),
            runtime.extension_management.clone(),
        );
        Ok(Arc::new(ExtensionSettingsSurface::new(
            surface,
            Arc::new(settings),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{
        STUB_SURFACE_LABEL, TestModuleHarness, assert_module_conformance,
    };
    use super::*;

    #[tokio::test]
    async fn extensions_ui_module_meets_the_conformance_contract() {
        assert_module_conformance(|| Box::new(ExtensionsUiModule)).await;
    }

    #[tokio::test]
    async fn without_a_runtime_the_surface_passes_through() {
        let harness = TestModuleHarness::new();
        assert_eq!(
            harness.decorated_trail(&ExtensionsUiModule).await,
            vec![STUB_SURFACE_LABEL]
        );
    }
}
