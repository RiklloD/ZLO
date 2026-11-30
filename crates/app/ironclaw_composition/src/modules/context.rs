//! What each boot stage lends a [`super::RuntimeModule`]: typed borrows, so
//! every context is constructible in a unit test without a substrate.

use ironclaw_host_api::ids::UserId;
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

/// Product-surface decoration: the identity the surface serves.
pub(crate) struct SurfaceDecorationContext<'a> {
    pub(crate) thread_scope: &'a ThreadScope,
    pub(crate) actor_user_id: &'a UserId,
}
