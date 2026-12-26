//! What a claimed call carries beyond its turn: the CLI's own id for it, and
//! whether its owner is asked whatever the profile allows.

use ironclaw_host_api::ids::ThreadId;
use serde_json::Value;

use super::{CallClaim, CliBridge, ToolDecision};

impl CallClaim {
    pub fn with_call_id(mut self, call_id: Option<String>) -> Self {
        self.call_id = call_id;
        self
    }

    /// The CLI shows this call itself (a gate held on ZLO's own route).
    pub(crate) fn already_drawn(mut self) -> Self {
        self.drawn = true;
        self
    }
}

impl CliBridge {
    /// [`Self::request_approval`] for a call that a "Full access" profile
    /// does not cover: one that changes what agents may do without asking.
    /// Its owner answers each time.
    pub async fn request_approval_always(
        &self,
        thread: &ThreadId,
        run_id: &str,
        tool_name: &str,
        input: &Value,
    ) -> ToolDecision {
        let claim = CallClaim {
            always_asks: true,
            ..self.claim_call(thread, run_id)
        };
        self.decide_call(thread, run_id, tool_name, input, None, claim)
            .await
    }
}
