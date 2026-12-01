//! Screen reads the person allowed a trigger's runs: computer-use reading
//! tools (`computer_use.<engine>.<tool>`) a run nobody started by hand may
//! use. Only the person sets them (the product surface's automation route,
//! after checking them against the attached engine); the model's tools never
//! write them.
//!
//! They live on the record (`TriggerRecord::computer_use_reads`) and in their
//! own column (`computer_use_reads_json`), not inside the execution spec's
//! `deny_unknown_fields` policy, so a binary that predates them still loads
//! the trigger (and fires it without reads, fail closed). At fire time they
//! are merged into the run's `TurnExecutionPolicy::computer_use_reads`
//! ([`TriggerRecord::fire_execution_policy`]).
//!
//! A write that changes the prompt or the schedule clears them (the person
//! allowed reads for what the trigger did then, not for what it does now):
//! every backend's upsert over an existing row writes the incoming reads only
//! when both are unchanged ([`reads_survive_rewrite`]) and clears them
//! otherwise, and the legacy delivery-target migration (which rewrites the
//! prompt) clears them.

use std::collections::HashSet;

use ironclaw_host_api::{
    execution_policy::TurnExecutionPolicy,
    ids::{AgentId, CapabilityId, ProjectId, TenantId, UserId},
};

use crate::{TriggerError, TriggerRecord, TriggerRecordValidationKind};

/// At most this many reads per trigger (the execution spec's own bound).
pub const MAX_TRIGGER_COMPUTER_USE_READS: usize = 64;

/// The full caller scope a user-facing trigger mutation must match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerOwnerScope {
    pub tenant_id: TenantId,
    pub creator_user_id: UserId,
    pub agent_id: Option<AgentId>,
    pub project_id: Option<ProjectId>,
}

impl TriggerOwnerScope {
    pub(crate) fn owns(&self, record: &TriggerRecord) -> bool {
        record.tenant_id == self.tenant_id
            && record.creator_user_id == self.creator_user_id
            && record.agent_id == self.agent_id
            && record.project_id == self.project_id
    }
}

impl TriggerRecord {
    /// The policy a fire of this trigger runs under: the execution spec's,
    /// plus the screen reads the person allowed. A trigger without a spec
    /// gets a policy only when it has reads (it narrows nothing else).
    pub fn fire_execution_policy(&self) -> Option<TurnExecutionPolicy> {
        let mut policy = self.execution_spec.as_ref().map(|spec| spec.policy.clone());
        if self.computer_use_reads.is_empty() {
            return policy;
        }
        let policy_ref = policy.get_or_insert_with(TurnExecutionPolicy::default);
        for id in &self.computer_use_reads {
            if !policy_ref.computer_use_reads.contains(id) {
                policy_ref.computer_use_reads.push(id.clone());
            }
        }
        policy
    }
}

/// Whether reads stored on `stored` survive an upsert of `incoming`: only when
/// the prompt, the schedule, the delivery target and the execution spec (its
/// allowed capabilities) are unchanged. A save never brings its own reads.
pub(crate) fn reads_survive_rewrite(stored: &TriggerRecord, incoming: &TriggerRecord) -> bool {
    stored.prompt == incoming.prompt
        && stored.schedule == incoming.schedule
        && stored.delivery_target == incoming.delivery_target
        && stored.execution_spec == incoming.execution_spec
}

pub(crate) fn validate_reads(reads: &[CapabilityId]) -> Result<(), TriggerError> {
    if reads.len() > MAX_TRIGGER_COMPUTER_USE_READS {
        return Err(invalid(format!(
            "computer_use_reads must contain at most {MAX_TRIGGER_COMPUTER_USE_READS} items"
        )));
    }
    if reads.iter().collect::<HashSet<_>>().len() != reads.len() {
        return Err(invalid("computer_use_reads must not contain duplicates"));
    }
    Ok(())
}

/// The column value: `NULL` when there are no reads.
pub(crate) fn encode_reads_column(reads: &[CapabilityId]) -> Result<Option<String>, TriggerError> {
    if reads.is_empty() {
        return Ok(None);
    }
    serde_json::to_string(reads)
        .map(Some)
        .map_err(|error| invalid(format!("computer_use_reads_json: {error}")))
}

pub(crate) fn decode_reads_column(
    value: Option<String>,
) -> Result<Vec<CapabilityId>, TriggerError> {
    match value {
        None => Ok(Vec::new()),
        Some(text) => serde_json::from_str(&text)
            .map_err(|error| invalid(format!("computer_use_reads_json: {error}"))),
    }
}

fn invalid(reason: impl Into<String>) -> TriggerError {
    TriggerError::InvalidRecord {
        kind: TriggerRecordValidationKind::Other,
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use ironclaw_host_api::execution_policy::ResultDeliveryPolicy;

    use super::*;

    fn id(raw: &str) -> CapabilityId {
        CapabilityId::new(raw).unwrap()
    }

    #[test]
    fn column_round_trips_and_empty_is_null() {
        assert_eq!(encode_reads_column(&[]).unwrap(), None);
        assert_eq!(
            decode_reads_column(None).unwrap(),
            Vec::<CapabilityId>::new()
        );
        let reads = vec![id("computer_use.cua-driver.get_window_state")];
        let column = encode_reads_column(&reads).unwrap();
        assert_eq!(decode_reads_column(column).unwrap(), reads);
        assert!(decode_reads_column(Some("{".into())).is_err());
    }

    #[test]
    fn validation_bounds_and_dedups() {
        let read = id("computer_use.cua-driver.get_window_state");
        assert!(validate_reads(std::slice::from_ref(&read)).is_ok());
        assert!(validate_reads(&[read.clone(), read]).is_err());
        let many = (0..=MAX_TRIGGER_COMPUTER_USE_READS)
            .map(|n| id(&format!("computer_use.cua-driver.tool_{n}")))
            .collect::<Vec<_>>();
        assert!(validate_reads(&many).is_err());
    }

    #[test]
    fn fire_policy_merges_reads_into_the_spec_policy_or_makes_one() {
        let read = id("computer_use.cua-driver.get_window_state");
        let mut record = crate::tests::sample_record(
            crate::TriggerId::new(),
            crate::tests::tenant("tenant-a"),
            crate::tests::ts(1_704_070_800),
        );
        assert_eq!(record.fire_execution_policy(), None);

        record.computer_use_reads = vec![read.clone()];
        let policy = record.fire_execution_policy().unwrap();
        assert_eq!(policy.computer_use_reads, vec![read.clone()]);
        assert_eq!(policy.allowed_capability_ids, None);
        assert_eq!(policy.result_delivery, ResultDeliveryPolicy::Deliver);

        let mut spec = crate::TriggerExecutionSpec {
            version: 1,
            goal: "Read the dashboard.".to_string(),
            success_criteria: vec!["Report the number.".to_string()],
            output_instructions: "One line.".to_string(),
            no_result_text: "Nothing.".to_string(),
            policy: TurnExecutionPolicy::default(),
        };
        spec.policy.result_delivery = ResultDeliveryPolicy::SuppressWhenNothingToReport;
        spec.policy.computer_use_reads = vec![read.clone()];
        record.execution_spec = Some(spec);
        let policy = record.fire_execution_policy().unwrap();
        assert_eq!(policy.computer_use_reads, vec![read], "no duplicate");
        assert_eq!(
            policy.result_delivery,
            ResultDeliveryPolicy::SuppressWhenNothingToReport
        );
    }
}
