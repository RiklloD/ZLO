//! Error types for the hook framework.
//!
//! `HookError` carries dispatcher-visible failure conditions. Sink-internal
//! errors are intentionally not exposed; they are converted into
//! [`crate::failure_policy::FailureCategory`] by the dispatcher.

use thiserror::Error;

use crate::identity::HookId;

/// Errors visible at the boundary between the dispatcher and its callers.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum HookError {
    /// A registered hook id does not resolve to a loadable binding in the
    /// active registry. Returned by lookup paths only; dispatch never proceeds
    /// against a missing hook silently.
    #[error("hook id `{0}` is not bound in the active registry")]
    UnknownHook(HookId),

    /// Registry construction failure — typically a manifest validation error
    /// surfacing at registry assembly time.
    #[error("hook registry construction failed: {0}")]
    RegistryConstruction(String),
}

/// A short, host-redacted explanation safe to surface in audit logs and
/// model-visible decisions. Construction is internal; callers receive these
/// already-sanitized strings via the dispatcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedReason(pub(crate) String);

impl SanitizedReason {
    /// Construct from a static string. The static literal contract is the
    /// caller's promise that the content is safe to emit verbatim.
    pub(crate) fn from_static(text: &'static str) -> Self {
        Self(text.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SanitizedReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
