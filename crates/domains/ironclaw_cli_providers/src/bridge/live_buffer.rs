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

use std::sync::atomic::{AtomicU64, Ordering};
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

/// Tells one armed trailing flush from any other, across turns and
/// bridges: a timer acts only while its turn still holds its token.
static NEXT_FLUSH: AtomicU64 = AtomicU64::new(1);

impl LiveBuffer {
    /// The body, if held text is due now (its window has ended).
    fn flush_if_due(&mut self) -> Option<String> {
        // Timers never fire early; a sliver of clock skew still counts.
        if self.due_in()? > Duration::from_millis(1) {
            return None;
        }
        self.flush()
    }
}

impl LiveTurn {
    /// How long until the held text or thinking is due; `None` with
    /// nothing held.
    fn held_due(&self) -> Option<Duration> {
        match (self.thinking.due_in(), self.text.due_in()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

impl CliBridge {
    /// With text or thinking held back and no trailing flush armed, arm one
    /// for when the first of them is due. Called under the `live` lock.
    pub(super) fn arm_flush(&self, thread: &ThreadId, run_id: &str, turn: &mut LiveTurn) {
        if turn.flush_armed.is_some() {
            return;
        }
        let Some(due) = turn.held_due() else { return };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            // No caller today: the held text waits for the next delta.
            tracing::debug!("cli bridge: no runtime for the trailing text flush");
            return;
        };
        let token = NEXT_FLUSH.fetch_add(1, Ordering::Relaxed);
        turn.flush_armed = Some(token);
        let me = self.me.clone();
        let thread = thread.clone();
        let run_id = run_id.to_string();
        runtime.spawn(async move {
            tokio::time::sleep(due).await;
            let Some(bridge) = me.upgrade() else { return };
            let Ok(mut live) = bridge.live.lock() else {
                return;
            };
            let Some(turn) = live
                .get_mut(&thread)
                .filter(|t| t.run_id == run_id && t.flush_armed == Some(token))
            else {
                // The turn ended or was replaced; its own flush (if any) is armed anew.
                return;
            };
            turn.flush_armed = None;
            // Only what is due: a delta since may have started a new window.
            let unsent = (
                turn.segment,
                turn.thinking.flush_if_due(),
                turn.text.flush_if_due(),
            );
            // Broadcast under the lock: every other publisher takes a body
            // under it too, so no newer body can go out before this older one,
            // and nothing the turn emits later (its end, a tool row) can be
            // overtaken by it.
            bridge.emit_text(&thread, &run_id, unsent);
            bridge.arm_flush(&thread, &run_id, turn);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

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

    /// Everything the bridge broadcasts until `quiet` passes with nothing new.
    async fn drain(
        events: &mut tokio::sync::broadcast::Receiver<LiveEvent>,
        quiet: Duration,
    ) -> Vec<LiveEvent> {
        let mut out = Vec::new();
        while let Ok(Ok(event)) = tokio::time::timeout(quiet, events.recv()).await {
            out.push(event);
        }
        out
    }

    /// A thought that stops mid-window (the model went quiet before its
    /// answer) still goes out whole, with no answer delta to carry it.
    #[tokio::test]
    async fn a_held_thought_goes_out_when_its_window_ends() {
        let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
        let thread = ThreadId::new("t-think").unwrap();
        bridge.turn_started(&thread, "r1");
        let mut events = bridge.subscribe();
        bridge.thinking_delta(&thread, "r1", "Weighing", true);
        bridge.thinking_delta(&thread, "r1", " options", false);
        let bodies: Vec<String> = drain(&mut events, Duration::from_millis(300))
            .await
            .into_iter()
            .filter_map(|e| match e {
                LiveEvent::Thinking { body, .. } => Some(body),
                _ => None,
            })
            .collect();
        assert_eq!(bodies, ["Weighing", "Weighing options"]);
    }

    /// The trailing flush races the driver: the first answer delta forces
    /// out the thought, and the turn ends, right as an armed flush fires.
    /// A subscriber never sees a body shrink, nor text after its turn ended.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn bodies_never_go_backwards_while_the_flush_races_the_driver() {
        let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
        let thread = ThreadId::new("t-race").unwrap();
        let mut events = bridge.subscribe();
        let driver = {
            let bridge = Arc::clone(&bridge);
            let thread = thread.clone();
            tokio::spawn(async move {
                for k in 0..48u64 {
                    let run = format!("r{k}");
                    bridge.turn_started(&thread, &run);
                    bridge.thinking_delta(&thread, &run, "a", true);
                    bridge.thinking_delta(&thread, &run, " b", false);
                    // Around the window's end: the thought's flush fires.
                    tokio::time::sleep(Duration::from_millis(28 + k % 9)).await;
                    bridge.thinking_delta(&thread, &run, " c", false);
                    bridge.text_delta(&thread, &run, "x", true);
                    bridge.text_delta(&thread, &run, " y", false);
                    tokio::time::sleep(Duration::from_millis(28 + (k * 5) % 9)).await;
                    bridge.turn_ended(&thread, &run, "completed");
                }
            })
        };
        // Read while the driver runs: the broadcast keeps only 256 events.
        let (driven, seen) = tokio::join!(driver, drain(&mut events, Duration::from_millis(200)));
        driven.unwrap();
        let mut thinking: HashMap<String, usize> = HashMap::new();
        let mut text: HashMap<String, usize> = HashMap::new();
        let mut ended: HashSet<String> = HashSet::new();
        for event in seen {
            let (run, body, seen_len) = match event {
                LiveEvent::Thinking { run_id, body, .. } => (run_id, body, &mut thinking),
                LiveEvent::Text { run_id, body, .. } => (run_id, body, &mut text),
                LiveEvent::Ended { run_id, .. } => {
                    ended.insert(run_id);
                    continue;
                }
                _ => continue,
            };
            assert!(
                !ended.contains(&run),
                "{run}: {body:?} after the turn ended"
            );
            let last = seen_len.entry(run.clone()).or_default();
            assert!(body.len() >= *last, "{run}: {body:?} after a longer body");
            *last = body.len();
        }
        assert_eq!(ended.len(), 48);
        assert!(
            thinking.values().all(|n| *n == "a b c".len()),
            "{thinking:?}"
        );
        assert!(text.values().all(|n| *n == "x y".len()), "{text:?}");
    }
}
