//! `?text=added`: a growing text as the words it grew by.
//!
//! The projection publishes a live text whole at each step, so a stream that
//! passes it on sends every word again with every later one. A client that
//! asks is sent a text whole once per connection and then only what is new:
//! "from byte N of it, these words". What the client was sent is this
//! connection's own state, so a new connection begins with the whole text.

use ironclaw_host_api::turn::TurnRunId;
use ironclaw_product_contracts::outbound::ProductProjectionItem;
use serde::Serialize;

use crate::webui_v2::schema::WebChatV2Event;

/// The value of the `text` query parameter that asks for [`TextAdded`] frames.
pub(crate) const TEXT_ADDED_WISH: &str = "added";
pub(crate) const TEXT_ADDED_EVENT: &str = "text_added";

/// `add` belongs at byte `at` (UTF-8) of the text `id`, which is where the
/// text the client holds ends. Everything else about the text is unchanged.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename = "text_added")]
pub(crate) struct TextAdded {
    id: String,
    at: usize,
    add: String,
}

/// The last answer text and the last reasoning text of one connection: the two
/// that can grow. One of each keeps what is held bounded, and the client keeps
/// the same two without being told which.
#[derive(Debug, Default)]
pub(crate) struct SentTexts {
    answer: Option<SentText>,
    thinking: Option<SentText>,
}

#[derive(Debug)]
struct SentText {
    about: About,
    body: String,
}

/// Everything a text item says beside its words.
#[derive(Debug, PartialEq, Eq)]
struct About {
    id: String,
    run_id: Option<TurnRunId>,
    finalized: bool,
    narration: bool,
}

impl SentTexts {
    /// What `event` adds to a text this connection was sent whole. `None`: the
    /// event goes out as it is, and the texts in it are the ones to add to.
    pub(crate) fn added(&mut self, event: &WebChatV2Event) -> Option<TextAdded> {
        let (WebChatV2Event::ProjectionUpdate { state }
        | WebChatV2Event::ProjectionSnapshot { state }) = event
        else {
            return None;
        };
        let alone = state.items.len() == 1;
        for item in &state.items {
            let Some((sent, about, body)) = self.sent(item) else {
                continue;
            };
            if alone
                && let Some(sent) = sent.as_mut()
                && sent.about == about
                && let Some(add) = body.strip_prefix(sent.body.as_str())
            {
                let at = sent.body.len();
                sent.body.push_str(add);
                return Some(TextAdded {
                    id: about.id,
                    at,
                    add: add.to_string(),
                });
            }
            *sent = Some(SentText {
                about,
                body: body.to_string(),
            });
        }
        None
    }

    fn sent<'item>(
        &mut self,
        item: &'item ProductProjectionItem,
    ) -> Option<(&mut Option<SentText>, About, &'item str)> {
        match item {
            ProductProjectionItem::Text {
                id,
                run_id,
                body,
                finalized,
                narration,
            } => {
                let about = About {
                    id: id.clone(),
                    run_id: *run_id,
                    finalized: *finalized,
                    narration: *narration,
                };
                Some((&mut self.answer, about, body))
            }
            ProductProjectionItem::Thinking { id, run_id, body } => {
                let about = About {
                    id: id.clone(),
                    run_id: *run_id,
                    finalized: false,
                    narration: false,
                };
                Some((&mut self.thinking, about, body))
            }
            _ => None,
        }
    }
}
