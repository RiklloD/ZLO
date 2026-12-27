//! The `t3_*` orchestrator tools as synthetic loop capabilities. Each call
//! acts on the thread the run belongs to, as the run's acting user; the
//! engine answers with its JSON document (errors included), which becomes
//! the model-visible result.
//!
//! Every one is declared mutating: the engine registers the calling thread on
//! each call, and the family delegates, messages, forks, merges, queues,
//! schedules, and cancels threads. So the synthetic dispatch boundary passes
//! each call through the ordinary approval gate before this handler runs
//! (auto-approve on: it runs; off: the user is asked), and a run nobody can
//! approve for is never offered them.

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_host_api::{
    dispatch::CapabilityDisplayOutputPreview,
    ids::{InvocationId, UserId},
    resolution::Resolution,
};
use ironclaw_loop_contracts::{
    AgentLoopHostError, AgentLoopHostErrorKind, CapabilityProgress, resolution,
};
use ironclaw_loop_host::{
    CapabilityResultWrite, DurablePersistence, SyntheticApproval, SyntheticCapability,
    SyntheticCapabilityDescriptor, SyntheticCapabilityEffect, SyntheticCapabilityHandler,
    SyntheticCapabilityInvocation,
};
use ironclaw_orchestrator::engine::{CallContext, Engine};
use ironclaw_orchestrator::model::ThreadScope;
use ironclaw_orchestrator::tools::TOOLS;
use ironclaw_product_contracts::games::{GAME_TOOL, GameAction};

fn orchestrator_capability_id(tool_name: &str) -> String {
    format!("builtin.{tool_name}")
}

/// Build the orchestrator tools (`TOOLS`, `t3_schedule` included) for one run's capability surface.
///
/// `unattended`: the host decided nobody started this run by hand (its
/// surface policy is unattended: a trigger fire, an unbound run, an
/// orchestrator schedule's turn). Every subagent it delegates and every
/// turn it sends or queues into another thread is then unattended too.
pub fn orchestrator_capabilities(
    engine: Arc<Engine>,
    fallback_user_id: UserId,
    unattended: bool,
) -> Result<Vec<SyntheticCapability>, AgentLoopHostError> {
    TOOLS
        .iter()
        .map(|tool| {
            Ok(SyntheticCapability::new(
                SyntheticCapabilityDescriptor::new(
                    &orchestrator_capability_id(tool.name),
                    tool.name,
                    tool.description,
                    (tool.schema)(),
                    SyntheticCapabilityEffect::Mutating(approval(tool.name)),
                )?,
                Arc::new(OrchestratorToolHandler {
                    name: tool.name,
                    engine: Arc::clone(&engine),
                    fallback_user_id: fallback_user_id.clone(),
                    unattended,
                }),
            ))
        })
        .collect()
}

/// Fixed, interpolation-free approval gate text.
const APPROVAL_SUMMARY: &str = "this orchestrator action requires approval";
const SCRIPT_APPROVAL_SUMMARY: &str = "running this program requires approval";
const GAME_APPROVAL_SUMMARY: &str = "acting on this game requires approval";

/// How a call of `tool` asks. The program of a script stands whole in the
/// request (`ironclaw_capabilities::add_capability_input_display_hint`): the
/// person approves what they can read.
fn approval(tool: &str) -> SyntheticApproval {
    if tool == "zlo_script" {
        return SyntheticApproval::new(
            SCRIPT_APPROVAL_SUMMARY,
            "Run a program that uses the tools it names",
        )
        .except_reading(|input| {
            matches!(
                input.get("action").and_then(serde_json::Value::as_str),
                Some("guide" | "tools" | "check")
            )
        });
    }
    if tool == GAME_TOOL {
        // Looking at a game changes nothing. The first call that runs a command
        // of its folder names that command, or the bridge refuses it.
        return SyntheticApproval::with_input_reason(GAME_APPROVAL_SUMMARY, |input| {
            // Only a word the bridge knows is repeated.
            let action = GameAction::named(input)
                .and_then(|_| input["action"].as_str())
                .unwrap_or("act on it");
            let action = format!("{action}: the game in this thread's folder");
            match input["command"].as_str() {
                Some(command) => format!("{action}. It runs: {command}"),
                None => action,
            }
        })
        .except_reading(|input| GameAction::named(input).is_some_and(GameAction::reads_only));
    }
    let name = tool.to_string();
    SyntheticApproval::with_input_reason(APPROVAL_SUMMARY, move |input| {
        let programs = ["script", "uses", "input"]
            .iter()
            .any(|field| input.get(field).is_some_and(|given| !given.is_null()));
        if name == "t3_schedule" && programs {
            "Keep a program that runs by itself, with nobody present".to_string()
        } else {
            format!("Run the T3 orchestrator tool {name} (it can start, message, or stop threads)")
        }
    })
}

struct OrchestratorToolHandler {
    name: &'static str,
    engine: Arc<Engine>,
    fallback_user_id: UserId,
    /// The run's surface is unattended ([`orchestrator_capabilities`]).
    unattended: bool,
}

#[async_trait]
impl SyntheticCapabilityHandler for OrchestratorToolHandler {
    fn validate_provider_arguments(
        &self,
        arguments: &serde_json::Value,
    ) -> Result<(), AgentLoopHostError> {
        if arguments.is_object() || arguments.is_null() {
            Ok(())
        } else {
            Err(AgentLoopHostError::new(
                AgentLoopHostErrorKind::InvalidInvocation,
                "orchestrator tool arguments must be an object",
            ))
        }
    }

    async fn invoke(
        &self,
        invocation: SyntheticCapabilityInvocation,
    ) -> Result<Resolution, AgentLoopHostError> {
        let run = &invocation.run_context;
        let scope = ThreadScope {
            tenant_id: run.scope.tenant_id.clone(),
            user_id: run.acting_user_id(&self.fallback_user_id),
            agent_id: run.scope.agent_id.clone(),
            project_id: run.scope.project_id.clone(),
        };
        // silent-ok: an unknown thread is registered by call_tool; the route is only inherited.
        let route = self
            .engine
            .store()
            .thread(&run.thread_id)
            .await
            .ok()
            .flatten();
        let ctx = CallContext {
            thread_id: run.thread_id.clone(),
            scope,
            provider: route.as_ref().and_then(|t| t.provider.clone()),
            model: route.and_then(|t| t.model),
            // A subagent this call starts is drawn under this run's turn.
            run_id: Some(run.run_id.to_string()),
            unattended: self.unattended,
        };
        let output = self
            .engine
            .call_tool(self.name, &ctx, &invocation.input)
            .await;
        let summary = match output.get("ok") {
            Some(serde_json::Value::Bool(false)) => format!(
                "{} failed: {}",
                self.name,
                output["error"].as_str().unwrap_or("error")
            ),
            _ => format!("{} done", self.name),
        };
        let write = invocation
            .result_writer
            .write_capability_result(CapabilityResultWrite {
                run_context: &invocation.run_context,
                // A resumed call writes against the input it was approved for.
                input_ref: invocation
                    .request
                    .approval_resume
                    .as_ref()
                    .map_or(&invocation.request.input_ref, |resume| &resume.input_ref),
                // The call's own activity id: the identity its tool row has,
                // so the stored preview (and a delegate's task) is that row's.
                invocation_id: InvocationId::from_uuid(invocation.request.activity_id.as_uuid()),
                capability_id: &invocation.request.capability_id,
                display_preview: (self.name == "t3_delegate").then(|| delegate_preview(&output)),
                output,
                durable_persistence: DurablePersistence::Persist,
            })
            .await?;
        Ok(resolution::completed(
            write.result_ref,
            summary,
            CapabilityProgress::MadeProgress,
            false,
            write.byte_len,
            write.output_digest,
            write.model_observation,
        ))
    }
}

/// A `t3_delegate` result on its tool row: the task it started (`taskId`,
/// which the transcript pairs with that task's subagent row) or why it
/// started none.
fn delegate_preview(output: &serde_json::Value) -> CapabilityDisplayOutputPreview {
    let failed = output.get("ok") == Some(&serde_json::Value::Bool(false));
    let summary = if failed {
        output["message"]
            .as_str()
            .unwrap_or("The subagent did not start")
    } else {
        output["title"].as_str().unwrap_or("Subagent started")
    };
    CapabilityDisplayOutputPreview {
        output_summary: Some(summary.to_string()),
        output_preview: serde_json::json!({
            "ok": !failed,
            "taskId": output.get("taskId"),
            "childThreadId": output.get("childThreadId"),
        })
        .to_string(),
        output_kind: "json".to_string(),
        subtitle: None,
        truncated: false,
    }
}

#[cfg(test)]
#[path = "tools_tests.rs"]
mod tests;
