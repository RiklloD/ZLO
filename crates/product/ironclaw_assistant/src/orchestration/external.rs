//! Wire answers for threads that run off IronClaw's loop (a profile bound to
//! a CLI runtime). Their transcript lives in the runtime's own session, so
//! the submit, cancel and timeline routes are answered from the engine in
//! the shapes the gateway already serves. A running CLI turn streams from
//! the [`CliBridge`]: reply text, approval gates and run status as the same
//! projection items IronClaw's own turns produce, and the gate route answers
//! its pending tool calls.
//!
//! The live frames are ephemeral by design: the CLI child dies with the
//! backend, so a reconnect gets the running turn's snapshot and the durable
//! record is the CLI's own session journal (the timeline).

use std::sync::Arc;

use ironclaw_cli_providers::bridge::{
    CliBridge, GateAnswer, GateView, LiveEvent, QuestionView, ToolState, ToolView,
};
use ironclaw_extension_contracts::external::ExternalConversationRef;
use ironclaw_host_api::agent_plan::{AgentPlan, QuestionAnswer};
use ironclaw_host_api::ids::{CapabilityId, InvocationId, ThreadId};
use ironclaw_host_api::product_adapter::{AdapterInstallationId, ProductAdapterId};
use ironclaw_host_api::turn::{
    AcceptedMessageRef, EventCursor, ReplyTargetBindingRef, TurnRunId, TurnStatus,
};
use ironclaw_orchestrator::model::SteerState;
use ironclaw_orchestrator::model::ThreadRecord;
use ironclaw_orchestrator::profile_runtime::UserTurn;
use ironclaw_orchestrator::runtime::{HistoryMessage, HistoryRole};
use ironclaw_orchestrator::steers::{STEER_UNCONFIRMED_TITLE, SteerRecord};
use ironclaw_product_contracts::outbound::CliDetailKind;
use ironclaw_product_contracts::outbound::{
    CapabilityActivityStatusView, CapabilityActivityView, CapabilityActivityViewInput,
    PROJECTION_TEXT_MAX_BYTES, ProductGateKind, ProductOutboundEnvelope, ProductOutboundPayload,
    ProductOutboundTarget, ProductProjectionItem, ProductProjectionState, ProjectionCursor,
};
use ironclaw_product_contracts::product_wire::{
    RebornCancelRunResponse, RebornResolveGateResponse, RebornResumeGateResponse,
    RebornSubmitDelivery, RebornSubmitTurnResponse, RebornTimelineSteerMark,
};
use ironclaw_product_contracts::surface::{
    ProductSurfaceError, ProductSurfaceEventSubscription, ProductSurfaceQueryPage,
    ProductSurfaceStreamResponse, ProductSurfaceValidationCode,
};
use ironclaw_threads::{SessionThreadRecord, ThreadScope as SessionThreadScope};
use serde_json::{Value, json};

use crate::reborn_services::RebornTimelineResponse;
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;

const LIVE_ADAPTER_ID: &str = "webui_v2";
const LIVE_INSTALLATION_ID: &str = "webui_v2.local";
const LIVE_SUBSCRIPTION_DEPTH: usize = 64;

/// Runtime run ids are UUIDs for the Claude CLI; anything else maps to a
/// stable UUID so the wire type holds.
fn run_id(raw: Option<&str>) -> TurnRunId {
    match raw {
        Some(raw) => TurnRunId::parse(raw).unwrap_or_else(|_| {
            TurnRunId::from_uuid(Uuid::new_v5(&Uuid::NAMESPACE_OID, raw.as_bytes()))
        }),
        None => TurnRunId::new(),
    }
}

pub(super) fn submit_response(
    thread: &ThreadId,
    turn: UserTurn,
) -> Option<RebornSubmitTurnResponse> {
    let accepted = AcceptedMessageRef::new(format!("external:{}", Uuid::new_v4())).ok()?;
    let started = |raw: Option<String>, delivery| {
        let run = run_id(raw.as_deref());
        RebornSubmitTurnResponse::Submitted {
            thread_id: thread.clone(),
            accepted_message_ref: accepted.clone(),
            turn_id: run.to_string(),
            run_id: run,
            status: TurnStatus::Running,
            resolved_run_profile_id: "external".to_string(),
            resolved_run_profile_version: 1,
            event_cursor: EventCursor(0),
            delivery: Some(delivery),
        }
    };
    Some(match turn {
        UserTurn::Started { run_id: raw } => started(raw, RebornSubmitDelivery::Started),
        UserTurn::Restarted { run_id: raw } => started(raw, RebornSubmitDelivery::Restarted),
        UserTurn::Steered {
            active_run_id,
            steer_id,
            waiting_for_turn,
            queued_id,
        } => RebornSubmitTurnResponse::DeferredBusy {
            thread_id: thread.clone(),
            accepted_message_ref: accepted,
            active_run_id: run_id(active_run_id.as_deref()),
            status: TurnStatus::Running,
            event_cursor: EventCursor(0),
            notice: if waiting_for_turn {
                "Sent to the running turn; it takes it as soon as it is ready."
            } else {
                "Sent to the running turn; the agent reads it at its next step."
            }
            .to_string(),
            delivery: Some(RebornSubmitDelivery::Steered),
            steer_id: steer_id.map(|id| id.as_str().to_string()),
            queued_id: queued_id.map(|id| id.as_str().to_string()),
            waiting_for_turn,
        },
        UserTurn::Queued {
            active_run_id,
            steerable,
            queued_id,
        } => RebornSubmitTurnResponse::DeferredBusy {
            thread_id: thread.clone(),
            accepted_message_ref: accepted,
            active_run_id: run_id(active_run_id.as_deref()),
            status: TurnStatus::Running,
            event_cursor: EventCursor(0),
            notice: if steerable {
                "Queued: it runs when the current turn ends."
            } else {
                "Queued: this engine can't steer mid-turn; it runs when the current turn ends."
            }
            .to_string(),
            delivery: Some(RebornSubmitDelivery::Queued),
            steer_id: None,
            queued_id: Some(queued_id.as_str().to_string()),
            waiting_for_turn: false,
        },
    })
}

pub(super) fn cancel_response(raw_run: &str) -> RebornCancelRunResponse {
    RebornCancelRunResponse {
        run_id: run_id(Some(raw_run)),
        status: TurnStatus::CancelRequested,
        event_cursor: EventCursor(0),
        already_terminal: false,
    }
}

/// The timeline envelope of a CLI thread the orchestrator created itself (a
/// fork or a delegated child), which the session thread store never saw:
/// the thread header from the orchestrator's record, messages filled in by
/// the caller. Falls back to `caller_agent_id` when the stored thread scope
/// predates `agent_id`. `None` only when neither carries an agent id.
pub(super) fn bare_timeline(
    thread: &ThreadRecord,
    caller_agent_id: Option<&ironclaw_host_api::ids::AgentId>,
) -> Option<ProductSurfaceQueryPage> {
    let scope = &thread.scope;
    let agent_id = scope
        .agent_id
        .clone()
        .or_else(|| caller_agent_id.cloned())?;
    let at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis;
    let header = RebornTimelineResponse {
        thread: SessionThreadRecord {
            scope: SessionThreadScope {
                tenant_id: scope.tenant_id.clone(),
                agent_id,
                project_id: scope.project_id.clone(),
                owner_user_id: Some(scope.user_id.clone()),
                mission_id: None,
            },
            thread_id: thread.thread_id.clone(),
            created_by_actor_id: scope.user_id.as_str().to_string(),
            title: thread.title.clone(),
            metadata_json: None,
            goal: None,
            created_at: at(thread.created_at),
            updated_at: at(thread.updated_at),
        },
        messages: Vec::new(),
        summary_artifacts: Vec::new(),
        next_cursor: None,
        steer_marks: Vec::new(),
    };
    Some(ProductSurfaceQueryPage {
        // silent-ok: a struct of ids, strings and timestamps always serializes.
        items: vec![serde_json::to_value(header).ok()?],
        next_cursor: None,
    })
}

/// One row a CLI thread's timeline renders: a run's text is cut into rows
/// at its tool calls, exactly like the live segments it streamed as (text
/// blocks with no call between them join with a blank line), so clients
/// fold the run's commentary and show its last row as the answer;
/// tool-call-only steps and hidden rows are dropped. Ids are stable per position so a reload does not
/// re-key the transcript. History search ingests exactly these rows, so a
/// hit navigates to the row's id.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TimelineRow {
    pub(crate) message_id: Uuid,
    /// Position of the first message of the row in `history`.
    pub(crate) index: usize,
    pub(crate) kind: &'static str,
    pub(crate) text: String,
    pub(crate) run_id: Option<String>,
    pub(crate) at: Option<i64>,
    /// The engine's steer id when the runtime journaled this row as one.
    pub(crate) steer_id: Option<String>,
    /// Assistant text the run moved on from: a later assistant row of the
    /// same run follows it. Clients subdue it and fold
    /// it into the turn's work; only the run's last row reads as the answer.
    pub(crate) commentary: bool,
}

/// The id a timeline row gets: stable for its position in the history.
pub(crate) fn timeline_message_id(thread: &ThreadId, index: usize) -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{thread}:{index}").as_bytes())
}

/// A stitched timeline re-keys a segment's row ids so they stay unique
/// across segments (`stitched::timeline`).
pub(crate) fn segment_message_id(thread: &ThreadId, segment: usize, base: Uuid) -> Uuid {
    // The base id is keyed in its JSON form, quotes included.
    Uuid::new_v5(
        &Uuid::NAMESPACE_OID,
        format!("{thread}:{segment}:\"{base}\"").as_bytes(),
    )
}

pub(crate) fn timeline_rows(thread: &ThreadId, history: &[HistoryMessage]) -> Vec<TimelineRow> {
    let mut rows: Vec<TimelineRow> = Vec::new();
    // Whether a tool call came since the last row: text after it starts a
    // new row, as the live stream starts a new segment at each call.
    let mut cut = true;
    for (i, m) in history.iter().enumerate().filter(|(_, m)| !m.hidden) {
        let kind = match m.role {
            HistoryRole::User => "user",
            HistoryRole::Assistant => "assistant",
            HistoryRole::System => "system",
            HistoryRole::Tool => {
                cut = true;
                continue;
            }
        };
        // Text blocks with no call between them are one live segment, so
        // they are one row too, joined the way the segment joins them.
        if kind == "assistant"
            && !cut
            && !m.text.is_empty()
            && m.run_id.is_some()
            && let Some(last) = rows.last_mut()
            && last.kind == "assistant"
            && last.run_id.as_deref() == m.run_id.as_deref()
        {
            last.text = format!("{}\n\n{}", last.text, m.text);
            cut = !m.tool_calls.is_empty();
            continue;
        }
        if kind == "assistant" && m.text.is_empty() {
            cut |= !m.tool_calls.is_empty();
            continue; // a tool-call-only step; its text, if any, follows
        }
        cut = kind != "assistant" || !m.tool_calls.is_empty();
        rows.push(TimelineRow {
            message_id: timeline_message_id(thread, i),
            index: i,
            kind,
            text: m.text.clone(),
            run_id: m.run_id.clone(),
            at: m.at,
            steer_id: m.steer_id.clone(),
            commentary: false,
        });
    }
    mark_commentary(&mut rows);
    rows
}

/// Flag assistant rows the run moved on from (see [`TimelineRow::commentary`]):
/// every assistant row of a run but its last. The last is the answer even
/// when calls ride on it (Codex and Muse journal the final answer with the
/// turn's aggregate tool calls) or the run ended on a call, so a message's
/// own calls never decide it.
fn mark_commentary(rows: &mut [TimelineRow]) {
    let mut answered: std::collections::HashSet<String> = std::collections::HashSet::new();
    for row in rows.iter_mut().rev() {
        if row.kind != "assistant" {
            continue;
        }
        let Some(run) = row.run_id.clone() else {
            continue;
        };
        row.commentary = !answered.insert(run);
    }
}

/// Every timeline row of a CLI history, oldest first, as timeline items.
pub(super) fn timeline_values(thread: &ThreadId, history: &[HistoryMessage]) -> Vec<Value> {
    timeline_rows(thread, history)
        .into_iter()
        .map(|row| {
            let commentary = row.commentary;
            let mut value = json!({
                "message_id": row.message_id,
                "thread_id": thread.as_str(),
                "sequence": row.index as u64 + 1,
                "kind": row.kind,
                "status": "finalized",
                "actor_id": null,
                "source_binding_id": null,
                "reply_target_binding_id": null,
                "turn_id": row.run_id,
                "turn_run_id": row.run_id,
                "content": row.text,
                "redaction_ref": null,
                "steer_id": row.steer_id,
                // When the runtime recorded it: clients order steers and
                // measure the work after one ("Continued for").
                "created_at": row
                    .at
                    .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
                    .map(|at| at.to_rfc3339()),
            });
            // Omitted when false so older clients and fixtures see no change.
            if commentary {
                value["commentary"] = Value::Bool(true);
            }
            value
        })
        .collect()
}

/// Mark a CLI timeline's steers from the engine's ledger (t3code's marker):
/// a user row that is a steer gets `steer` (`{id, state,
/// waiting_to_be_read}`: "Steer · waiting to be read" until the agent
/// reads it), and the last row of a run whose steers a Stop left unread
/// gets `steer_notices` ("Steer delivery not confirmed", with the text).
/// Rows are annotated in place, so row positions and cursors never shift.
pub(super) fn annotate_steers(rows: &mut [Value], steers: &[SteerRecord]) {
    let mut used = vec![false; steers.len()];
    let mut opened: std::collections::HashSet<String> = std::collections::HashSet::new();
    for row in rows.iter_mut().filter(|r| r["kind"] == "user") {
        let run = row["turn_run_id"].as_str().map(str::to_string);
        // The first user row of a run is its prompt, never a steer.
        let opening = run.as_ref().is_some_and(|r| opened.insert(r.clone()));
        let found = match row["steer_id"].as_str() {
            // The runtime journaled the steer under the engine's id.
            Some(id) => steers.iter().position(|s| s.id.as_str() == id),
            None if opening => None,
            None => {
                let content = row["content"].as_str().unwrap_or_default().trim();
                steers.iter().enumerate().position(|(i, steer)| {
                    !used[i]
                        && steer.state != SteerState::Unconfirmed
                        && steer.text.trim() == content
                        && (run.is_none() || steer.run_id.is_none() || run == steer.run_id)
                })
            }
        };
        if let Some(i) = found {
            used[i] = true;
            let steer = &steers[i];
            row["steer"] = json!({
                "id": steer.id.as_str(),
                "state": steer.state.as_str(),
                "waiting_to_be_read": steer.waiting_to_be_read(),
            });
        }
    }
    for steer in steers.iter().filter(|s| s.state == SteerState::Unconfirmed) {
        let at = rows
            .iter()
            .rposition(|r| {
                steer.run_id.is_some() && r["turn_run_id"].as_str() == steer.run_id.as_deref()
            })
            .or_else(|| rows.len().checked_sub(1));
        let Some(at) = at else { continue };
        let notice = json!({
            "steer_id": steer.id.as_str(),
            "title": STEER_UNCONFIRMED_TITLE,
            // What was typed, for a resend: not the context ZLO expanded.
            "text": steer.typed_text(),
            "content": steer.unconfirmed_notice(),
        });
        match rows[at]["steer_notices"].as_array_mut() {
            Some(list) => list.push(notice),
            None => rows[at]["steer_notices"] = json!([notice]),
        }
    }
}

/// The page's steer annotations as the timeline's typed `steer_marks`
/// (the message records themselves carry no steer fields).
pub(super) fn steer_marks(page: &[Value]) -> Value {
    let marks: Vec<RebornTimelineSteerMark> = page
        .iter()
        .filter(|row| row.get("steer").is_some() || row.get("steer_notices").is_some())
        .filter_map(|row| {
            Some(RebornTimelineSteerMark {
                message_id: row["message_id"].as_str()?.to_string(),
                steer: row
                    .get("steer")
                    .and_then(|v| serde_json::from_value(v.clone()).ok()),
                notices: row
                    .get("steer_notices")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default(), // silent-ok: built just above from typed values
            })
        })
        .collect();
    serde_json::to_value(marks).unwrap_or_else(|_| Value::Array(Vec::new())) // silent-ok: plain strings and bools
}

/// Cursor of a CLI timeline page: the position (in all rows, oldest first)
/// the page ends before.
const CLI_CURSOR_PREFIX: &str = "cli:";

/// The page of `rows` ending before `cursor` (the newest page without one),
/// at most `limit` rows, and the cursor of the next older page.
pub(super) fn page_rows(
    rows: Vec<Value>,
    limit: usize,
    cursor: Option<&str>,
) -> (Vec<Value>, Option<String>) {
    let end = cursor
        .and_then(|c| c.strip_prefix(CLI_CURSOR_PREFIX))
        .and_then(|n| n.parse::<usize>().ok())
        .map_or(rows.len(), |n| n.min(rows.len()));
    let start = end.saturating_sub(limit.max(1));
    let next = (start > 0).then(|| format!("{CLI_CURSOR_PREFIX}{start}"));
    let page = rows.into_iter().skip(start).take(end - start).collect();
    (page, next)
}

/// How the person resolved a CLI gate.
pub(super) enum CliGateAnswer {
    /// An approval gate: approved, or declined with optional feedback ("no,
    /// do X instead").
    Approval(GateAnswer),
    /// A question gate: the answers, or `None` when dismissed.
    Question(Option<QuestionAnswer>),
}

/// `gate.resolve` on a CLI thread: answer the pending tool call or
/// question. "Always" is not offered (it would be an allow rule) and counts
/// as once. A decline may carry the person's feedback. An answer that does
/// not fit its form is refused and the question stays open.
pub(super) fn resolve_gate(
    bridge: &CliBridge,
    thread: &ThreadId,
    run: &str,
    gate_ref: &str,
    answer: CliGateAnswer,
) -> Result<RebornResolveGateResponse, ProductSurfaceError> {
    let resolved = match answer {
        CliGateAnswer::Approval(answer) => bridge.resolve_gate(thread, gate_ref, answer),
        CliGateAnswer::Question(answer) => bridge
            .answer_question(thread, gate_ref, answer)
            .map_err(|error| {
                tracing::debug!(%error, "cli question answer refused");
                ProductSurfaceError::validation(
                    "answer",
                    ProductSurfaceValidationCode::InvalidValue,
                )
            })?,
    };
    if !resolved {
        return Err(ProductSurfaceError::not_found());
    }
    Ok(RebornResolveGateResponse::Resumed(
        RebornResumeGateResponse {
            run_id: run_id(Some(run)),
            status: TurnStatus::Running,
            event_cursor: EventCursor(0),
        },
    ))
}

/// The thread's live stream: the running turn's snapshot now, then every
/// change while the subscription is held.
pub(super) fn live_stream(
    bridge: Arc<CliBridge>,
    thread: ThreadId,
) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
    // Subscribe before the snapshot so nothing falls between the two. What
    // was queued before the snapshot may be older than it: the watermark
    // keeps such a body from replacing the snapshot's newer one.
    let mut events = bridge.subscribe();
    let mut shown = LiveWatermark::default();
    let initial = snapshot_events_marked(&bridge, &thread, &mut shown);
    let (tx, rx) = mpsc::channel(LIVE_SUBSCRIPTION_DEPTH);
    tokio::spawn(async move {
        loop {
            let frames = match events.recv().await {
                Ok(event) if event.thread() == &thread => {
                    if !shown.admits(&event) {
                        continue;
                    }
                    items_for(&event)
                        .and_then(|items| envelope(&thread, items))
                        .into_iter()
                        .collect()
                }
                Ok(_) => continue,
                // Fell behind: a fresh snapshot replaces what was missed.
                // The snapshot adds to what was noted: an older frame of a
                // run that ended among the missed events may still be queued.
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    snapshot_events_marked(&bridge, &thread, &mut shown)
                }
                Err(broadcast::error::RecvError::Closed) => return,
            };
            if frames.is_empty() {
                continue;
            }
            let response = ProductSurfaceStreamResponse {
                next_cursor: None,
                events: frames,
                subscription: None,
            };
            if tx.send(Ok(response)).await.is_err() {
                return; // the stream closed
            }
        }
    });
    Ok(ProductSurfaceStreamResponse {
        events: initial,
        next_cursor: None,
        subscription: Some(ProductSurfaceEventSubscription::new(rx)),
    })
}

/// The longest text and thinking body one subscriber has been sent, per
/// run, segment and kind. A live body only grows within its segment, so a
/// shorter one is older than what the subscriber has: it was queued on the
/// subscription before the snapshot that showed its newer form.
///
/// It is kept across a lag (the recovery snapshot only adds to it): a run
/// that ended among the missed events may still have an older frame in the
/// broadcast buffer. Runs leave on their end, and beyond
/// [`WATERMARK_RUNS`] the oldest goes, so missed ends cannot grow it.
#[derive(Default)]
struct LiveWatermark {
    longest: std::collections::HashMap<(String, u32, bool), usize>,
    /// Runs noted, oldest first.
    runs: std::collections::VecDeque<String>,
}

/// Runs a subscriber's watermark remembers.
const WATERMARK_RUNS: usize = 8;

impl LiveWatermark {
    fn see(&mut self, run_id: &str, segment: u32, is_text: bool, len: usize) -> bool {
        if !self.runs.iter().any(|r| r == run_id) {
            self.runs.push_back(run_id.to_string());
            while self.runs.len() > WATERMARK_RUNS {
                if let Some(old) = self.runs.pop_front() {
                    self.forget(&old);
                }
            }
        }
        let longest = self
            .longest
            .entry((run_id.to_string(), segment, is_text))
            .or_default();
        if len < *longest {
            return false;
        }
        *longest = len;
        true
    }

    /// Whether `event` may go to the subscriber; text and thinking count.
    fn admits(&mut self, event: &LiveEvent) -> bool {
        match event {
            LiveEvent::Text {
                run_id,
                segment,
                body,
                ..
            } => self.see(run_id, *segment, true, body.len()),
            LiveEvent::Thinking {
                run_id,
                segment,
                body,
                ..
            } => self.see(run_id, *segment, false, body.len()),
            // A turn's end: its bodies are settled, and the next run starts fresh.
            LiveEvent::Ended { run_id, .. } => {
                self.runs.retain(|r| r != run_id);
                self.forget(run_id);
                true
            }
            _ => true,
        }
    }

    fn forget(&mut self, run_id: &str) {
        self.longest.retain(|(run, ..), _| run != run_id);
    }
}

/// [`snapshot_events`], noting in `shown` the bodies it actually sends (a
/// body over the projection cap, or a snapshot that does not encode, sends
/// none, and a shorter body still queued must then go through).
fn snapshot_events_marked(
    bridge: &CliBridge,
    thread: &ThreadId,
    shown: &mut LiveWatermark,
) -> Vec<Value> {
    let mut sent = Vec::new();
    let frames = snapshot_events_of(bridge, thread, bridge.snapshot(thread), &mut sent);
    if !frames.is_empty() {
        for (run, segment, is_text, len) in sent {
            shown.see(&run, segment, is_text, len);
        }
    }
    frames
}

#[cfg(test)]
fn snapshot_events(bridge: &CliBridge, thread: &ThreadId) -> Vec<Value> {
    snapshot_events_of(bridge, thread, bridge.snapshot(thread), &mut Vec::new())
}

/// A text (`true`) or thinking body a snapshot carries: its run, segment
/// and length.
type SentBody = (String, u32, bool, usize);

fn snapshot_events_of(
    bridge: &CliBridge,
    thread: &ThreadId,
    snap: Option<ironclaw_cli_providers::bridge::LiveSnapshot>,
    sent: &mut Vec<SentBody>,
) -> Vec<Value> {
    let Some(snap) = snap else {
        // No turn runs: the thread's last plan still shows.
        let plan = bridge
            .plan_of(thread)
            .and_then(|(seq, run, plan)| plan_item(thread, &run, seq, &plan));
        return plan
            .and_then(|item| envelope(thread, vec![item]))
            .into_iter()
            .collect();
    };
    let Ok(run) = TurnRunId::parse(&snap.run_id) else {
        return Vec::new();
    };
    let mut items = vec![run_status(run, "running")];
    // Segments and calls interleave as they happened: a call follows the
    // segment that led to it.
    for seg in &snap.segments {
        let bodies = [
            (
                false,
                thinking_item(thread, &snap.run_id, seg.segment, &seg.thinking),
                &seg.thinking,
            ),
            (
                true,
                text_item(thread, &snap.run_id, seg.segment, &seg.text),
                &seg.text,
            ),
        ];
        for (is_text, item, body) in bodies {
            if let Some(item) = item {
                sent.push((snap.run_id.clone(), seg.segment, is_text, body.len()));
                items.push(item);
            }
        }
    }
    items.extend(snap.tools.iter().filter_map(|t| tool_item(thread, t)));
    items.extend(
        snap.outputs
            .iter()
            .filter_map(|o| output_item(&snap.run_id, &o.invocation, &o.tail, o.truncated)),
    );
    if let Some((diff, truncated)) = &snap.diff {
        items.extend(detail_item(
            &snap.run_id,
            CliDetailKind::TurnDiff,
            diff,
            *truncated,
        ));
    }
    if let Some(review) = &snap.review {
        items.extend(detail_item(
            &snap.run_id,
            CliDetailKind::Review,
            review,
            false,
        ));
    }
    items.extend(snap.gates.iter().filter_map(gate_item));
    items.extend(
        snap.plan
            .as_ref()
            .and_then(|(seq, plan)| plan_item(thread, &snap.run_id, *seq, plan)),
    );
    items.extend(
        snap.questions
            .iter()
            .filter_map(|q| question_item(q, false)),
    );
    envelope(thread, items).into_iter().collect()
}

fn items_for(event: &LiveEvent) -> Option<Vec<ProductProjectionItem>> {
    Some(match event {
        LiveEvent::Started { run_id, .. } | LiveEvent::GateClosed { run_id, .. } => {
            // A later status closes an answered gate in the client.
            vec![run_status(TurnRunId::parse(run_id).ok()?, "running")]
        }
        LiveEvent::Text {
            thread,
            run_id,
            segment,
            body,
        } => vec![text_item(thread, run_id, *segment, body)?],
        LiveEvent::Thinking {
            thread,
            run_id,
            segment,
            body,
        } => vec![thinking_item(thread, run_id, *segment, body)?],
        LiveEvent::Tool { thread, tool } => vec![tool_item(thread, tool)?],
        LiveEvent::GateOpened { gate, .. } => vec![gate_item(gate)?],
        LiveEvent::Plan {
            thread,
            run_id,
            seq,
            plan,
        } => vec![plan_item(thread, run_id, *seq, plan)?],
        LiveEvent::QuestionOpened { question, .. } => vec![question_item(question, false)?],
        // Closes this form only: no run status, which would read as every
        // older gate of the run having moved on.
        LiveEvent::QuestionClosed { question, .. } => vec![question_item(question, true)?],
        LiveEvent::Ended { run_id, status, .. } => {
            let status = match *status {
                "completed" | "cancelled" => *status,
                _ => "failed",
            };
            vec![run_status(TurnRunId::parse(run_id).ok()?, status)]
        }
        LiveEvent::ToolOutput {
            run_id,
            invocation,
            tail,
            truncated,
            ..
        } => vec![output_item(run_id, invocation, tail, *truncated)?],
        LiveEvent::TurnDiff {
            run_id,
            diff,
            truncated,
            ..
        } => vec![detail_item(
            run_id,
            CliDetailKind::TurnDiff,
            diff,
            *truncated,
        )?],
        LiveEvent::Review { run_id, text, .. } => {
            vec![detail_item(run_id, CliDetailKind::Review, text, false)?]
        }
    })
}

/// A tool row's output tail, keyed by its invocation so each frame
/// replaces the last.
fn output_item(
    run_id: &str,
    invocation: &str,
    tail: &str,
    truncated: bool,
) -> Option<ProductProjectionItem> {
    let (body, cut) = bounded(tail);
    Some(ProductProjectionItem::CliDetail {
        id: format!("output:{invocation}"),
        run_id: Some(TurnRunId::parse(run_id).ok()?),
        kind: CliDetailKind::ToolOutput,
        invocation_id: Some(InvocationId::parse(invocation).ok()?),
        body,
        truncated: truncated || cut,
    })
}

/// The run's diff or review, one item per run and kind.
fn detail_item(
    run_id: &str,
    kind: CliDetailKind,
    body: &str,
    truncated: bool,
) -> Option<ProductProjectionItem> {
    if body.is_empty() {
        return None;
    }
    let (body, cut) = bounded(body);
    let tag = match kind {
        CliDetailKind::ToolOutput => "output",
        CliDetailKind::TurnDiff => "diff",
        CliDetailKind::Review => "review",
    };
    Some(ProductProjectionItem::CliDetail {
        id: format!("{tag}:{run_id}"),
        run_id: Some(TurnRunId::parse(run_id).ok()?),
        kind,
        invocation_id: None,
        body,
        truncated: truncated || cut,
    })
}

/// A body within the projection's text bound, cut at a char boundary.
fn bounded(body: &str) -> (String, bool) {
    if body.len() <= PROJECTION_TEXT_MAX_BYTES {
        return (body.to_string(), false);
    }
    let mut at = PROJECTION_TEXT_MAX_BYTES;
    while !body.is_char_boundary(at) {
        at -= 1;
    }
    (body[..at].to_string(), true)
}

fn run_status(run_id: TurnRunId, status: &str) -> ProductProjectionItem {
    ProductProjectionItem::RunStatus {
        run_id,
        status: status.to_string(),
        failure_category: None,
        failure_summary: None,
        retryable: None,
    }
}

/// The streamed reply. Past the projection's text bound the bubble stops
/// growing; the durable reply replaces it when the turn ends.
fn text_item(
    thread: &ThreadId,
    run_id: &str,
    segment: u32,
    body: &str,
) -> Option<ProductProjectionItem> {
    if body.is_empty() || body.len() > PROJECTION_TEXT_MAX_BYTES {
        return None;
    }
    Some(ProductProjectionItem::Text {
        id: format!("text:{run_id}:cli:{thread}:{segment}"),
        run_id: Some(TurnRunId::parse(run_id).ok()?),
        body: body.to_string(),
        finalized: false,
        narration: false,
    })
}

/// The streamed thinking, bounded like the reply.
fn thinking_item(
    thread: &ThreadId,
    run_id: &str,
    segment: u32,
    body: &str,
) -> Option<ProductProjectionItem> {
    let body = thinking_display(body);
    if body.is_empty() || body.len() > PROJECTION_TEXT_MAX_BYTES {
        return None;
    }
    Some(ProductProjectionItem::Thinking {
        id: format!("thinking:{run_id}:cli:{thread}:{segment}"),
        run_id: Some(TurnRunId::parse(run_id).ok()?),
        body,
    })
}

/// A CLI thought as the person may see it. A summary can repeat a
/// credential the agent read, so known formats and labelled values
/// (`token=…`, `password: …`) are redacted. The body is the whole thought so
/// far; its last word shows once whitespace or closing punctuation ends it,
/// so a credential still arriving is never sent half-formed, before the
/// redactor can recognise it.
fn thinking_display(body: &str) -> String {
    let finished = body.chars().next_back().is_some_and(|c| {
        c.is_whitespace() || matches!(c, '.' | '!' | '?' | ',' | ';' | ')' | ']' | '"' | '\'')
    });
    let shown = if finished {
        body
    } else {
        let cut = body
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(i, c)| i + c.len_utf8());
        // `cut` ends a whitespace char found by `char_indices`: a boundary.
        body.get(..cut).unwrap_or_default()
    };
    ironclaw_safety::redact_model_input_text(shown).into_text()
}

/// A CLI tool call as an activity row: `cli.<tool>` (`cli.bash`,
/// `cli.mcp.server.tool`), its subject as the input summary.
fn tool_item(thread: &ThreadId, tool: &ToolView) -> Option<ProductProjectionItem> {
    let status = match tool.state {
        ToolState::Running => CapabilityActivityStatusView::Running,
        ToolState::Completed => CapabilityActivityStatusView::Completed,
        ToolState::Failed => CapabilityActivityStatusView::Failed,
    };
    let view = CapabilityActivityView::new(CapabilityActivityViewInput {
        invocation_id: InvocationId::parse(&tool.invocation).ok()?,
        turn_run_id: Some(TurnRunId::parse(&tool.run_id).ok()?),
        thread_id: Some(thread.clone()),
        capability_id: cli_capability_id(&tool.tool_name)?,
        status,
        provider: None,
        runtime: None,
        process_id: None,
        output_bytes: None,
        error_kind: None,
        error_detail: None,
        subtitle: None,
        input_summary: tool.subject.clone(),
        updated_at: chrono::Utc::now(),
        activity_order: None,
    });
    match view {
        Ok(view) => Some(ProductProjectionItem::CapabilityActivity(view)),
        Err(error) => {
            tracing::debug!(%error, tool = %tool.tool_name, "cli tool row not projected");
            None
        }
    }
}

/// `Bash` → `cli.bash`; `mcp__srv__do_it` → `cli.mcp.srv.do_it`. Each
/// segment is folded to the id grammar (lowercase, `[a-z0-9_-]`).
fn cli_capability_id(tool: &str) -> Option<CapabilityId> {
    let segments: Vec<String> = tool
        .split("__")
        .filter(|s| !s.is_empty())
        .map(|s| {
            let s: String = s
                .chars()
                .map(|c| match c.to_ascii_lowercase() {
                    c @ ('a'..='z' | '0'..='9' | '_' | '-') => c,
                    _ => '_',
                })
                .take(100)
                .collect();
            match s.starts_with(|c: char| c.is_ascii_alphanumeric()) {
                true => s,
                false => format!("t{s}"),
            }
        })
        .collect();
    CapabilityId::new(format!("cli.{}", segments.join("."))).ok()
}

fn gate_item(gate: &GateView) -> Option<ProductProjectionItem> {
    Some(ProductProjectionItem::Gate {
        run_id: TurnRunId::parse(&gate.run_id).ok()?,
        gate_kind: ProductGateKind::Approval,
        gate_ref: gate.gate_ref.clone(),
        invocation_id: None,
        headline: gate.headline.clone(),
        body: gate.body.clone(),
        allow_always: false,
        reason: gate.reason.clone(),
        auth_context: None,
    })
}

/// One plan update: its own row (`seq` numbers the thread's updates), the
/// newest of which is the thread's plan.
fn plan_item(
    thread: &ThreadId,
    run_id: &str,
    seq: u64,
    plan: &AgentPlan,
) -> Option<ProductProjectionItem> {
    Some(ProductProjectionItem::Plan {
        id: format!("plan:cli:{thread}:{seq}"),
        run_id: TurnRunId::parse(run_id).ok(),
        plan: plan.clone(),
    })
}

fn question_item(question: &QuestionView, closed: bool) -> Option<ProductProjectionItem> {
    Some(ProductProjectionItem::Question {
        run_id: TurnRunId::parse(&question.run_id).ok()?,
        gate_ref: question.gate_ref.clone(),
        form: question.form.clone(),
        closed,
    })
}

fn envelope(thread: &ThreadId, items: Vec<ProductProjectionItem>) -> Option<Value> {
    let state = ProductProjectionState::new(thread.as_str(), items).ok()?;
    let target = ProductOutboundTarget::new(
        ReplyTargetBindingRef::new("reply:cli-bridge").ok()?,
        ExternalConversationRef::new(None, thread.as_str(), None, None).ok()?,
        None,
    );
    let envelope = ProductOutboundEnvelope::new(
        ProductAdapterId::new(LIVE_ADAPTER_ID).ok()?,
        AdapterInstallationId::new(LIVE_INSTALLATION_ID).ok()?,
        target,
        ProjectionCursor::new(format!("cli:{}", Uuid::new_v4().simple())).ok()?,
        ProductOutboundPayload::ProjectionUpdate { state },
    );
    serde_json::to_value(envelope).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(role: HistoryRole, text: &str, run: &str) -> HistoryMessage {
        HistoryMessage {
            role,
            text: text.to_string(),
            tool_calls: Vec::new(),
            run_id: Some(run.to_string()),
            hidden: false,
            at: None,
            steer_id: None,
        }
    }

    /// A subscriber that connects mid-turn gets the snapshot's bodies (held
    /// text included); a body queued on its subscription before that
    /// snapshot is older and does not replace it, while newer bodies, other
    /// segments and kinds, and the next run go through.
    /// A body the snapshot cannot carry (over the projection cap) is not
    /// noted as sent: a shorter one still queued goes through, so the
    /// subscriber keeps a preview.
    #[tokio::test]
    async fn a_body_the_snapshot_could_not_carry_does_not_hold_back_a_queued_one() {
        let bridge = CliBridge::new(ironclaw_cli_providers::bridge::DEFAULT_APPROVAL_TIMEOUT);
        let thread = ThreadId::new("t-cap").unwrap();
        let run = "6f1c1c0e-0000-4000-8000-000000000003";
        bridge.turn_started(&thread, run);
        bridge.text_delta(&thread, run, &"w ".repeat(PROJECTION_TEXT_MAX_BYTES), true);
        let mut shown = LiveWatermark::default();
        let snapshot = items(&snapshot_events_marked(&bridge, &thread, &mut shown));
        assert!(
            !snapshot.iter().any(|i| i.get("text").is_some()),
            "over the cap: no text item"
        );
        assert!(shown.admits(&LiveEvent::Text {
            thread: thread.clone(),
            run_id: run.into(),
            segment: 0,
            body: "w w w".into(),
        }));
    }

    /// Claude's thinking summary reaches the stream redacted, in the snapshot
    /// and live: known formats, labelled values (`token=…`), and a credential
    /// still arriving (its last word waits until it ends, so no half-formed
    /// key goes out before the redactor can recognise it).
    #[tokio::test]
    async fn a_credential_in_cli_thinking_is_redacted_on_the_stream() {
        let bridge = CliBridge::new(ironclaw_cli_providers::bridge::DEFAULT_APPROVAL_TIMEOUT);
        let thread = ThreadId::new("t-redact").unwrap();
        let run = "6f1c1c0e-0000-4000-8000-000000000004";
        let github = "ghp_0123456789abcdefABCDEF0123456789abcd";
        bridge.turn_started(&thread, run);
        bridge.thinking_delta(&thread, run, &format!("Set token={github} then"), true);
        let snapshot = items(&snapshot_events(&bridge, &thread));
        let thought = snapshot
            .iter()
            .find_map(|i| i["thinking"]["body"].as_str())
            .expect("the thought is in the snapshot");
        assert!(!thought.contains("ghp_"), "assignment redacted: {thought}");
        assert!(
            !thought.ends_with("then"),
            "the unfinished word waits: {thought}"
        );

        let live = |body: &str| {
            let item = items_for(&LiveEvent::Thinking {
                thread: thread.clone(),
                run_id: run.into(),
                segment: 0,
                body: body.into(),
            })
            .unwrap_or_default();
            serde_json::to_value(&item).unwrap().to_string()
        };
        let partial = live("The key is AKIAIOSF");
        assert!(
            !partial.contains("AKIA"),
            "a key still arriving waits: {partial}"
        );
        let whole = live("The key is AKIAIOSFODNN7EXAMPLE.");
        assert!(!whole.contains("AKIAIOSFODNN7EXAMPLE"), "{whole}");
        let plain = live("Checking the config file.");
        assert!(
            plain.contains("Checking the config file."),
            "a finished thought shows whole: {plain}"
        );
    }

    /// A finished run's bodies stay noted across a lag (the recovery snapshot
    /// no longer shows the run, but an older frame of it may still be
    /// queued), and only the newest runs are remembered.
    #[tokio::test]
    async fn the_watermark_keeps_a_finished_run_across_a_lag_and_stays_bounded() {
        let bridge = CliBridge::new(ironclaw_cli_providers::bridge::DEFAULT_APPROVAL_TIMEOUT);
        let thread = ThreadId::new("t-lag").unwrap();
        let mut shown = LiveWatermark::default();
        let text = |run: &str, body: &str| LiveEvent::Text {
            thread: thread.clone(),
            run_id: run.into(),
            segment: 0,
            body: body.into(),
        };
        assert!(shown.admits(&text("a", "A B")));
        // Lag recovery after run a ended: the snapshot has no a.
        snapshot_events_marked(&bridge, &thread, &mut shown);
        assert!(
            !shown.admits(&text("a", "A")),
            "the queued older frame stays out"
        );
        for n in 0..WATERMARK_RUNS {
            assert!(shown.admits(&text(&format!("r{n}"), "x")));
        }
        assert!(shown.runs.len() <= WATERMARK_RUNS && !shown.runs.iter().any(|r| r == "a"));
        assert!(
            shown.longest.keys().all(|(run, ..)| run != "a"),
            "the oldest run went"
        );
    }

    #[tokio::test]
    async fn a_body_queued_before_the_snapshot_never_replaces_it() {
        let bridge = CliBridge::new(ironclaw_cli_providers::bridge::DEFAULT_APPROVAL_TIMEOUT);
        let thread = ThreadId::new("t-mark").unwrap();
        let (r1, r2) = (
            "6f1c1c0e-0000-4000-8000-000000000001",
            "6f1c1c0e-0000-4000-8000-000000000002",
        );
        bridge.turn_started(&thread, r1);
        bridge.text_delta(&thread, r1, "A", true);
        bridge.text_delta(&thread, r1, " B", false);
        let mut shown = LiveWatermark::default();
        let snapshot = items(&snapshot_events_marked(&bridge, &thread, &mut shown));
        assert!(
            snapshot.iter().any(|i| i["text"]["body"] == "A B"),
            "the snapshot shows the held text: {snapshot:?}"
        );
        let text = |run: &str, segment, body: &str| LiveEvent::Text {
            thread: thread.clone(),
            run_id: run.into(),
            segment,
            body: body.into(),
        };
        assert!(
            !shown.admits(&text(r1, 0, "A")),
            "queued before the snapshot"
        );
        assert!(shown.admits(&text(r1, 0, "A B C")), "newer");
        assert!(
            !shown.admits(&text(r1, 0, "A B")),
            "older than the newer one"
        );
        assert!(shown.admits(&text(r1, 1, "D")), "another segment");
        assert!(shown.admits(&LiveEvent::Thinking {
            thread: thread.clone(),
            run_id: r1.into(),
            segment: 0,
            body: "t".into(),
        }));
        assert!(shown.admits(&text(r2, 0, "x")), "another run");
        assert!(shown.admits(&LiveEvent::Ended {
            thread: thread.clone(),
            run_id: r1.into(),
            status: "completed",
        }));
        assert!(
            shown.longest.keys().all(|(run, ..)| run != r1),
            "an ended run is forgotten"
        );
    }

    fn items(frames: &[Value]) -> Vec<Value> {
        frames
            .iter()
            .flat_map(|f| {
                f["payload"]["projection_update"]["state"]["items"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .collect()
    }

    /// A CLI turn's plan and question reach the stream as typed items, the
    /// plan outlives the turn, and the question's answer goes back through
    /// gate resolution (a misfit answer is refused and the form stays).
    #[tokio::test]
    async fn cli_plans_and_questions_stream_and_answers_resolve_them() {
        use ironclaw_host_api::agent_plan::{
            PlanEntry, PlanEntryStatus, QuestionField, QuestionFieldKind, QuestionForm,
            QuestionOption, QuestionValue,
        };
        let bridge = CliBridge::new(std::time::Duration::from_secs(5));
        let thread = ThreadId::new("cli-forms").unwrap();
        let run = Uuid::new_v4().to_string();
        bridge.turn_started(&thread, &run);
        bridge.plan_updated(
            &thread,
            &run,
            AgentPlan::new(
                [PlanEntry::new("Look", PlanEntryStatus::InProgress)],
                None,
                chrono::Utc::now(),
            ),
        );
        let form = QuestionForm {
            source: Some("Claude".into()),
            message: None,
            fields: vec![QuestionField {
                id: "q".into(),
                label: "Go?".into(),
                header: None,
                description: None,
                required: true,
                kind: QuestionFieldKind::Choice {
                    options: vec![QuestionOption::new("Yes")],
                    multi: false,
                    allow_other: false,
                    min_items: None,
                    max_items: None,
                },
            }],
        };
        let mut events = bridge.subscribe();
        let asker = Arc::clone(&bridge);
        let (t, r) = (thread.clone(), run.clone());
        let waiting = tokio::spawn(async move {
            let claim = asker.claim_call(&t, &r);
            asker.ask(&t, &r, "AskUserQuestion", form, claim).await
        });
        let opened = loop {
            let event = events.recv().await.unwrap();
            if matches!(event, LiveEvent::QuestionOpened { .. }) {
                break event;
            }
        };
        let streamed = items_for(&opened).unwrap();
        let ProductProjectionItem::Question { gate_ref, form, .. } = &streamed[0] else {
            panic!("a question item: {streamed:?}");
        };
        assert_eq!(form.fields[0].label, "Go?");

        let snapshot = items(&snapshot_events(&bridge, &thread));
        let kinds: Vec<&str> = snapshot
            .iter()
            .filter_map(|i| i.as_object()?.keys().next().map(String::as_str))
            .collect();
        assert!(
            kinds.contains(&"plan") && kinds.contains(&"question"),
            "{kinds:?}"
        );

        let mut misfit = QuestionAnswer::default();
        misfit
            .values
            .insert("q".into(), QuestionValue::Choices(vec!["No".into()]));
        assert!(
            resolve_gate(
                &bridge,
                &thread,
                &run,
                gate_ref,
                CliGateAnswer::Question(Some(misfit))
            )
            .is_err()
        );
        let mut answer = QuestionAnswer::default();
        answer
            .values
            .insert("q".into(), QuestionValue::Choices(vec!["Yes".into()]));
        resolve_gate(
            &bridge,
            &thread,
            &run,
            gate_ref,
            CliGateAnswer::Question(Some(answer.clone())),
        )
        .unwrap();
        assert_eq!(
            waiting.await.unwrap(),
            ironclaw_cli_providers::bridge::QuestionOutcome::Answered(answer)
        );
        // Review finding 3: the close names its own form and nothing else.
        let closed = loop {
            let event = events.recv().await.unwrap();
            if matches!(event, LiveEvent::QuestionClosed { .. }) {
                break items_for(&event).unwrap();
            }
        };
        assert_eq!(closed.len(), 1, "no run status rides along: {closed:?}");
        let ProductProjectionItem::Question {
            gate_ref: closed_ref,
            closed: true,
            ..
        } = &closed[0]
        else {
            panic!("a closed question item: {closed:?}");
        };
        assert_eq!(closed_ref, gate_ref);
        bridge.turn_ended(&thread, &run, "completed");
        let after = items(&snapshot_events(&bridge, &thread));
        assert_eq!(after.len(), 1, "only the kept plan: {after:?}");
        assert_eq!(after[0]["plan"]["plan"]["entries"][0]["content"], "Look");
    }

    /// A run's text is cut into rows at its tool calls, in journal order,
    /// exactly like the live segments it streamed as: clients fold the
    /// commentary under the turn and show the last row as the answer
    /// (t3code).
    #[test]
    fn a_runs_text_splits_into_rows_at_its_tool_calls() {
        let thread = ThreadId::new("t").unwrap();
        let history = [
            msg(HistoryRole::User, "hi", "r1"),
            msg(HistoryRole::Assistant, "Let me look.", "r1"),
            msg(HistoryRole::Tool, "", "r1"),
            msg(HistoryRole::Assistant, "", "r1"),
            msg(HistoryRole::Assistant, "Done.", "r1"),
            msg(HistoryRole::Assistant, "Tested too.", "r1"),
            msg(HistoryRole::User, "again", "r2"),
            msg(HistoryRole::Assistant, "Sure.", "r2"),
        ];
        let rows = page_rows(timeline_values(&thread, &history), 10, None).0;
        let shape: Vec<(&str, &str, &str)> = rows
            .iter()
            .map(|r| {
                (
                    r["kind"].as_str().unwrap(),
                    r["turn_run_id"].as_str().unwrap(),
                    r["content"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            [
                ("user", "r1", "hi"),
                ("assistant", "r1", "Let me look."),
                // No call between two blocks: one live segment, one row.
                ("assistant", "r1", "Done.\n\nTested too."),
                ("user", "r2", "again"),
                ("assistant", "r2", "Sure."),
            ]
        );
    }
}
