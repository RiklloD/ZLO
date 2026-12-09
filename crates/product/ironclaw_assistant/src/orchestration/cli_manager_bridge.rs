//! The CLI manager on the CLI bridge's MCP route: what coding-agent CLIs
//! this ZLO runs threads on, and each thread's provider/model/effort route.
//!
//! Two tool names, because the bridge approves a call by its tool name alone
//! ([`BridgeToolProvider::call_approval`] never sees the arguments):
//! [`CLI_MANAGER_TOOL_NAME`] only reads (the providers view, installed CLI
//! programs, a thread's route) and runs without asking;
//! [`CLI_MANAGER_CHANGE_TOOL_NAME`] changes something and always asks.
//!
//! `rescan` asks although it only looks for programs: what it finds is
//! registered for every user of this backend (the WebUI keeps its rescan
//! button to the operator), so the person decides, never the model alone.
//!
//! Every thread a call names is checked against the calling thread's owner
//! ([`Engine::owned_thread`]); a correctable problem (unknown action, missing
//! argument, unknown provider or model, a busy thread) answers the model
//! `{ok: false, error, message}` with `isError: true`.

use std::path::PathBuf;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use ironclaw_cli_providers::bridge::{CliBridge, SessionGrant};
use ironclaw_cli_providers::bridge_tools::{BridgeCallApproval, BridgeToolProvider};
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::delegation::Target;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::ThreadRecord;
use serde::Deserialize;
use serde_json::{Value, json};

/// The read-only tool: `list`, `get_route`.
pub const CLI_MANAGER_TOOL_NAME: &str = "zlo_cli_manager";
/// The tool that changes something: `rescan`, `set_route`.
pub const CLI_MANAGER_CHANGE_TOOL_NAME: &str = "zlo_cli_manager_change";

const DESCRIPTION: &str = include_str!("../../prompts/cli_manager_tool.md");
const CHANGE_DESCRIPTION: &str = "Change ZLO's coding-agent CLIs; the person approves each call. `action: \"rescan\"` registers CLIs installed since ZLO started and answers the providers list; `action: \"set_route\"` switches a thread's provider, model and/or reasoning effort (this thread unless `thread_id` names another; model `default` clears the pick, effort `default` clears the level). Read first with `zlo_cli_manager`.";

/// What one call asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CliManagerAction {
    List,
    GetRoute,
    Rescan,
    SetRoute,
}

impl CliManagerAction {
    /// The tool name that carries this action.
    fn tool(self) -> &'static str {
        match self {
            Self::List | Self::GetRoute => CLI_MANAGER_TOOL_NAME,
            Self::Rescan | Self::SetRoute => CLI_MANAGER_CHANGE_TOOL_NAME,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CliManagerArgs {
    action: CliManagerAction,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
}

/// The coding-agent CLIs ZLO knows how to run, and how each one's program
/// is found on this machine.
const SUPPORTED_CLIS: [&str; 4] = ["claude", "codex", "antigravity", "muse"];

struct CliManagerBridgeTools {
    engine: Weak<Engine>,
    /// Home folder the CLI programs are looked for under (`$HOME`).
    home: Option<PathBuf>,
}

/// Offer [`CLI_MANAGER_TOOL_NAME`] and [`CLI_MANAGER_CHANGE_TOOL_NAME`] to CLI
/// sessions through the bridge's MCP route.
pub fn register_cli_manager_bridge_tool(bridge: &CliBridge, engine: &Arc<Engine>) {
    bridge.add_tool_provider(Arc::new(CliManagerBridgeTools {
        engine: Arc::downgrade(engine),
        home: std::env::var_os("HOME").map(PathBuf::from),
    }));
}

/// An MCP tool result carrying `value` as JSON text.
pub(super) fn tool_answer(value: &Value, is_error: bool) -> Value {
    let text = serde_json::to_string(value).unwrap_or_else(|error| {
        tracing::debug!(%error, "bridge tool output did not encode");
        r#"{"ok":false,"error":"encode_failed","message":"the answer could not be encoded"}"#
            .to_string()
    });
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

/// A correctable failure the model reads: `{ok: false, error, message}`.
pub(super) fn tool_error(code: &str, message: impl Into<String>) -> Value {
    tool_answer(
        &json!({"ok": false, "error": code, "message": message.into()}),
        true,
    )
}

/// An engine answer: success unless it says `ok: false`.
pub(super) fn engine_answer(result: Result<Value, OrchestratorError>) -> Value {
    match result {
        Ok(value) => {
            let failed = value.get("ok") == Some(&json!(false));
            tool_answer(&value, failed)
        }
        Err(error) => tool_answer(&error.to_tool_json(), true),
    }
}

impl CliManagerBridgeTools {
    async fn run(
        &self,
        engine: &Arc<Engine>,
        thread: &ThreadRecord,
        name: &str,
        arguments: &Value,
    ) -> Value {
        let args: CliManagerArgs = match serde_json::from_value(arguments.clone()) {
            Ok(args) => args,
            Err(error) => {
                return tool_error("invalid_arguments", format!("{name}: {error}"));
            }
        };
        if args.action.tool() != name {
            return tool_error(
                "wrong_tool",
                format!(
                    "{name} does not run this action; call {} for it.",
                    args.action.tool()
                ),
            );
        }
        match args.action {
            CliManagerAction::List => self.list(engine, thread).await,
            CliManagerAction::GetRoute => match target_thread(engine, thread, &args).await {
                Ok(target) => engine_answer(engine.route_view(&target).await),
                Err(error) => error,
            },
            CliManagerAction::Rescan => {
                let report = engine.rediscover_runtimes().await;
                engine_answer(engine.providers_view(&thread.scope).await.map(|mut view| {
                    view["ok"] = json!(true);
                    view["added"] = json!(report.added);
                    view["restartNeeded"] = json!(report.restart_needed);
                    view
                }))
            }
            CliManagerAction::SetRoute => {
                if args.provider.is_none() && args.model.is_none() && args.effort.is_none() {
                    return tool_error(
                        "invalid_arguments",
                        "set_route needs at least one of provider, model or effort.",
                    );
                }
                let target_record = match target_thread(engine, thread, &args).await {
                    Ok(target) => target,
                    Err(error) => return error,
                };
                let target = Target {
                    provider: args.provider.clone(),
                    model: args.model.clone(),
                    reasoning_effort: args.effort.clone(),
                    ..Default::default()
                };
                engine_answer(engine.set_route(&target_record, &target).await)
            }
        }
    }

    async fn list(&self, engine: &Engine, thread: &ThreadRecord) -> Value {
        let binaries = self.probe_binaries().await;
        engine_answer(engine.providers_view(&thread.scope).await.map(|mut view| {
            view["ok"] = json!(true);
            view["binaries"] = json!(binaries);
            view
        }))
    }

    /// Whether each supported CLI's program is installed, and where.
    async fn probe_binaries(&self) -> Vec<Value> {
        let Some(home) = self.home.clone() else {
            return SUPPORTED_CLIS
                .iter()
                .map(|cli| json!({"cli": cli, "installed": false, "path": null}))
                .collect();
        };
        let blocking_home = home.clone();
        let found = tokio::task::spawn_blocking(move || {
            [
                ironclaw_cli_providers::claude::find_binary(&blocking_home),
                ironclaw_cli_providers::codex::find_binary(&blocking_home),
                ironclaw_cli_providers::muse::find_binary(&blocking_home),
                ironclaw_cli_providers::antigravity::launch::find_runtime(&blocking_home)
                    .map(|_| PathBuf::from("antigravity-acp")),
            ]
        })
        .await
        .unwrap_or_else(|error| {
            tracing::debug!(%error, "cli manager: binary probe did not finish");
            [None, None, None, None]
        });
        let [claude, codex, muse, legacy_antigravity] = found;
        let antigravity = match ironclaw_cli_providers::antigravity::launch::find_cli(&home).await {
            Some(agy) => Some(agy),
            None => legacy_antigravity,
        };
        [
            ("claude", claude),
            ("codex", codex),
            ("antigravity", antigravity),
            ("muse", muse),
        ]
        .into_iter()
        .map(|(cli, path)| {
            json!({
                "cli": cli,
                "installed": path.is_some(),
                "path": path.map(|p| p.display().to_string()),
            })
        })
        .collect()
    }
}

/// The thread `args.thread_id` names (owned by the caller's owner), or the
/// calling thread.
async fn target_thread(
    engine: &Engine,
    caller: &ThreadRecord,
    args: &CliManagerArgs,
) -> Result<ThreadRecord, Value> {
    // The stored row, not the session's copy: its route may have moved.
    let id = match args.thread_id.as_deref().map(str::trim) {
        Some(raw) => ThreadId::new(raw)
            .map_err(|error| tool_error("invalid_arguments", format!("thread_id: {error}")))?,
        None => caller.thread_id.clone(),
    };
    engine
        .owned_thread(&id, &caller.scope)
        .await
        .map_err(|error| tool_answer(&error.to_tool_json(), true))
}

#[async_trait]
impl BridgeToolProvider for CliManagerBridgeTools {
    fn provider_id(&self) -> Option<&'static str> {
        Some(CLI_MANAGER_TOOL_NAME)
    }

    fn tools(&self) -> Vec<Value> {
        vec![
            json!({
                "name": CLI_MANAGER_TOOL_NAME,
                "description": DESCRIPTION.trim(),
                "inputSchema": schema(&["list", "get_route"]),
            }),
            json!({
                "name": CLI_MANAGER_CHANGE_TOOL_NAME,
                "description": CHANGE_DESCRIPTION,
                "inputSchema": schema(&["rescan", "set_route"]),
            }),
        ]
    }

    fn handles(&self, name: &str) -> bool {
        name == CLI_MANAGER_TOOL_NAME || name == CLI_MANAGER_CHANGE_TOOL_NAME
    }

    async fn call_approval(&self, _grant: &SessionGrant, name: &str) -> BridgeCallApproval {
        if name == CLI_MANAGER_TOOL_NAME {
            BridgeCallApproval::Allow
        } else {
            BridgeCallApproval::Ask
        }
    }

    async fn call(&self, thread: &ThreadRecord, name: &str, arguments: &Value) -> Value {
        let Some(engine) = self.engine.upgrade() else {
            return tool_error("unavailable", format!("{name} is unavailable"));
        };
        self.run(&engine, thread, name, arguments).await
    }
}

fn schema(actions: &[&str]) -> Value {
    let mut properties = json!({
        "action": {"type": "string", "enum": actions},
        "thread_id": {
            "type": "string",
            "description": "A thread of the same person; this thread when omitted.",
        },
    });
    if actions.contains(&"set_route") {
        properties["provider"] =
            json!({"type": "string", "description": "Provider id from zlo_cli_manager list."});
        properties["model"] = json!({"type": "string", "description": "Model id, or `default`."});
        properties["effort"] =
            json!({"type": "string", "description": "Reasoning effort, or `default`."});
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": ["action"],
        "additionalProperties": false,
    })
}

#[cfg(test)]
#[path = "cli_manager_bridge_tests.rs"]
pub(crate) mod tests;
