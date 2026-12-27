use super::*;

/// Map a rig-core completion error to an appropriate `LlmError` variant.
///
/// Detects context-length / payload-size errors in the error message and maps
/// them to `ContextLengthExceeded` so the dispatcher can trigger compaction
/// instead of retrying the same oversized payload.
#[cfg(test)]
pub(super) fn map_rig_error(model_name: &str, e: impl std::fmt::Display) -> LlmError {
    map_rig_error_for(model_name, model_name, e)
}

pub(super) fn map_rig_error_for(
    provider_id: &str,
    model_name: &str,
    error: impl std::fmt::Display,
) -> LlmError {
    crate::error::map_provider_message_error(provider_id, model_name, error.to_string())
}
