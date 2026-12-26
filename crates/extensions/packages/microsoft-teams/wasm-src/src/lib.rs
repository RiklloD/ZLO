//! Microsoft Teams for ZLO: a WASM guest over Microsoft Graph. `tools.rs` holds what
//! each tool does, `graph.rs` how Graph is talked to.

// The same file in the three Microsoft packages; each uses its part of it.
#[allow(dead_code)]
mod graph;
mod tools;

wit_bindgen::generate!({
    world: "sandboxed-tool",
    path: "../../../../lanes/ironclaw_wasm/wit/tool.wit",
});

use exports::near::agent::tool::{GuestFailure, Response};

struct Tool;

impl exports::near::agent::tool::Guest for Tool {
    fn execute(req: exports::near::agent::tool::Request) -> Response {
        match execute(&req.params, req.context.as_deref()) {
            Ok(answer) => Response::Success(answer.to_string()),
            Err(failure) => Response::Failure(failure),
        }
    }

    /// The package's `schemas/` are what the model sees.
    fn schema() -> String {
        r#"{"type":"object"}"#.to_string()
    }

    fn description() -> String {
        "Microsoft Teams chats and channels through Microsoft Graph.".to_string()
    }
}

fn execute(params: &str, context: Option<&str>) -> Result<serde_json::Value, GuestFailure> {
    let context: serde_json::Value = context
        .and_then(|context| serde_json::from_str(context).ok())
        .ok_or_else(|| {
            graph::input_failure("invalid_invocation_context", "no invocation context")
        })?;
    let tool = context
        .get("capability_id")
        .and_then(serde_json::Value::as_str)
        .and_then(|id| id.strip_prefix("microsoft-teams."))
        .ok_or_else(|| {
            graph::input_failure("unsupported_capability", "not a tool of this package")
        })?;
    let params = if params.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(params)
            .map_err(|error| graph::input_failure("invalid_parameters", error.to_string()))?
    };
    tools::run(tool, &graph::Args(params))
}

export!(Tool);
