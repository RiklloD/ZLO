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
use ironclaw_orchestrator::store::Store;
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

/// Every timeline row of a CLI history, oldest first, as timeline items:
/// the text rows of [`timeline_rows`], and each recorded tool call as a
/// stored tool preview, so a thread opened later still shows what its runs
/// did (a stopped run with no answer most of all).
pub(super) fn timeline_values(thread: &ThreadId, history: &[HistoryMessage]) -> Vec<Value> {
    let created_at = |at: Option<i64>| {
        at.and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
            .map(|at| at.to_rfc3339())
    };
    // (position in `history`, text before calls, item)
    let mut items: Vec<(usize, u8, Value)> = timeline_rows(thread, history)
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
                "created_at": created_at(row.at),
            });
            // Omitted when false so older clients and fixtures see no change.
            if commentary {
                value["commentary"] = Value::Bool(true);
            }
            (row.index, 1, value)
        })
        .collect();
    let said =
        |m: &HistoryMessage| !m.hidden && m.role == HistoryRole::Assistant && !m.text.is_empty();
    for (i, m) in history.iter().enumerate() {
        if m.hidden || m.role != HistoryRole::Assistant || m.tool_calls.is_empty() {
            continue;
        }
        // Calls follow the words that made them, except on a run's last
        // words: those are its answer, journaled with the calls before it
        // (Codex, Muse and Antigravity record a turn's calls on its answer).
        let moved_on = m.run_id.is_some()
            && history[i + 1..]
                .iter()
                .any(|later| later.run_id == m.run_id && said(later));
        // Calls on the words' own entry go just after them; a text-less
        // entry already carries its calls' own time.
        let (order, at) = match moved_on {
            true if !m.text.is_empty() => (2, m.at.map(|at| at + 1)),
            true => (2, m.at),
            false => (0, m.at),
        };
        for (n, call) in m.tool_calls.iter().enumerate() {
            let (name, hint) = call.split_once('(').unwrap_or((call, ""));
            let hint = hint.strip_suffix(')').unwrap_or(hint).trim();
            let title = format!("cli.{name}");
            let message_id = Uuid::new_v5(
                &Uuid::NAMESPACE_OID,
                format!("{thread}:{i}:tool:{n}").as_bytes(),
            );
            let content = json!({
                // `j:` marks a call read from the journal: the live stream
                // knew it under another id (clients key it by its row).
                "invocation_id": format!("j:{message_id}"),
                "capability_id": title,
                "title": title,
                "status": "completed",
                "input_summary": (!hint.is_empty()).then_some(hint),
            });
            items.push((
                i,
                order,
                json!({
                    "message_id": message_id,
                    "thread_id": thread.as_str(),
                    "sequence": i as u64 + 1,
                    "kind": "capability_display_preview",
                    "status": "finalized",
                    "actor_id": null,
                    "source_binding_id": null,
                    "reply_target_binding_id": null,
                    "turn_id": m.run_id,
                    "turn_run_id": m.run_id,
                    "content": content.to_string(),
                    "redaction_ref": null,
                    "created_at": created_at(at),
                }),
            ));
        }
    }
    items.sort_by_key(|(index, order, _)| (*index, *order));
    items.into_iter().map(|(_, _, value)| value).collect()
}

/// Claude journals a steer it took as a plain prompt row whose id is the
/// steer id, and its reader starts a run there. Put that row, marked as the
/// steer, and the work after it back in the run the steer steered, so the
/// timeline and the live stream (which keeps the run) agree.
pub(super) fn adopt_steer_runs(history: &mut [HistoryMessage], steers: &[SteerRecord]) {
    for m in history.iter_mut() {
        let Some(steer) = m
            .run_id
            .as_deref()
            .and_then(|run| steers.iter().find(|s| s.id.as_str() == run))
        else {
            continue;
        };
        let Some(run) = steer.run_id.clone() else {
            continue;
        };
        if m.role == HistoryRole::User && !m.hidden && m.steer_id.is_none() {
            m.steer_id = Some(steer.id.as_str().to_string());
        }
        m.run_id = Some(run);
    }
}

/// Mark a CLI timeline's steers from the engine's ledger (t3code's marker):
/// a user row that is a steer gets `steer` (`{id, state,
/// waiting_to_be_read}`: "Steer · waiting to be read" until the agent
/// reads it), and the last row of a run whose steers a Stop left unread
/// gets `steer_notices` ("Steer delivery not confirmed", with the text).
/// A steer the runtime has not journaled (unread yet, or read at an
/// approval, which journals no message) gets its own user row in the run
/// it steered, by its send time, so it shows exactly once either way.
pub(super) fn annotate_steers(rows: &mut Vec<Value>, steers: &[SteerRecord]) {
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
                        && (steer.text.trim() == content || steer.typed_text().trim() == content)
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
    for (steer, _) in steers.iter().zip(&used).filter(|(steer, used)| {
        !**used
            && matches!(
                steer.state,
                SteerState::Sending | SteerState::Pending | SteerState::Read | SteerState::Dropped
            )
    }) {
        insert_steer_row(rows, steer);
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

/// A user row for a steer no journal row stands for: in the run it
/// steered, after that run's rows recorded by its send time.
fn insert_steer_row(rows: &mut Vec<Value>, steer: &SteerRecord) {
    let at_of = |row: &Value| {
        row["created_at"]
            .as_str()
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.timestamp_millis())
    };
    let in_run = |row: &Value| {
        steer.run_id.is_none() || row["turn_run_id"].as_str() == steer.run_id.as_deref()
    };
    let before = |row: &Value| at_of(row).is_none_or(|at| at <= steer.sent_at);
    let run_rows: Vec<usize> = (0..rows.len()).filter(|&i| in_run(&rows[i])).collect();
    let pos = match run_rows.iter().rev().find(|&&i| before(&rows[i])) {
        Some(&i) => i + 1,
        // Every row of its run is later: after the run's prompt.
        None => run_rows.first().map_or(rows.len(), |i| i + 1),
    };
    let sequence = pos
        .checked_sub(1)
        .and_then(|i| rows[i]["sequence"].as_u64())
        .unwrap_or(0);
    let created_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(steer.sent_at)
        .map(|at| at.to_rfc3339());
    let thread = steer.thread_id.as_str();
    rows.insert(
        pos,
        json!({
            "message_id": Uuid::new_v5(
                &Uuid::NAMESPACE_OID,
                format!("{thread}:steer:{}", steer.id.as_str()).as_bytes(),
            ),
            "thread_id": thread,
            "sequence": sequence,
            "kind": "user",
            "status": "finalized",
            "actor_id": null,
            "source_binding_id": null,
            "reply_target_binding_id": null,
            "turn_id": steer.run_id,
            "turn_run_id": steer.run_id,
            "content": steer.typed_text(),
            "redaction_ref": null,
            "steer_id": steer.id.as_str(),
            "created_at": created_at,
            "steer": {
                "id": steer.id.as_str(),
                "state": steer.state.as_str(),
                "waiting_to_be_read": steer.waiting_to_be_read(),
            },
        }),
    );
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
    Ok(resumed(run))
}

/// The answer to a gate that let `run`'s thread go on.
pub(super) fn resumed(run: &str) -> RebornResolveGateResponse {
    RebornResolveGateResponse::Resumed(RebornResumeGateResponse {
        run_id: run_id(Some(run)),
        status: TurnStatus::Running,
        event_cursor: EventCursor(0),
    })
}

/// The thread's live stream: the running turn's snapshot now, then every
/// change while the subscription is held.
pub(super) async fn live_stream(
    store: Store,
    bridge: Arc<CliBridge>,
    thread: ThreadId,
) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
    // Subscribe before the snapshot so nothing falls between the two.
    let mut events = bridge.subscribe();
    let initial = standing_events(&store, &bridge, &thread).await;
    let (tx, rx) = mpsc::channel(LIVE_SUBSCRIPTION_DEPTH);
    tokio::spawn(async move {
        loop {
            let frames = match events.recv().await {
                Ok(event) if event.thread() == &thread => {
                    let of_event = items_for(&event).and_then(|items| envelope(&thread, items));
                    let mut frames: Vec<_> = of_event.into_iter().collect();
                    // What the turn asked and nobody answered yet outlives it.
                    if matches!(event, LiveEvent::Ended { .. }) {
                        frames.extend(parked_events(&store, &bridge, &thread).await);
                    }
                    frames
                }
                Ok(_) => continue,
                // Fell behind: a fresh snapshot replaces what was missed,
                // and a fresh receiver drops the older frames still queued.
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    events = events.resubscribe();
                    standing_events(&store, &bridge, &thread).await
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

fn snapshot_events(bridge: &CliBridge, thread: &ThreadId) -> Vec<Value> {
    snapshot_events_of(bridge, thread, bridge.snapshot(thread))
}

/// Everything there is to show: the turn, and what outlived the last one.
async fn standing_events(store: &Store, bridge: &CliBridge, thread: &ThreadId) -> Vec<Value> {
    let mut frames = snapshot_events(bridge, thread);
    frames.extend(parked_events(store, bridge, thread).await);
    frames
}

/// The questions that wait for the person without a turn that waits with
/// them, after the word on how that turn ended.
async fn parked_events(store: &Store, bridge: &CliBridge, thread: &ThreadId) -> Option<Value> {
    let parked = super::parked::waiting(store, bridge, thread).await;
    let items: Vec<_> = parked
        .iter()
        .filter_map(|question| question_item(question, false))
        .collect();
    envelope(thread, items).filter(|_| !parked.is_empty())
}

fn snapshot_events_of(
    bridge: &CliBridge,
    thread: &ThreadId,
    snap: Option<ironclaw_cli_providers::bridge::snapshot::LiveSnapshot>,
) -> Vec<Value> {
    let Some(snap) = snap else {
        // No turn runs: how the last one ended (so a view that missed its
        // end settles it, with its reason), and its plan, which still shows.
        let mut items: Vec<_> = bridge
            .last_end(thread)
            .and_then(|e| end_item(&e))
            .into_iter()
            .collect();
        items.extend(
            bridge
                .plan_of(thread)
                .and_then(|(seq, run, plan)| plan_item(thread, &run, seq, &plan)),
        );
        return envelope(thread, items).into_iter().collect();
    };
    let Ok(run) = TurnRunId::parse(&snap.run_id) else {
        return Vec::new();
    };
    let mut items = vec![run_status(run, "running")];
    // Segments and calls interleave as they happened: a call follows the
    // segment that led to it (calls come in order, so their segments rise).
    let mut tools = snap.tools.iter().peekable();
    while let Some(tool) = tools.next_if(|t| t.after_segment.is_none()) {
        items.extend(tool_item(thread, tool));
    }
    for seg in &snap.segments {
        items.extend(thinking_item(
            thread,
            &snap.run_id,
            seg.segment,
            &seg.thinking,
        ));
        items.extend(text_item(thread, &snap.run_id, seg.segment, &seg.text));
        while let Some(tool) = tools.next_if(|t| t.after_segment <= Some(seg.segment)) {
            items.extend(tool_item(thread, tool));
        }
    }
    items.extend(tools.filter_map(|t| tool_item(thread, t)));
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
    items.extend(snap.gates.iter().filter_map(|g| gate_item(g, false)));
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
        LiveEvent::Started { run_id, .. } => {
            vec![run_status(TurnRunId::parse(run_id).ok()?, "running")]
        }
        // Closes this card only, however it closed (answered, declined by a
        // steer, timed out).
        LiveEvent::GateClosed { gate, .. } => vec![gate_item(gate, true)?],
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
        LiveEvent::GateOpened { gate, .. } => vec![gate_item(gate, false)?],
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
        LiveEvent::Ended { end, .. } => vec![end_item(end)?],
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

/// A run's terminal status, with why it failed.
fn end_item(
    end: &ironclaw_cli_providers::bridge::snapshot::TurnEnd,
) -> Option<ProductProjectionItem> {
    let status = match end.status {
        "completed" | "cancelled" => end.status,
        _ => "failed",
    };
    let failure_summary = (status == "failed")
        .then(|| end.error.as_deref().filter(|e| !e.trim().is_empty()))
        .flatten()
        .map(|e| bounded(e.trim()).0);
    Some(ProductProjectionItem::RunStatus {
        run_id: TurnRunId::parse(&end.run_id).ok()?,
        status: status.to_string(),
        failure_category: None,
        failure_summary,
        retryable: None,
    })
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
    if body.is_empty() || body.len() > PROJECTION_TEXT_MAX_BYTES {
        return None;
    }
    Some(ProductProjectionItem::Thinking {
        id: format!("thinking:{run_id}:cli:{thread}:{segment}"),
        run_id: Some(TurnRunId::parse(run_id).ok()?),
        body: body.to_string(),
    })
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

fn gate_item(gate: &GateView, closed: bool) -> Option<ProductProjectionItem> {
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
        closed,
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

    /// The first key of each item, in order (`text`, `capability_activity`, ...).
    fn item_kinds(items: &[Value]) -> Vec<String> {
        items
            .iter()
            .filter_map(|i| i.as_object()?.keys().next().cloned())
            .collect()
    }

    /// Finding 6: a stream that joins mid-turn gets each call right after
    /// the text that led to it, as the live view drew them, not every call
    /// below every text.
    #[test]
    fn a_mid_turn_snapshot_interleaves_calls_with_their_text() {
        let bridge = CliBridge::new(std::time::Duration::from_secs(5));
        let thread = ThreadId::new("cli-order").unwrap();
        let run = Uuid::new_v4().to_string();
        bridge.turn_started(&thread, &run);
        bridge.tool_observed(&thread, &run, "Read", Some("a.rs"), "c0");
        bridge.text_delta(&thread, &run, "First.", true);
        bridge.tool_observed(&thread, &run, "Bash", Some("ls"), "c1");
        bridge.tool_observed(&thread, &run, "Bash", Some("pwd"), "c2");
        bridge.text_delta(&thread, &run, "Second.", true);
        bridge.tool_observed(&thread, &run, "Grep", Some("x"), "c3");
        bridge.text_delta(&thread, &run, "Third.", true);

        let items = items(&snapshot_events(&bridge, &thread));
        let order: Vec<String> = items
            .iter()
            .filter_map(|i| {
                i.get("text")
                    .map(|t| t["body"].as_str().unwrap_or_default().to_string())
                    .or_else(|| {
                        i.get("capability_activity")
                            .map(|a| a["input_summary"].as_str().unwrap_or_default().to_string())
                    })
            })
            .collect();
        assert_eq!(
            order,
            ["a.rs", "First.", "ls", "pwd", "Second.", "x", "Third."],
            "{items:?}"
        );
    }

    /// Findings 5 and 7: a stream that opens (or catches up) after the turn
    /// ended learns how it ended, with the failure's reason; the live end
    /// carries the reason too.
    #[test]
    fn an_idle_snapshot_states_how_the_last_turn_ended_with_its_reason() {
        let bridge = CliBridge::new(std::time::Duration::from_secs(5));
        let thread = ThreadId::new("cli-ended").unwrap();
        let run = Uuid::new_v4().to_string();
        let mut events = bridge.subscribe();
        bridge.turn_started(&thread, &run);
        bridge.text_delta(&thread, &run, "Working on it", true);
        bridge.turn_ended(&thread, &run, "failed", Some("rate limit reached"));

        let ended = std::iter::from_fn(|| events.try_recv().ok())
            .find(|e| matches!(e, LiveEvent::Ended { .. }))
            .unwrap();
        let live = items_for(&ended).unwrap();
        assert!(
            matches!(
                &live[..],
                [ProductProjectionItem::RunStatus { status, failure_summary: Some(why), .. }]
                    if status == "failed" && why == "rate limit reached"
            ),
            "{live:?}"
        );

        let snapshot = items(&snapshot_events(&bridge, &thread));
        assert_eq!(item_kinds(&snapshot), ["run_status"], "{snapshot:?}");
        assert_eq!(snapshot[0]["run_status"]["run_id"], run.as_str());
        assert_eq!(snapshot[0]["run_status"]["status"], "failed");
        assert_eq!(
            snapshot[0]["run_status"]["failure_summary"],
            "rate limit reached"
        );

        // A Stop shows as stopped, and a new turn replaces the old end.
        let next = Uuid::new_v4().to_string();
        bridge.turn_started(&thread, &next);
        bridge.turn_ended(&thread, &next, "cancelled", None);
        let snapshot = items(&snapshot_events(&bridge, &thread));
        assert_eq!(snapshot[0]["run_status"]["run_id"], next.as_str());
        assert_eq!(snapshot[0]["run_status"]["status"], "cancelled");
    }

    /// Finding 8: a gate that closes without an answer from this view (here
    /// a timeout; a steer's decline takes the same path) closes that card by
    /// its ref.
    #[tokio::test]
    async fn a_gate_closing_for_any_reason_closes_its_card() {
        let bridge = CliBridge::new(std::time::Duration::from_millis(20));
        let thread = ThreadId::new("cli-gate").unwrap();
        let run = Uuid::new_v4().to_string();
        bridge.turn_started(&thread, &run);
        let mut events = bridge.subscribe();
        let decision = bridge
            .request_approval(&thread, &run, "Bash", &serde_json::json!({"command": "ls"}))
            .await;
        assert!(decision.denial_message().is_some());
        let mut opened = None;
        let mut closed = None;
        while let Ok(event) = events.try_recv() {
            match &event {
                LiveEvent::GateOpened { gate, .. } => opened = Some(gate.gate_ref.clone()),
                LiveEvent::GateClosed { .. } => closed = items_for(&event),
                _ => {}
            }
        }
        let gate_ref = opened.unwrap();
        let closed = closed.unwrap();
        assert!(
            matches!(
                &closed[..],
                [ProductProjectionItem::Gate { gate_ref: r, closed: true, .. }] if *r == gate_ref
            ),
            "{closed:?}"
        );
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
        bridge.turn_ended(&thread, &run, "completed", None);
        let after = items(&snapshot_events(&bridge, &thread));
        assert_eq!(
            item_kinds(&after),
            ["run_status", "plan"],
            "the end and the kept plan: {after:?}"
        );
        assert_eq!(after[1]["plan"]["plan"]["entries"][0]["content"], "Look");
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

    /// Recorded tool calls are stored tool previews in the timeline: after
    /// the words that made them, before the answer journaled with them, and
    /// there at all for a stopped run that never answered.
    #[test]
    fn recorded_tool_calls_are_timeline_rows_in_their_place() {
        let thread = ThreadId::new("t").unwrap();
        let calls = |role, text, run, calls: &[&str], at| HistoryMessage {
            tool_calls: calls.iter().map(|c| c.to_string()).collect(),
            at,
            ..msg(role, text, run)
        };
        let history = [
            msg(HistoryRole::User, "hi", "r1"),
            calls(
                HistoryRole::Assistant,
                "Let me look.",
                "r1",
                &["Bash(ls -la)"],
                Some(10),
            ),
            calls(HistoryRole::Assistant, "Done.", "r1", &[], Some(20)),
            msg(HistoryRole::User, "again", "r2"),
            calls(
                HistoryRole::Assistant,
                "Found.",
                "r2",
                &["search_web()", "read()"],
                Some(30),
            ),
            msg(HistoryRole::User, "more", "r3"),
            calls(
                HistoryRole::Assistant,
                "",
                "r3",
                &["search_web(hans diel)"],
                None,
            ),
        ];
        let rows = timeline_values(&thread, &history);
        let shape: Vec<String> = rows
            .iter()
            .map(|r| match r["kind"].as_str().unwrap() {
                "capability_display_preview" => {
                    let c: Value = serde_json::from_str(r["content"].as_str().unwrap()).unwrap();
                    assert!(c["invocation_id"].as_str().unwrap().starts_with("j:"));
                    assert_eq!(c["status"], "completed");
                    format!(
                        "{} {}({})",
                        r["turn_run_id"].as_str().unwrap(),
                        c["title"].as_str().unwrap(),
                        c["input_summary"].as_str().unwrap_or("")
                    )
                }
                _ => r["content"].as_str().unwrap().to_string(),
            })
            .collect();
        assert_eq!(
            shape,
            [
                "hi",
                "Let me look.",
                "r1 cli.Bash(ls -la)",
                "Done.",
                "again",
                "r2 cli.search_web()",
                "r2 cli.read()",
                "Found.",
                "more",
                "r3 cli.search_web(hans diel)",
            ]
        );
        // A call after commentary is timed after it; one on the answer, at it.
        let at = |i: usize| rows[i]["created_at"].as_str().unwrap().to_string();
        assert!(at(2) > at(1) && at(2) < at(3));
        assert_eq!(at(5), at(7));
        let ids: std::collections::HashSet<&str> = rows
            .iter()
            .map(|r| r["message_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), rows.len(), "every row has its own id");
    }
}
