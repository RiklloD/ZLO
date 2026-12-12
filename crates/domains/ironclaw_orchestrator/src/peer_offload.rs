//! Sending a thread to a linked environment from the composer.

use serde_json::{Value, json};

use crate::engine::{CallContext, Engine, Result};
use crate::error::OrchestratorError;

/// What an empty composer asks the other machine to do.
const CONTINUE: &str = "Continue this thread's work from where the conversation stands. Finish \
    what is open, run the checks that apply, and report what you did and what is left.";

impl Engine {
    /// Send `thread` to a linked environment without a turn of its own: the
    /// same task an agent's `t3_delegate environment=… context="inherit"`
    /// starts (this conversation, this folder, this thread's route), asked
    /// by the person from the composer. `task` is what to do there; empty
    /// continues the work.
    pub async fn offload(
        &self,
        ctx: &CallContext,
        environment: &str,
        task: Option<&str>,
    ) -> Result<Value> {
        let environment = environment.trim();
        if environment.is_empty() || matches!(environment, "local" | "here" | "this") {
            return Err(OrchestratorError::invalid(
                "Name the linked computer to send this thread to.",
            ));
        }
        let link = self.resolve_link(environment).await?;
        let task = task
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or(CONTINUE);
        let input = json!({"task": task, "context": "inherit"});
        self.remote_delegate(ctx, &link, &input).await
    }
}
