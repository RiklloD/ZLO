//! The `zlo_script` tool: run a program now, check one, find tools for one,
//! read how to write one.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ironclaw_host_api::script::{ScriptBuild, ScriptEnd, ScriptHost, ScriptOutcome, ScriptRequest};
use serde::Deserialize;
use serde_json::{Value, json};

use super::host::{RunHost, caller_of};
use super::{Uses, check_source, refuse_closed_thread, refused};
use crate::engine::{CallContext, Engine, Result};
use crate::error::OrchestratorError;

const DEFAULT_TIMEOUT_S: f64 = 120.0;
const MAX_TIMEOUT_S: f64 = 600.0;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct ScriptArgs {
    action: Option<String>,
    code: Option<String>,
    input: Option<Value>,
    uses: Option<Vec<String>>,
    timeout_s: Option<f64>,
    query: Option<String>,
    limit: Option<usize>,
    topic: Option<String>,
}

impl Engine {
    pub(crate) async fn script_tool(&self, ctx: &CallContext, a: ScriptArgs) -> Result<Value> {
        let thread = self.owned_thread(&ctx.thread_id, &ctx.scope).await?;
        refuse_closed_thread(&thread)?;
        let code = a.code.as_deref().unwrap_or_default();
        match a.action.as_deref().map(str::trim) {
            None | Some("" | "run") => self.script_run(ctx, code, &a).await,
            Some("check") => self.script_check(ctx, code, a.uses.clone()).await,
            Some("tools") => {
                let mut ctx = ctx.clone();
                ctx.unattended = self.caller_unattended(&ctx);
                let query = a.query.as_deref().unwrap_or_default();
                let tools = self
                    .find_script_tools(&caller_of(&ctx), query, a.limit)
                    .await;
                Ok(json!({"ok": true, "tools": tools}))
            }
            Some("guide") => {
                let topic = a.topic.as_deref().map(str::trim).filter(|t| !t.is_empty());
                let guide = self
                    .script_runner()?
                    .guide(topic)
                    .map_err(OrchestratorError::invalid)?;
                Ok(json!({"ok": true, "topic": topic, "guide": guide}))
            }
            Some(_) => Err(OrchestratorError::invalid(
                "action must be run, check, tools or guide",
            )),
        }
    }

    async fn script_run(&self, ctx: &CallContext, code: &str, a: &ScriptArgs) -> Result<Value> {
        check_source(code)?;
        let uses = Uses::of(code, a.uses.as_deref())?;
        let runner = self.script_runner()?;
        self.refuse_moved(&ctx.thread_id).await?;
        let engine = self
            .me
            .upgrade()
            .ok_or_else(|| OrchestratorError::request("shutting_down", "ZLO is closing."))?;
        let mut ctx = ctx.clone();
        ctx.unattended = self.caller_unattended(&ctx);
        let listed = uses.list();
        let host: Arc<dyn ScriptHost> = Arc::new(RunHost::for_turn(engine, ctx, uses));
        let seconds = a
            .timeout_s
            .filter(|seconds| seconds.is_finite())
            .unwrap_or(DEFAULT_TIMEOUT_S)
            .clamp(1.0, MAX_TIMEOUT_S);
        let request = ScriptRequest {
            source: code.to_string(),
            input: a.input.clone().unwrap_or(Value::Null),
            timeout: Duration::from_secs_f64(seconds),
            build: ScriptBuild::Once,
        };
        let started = Instant::now();
        let outcome = runner.run(request, host).await;
        tracing::debug!(
            took_ms = started.elapsed().as_millis() as u64,
            ran = outcome.is_ok(),
            "script answered"
        );
        let mut answer = match outcome {
            Ok(outcome) => outcome_view(outcome, seconds),
            Err(error) => refused(error)?,
        };
        answer["uses"] = json!(listed);
        Ok(answer)
    }
}

fn outcome_view(outcome: ScriptOutcome, seconds: f64) -> Value {
    let mut view = json!({
        "ok": true,
        "status": "completed",
        "output": outcome.output,
        "log": outcome.log,
        "calls": outcome.calls,
        "compileMs": outcome.compile_ms,
        "runMs": outcome.run_ms,
    });
    let failure = match outcome.end {
        ScriptEnd::Completed => return view,
        ScriptEnd::Failed { code, message } => ("failed", code, message),
        ScriptEnd::TimedOut => (
            "timed_out",
            "timed_out".to_string(),
            format!("The script was stopped after {seconds:.0} seconds."),
        ),
    };
    view["ok"] = json!(false);
    view["status"] = json!(failure.0);
    view["error"] = json!(failure.1);
    view["message"] = json!(failure.2);
    view
}
