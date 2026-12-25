//! Anthropic prompt caching: where the explicit `cache_control` breakpoints go.
//!
//! An entry is written only at a breakpoint, and a later request reads it only
//! if everything up to that point is byte-identical. A breakpoint therefore
//! belongs on the last block the next request will repeat. Host reminders
//! (recalled memory, the clock, loop control) are rebuilt for every request, so
//! they get a block of their own behind it.

use super::{
    AnthropicContent, AnthropicContentBlock, AnthropicRequest, AnthropicSystem,
    AnthropicSystemBlock,
};
use crate::config::CacheRetention;

/// How far before the last conversation breakpoint the second one sits. The API
/// looks for an entry at most 20 positions back from each breakpoint, so two
/// that are 15 apart find one up to 34 back. The host shortens old tool results
/// a few steps behind the tail, which makes the newest entries unreadable and
/// puts the newest readable one just out of a single breakpoint's sight.
const SECOND_BREAKPOINT_DISTANCE: usize = 15;

/// Place the explicit Anthropic `cache_control` breakpoints (issue #6984):
/// the system prompt, the last tool definition, and two in the conversation
/// (four is the API's limit): the last block the next request will repeat,
/// which is the one before the trailing host reminders, and one
/// [`SECOND_BREAKPOINT_DISTANCE`] before it. The tool/system prefix and the
/// growing conversation so cache independently. All markers carry the same
/// TTL, satisfying Anthropic's longer-TTL-first ordering rule. No-op when
/// retention is `None` (plain-string system, no markers).
pub(super) fn apply_cache_breakpoints(request: &mut AnthropicRequest, retention: CacheRetention) {
    let Some(marker) = retention.cache_control_json() else {
        return;
    };

    // convert_messages only ever produces the string form, but restore any
    // other value untouched rather than dropping it on the floor.
    request.system = match request.system.take() {
        Some(AnthropicSystem::Text(text)) => {
            Some(AnthropicSystem::Blocks(vec![AnthropicSystemBlock {
                block_type: "text",
                text,
                cache_control: Some(marker.clone()),
            }]))
        }
        other => other,
    };

    if let Some(tools) = request.tools.as_mut()
        && let Some(last) = tools.last_mut()
    {
        last.cache_control = Some(marker.clone());
    }

    let mut walk = BreakpointWalk::default();
    for message in request.messages.iter_mut().rev() {
        match &mut message.content {
            // Empty text blocks cannot carry cache_control (API rejects
            // them), so an empty message keeps the string form.
            AnthropicContent::Text(text) if text.is_empty() => {}
            AnthropicContent::Text(text) => {
                if walk.step_onto(true, None) {
                    message.content = AnthropicContent::Blocks(vec![AnthropicContentBlock::Text {
                        text: std::mem::take(text),
                        cache_control: Some(marker.clone()),
                    }]);
                }
            }
            AnthropicContent::Blocks(blocks) => {
                for block in blocks.iter_mut().rev() {
                    let run = match block {
                        AnthropicContentBlock::ToolUse { .. } => Some(ToolRun::Calls),
                        AnthropicContentBlock::ToolResult { .. } => Some(ToolRun::Results),
                        _ => None,
                    };
                    if walk.step_onto(block.can_carry_breakpoint(), run) {
                        block.set_cache_control(marker.clone());
                    }
                }
            }
        }
        if walk.placed == 2 {
            break;
        }
    }
}

/// Neighbouring blocks the API's lookback counts as one position.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolRun {
    Calls,
    Results,
}

/// Walks the conversation from its end and says where a breakpoint goes.
#[derive(Default)]
struct BreakpointWalk {
    placed: usize,
    /// Positions walked since the first breakpoint.
    distance: usize,
    run: Option<ToolRun>,
}

impl BreakpointWalk {
    fn step_onto(&mut self, can_carry: bool, run: Option<ToolRun>) -> bool {
        if self.placed > 0 && (run.is_none() || run != self.run) {
            self.distance += 1;
        }
        self.run = run;
        let due = match self.placed {
            0 => true,
            1 => self.distance >= SECOND_BREAKPOINT_DISTANCE,
            _ => false,
        };
        let place = due && can_carry;
        self.placed += usize::from(place);
        place
    }
}

/// Append a host reminder to a user message as its trailing block. Reminders
/// in a row share one block, and the blank line that sets a reminder off from
/// the text before it is part of the reminder: the model reads the same text
/// as if it were one string, and the person's text stays byte-identical to how
/// the next request repeats it.
pub(super) fn push_host_reminder(content: &mut AnthropicContent, reminder: String) {
    match content {
        AnthropicContent::Text(text) => {
            let text = std::mem::take(text);
            let separated = format!("\n\n{reminder}");
            // The API rejects text blocks without visible characters.
            *content = AnthropicContent::Blocks(if text.trim().is_empty() {
                vec![AnthropicContentBlock::HostReminder {
                    text: text + &separated,
                }]
            } else {
                vec![
                    AnthropicContentBlock::Text {
                        text,
                        cache_control: None,
                    },
                    AnthropicContentBlock::HostReminder { text: separated },
                ]
            });
        }
        AnthropicContent::Blocks(blocks) => match blocks.last_mut() {
            Some(AnthropicContentBlock::HostReminder { text }) => {
                text.push_str("\n\n");
                text.push_str(&reminder);
            }
            _ => blocks.push(AnthropicContentBlock::HostReminder { text: reminder }),
        },
    }
}
