//! `t3_thread action="move"`: an agent carries a thread to a linked
//! computer. The host's peer links run the whole send backend to backend
//! (`PeerLinkService::carry_thread`: export here, arrival there, then this
//! copy marked moved); this side only refuses what must not travel yet.

use ironclaw_host_api::ids::ThreadId;
use serde_json::Value;

use crate::engine::{CallContext, Engine, Result};
use crate::error::OrchestratorError;
use crate::peer::peer_error;

impl Engine {
    /// Move `thread_id` to the linked computer `to_environment` (label or
    /// id). Refused for a thread that is working, for a thread asking to
    /// move itself during its own turn, and for an unattended caller.
    pub(crate) async fn carry_thread(
        &self,
        ctx: &CallContext,
        thread_id: &ThreadId,
        to_environment: &str,
    ) -> Result<Value> {
        let thread = self.owned_thread(thread_id, &ctx.scope).await?;
        if self.caller_unattended(ctx) {
            return Err(OrchestratorError::request(
                "move_needs_person",
                "Moving a thread to another computer needs a person present; ask them to move it.",
            ));
        }
        if *thread_id == ctx.thread_id && ctx.run_id.is_some() {
            return Err(OrchestratorError::request(
                "thread_running",
                "A thread cannot move itself during its own turn. Move it from another thread, \
                 or after this turn ends.",
            ));
        }
        if thread.is_running() {
            return Err(OrchestratorError::request(
                "thread_running",
                "This thread is still working (or waiting on you). Move it once the turn ends.",
            ));
        }
        self.refuse_moved(thread_id).await?;
        self.peers()?
            .carry_thread(thread_id.as_str(), to_environment)
            .await
            .map_err(peer_error)
    }
}
