//! `result_read` synthetic-capability test support (durable tool-result
//! projection seam, issue #5838).

/// Capability id of the standalone synthetic `result_read` capability. Single
/// owner is the production constant in `runtime::capability_host::result_read`; the
/// harness references this so its durable-io scenarios and assertions never
/// hardcode the string.
pub const RESULT_READ_CAPABILITY_ID: &str = crate::runtime::RESULT_READ_CAPABILITY_ID_FOR_TEST;
