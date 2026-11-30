//! The usage vertical: subscription usage windows for the Usage page, polled
//! on demand (`ironclaw_assistant::usage`, `ironclaw_usage`).

use std::sync::Arc;

use ironclaw_assistant::usage::UsageProductSurface;
use ironclaw_product_contracts::surface::ProductSurface;

use super::{RuntimeModule, SurfaceDecorationContext};
use crate::{RebornBuildError, RuntimeOperatorSecretValueStore};

pub(super) struct UsageModule;

impl RuntimeModule for UsageModule {
    fn id(&self) -> &'static str {
        "usage"
    }

    /// Answers the usage report and history views; everything else passes
    /// through.
    fn decorate_product_surface(
        &self,
        ctx: &SurfaceDecorationContext<'_>,
        surface: Arc<dyn ProductSurface>,
    ) -> Result<Arc<dyn ProductSurface>, RebornBuildError> {
        let Some(runtime) = ctx.runtime else {
            return Ok(surface);
        };
        let secrets = RuntimeOperatorSecretValueStore::shared(runtime.secret_store());
        let usage = ironclaw_usage::UsageMonitor::for_host(secrets);
        Ok(Arc::new(UsageProductSurface::new(surface, Arc::new(usage))))
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{
        STUB_SURFACE_LABEL, TestModuleHarness, assert_module_conformance,
    };
    use super::*;

    #[tokio::test]
    async fn usage_module_meets_the_conformance_contract() {
        assert_module_conformance(|| Box::new(UsageModule)).await;
    }

    #[tokio::test]
    async fn without_a_runtime_the_surface_passes_through() {
        let harness = TestModuleHarness::new();
        assert_eq!(
            harness.decorated_trail(&UsageModule).await,
            vec![STUB_SURFACE_LABEL]
        );
    }
}
