//! Sending a thread to a linked environment from the composer.

use ironclaw_product_contracts::peer::{PeerLinkSummary, PeerToolRequest};
use serde_json::{Value, json};

use crate::engine::{CallContext, Engine, Result};
use crate::error::OrchestratorError;
use crate::model::TaskRecord;
use crate::peer::RemoteTaskRecord;

/// What an empty composer asks the other machine to do.
const CONTINUE: &str = "Continue this thread's work from where the conversation stands. Finish \
    what is open, run the checks that apply, and report what you did and what is left.";

/// A file that travels with the task: its name and base64 contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffloadFile {
    pub name: String,
    pub data: String,
}

/// Most bytes of attached files (base64) one send carries.
pub const OFFLOAD_FILES_MAX: usize = 14 * 1024 * 1024;

impl Engine {
    /// Send `thread` to a linked environment without a turn of its own: the
    /// same task an agent's `t3_delegate environment=… context="inherit"`
    /// starts (this conversation, this folder, this thread's route), asked
    /// by the person from the composer. `task` is what to do there; empty
    /// continues the work. `files` travel with it.
    ///
    /// While a task of this thread is still running there, what was typed
    /// goes to that task instead (`t3_thread send`): the person is talking
    /// to the work under way, not starting a second one.
    pub async fn offload(
        &self,
        ctx: &CallContext,
        environment: &str,
        task: Option<&str>,
        files: &[OffloadFile],
    ) -> Result<Value> {
        let environment = environment.trim();
        if environment.is_empty() || matches!(environment, "local" | "here" | "this") {
            return Err(OrchestratorError::invalid(
                "Name the linked computer to send this thread to.",
            ));
        }
        if files.iter().map(|f| f.data.len()).sum::<usize>() > OFFLOAD_FILES_MAX {
            return Err(OrchestratorError::invalid(format!(
                "The attached files are too large to send along ({} MB together at most).",
                OFFLOAD_FILES_MAX / (1024 * 1024)
            )));
        }
        let link = self.resolve_link(environment).await?;
        let typed = task.map(str::trim).filter(|t| !t.is_empty());
        if let Some((running, record)) = self.running_there(ctx, &link).await? {
            let Some(message) = typed else {
                return Err(OrchestratorError::request(
                    "already_running",
                    format!(
                        "This thread's task on {} is still running. Type what to tell it, or \
                         stop it first.",
                        link.label
                    ),
                ));
            };
            if let Some(view) = self
                .steer_there(ctx, &link, &running, &record, message)
                .await?
            {
                return Ok(view);
            }
            // It finished meanwhile: what was typed starts the next task.
        }
        let mut input = json!({"task": typed.unwrap_or(CONTINUE), "context": "inherit"});
        if !files.is_empty() {
            input["attachments"] = files
                .iter()
                .map(|f| json!({"name": f.name, "data": f.data}))
                .collect();
        }
        self.remote_delegate(ctx, &link, &input).await
    }

    /// This thread's task still running on `link`, with where it runs there.
    async fn running_there(
        &self,
        ctx: &CallContext,
        link: &PeerLinkSummary,
    ) -> Result<Option<(TaskRecord, RemoteTaskRecord)>> {
        for task in self.store().tasks_for_parent(&ctx.thread_id, true).await? {
            if let Some(record) = self.store().remote_task(&task.id).await?
                && record.environment_id == link.environment_id
                && record.remote_task_id.is_some()
                && !record.cancel_pending
            {
                return Ok(Some((task, record)));
            }
        }
        Ok(None)
    }

    /// Hand `message` to the task running on `link`. `None` when it is no
    /// longer running there (the caller starts a new task instead).
    async fn steer_there(
        &self,
        ctx: &CallContext,
        link: &PeerLinkSummary,
        task: &TaskRecord,
        record: &RemoteTaskRecord,
        message: &str,
    ) -> Result<Option<Value>> {
        // Its thread there, or the task itself where the two are one.
        let thread = record
            .remote_thread_id
            .as_deref()
            .or(record.remote_task_id.as_deref())
            .unwrap_or_default();
        let request = PeerToolRequest {
            input: json!({"action": "send", "thread": thread, "message": message}),
            mode_limit: self.caller_mode(&ctx.thread_id).await,
            caller_key: crate::peer::caller_key(&ctx.thread_id),
            origin_label: String::new(),
            unattended: Some(false),
            devices: None,
        };
        let answer = self
            .peers()?
            .call_tool(&link.environment_id, "t3_thread", request)
            .await
            .map_err(|e| OrchestratorError::request(e.code(), e.to_string()))?;
        if answer["ok"] == Value::Bool(false) {
            if answer["error"] == "not_running" {
                return Ok(None);
            }
            return Err(OrchestratorError::request(
                "peer_refused",
                answer["message"]
                    .as_str()
                    .unwrap_or("the other machine did not take the message")
                    .to_string(),
            ));
        }
        Ok(Some(json!({
            "taskId": task.id.as_str(),
            "status": task.status.as_str(),
            "environment": link.label,
            "environmentId": link.environment_id,
            "steered": true,
            "message": format!(
                "Sent to the task running on {}. It gets the message when its current step ends.",
                link.label
            ),
        })))
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn the_size_refusal_names_the_real_limit() {
        let h = crate::tests::harness().await;
        let ctx = crate::tests::ctx("offload-big");
        let file = super::OffloadFile {
            name: "big.bin".into(),
            data: "A".repeat(super::OFFLOAD_FILES_MAX + 1),
        };
        let error = h
            .engine
            .offload(&ctx, "vps", None, &[file])
            .await
            .unwrap_err();
        assert!(error.to_string().contains("14 MB"), "{error}");
    }
}
