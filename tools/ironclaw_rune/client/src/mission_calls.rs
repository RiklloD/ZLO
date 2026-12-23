//! Mission Control HTTP calls (`GET/POST /api/webchat/v2/mission/*`).

use ironclaw_product_contracts::mission::{
    MissionAck, MissionAttentionMarkRequest, MissionAttentionResponse, MissionDateRequest,
    MissionLedgerPage, MissionLedgerRequest, MissionMap, MissionMarkReadRequest,
    MissionNovaThreadResponse, MissionPresentDirective, MissionSettleRequest, MissionStartRequest,
    MissionStartResponse,
};
use serde_json::json;

use crate::api::{Client, V2, seg};
use crate::error::ClientError;
use crate::profile_calls::document;

impl Client {
    /// Whole Mission Control tree (profiles, open/unread/read/parked projects,
    /// tasks, subagent counts, settled notches, joined attention list).
    pub async fn mission_map(&self) -> Result<MissionMap, ClientError> {
        document(self.get(&format!("{V2}/mission/map")).await?)
    }

    /// Backend-joined "needs you" queue across all five live gate sources.
    pub async fn mission_attention(&self) -> Result<MissionAttentionResponse, ClientError> {
        document(self.get(&format!("{V2}/mission/attention")).await?)
    }

    /// Paginated, searchable settled project history, of one profile or all.
    pub async fn mission_ledger(
        &self,
        req: &MissionLedgerRequest,
    ) -> Result<MissionLedgerPage, ClientError> {
        let mut asked: Vec<String> = Vec::new();
        if let Some(profile_id) = req.profile_id.as_deref() {
            asked.push(format!("profile_id={}", seg(profile_id)));
        }
        if let Some(q) = req.query.as_deref().filter(|s| !s.trim().is_empty()) {
            asked.push(format!("query={}", seg(q)));
        }
        if let Some(cursor) = req.cursor.as_deref() {
            asked.push(format!("cursor={}", seg(cursor)));
        }
        if let Some(limit) = req.limit {
            asked.push(format!("limit={limit}"));
        }
        let path = format!("{V2}/mission/ledger?{}", asked.join("&"));
        document(self.get(&path).await?)
    }

    /// Mark an attention item `seen` or `nudged`.
    pub async fn mission_mark_attention(
        &self,
        req: &MissionAttentionMarkRequest,
    ) -> Result<MissionAck, ClientError> {
        self.post(&format!("{V2}/mission/attention/mark"), req)
            .await
            .and_then(document)
    }

    /// Mark one project (and its tasks) read (`visited_at`).
    pub async fn mission_mark_read(
        &self,
        req: &MissionMarkReadRequest,
    ) -> Result<MissionAck, ClientError> {
        self.post(&format!("{V2}/mission/projects/read"), req)
            .await
            .and_then(document)
    }

    /// Settle or unsettle (undo) one or more projects.
    pub async fn mission_settle(
        &self,
        req: &MissionSettleRequest,
    ) -> Result<MissionAck, ClientError> {
        self.post(&format!("{V2}/mission/projects/settle"), req)
            .await
            .and_then(document)
    }

    /// Keep, move or drop a day ahead.
    pub async fn mission_date(&self, req: &MissionDateRequest) -> Result<MissionAck, ClientError> {
        self.post(&format!("{V2}/mission/dates"), req)
            .await
            .and_then(document)
    }

    /// Start a new project (root thread + goal + first prompt) in a profile.
    pub async fn mission_start(
        &self,
        req: &MissionStartRequest,
    ) -> Result<MissionStartResponse, ClientError> {
        self.post(&format!("{V2}/mission/start"), req)
            .await
            .and_then(document)
    }

    /// Ensure the caller's hidden `nova` profile and persistent Nova thread exist.
    pub async fn mission_nova_thread(&self) -> Result<MissionNovaThreadResponse, ClientError> {
        self.post(&format!("{V2}/mission/nova/thread"), &json!({}))
            .await
            .and_then(document)
    }

    /// Emit a UI presentation directive over the mission hint stream.
    pub async fn mission_present(
        &self,
        directive: &MissionPresentDirective,
    ) -> Result<MissionAck, ClientError> {
        self.post(&format!("{V2}/mission/present"), directive)
            .await
            .and_then(document)
    }
}
