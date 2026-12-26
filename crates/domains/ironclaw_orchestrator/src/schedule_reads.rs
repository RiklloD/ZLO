//! What a schedule may read of the screen when it runs with nobody present.
//!
//! A schedule's run is unattended (`crate::unattended`): hosts offer it no
//! computer use, unless the schedule declared reading tools by capability id
//! (`computer_use.<engine>.<tool>`). Acting tools are never admitted, declared
//! or not. The declaration is checked against the engine attached now when the
//! schedule is created or updated, and again when it fires: a fire whose
//! declaration no longer holds (the engine was switched or removed, a tool
//! went away or now acts) is not posted, and the schedule records why
//! (`last_error`). Ids are never carried over to another engine: approvals,
//! per-tool settings and the read/act classification all belong to one
//! engine, and a tool of the same name elsewhere may do something else.
//!
//! The fire's queue item carries the declaration (`orch_queue.declared_reads`)
//! to the run's unattended mark ([`crate::unattended::UnattendedRuns::declared_reads`]),
//! which the in-app capability surface and the CLI bridge read. Only the
//! schedule's own turn gets it: a subagent it delegates, a message it sends
//! or queues, and the engine's own follow-ups run with no reads.

use std::sync::Arc;

use ironclaw_host_api::ids::ThreadId;

use crate::engine::{Engine, Result};
use crate::error::OrchestratorError;
use crate::model::{Author, QueueItemId, now_ms};
use crate::store::{Store, s};

/// Why the model's `t3_schedule` cannot declare reads.
pub(crate) const OWNER_ONLY: &str = "Only the person can let an automation read the screen. \
     Leave computer_use_reads out and ask them to turn on \"Allow reading the screen\" for \
     this automation on the Automations page.";

/// Why a run nobody started cannot edit or run a schedule that reads.
pub(crate) const UNATTENDED_REFUSED: &str = "This automation may read the screen, so a \
     scheduled or automated run cannot change or run it. Ask the person to do it on the \
     Automations page.";

/// What the model is told after its edit turned screen reading off.
pub(crate) const CLEARED_NOTE: &str = "Screen reading was turned off because the automation \
     changed. Ask the person to turn \"Allow reading the screen\" on again on the Automations \
     page if it should still read the screen.";

/// A webhook schedule's prompt carries outside text (`{{body}}`): a run
/// that can read the screen never takes it.
pub(crate) fn refuse_on_webhook(spec: &serde_json::Value, reads: &[String]) -> Result<()> {
    if reads.is_empty() || !crate::schedule_kinds::is_webhook(spec) {
        return Ok(());
    }
    Err(OrchestratorError::request(
        "computer_use_reads_webhook",
        "A webhook automation cannot read the screen: its prompt carries text from outside \
         (the request that triggers it). Turn off \"Allow reading the screen\" first, or use a \
         timed schedule.",
    ))
}

/// Ids one schedule may declare.
pub const MAX_DECLARED_READS: usize = 32;
const MAX_ID_BYTES: usize = 200;

/// The engine attached now and its reading tools' capability ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadOffer {
    pub engine: String,
    pub reads: Vec<String>,
}

/// The host's computer-use catalog, as a schedule's declaration sees it.
/// Implemented over the attached engine by the product tier.
pub trait DeclaredReadCheck: Send + Sync {
    /// The attached engine and its reading tools; `None` while none is.
    fn offer(&self) -> Option<ReadOffer>;
    /// `Ok` when every id is a reading tool of the engine attached now;
    /// otherwise a sentence saying which id fails and what to declare.
    fn check(&self, ids: &[String]) -> std::result::Result<(), String>;
}

/// A declaration as written: trimmed, without repeats, bounded.
pub(crate) fn normalize(raw: &[String]) -> Result<Vec<String>> {
    let mut ids: Vec<String> = Vec::new();
    for id in raw.iter().map(|id| id.trim()).filter(|id| !id.is_empty()) {
        if id.len() > MAX_ID_BYTES {
            return Err(OrchestratorError::invalid(
                "computer_use_reads ids are at most 200 bytes",
            ));
        }
        if !ids.iter().any(|known| known == id) {
            ids.push(id.to_string());
        }
    }
    if ids.len() > MAX_DECLARED_READS {
        return Err(OrchestratorError::invalid(format!(
            "computer_use_reads takes at most {MAX_DECLARED_READS} ids"
        )));
    }
    Ok(ids)
}

/// Stored as a JSON list; an absent or empty column declares nothing.
pub(crate) fn decode(raw: Option<String>) -> Result<Vec<String>> {
    match raw {
        None => Ok(Vec::new()),
        Some(raw) if raw.is_empty() => Ok(Vec::new()),
        Some(raw) => Ok(serde_json::from_str(&raw)?),
    }
}

pub(crate) fn encode(ids: &[String]) -> Result<libsql::Value> {
    Ok(if ids.is_empty() {
        libsql::Value::Null
    } else {
        s(serde_json::to_string(ids)?)
    })
}

/// Whether two declarations name the same reads (order and repeats aside):
/// a fire joins a running turn only when this holds
/// (`Engine::keeps_out_of_turn`).
pub(crate) fn same_reads(a: &[String], b: &[String]) -> bool {
    use std::collections::BTreeSet;
    a.iter().collect::<BTreeSet<_>>() == b.iter().collect::<BTreeSet<_>>()
}

impl Engine {
    /// Plug in the host's computer-use catalog. Once; later calls are
    /// ignored. Without one, a schedule can declare no reads.
    pub fn set_declared_read_check(&self, check: Arc<dyn DeclaredReadCheck>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "first call wins by contract; a later wiring is ignored"
        )]
        let _ = self.declared_read_check.set(check);
    }

    /// The reads a schedule may declare now (for the desktop's editor).
    pub fn read_offer(&self) -> Option<ReadOffer> {
        self.declared_read_check.get()?.offer()
    }

    /// Refuse a declaration the engine attached now does not support.
    pub(crate) fn check_declared_reads(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let check = self.declared_read_check.get().ok_or_else(|| {
            OrchestratorError::request(
                "computer_use_unavailable",
                "Computer use is not available in this backend, so a schedule cannot read the screen.",
            )
        })?;
        check
            .check(ids)
            .map_err(|reason| OrchestratorError::request("computer_use_reads", reason))
    }
}

impl Store {
    /// A schedule's fire, carrying its declared reads to the turn it becomes.
    pub async fn queue_add_scheduled(
        &self,
        thread: &ThreadId,
        text: &str,
        declared_reads: &[String],
    ) -> Result<QueueItemId> {
        let id = QueueItemId::generate();
        self.exec(
            "INSERT INTO orch_queue (id, thread_id, position, text, status, created_by, created_at, updated_at, seq, declared_reads) \
             VALUES (?1, ?2, (SELECT COALESCE(MAX(position), 0) + 1 FROM orch_queue WHERE thread_id = ?2), \
             ?3, 'pending', ?4, ?5, ?5, (SELECT COALESCE(MAX(seq), 0) + 1 FROM orch_queue), ?6)",
            vec![
                s(id.as_str()),
                s(thread.as_str()),
                s(text),
                s(Author::Schedule.as_str()),
                now_ms().into(),
                encode(declared_reads)?,
            ],
        )
        .await?;
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarations_are_trimmed_deduplicated_and_bounded() {
        let ids = normalize(&[
            " computer_use.cua.get_window_state ".into(),
            "computer_use.cua.get_window_state".into(),
            String::new(),
        ])
        .unwrap();
        assert_eq!(ids, vec!["computer_use.cua.get_window_state".to_string()]);
        let many: Vec<String> = (0..=MAX_DECLARED_READS)
            .map(|i| format!("computer_use.cua.t{i}"))
            .collect();
        assert!(normalize(&many).is_err());
        assert!(normalize(&["x".repeat(MAX_ID_BYTES + 1)]).is_err());
        assert_eq!(decode(None).unwrap(), Vec::<String>::new());
        assert_eq!(
            decode(Some(r#"["a"]"#.into())).unwrap(),
            vec!["a".to_string()]
        );
    }
}
