//! The composer's "send to a linked computer" (`orchestrator.thread_offload`).

use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::ThreadScope;
use ironclaw_product_contracts::orchestration::OrchestratorOffloadRequest;
use serde_json::Value;

use super::OrchestratedProductSurface;

impl OrchestratedProductSurface {
    /// Send the caller's own thread to a linked environment as one task.
    pub(super) async fn offload(
        &self,
        req: OrchestratorOffloadRequest,
        scope: &ThreadScope,
    ) -> Result<Value, OrchestratorError> {
        let thread = self.owned(&req.thread_id, scope).await?;
        self.engine
            .offload(
                &Self::ctx(&thread, scope),
                &req.environment,
                req.task.as_deref(),
            )
            .await
    }
}
