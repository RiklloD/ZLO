//! Whether a turn still acts: live, and no Stop asked for.

use std::sync::Arc;

use ironclaw_host_api::ids::ThreadId;

use super::CliBridge;

impl CliBridge {
    /// Whether `run_id` is `thread`'s live turn and no Stop was asked for
    /// (a tool acting for a turn re-checks this after an approval, before
    /// its effect).
    pub fn is_live(&self, thread: &ThreadId, run_id: &str) -> bool {
        self.live.lock().ok().is_some_and(|live| {
            live.get(thread)
                .is_some_and(|t| t.run_id == run_id && !t.stopping)
        })
    }

    /// Stop was asked for `thread`: from now on its turn acts for nobody,
    /// though teardown (and its `Ended`) comes later.
    pub fn stop_requested(&self, thread: &ThreadId) {
        if let Ok(mut live) = self.live.lock()
            && let Some(turn) = live.get_mut(thread)
        {
            turn.stopping = true;
        }
    }
}

/// What every driver's `stop` does first, so a bridge tool's approved effect
/// never starts during teardown.
pub fn stop_requested(bridge: Option<&Arc<CliBridge>>, thread: &ThreadId) {
    if let Some(bridge) = bridge {
        bridge.stop_requested(thread);
    }
}
