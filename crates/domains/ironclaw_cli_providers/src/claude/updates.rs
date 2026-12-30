//! Lines for the person that Claude writes as thinking.
//!
//! From 5.1 on, what Claude says ahead of a tool call ("The tests pass, now
//! the docs") arrives as a second thinking block of the message, never as
//! text (T3 Code's `claudeWritesUpdatesAsThinking`). Shown as thinking it is
//! folded away, and the session journal's thinking is not shown at all.

use serde_json::Value;

/// Whether `model` (`claude-opus-5-6`, `claude-haiku-5-5-20261001`) writes
/// these lines as thinking.
fn writes_updates_as_thinking(model: &str) -> bool {
    let mut parts = model.split('-').skip(2);
    let mut number = || {
        let part = parts.next().filter(|p| p.len() <= 2)?;
        part.parse::<u32>().ok() // silent-ok: a name without a version is an older or unknown model
    };
    match number() {
        Some(5) => number().is_some_and(|minor| minor >= 1),
        Some(major) => major > 5,
        None => false,
    }
}

/// A finished block that was held back until what follows it was known.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Said {
    Update(String),
    Thought(String),
}

/// Finds them in the live stream: a second thinking block is held until the
/// next block says what it was.
#[derive(Debug, Default)]
pub(super) struct UpdateSplitter {
    enabled: bool,
    after_thinking: bool,
    held: Option<String>,
}

impl UpdateSplitter {
    /// The block in flight is held back.
    pub(super) fn holds(&self) -> bool {
        self.held.is_some()
    }

    /// Fold one stream event in; what was held back is handed out once.
    pub(super) fn push(&mut self, event: &Value) -> Option<Said> {
        match event["type"].as_str()? {
            "message_start" => {
                let model = event["message"]["model"].as_str().unwrap_or_default();
                let held = self.held.take();
                *self = Self {
                    enabled: writes_updates_as_thinking(model),
                    ..Self::default()
                };
                held.and_then(thought)
            }
            "content_block_start" => {
                let kind = event["content_block"]["type"].as_str().unwrap_or_default();
                let held = self.held.take();
                let thinks = kind == "thinking";
                if thinks && self.enabled && self.after_thinking {
                    self.held = Some(String::new());
                }
                self.after_thinking = thinks;
                let held = held.filter(|text| !text.trim().is_empty())?;
                Some(if kind == "tool_use" {
                    Said::Update(held.trim().to_string())
                } else {
                    Said::Thought(held)
                })
            }
            "content_block_delta" => {
                if let (Some(held), Some(more)) =
                    (self.held.as_mut(), event["delta"]["thinking"].as_str())
                {
                    held.push_str(more);
                }
                None
            }
            "message_stop" => self.held.take().and_then(thought),
            _ => None,
        }
    }
}

fn thought(text: String) -> Option<Said> {
    (!text.trim().is_empty()).then_some(Said::Thought(text))
}

/// Finds them in the journal, which has one row per block.
#[derive(Debug, Default)]
pub(super) struct JournalUpdates {
    /// The latest thinking row: its message, its text, and whether another
    /// thinking row of that message came before it.
    last: Option<(String, String, bool)>,
}

impl JournalUpdates {
    /// Fold one row in: the line that belongs ahead of its tool call.
    pub(super) fn push(&mut self, row: &Value) -> Option<String> {
        if row["type"] != "assistant" {
            return None;
        }
        let message = &row["message"];
        let id = message["id"].as_str().unwrap_or_default();
        let mut update = None;
        for block in message["content"].as_array().into_iter().flatten() {
            let last = self.last.take().filter(|(of, _, _)| of == id);
            if block["type"] == "thinking" {
                let text = block["thinking"].as_str().unwrap_or_default();
                self.last = Some((id.to_string(), text.trim().to_string(), last.is_some()));
            } else if block["type"] == "tool_use"
                && let Some((_, text, true)) = last
                && !text.is_empty()
                && writes_updates_as_thinking(message["model"].as_str().unwrap_or_default())
            {
                update = Some(text);
            }
        }
        update
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_newer_models_write_updates_as_thinking() {
        for (model, writes) in [
            ("claude-opus-5-6", true),
            ("claude-sonnet-6", true),
            ("claude-haiku-5-5-20261001", true),
            ("claude-opus-5", false),
            ("claude-opus-5-20260401", false),
            ("claude-haiku-4-5-20251001", false),
            ("<synthetic>", false),
        ] {
            assert_eq!(writes_updates_as_thinking(model), writes, "{model}");
        }
    }
}
