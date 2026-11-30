//! The hook activation path's error type.

/// Hook projection, validation or dispatcher-factory construction failed.
///
/// The assembly root folds this into its own build error; the `reason` is the
/// operator-facing diagnostic and is carried through unchanged.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HookActivationError {
    #[error("invalid hook activation configuration: {reason}")]
    InvalidConfig { reason: String },
}
