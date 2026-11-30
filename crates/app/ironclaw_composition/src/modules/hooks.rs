//! The hooks vertical: the Settings hook inventory on the product surface.
//!
//! Hook activation, projection, live per-run install and the catalog itself
//! are owned by `ironclaw_extension_manager::hooks`; the loop stage wires the
//! dispatcher factory and builds the catalog. This module only plugs the
//! read-only hooks view onto the canonical surface.

use std::sync::Arc;

use ironclaw_assistant::hooks_page::HooksPageSurface;
use ironclaw_product_contracts::surface::ProductSurface;

use super::{RuntimeModule, SurfaceDecorationContext};
use crate::RebornBuildError;

pub(super) struct HooksModule;

impl RuntimeModule for HooksModule {
    fn id(&self) -> &'static str {
        "hooks"
    }

    /// Answers `HOOK_CATALOG_VIEW` from the runtime's hook catalog; every
    /// other request passes through.
    fn decorate_product_surface(
        &self,
        ctx: &SurfaceDecorationContext<'_>,
        surface: Arc<dyn ProductSurface>,
    ) -> Result<Arc<dyn ProductSurface>, RebornBuildError> {
        Ok(Arc::new(HooksPageSurface::new(
            surface,
            Arc::clone(ctx.hook_catalog),
        )))
    }
}

#[cfg(test)]
mod tests {
    use ironclaw_product_contracts::hooks_catalog::{HOOK_CATALOG_VIEW, HookCatalog};
    use ironclaw_product_contracts::surface::{ProductSurfaceCaller, ProductSurfaceQueryRequest};

    use super::super::test_support::{TestModuleHarness, assert_module_conformance};
    use super::*;

    #[tokio::test]
    async fn hooks_module_meets_the_conformance_contract() {
        assert_module_conformance(|| Box::new(HooksModule)).await;
    }

    #[tokio::test]
    async fn hooks_view_is_answered_by_the_module_and_never_reaches_the_inner_surface() {
        let harness = TestModuleHarness::new();
        let surface = HooksModule
            .decorate_product_surface(&harness.decoration_context(), harness.stub_surface())
            .expect("decorate");
        let caller = ProductSurfaceCaller::new(
            harness.thread_scope.tenant_id.clone(),
            harness.actor_user_id.clone(),
            Some(harness.thread_scope.agent_id.clone()),
            None,
        );
        let page = surface
            .query(
                caller,
                ProductSurfaceQueryRequest {
                    view_id: HOOK_CATALOG_VIEW.id.to_string(),
                    input: serde_json::Value::Null,
                    cursor: None,
                    limit: None,
                },
            ) // safety: ProductSurface::query, not a DB operation
            .await
            .expect("hooks view answered");
        let [item] = page.items.as_slice() else {
            panic!("one catalog item, got {:?}", page.items);
        };
        let catalog: HookCatalog = serde_json::from_value(item.clone()).expect("catalog shape");
        let expected = harness.hook_catalog.catalog(&harness.actor_user_id).await;
        assert_eq!(catalog, expected);
        assert!(
            harness.trail.lock().expect("trail").is_empty(),
            "the hooks view must not fall through to the inner surface"
        );
    }
}
