//! Per-thread back-off for automatic wakes (queue drains, delegated results,
//! context handoffs, restart and usage-limit continuations), after t3code's
//! `_idle_session`: a wake that fails is left alone for a while (15 s
//! doubling up to 10 min) and the tick moves on to the next thread. One
//! thread the runtime cannot start a turn on must never hold back every
//! other thread's wake, nor flood the log.
//!
//! Each wake path backs off on its own, so a failing handoff never delays a
//! queued message. A wake that is only deferred (the thread is busy or held)
//! changes nothing; a delivered wake, or any turn starting on the thread,
//! proves it live and clears every path.

use std::collections::HashMap;
use std::sync::Mutex;

use ironclaw_host_api::ids::ThreadId;

use crate::error::OrchestratorError;
use crate::model::{Millis, now_ms};

const BASE_MS: Millis = 15_000;
const MAX_MS: Millis = 600_000;

/// Which automatic wake failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum WakePath {
    Queue,
    Results,
    Transfers,
    Restart,
    UsageLimit,
    Cancel,
    SteerRecovery,
    DeferredSteers,
    GoalCheck,
    ChildSettle,
    RoomReplies,
}

impl WakePath {
    fn as_str(self) -> &'static str {
        match self {
            Self::Queue => "queues",
            Self::Results => "results",
            Self::Transfers => "transfers",
            Self::Restart => "restarts",
            Self::UsageLimit => "usage limits",
            Self::Cancel => "cancels",
            Self::SteerRecovery => "steer recovery",
            Self::DeferredSteers => "deferred steers",
            Self::GoalCheck => "goal checks",
            Self::ChildSettle => "child settles",
            Self::RoomReplies => "room replies",
        }
    }
}

#[derive(Default)]
pub(crate) struct WakeBackoff {
    /// Failures in a row and the time before which the wake is skipped.
    failing: Mutex<HashMap<(ThreadId, WakePath), (u32, Millis)>>,
}

impl WakeBackoff {
    /// Whether `thread` may be woken on `path` now.
    pub(crate) fn ready(&self, thread: &ThreadId, path: WakePath) -> bool {
        self.failing
            .lock()
            .map(|map| {
                map.get(&(thread.clone(), path))
                    .is_none_or(|(_, until)| *until <= now_ms())
            })
            .unwrap_or(true) // silent-ok: a poisoned map only drops the back-off
    }

    /// The earliest time a backed-off wake may run again, if any.
    pub(crate) fn next_ready(&self) -> Option<Millis> {
        self.failing
            .lock()
            .ok()? // silent-ok: a poisoned map only drops the back-off
            .values()
            .map(|(_, until)| *until)
            .min()
    }

    /// Record one wake attempt: `Ok(true)` delivered, `Ok(false)` deferred.
    pub(crate) fn settle(
        &self,
        thread: &ThreadId,
        path: WakePath,
        outcome: Result<bool, OrchestratorError>,
    ) {
        match outcome {
            Ok(true) => self.clear(thread),
            Ok(false) => {}
            Err(error) => {
                let Ok(mut map) = self.failing.lock() else {
                    return; // silent-ok: a poisoned map only drops the back-off
                };
                let key = (thread.clone(), path);
                let fails = map.get(&key).map_or(0, |(n, _)| *n) + 1;
                let wait = (BASE_MS << (fails - 1).min(6)).min(MAX_MS);
                map.insert(key, (fails, now_ms() + wait));
                tracing::warn!(
                    step = path.as_str(), thread = %thread, fails, retry_in_s = wait / 1000,
                    %error, "orchestrator wake failed; other threads go on"
                );
            }
        }
    }

    /// A turn started on `thread`: it is live, every path may wake it again.
    pub(crate) fn clear(&self, thread: &ThreadId) {
        if let Ok(mut map) = self.failing.lock() {
            map.retain(|(t, _), _| t != thread);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err() -> Result<bool, OrchestratorError> {
        Err(OrchestratorError::invalid("down"))
    }

    #[test]
    fn paths_back_off_apart_and_only_delivery_or_a_turn_clears_them() {
        let b = WakeBackoff::default();
        let t = ThreadId::new("t").unwrap();
        b.settle(&t, WakePath::Transfers, err());
        assert!(!b.ready(&t, WakePath::Transfers));
        assert!(
            b.ready(&t, WakePath::Queue),
            "a handoff never delays the queue"
        );
        let until = b.failing.lock().unwrap()[&(t.clone(), WakePath::Transfers)].1;
        assert!(
            until - now_ms() <= BASE_MS,
            "the first wait is the base wait"
        );
        b.settle(&t, WakePath::Transfers, Ok(false));
        assert!(
            !b.ready(&t, WakePath::Transfers),
            "a deferral clears nothing"
        );
        b.clear(&t);
        assert!(b.ready(&t, WakePath::Transfers));
    }
}
