//! Per-thread back-off for automatic wakes (queue drains, delegated results,
//! context handoffs), after t3code's `_idle_session`: a thread whose wake
//! fails is left alone for a while (15 s doubling up to 10 min) and the tick
//! moves on to the next thread. One thread the runtime cannot start a turn on
//! must never hold back every other thread's wake, nor flood the log.

use std::collections::HashMap;
use std::sync::Mutex;

use ironclaw_host_api::ids::ThreadId;

use crate::error::OrchestratorError;
use crate::model::{Millis, now_ms};

const BASE_MS: Millis = 15_000;
const MAX_MS: Millis = 600_000;

#[derive(Default)]
pub(crate) struct WakeBackoff {
    /// Failures in a row and the time before which the thread is skipped.
    failing: Mutex<HashMap<ThreadId, (u32, Millis)>>,
}

impl WakeBackoff {
    /// Whether `thread` may be woken now.
    pub(crate) fn ready(&self, thread: &ThreadId) -> bool {
        self.failing
            .lock()
            .map(|map| map.get(thread).is_none_or(|(_, until)| *until <= now_ms()))
            .unwrap_or(true) // silent-ok: a poisoned map only drops the back-off
    }

    /// Record the outcome of one wake of `thread`.
    pub(crate) fn settle(
        &self,
        thread: &ThreadId,
        step: &str,
        outcome: Result<(), OrchestratorError>,
    ) {
        let Ok(mut map) = self.failing.lock() else {
            return; // silent-ok: a poisoned map only drops the back-off
        };
        match outcome {
            Ok(()) => {
                map.remove(thread);
            }
            Err(error) => {
                let fails = map.get(thread).map_or(0, |(n, _)| *n) + 1;
                let wait = (BASE_MS << fails.min(6)).min(MAX_MS);
                map.insert(thread.clone(), (fails, now_ms() + wait));
                tracing::warn!(
                    step, thread = %thread, fails, retry_in_s = wait / 1000, %error,
                    "orchestrator wake failed; other threads go on"
                );
            }
        }
    }
}
