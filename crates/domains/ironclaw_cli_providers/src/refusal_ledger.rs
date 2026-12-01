//! Refusals a driver accepted on the CLI's side, held until the call they
//! refused reaches the route.
//!
//! Codex's MCP tool-call elicitation reply has no message field: a decline
//! would reach the model as a bare "declined". So when the bridge refuses a
//! call at the ask ([`BridgeCallApproval::Refuse`]), Codex is answered
//! "accept" and the refusal is held here, keyed by the session grant (one
//! run of a thread) and the MCP tool name. The route's `tools/call` takes the
//! matching entry first and answers with it, never calling the provider:
//! what was refused at the ask stays refused even when the state behind it
//! (settings, read-only, a failed settings read) changed before the call
//! arrived. Nothing here ever lets a call run.
//!
//! Matching: Codex asks once per call, right before it makes that call with
//! the same tool name. Several calls of one tool can be in flight in one
//! turn (parallel tool calls), so each key holds a FIFO queue and each held
//! refusal refuses exactly one call. Calls of one tool in one run get the
//! same answer at the ask unless the state flips between their asks; only
//! then can an out-of-order pair swap entries, and the swap refuses the call
//! that was allowed (closed) while the other is checked by the provider at
//! call time as before.
//!
//! An entry refuses its call however late it arrives: it is dropped only
//! when its turn ends (the run's token is revoked first, so no call of that
//! run can follow), or, as a leak bound for runs that never report an end,
//! after [`REFUSAL_TTL`]. Age never lets a call through: an entry left
//! behind only ever refuses.
//!
//! [`BridgeCallApproval::Refuse`]: crate::bridge_tools::BridgeCallApproval::Refuse

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ironclaw_host_api::ids::ThreadId;

use crate::bridge::SessionGrant;

/// How long an entry is kept at most when its run never reports an end
/// (a leak bound, far beyond any turn; the turn's end drops it first).
pub(crate) const REFUSAL_TTL: Duration = Duration::from_secs(24 * 60 * 60);

type Key = (SessionGrant, String);

#[derive(Default)]
pub(crate) struct RefusalLedger {
    held: Mutex<HashMap<Key, VecDeque<(Instant, String)>>>,
}

impl RefusalLedger {
    fn held(&self) -> std::sync::MutexGuard<'_, HashMap<Key, VecDeque<(Instant, String)>>> {
        // A poisoned map only follows a panic elsewhere; its entries are intact.
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Hold `reason` for the next call of `name` from `grant`'s session.
    pub(crate) fn hold(&self, grant: &SessionGrant, name: &str, reason: String) {
        let now = Instant::now();
        let mut held = self.held();
        held.retain(|_, queue| {
            queue.retain(|(at, _)| now.duration_since(*at) < REFUSAL_TTL);
            !queue.is_empty()
        });
        held.entry((grant.clone(), name.to_string()))
            .or_default()
            .push_back((now, reason));
    }

    /// The oldest live refusal held for a call of `name` from `grant`'s
    /// session, taken (it refuses this one call).
    pub(crate) fn take(&self, grant: &SessionGrant, name: &str) -> Option<String> {
        let key = (grant.clone(), name.to_string());
        let mut held = self.held();
        let queue = held.get_mut(&key)?;
        // Never skipped for its age: a late call is refused as its ask was.
        let reason = queue.pop_front().map(|(_, reason)| reason);
        if queue.is_empty() {
            held.remove(&key);
        }
        reason
    }

    /// The run is over: its held refusals go with it.
    pub(crate) fn clear_run(&self, thread: &ThreadId, run_id: &str) {
        self.held()
            .retain(|(grant, _), _| !(grant.thread_id == *thread && grant.run_id == run_id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(run: &str) -> SessionGrant {
        SessionGrant {
            thread_id: ThreadId::new("t").unwrap(),
            run_id: run.into(),
        }
    }

    /// Each held refusal refuses exactly one call of its tool in its run,
    /// oldest first; another tool or run is untouched; a turn's end drops
    /// its run's entries.
    #[test]
    fn each_refusal_refuses_one_call_of_its_tool_and_run() {
        let ledger = RefusalLedger::default();
        ledger.hold(&grant("r1"), "computer_use_click", "first".into());
        ledger.hold(&grant("r1"), "computer_use_click", "second".into());
        ledger.hold(&grant("r2"), "computer_use_click", "other run".into());
        assert_eq!(ledger.take(&grant("r1"), "computer_use_type_text"), None);
        assert_eq!(
            ledger.take(&grant("r1"), "computer_use_click").as_deref(),
            Some("first")
        );
        assert_eq!(
            ledger.take(&grant("r1"), "computer_use_click").as_deref(),
            Some("second")
        );
        assert_eq!(ledger.take(&grant("r1"), "computer_use_click"), None);
        ledger.clear_run(&ThreadId::new("t").unwrap(), "r2");
        assert_eq!(ledger.take(&grant("r2"), "computer_use_click"), None);
    }

    /// A call that arrives long after its ask is still refused: age never
    /// hands it to the weaker call-time check (a late click whose setting
    /// changed meanwhile would otherwise run with nobody asked).
    #[test]
    fn a_late_call_is_still_refused() {
        let ledger = RefusalLedger::default();
        let long_ago = Instant::now()
            .checked_sub(Duration::from_secs(10 * 60))
            .unwrap();
        ledger
            .held()
            .entry((grant("r1"), "computer_use_click".to_string()))
            .or_default()
            .push_back((long_ago, "refused at the ask".into()));
        assert_eq!(
            ledger.take(&grant("r1"), "computer_use_click").as_deref(),
            Some("refused at the ask")
        );
    }
}
