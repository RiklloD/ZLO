//! Bringing an open session in line with the turn: agy's ask-first mode,
//! the thread's model and its thinking level.

use ironclaw_orchestrator::runtime::{TurnEndStatus, TurnOutcome};
use serde_json::{Value, json};

use super::{CONFIG_TIMEOUT, DEFAULT_MODEL, Turn, fold};
use crate::rpc::{RpcClient, RpcError};

impl Turn {
    /// Apply the thread's model and thinking level; the session's options
    /// afterwards, and the model it runs.
    pub(super) async fn apply_model(
        &self,
        client: &RpcClient,
        session_id: &str,
        mut options: Value,
    ) -> Result<(Value, Option<String>), TurnOutcome> {
        // A delegated `<model>-<level>` id is that model at that level
        // (an explicit level wins).
        let (model, effort) = match self
            .model
            .as_deref()
            .and_then(|m| fold::split_effort(&options, m))
        {
            Some((family, level)) => (Some(family), self.effort.clone().or(Some(level))),
            None => (self.model.clone(), self.effort.clone()),
        };
        let picked = model.as_deref().filter(|m| *m != DEFAULT_MODEL);
        if let Some(model) = picked {
            // agy can answer a resumed session without its model list
            // (t3code 2325ccf6ae); then agy itself judges the model.
            if !fold::model_options(&options).is_empty()
                && fold::pick_model(&options, model) == fold::ModelPick::Unavailable
            {
                return Err(TurnOutcome::ended(
                    TurnEndStatus::Failed,
                    Some(format!(
                        "antigravity: model {model} is not available for this account"
                    )),
                ));
            }
            // Sent even when the session names it already: agy can list a
            // current model it has not bound yet, and then fails the first
            // prompt (t3code 9be89ff8bc).
            options = self
                .set_option(client, session_id, "model", model, options)
                .await?;
        }
        if let (Some(effort), Some(option)) = (effort.as_deref(), fold::effort_option(&options))
            && option.get("currentValue").and_then(Value::as_str) != Some(effort)
            && fold::effort_options(&options).iter().any(|e| e == effort)
            && let Some(id) = option.get("id").and_then(Value::as_str).map(str::to_string)
        {
            options = self
                .set_option(client, session_id, &id, effort, options)
                .await?;
        }
        let runs = match picked {
            Some(model) if fold::pick_model(&options, model) == fold::ModelPick::Legacy => {
                Some(model.to_string())
            }
            _ => fold::current_model(&options).or(model),
        };
        Ok((options, runs))
    }

    async fn set_option(
        &self,
        client: &RpcClient,
        session_id: &str,
        config_id: &str,
        value: &str,
        options: Value,
    ) -> Result<Value, TurnOutcome> {
        let answer = client
            .request(
                "session/set_config_option",
                json!({"sessionId": session_id, "configId": config_id, "value": value}),
                CONFIG_TIMEOUT,
            )
            .await
            .map_err(|e| fold::failed(&e))?;
        Ok(answer.get("configOptions").cloned().unwrap_or(options))
    }

    /// Keep the agent in its ask-first `default` mode.
    pub(super) async fn apply_mode(
        &self,
        client: &RpcClient,
        session_id: &str,
        options: &Value,
        modes: Option<&Value>,
    ) -> Result<(), RpcError> {
        const MODE: &str = "default";
        let mode_option = options.as_array().and_then(|all| {
            all.iter().find(|o| {
                o.get("category").and_then(Value::as_str) == Some("mode")
                    && o.get("type").and_then(Value::as_str) == Some("select")
            })
        });
        if let Some(option) = mode_option {
            if option.get("currentValue").and_then(Value::as_str) != Some(MODE)
                && let Some(id) = option.get("id").and_then(Value::as_str)
            {
                client
                    .request(
                        "session/set_config_option",
                        json!({"sessionId": session_id, "configId": id, "value": MODE}),
                        CONFIG_TIMEOUT,
                    )
                    .await?;
            }
        } else if let Some(current) = modes
            .and_then(|m| m.get("currentModeId"))
            .and_then(Value::as_str)
            && current != MODE
        {
            client
                .request(
                    "session/set_mode",
                    json!({"sessionId": session_id, "modeId": MODE}),
                    CONFIG_TIMEOUT,
                )
                .await?;
        }
        Ok(())
    }
}
