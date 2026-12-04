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

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::time::Instant;

use ironclaw_host_api::ids::ThreadId;

use super::{CliBridge, LiveEvent, LiveTurn, Unsent};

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

/// What one turn has broadcast of its text and thinking: the longest body
/// per segment and kind. Bodies only grow within a segment, so an older one
/// arriving late is a prefix of what already went out.
#[derive(Default)]
pub(super) struct SentText {
    run_id: String,
    longest: HashMap<(u32, bool), usize>,
}

impl CliBridge {
    /// A turn starts: its text may go out.
    pub(super) fn text_started(&self, thread: &ThreadId, run_id: &str) {
        if let Ok(mut sent) = self.sent.lock() {
            sent.insert(
                thread.clone(),
                SentText {
                    run_id: run_id.to_string(),
                    ..SentText::default()
                },
            );
        }
    }

    /// A turn ends: nothing of its text goes out after its end.
    pub(super) fn text_ended(&self, thread: &ThreadId, run_id: &str) {
        if let Ok(mut sent) = self.sent.lock()
            && sent.get(thread).is_some_and(|t| t.run_id == run_id)
        {
            sent.remove(thread);
        }
    }

    /// Broadcast bodies taken from a turn, in the order they are checked
    /// here, never older than what went out. The driver, a call's approval
    /// and a segment cut take their bodies under `live` and broadcast after,
    /// so two can race: one holding an older body may reach this point after
    /// one holding a newer body. The older one is dropped (the reader
    /// already has its words), and nothing goes out for a turn that ended
    /// or that this thread no longer runs. The trailing flush broadcasts
    /// under `live` (see [`Self::arm_flush`]).
    pub(super) fn publish_text(
        &self,
        thread: &ThreadId,
        run_id: &str,
        (segment, thinking, text): Unsent,
    ) {
        let Ok(mut sent) = self.sent.lock() else {
            return;
        };
        let Some(turn) = sent.get_mut(thread).filter(|t| t.run_id == run_id) else {
            tracing::debug!("cli bridge: text for a turn no longer live dropped");
            return;
        };
        for (is_text, body) in [(false, thinking), (true, text)] {
            let Some(body) = body else { continue };
            let longest = turn.longest.entry((segment, is_text)).or_default();
            if body.len() < *longest {
                tracing::debug!("cli bridge: an older live body dropped");
                continue;
            }
            *longest = body.len();
            let (thread, run_id) = (thread.clone(), run_id.to_string());
            // Sent under `sent`, so the order checked is the order sent.
            self.emit(if is_text {
                LiveEvent::Text {
                    thread,
                    run_id,
                    segment,
                    body,
                }
            } else {
                LiveEvent::Thinking {
                    thread,
                    run_id,
                    segment,
                    body,
                }
            });
        }
    }

    /// With text or thinking held back, arm a trailing flush for when the
    /// first of them is due, unless one already armed comes as soon.
    /// Called under the `live` lock.
    pub(super) fn arm_flush(&self, thread: &ThreadId, run_id: &str, turn: &mut LiveTurn) {
        let Some(due) = turn.held_due() else { return };
        let deadline = tokio::time::Instant::now() + due;
        if turn.flush_armed.is_some_and(|(_, armed)| armed <= deadline) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            // No caller today: the held text waits for the next delta.
            tracing::debug!("cli bridge: no runtime for the trailing text flush");
            return;
        };
        // A later arm (or none) is superseded: its timer finds another token.
        let token = NEXT_FLUSH.fetch_add(1, Ordering::Relaxed);
        turn.flush_armed = Some((token, deadline));
        let me = self.me.clone();
        let thread = thread.clone();
        let run_id = run_id.to_string();
        runtime.spawn(async move {
            tokio::time::sleep_until(deadline).await;
            let Some(bridge) = me.upgrade() else { return };
            let Ok(mut live) = bridge.live.lock() else {
                return;
            };
            let Some(turn) = live.get_mut(&thread).filter(|t| {
                t.run_id == run_id && t.flush_armed.is_some_and(|(armed, _)| armed == token)
            }) else {
                // The turn ended, was replaced, or armed an earlier flush.
                return;
            };
            turn.flush_armed = None;
            // Only what is due: a delta since may have started a new window.
            let unsent = (
                turn.segment,
                turn.thinking.flush_if_due(),
                turn.text.flush_if_due(),
            );
            // Taken and broadcast under `live`: the turn cannot end, cut its
            // segment or open a gate in between, so this text goes out before
            // anything that follows it, and its end never finds it taken but
            // not yet sent (lock order: `live`, then `sent`).
            bridge.publish_text(&thread, &run_id, unsent);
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

    /// Events until `done` says the stream is complete, under one overall
    /// limit. A lagged receiver fails the test rather than hiding events.
    async fn collect_until(
        events: &mut tokio::sync::broadcast::Receiver<LiveEvent>,
        mut done: impl FnMut(&LiveEvent) -> bool,
    ) -> Vec<LiveEvent> {
        let limit = tokio::time::Instant::now() + Duration::from_secs(20);
        let mut out = Vec::new();
        loop {
            let event = tokio::time::timeout_at(limit, events.recv())
                .await
                .expect("the stream completes")
                .expect("the receiver kept up");
            let finished = done(&event);
            out.push(event);
            if finished {
                return out;
            }
        }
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
        let bodies: Vec<String> = collect_until(
            &mut events,
            |e| matches!(e, LiveEvent::Thinking { body, .. } if body == "Weighing options"),
        )
        .await
        .into_iter()
        .filter_map(|e| match e {
            LiveEvent::Thinking { body, .. } => Some(body),
            _ => None,
        })
        .collect();
        assert_eq!(bodies, ["Weighing", "Weighing options"]);
    }

    /// Whichever path reaches the broadcast last, a body older than one
    /// already sent for its segment is dropped, other segments are not
    /// affected, and nothing goes out once the turn ended. (An approval
    /// that took `A B` under the lock can resume after the trailing flush
    /// sent `A B C`.)
    #[tokio::test]
    async fn an_older_body_or_one_after_the_end_never_goes_out() {
        let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
        let thread = ThreadId::new("t-order").unwrap();
        bridge.turn_started(&thread, "r1");
        let mut events = bridge.subscribe();
        let text = |segment, body: &str| (segment, None, Some(body.to_string()));
        bridge.publish_text(&thread, "r1", text(0, "A B C"));
        bridge.publish_text(&thread, "r1", text(0, "A B"));
        bridge.publish_text(&thread, "r1", (0, Some("t".into()), None));
        bridge.publish_text(&thread, "r1", text(1, "D"));
        bridge.publish_text(&thread, "r1", text(0, "A B C D"));
        bridge.publish_text(&thread, "r-other", text(0, "stale run"));
        bridge.turn_ended(&thread, "r1", "completed");
        bridge.publish_text(&thread, "r1", text(0, "A B C D E"));
        let seen: Vec<String> =
            collect_until(&mut events, |e| matches!(e, LiveEvent::Ended { .. }))
                .await
                .into_iter()
                .filter_map(|e| match e {
                    LiveEvent::Text { segment, body, .. } => Some(format!("{segment}:{body}")),
                    LiveEvent::Thinking { segment, body, .. } => {
                        Some(format!("{segment}:think:{body}"))
                    }
                    _ => None,
                })
                .collect();
        assert_eq!(seen, ["0:A B C", "0:think:t", "1:D", "0:A B C D"]);
        let after = tokio::time::timeout(Duration::from_millis(50), events.recv()).await;
        assert!(after.is_err(), "nothing after the end: {after:?}");
    }

    /// A flush armed for a held thought does not delay text that comes due
    /// sooner: the answer's first delta forces the thought out, and the held
    /// text arms its own, earlier flush.
    #[tokio::test(start_paused = true)]
    async fn text_due_sooner_rearms_the_flush_earlier() {
        let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
        let thread = ThreadId::new("t-rearm").unwrap();
        bridge.turn_started(&thread, "r1");
        let t0 = tokio::time::Instant::now();
        bridge.text_delta(&thread, "r1", "x", true);
        tokio::time::advance(Duration::from_millis(25)).await;
        bridge.thinking_delta(&thread, "r1", "a", true);
        // Held until 33 ms after the thought's first send: t0 + 58 ms.
        bridge.thinking_delta(&thread, "r1", " b", false);
        // Forces the thought out; the text is held until t0 + 33 ms.
        bridge.text_delta(&thread, "r1", " y", false);
        let armed = bridge
            .live
            .lock()
            .unwrap()
            .get(&thread)
            .and_then(|t| t.flush_armed)
            .map(|(_, at)| at)
            .expect("the held text armed a flush");
        assert_eq!(armed, t0 + TEXT_EMIT_EVERY);
    }

    /// The turn ends right as its last words come due: whether the trailing
    /// flush ran first or the end did, those words go out, once, before
    /// `Ended`, and nothing follows it.
    #[tokio::test(start_paused = true)]
    async fn the_last_words_go_out_before_the_end_either_way() {
        for flush_first in [true, false] {
            let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
            let thread = ThreadId::new("t-end").unwrap();
            bridge.turn_started(&thread, "r1");
            let mut events = bridge.subscribe();
            bridge.text_delta(&thread, "r1", "A", true);
            bridge.text_delta(&thread, "r1", " B", false);
            if flush_first {
                tokio::time::sleep(TEXT_EMIT_EVERY).await;
                tokio::task::yield_now().await;
            }
            bridge.turn_ended(&thread, "r1", "completed");
            // Past any flush still armed.
            tokio::time::sleep(TEXT_EMIT_EVERY * 3).await;
            let mut seen = Vec::new();
            while let Ok(event) = events.try_recv() {
                seen.push(match event {
                    LiveEvent::Text { body, .. } => body,
                    LiveEvent::Ended { .. } => "<end>".into(),
                    other => format!("{other:?}"),
                });
            }
            assert_eq!(seen, ["A", "A B", "<end>"], "flush first: {flush_first}");
        }
    }

    /// The trailing flush races the driver: the first answer delta forces
    /// out the thought, and the turn ends, right as an armed flush fires.
    /// A subscriber never sees a body shrink, nor text after its turn ended,
    /// and every turn's last words go out.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn bodies_never_go_backwards_while_the_flush_races_the_driver() {
        const TURNS: u64 = 48;
        let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
        let thread = ThreadId::new("t-race").unwrap();
        let mut events = bridge.subscribe();
        let driver = {
            let bridge = Arc::clone(&bridge);
            let thread = thread.clone();
            tokio::spawn(async move {
                for k in 0..TURNS {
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
        let mut ends = 0;
        let (driven, seen) = tokio::join!(
            driver,
            collect_until(&mut events, |e| {
                ends += usize::from(matches!(e, LiveEvent::Ended { .. }));
                ends == TURNS as usize
            })
        );
        driven.unwrap();
        // Nothing of any turn goes out after its end, the last one included.
        let late = tokio::time::timeout(TEXT_EMIT_EVERY * 4, events.recv()).await;
        assert!(late.is_err(), "an event after the last end: {late:?}");
        let mut thinking: HashMap<String, String> = HashMap::new();
        let mut text: HashMap<String, String> = HashMap::new();
        let mut ended: HashSet<String> = HashSet::new();
        for event in seen {
            let (run, body, last) = match event {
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
            let last = last.entry(run.clone()).or_default();
            assert!(body.len() >= last.len(), "{run}: {body:?} after {last:?}");
            *last = body;
        }
        for k in 0..TURNS {
            let run = format!("r{k}");
            assert!(ended.contains(&run), "{run} ended");
            assert_eq!(
                thinking.get(&run).map(String::as_str),
                Some("a b c"),
                "{run}"
            );
            assert_eq!(text.get(&run).map(String::as_str), Some("x y"), "{run}");
        }
    }
}
