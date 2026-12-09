//! Mapping of credential-staging failures onto gsuite dispatch errors.

use ironclaw_host_api::dispatch::RuntimeDispatchErrorKind;

use super::{GsuiteCredentialDispatchReason, GsuiteCredentialStageError, GsuiteDispatchError};

pub(super) fn map_stage_error(
    error: GsuiteCredentialStageError,
    required_secret: ironclaw_host_api::ids::SecretHandle,
) -> GsuiteDispatchError {
    match error {
        GsuiteCredentialStageError::AuthRequired => GsuiteDispatchError::new(
            RuntimeDispatchErrorKind::Client,
        )
        .with_reason(GsuiteCredentialDispatchReason::AuthRequired {
            required_secrets: vec![required_secret],
        }),
        // The handler's own pre-dispatch readiness check answers this case
        // with the full remediation before staging runs; reaching it here
        // still must not raise an auth gate.
        GsuiteCredentialStageError::ProviderNotConfigured { .. } => {
            GsuiteDispatchError::new(RuntimeDispatchErrorKind::OperationFailed)
        }
        GsuiteCredentialStageError::Backend => {
            GsuiteDispatchError::new(RuntimeDispatchErrorKind::Backend)
                .with_reason(GsuiteCredentialDispatchReason::BackendAuth)
        }
    }
}
