//! Turn-run lifecycle folding: remembers when each run was first seen so a
//! terminal transition can be recorded with its duration.
//!
//! Speaks only neutral `ironclaw_host_api` vocabulary (this crate may not name
//! `ironclaw_turns`); the composition-side `TurnEventSink` adapter maps each
//! committed lifecycle event onto [`TurnRunMetrics::run_observed`] or
//! [`TurnRunMetrics::run_ended`].

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use ironclaw_host_api::Timestamp;
use ironclaw_host_api::turn::TurnRunId;

use super::{OperatorMetrics, TurnRunOutcome};

/// Runs whose start is remembered for the duration histogram. Past it the
/// oldest remembered start is evicted (its run, if it ever ends here, still
/// counts — just without a duration sample), so starts whose terminal event
/// this process never sees cannot wedge the map shut.
const MAX_TRACKED_RUN_STARTS: usize = 10_000;

#[derive(Default)]
struct RunStarts {
    by_run: HashMap<TurnRunId, (Timestamp, u64)>,
    /// Insertion order: sequence number → run, oldest first.
    order: BTreeMap<u64, TurnRunId>,
    next_seq: u64,
    capacity: usize,
}

impl RunStarts {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            ..Self::default()
        }
    }

    fn remember(&mut self, run_id: TurnRunId, started_at: Timestamp) {
        if self.by_run.contains_key(&run_id) {
            return;
        }
        while self.by_run.len() >= self.capacity {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            self.by_run.remove(&oldest);
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.order.insert(seq, run_id);
        self.by_run.insert(run_id, (started_at, seq));
    }

    fn take(&mut self, run_id: &TurnRunId) -> Option<Timestamp> {
        let (started_at, seq) = self.by_run.remove(run_id)?;
        self.order.remove(&seq);
        Some(started_at)
    }
}

/// Folds committed turn lifecycle transitions into the registry's run count,
/// run-duration histogram, and approval-gates-opened counter.
pub struct TurnRunMetrics {
    metrics: Arc<OperatorMetrics>,
    started_at: Mutex<RunStarts>,
}

impl TurnRunMetrics {
    pub fn new(metrics: Arc<OperatorMetrics>) -> Self {
        Self {
            metrics,
            started_at: Mutex::new(RunStarts::with_capacity(MAX_TRACKED_RUN_STARTS)),
        }
    }

    fn started(&self) -> MutexGuard<'_, RunStarts> {
        match self.started_at.lock() {
            Ok(started) => started,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// A non-terminal transition: remembers the run's first observed time and
    /// counts an approval gate when the run blocked on one.
    pub fn run_observed(
        &self,
        run_id: TurnRunId,
        occurred_at: Option<Timestamp>,
        approval_gate_opened: bool,
    ) {
        if let Some(occurred_at) = occurred_at {
            self.started().remember(run_id, occurred_at);
        }
        if approval_gate_opened {
            self.metrics.record_approval_gate_opened();
        }
    }

    /// A terminal transition: records the run with its duration when its
    /// start was observed by this process.
    pub fn run_ended(
        &self,
        run_id: &TurnRunId,
        outcome: TurnRunOutcome,
        occurred_at: Option<Timestamp>,
    ) {
        let started = self.started().take(run_id);
        let duration = match (started, occurred_at) {
            (Some(started), Some(ended)) => (ended - started).to_std().ok(),
            _ => None,
        };
        self.metrics.record_turn_run(outcome, duration);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_run_start_map_evicts_the_oldest_instead_of_refusing_new_runs() {
        let mut starts = RunStarts::with_capacity(2);
        let now = chrono::Utc::now();
        let (leaked, kept, newest) = (TurnRunId::new(), TurnRunId::new(), TurnRunId::new());
        starts.remember(leaked, now);
        starts.remember(kept, now);
        // Re-remembering a tracked run keeps its first start and order.
        starts.remember(kept, now + chrono::Duration::seconds(5));
        starts.remember(newest, now);

        assert_eq!(starts.take(&leaked), None, "the oldest start was evicted");
        assert_eq!(starts.take(&kept), Some(now));
        assert_eq!(
            starts.take(&newest),
            Some(now),
            "a new run is still tracked"
        );
        assert!(starts.by_run.is_empty() && starts.order.is_empty());
    }
}
