//! What each boot stage lends a [`super::RuntimeModule`]: typed borrows, so
//! every context is constructible in a unit test without a substrate.

use std::sync::Arc;

use ironclaw_host_api::ids::UserId;
use ironclaw_product_contracts::hooks_catalog::HookCatalogSource;
use ironclaw_threads::ThreadScope;
use ironclaw_turn_runner::runtime::ProcessRuntimeSystem;

/// Stage 1 (substrate): the process system observers subscribe to, before
/// the planned runtime starts replaying.
pub(crate) struct SubstrateObserverStage<'a> {
    pub(crate) processes: &'a ProcessRuntimeSystem,
}

/// Stage 4 (surfaces): the runtime's serving identity.
pub(crate) struct RuntimeModuleContext<'a> {
    pub(crate) thread_scope: &'a ThreadScope,
    pub(crate) actor_user_id: &'a UserId,
}

/// Product-surface decoration: the identity the surface serves, and the
/// runtime the vertical surfaces assemble from (`None` in a harness, where
/// every vertical passes the surface through unchanged).
pub(crate) struct SurfaceDecorationContext<'a> {
    pub(crate) thread_scope: &'a ThreadScope,
    pub(crate) actor_user_id: &'a UserId,
    /// The Settings hook inventory, assembled with the loop's hook wiring.
    pub(crate) hook_catalog: &'a Arc<dyn HookCatalogSource>,
    pub(crate) runtime: Option<&'a crate::RebornRuntime>,
}
