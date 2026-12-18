//! The provider-facing stream sink: folds a provider's text and reasoning
//! deltas into bounded updates for the host's live stream.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use async_trait::async_trait;
// Tokio's clock, the one `drive` sleeps on: one clock for when text was
// sent and when it comes due (a paused test clock moves both).
use ironclaw_llm::{CompletionStreamSink, ToolCall};
use ironclaw_loop_contracts::{IncrementalModelTextSanitizer, sanitize_model_visible_text};
use tokio::time::Instant;

use super::streamed_tool_calls::StreamedToolCallBridge;
use crate::HostManagedModelStreamSink;

// Coalescing thresholds for `ProviderStreamSink::text_delta`. Text deltas are
// advisory UI progress only (ironclaw_llm::CONTRACT.md streaming section) — the
// returned provider response, not the delta stream, is authoritative for the
// final text. Sanitizing and forwarding the full accumulated text on every
// single raw provider chunk is O(N*k) bytes cloned/scanned for a response of
// N bytes arriving in k deltas; batching bounds that to O(N*k/coalesce).
//
// 64 raw deltas: caps CPU work per UI update to a small, constant multiple of
// one provider chunk even for very high-frequency providers.
const STREAM_COALESCE_MAX_DELTAS: u32 = 64;
// 2 KiB of new text: caps the amount of re-sanitized/re-sent text per UI
// update independent of chunk count (some providers send few, large chunks).
const STREAM_COALESCE_MAX_BYTES: usize = 2048;
// 33 ms (about two display frames): while deltas keep arriving, caps
// perceived staleness of streamed text in the UI even for many small chunks
// below the size/count thresholds, so a reply grows in frame-sized steps
// rather than tenth-of-a-second blocks. At a typical 50–100 tokens/s that is
// two or three tokens per update; the count/byte caps above still bound the
// work for providers that send faster. A delta checks the bound as it
// arrives; text held when the provider pauses goes out once its window ends
// through `ProviderStreamSink::drive`, which the streaming call runs under.
const STREAM_COALESCE_MAX_INTERVAL: std::time::Duration = std::time::Duration::from_millis(33);
// Reasoning goes out as appended fragments, each one a milestone (live
// progress only — reasoning deltas never become durable events). A line
// break, 256 bytes or 33 ms releases what is buffered, cut at the last
// whitespace so the per-token redactor never sees half a token; a thought
// streams in word-sized steps instead of quarter-second paragraphs.
const REASONING_COALESCE_MAX_BYTES: usize = 256;
const REASONING_COALESCE_MAX_INTERVAL: std::time::Duration = std::time::Duration::from_millis(33);

pub(super) struct ProviderStreamSinkState {
    pub(super) accumulated_text: IncrementalModelTextSanitizer,
    pub(super) pending_deltas: u32,
    pub(super) pending_bytes: usize,
    pub(super) last_emit: Instant,
    pub(super) pending_reasoning: String,
    pub(super) last_reasoning_emit: Instant,
}

impl ProviderStreamSinkState {
    /// The buffered reasoning ready to go out, or `None` while it should
    /// keep collecting. `force` releases everything (end of the call).
    fn take_reasoning(&mut self, force: bool) -> Option<String> {
        if self.pending_reasoning.is_empty() {
            return None;
        }
        let due = force
            || self.pending_reasoning.contains('\n')
            || self.pending_reasoning.len() >= REASONING_COALESCE_MAX_BYTES
            || self.last_reasoning_emit.elapsed() >= REASONING_COALESCE_MAX_INTERVAL;
        if !due {
            return None;
        }
        let cut = if force {
            self.pending_reasoning.len()
        } else {
            // Keep a trailing partial token for the next fragment.
            self.pending_reasoning
                .char_indices()
                .rev()
                .find(|(_, ch)| ch.is_whitespace())
                .map(|(index, ch)| index + ch.len_utf8())?
        };
        self.last_reasoning_emit = Instant::now();
        let rest = self.pending_reasoning.split_off(cut);
        Some(std::mem::replace(&mut self.pending_reasoning, rest))
    }
}

pub(super) struct ProviderStreamSink {
    pub(super) inner: Arc<dyn HostManagedModelStreamSink>,
    pub(super) state: Mutex<ProviderStreamSinkState>,
    pub(super) replace_on_next_delta: AtomicBool,
    pub(super) streamed_tool_calls: Option<StreamedToolCallBridge>,
    /// Woken when a delta is held back, so [`ProviderStreamSink::drive`]
    /// arms the trailing flush.
    held: tokio::sync::Notify,
}

impl ProviderStreamSink {
    pub(super) fn new(inner: Arc<dyn HostManagedModelStreamSink>) -> Self {
        Self {
            inner,
            state: Mutex::new(ProviderStreamSinkState {
                accumulated_text: IncrementalModelTextSanitizer::new(),
                pending_deltas: 0,
                pending_bytes: 0,
                last_emit: Instant::now(),
                pending_reasoning: String::new(),
                last_reasoning_emit: Instant::now(),
            }),
            replace_on_next_delta: AtomicBool::new(false),
            streamed_tool_calls: None,
            held: tokio::sync::Notify::new(),
        }
    }

    /// Run the provider's streaming call, sending held text and reasoning
    /// when their window ends even if no further delta comes to carry them
    /// (the coalescing bounds are otherwise checked only as deltas arrive,
    /// so a provider pause held the newest words for its whole length). The
    /// flush runs in this task, between polls of `call`, so it never races a
    /// delta: every update reaches the inner sink in order.
    pub(super) async fn drive<F: std::future::Future>(&self, call: F) -> F::Output {
        tokio::pin!(call);
        loop {
            let deadline = self.held_deadline();
            tokio::select! {
                biased;
                out = &mut call => return out,
                // Newly held text: its deadline may be sooner than the armed one.
                () = self.held.notified() => {}
                () = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)),
                    if deadline.is_some() => self.flush_due().await,
            }
        }
    }

    /// When the earliest held text or reasoning is due. Reasoning counts
    /// only with a whole word held: a partial token waits for the rest (the
    /// per-token redactor never sees half a token). Text held for a pending
    /// replacement does not count: the next delta replaces it.
    fn held_deadline(&self) -> Option<Instant> {
        if !self.inner.accepts_safe_text_updates() {
            return None;
        }
        let guard = match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let text = (guard.pending_deltas > 0 && !self.replace_on_next_delta.load(Ordering::SeqCst))
            .then(|| guard.last_emit + STREAM_COALESCE_MAX_INTERVAL);
        let reasoning = guard
            .pending_reasoning
            .contains(char::is_whitespace)
            .then(|| guard.last_reasoning_emit + REASONING_COALESCE_MAX_INTERVAL);
        match (text, reasoning) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Send what is held and due, reasoning first, as a delta would.
    async fn flush_due(&self) {
        let (reasoning, text) = {
            let mut guard = match self.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            // Up to the last whole word, once its window ended.
            let reasoning = guard.take_reasoning(false);
            let text = (guard.pending_deltas > 0
                && !self.replace_on_next_delta.load(Ordering::SeqCst)
                && guard.last_emit.elapsed() >= STREAM_COALESCE_MAX_INTERVAL)
                .then(|| {
                    guard.pending_deltas = 0;
                    guard.pending_bytes = 0;
                    guard.last_emit = Instant::now();
                    guard.accumulated_text.snapshot()
                });
            (reasoning, text)
        };
        if let Some(reasoning) = reasoning {
            self.emit_reasoning(reasoning).await;
        }
        if let Some(safe_text) = text {
            self.inner.safe_text_update(safe_text).await;
        }
    }

    pub(super) fn with_streamed_tool_calls(
        mut self,
        bridge: Option<StreamedToolCallBridge>,
    ) -> Self {
        self.streamed_tool_calls = bridge;
        self
    }

    /// Force-emit whatever text is buffered past the last coalesced update,
    /// regardless of the size/count/time thresholds. Callers must invoke this
    /// once after the provider's streaming call returns (success or error) so
    /// the sink's final state always matches the full accumulated, sanitized
    /// text — exactly what every delta used to send immediately before
    /// coalescing. A no-op when nothing is pending (the last threshold-driven
    /// emit already covered it).
    pub(super) async fn flush(&self) {
        if !self.inner.accepts_safe_text_updates() {
            return;
        }
        let (reasoning, accumulated_text) = {
            let mut guard = match self.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            let reasoning = guard.take_reasoning(true);
            let text = (guard.pending_deltas > 0).then(|| {
                guard.pending_deltas = 0;
                guard.pending_bytes = 0;
                guard.last_emit = Instant::now();
                guard.accumulated_text.snapshot()
            });
            (reasoning, text)
        };
        if let Some(reasoning) = reasoning {
            self.emit_reasoning(reasoning).await;
        }
        if let Some(safe_text) = accumulated_text {
            self.inner.safe_text_update(safe_text).await;
        }
    }

    async fn emit_reasoning(&self, reasoning: String) {
        let safe_delta = sanitize_model_visible_text(reasoning);
        if !safe_delta.is_empty() {
            self.inner.safe_reasoning_delta(safe_delta).await;
        }
    }
}

#[async_trait]
impl CompletionStreamSink for ProviderStreamSink {
    async fn tool_call_ready(&self, call: ToolCall) {
        if let Some(bridge) = self.streamed_tool_calls.as_ref() {
            bridge.tool_call_ready(call).await;
        }
    }

    async fn reasoning_delta(&self, delta: String) {
        if delta.is_empty() || !self.inner.accepts_safe_text_updates() {
            return;
        }
        let ready = {
            let mut guard = match self.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.pending_reasoning.push_str(&delta);
            guard.take_reasoning(false)
        };
        if let Some(reasoning) = ready {
            self.emit_reasoning(reasoning).await;
        } else {
            // Held: the driver arms the trailing flush.
            self.held.notify_one();
        }
    }

    async fn text_delta(&self, delta: String) {
        if delta.is_empty() || !self.inner.accepts_safe_text_updates() {
            return;
        }
        // One critical section: drain buffered reasoning and fold the delta
        // into the accumulated text, then emit outside the lock.
        let (pending_reasoning, pending_text) = {
            let mut guard = match self.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            // The answer started: whatever thinking is still buffered goes first.
            let pending_reasoning = guard.take_reasoning(true);
            let is_first_delta_after_replacement =
                self.replace_on_next_delta.swap(false, Ordering::SeqCst);
            if is_first_delta_after_replacement {
                guard.accumulated_text.clear();
                guard.pending_deltas = 0;
                guard.pending_bytes = 0;
            }
            guard.accumulated_text.push_delta(&delta);
            guard.pending_deltas = guard.pending_deltas.saturating_add(1);
            guard.pending_bytes = guard.pending_bytes.saturating_add(delta.len());
            // The first delta of a retry/failover replacement must emit
            // immediately, bypassing the coalescing window: the UI is still
            // showing the previous (failed) attempt's stale text, and
            // buffering the swap for up to 64 deltas / 2 KiB / 33 ms would
            // leave that stale text visible for the whole window.
            let should_emit = is_first_delta_after_replacement
                || guard.pending_deltas >= STREAM_COALESCE_MAX_DELTAS
                || guard.pending_bytes >= STREAM_COALESCE_MAX_BYTES
                || guard.last_emit.elapsed() >= STREAM_COALESCE_MAX_INTERVAL;
            let pending_text = if should_emit {
                guard.pending_deltas = 0;
                guard.pending_bytes = 0;
                guard.last_emit = Instant::now();
                Some(guard.accumulated_text.snapshot())
            } else {
                // Held: the driver arms the trailing flush.
                self.held.notify_one();
                None
            };
            (pending_reasoning, pending_text)
        };
        if let Some(reasoning) = pending_reasoning {
            self.emit_reasoning(reasoning).await;
        }
        if let Some(safe_text) = pending_text {
            self.inner.safe_text_update(safe_text).await;
        }
    }

    /// Forwarded even to a sink that declines text: it carries none.
    async fn progress(&self) {
        self.inner.progress().await;
    }

    fn text_is_visible(&self) -> bool {
        self.inner.accepts_safe_text_updates()
    }

    fn supports_text_replacement(&self) -> bool {
        true
    }

    async fn replace_on_next_text_delta(&self) {
        if self.inner.accepts_safe_text_updates() {
            self.replace_on_next_delta.store(true, Ordering::SeqCst);
        }
    }

    async fn finish_text_replacement(&self) {
        if !self.inner.accepts_safe_text_updates() {
            return;
        }
        if !self.replace_on_next_delta.swap(false, Ordering::SeqCst) {
            return;
        }
        {
            let mut guard = match self.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.accumulated_text.clear();
            guard.pending_deltas = 0;
            guard.pending_bytes = 0;
            guard.last_emit = Instant::now();
        }
        self.inner.safe_text_update(String::new()).await;
    }
}
