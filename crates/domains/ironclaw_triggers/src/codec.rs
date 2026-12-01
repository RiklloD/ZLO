//! Text codecs for the trigger enums stored in SQL text columns (shared by
//! the libSQL and PostgreSQL backends).

use crate::{
    TriggerError, TriggerRecordValidationKind, TriggerRunHistoryStatus, TriggerRunStatus,
    TriggerSourceKind, TriggerState,
};

pub(crate) fn trigger_run_history_status_text(value: TriggerRunHistoryStatus) -> &'static str {
    match value {
        TriggerRunHistoryStatus::Running => "running",
        TriggerRunHistoryStatus::Ok => "ok",
        TriggerRunHistoryStatus::Error => "error",
    }
}
pub(crate) fn state_text_codec(value: TriggerState) -> &'static str {
    match value {
        TriggerState::Scheduled => "scheduled",
        TriggerState::Paused => "paused",
        TriggerState::Completed => "completed",
    }
}
pub(crate) fn parse_state_codec(value: &str) -> Result<TriggerState, TriggerError> {
    match value {
        "scheduled" => Ok(TriggerState::Scheduled),
        "paused" => Ok(TriggerState::Paused),
        "completed" => Ok(TriggerState::Completed),
        other => Err(TriggerError::InvalidRecord {
            kind: TriggerRecordValidationKind::Other,
            reason: format!("state: unsupported trigger state `{other}`"),
        }),
    }
}
pub(crate) fn source_kind_text_codec(value: TriggerSourceKind) -> &'static str {
    match value {
        TriggerSourceKind::Schedule => "schedule",
        TriggerSourceKind::Manual => "manual",
    }
}
pub(crate) fn parse_source_kind_codec(value: &str) -> Result<TriggerSourceKind, TriggerError> {
    match value {
        "schedule" => Ok(TriggerSourceKind::Schedule),
        "manual" => Ok(TriggerSourceKind::Manual),
        other => Err(TriggerError::InvalidRecord {
            kind: TriggerRecordValidationKind::Other,
            reason: format!("source: unsupported trigger source `{other}`"),
        }),
    }
}
pub(crate) fn status_text_codec(value: TriggerRunStatus) -> &'static str {
    match value {
        TriggerRunStatus::Ok => "ok",
        TriggerRunStatus::Error => "error",
    }
}
pub(crate) fn parse_run_status_codec(value: &str) -> Result<TriggerRunStatus, TriggerError> {
    match value {
        "ok" => Ok(TriggerRunStatus::Ok),
        "error" => Ok(TriggerRunStatus::Error),
        other => Err(TriggerError::InvalidRecord {
            kind: TriggerRecordValidationKind::Other,
            reason: format!("last_status: unsupported trigger run status `{other}`"),
        }),
    }
}
pub(crate) fn parse_run_history_status_codec(
    value: &str,
) -> Result<TriggerRunHistoryStatus, TriggerError> {
    match value {
        "running" => Ok(TriggerRunHistoryStatus::Running),
        "ok" => Ok(TriggerRunHistoryStatus::Ok),
        "error" => Ok(TriggerRunHistoryStatus::Error),
        other => Err(TriggerError::InvalidRecord {
            kind: TriggerRecordValidationKind::Other,
            reason: format!("status: unsupported trigger run history status `{other}`"),
        }),
    }
}
