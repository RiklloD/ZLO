//! What an ACP agent's session answer says: its models, thinking levels and
//! the setting that makes it ask. Pure.

use serde_json::{Value, json};

use super::agents::AskSetting;
use crate::rpc::{Inbound, RpcClient};

/// The agent's session as it stands before the prompt: its setup answer and
/// what the agent changed since.
#[derive(Debug, Default)]
pub(super) struct Session {
    pub(super) setup: Value,
    /// The slash commands it lists; `None` until it does.
    pub(super) commands: Option<Vec<String>>,
}

impl Session {
    /// One message of the agent ahead of the prompt. A replayed history is
    /// skipped (the journal has it), and a request gets an answer, or the
    /// agent would wait for one.
    pub(super) fn read(&mut self, client: &RpcClient, message: Inbound) {
        match message {
            Inbound::Notification { method, params } if method == "session/update" => {
                self.update(&params["update"]);
            }
            Inbound::Notification { .. } => {}
            Inbound::Request { id, method, .. } => refuse(client, &id, &method),
        }
    }

    /// A change the agent makes to its own settings.
    pub(super) fn update(&mut self, update: &Value) {
        match text(update, "sessionUpdate") {
            Some("config_option_update") if update["configOptions"].is_array() => {
                self.setup["configOptions"] = update["configOptions"].clone();
            }
            Some("available_commands_update") => {
                let commands = update["availableCommands"].as_array();
                self.commands = commands.map(|all| {
                    let names = all.iter().filter_map(|c| text(c, "name"));
                    names.map(str::to_string).collect()
                });
            }
            _ => {}
        }
    }

    pub(super) fn has_command(&self, command: &str) -> bool {
        let command = command.trim_start_matches('/');
        self.commands
            .as_ref()
            .is_some_and(|all| all.iter().any(|c| c.trim_start_matches('/') == command))
    }

    /// The agent's own command `prompt` starts with. A path (`/etc/hosts
    /// is wrong`) or a command the agent does not list is plain text.
    pub(super) fn is_command(&self, prompt: &str) -> bool {
        let Some(first) = prompt.split_whitespace().next() else {
            return false;
        };
        first.strip_prefix('/').is_some_and(|name| {
            !name.is_empty()
                && !name.contains('/')
                && (self.commands.is_none() || self.has_command(name))
        })
    }
}

/// The client offers no files, no terminal and nothing else.
pub(super) fn refuse(client: &RpcClient, id: &Value, method: &str) {
    let sent = if method == "session/request_permission" {
        client.respond(id, json!({"outcome": {"outcome": "cancelled"}}))
    } else {
        client.respond_error(id, -32601, "method not supported by this client")
    };
    if let Err(error) = sent {
        tracing::debug!(error = %error.label(), "acp: reply not sent");
    }
}

/// One request that changes a session setting.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Change {
    pub(super) method: &'static str,
    pub(super) params: Value,
}

impl Change {
    fn option(id: &str, value: &str) -> Self {
        Self {
            method: "session/set_config_option",
            params: json!({"configId": id, "value": value}),
        }
    }
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// The select called `key`, by its id or its category.
fn select<'a>(session: &'a Value, key: &str) -> Option<&'a Value> {
    let all = session["configOptions"].as_array()?;
    all.iter()
        .find(|o| text(o, "id") == Some(key))
        .or_else(|| all.iter().find(|o| text(o, "category") == Some(key)))
}

/// A select's values, its groups flattened.
fn values(option: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for entry in option["options"].as_array().into_iter().flatten() {
        match text(entry, "value") {
            Some(value) => out.push(value.to_string()),
            None => out.extend(values(entry)),
        }
    }
    out
}

/// The session's models, the current one first.
pub(super) fn models(session: &Value) -> Vec<String> {
    let mut all = match select(session, "model") {
        Some(option) => values(option),
        // Agents from before config options.
        None => session["models"]["availableModels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| text(m, "modelId").map(str::to_string))
            .collect(),
    };
    if let Some(at) = current_model(session).and_then(|c| all.iter().position(|m| *m == c)) {
        all[..=at].rotate_right(1);
    }
    all
}

pub(super) fn current_model(session: &Value) -> Option<String> {
    match select(session, "model") {
        Some(option) => text(option, "currentValue"),
        None => text(&session["models"], "currentModelId"),
    }
    .map(str::to_string)
}

/// The thinking levels of the session's current model.
pub(super) fn efforts(session: &Value) -> Vec<String> {
    select(session, "thought_level")
        .map(values)
        .unwrap_or_default() // silent-ok: an Option, not a Result: no select means no levels
        .into_iter()
        .filter(|level| level != "default")
        .collect()
}

/// `None` when `model` is the session's already.
pub(super) fn change_model(session: &Value, model: &str) -> Option<Change> {
    if current_model(session).as_deref() == Some(model) {
        return None;
    }
    Some(match select(session, "model") {
        Some(option) => Change::option(text(option, "id").unwrap_or("model"), model),
        None => Change {
            method: "session/set_model",
            params: json!({"modelId": model}),
        },
    })
}

/// `None` for a level the current model does not offer, or has already.
pub(super) fn change_effort(session: &Value, effort: &str) -> Option<Change> {
    let option = select(session, "thought_level")?;
    if text(option, "currentValue") == Some(effort) || !values(option).iter().any(|v| v == effort) {
        return None;
    }
    Some(Change::option(text(option, "id")?, effort))
}

/// The change that makes the agent ask before it acts. Always sent, even
/// when the session reports the value already: an agent may enforce a saved
/// default until its client writes one (t3code on fx). `Err` when the agent
/// cannot be told to ask.
pub(super) fn change_to_ask(session: &Value, ask: AskSetting) -> Result<Change, ()> {
    if let Some(option) = select(session, ask.id) {
        return match text(option, "id") {
            Some(id) if values(option).iter().any(|v| v == ask.value) => {
                Ok(Change::option(id, ask.value))
            }
            _ => Err(()),
        };
    }
    let offered = session["modes"]["availableModes"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|m| text(m, "id") == Some(ask.value));
    if ask.id == "mode" && offered {
        return Ok(Change {
            method: "session/set_mode",
            params: json!({"modeId": ask.value}),
        });
    }
    Err(())
}

/// The prompt's `usage` as the fold reads it: input with the cached part
/// inside, output with the thinking. ACP leaves both open; the total tells.
pub(super) fn whole_usage(answer: &mut Value) {
    let usage = &mut answer["usage"];
    if !usage.is_object() {
        return;
    }
    let n = |key: &str| usage[key].as_u64().unwrap_or(0); // silent-ok: an Option, not a Result
    let (input, output, read) = (n("inputTokens"), n("outputTokens"), n("cachedReadTokens"));
    let (write, thought, total) = (n("cachedWriteTokens"), n("thoughtTokens"), n("totalTokens"));
    let cached_apart = [0, thought]
        .iter()
        .any(|t| total == input + output + read + write + t)
        || input < read;
    let thought_apart = [0, read + write]
        .iter()
        .any(|c| total == input + output + thought + c);
    if cached_apart {
        usage["inputTokens"] = json!(input + read);
    }
    if thought_apart {
        usage["outputTokens"] = json!(output + thought);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_counts_the_cache_and_the_thinking_once() {
        let whole = |usage: Value| {
            let mut answer = json!({ "usage": usage });
            whole_usage(&mut answer);
            let n = |key: &str| answer["usage"][key].as_u64().unwrap();
            (n("inputTokens"), n("outputTokens"))
        };
        // OpenCode 2.6.7: both apart.
        assert_eq!(
            whole(
                json!({"inputTokens": 12589, "outputTokens": 43, "totalTokens": 40379,
                         "thoughtTokens": 99, "cachedReadTokens": 27648})
            ),
            (40237, 142)
        );
        // Both already inside.
        assert_eq!(
            whole(
                json!({"inputTokens": 1000, "outputTokens": 50, "totalTokens": 1050,
                         "thoughtTokens": 20, "cachedReadTokens": 600})
            ),
            (1000, 50)
        );
    }

    #[test]
    fn a_path_is_no_command() {
        let mut session = Session::default();
        assert!(session.is_command("/compact now"));
        assert!(!session.is_command("/etc/hosts is wrong"));
        session.update(&json!({"sessionUpdate": "available_commands_update",
                               "availableCommands": [{"name": "compact"}]}));
        assert!(session.is_command(" /compact"));
        assert!(!session.is_command("/tmp is full"));
    }

    #[test]
    fn models_come_from_config_options_or_the_older_list() {
        let new = json!({"configOptions": [
            {"id": "model", "category": "model", "currentValue": "b", "options": [
                {"value": "a"}, {"name": "group", "options": [{"value": "b"}, {"value": "c"}]}]},
            {"id": "effort", "category": "thought_level", "currentValue": "default",
             "options": [{"value": "low"}, {"value": "default"}]},
        ]});
        assert_eq!(models(&new), ["b", "a", "c"]);
        assert_eq!(efforts(&new), ["low"]);
        assert_eq!(change_model(&new, "b"), None);
        assert_eq!(change_model(&new, "c").unwrap().params["configId"], "model");
        assert_eq!(change_effort(&new, "low").unwrap().params["value"], "low");
        assert_eq!(change_effort(&new, "max"), None);
        let old = json!({"models": {"currentModelId": "x", "availableModels": [{"modelId": "x"}, {"modelId": "y"}]}});
        assert_eq!(models(&old), ["x", "y"]);
        assert_eq!(change_model(&old, "y").unwrap().method, "session/set_model");
    }

    #[test]
    fn an_agent_that_cannot_be_told_to_ask_is_refused() {
        let ask = AskSetting {
            id: "mode",
            value: "default",
        };
        let modes = |ids: &[&str]| json!({"modes": {"currentModeId": ids[0], "availableModes": ids.iter().map(|id| json!({"id": id})).collect::<Vec<_>>()}});
        assert_eq!(
            change_to_ask(&modes(&["yolo", "default"]), ask)
                .unwrap()
                .method,
            "session/set_mode"
        );
        assert!(change_to_ask(&modes(&["yolo"]), ask).is_err());
        let autopilot = AskSetting {
            id: "autopilot",
            value: "off",
        };
        assert!(change_to_ask(&json!({}), autopilot).is_err());
    }
}
