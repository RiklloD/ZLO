//! Which park a gate card belongs to.
//!
//! The gateway reuses a gate ref for the same capability and credential,
//! even when the same run resumes and parks again, and in later runs. So a
//! card cannot be closed "by ref": it is closed by park.
//!
//! What the wire gives per park (native runs): one projection frame with the
//! run's `blocked_*` status and then its gate item. So:
//! - a run going from a blocked status to any other one (a resume) closes the
//!   gates it had: they are recorded closed for that run;
//! - a run going into a blocked status starts a new park; the first gate
//!   delivered for that run while it stays blocked is the park's gate, and if
//!   that gate was closed before (same ref) it opens fresh, its old answer
//!   forgotten;
//! - any other copy of a closed gate (a replayed frame, or a second gate
//!   item in the same park) keeps it closed.
//!
//! A coding-agent CLI run never reports a blocked status. Its snapshots
//! (sent on subscribe and after a lag) are one frame: `running`, then the
//! run's work and the gates still open; answering one gate sends a lone
//! run-wide `running`. So a CLI gate closes when a snapshot leaves it out
//! ([`Transcript::close_unlisted_cli_gates`]), when it was answered here and
//! a status followed, or when the run ends; never on a status alone, which
//! would close every other approval still waiting.
//!
//! A later run's gate with an earlier run's ref gets a live key of its own
//! ([`Transcript::gate_key`]), so the earlier card keeps its place and state.

use std::collections::HashSet;

use ironclaw_product_contracts::outbound::ProductProjectionItem;

use super::{Live, Transcript};

/// The runs a frame is a CLI snapshot of, each with the gates it lists: a
/// frame with a run's `running` status and more besides (a lone status is
/// the answer to one gate, or a start, and lists nothing).
pub(super) fn cli_snapshot(items: &[ProductProjectionItem]) -> Vec<(String, HashSet<String>)> {
    if items.len() < 2 {
        return Vec::new();
    }
    items
        .iter()
        .filter_map(|item| match item {
            ProductProjectionItem::RunStatus { run_id, status, .. } if status == "running" => {
                let run = run_id.to_string();
                let listed = items
                    .iter()
                    .filter_map(|i| match i {
                        ProductProjectionItem::Gate {
                            run_id, gate_ref, ..
                        } if run_id.to_string() == run => Some(gate_ref.clone()),
                        _ => None,
                    })
                    .collect();
                Some((run, listed))
            }
            _ => None,
        })
        .collect()
}

/// A run's park bookkeeping, beside its latest status.
#[derive(Debug, Clone, Default)]
pub(super) struct Park {
    /// The run's latest status is a blocked one.
    pub(super) blocked: bool,
    /// Tick of the run's latest resume (a non-blocked status).
    pub(super) resumed_at: u64,
    /// The gate this park is on, once one was delivered.
    pub(super) gate: Option<String>,
    /// The run reported a blocked status at least once: a native run.
    pub(super) parked_before: bool,
}

impl Transcript {
    /// The live key of `run`'s gate `gate_ref` (see the module doc).
    pub(super) fn gate_key(&self, run: &str, gate_ref: &str) -> String {
        let first = format!("gate:{gate_ref}");
        match self.live.get(&first) {
            Some(entry) if entry.run.as_deref().is_some_and(|r| r != run) => {
                format!("gate:{run}:{gate_ref}")
            }
            _ => first,
        }
    }

    /// A status for `run` arrived (its tick is `self.tick`).
    pub(super) fn park_status(&mut self, run: &str, status: &str) {
        let blocked = status.starts_with("blocked");
        let was = self.parks.get(run).cloned().unwrap_or_default();
        if was.blocked && !blocked {
            // Resumed: every gate the run had so far is answered.
            for entry in self.live.values() {
                if let Live::Gate { gate_ref, .. } = &entry.item
                    && entry.run.as_deref() == Some(run)
                {
                    self.closed_gates
                        .insert((run.to_string(), gate_ref.clone()));
                }
            }
        }
        let park = Park {
            parked_before: was.parked_before || blocked,
            blocked,
            resumed_at: if blocked { was.resumed_at } else { self.tick },
            gate: if blocked && was.blocked {
                was.gate
            } else {
                None
            },
        };
        let starts = blocked && !was.blocked;
        let resumed_at = park.resumed_at;
        self.parks.insert(run.to_string(), park);
        if starts {
            // A frame may carry the gate before the status: the newest gate
            // delivered since the last resume is this park's.
            let newest = self
                .live
                .values()
                .filter(|e| e.run.as_deref() == Some(run) && e.tick > resumed_at)
                .filter_map(|e| match &e.item {
                    Live::Gate { gate_ref, .. } => Some((e.tick, gate_ref.clone())),
                    _ => None,
                })
                .max();
            if let Some((_, gate_ref)) = newest {
                self.claim_park(run, &gate_ref);
            }
        }
    }

    /// A gate item for `run` was delivered (after its upsert).
    pub(super) fn park_gate(&mut self, run: &str, gate_ref: &str) {
        if self
            .parks
            .get(run)
            .is_some_and(|p| p.blocked && p.gate.is_none())
        {
            self.claim_park(run, gate_ref);
        }
    }

    /// `gate_ref` is `run`'s current park: a fresh card, with an identity
    /// of its own.
    fn claim_park(&mut self, run: &str, gate_ref: &str) {
        if let Some(park) = self.parks.get_mut(run) {
            park.gate = Some(gate_ref.to_string());
        }
        self.park_seq += 1;
        self.park_ids
            .insert((run.to_string(), gate_ref.to_string()), self.park_seq);
        self.closed_gates
            .remove(&(run.to_string(), gate_ref.to_string()));
        // A park is claimed before its card can be answered, so an answer
        // on record for this ref belongs to an earlier park or run.
        self.decisions.remove(gate_ref);
        self.decided_at.remove(gate_ref);
    }

    /// The identity of the park `run`'s gate `gate_ref` shows, while the
    /// card is open. What a paste field is tied to: a new park of the same
    /// ref (the gateway reuses refs) is a new identity, even when the resume
    /// and the new park land in one batch. `None` for a closed card; a gate
    /// whose run never parked (a CLI approval) is open with identity `0`.
    pub fn gate_park(&self, run: &str, gate_ref: &str) -> Option<u64> {
        self.gate_open(run, gate_ref).then(|| {
            self.park_ids
                .get(&(run.to_string(), gate_ref.to_string()))
                .copied()
                .unwrap_or(0)
        })
    }

    /// Whether `run` ever parked (a native run; a CLI run never does).
    pub(super) fn ever_parked(&self, run: &str) -> bool {
        self.parks.get(run).is_some_and(|p| p.parked_before)
    }

    /// After a frame: each CLI run it was a snapshot of keeps open exactly
    /// the gates it listed (see [`cli_snapshot`]).
    pub(super) fn close_unlisted_cli_gates(&mut self, snapshots: Vec<(String, HashSet<String>)>) {
        for (run, listed) in snapshots {
            if self.ever_parked(&run) {
                continue;
            }
            let gates: Vec<String> = self
                .live
                .values()
                .filter(|e| e.run.as_deref() == Some(run.as_str()))
                .filter_map(|e| match &e.item {
                    Live::Gate { gate_ref, .. } => Some(gate_ref.clone()),
                    _ => None,
                })
                .collect();
            for gate_ref in gates {
                let key = (run.clone(), gate_ref);
                if listed.contains(&key.1) {
                    self.closed_gates.remove(&key);
                } else {
                    self.closed_gates.insert(key);
                }
            }
        }
    }

    /// Whether `run`'s gate `gate_ref` was closed by a resume and not
    /// parked on again since.
    pub(super) fn closed_by_park(&self, run: Option<&str>, gate_ref: &str) -> bool {
        run.is_some_and(|run| {
            self.closed_gates
                .contains(&(run.to_string(), gate_ref.to_string()))
        })
    }
}
