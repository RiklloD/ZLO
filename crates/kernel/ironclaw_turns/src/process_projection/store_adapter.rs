use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_processes::{
    CancelProcessRequest, ClaimProcessesRequest, ClaimedProcess, FailProcessRequest,
    GetProcessCheckpointRequest, GetProcessInputRequest, GetProcessSnapshotRequest,
    JournaledProcessSnapshot, KillProcessRequest, ProcessCheckpointPort, ProcessCheckpointRecord,
    ProcessControlPort, ProcessControlResult, ProcessGateQuery, ProcessGateQuerySource,
    ProcessGateRecord, ProcessInputPort, ProcessInputRecord, ProcessJournalCursor,
    ProcessJournalPage, ProcessJournalSource, ProcessJournalStoreError, ProcessKind,
    ProcessLeaseRequest, ProcessLifecycleLookupBatchRequest, ProcessLifecycleLookupResult,
    ProcessLifecycleLookupSource, ProcessRuntimePort, ProcessSnapshotSource,
    ProcessStateTransitionRequest, ProcessSubmissionPort, ProcessTransitionPort, ProcessTreePort,
    ProcessTreeReservation, PruneReleasedProcessRequest, RecordProcessCheckpointRequest,
    RecoverExpiredProcessLeasesRequest, RecoverExpiredProcessLeasesResponse,
    ReleaseProcessTreeRequest, ReserveProcessTreeRequest, ResumeProcessRequest, StopProcessRequest,
    SubmitProcessAtEdgeRequest, SubmitProcessRequest, SubmitProcessWithCheckpointRequest,
    SuspendProcessRequest,
};

use crate::TurnError;

#[derive(Clone)]
pub struct ProcessJournalStoreTurnAdapter {
    runtime: Arc<dyn ProcessRuntimePort>,
}
impl ProcessJournalStoreTurnAdapter {
    pub fn new(runtime: Arc<dyn ProcessRuntimePort>) -> Self {
        Self { runtime }
    }
}

#[async_trait]
impl ProcessSnapshotSource for ProcessJournalStoreTurnAdapter {
    type Error = TurnError;

    async fn process_snapshots(
        &self,
        scope: &ResourceScope,
    ) -> Result<Vec<JournaledProcessSnapshot>, Self::Error> {
        self.runtime
            .process_snapshots(scope)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn recent_agent_turn_snapshots(
        &self,
        scope: &ResourceScope,
        limit: u32,
    ) -> Result<Vec<JournaledProcessSnapshot>, Self::Error> {
        self.runtime
            .recent_agent_turn_snapshots(scope, limit)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }
}

#[async_trait]
impl ProcessTreePort for ProcessJournalStoreTurnAdapter {
    type Error = TurnError;

    async fn child_processes(
        &self,
        scope: &ResourceScope,
        parent_process_id: ironclaw_host_api::ids::ProcessId,
    ) -> Result<Vec<JournaledProcessSnapshot>, Self::Error> {
        self.runtime
            .child_processes(scope, parent_process_id)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn reserve_process_tree(
        &self,
        request: ReserveProcessTreeRequest,
    ) -> Result<ProcessTreeReservation, Self::Error> {
        self.runtime
            .reserve_process_tree(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn release_process_tree(
        &self,
        request: ReleaseProcessTreeRequest,
    ) -> Result<(), Self::Error> {
        self.runtime
            .release_process_tree(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn prune_released_process(
        &self,
        request: PruneReleasedProcessRequest,
    ) -> Result<(), Self::Error> {
        self.runtime
            .prune_released_process(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }
}

#[async_trait]
impl ProcessCheckpointPort for ProcessJournalStoreTurnAdapter {
    type Error = TurnError;

    async fn record_process_checkpoint(
        &self,
        request: RecordProcessCheckpointRequest,
    ) -> Result<ProcessCheckpointRecord, Self::Error> {
        self.runtime
            .record_process_checkpoint(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn get_process_checkpoint(
        &self,
        request: GetProcessCheckpointRequest,
    ) -> Result<Option<ProcessCheckpointRecord>, Self::Error> {
        self.runtime
            .get_process_checkpoint(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }
}

#[async_trait]
impl ProcessInputPort for ProcessJournalStoreTurnAdapter {
    type Error = TurnError;

    async fn get_process_input(
        &self,
        request: GetProcessInputRequest,
    ) -> Result<Option<ProcessInputRecord>, Self::Error> {
        self.runtime
            .get_process_input(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }
}

#[async_trait]
impl ProcessSubmissionPort for ProcessJournalStoreTurnAdapter {
    type Error = TurnError;

    async fn submit_process(
        &self,
        request: SubmitProcessRequest,
    ) -> Result<JournaledProcessSnapshot, Self::Error> {
        self.runtime
            .submit_process(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn submit_process_at_edge(
        &self,
        request: SubmitProcessAtEdgeRequest,
    ) -> Result<JournaledProcessSnapshot, Self::Error> {
        self.runtime
            .submit_process_at_edge(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn submit_process_with_checkpoint(
        &self,
        request: SubmitProcessWithCheckpointRequest,
    ) -> Result<JournaledProcessSnapshot, Self::Error> {
        self.runtime
            .submit_process_with_checkpoint(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }
}

#[async_trait]
impl ProcessControlPort for ProcessJournalStoreTurnAdapter {
    type Error = TurnError;

    async fn resume_process(
        &self,
        request: ResumeProcessRequest,
    ) -> Result<ProcessControlResult, Self::Error> {
        self.runtime
            .resume_process(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn stop_process(
        &self,
        request: StopProcessRequest,
    ) -> Result<ProcessControlResult, Self::Error> {
        self.runtime
            .stop_process(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn request_cancel_process(
        &self,
        request: CancelProcessRequest,
    ) -> Result<ProcessControlResult, Self::Error> {
        self.runtime
            .request_cancel_process(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn kill_process(
        &self,
        request: KillProcessRequest,
    ) -> Result<ProcessControlResult, Self::Error> {
        self.runtime
            .kill_process(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }
}

#[async_trait]
impl ProcessTransitionPort for ProcessJournalStoreTurnAdapter {
    type Error = TurnError;

    async fn claim_next_processes(
        &self,
        request: ClaimProcessesRequest,
    ) -> Result<Vec<ClaimedProcess>, Self::Error> {
        self.runtime
            .claim_next_processes(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn heartbeat_process(
        &self,
        request: ProcessLeaseRequest,
    ) -> Result<ProcessJournalCursor, Self::Error> {
        self.runtime
            .heartbeat_process(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn recover_expired_process_leases(
        &self,
        request: RecoverExpiredProcessLeasesRequest,
    ) -> Result<RecoverExpiredProcessLeasesResponse, Self::Error> {
        self.runtime
            .recover_expired_process_leases(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn suspend_process(
        &self,
        request: SuspendProcessRequest,
    ) -> Result<JournaledProcessSnapshot, Self::Error> {
        self.runtime
            .suspend_process(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn complete_process(
        &self,
        request: ProcessStateTransitionRequest,
    ) -> Result<JournaledProcessSnapshot, Self::Error> {
        self.runtime
            .complete_process(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn cancel_process(
        &self,
        request: ProcessStateTransitionRequest,
    ) -> Result<JournaledProcessSnapshot, Self::Error> {
        self.runtime
            .cancel_process(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn fail_process(
        &self,
        request: FailProcessRequest,
    ) -> Result<JournaledProcessSnapshot, Self::Error> {
        self.runtime
            .fail_process(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn relinquish_process(
        &self,
        request: ProcessLeaseRequest,
    ) -> Result<JournaledProcessSnapshot, Self::Error> {
        self.runtime
            .relinquish_process(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }
}

#[async_trait]
impl ProcessJournalSource for ProcessJournalStoreTurnAdapter {
    type Error = TurnError;

    async fn get_process_snapshot(
        &self,
        request: GetProcessSnapshotRequest,
    ) -> Result<JournaledProcessSnapshot, Self::Error> {
        self.runtime
            .get_process_snapshot(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn read_process_journal_after(
        &self,
        scope: &ResourceScope,
        owner_user_id: Option<&ironclaw_host_api::ids::UserId>,
        after: Option<ProcessJournalCursor>,
        limit: usize,
    ) -> Result<ProcessJournalPage, Self::Error> {
        self.runtime
            .read_process_journal_after(scope, owner_user_id, after, limit)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn read_process_journal_tail(
        &self,
        scope: &ResourceScope,
        owner_user_id: Option<&ironclaw_host_api::ids::UserId>,
        limit: usize,
    ) -> Result<ProcessJournalPage, Self::Error> {
        self.runtime
            .read_process_journal_tail(scope, owner_user_id, limit)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }

    async fn read_process_journal_log_after(
        &self,
        after: Option<ProcessJournalCursor>,
        limit: usize,
    ) -> Result<ProcessJournalPage, Self::Error> {
        self.runtime
            .read_process_journal_log_after(after, limit)
            .await
            .map_err(turn_error_from_process_journal_store_error)
    }
}

#[async_trait]
impl ProcessLifecycleLookupSource for ProcessJournalStoreTurnAdapter {
    type Error = TurnError;

    async fn process_lifecycle_states(
        &self,
        request: ProcessLifecycleLookupBatchRequest,
    ) -> Vec<Result<ProcessLifecycleLookupResult, Self::Error>> {
        self.runtime
            .process_lifecycle_states(request)
            .await
            .into_iter()
            .map(|result| result.map_err(turn_error_from_process_journal_store_error))
            .collect()
    }
}

#[async_trait]
impl ProcessGateQuerySource for ProcessJournalStoreTurnAdapter {
    type Error = TurnError;

    /// The turns waiting on a gate, and only those: the call a turn waits for
    /// is suspended on the same gate as a process of its own, and its id is
    /// no run's.
    async fn query_process_gates(
        &self,
        request: ProcessGateQuery,
    ) -> Result<Vec<ProcessGateRecord>, Self::Error> {
        let mut records = self
            .runtime
            .query_process_gates(request)
            .await
            .map_err(turn_error_from_process_journal_store_error)?;
        records.retain(|record| record.process_kind == ProcessKind::AgentTurn);
        Ok(records)
    }
}

pub fn turn_error_from_process_journal_store_error(error: ProcessJournalStoreError) -> TurnError {
    match error {
        ProcessJournalStoreError::UnknownProcess { .. } => TurnError::ScopeNotFound,
        ProcessJournalStoreError::ActiveProcessConflict {
            process_id,
            status,
            suspension,
            cursor,
            ..
        } => TurnError::ThreadBusy(crate::ThreadBusy {
            active_run_id: crate::TurnRunId::from_uuid(process_id.as_uuid()),
            status: crate::process_projection::turn_status_from_process_status(
                status,
                suspension.as_deref(),
            )
            .unwrap_or(crate::TurnStatus::RecoveryRequired),
            event_cursor: crate::EventCursor(cursor.0),
        }),
        ProcessJournalStoreError::ProcessAlreadyExists { .. }
        | ProcessJournalStoreError::StaleSnapshot { .. } => TurnError::Conflict {
            reason: error.to_string(),
        },
        ProcessJournalStoreError::InvalidTransition { from, to, .. } => TurnError::InvalidRequest {
            reason: format!("invalid process journal transition from {from:?} to {to:?}"),
        },
        ProcessJournalStoreError::UnauthorizedScope => TurnError::Unauthorized,
        ProcessJournalStoreError::InvalidRequest(reason) => TurnError::InvalidRequest { reason },
        ProcessJournalStoreError::ProcessTreeCapacityExceeded { cap } => {
            TurnError::capacity_exceeded(
                crate::TurnCapacityResource::SpawnTreeDescendants,
                cap.into(),
            )
        }
        // A group commit that rolled back is a transient storage-side failure
        // from the caller's perspective: nothing committed, and re-issuing the
        // command is the correct response.
        ProcessJournalStoreError::GroupCommitFailed { .. }
        | ProcessJournalStoreError::InvalidLease { .. }
        | ProcessJournalStoreError::InvalidPath(_)
        | ProcessJournalStoreError::Filesystem(_)
        | ProcessJournalStoreError::Serialization(_)
        | ProcessJournalStoreError::Deserialization(_)
        | ProcessJournalStoreError::Observer(_)
        | ProcessJournalStoreError::MigrationRequired => TurnError::Unavailable {
            reason: error.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use ironclaw_host_api::ids::{InvocationId, ProcessId, TenantId, ThreadId, UserId};
    use ironclaw_host_api::turn::TurnGateRef;
    use ironclaw_processes::{
        ProcessCheckpointRef, ProcessSubmissionPort, ProcessSuspension, ProcessSuspensionKind,
        ProcessWorkerId,
    };

    use super::*;

    /// A turn that waits for an approval and the call inside it are both
    /// suspended on that gate. Whoever answered took the first of the two by
    /// id: every other time that was the call, and the answer was refused.
    #[tokio::test]
    async fn only_the_turn_is_found_waiting_on_a_gate() {
        let system = crate::test_support::in_memory_agent_turn_process_system();
        let store = system.store();
        let scope = ResourceScope {
            tenant_id: TenantId::new("tenant").unwrap(),
            user_id: UserId::new("user").unwrap(),
            agent_id: None,
            project_id: None,
            mission_id: None,
            thread_id: Some(ThreadId::new("thread").unwrap()),
            invocation_id: InvocationId::new(),
        };
        let gate_ref = TurnGateRef::new("gate:approval-1").unwrap();
        let worker_id = ProcessWorkerId::from_trusted("worker".to_string());
        // The call's id sorts first.
        let call = ProcessId::from_uuid(uuid::Uuid::from_u128(1));
        let turn = ProcessId::from_uuid(uuid::Uuid::from_u128(2));
        for (process_id, process_kind) in [
            (call, ProcessKind::CapabilityInvocation),
            (turn, ProcessKind::AgentTurn),
        ] {
            store
                .submit_process(SubmitProcessRequest {
                    process_id,
                    process_kind,
                    scope: scope.clone(),
                    exclusive_within_scope: false,
                    operation_id: None,
                    owner_user_id: Some(scope.user_id.clone()),
                    concurrency_class: None,
                    parent_process_id: None,
                    root_process_id: None,
                    spawn_tree_descendant_cap: None,
                    dependency: None,
                    checkpoint_ref: None,
                    input: None,
                    created_at: Utc::now(),
                    metadata: serde_json::json!({ "agent_turn": {} }),
                })
                .await
                .unwrap();
            let claimed = store
                .claim_next_processes(ClaimProcessesRequest {
                    worker_id: worker_id.clone(),
                    scope_filter: Some(scope.clone()),
                    process_id_filter: Some(process_id),
                    process_kind_filter: None,
                    max_processes: 1,
                })
                .await
                .unwrap();
            store
                .suspend_process(SuspendProcessRequest {
                    process_id,
                    worker_id: claimed[0].worker_id.clone(),
                    lease_token: claimed[0].lease_token.clone(),
                    checkpoint_ref: ProcessCheckpointRef::new("checkpoint:gate").unwrap(),
                    suspension: ProcessSuspension {
                        kind: ProcessSuspensionKind::Approval,
                        gate_ref: Some(gate_ref.clone()),
                        activity_id: None,
                        credential_requirements: Vec::new(),
                        detail: None,
                    },
                    metadata: None,
                })
                .await
                .unwrap();
        }

        let adapter = ProcessJournalStoreTurnAdapter::new(store);
        let waiting = adapter
            .query_process_gates(ProcessGateQuery {
                scope,
                gate_kind: ProcessSuspensionKind::Approval,
                scope_match: None,
                owner_user_id: None,
                gate_ref: Some(gate_ref),
                include_historical: false,
            })
            .await
            .unwrap();
        let ids: Vec<_> = waiting.iter().map(|record| record.process_id).collect();
        assert_eq!(ids, [turn]);
    }
}
