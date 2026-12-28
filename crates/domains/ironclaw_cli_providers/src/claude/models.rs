//! Live model discovery for the Claude CLI (`initialize` control response).
//!
//! `claude -p --input-format stream-json --output-format stream-json --verbose`
//! answers an `initialize` control request with every model the account can
//! run (`response.response.models`) and each model's supported effort levels,
//! without starting a turn or making a model call. Results are cached for
//! [`CATALOG_TTL`] and only cached when non-empty, so newly released models
//! (and recovery from a transient probe failure) reach the picker without an
//! app update.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::{Duration, Instant};

use ironclaw_host_os::process::GroupCommand as _;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use super::{ClaudeCliConfig, KILL_GRACE};
use crate::rpc;

/// How long a discovered model catalog is reused before re-probing the CLI.
const CATALOG_TTL: Duration = Duration::from_secs(600);
/// How long one `initialize` probe may take before falling back.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const PROBE_REQUEST_ID: &str = "ironclaw-models-probe";

/// Fallback `claude --effort` levels when the CLI has not been probed yet.
pub(super) const FALLBACK_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Fallback models when the account is signed out or the CLI probe fails on a
/// cold cache.
pub(super) const FALLBACK_MODELS: [&str; 4] = [
    "claude-opus-5-6",
    "claude-sonnet-5-6",
    "claude-haiku-5-5",
    "claude-fable-5-2",
];

#[derive(Clone, Default)]
pub(super) struct Catalog {
    at: Option<Instant>,
    pub(super) models: Vec<String>,
    pub(super) efforts: Vec<String>,
    pub(super) model_efforts: BTreeMap<String, Vec<String>>,
}

impl Catalog {
    pub(super) fn fallback() -> Self {
        Self {
            at: None,
            models: FALLBACK_MODELS.iter().map(|m| (*m).to_string()).collect(),
            efforts: FALLBACK_EFFORTS.iter().map(|e| (*e).to_string()).collect(),
            model_efforts: BTreeMap::new(),
        }
    }

    pub(super) fn is_fresh(&self) -> bool {
        self.at.is_some_and(|at| at.elapsed() < CATALOG_TTL) && !self.models.is_empty()
    }

    pub(super) fn update(
        &mut self,
        models: Vec<String>,
        model_efforts: BTreeMap<String, Vec<String>>,
    ) {
        if models.is_empty() {
            return;
        }
        let efforts = models
            .first()
            .and_then(|first| model_efforts.get(first))
            .filter(|levels| !levels.is_empty())
            .cloned()
            .unwrap_or_else(|| FALLBACK_EFFORTS.iter().map(|e| (*e).to_string()).collect());
        self.at = Some(Instant::now());
        self.models = models;
        self.efforts = efforts;
        self.model_efforts = model_efforts;
    }
}

/// Extract ordered, deduplicated model ids and per-model effort levels from
/// Claude CLI's `initialize` control response payload (`response.response`).
pub(super) fn parse_init_models(payload: &Value) -> (Vec<String>, BTreeMap<String, Vec<String>>) {
    let mut models = Vec::new();
    let mut model_efforts: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for entry in payload["models"].as_array().into_iter().flatten() {
        let resolved = entry
            .get("resolvedModel")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let value = entry
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "default");
        let Some(id) = resolved.or(value) else {
            continue;
        };

        if !models.iter().any(|existing| existing == id) {
            models.push(id.to_string());
        }

        let levels: Vec<String> = entry
            .get("supportedEffortLevels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if !levels.is_empty() {
            model_efforts.entry(id.to_string()).or_insert(levels);
        }
    }

    // A model listed without levels beside ones that have them has none; it
    // must not get the first model's.
    if !model_efforts.is_empty() {
        for id in &models {
            model_efforts.entry(id.clone()).or_default();
        }
    }
    (models, model_efforts)
}

/// Probe the installed Claude CLI for its account-entitled models.
pub(super) async fn probe(
    config: &ClaudeCliConfig,
) -> Result<(Vec<String>, BTreeMap<String, Vec<String>>), String> {
    let mut cmd = Command::new(&config.binary);
    cmd.args([
        "-p",
        "--no-session-persistence",
        "--tools",
        "",
        "--strict-mcp-config",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
    ]);
    match &config.config_dir {
        Some(dir) => cmd.env("CLAUDE_CONFIG_DIR", dir),
        None => cmd.env_remove("CLAUDE_CONFIG_DIR"),
    };
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .lead_group()
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|e| format!("spawn: {}", e.kind()))?;
    let pgid = rpc::group_of(&child).ok_or("exited at spawn")?;

    let result = async {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "stdin unavailable".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "stdout unavailable".to_string())?;

        let req = json!({
            "type": "control_request",
            "request_id": PROBE_REQUEST_ID,
            "request": { "subtype": "initialize" },
        })
        .to_string();
        stdin
            .write_all(format!("{req}\n").as_bytes())
            .await
            .map_err(|e| format!("write init: {}", e.kind()))?;
        stdin
            .flush()
            .await
            .map_err(|e| format!("flush init: {}", e.kind()))?;
        drop(stdin);

        let mut lines = BufReader::new(stdout).lines();
        tokio::time::timeout(PROBE_TIMEOUT, async {
            while let Some(line) = lines
                .next_line()
                .await
                .map_err(|e| format!("read stdout: {}", e.kind()))?
            {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(frame) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if frame.get("type").and_then(Value::as_str) != Some("control_response") {
                    continue;
                }
                let resp = &frame["response"];
                if resp.get("request_id").and_then(Value::as_str) != Some(PROBE_REQUEST_ID) {
                    continue;
                }
                if resp.get("subtype").and_then(Value::as_str) != Some("success") {
                    let err = resp
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("initialize failed");
                    return Err(err.to_string());
                }
                return Ok(parse_init_models(&resp["response"]));
            }
            Err("initialize response not received before EOF".to_string())
        })
        .await
        .map_err(|_| "initialize probe timed out".to_string())?
    }
    .await;

    rpc::end_group(&mut child, pgid, KILL_GRACE).await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_init_models_deduplicates_aliases_and_keeps_efforts() {
        let payload = json!({
            "models": [
                {
                    "value": "default",
                    "resolvedModel": "claude-opus-5-6",
                    "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"]
                },
                {
                    "value": "opus",
                    "resolvedModel": "claude-opus-5-6",
                    "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"]
                },
                {
                    "value": "sonnet",
                    "resolvedModel": "claude-sonnet-5-6",
                    "supportedEffortLevels": ["low", "medium", "high"]
                },
                {
                    "value": "claude-haiku-4-5-20251001",
                    "resolvedModel": "claude-haiku-4-5-20251001",
                    "overflow": true
                },
                {
                    "value": "default"
                }
            ]
        });

        let (models, efforts) = parse_init_models(&payload);
        assert_eq!(
            models,
            vec![
                "claude-opus-5-6",
                "claude-sonnet-5-6",
                "claude-haiku-4-5-20251001",
            ]
        );
        assert_eq!(
            efforts.get("claude-opus-5-6").unwrap(),
            &vec!["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(
            efforts.get("claude-sonnet-5-6").unwrap(),
            &vec!["low", "medium", "high"]
        );
        assert!(efforts["claude-haiku-4-5-20251001"].is_empty());
    }

    #[test]
    fn catalog_ignores_empty_updates_and_preserves_prior_models() {
        let mut cat = Catalog::default();
        assert!(!cat.is_fresh());
        cat.update(Vec::new(), BTreeMap::new());
        assert!(!cat.is_fresh());

        cat.update(
            vec!["claude-opus-5-6".into()],
            BTreeMap::from([("claude-opus-5-6".into(), vec!["low".into(), "max".into()])]),
        );
        assert!(cat.is_fresh());
        assert_eq!(cat.models, vec!["claude-opus-5-6"]);
        assert_eq!(cat.efforts, vec!["low", "max"]);

        cat.update(Vec::new(), BTreeMap::new());
        assert_eq!(cat.models, vec!["claude-opus-5-6"]);
    }
}
