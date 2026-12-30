//! What a turn asks the app-server beside its work: the person's own Codex
//! settings that decide how it starts, and the plan's limits. Codex not
//! answering costs only that fact.

use std::path::Path;

use serde_json::{Value, json};

use super::ASIDE_TIMEOUT;
use crate::rpc::RpcClient;

/// From the person's `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Defaults {
    /// `model_reasoning_summary`, else `auto`: Codex's models default to no
    /// summary, and then nobody sees what the agent thinks.
    pub(super) summary: String,
    /// `service_tier` is one of the fast, dearer ones.
    pub(super) fast: bool,
}

impl Defaults {
    pub(super) async fn read(client: &RpcClient, cwd: &Path) -> Self {
        let params = json!({"cwd": cwd, "includeLayers": false});
        let config = ask(client, "config/read", params).await;
        Self::of(&config["config"])
    }

    fn of(config: &Value) -> Self {
        Self {
            summary: config["model_reasoning_summary"]
                .as_str()
                .unwrap_or("auto")
                .to_string(),
            fast: matches!(
                config["service_tier"].as_str(),
                Some("fast" | "priority" | "ultrafast")
            ),
        }
    }
}

/// The plan's windows now, as `account/rateLimits/updated` tells them.
pub(super) async fn limit_reading(client: &RpcClient) -> Option<Value> {
    let read = ask(client, "account/rateLimits/read", json!({})).await;
    [&read["rateLimitsByLimitId"]["codex"], &read["rateLimits"]]
        .into_iter()
        .find(|reading| reading.is_object())
        .cloned()
}

async fn ask(client: &RpcClient, method: &str, params: Value) -> Value {
    match client.request(method, params, ASIDE_TIMEOUT).await {
        Ok(reply) => reply,
        Err(error) => {
            tracing::debug!(error = %error.label(), "codex: {method} not answered");
            Value::Null
        }
    }
}
