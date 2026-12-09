//! Image generation for CLI runs: the `generate_image` tool on the CLI MCP
//! bridge, made by the user's signed-in Antigravity CLI
//! (`ironclaw_assistant::image_gen`). The surface passes through unchanged.

use std::path::PathBuf;
use std::sync::Arc;

use ironclaw_cli_providers::antigravity::image_gen::HostImageGenerator;
use ironclaw_product_contracts::surface::ProductSurface;

use super::{RuntimeModule, SurfaceDecorationContext};
use crate::RebornBuildError;

pub(super) struct ImageGenModule;

impl RuntimeModule for ImageGenModule {
    fn id(&self) -> &'static str {
        "image_gen"
    }

    fn decorate_product_surface(
        &self,
        ctx: &SurfaceDecorationContext<'_>,
        surface: Arc<dyn ProductSurface>,
    ) -> Result<Arc<dyn ProductSurface>, RebornBuildError> {
        let (Some(runtime), Some(home)) = (
            ctx.runtime,
            std::env::var_os("HOME").filter(|h| !h.is_empty()),
        ) else {
            return Ok(surface);
        };
        if let Some(bridge) = runtime.cli_bridge.as_ref() {
            let home = PathBuf::from(home);
            ironclaw_assistant::image_gen::cli_bridge::register_image_gen_bridge_tools(
                bridge,
                Arc::new(HostImageGenerator::for_home(home.clone())),
                home.join(".ironclaw/attachments"),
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
    async fn image_gen_module_meets_the_conformance_contract() {
        assert_module_conformance(|| Box::new(ImageGenModule)).await;
    }

    #[tokio::test]
    async fn without_a_runtime_the_surface_passes_through() {
        let harness = TestModuleHarness::new();
        assert_eq!(
            harness.decorated_trail(&ImageGenModule).await,
            vec![STUB_SURFACE_LABEL]
        );
    }
}
