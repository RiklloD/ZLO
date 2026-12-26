//! Shared product-adapter error and redaction vocabulary.

use serde::{Deserialize, Serialize, Serializer};
use std::fmt;
use thiserror::Error;

pub const REDACTED_PLACEHOLDER: &str = "<redacted>";

#[derive(Clone, PartialEq, Eq)]
pub struct RedactedString(String);

impl RedactedString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

impl fmt::Debug for RedactedString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED_PLACEHOLDER)
    }
}

impl fmt::Display for RedactedString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED_PLACEHOLDER)
    }
}

impl Serialize for RedactedString {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(REDACTED_PLACEHOLDER)
    }
}

impl<'de> Deserialize<'de> for RedactedString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Ok(Self::new(value))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
pub enum ProtocolAuthFailure {
    #[error("missing authentication header or token")]
    Missing,
    #[error("authentication header present but malformed")]
    Malformed,
    #[error("signature did not match expected digest")]
    SignatureMismatch,
    #[error("token did not match expected shared secret")]
    SharedSecretMismatch,
    #[error("session was not authenticated or expired")]
    SessionUnauthenticated,
    #[error("bearer token did not match")]
    BearerTokenMismatch,
    #[error("authentication failed: {detail}")]
    Other { detail: RedactedString },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProductSurfaceRejectionKind {
    ThreadBusy,
    AdmissionRejected,
    ScopeNotFound,
    Unauthorized,
    InvalidRequest,
    Unavailable,
    Conflict,
    Ambiguous,
    /// The submission reuses an idempotency identity that already settled
    /// against a different target (e.g. the same client action id on another
    /// thread). Distinct from `Conflict` so transports can render the
    /// duplicate-action taxonomy.
    DuplicateAction,
    /// An idempotent replay was recognized but its stored submission
    /// reference can no longer be resolved, so the prior outcome cannot be
    /// reported.
    ReplayUnavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProductAdapterError {
    #[error("invalid {kind} identifier: {reason}")]
    InvalidIdentifier { kind: &'static str, reason: String },

    #[error("inbound payload is malformed: {reason}")]
    MalformedInboundPayload { reason: RedactedString },

    #[error("protocol authentication failed: {0}")]
    Authentication(#[from] ProtocolAuthFailure),

    #[error("egress denied: {reason}")]
    EgressDenied { reason: RedactedString },

    #[error("egress to undeclared host {host}")]
    EgressUndeclaredHost { host: String },

    #[error("egress transient failure: {reason}")]
    EgressTransient { reason: RedactedString },

    #[error("workflow transient failure: {reason}")]
    SurfaceTransient { reason: RedactedString },

    #[error("workflow rejected request ({kind:?}, status {status_code}): {reason}")]
    SurfaceRejected {
        kind: ProductSurfaceRejectionKind,
        status_code: u16,
        retryable: bool,
        reason: RedactedString,
    },

    #[error("internal adapter error: {detail}")]
    Internal { detail: RedactedString },
}

impl ProductAdapterError {
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            ProductAdapterError::SurfaceTransient { .. }
                | ProductAdapterError::EgressTransient { .. }
                | ProductAdapterError::SurfaceRejected {
                    retryable: true,
                    ..
                }
        )
    }
}
