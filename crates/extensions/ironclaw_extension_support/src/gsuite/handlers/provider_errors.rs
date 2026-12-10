//! Classification of Google API error answers into typed gsuite failures.
//!
//! Every non-2xx answer other than 401 (which the caller turns into a token
//! refresh / sign-in gate) is a failure, never a success carrying an error
//! body. The class comes from the HTTP status and Google's documented reason
//! codes only (`error.errors[].reason`, `error.details[].reason`). Google's
//! free-text `message` never selects a class and never feeds host
//! remediation; it is kept only for a residual rejection (400, 409, …), on the
//! untrusted diagnostic channel, so the model can correct its request.

use ironclaw_host_api::{
    dispatch::RuntimeDispatchErrorKind,
    http::{RuntimeHttpEgressError, RuntimeHttpEgressReasonCode, RuntimeHttpEgressResponse},
    resource::ResourceUsage,
};
use serde_json::Value;

use super::GsuiteDispatchError;

const MAX_PROVIDER_MESSAGE_BYTES: usize = 512;

const API_NOT_ENABLED_REASONS: &[&str] = &["accessNotConfigured", "SERVICE_DISABLED"];
const PERMISSIONS_NOT_GRANTED_REASONS: &[&str] =
    &["insufficientPermissions", "ACCESS_TOKEN_SCOPE_INSUFFICIENT"];
const RATE_LIMIT_REASONS: &[&str] = &[
    "rateLimitExceeded",
    "userRateLimitExceeded",
    "dailyLimitExceeded",
    "quotaExceeded",
    "RATE_LIMIT_EXCEEDED",
    "RESOURCE_EXHAUSTED",
];

/// Why Google refused a gsuite call, classified from typed evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GsuiteProviderFailure {
    /// The Google API is switched off for the OAuth client's project.
    ApiNotEnabled,
    /// The connected account did not grant a scope the call needs.
    PermissionsNotGranted,
    /// Rate-limited or out of quota.
    RateLimited,
    /// Any other 403: the account is not allowed to do this.
    PermissionDenied,
    /// Google answered with a server error (5xx).
    Unavailable,
    /// The named item does not exist (404).
    NotFound,
    /// Any other refusal (400, 409, 412, …); the model can correct it.
    Rejected,
}

impl GsuiteProviderFailure {
    /// The runtime failure kind this refusal is reported as (for a call that
    /// cannot write; see [`GsuiteDispatchError::for_call`]).
    pub fn runtime_kind(self) -> RuntimeDispatchErrorKind {
        match self {
            Self::ApiNotEnabled | Self::PermissionsNotGranted => {
                RuntimeDispatchErrorKind::SetupRequired
            }
            Self::RateLimited => RuntimeDispatchErrorKind::Resource,
            Self::PermissionDenied => RuntimeDispatchErrorKind::PolicyDenied,
            Self::Unavailable => RuntimeDispatchErrorKind::Backend,
            Self::NotFound | Self::Rejected => RuntimeDispatchErrorKind::OperationFailed,
        }
    }

    /// Fixed public summary.
    pub fn summary(self) -> &'static str {
        match self {
            Self::ApiNotEnabled => "the Google API this tool uses is not enabled for this install",
            Self::PermissionsNotGranted => {
                "the connected Google account has not granted a permission this tool needs"
            }
            Self::RateLimited => "Google is rate limiting requests; wait and try again",
            Self::PermissionDenied => "the connected Google account is not allowed to do this",
            Self::Unavailable => "Google is temporarily unavailable",
            Self::NotFound => "the requested Google item was not found",
            Self::Rejected => "Google rejected the request",
        }
    }
}

impl GsuiteDispatchError {
    pub(super) fn provider(failure: GsuiteProviderFailure, message: Option<String>) -> Self {
        Self {
            provider: Some(Box::new((failure, message))),
            sent_without_result: failure == GsuiteProviderFailure::Unavailable,
            ..Self::new(failure.runtime_kind())
        }
    }

    /// The failure of a read made on the way to a write: nothing was written.
    pub(super) fn before_write(mut self) -> Self {
        self.sent_without_result = false;
        self
    }

    /// The Google refusal this failure classifies, when Google answered.
    pub fn provider_failure(&self) -> Option<GsuiteProviderFailure> {
        self.provider.as_ref().map(|provider| provider.0)
    }

    pub fn provider_message(&self) -> Option<&str> {
        self.provider
            .as_ref()
            .and_then(|provider| provider.1.as_deref())
    }

    /// A call that may write and failed after its request left the host
    /// (Google answered 5xx, or the connection broke after sending) may
    /// already have taken effect: it becomes an unknown outcome, never a
    /// quietly retried failure.
    pub(super) fn for_call(mut self, may_write: bool) -> Self {
        if may_write && self.sent_without_result {
            self.kind = RuntimeDispatchErrorKind::OutcomeUnknown;
        }
        self
    }
}

/// A runtime-egress failure as a gsuite failure. A connection that broke
/// after the request was sent may have reached Google.
pub(super) fn map_egress_error(error: RuntimeHttpEgressError) -> GsuiteDispatchError {
    let kind = match error.reason_code() {
        RuntimeHttpEgressReasonCode::CredentialUnavailable => RuntimeDispatchErrorKind::Client,
        RuntimeHttpEgressReasonCode::RequestDenied => RuntimeDispatchErrorKind::InputEncode,
        RuntimeHttpEgressReasonCode::PolicyDenied => RuntimeDispatchErrorKind::PolicyDenied,
        // Nothing (or nothing usable) came back: a transport failure, not
        // the policy denial `NetworkDenied` names.
        RuntimeHttpEgressReasonCode::NetworkError => RuntimeDispatchErrorKind::Network,
        RuntimeHttpEgressReasonCode::ResponseError => RuntimeDispatchErrorKind::OutputDecode,
        RuntimeHttpEgressReasonCode::ResponseBodyLimitExceeded => {
            RuntimeDispatchErrorKind::OutputTooLarge
        }
    };
    let mut dispatch_error = GsuiteDispatchError::new(kind)
        .with_usage(ResourceUsage::default().set_network_egress_bytes(error.request_bytes()));
    // Any transport failure may have reached Google: a bodyless write
    // (calendar delete, gmail trash) reports `request_bytes == 0` even after
    // it was sent, so the byte count cannot tell "never sent" apart.
    dispatch_error.sent_without_result = kind == RuntimeDispatchErrorKind::Network;
    dispatch_error
}

/// The typed failure for a non-2xx, non-401 Google answer.
pub(super) fn provider_failure_error(response: &RuntimeHttpEgressResponse) -> GsuiteDispatchError {
    let body = serde_json::from_slice::<Value>(&response.body).ok();
    let failure = classify(response.status, body.as_ref());
    let message = (failure == GsuiteProviderFailure::Rejected)
        .then(|| body.as_ref().and_then(provider_message))
        .flatten();
    GsuiteDispatchError::provider(failure, message)
}

fn classify(status: u16, body: Option<&Value>) -> GsuiteProviderFailure {
    let reasons = documented_reasons(body);
    let has = |allowlist: &[&str]| reasons.iter().any(|reason| allowlist.contains(reason));
    match status {
        429 => GsuiteProviderFailure::RateLimited,
        403 if has(API_NOT_ENABLED_REASONS) => GsuiteProviderFailure::ApiNotEnabled,
        403 if has(PERMISSIONS_NOT_GRANTED_REASONS) => GsuiteProviderFailure::PermissionsNotGranted,
        403 if has(RATE_LIMIT_REASONS) => GsuiteProviderFailure::RateLimited,
        403 => GsuiteProviderFailure::PermissionDenied,
        404 => GsuiteProviderFailure::NotFound,
        500..=599 => GsuiteProviderFailure::Unavailable,
        _ => GsuiteProviderFailure::Rejected,
    }
}

/// Reason codes from both documented Google error shapes; only compared
/// against the allowlists above, never echoed.
fn documented_reasons(body: Option<&Value>) -> Vec<&str> {
    let Some(error) = body.and_then(|body| body.get("error")) else {
        return Vec::new();
    };
    ["errors", "details"]
        .iter()
        .filter_map(|key| error.get(*key).and_then(Value::as_array))
        .flatten()
        .filter_map(|entry| entry.get("reason").and_then(Value::as_str))
        .collect()
}

/// Google's own message for a residual rejection, bounded at a char boundary.
fn provider_message(body: &Value) -> Option<String> {
    let message = body.get("error")?.get("message")?.as_str()?;
    let mut end = message.len().min(MAX_PROVIDER_MESSAGE_BYTES);
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    let bounded = message.get(..end)?.trim();
    (!bounded.is_empty()).then(|| bounded.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironclaw_host_api::http::RuntimeHttpEgressError;
    use serde_json::json;

    #[test]
    fn map_egress_error_tests() {
        let cases = [
            (
                RuntimeHttpEgressError::Credential {
                    reason: "missing".to_string(),
                },
                RuntimeDispatchErrorKind::Client,
                0,
            ),
            (
                RuntimeHttpEgressError::Request {
                    reason: "denied".to_string(),
                    request_bytes: 11,
                    response_bytes: 0,
                },
                RuntimeDispatchErrorKind::InputEncode,
                11,
            ),
            (
                RuntimeHttpEgressError::Network {
                    reason: "policy_denied".to_string(),
                    request_bytes: 12,
                    response_bytes: 0,
                },
                RuntimeDispatchErrorKind::PolicyDenied,
                12,
            ),
            (
                RuntimeHttpEgressError::Network {
                    reason: "offline".to_string(),
                    request_bytes: 13,
                    response_bytes: 0,
                },
                RuntimeDispatchErrorKind::Network,
                13,
            ),
            (
                RuntimeHttpEgressError::Network {
                    reason: "offline".to_string(),
                    request_bytes: 0,
                    response_bytes: 0,
                },
                RuntimeDispatchErrorKind::Network,
                0,
            ),
            (
                RuntimeHttpEgressError::Response {
                    reason: "bad response".to_string(),
                    request_bytes: 14,
                    response_bytes: 1,
                },
                RuntimeDispatchErrorKind::OutputDecode,
                14,
            ),
            (
                RuntimeHttpEgressError::Network {
                    reason:
                        ironclaw_host_api::http::RUNTIME_HTTP_REASON_RESPONSE_BODY_LIMIT_EXCEEDED
                            .to_string(),
                    request_bytes: 15,
                    response_bytes: 1024,
                },
                RuntimeDispatchErrorKind::OutputTooLarge,
                15,
            ),
        ];

        for (error, expected_kind, expected_request_bytes) in cases {
            let mapped = map_egress_error(error);
            assert_eq!(mapped.kind(), expected_kind);
            // Any transport failure may have reached Google, including a
            // bodyless write that reports zero request bytes.
            assert_eq!(
                mapped.sent_without_result,
                expected_kind == RuntimeDispatchErrorKind::Network
            );
            assert_eq!(
                mapped
                    .usage()
                    .map(|usage| usage.network_egress_bytes)
                    .unwrap_or_default(),
                expected_request_bytes
            );
        }
    }

    #[test]
    fn provider_message_is_bounded_at_a_char_boundary() {
        let long = "é".repeat(MAX_PROVIDER_MESSAGE_BYTES);
        let message = provider_message(&json!({"error": {"message": long}})).unwrap();
        assert!(message.len() <= MAX_PROVIDER_MESSAGE_BYTES);
    }
}
