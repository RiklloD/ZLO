//! The composer's "send to a linked computer" (`orchestrator.thread_offload`).

use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::ThreadScope;
use ironclaw_orchestrator::peer_offload::OffloadFile;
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
        let files: Vec<OffloadFile> = req
            .attachments
            .into_iter()
            .map(|f| OffloadFile {
                name: f.name,
                data: f.data,
            })
            .collect();
        self.engine
            .offload(
                &Self::ctx(&thread, scope),
                &req.environment,
                req.task.as_deref(),
                &files,
            )
            .await
    }
}
