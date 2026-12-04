//! A streamed reply or thought, cumulative, broadcast in bounded steps.
//!
//! Each broadcast carries the whole body so far, so a delta that lands soon
//! after the last one waits for the next step instead of copying the body
//! again. A step that comes due with nothing new arriving still goes out:
//! the turn arms one trailing flush ([`LiveBuffer::due_in`]). Without it the
//! held tail sat until the provider's next delta. Claude sends a delta about
//! every 50 ms, and against a 50 ms window every other one was held, so the
//! thread received text at an uneven 50/100 ms beat, and a pause kept the
//! last words back for its whole length.

use std::time::{Duration, Instant};

use ironclaw_host_api::ids::ThreadId;

use super::{CliBridge, LiveTurn};

/// The live text is cumulative; broadcasting it at most this often keeps a
/// long reply from being copied once per token. Just under a provider's
/// usual delta spacing, so a steady stream goes out delta by delta and only
/// a burst (several deltas at once) is folded into one broadcast.
pub(super) const TEXT_EMIT_EVERY: Duration = Duration::from_millis(33);

/// One cumulative streamed body, broadcast at most every [`TEXT_EMIT_EVERY`].
#[derive(Default)]
pub(super) struct LiveBuffer {
    pub(super) body: String,
    /// When the body was last broadcast; `None` while nothing is unsent.
    sent_at: Option<Instant>,
    unsent: bool,
}

impl LiveBuffer {
    /// Append a delta; `new_block` separates blocks with a blank line, the
    /// same join the durable timeline uses. Returns the body when it is due.
    pub(super) fn push(&mut self, delta: &str, new_block: bool) -> Option<String> {
        if new_block && !self.body.is_empty() {
            self.body.push_str("\n\n");
        }
        self.body.push_str(delta);
        self.unsent = true;
        if self
            .sent_at
            .is_some_and(|at| at.elapsed() < TEXT_EMIT_EVERY)
        {
            return None;
        }
        self.flush()
    }

    /// The body to broadcast now, if it changed since the last one.
    pub(super) fn flush(&mut self) -> Option<String> {
        if !self.unsent {
            return None;
        }
        self.unsent = false;
        self.sent_at = Some(Instant::now());
        Some(self.body.clone())
    }

    /// How long until held text may go out; `None` with nothing held.
    pub(super) fn due_in(&self) -> Option<Duration> {
        if !self.unsent {
            return None;
        }
        Some(self.sent_at.map_or(Duration::ZERO, |at| {
            TEXT_EMIT_EVERY.saturating_sub(at.elapsed())
        }))
    }
}

impl LiveTurn {
    /// When text or thinking is held back and no trailing flush is armed:
    /// how long until the held text is due.
    pub(super) fn flush_due(&self) -> Option<Duration> {
        if self.flush_armed {
            return None;
        }
        match (self.thinking.due_in(), self.text.due_in()) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }
}

impl CliBridge {
    /// Send the text and thinking a turn's broadcast window held back once
    /// it is `due`, unless more deltas sent them first. Returns whether the
    /// flush is armed: without a runtime (no caller today) the held text
    /// waits for the next delta, as before.
    pub(super) fn schedule_flush(&self, thread: &ThreadId, run_id: &str, due: Duration) -> bool {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::debug!("cli bridge: no runtime for the trailing text flush");
            return false;
        };
        let me = self.me.clone();
        let thread = thread.clone();
        let run_id = run_id.to_string();
        runtime.spawn(async move {
            tokio::time::sleep(due).await;
            let Some(bridge) = me.upgrade() else { return };
            let unsent = {
                let Ok(mut live) = bridge.live.lock() else {
                    return;
                };
                let Some(turn) = live.get_mut(&thread).filter(|t| t.run_id == run_id) else {
                    return;
                };
                turn.flush_armed = false;
                turn.flush()
            };
            bridge.emit_text(&thread, &run_id, unsent);
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::{DEFAULT_APPROVAL_TIMEOUT, LiveEvent};

    #[test]
    fn a_delta_inside_the_window_is_held_and_comes_due_at_its_end() {
        let mut b = LiveBuffer::default();
        assert_eq!(b.due_in(), None, "nothing held");
        assert_eq!(
            b.push("one", false).as_deref(),
            Some("one"),
            "first goes out"
        );
        assert_eq!(b.due_in(), None);
        assert_eq!(b.push(" two", false), None, "inside the window: held");
        let due = b.due_in().expect("held text has a due time");
        assert!(due <= TEXT_EMIT_EVERY && due > Duration::ZERO, "{due:?}");
        assert_eq!(b.flush().as_deref(), Some("one two"));
        assert_eq!(b.due_in(), None, "flushed: nothing held");
        assert_eq!(b.flush(), None);
    }

    /// A delta held back by the broadcast window still goes out when the
    /// window ends, with no further delta to carry it: a provider pause (or
    /// a steady ~50 ms delta rhythm) never leaves the newest words unsent.
    #[tokio::test]
    async fn held_text_and_thinking_go_out_when_the_window_ends() {
        let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
        let thread = ThreadId::new("t-flush").unwrap();
        bridge.turn_started(&thread, "r1");
        let mut events = bridge.subscribe();
        bridge.thinking_delta(&thread, "r1", "Weighing", true);
        bridge.thinking_delta(&thread, "r1", " options", false);
        bridge.text_delta(&thread, "r1", "Hello", true);
        bridge.text_delta(&thread, "r1", " world", false);
        let mut text = None;
        let mut thinking = None;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        while text.as_deref() != Some("Hello world") {
            let event = tokio::time::timeout_at(deadline, events.recv())
                .await
                .expect("the held text goes out without another delta")
                .unwrap();
            match event {
                LiveEvent::Text { body, .. } => text = Some(body),
                LiveEvent::Thinking { body, .. } => thinking = Some(body),
                _ => {}
            }
        }
        assert_eq!(thinking.as_deref(), Some("Weighing options"));
        // One flush armed per window: nothing more goes out for the same text.
        let again = tokio::time::timeout(Duration::from_millis(100), events.recv()).await;
        assert!(again.is_err(), "no duplicate broadcast: {again:?}");
    }
}
