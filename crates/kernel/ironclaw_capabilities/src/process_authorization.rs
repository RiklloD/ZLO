use std::sync::Arc;

use async_trait::async_trait;
use chrono::Duration;
use ironclaw_host_api::{
    authorized::{Authorized, CapabilityAuthorizer},
    ids::{CapabilityId, ProcessId},
    invocation::Invocation,
};
use ironclaw_processes::{
    GetProcessSnapshotRequest, ProcessExecutionRequest, ProcessJournalStoreError,
    ProcessRuntimePort, ProcessStatus, process_record_from_snapshot,
};
use thiserror::Error;

/// Maximum lifetime of a re-minted process authorization witness.
///
/// Detached process continuations must never seal with `Timestamp::MAX_UTC`:
/// an unbounded witness outlives every fact it was derived from (approval
/// leases, credential staging, resource reservations). The deadline is
/// bounded by the process record's `created_at` plus this TTL, and remint
/// fails closed once the process has outlived it.
const MAX_PROCESS_REMINT_TTL: Duration = Duration::hours(24);

/// Kernel-owned re-minting surface for detached process continuations.
///
/// This does not authorize. It re-seals only the durable spawn decision that
/// `spawn_json` persisted with the process record, after reloading the record
/// and validating that the executor request still matches those persisted
/// facts.
#[async_trait]
pub trait ProcessAuthorizationRemintPort: Send + Sync {
    async fn remint(
        &self,
        request: &ProcessExecutionRequest,
    ) -> Result<Authorized, ProcessAuthorizationRemintError>;
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProcessAuthorizationRemintError {
    #[error("capability {capability} has no sealed process authorization")]
    MissingProcessAuthorization { capability: CapabilityId },
    #[error("failed to load process {process_id}: {reason}")]
    ProcessLookup {
        process_id: ProcessId,
        reason: String,
    },
    #[error("unknown process {process_id}")]
    UnknownProcess { process_id: ProcessId },
    #[error("process {process_id} is not running")]
    ProcessNotRunning { process_id: ProcessId },
    #[error("process authorization record mismatch for {field}")]
    RecordMismatch { field: &'static str },
    #[error("process authorization for {process_id} has expired")]
    AuthorizationExpired { process_id: ProcessId },
}

impl ProcessAuthorizationRemintError {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::MissingProcessAuthorization { .. } => "missing_process_authorization",
            Self::ProcessLookup { .. } => "process_authorization_lookup_failed",
            Self::UnknownProcess { .. } => "unknown_process",
            Self::ProcessNotRunning { .. } => "process_not_running",
            Self::RecordMismatch { .. } => "process_authorization_mismatch",
            Self::AuthorizationExpired { .. } => "process_authorization_expired",
        }
    }
}

pub fn process_authorization_remint_port(
    processes: Arc<dyn ProcessRuntimePort>,
) -> Arc<dyn ProcessAuthorizationRemintPort> {
    Arc::new(ProcessAuthorizationReminter { processes })
}

#[derive(Clone)]
struct ProcessAuthorizationReminter {
    processes: Arc<dyn ProcessRuntimePort>,
}

impl CapabilityAuthorizer for ProcessAuthorizationReminter {}

#[async_trait]
impl ProcessAuthorizationRemintPort for ProcessAuthorizationReminter {
    async fn remint(
        &self,
        request: &ProcessExecutionRequest,
    ) -> Result<Authorized, ProcessAuthorizationRemintError> {
        let continuation = request.authorized_continuation.as_ref().ok_or_else(|| {
            ProcessAuthorizationRemintError::MissingProcessAuthorization {
                capability: request.capability_id.clone(),
            }
        })?;
        let snapshot = self
            .processes
            .get_process_snapshot(GetProcessSnapshotRequest {
                scope: request.scope.clone(),
                process_id: request.process_id,
            })
            .await
            .map_err(|error| process_lookup_error(request.process_id, error))?;
        // Capture the process creation time before the snapshot is consumed
        // by `process_record_from_snapshot`. The remint deadline is bounded
        // by `created_at + MAX_PROCESS_REMINT_TTL` — never `Timestamp::MAX_UTC`
        // — so a detached continuation cannot outlive every fact it was
        // derived from.
        let created_at = snapshot.created_at;
        let record = process_record_from_snapshot(snapshot).map_err(|error| {
            ProcessAuthorizationRemintError::ProcessLookup {
                process_id: request.process_id,
                reason: error.to_string(),
            }
        })?;

        if record.status != ProcessStatus::Running {
            return Err(ProcessAuthorizationRemintError::ProcessNotRunning {
                process_id: request.process_id,
            });
        }

        // Fail closed once the process has outlived the remint TTL. A
        // detached continuation whose authorization record is older than
        // `MAX_PROCESS_REMINT_TTL` must not be re-sealed.
        let deadline = created_at + MAX_PROCESS_REMINT_TTL;
        if chrono::Utc::now() > deadline {
            return Err(ProcessAuthorizationRemintError::AuthorizationExpired {
                process_id: request.process_id,
            });
        }
        ensure_eq(&record.process_id, &request.process_id, "process_id")?;
        ensure_eq(
            &record.invocation_id,
            &request.invocation_id,
            "invocation_id",
        )?;
        ensure_eq(&record.scope, &request.scope, "scope")?;
        ensure_eq(
            &record.authenticated_actor_user_id,
            &request.authenticated_actor_user_id,
            "authenticated_actor_user_id",
        )?;
        ensure_eq(&record.extension_id, &request.extension_id, "extension_id")?;
        ensure_eq(
            &record.capability_id,
            &request.capability_id,
            "capability_id",
        )?;
        ensure_eq(&record.runtime, &request.runtime, "runtime")?;
        ensure_eq(
            &record.estimated_resources,
            &request.estimate,
            "estimated_resources",
        )?;
        ensure_eq(&record.mounts, &request.mounts, "mounts")?;
        ensure_eq(
            &record.resource_reservation_id,
            &request
                .resource_reservation
                .as_ref()
                .map(|reservation| reservation.id),
            "resource_reservation_id",
        )?;
        ensure_eq(
            &record.authorized_continuation.as_ref(),
            &Some(continuation),
            "authorized_continuation",
        )?;
        ensure_eq(
            &continuation.invocation.process_id,
            &request.process_id,
            "continuation.process_id",
        )?;
        ensure_eq(
            &continuation.invocation.capability,
            &request.capability_id,
            "continuation.capability",
        )?;
        ensure_eq(
            &continuation.invocation.scope,
            &request.scope,
            "continuation.scope",
        )?;
        ensure_eq(
            &continuation.invocation.estimate,
            &request.estimate,
            "continuation.estimate",
        )?;
        ensure_eq(
            &continuation.resource_reservation,
            &request.resource_reservation,
            "continuation.resource_reservation",
        )?;
        if let Some(mounts) = &continuation.mounts {
            ensure_eq(mounts, &request.mounts, "continuation.mounts")?;
        }

        let continuation = continuation.clone();
        let ironclaw_host_api::authorized::ProcessAuthorizedContinuation {
            invocation,
            descriptor,
            lane,
            mounts,
            resource_reservation,
        } = continuation;
        let descriptor = descriptor.ok_or_else(|| {
            ProcessAuthorizationRemintError::MissingProcessAuthorization {
                capability: request.capability_id.clone(),
            }
        })?;
        let invocation = Invocation {
            activity_id: invocation.activity_id,
            capability: invocation.capability,
            input: request.input.clone(),
            scope: invocation.scope,
            actor: invocation.actor,
            origin: invocation.origin,
            estimate: invocation.estimate,
            correlation_id: invocation.correlation_id,
            process_id: Some(invocation.process_id),
            parent_process_id: invocation.parent_process_id,
        };
        let grant = self.authorization_grant();
        Authorized::seal(
            grant,
            invocation,
            descriptor,
            lane,
            mounts,
            resource_reservation,
            deadline,
        )
        .map_err(|_| ProcessAuthorizationRemintError::RecordMismatch {
            field: "continuation.descriptor.capability",
        })
    }
}

fn process_lookup_error(
    process_id: ProcessId,
    error: ProcessJournalStoreError,
) -> ProcessAuthorizationRemintError {
    match error {
        ProcessJournalStoreError::UnknownProcess { .. } => {
            ProcessAuthorizationRemintError::UnknownProcess { process_id }
        }
        error => ProcessAuthorizationRemintError::ProcessLookup {
            process_id,
            reason: error.to_string(),
        },
    }
}

fn ensure_eq<T: PartialEq>(
    actual: &T,
    expected: &T,
    field: &'static str,
) -> Result<(), ProcessAuthorizationRemintError> {
    if actual == expected {
        Ok(())
    } else {
        Err(ProcessAuthorizationRemintError::RecordMismatch { field })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironclaw_host_api::ids::ProcessId;

    #[test]
    fn authorization_expired_error_carries_process_id_and_kind() {
        let process_id = ProcessId::new();
        let error = ProcessAuthorizationRemintError::AuthorizationExpired { process_id };
        assert_eq!(error.kind(), "process_authorization_expired");
        assert!(matches!(
            error,
            ProcessAuthorizationRemintError::AuthorizationExpired { .. }
        ));
    }

    #[test]
    fn remint_ttl_is_bounded_and_never_max_utc() {
        // The remint deadline must be a finite, bounded duration — never
        // `Timestamp::MAX_UTC` — so a detached continuation cannot outlive
        // every fact it was derived from.
        let created_at = chrono::Utc::now() - Duration::hours(25);
        let deadline = created_at + MAX_PROCESS_REMINT_TTL;
        assert!(
            deadline < chrono::DateTime::<chrono::Utc>::MAX_UTC,
            "remint deadline must never be Timestamp::MAX_UTC"
        );
        // A process older than the TTL has an already-expired deadline.
        assert!(
            chrono::Utc::now() > deadline,
            "a process created 25h ago must have an expired remint deadline"
        );
        // A freshly created process has a future deadline.
        let fresh = chrono::Utc::now();
        let fresh_deadline = fresh + MAX_PROCESS_REMINT_TTL;
        assert!(
            chrono::Utc::now() < fresh_deadline,
            "a freshly created process must have a valid remint deadline"
        );
    }
}
