//! A streamed answer put together: its parts, in the three ways providers
//! write them, become the one JSON body the same provider would have sent for
//! the whole answer.

use bytes::Bytes;
use rig::http_client::Uri;
use serde_json::{Map, Value, json};

use crate::tool_args::parse_tool_call_args_allow_trailing_lossy;

/// Holds, in place of a call's arguments, why they could not be read. rig
/// refuses a whole answer for one of them; this way the model hears of it.
const UNREADABLE: &str = "zlo_unreadable_arguments";

/// How a provider writes its answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Wire {
    /// OpenAI's Chat Completions, which most others speak too.
    Chat,
    /// Ollama's `/api/chat`: a line of JSON a part.
    Ollama,
    /// Gemini's `generateContent`.
    Gemini,
}

/// What a part of an answer says.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Said {
    Text(String),
    Thought(String),
    /// Something there is nothing to show of: a piece of a tool call, the
    /// end.
    Else,
}

pub(super) enum Trouble {
    /// The provider gave up in the middle, and says why.
    Refused(reqwest::StatusCode, String),
    Garbled(String),
}

/// The request to `uri` with `body` as it goes out for a streamed answer.
/// `None` for one that is no question to a model.
pub(super) fn streamed(uri: &Uri, body: &Bytes) -> Option<(Wire, String, Bytes)> {
    let path = uri.path();
    let mut asked: Map<String, Value> = serde_json::from_slice(body).ok()?; // silent-ok: goes out as it is
    if path.ends_with(":generateContent") {
        let there = uri.to_string();
        let there = there.replacen(":generateContent", ":streamGenerateContent", 1);
        let join = if there.contains('?') { '&' } else { '?' };
        return Some((Wire::Gemini, format!("{there}{join}alt=sse"), body.clone()));
    }
    let wire = if path.ends_with("/chat/completions") {
        asked.insert("stream_options".into(), json!({"include_usage": true}));
        Wire::Chat
    } else if path.ends_with("/api/chat") {
        Wire::Ollama
    } else {
        return None;
    };
    asked.insert("stream".into(), json!(true));
    let body = serde_json::to_vec(&asked).ok()?; // silent-ok: goes out as it was
    Some((wire, uri.to_string(), Bytes::from(body)))
}

#[derive(Default)]
struct Call {
    index: Option<u64>,
    id: String,
    name: String,
    arguments: String,
    /// What else a provider hangs on a call (a signature to send back).
    more: Map<String, Value>,
}

pub(super) struct Answer {
    wire: Wire,
    /// What is said of the answer as a whole; the last word counts.
    frame: Map<String, Value>,
    /// The one answer in it: a choice, a candidate.
    choice: Map<String, Value>,
    message: Map<String, Value>,
    calls: Vec<Call>,
    over: bool,
    closed: bool,
}

impl Answer {
    pub(super) fn new(wire: Wire) -> Self {
        Self {
            wire,
            frame: Map::new(),
            choice: Map::new(),
            message: Map::new(),
            calls: Vec::new(),
            over: false,
            closed: false,
        }
    }

    /// The provider said that the answer ends here, and how.
    pub(super) fn is_over(&self) -> bool {
        self.over
    }

    /// Nothing more comes.
    pub(super) fn is_closed(&self) -> bool {
        self.closed
    }

    pub(super) fn take(&mut self, part: &str) -> Result<Vec<Said>, Trouble> {
        if part.trim() == "[DONE]" {
            self.over = true;
            self.closed = true;
            return Ok(Vec::new());
        }
        let mut part: Map<String, Value> =
            serde_json::from_str(part).map_err(|error| Trouble::Garbled(error.to_string()))?;
        if let Some(error) = part.remove("error").filter(|error| !error.is_null()) {
            return Err(refused(error));
        }
        let mut said = Vec::new();
        match self.wire {
            Wire::Chat => {
                let choices = part.remove("choices");
                self.frame.extend(known(part));
                if let Some(choice) = first(choices) {
                    self.choice(choice, &mut said)?;
                }
            }
            Wire::Ollama => {
                let message = part.remove("message");
                self.frame.extend(known(part));
                if let Some(Value::Object(message)) = message {
                    self.message(message, &mut said);
                }
                if self.frame.get("done") == Some(&json!(true)) {
                    self.over = true;
                    self.closed = true;
                }
            }
            Wire::Gemini => {
                let candidates = part.remove("candidates");
                // A question it will not answer has none.
                self.over |= part
                    .get("promptFeedback")
                    .is_some_and(|f| f.get("blockReason").is_some());
                self.frame.extend(known(part));
                if let Some(candidate) = first(candidates) {
                    self.candidate(candidate, &mut said);
                }
            }
        }
        Ok(said)
    }

    fn choice(
        &mut self,
        mut choice: Map<String, Value>,
        said: &mut Vec<Said>,
    ) -> Result<(), Trouble> {
        if let Some(error) = choice.remove("error").filter(|error| !error.is_null()) {
            return Err(refused(error));
        }
        let message = choice.remove("delta");
        let message = message.or_else(|| choice.remove("message"));
        if choice.get("finish_reason").is_some_and(Value::is_string) {
            self.over = true;
            said.push(Said::Else);
        }
        choice.remove("logprobs");
        self.choice.extend(known(choice));
        if let Some(Value::Object(message)) = message {
            self.message(message, said);
        }
        Ok(())
    }

    /// One more piece of the message (Chat, Ollama).
    fn message(&mut self, piece: Map<String, Value>, said: &mut Vec<Said>) {
        // The same thought under two names is one thought.
        let thought = ["reasoning_content", "reasoning", "thinking"]
            .iter()
            .find_map(|key| piece.get(*key)?.as_str().filter(|text| !text.is_empty()));
        if let Some(thought) = thought {
            said.push(Said::Thought(thought.to_string()));
        }
        for (key, value) in piece {
            match (key.as_str(), value) {
                (_, Value::Null) => {}
                ("role", role) => {
                    self.message.entry("role").or_insert(role);
                }
                ("tool_calls", Value::Array(calls)) if self.wire == Wire::Chat => {
                    for call in calls {
                        if let Value::Object(call) = call {
                            self.call(call);
                            said.push(Said::Else);
                        }
                    }
                }
                ("reasoning_details", Value::Array(details)) => {
                    let kept = self.message.entry(key).or_insert_with(|| json!([]));
                    if let Value::Array(kept) = kept {
                        details
                            .into_iter()
                            .for_each(|detail| thought_part(kept, detail));
                    }
                }
                (_, Value::Array(items)) => {
                    let kept = self.message.entry(key).or_insert_with(|| json!([]));
                    if let Value::Array(kept) = kept {
                        kept.extend(items);
                    }
                    said.push(Said::Else);
                }
                (name, Value::String(text)) => {
                    if name == "content" && !text.is_empty() {
                        said.push(Said::Text(text.clone()));
                    }
                    append(&mut self.message, key, text);
                }
                (_, other) => {
                    self.message.insert(key, other);
                }
            }
        }
    }

    /// One more piece of a tool call. Which one, its index says; servers
    /// that leave it out, or give every call the same, tell them apart by id.
    fn call(&mut self, mut piece: Map<String, Value>) {
        let index = piece.remove("index").and_then(|index| index.as_u64());
        let id = match piece.remove("id") {
            Some(Value::String(id)) => id,
            _ => String::new(),
        };
        let same = |call: &Call| id.is_empty() || call.id.is_empty() || call.id == id;
        let at = match index {
            Some(_) => self.calls.iter().rposition(|c| c.index == index && same(c)),
            None => self
                .calls
                .len()
                .checked_sub(1)
                .filter(|at| same(&self.calls[*at])),
        };
        let at = at.unwrap_or_else(|| {
            self.calls.push(Call {
                index,
                ..Call::default()
            });
            self.calls.len() - 1
        });
        let call = &mut self.calls[at];
        if call.id.is_empty() {
            call.id = id;
        }
        if let Some(Value::Object(mut function)) = piece.remove("function") {
            if let Some(Value::String(name)) = function.remove("name")
                && call.name.is_empty()
            {
                call.name = name;
            }
            match function.remove("arguments") {
                Some(Value::String(more)) => call.arguments.push_str(&more),
                Some(whole @ Value::Object(_)) => call.arguments = whole.to_string(),
                _ => {}
            }
        }
        piece.remove("type");
        call.more.extend(known(piece));
    }

    fn candidate(&mut self, mut candidate: Map<String, Value>, said: &mut Vec<Said>) {
        let content = candidate.remove("content");
        if candidate.get("finishReason").is_some_and(Value::is_string) {
            self.over = true;
            said.push(Said::Else);
        }
        self.choice.extend(known(candidate));
        let Some(Value::Object(mut content)) = content else {
            return;
        };
        let parts = content.remove("parts");
        self.message.extend(known(content));
        let kept = self.message.entry("parts").or_insert_with(|| json!([]));
        let (Value::Array(kept), Some(Value::Array(parts))) = (kept, parts) else {
            return;
        };
        for part in parts {
            let text = part.get("text").and_then(Value::as_str).unwrap_or_default();
            let thought = part.get("thought") == Some(&json!(true));
            said.push(match (text.is_empty(), thought) {
                (true, _) => Said::Else,
                (false, true) => Said::Thought(text.to_string()),
                (false, false) => Said::Text(text.to_string()),
            });
            gemini_part(kept, part);
        }
    }

    /// The body a whole answer would have had.
    pub(super) fn whole(self) -> Value {
        let Self {
            wire,
            mut frame,
            mut choice,
            mut message,
            calls,
            ..
        } = self;
        match wire {
            Wire::Chat => {
                let calls: Vec<Value> = calls.into_iter().enumerate().map(whole_call).collect();
                message.entry("role").or_insert_with(|| json!("assistant"));
                // One that only calls tools: the word every reader takes.
                message.entry("content").or_insert_with(|| json!(""));
                if !calls.is_empty() {
                    message.insert("tool_calls".into(), json!(calls));
                }
                choice.insert("index".into(), json!(0));
                choice.insert("message".into(), Value::Object(message));
                choice
                    .entry("finish_reason")
                    .or_insert_with(|| json!("stop"));
                for (key, missing) in [
                    ("id", json!("")),
                    ("model", json!("")),
                    ("created", json!(0)),
                ] {
                    frame.entry(key).or_insert(missing);
                }
                frame.insert("object".into(), json!("chat.completion"));
                frame.insert("choices".into(), json!([choice]));
            }
            Wire::Ollama => {
                message.entry("role").or_insert_with(|| json!("assistant"));
                message.entry("content").or_insert_with(|| json!(""));
                frame.insert("message".into(), Value::Object(message));
            }
            Wire::Gemini => {
                let mut candidates = Vec::new();
                if !choice.is_empty() || !message.is_empty() {
                    if !message.is_empty() {
                        choice.insert("content".into(), Value::Object(message));
                    }
                    candidates.push(Value::Object(choice));
                }
                frame.insert("candidates".into(), Value::Array(candidates));
            }
        }
        Value::Object(frame)
    }
}

fn whole_call((at, call): (usize, Call)) -> Value {
    let mut out = call.more;
    let id = if call.id.is_empty() {
        format!("call_{at}")
    } else {
        call.id
    };
    let arguments = legible_arguments(call.arguments);
    out.insert("index".into(), json!(at));
    out.insert("id".into(), json!(id));
    out.insert("type".into(), json!("function"));
    out.insert(
        "function".into(),
        json!({"name": call.name, "arguments": arguments}),
    );
    Value::Object(out)
}

/// A call's arguments as rig can read them, whatever the model wrote.
fn legible_arguments(raw: String) -> String {
    if raw.trim().is_empty() {
        return "{}".to_string();
    }
    if serde_json::from_str::<serde::de::IgnoredAny>(&raw).is_ok() {
        return raw;
    }
    let (read, trouble) = parse_tool_call_args_allow_trailing_lossy(&raw);
    match trouble {
        None => read.to_string(),
        Some(why) => json!({UNREADABLE: format!("{why}\nAs written:\n{raw}")}).to_string(),
    }
}

/// `body`, a whole answer, with every call's arguments made legible.
pub(super) fn legible(body: Bytes) -> Bytes {
    let Ok(mut answer) = serde_json::from_slice::<Value>(&body) else {
        return body; // rig says what is wrong with it
    };
    let mut mended = false;
    let choices = answer.get_mut("choices").and_then(Value::as_array_mut);
    for choice in choices.into_iter().flatten() {
        let calls = choice.pointer_mut("/message/tool_calls");
        for call in calls.and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(Value::String(raw)) = call.pointer_mut("/function/arguments") {
                let read = legible_arguments(raw.clone());
                mended |= read != *raw;
                *raw = read;
            }
        }
    }
    match serde_json::to_vec(&answer) {
        Ok(answer) if mended => Bytes::from(answer),
        _ => body,
    }
}

/// The arguments of a call, and why they could not be read if so.
pub(in crate::rig_adapter) fn arguments(read: Value) -> (Value, Option<String>) {
    let trouble = read.get(UNREADABLE).and_then(Value::as_str);
    match trouble.map(str::to_string) {
        Some(trouble) => (json!({}), Some(trouble)),
        None => (read, None),
    }
}

/// What is there: a later part leaves out, or has as null, what an earlier
/// one said.
fn known(part: Map<String, Value>) -> impl Iterator<Item = (String, Value)> {
    part.into_iter().filter(|(_, value)| !value.is_null())
}

fn first(list: Option<Value>) -> Option<Map<String, Value>> {
    let Some(Value::Array(list)) = list else {
        return None;
    };
    match list.into_iter().next() {
        Some(Value::Object(first)) => Some(first),
        _ => None,
    }
}

fn append(to: &mut Map<String, Value>, key: String, more: String) {
    match to.get_mut(&key) {
        Some(Value::String(text)) => text.push_str(&more),
        _ => {
            to.insert(key, Value::String(more));
        }
    }
}

/// A piece of a thought OpenRouter hands on: the next words of the one under
/// the same index, or another.
fn thought_part(kept: &mut Vec<Value>, piece: Value) {
    let Value::Object(piece) = piece else { return };
    let same = |one: &Value| {
        ["index", "type"]
            .iter()
            .all(|key| one.get(*key) == piece.get(*key))
    };
    let Some(Value::Object(one)) = kept.iter_mut().rfind(|one| same(one)) else {
        kept.push(Value::Object(piece));
        return;
    };
    for (key, value) in known(piece) {
        match (key.as_str(), value) {
            ("text" | "summary" | "data", Value::String(more)) => append(one, key, more),
            (_, value) => {
                one.insert(key, value);
            }
        }
    }
}

/// Words go on where the last part's stopped, unless that one is signed:
/// what it signs is that part and no more.
fn gemini_part(kept: &mut Vec<Value>, part: Value) {
    let words = |part: &Value| part.get("text").is_some_and(Value::is_string);
    let last = kept.last_mut().filter(|last| {
        words(last)
            && words(&part)
            && last.get("thought") == part.get("thought")
            && last.get("thoughtSignature").is_none()
    });
    match (last, part) {
        (Some(Value::Object(last)), Value::Object(part)) => {
            for (key, value) in part {
                match value {
                    Value::String(more) if key == "text" => append(last, key, more),
                    value => {
                        last.insert(key, value);
                    }
                }
            }
        }
        (_, part) => kept.push(part),
    }
}

/// An error in the middle of a stream as the refusal it would have been.
fn refused(error: Value) -> Trouble {
    let code = error.get("code").and_then(|code| match code {
        Value::Number(code) => code.as_u64(),
        Value::String(code) => code.parse().ok(), // silent-ok: a word is no status
        _ => None,
    });
    let status = code
        .and_then(|code| u16::try_from(code).ok()) // silent-ok: as above
        .and_then(|code| reqwest::StatusCode::from_u16(code).ok()) // silent-ok: as above
        .filter(|status| status.is_client_error() || status.is_server_error())
        .unwrap_or(reqwest::StatusCode::BAD_GATEWAY);
    Trouble::Refused(status, json!({"error": error}).to_string())
}
