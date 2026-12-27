//! Typed web-app domain failures. Reasons are sanitized summaries — no
//! endpoint URLs, key material, or backend error internals cross this
//! boundary (push endpoints are capability URLs and are treated as
//! sensitive).

/// Web-push domain errors.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WebAppError {
    /// A subscription payload from the browser failed validation.
    #[error("push subscription is invalid: {reason}")]
    InvalidSubscription { reason: String },
    /// The payload does not fit the single-record aes128gcm budget.
    #[error("push payload of {bytes} bytes exceeds the {limit}-byte limit")]
    PayloadTooLarge { bytes: usize, limit: usize },
    /// A cryptographic operation failed. The reason names the operation,
    /// never material.
    #[error("web push crypto failure: {reason}")]
    Crypto { reason: String },
    /// A caller-supplied scope or identity failed validation.
    #[error("web push scope is invalid: {reason}")]
    InvalidScope { reason: String },
}

impl WebAppError {
    pub fn crypto(reason: impl Into<String>) -> Self {
        Self::Crypto {
            reason: reason.into(),
        }
    }
}
