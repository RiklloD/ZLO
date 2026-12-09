//! A streamed reply or thought, cumulative, broadcast in bounded steps.
//!
//! Each broadcast carries the whole body so far, so a delta that lands soon
//! after the last one waits for the next step instead of copying the body
//! again. A step that comes due with nothing new arriving still goes out:
//! the turn arms one trailing flush ([`LiveBuffer::due_in`]).

use std::time::Duration;

use tokio::time::Instant;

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
    /// When the body was last broadcast, on Tokio's clock (the one the
    /// trailing flush sleeps on).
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
    fn flush_due(&self) -> Option<Duration> {
        if self.flush_armed {
            return None;
        }
        match (self.thinking.due_in(), self.text.due_in()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

impl CliBridge {
    /// With text or thinking held back, arm one trailing flush per turn.
    /// Called under the `live` lock.
    pub(super) fn arm_flush(&self, thread: &ThreadId, run_id: &str, turn: &mut LiveTurn) {
        let Some(due) = turn.flush_due() else { return };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::debug!("cli bridge: no runtime for the trailing text flush");
            return;
        };
        turn.flush_armed = true;
        let me = self.me.clone();
        let thread = thread.clone();
        let run_id = run_id.to_string();
        runtime.spawn(async move {
            tokio::time::sleep(due).await;
            let Some(bridge) = me.upgrade() else { return };
            let Ok(mut live) = bridge.live.lock() else {
                return;
            };
            let Some(turn) = live.get_mut(&thread).filter(|t| t.run_id == run_id) else {
                return;
            };
            turn.flush_armed = false;
            let unsent = turn.flush();
            // Emit under `live` (broadcast send is non-blocking) so a flush
            // never overtakes a later delta or turn end.
            bridge.emit_text(&thread, &run_id, unsent);
        });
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
        let again = tokio::time::timeout(Duration::from_millis(100), events.recv()).await;
        assert!(again.is_err(), "no duplicate broadcast: {again:?}");
    }
}
