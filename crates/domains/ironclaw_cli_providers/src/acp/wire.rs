//! What an ACP agent's session answer says: its models, thinking levels and
//! the setting that makes it ask. Pure.

use serde_json::{Value, json};

use super::agents::AskSetting;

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

#[cfg(test)]
mod tests {
    use super::*;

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
