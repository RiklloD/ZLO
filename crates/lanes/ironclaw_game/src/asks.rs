//! From the person to the agent and back: what they point at and say becomes
//! a message with everything the game knows of it, and what the agent changed
//! becomes something to try.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::error::{Answer, GameError};
use crate::live::{Ask, MAX_ASKS, Ready};
use crate::project::{self, now_ms};
use crate::{Found, Inner};

const PROMPT: &str = include_str!("../prompts/ask.md");
const MAX_WORDS: usize = 4_000;
/// The selection as the message shows it; the rest is a call away.
const MAX_SELECTION: usize = 5_000;

fn clip(text: &str, most: usize) -> String {
    let mut out: String = text.chars().take(most).collect();
    if text.chars().count() > most {
        out.push('…');
    }
    out
}

/// `template` with each `{name}` replaced by its value, once: what a value says
/// is not looked at again.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some((before, after)) = rest.split_once('{') {
        out.push_str(before);
        let known = after
            .split_once('}')
            .and_then(|(name, on)| Some((values.iter().find(|v| v.0 == name)?.1, on)));
        match known {
            Some((value, on)) => {
                out.push_str(value);
                rest = on;
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

impl Inner {
    /// Said in the game itself, over what was pointed at.
    pub(crate) async fn asked(self: Arc<Self>, game: &str, client: &str, text: &str) {
        let Some(found) = self.record_dir(game) else {
            return;
        };
        if let Err(error) = self
            .ask(&found, &json!({"text": text, "client": client}))
            .await
        {
            tracing::debug!(
                message = error.message,
                "what the person asked was not taken"
            );
        }
    }

    /// Keeps the moment, and lays the message ready for the app to hand to
    /// the agent that works on this game.
    pub(crate) async fn ask(&self, found: &Found, raw: &Value) -> Answer {
        let text = raw["text"].as_str().unwrap_or_default().trim();
        if text.is_empty() {
            return Err(GameError::invalid("text is required"));
        }
        let text = clip(text, MAX_WORDS);
        let client = raw["client"].as_str();
        let moment = if raw["moment"].is_string() {
            raw["moment"].as_str().map(str::to_string)
        } else {
            let title = clip(text.lines().next().unwrap_or_default(), 70);
            self.capture(
                found,
                &json!({"title": title, "note": text, "client": client, "seconds": raw["seconds"].as_f64().unwrap_or(12.0)}),
            )
            .await
            .ok() // silent-ok: what was said counts also while the game does not run
            .and_then(|kept| kept["moment"]["id"].as_str().map(str::to_string))
        };
        let mut selection = self.with_session(found.id(), |s| {
            s.client(client).and_then(|c| c.selection.clone())
        });
        if let Some(selection) = selection.as_mut() {
            self.with_code(found, selection);
        }
        let selection = selection.map_or_else(
            || "nothing: they mean the game as a whole".to_string(),
            |s| {
                let whole = serde_json::to_string_pretty(&s).unwrap_or_default();
                // The game's own words stay within the fence they are quoted in.
                clip(&whole.replace('`', "\\u0060"), MAX_SELECTION)
            },
        );
        let kept = moment.as_ref().map_or_else(
            || "The game was not running, so no moment was kept.".to_string(),
            |id| {
                format!(
                    "The last seconds before that are kept as moment `{id}`: the state they began \
                     from, every input, every event, and pictures (action=moment moment={id})."
                )
            },
        );
        let replay = moment.as_ref().map_or_else(String::new, |id| {
            format!("action=replay moment={id} plays that very moment again and says what came out differently.")
        });
        let prompt = fill(
            PROMPT,
            &[
                ("name", &found.game.name),
                ("id", found.id()),
                ("dir", &found.dir.to_string_lossy()),
                ("text", &text.replace('\n', "\n> ")),
                ("selection", &selection),
                ("moment", &kept),
                ("replay", &replay),
            ],
        );
        let ask = Ask {
            id: project::id("ask"),
            game: found.id().to_string(),
            text,
            prompt,
            moment,
            wall: now_ms(),
        };
        // Taken at once by whoever asked for it to be; else it waits for the app.
        if raw["take"] != true {
            self.with_session(found.id(), |s| {
                s.asks.push(ask.clone());
                let over = s.asks.len().saturating_sub(MAX_ASKS);
                s.asks.drain(..over);
            });
        }
        self.touch(found.id());
        Ok(json!({"ask": ask}))
    }

    /// The app gave it to an agent.
    pub(crate) fn ask_taken(&self, found: &Found, raw: &Value) -> Answer {
        let id = raw["ask"].as_str().unwrap_or_default();
        let known = self.with_session(found.id(), |s| {
            let before = s.asks.len();
            s.asks.retain(|a| a.id != id);
            before != s.asks.len()
        });
        if let Some(thread) = raw["thread"].as_str() {
            let (thread, profile) = (
                thread.to_string(),
                raw["profile"].as_str().map(str::to_string),
            );
            self.change_record(found.id(), |g| {
                g.thread = Some(thread);
                if profile.is_some() {
                    g.profile = profile;
                }
            })?;
        }
        self.touch(found.id());
        Ok(json!({"known": known}))
    }

    /// An agent is through: the person gets "Try changes", here and in the
    /// game itself.
    pub(crate) fn ready(&self, found: &Found, raw: &Value) -> Answer {
        if raw["clear"] == true {
            self.with_session(found.id(), |s| s.ready = None);
            self.touch(found.id());
            return Ok(json!({}));
        }
        let note = raw["note"].as_str().unwrap_or_default().trim();
        if note.is_empty() {
            return Err(GameError::invalid(
                "note is required: what you changed, in a sentence the player understands",
            ));
        }
        if let Some(moment) = raw["moment"].as_str() {
            crate::moments::load(found, moment)?;
        }
        let ready = Ready {
            id: project::id("ready"),
            note: clip(note, 600),
            moment: raw["moment"].as_str().map(str::to_string),
            variant: raw["variant"].as_str().map(str::to_string),
            wall: now_ms(),
        };
        self.with_session(found.id(), |s| {
            s.ready = Some(ready.clone());
            for c in s.clients.iter_mut().filter(|c| !c.gone) {
                c.tell(json!({"op": "say", "args": ready}));
            }
        });
        self.touch(found.id());
        Ok(json!({"ready": ready}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_person_says_is_not_read_as_a_part_of_the_message() {
        let said = fill(
            "{name}: {text} {json: 1}",
            &[("name", "{text}"), ("text", "why {name}?")],
        );
        assert_eq!(said, "{text}: why {name}? {json: 1}");
    }
}
