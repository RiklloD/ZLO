//! Backend-to-backend thread move carrier (`HttpPeerLinkService::carry_thread`).
//!
//! The same walk the desktop app's carrier makes
//! (`ironclaw_product_contracts::thread_move`), run here instead: each part
//! is exported through this machine's own `ProductSurface`, posted to the
//! linked computer's `POST /api/peer/v1/thread-arrivals` over the peer link,
//! and once the target holds the whole thread the source is marked moved.
//! A send that stops after part 0 was served tells the source
//! ([`THREAD_MOVE_NOT_LANDED_PART`]) so the thread takes turns here again at
//! once, unless the target may hold it.
//!
//! The source keeps each send in its durable move journal
//! (`ironclaw_orchestrator::thread_moves`), so this carrier dying mid-way
//! never frees a thread the target may hold: once the last part was
//! exported the thread stays closed to new turns until `done` lands (here,
//! or on a later move, which the target answers "already here") or the
//! carrier says that it did not land. It says so only when it knows: the
//! last part was not posted, the target was never reached, or it refused.

use std::sync::Arc;

use chrono::Utc;
use ironclaw_host_api::ids::ActivityId;
use ironclaw_product_contracts::descriptors::ProductSurfaceCommandDescriptor;
use ironclaw_product_contracts::environment_access::PeerLinkAccess;
use ironclaw_product_contracts::peer::{
    PEER_THREAD_ARRIVALS_PATH, PeerLinkError, PeerLinkService, PeerLinkSummary,
};
use ironclaw_product_contracts::surface::{
    BoundProductSurface, ProductSurface, ProductSurfaceCaller, ProductSurfaceError,
    ProductSurfaceErrorCode,
};
use ironclaw_product_contracts::thread_move::{
    THREAD_MOVE_DONE_COMMAND, THREAD_MOVE_EXPORT_COMMAND, THREAD_MOVE_NOT_LANDED_PART,
    ThreadMoveDoneRequest, ThreadMoveExportPage, ThreadMoveExportRequest, ThreadMoveHeader,
    ThreadMoveImportRequest, ThreadMoveImportResponse,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::peer_client::{HttpPeerLinkService, PeerSendError};

/// Most parts one thread is read in (rows pages plus chunked files), as the
/// desktop carrier allows.
const MAX_PARTS: u32 = 2048;
/// Tries at marking the source moved once the target holds the thread.
const DONE_ATTEMPTS: u32 = 3;
/// Longest computer name or id accepted from a caller.
const MAX_ENVIRONMENT_CHARS: usize = 200;

/// One `ProductSurface` command on this machine, each call its own activity
/// (a repeated export part or a retried `done` must run again, not replay).
pub(crate) async fn invoke_local<T, O>(
    surface: &Arc<dyn ProductSurface>,
    caller: &ProductSurfaceCaller,
    command: ProductSurfaceCommandDescriptor<T, O>,
    input: T,
) -> Result<O, ProductSurfaceError>
where
    T: Serialize,
    O: DeserializeOwned,
{
    let bound = BoundProductSurface::new(Arc::clone(surface), caller.clone());
    command.invoke_on(&bound, input, ActivityId::new()).await
}

/// The orchestrator's correctable `{"ok": false, "message": …}` answer.
fn refusal(value: &Value) -> Option<String> {
    if value.get("ok").and_then(Value::as_bool) != Some(false) {
        return None;
    }
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    Some(
        text("message")
            .or_else(|| text("error").map(|code| code.replace('_', " ")))
            .unwrap_or_else(|| "refused".to_string()),
    )
}

fn decode<T: DeserializeOwned>(value: Value, what: &str) -> Result<T, PeerLinkError> {
    if let Some(message) = refusal(&value) {
        return Err(PeerLinkError::Refused(message));
    }
    serde_json::from_value(value).map_err(|error| {
        tracing::debug!(%error, what, "thread move: unreadable answer");
        PeerLinkError::Refused(format!("{what} sent an unreadable answer"))
    })
}

/// A local surface failure, logged, as a peer-link error.
fn local_failure(error: ProductSurfaceError) -> PeerLinkError {
    tracing::debug!(?error, "thread move: local product surface call failed");
    match error.code {
        ProductSurfaceErrorCode::NotFound => {
            PeerLinkError::Invalid("No such thread on this computer.".into())
        }
        ProductSurfaceErrorCode::Forbidden | ProductSurfaceErrorCode::Unauthenticated => {
            PeerLinkError::Refused("This thread cannot be moved by this caller.".into())
        }
        ProductSurfaceErrorCode::InvalidRequest => {
            PeerLinkError::Invalid("The thread id is not valid.".into())
        }
        ProductSurfaceErrorCode::Conflict | ProductSurfaceErrorCode::RateLimited => {
            PeerLinkError::Refused("This computer is busy with that thread; try again.".into())
        }
        _ => PeerLinkError::Unavailable,
    }
}

/// The linked computer `wanted` names: its id, or its label (any case).
/// Revoked and expired links are skipped; a label two links share is
/// refused rather than guessed.
fn resolve(links: Vec<PeerLinkSummary>, wanted: &str) -> Result<PeerLinkSummary, PeerLinkError> {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return Err(PeerLinkError::Invalid(
            "Name the computer to move the thread to.".into(),
        ));
    }
    if wanted.chars().count() > MAX_ENVIRONMENT_CHARS {
        return Err(PeerLinkError::Invalid(
            "That computer name is too long.".into(),
        ));
    }
    let now = Utc::now();
    let live: Vec<PeerLinkSummary> = links
        .into_iter()
        .filter(|link| !link.revoked && link.expires_at > now)
        .collect();
    if let Some(link) = live.iter().find(|link| link.environment_id == wanted) {
        return Ok(link.clone());
    }
    let mut named = live
        .into_iter()
        .filter(|link| link.label.eq_ignore_ascii_case(wanted));
    match (named.next(), named.next()) {
        (Some(link), None) => Ok(link),
        (Some(_), Some(_)) => Err(PeerLinkError::Invalid(format!(
            "More than one linked computer is called {wanted}; name it by its id."
        ))),
        (None, _) => Err(PeerLinkError::NotLinked(wanted.to_string())),
    }
}

/// Carry `thread_id` to the linked computer `environment` (id or label) and
/// mark it moved here. See the module docs.
pub(crate) async fn carry_thread(
    links: &HttpPeerLinkService,
    thread_id: &str,
    environment: &str,
) -> Result<Value, PeerLinkError> {
    let (surface, owner) = links.local().ok_or(PeerLinkError::Unavailable)?;
    let (local_id, local_label) = links.local_environment().await?;
    let target = resolve(links.links().await?, environment)?;
    if target.environment_id == local_id.as_str() {
        return Err(PeerLinkError::Invalid(
            "That is this computer; the thread is already here.".into(),
        ));
    }
    if target.access < PeerLinkAccess::Operate {
        return Err(PeerLinkError::Refused(format!(
            "The link to {} is read only; moving a thread there needs operate or full access.",
            target.label
        )));
    }
    let from = MoveSource {
        environment_id: local_id.as_str().to_string(),
        label: local_label,
    };
    let arrived = match send_parts(links, surface, owner, thread_id, &from, &target).await {
        Ok(arrived) => arrived,
        Err((error, free)) => {
            if free {
                not_landed(surface, owner, thread_id).await;
            }
            return Err(error);
        }
    };
    let done = ThreadMoveDoneRequest {
        thread_id: thread_id.to_string(),
        to_environment_id: target.environment_id.clone(),
        to_label: target.label.clone(),
        to_thread_id: arrived.thread_id.clone(),
    };
    match mark_done(surface, owner, done).await {
        Ok(()) => Ok(json!({
            "status": "moved",
            "remote_thread_id": arrived.thread_id,
            "to_environment_id": target.environment_id,
            "to_environment_label": target.label,
            "already_here": arrived.already_here,
            "notes": arrived.notes,
        })),
        // The target holds the thread; only the mark here is missing. Say
        // so rather than claim a finished move (sending again finishes it:
        // the target answers `already_here`). No abort: the journal keeps
        // the thread fenced here, as the target's copy is the live one.
        Err(error) => Ok(json!({
            "status": "moved_unconfirmed",
            "remote_thread_id": arrived.thread_id,
            "to_environment_id": target.environment_id,
            "to_environment_label": target.label,
            "warning": format!(
                "The thread landed on {}, but marking it moved here failed ({error}). \
                 It takes no new messages here meanwhile; move it again to finish.",
                target.label
            ),
        })),
    }
}

struct MoveSource {
    environment_id: String,
    label: String,
}

/// Every part, source to target. `Err` says whether the source is to be
/// freed: it holds the thread for this send (part 0 was served), and the
/// target does not have it.
async fn send_parts(
    links: &HttpPeerLinkService,
    surface: &Arc<dyn ProductSurface>,
    owner: &ProductSurfaceCaller,
    thread_id: &str,
    from: &MoveSource,
    target: &PeerLinkSummary,
) -> Result<ThreadMoveImportResponse, (PeerLinkError, bool)> {
    let mut part = 0;
    let mut header: Option<ThreadMoveHeader> = None;
    let mut first: Option<ThreadMoveImportResponse> = None;
    loop {
        let started = header.is_some();
        let request = ThreadMoveExportRequest {
            thread_id: thread_id.to_string(),
            part,
            to_environment_id: Some(target.environment_id.clone()),
        };
        let page = invoke_local(surface, owner, THREAD_MOVE_EXPORT_COMMAND, request)
            .await
            .map_err(|e| (local_failure(e), started))?;
        let page: ThreadMoveExportPage = decode(page, "this computer").map_err(|e| (e, started))?;
        if let Some(h) = page.header {
            header = Some(h);
        }
        // Part 0 was served: from here the source holds the thread.
        let header_now = header.clone().ok_or_else(|| {
            (
                PeerLinkError::Refused("The thread's first part had no header.".into()),
                true,
            )
        })?;
        let next = page.next_part;
        let import = ThreadMoveImportRequest {
            from_environment_id: from.environment_id.clone(),
            from_label: from.label.clone(),
            header: header_now,
            first_row: page.first_row,
            rows: page.rows,
            file: page.file,
            done: next.is_none(),
        };
        let is_final = import.done;
        let answer = links
            .send_json(
                &target.environment_id,
                PEER_THREAD_ARRIVALS_PATH,
                Some(&import),
            )
            .await
            .map_err(|error| match error {
                PeerSendError::NotFound(label) => (
                    PeerLinkError::Refused(format!(
                        "{label} needs an update before it can take threads."
                    )),
                    true,
                ),
                PeerSendError::NotTaken(error) => (error, true),
                PeerSendError::Other(error) => (error, !is_final),
            })?;
        let refused = refusal(&answer).is_some();
        let answer: ThreadMoveImportResponse =
            decode(answer, &target.label).map_err(|e| (e, refused || !is_final))?;
        let already_here = answer.already_here;
        let kept = first.get_or_insert_with(|| answer.clone());
        if answer.thread_id != kept.thread_id {
            return Err((
                PeerLinkError::Refused(format!(
                    "{} answered with a different thread part way through.",
                    target.label
                )),
                true,
            ));
        }
        match next {
            _ if already_here => break,
            None => break,
            Some(n) if n < MAX_PARTS => part = n,
            Some(_) => {
                return Err((
                    PeerLinkError::Refused("This thread has too many parts to move.".into()),
                    true,
                ));
            }
        }
    }
    first.ok_or_else(|| (PeerLinkError::Refused("Nothing was carried.".into()), true))
}

/// Let the source take turns again: the target does not have the thread
/// (best effort: a send whose last part never left also lapses).
async fn not_landed(
    surface: &Arc<dyn ProductSurface>,
    owner: &ProductSurfaceCaller,
    thread_id: &str,
) {
    let request = ThreadMoveExportRequest {
        thread_id: thread_id.to_string(),
        part: THREAD_MOVE_NOT_LANDED_PART,
        to_environment_id: None,
    };
    if let Err(error) = invoke_local(surface, owner, THREAD_MOVE_EXPORT_COMMAND, request).await {
        tracing::debug!(
            ?error,
            "thread move: the source was not told it did not land"
        );
    }
}

/// Mark the source moved, retrying a transient failure.
async fn mark_done(
    surface: &Arc<dyn ProductSurface>,
    owner: &ProductSurfaceCaller,
    request: ThreadMoveDoneRequest,
) -> Result<(), PeerLinkError> {
    let mut last = PeerLinkError::Unavailable;
    for attempt in 0..DONE_ATTEMPTS {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(200 * u64::from(attempt))).await;
        }
        match invoke_local(surface, owner, THREAD_MOVE_DONE_COMMAND, request.clone()).await {
            Ok(answer) => match refusal(&answer) {
                None => return Ok(()),
                // A refusal is the orchestrator's answer, not a hiccup.
                Some(message) => return Err(PeerLinkError::Refused(message)),
            },
            Err(error) => {
                let retry = error.retryable
                    || matches!(
                        error.code,
                        ProductSurfaceErrorCode::Unavailable
                            | ProductSurfaceErrorCode::Internal
                            | ProductSurfaceErrorCode::RateLimited
                    );
                last = local_failure(error);
                if !retry {
                    break;
                }
            }
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(id: &str, label: &str, revoked: bool, days: i64) -> PeerLinkSummary {
        PeerLinkSummary {
            environment_id: id.into(),
            label: label.into(),
            urls: Vec::new(),
            access: PeerLinkAccess::Full,
            linked_at: Utc::now(),
            expires_at: Utc::now() + chrono::Duration::days(days),
            preference: Default::default(),
            revoked,
            device: Default::default(),
        }
    }

    #[test]
    fn a_computer_is_named_by_id_or_label_and_ambiguity_is_refused() {
        let links = vec![
            link("env-a", "Fedora", false, 30),
            link("env-b", "Mac", false, 30),
            link("env-c", "mac", false, 30),
            link("env-d", "Old", true, 30),
            link("env-e", "Gone", false, -1),
        ];
        assert_eq!(resolve(links.clone(), "env-b").unwrap().label, "Mac");
        assert_eq!(
            resolve(links.clone(), " fedora ").unwrap().environment_id,
            "env-a"
        );
        assert!(matches!(
            resolve(links.clone(), "MAC"),
            Err(PeerLinkError::Invalid(_))
        ));
        assert!(matches!(
            resolve(links.clone(), "old"),
            Err(PeerLinkError::NotLinked(_))
        ));
        assert!(matches!(
            resolve(links.clone(), "gone"),
            Err(PeerLinkError::NotLinked(_))
        ));
        assert!(matches!(
            resolve(links, " "),
            Err(PeerLinkError::Invalid(_))
        ));
    }

    #[test]
    fn an_orchestrator_refusal_reads_as_its_message() {
        let value = json!({"ok": false, "error": "thread_running", "message": "Still working."});
        assert_eq!(refusal(&value).as_deref(), Some("Still working."));
        assert_eq!(refusal(&json!({"ok": true})), None);
        assert_eq!(refusal(&json!({"thread_id": "t"})), None);
    }
}
