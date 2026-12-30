//! An ACP agent's questions (`elicitation/create`, form mode) as a question
//! form, and the person's answer back as the agent's schema wants it. Pure.
//!
//! The schema itself is read by [`interaction::elicitation_form`]; here is
//! what agents add to it: a text field that is only the "type your own"
//! answer to a choice, two choices with one title, and nulls for "not set".

use std::collections::{BTreeMap, HashMap};

use ironclaw_host_api::agent_plan::{
    QuestionAnswer, QuestionFieldKind, QuestionForm, QuestionValue,
};
use serde_json::{Value, json};

use crate::interaction;

/// The methods agents ask with; the older two wrap the reply in `action`.
const CREATE: &str = "elicitation/create";
const OLDER: [&str; 2] = ["session/elicitation", "_session/elicitation"];
/// How agents name the text field beside a choice.
const COMPANIONS: [&str; 3] = ["_custom", "__other", "_other"];

pub(super) fn is_question(method: &str) -> bool {
    method == CREATE || OLDER.contains(&method)
}

/// `answer` as `method` returns it.
pub(super) fn reply(method: &str, answer: Value) -> Value {
    if OLDER.contains(&method) {
        json!({"action": answer})
    } else {
        answer
    }
}

pub(super) struct Asked {
    pub(super) form: QuestionForm,
    /// Choice field to the text field that takes a typed answer.
    companions: BTreeMap<String, String>,
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v[key].as_str().map(str::trim).filter(|t| !t.is_empty())
}

fn is_single_choice(prop: &Value) -> bool {
    prop["type"] == "string" && (prop["enum"].is_array() || prop["oneOf"].is_array())
}

/// The titled options of a choice, single or multiple.
fn options(prop: &mut Value) -> Option<&mut Vec<Value>> {
    let at = if prop["oneOf"].is_array() {
        "/oneOf"
    } else {
        "/items/anyOf"
    };
    prop.pointer_mut(at)?.as_array_mut()
}

/// The form to show. `None` for one that cannot be shown whole: it is
/// declined, never half asked.
pub(super) fn read(source: &str, params: &Value) -> Option<Asked> {
    if params["mode"].as_str().is_some_and(|mode| mode != "form") {
        return None;
    }
    let mut schema = params["requestedSchema"].clone();
    let required: Vec<String> = schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str().map(str::to_string))
        .collect();
    let props = schema["properties"].as_object_mut()?;
    for prop in props.values_mut() {
        if let Some(prop) = prop.as_object_mut() {
            prop.retain(|_, value| !value.is_null());
        }
    }
    let companions: BTreeMap<String, String> = props
        .iter()
        .filter(|(_, prop)| is_single_choice(prop))
        .filter_map(|(id, _)| {
            let other = COMPANIONS
                .iter()
                .map(|end| format!("{id}{end}"))
                .find(|c| {
                    props
                        .get(c)
                        .is_some_and(|p| p["type"] == "string" && !is_single_choice(p))
                        && !required.contains(c)
                })?;
            Some((id.clone(), other))
        })
        .collect();
    for other in companions.values() {
        props.remove(other);
    }
    let alone = props.len() == 1;
    let message = text(params, "message").map(str::to_string);
    let mut told = HashMap::new();
    for (id, prop) in props.iter_mut() {
        name_apart(prop);
        for option in options(prop).into_iter().flatten() {
            if let (Some(value), Some(about)) =
                (option["const"].as_str(), text(option, "description"))
            {
                told.insert((id.clone(), value.to_string()), about.to_string());
            }
        }
        if text(prop, "title").is_none()
            && let Some(asked) = text(prop, "description")
                .or(message.as_deref().filter(|_| alone))
                .map(str::to_string)
        {
            prop["title"] = json!(asked);
            if let Some(prop) = prop.as_object_mut() {
                prop.remove("description");
            }
        }
    }
    let mut form = interaction::elicitation_form(Some(source.to_string()), message, &schema)?;
    for field in &mut form.fields {
        // A title over a question is its heading.
        if let Some(question) = field.description.take() {
            field.header = Some(std::mem::replace(&mut field.label, question));
        }
        if let QuestionFieldKind::Choice {
            options,
            allow_other,
            ..
        } = &mut field.kind
        {
            *allow_other = companions.contains_key(&field.id);
            for option in options {
                let value = option.wire_value().to_string();
                option.description = told
                    .remove(&(field.id.clone(), value))
                    .filter(|about| *about != option.label);
            }
        }
    }
    form.validate().ok()?; // silent-ok: a form the app cannot draw is declined, as documented above
    Some(Asked { form, companions })
}

/// Options that share a title also show their value: a title picks one.
fn name_apart(prop: &mut Value) {
    let Some(options) = options(prop) else {
        return;
    };
    let mut seen: HashMap<String, usize> = HashMap::new();
    let title = |o: &Value| text(o, "title").or(o["const"].as_str()).map(str::to_string);
    for name in options.iter().filter_map(title) {
        *seen.entry(name).or_default() += 1;
    }
    for option in options {
        if let Some(name) = title(option)
            && seen.get(&name).is_some_and(|n| *n > 1)
            && let Some(value) = option["const"].as_str()
        {
            option["title"] = json!(format!("{name} ({value})"));
        }
    }
}

impl Asked {
    /// The agent's answer: `accept` with the values, `decline` without one.
    pub(super) fn answer(&self, answer: Option<&QuestionAnswer>) -> Value {
        let mut out = interaction::elicitation_reply(&self.form, answer);
        let Some(answer) = answer else {
            return out;
        };
        for (id, other) in &self.companions {
            let Some(QuestionValue::Choices(picked)) = answer.values.get(id) else {
                continue;
            };
            let Some(QuestionFieldKind::Choice { options, .. }) =
                self.form.field(id).map(|field| &field.kind)
            else {
                continue;
            };
            let typed = picked
                .first()
                .filter(|p| options.iter().all(|o| o.label != **p));
            if let (Some(typed), Some(content)) = (typed, out["content"].as_object_mut()) {
                content.remove(id);
                content.insert(other.clone(), json!(typed));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The form OpenCode 2.6.7 sends for its question tool.
    fn opencode() -> Value {
        json!({"mode": "form", "message": "Questions", "requestedSchema": {"type": "object",
            "required": [], "properties": {
                "q0": {"type": "string", "title": "Color", "description": "Red or blue?", "enum": null,
                    "oneOf": [{"const": "r", "title": "Red", "description": "Warm"}, {"const": "b", "title": "Blue"}]},
                "q0_custom": {"type": "string", "title": "Color (other)", "description": "Type your own answer"}}}})
    }

    fn picked(value: &str) -> QuestionAnswer {
        let values = [("q0".to_string(), QuestionValue::Choices(vec![value.into()]))];
        QuestionAnswer {
            values: values.into_iter().collect(),
        }
    }

    #[test]
    fn a_choice_and_its_own_answer_field_are_one_question() {
        let asked = read("OpenCode", &opencode()).unwrap();
        assert_eq!(asked.form.fields.len(), 1);
        let field = &asked.form.fields[0];
        assert_eq!(
            (field.label.as_str(), field.header.as_deref()),
            ("Red or blue?", Some("Color"))
        );
        let QuestionFieldKind::Choice {
            options,
            allow_other,
            ..
        } = &field.kind
        else {
            panic!("{field:?}");
        };
        assert!(*allow_other);
        assert_eq!(options[0].description.as_deref(), Some("Warm"));
        let content = |answer: &str| asked.answer(Some(&picked(answer)))["content"].clone();
        assert_eq!(content("Blue"), json!({"q0": "b"}));
        assert_eq!(content("green"), json!({"q0_custom": "green"}));
        assert_eq!(asked.answer(None), json!({"action": "decline"}));
        assert_eq!(
            reply("session/elicitation", json!({"action": "cancel"}))["action"]["action"],
            "cancel"
        );
    }

    #[test]
    fn same_titles_are_told_apart_and_unknown_forms_declined() {
        let mut params = opencode();
        params["requestedSchema"]["properties"]["q0"]["oneOf"][1]["title"] = json!("Red");
        let asked = read("X", &params).unwrap();
        assert_eq!(
            asked.answer(Some(&picked("Red (b)")))["content"],
            json!({"q0": "b"})
        );
        params["requestedSchema"]["properties"]["q0"] = json!({"type": "object"});
        assert!(read("X", &params).is_none());
        assert!(read("X", &json!({"mode": "url", "url": "https://x"})).is_none());
    }
}
