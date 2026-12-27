//! The trace-credit notice state machine.

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

use super::*;

pub(crate) fn parse_trace_submission_receipt(body: &str) -> Option<TraceSubmissionReceipt> {
    if body.trim().is_empty() {
        return None;
    }
    serde_json::from_str(body).ok()
}

pub(crate) fn upsert_local_trace_record_for_scope(
    scope: Option<&str>,
    record: NodeTraceSubmissionRecord,
) -> anyhow::Result<()> {
    let mut records = read_local_trace_records_for_scope(scope)?;
    if let Some(existing) = records
        .iter_mut()
        .find(|existing| existing.submission_id == record.submission_id)
    {
        *existing = record;
    } else {
        records.push(record);
    }
    write_local_trace_records_for_scope(scope, &records)
}

#[cfg(test)]
pub(crate) fn mark_trace_credit_noticed_if_due(
    scope: Option<&str>,
    interval_hours: u32,
) -> anyhow::Result<Option<CreditSummary>> {
    let _guard = lock_trace_scope_for_mutation_blocking(scope);
    mark_trace_credit_noticed_if_due_at_unlocked(scope, interval_hours, Utc::now())
}

pub(crate) fn mark_trace_credit_noticed_if_due_unlocked(
    scope: Option<&str>,
    interval_hours: u32,
) -> anyhow::Result<Option<CreditSummary>> {
    mark_trace_credit_noticed_if_due_at_unlocked(scope, interval_hours, Utc::now())
}

#[cfg(test)]
pub(crate) fn trace_credit_notice_due_for_scope_at(
    scope: Option<&str>,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<CreditSummary>> {
    let _guard = lock_trace_scope_for_mutation_blocking(scope);
    let policy = read_trace_policy_for_scope(scope)?;
    if !policy.enabled || policy.credit_notice_interval_hours == 0 {
        return Ok(None);
    }
    trace_credit_notice_due_for_scope_at_unlocked(scope, policy.credit_notice_interval_hours, now)
}

pub(crate) fn mark_trace_credit_noticed_if_due_at_unlocked(
    scope: Option<&str>,
    interval_hours: u32,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<CreditSummary>> {
    if interval_hours == 0 {
        return Ok(None);
    }

    let mut records = read_local_trace_records_for_scope(scope)?;
    let Some((summary, fingerprint)) =
        trace_credit_notice_due_for_records(&records, interval_hours, now)
    else {
        return Ok(None);
    };

    for record in &mut records {
        if trace_record_noticeable(record) {
            record.last_credit_notice_at = Some(now);
            record.credit_notice_state = TraceCreditNoticeState {
                last_presented_at: Some(now),
                acknowledged_at: None,
                snoozed_until: None,
                fingerprint: Some(fingerprint.clone()),
            };
        }
    }
    write_local_trace_records_for_scope(scope, &records)?;
    Ok(Some(summary))
}

pub(crate) fn acknowledge_trace_credit_notice_for_scope_at_unlocked(
    scope: Option<&str>,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<CreditSummary>> {
    let mut records = read_local_trace_records_for_scope(scope)?;
    let Some(fingerprint) = trace_credit_notice_fingerprint(&records) else {
        return Ok(None);
    };
    let summary = trace_credit_summary(&records);
    for record in &mut records {
        if trace_record_noticeable(record) {
            record.credit_notice_state = TraceCreditNoticeState {
                last_presented_at: record
                    .credit_notice_state
                    .last_presented_at
                    .or(record.last_credit_notice_at)
                    .or(Some(now)),
                acknowledged_at: Some(now),
                snoozed_until: None,
                fingerprint: Some(fingerprint.clone()),
            };
        }
    }
    write_local_trace_records_for_scope(scope, &records)?;
    Ok(Some(summary))
}

pub(crate) fn snooze_trace_credit_notice_for_scope_until_at_unlocked(
    scope: Option<&str>,
    snoozed_until: DateTime<Utc>,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<CreditSummary>> {
    let mut records = read_local_trace_records_for_scope(scope)?;
    let Some(fingerprint) = trace_credit_notice_fingerprint(&records) else {
        return Ok(None);
    };
    let summary = trace_credit_summary(&records);
    for record in &mut records {
        if trace_record_noticeable(record) {
            record.credit_notice_state = TraceCreditNoticeState {
                last_presented_at: record
                    .credit_notice_state
                    .last_presented_at
                    .or(record.last_credit_notice_at)
                    .or(Some(now)),
                acknowledged_at: None,
                snoozed_until: Some(snoozed_until),
                fingerprint: Some(fingerprint.clone()),
            };
        }
    }
    write_local_trace_records_for_scope(scope, &records)?;
    Ok(Some(summary))
}

pub(crate) fn trace_credit_notice_due_for_records(
    records: &[NodeTraceSubmissionRecord],
    interval_hours: u32,
    now: DateTime<Utc>,
) -> Option<(CreditSummary, String)> {
    let fingerprint = trace_credit_notice_fingerprint(records)?;
    let noticeable = records
        .iter()
        .filter(|record| trace_record_noticeable(record))
        .collect::<Vec<_>>();
    if noticeable.is_empty() {
        return None;
    }

    let all_acknowledged = noticeable.iter().all(|record| {
        record.credit_notice_state.fingerprint.as_deref() == Some(fingerprint.as_str())
            && record.credit_notice_state.acknowledged_at.is_some()
    });
    if all_acknowledged {
        return None;
    }

    let all_snoozed = noticeable.iter().all(|record| {
        record.credit_notice_state.fingerprint.as_deref() == Some(fingerprint.as_str())
            && record
                .credit_notice_state
                .snoozed_until
                .is_some_and(|snoozed_until| snoozed_until > now)
    });
    if all_snoozed {
        return None;
    }

    let interval = chrono::Duration::hours(i64::from(interval_hours));
    let notice_due = noticeable.iter().any(|record| {
        if record.credit_notice_state.fingerprint.as_deref() != Some(fingerprint.as_str()) {
            return record
                .last_credit_notice_at
                .map(|last_notice| now.signed_duration_since(last_notice) >= interval)
                .unwrap_or(true);
        }
        if record
            .credit_notice_state
            .snoozed_until
            .is_some_and(|snoozed_until| snoozed_until <= now)
        {
            return true;
        }
        record
            .credit_notice_state
            .last_presented_at
            .or(record.last_credit_notice_at)
            .map(|last_notice| now.signed_duration_since(last_notice) >= interval)
            .unwrap_or(true)
    });

    if notice_due {
        Some((trace_credit_summary(records), fingerprint))
    } else {
        None
    }
}

pub(crate) fn trace_credit_notice_fingerprint(
    records: &[NodeTraceSubmissionRecord],
) -> Option<String> {
    let mut parts = Vec::new();
    for record in records
        .iter()
        .filter(|record| trace_record_noticeable(record))
    {
        let mut events = record
            .credit_events
            .iter()
            .map(|event| {
                // `event.kind.as_str()`, never `{:?}`. This fingerprint is
                // persisted in `submissions.json` and compared on every load to
                // decide whether an acknowledged or snoozed credit notice stays
                // suppressed — so deriving it from `Debug` meant a variant
                // rename resurfaced every user's dismissed notice (#7144). The record's own `status` two
                // lines below already used a stable `as_str()`; the event kind
                // simply had not.
                format!(
                    "{}:{}:{:.6}:{}",
                    event.event_id,
                    event.kind.as_str(),
                    event.points_delta,
                    event.created_at.timestamp_millis()
                )
            })
            .collect::<Vec<_>>();
        events.sort();
        parts.push(format!(
            "{}|{}|{}|{:.6}|{}|{}",
            record.submission_id,
            record.status.as_str(),
            record.server_status.as_deref().unwrap_or_default(),
            record.credit_points_pending,
            record
                .credit_points_final
                .map(|points| format!("{points:.6}"))
                .unwrap_or_default(),
            events.join(",")
        ));
    }
    if parts.is_empty() {
        return None;
    }
    parts.sort();
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update(b"\n");
    }
    Some(format!("sha256:{}", hex::encode(&hasher.finalize()[..16]))) // safety: slicing the fixed-size SHA-256 byte array.
}

#[cfg(test)]
pub(crate) fn trace_credit_notice_due_for_scope_at_unlocked(
    scope: Option<&str>,
    interval_hours: u32,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<CreditSummary>> {
    if interval_hours == 0 {
        return Ok(None);
    }

    let records = read_local_trace_records_for_scope(scope)?;
    Ok(
        trace_credit_notice_due_for_records(&records, interval_hours, now)
            .map(|(summary, _fingerprint)| summary),
    )
}
