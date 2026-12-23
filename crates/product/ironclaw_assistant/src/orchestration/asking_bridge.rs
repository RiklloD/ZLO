//! `ask_user` for the coding agents: the question tool ZLO's own agents have
//! ([`crate::native_questions`]), on the CLI bridge's MCP route.
//!
//! The CLIs' own ways to ask cannot be relied on: Claude Code offers
//! `AskUserQuestion` only to a host that also answers its permission prompts,
//! and Codex keeps `request_user_input` to its plan mode. An agent without a
//! tool ends its turn with the question in prose, where nothing shows that it
//! waits. One tool for all of them asks the same way everywhere: the form in
//! the thread, the question in Mission Control and on the phone.

use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_cli_providers::bridge::{CliBridge, QuestionOutcome, SessionGrant};
use ironclaw_cli_providers::bridge_tools::{BridgeCallApproval, BridgeToolProvider};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::ThreadRecord;
use serde_json::{Value, json};

use super::cli_manager_bridge::{tool_answer, tool_error};
use crate::native_questions::{
    ASK_USER_TOOL_NAME, ask_user_mcp_tool, form_from_arguments, tool_output,
};

/// How long a call waits for the person before the question is parked
/// ([`super::parked`]). Claude Code only waits meanwhile, and its context
/// stays in the provider's cache for five minutes: an answer within them is
/// the cheapest there is.
const WAITS: Duration = Duration::from_secs(270);
/// Codex hands control back to its model after half a minute, and asks it
/// again and again; what the other CLIs do is not known.
const WAITS_ELSEWHERE: Duration = Duration::from_secs(25);

struct AskingBridgeTool {
    engine: Weak<Engine>,
    bridge: Weak<CliBridge>,
    /// Tests: how long a call waits.
    waits: Option<Duration>,
}

/// Offer `ask_user` to CLI sessions through the bridge's MCP route.
pub fn register_asking_bridge_tool(bridge: &Arc<CliBridge>, engine: &Arc<Engine>) {
    register(bridge, engine, None);
}

fn register(bridge: &Arc<CliBridge>, engine: &Arc<Engine>, waits: Option<Duration>) {
    bridge.add_tool_provider(Arc::new(AskingBridgeTool {
        engine: Arc::downgrade(engine),
        bridge: Arc::downgrade(bridge),
        waits,
    }));
}

const UNREADABLE: &str = "Nothing was asked. Send one to four `questions`, each with its `question` \
     and, for a choice, two to eight `options` with a `label` each.";

const HELPER: &str = "Nothing was asked: you work for another agent, not for the person. Put the \
     question in your report, with the options and the one you would take; the agent that handed \
     you this decides, or asks.";

impl AskingBridgeTool {
    /// `thread` does a task another agent handed over: that agent has the
    /// whole picture and the person's ear, and waits for a report.
    async fn helps_another(&self, thread: &ThreadRecord) -> bool {
        let Some(engine) = self.engine.upgrade() else {
            return false;
        };
        match engine.store().task_for_child(&thread.thread_id).await {
            Ok(task) => task.is_some(),
            Err(error) => {
                tracing::debug!(%error, "ask_user: whose task this is was not read");
                false
            }
        }
    }
}

#[async_trait]
impl BridgeToolProvider for AskingBridgeTool {
    fn provider_id(&self) -> Option<&'static str> {
        Some("asking")
    }

    fn tools(&self) -> Vec<Value> {
        vec![ask_user_mcp_tool()]
    }

    fn handles(&self, name: &str) -> bool {
        name == ASK_USER_TOOL_NAME
    }

    /// The person is asked by the call itself, and may leave it unanswered.
    async fn call_approval(&self, _grant: &SessionGrant, _name: &str) -> BridgeCallApproval {
        BridgeCallApproval::Allow
    }

    async fn call(&self, _thread: &ThreadRecord, _name: &str, _arguments: &Value) -> Value {
        tool_error("no_turn", "A question needs a turn that waits for it.")
    }

    async fn call_in_run(
        &self,
        thread: &ThreadRecord,
        run_id: &str,
        _name: &str,
        arguments: &Value,
    ) -> Value {
        let Some(form) = form_from_arguments(arguments) else {
            return tool_error("invalid_questions", UNREADABLE);
        };
        let Some(bridge) = self.bridge.upgrade() else {
            return tool_error("unavailable", "Nobody can be asked right now.");
        };
        if self.helps_another(thread).await {
            return tool_error("not_yours_to_ask", HELPER);
        }
        let waits = self.waits.unwrap_or(match thread.runtime_id.as_str() {
            "claude-cli" => WAITS,
            _ => WAITS_ELSEWHERE,
        });
        // The CLI may give up on the call: dropped with it, `_here` ends the
        // question, whose own record is closed by the task below.
        let (_here, gone) = tokio::sync::oneshot::channel::<()>();
        let (thread, run) = (thread.thread_id.clone(), run_id.to_string());
        let claim = bridge.claim_call(&thread, &run);
        let asked = tokio::spawn(async move {
            let gone = async {
                let _ = gone.await; // silent-ok: only ever ends by being dropped
            };
            let (mut outcome, mut receipt) = bridge
                .ask_until(
                    &thread,
                    &run,
                    ASK_USER_TOOL_NAME,
                    form.clone(),
                    claim,
                    (gone, Some(waits)),
                )
                .await;
            // A steer that gave up waiting sends its words itself.
            if !receipt.claim() {
                outcome = QuestionOutcome::Declined;
            }
            receipt.delivered(matches!(outcome, QuestionOutcome::Replied(_)));
            match outcome.answer() {
                Some(answer) => tool_output(&form, Some(answer)),
                None => json!({"answered": false, "message": outcome.note()}),
            }
        });
        match asked.await {
            Ok(output) => tool_answer(&output, false),
            Err(error) => {
                tracing::debug!(%error, "ask_user: the question was dropped");
                tool_error("dropped", "The question was not put to the person.")
            }
        }
    }
}

#[cfg(test)]
#[path = "asking_bridge_tests.rs"]
mod tests;
