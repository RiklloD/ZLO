//! Live multi-source attention join for `mission.map` / `mission.attention`.

use std::collections::{HashMap, HashSet};

use ironclaw_cli_providers::bridge::question_record;
use ironclaw_host_api::agent_plan::{QuestionFieldKind, QuestionForm};
use ironclaw_host_api::turn::{TurnActor, TurnRunId};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::inbox::{AwaitingKind, InboxRecord, InboxThread, classify};
use ironclaw_orchestrator::mission_reads::{AwaitingRow, MissionTaskEdge};
use ironclaw_orchestrator::model::{Millis, TaskStatus};
use ironclaw_orchestrator::outcomes::OutcomeRecord;
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_product_contracts::approval_prompt::ApprovalAsk;
use ironclaw_product_contracts::inbox::{GoalCheckStatus, GoalRecord, InboxState, InboxStatus};
use ironclaw_product_contracts::mission::*;
use ironclaw_product_contracts::peer::AgentRequestKind;
use ironclaw_product_contracts::profiles::NOVA_PROFILE_ID;
use ironclaw_product_contracts::surface::{ProductSurfaceCaller, ProductSurfaceError};

use super::{MissionGateSources, ThreadIndex, caller_turn_scope, map_orch_error};
use crate::approval_interaction::{
    ApprovalInteractionActionView, ListPendingApprovalsRequest, PendingApprovalInteractionView,
};
use crate::approval_prompt::ask_in_brief;
use crate::auth_interaction::ListPendingAuthInteractionsRequest;
use crate::native_questions;

/// What `pending` asks, from the stored request behind it. Nothing when it
/// cannot be read: the item then says only that it waits.
async fn approval_ask(
    gate_sources: &MissionGateSources,
    caller: &ProductSurfaceCaller,
    thread_id: &ironclaw_host_api::ids::ThreadId,
    pending: &PendingApprovalInteractionView,
) -> Option<ApprovalAsk> {
    let found = crate::approval_prompt::approval_prompt_lookup(
        gate_sources.approval_requests.as_deref(),
        &pending.gate_ref,
        &caller.user_id,
        &caller_turn_scope(caller, thread_id),
    )
    .await;
    match found {
        Ok(lookup) => lookup.ask,
        Err(error) => {
            tracing::debug!(%error, "an approval's request could not be read for the overview");
            None
        }
    }
}

/// An item of `kind` that says nothing yet.
fn blank(kind: AttentionKind) -> AttentionItem {
    AttentionItem {
        kind,
        source_ref: String::new(),
        thread_id: String::new(),
        root_thread_id: String::new(),
        profile_id: String::new(),
        project_title: String::new(),
        task_title: None,
        subagent_title: None,
        tool_name: None,
        question: String::new(),
        why: None,
        choices: Vec::new(),
        nova_suggestion: None,
        raised_at: 0,
        blocks: 0,
        seen_at: None,
        nudged_at: None,
        run_id: None,
        question_field_id: None,
        question_open: false,
        approval: None,
    }
}

/// `item` (which says who asks) with what `form` asks. One question, answered
/// with one pick or in words, can be answered without its whole form.
fn question_item(form: QuestionForm, item: AttentionItem) -> Option<AttentionItem> {
    let alone = form.fields.len() == 1;
    let first = form.fields.into_iter().next()?;
    let (one, open) = match &first.kind {
        QuestionFieldKind::Choice {
            multi, allow_other, ..
        } => (!multi, *allow_other),
        QuestionFieldKind::Text { .. } => (true, true),
        _ => (false, false),
    };
    let choices = match first.kind {
        QuestionFieldKind::Choice { options, .. } => options
            .into_iter()
            .map(|o| AttentionChoice {
                id: o.wire_value().to_string(),
                label: o.label,
                description: o.description,
                recommended: o.recommended,
            })
            .collect(),
        _ => Vec::new(),
    };
    let answerable = one && alone;
    Some(AttentionItem {
        tool_name: first.header,
        question: first.label,
        why: first.description.or(form.message),
        choices,
        question_field_id: answerable.then_some(first.id),
        question_open: answerable && open,
        ..item
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "joins pre-fetched snapshots from one consistent read pass"
)]
pub(super) async fn collect_attention(
    engine: &Engine,
    caller: &ProductSurfaceCaller,
    owner: &ProfileOwner,
    gate_sources: &MissionGateSources,
    index: &ThreadIndex<'_>,
    threads: &[InboxThread],
    tasks: &[MissionTaskEdge],
    records: &HashMap<String, InboxRecord>,
    goals: &HashMap<String, GoalRecord>,
    outcomes: &HashMap<String, OutcomeRecord>,
    epoch: Millis,
    now: Millis,
) -> Result<Vec<AttentionItem>, ProductSurfaceError> {
    let store = engine.store();
    let awaiting = store
        .awaiting_threads_for_owner(owner)
        .await
        .map_err(map_orch_error)?;
    let cli_approvals = store
        .open_cli_approvals_for_owner(owner)
        .await
        .map_err(map_orch_error)?;
    let agent_requests = store
        .open_agent_requests_for_owner(owner, now)
        .await
        .map_err(map_orch_error)?;
    let marks = store
        .attention_marks_for_owner(owner)
        .await
        .map_err(map_orch_error)?;
    let queued_counts = store
        .queued_counts_for_owner(owner)
        .await
        .map_err(map_orch_error)?;

    // Count queued/waiting tasks per root tree for `blocks`.
    let mut tree_waiting: HashMap<&str, u32> = HashMap::new();
    for edge in tasks {
        if matches!(edge.status, TaskStatus::Starting | TaskStatus::Waiting) {
            *tree_waiting.entry(edge.root_thread.as_str()).or_insert(0) += 1;
        }
    }

    let blocks_for = |thread_id: &str, root_id: &str| -> u32 {
        let q = queued_counts.get(thread_id).copied().unwrap_or(0);
        let w = tree_waiting.get(root_id).copied().unwrap_or(0);
        q.saturating_add(w)
    };

    let actor = TurnActor::new(caller.user_id.clone());
    let mut items: Vec<AttentionItem> = Vec::new();
    let mut seen_keys: HashSet<(AttentionKind, String)> = HashSet::new();

    // 1–3. Native gates from `orch_awaiting` (approval, sign-in, ask_user).
    for row in &awaiting {
        let tid = row.thread_id.as_str();
        let (root_id, project_title, task_title, subagent_title) = index.lineage(tid, records);
        let profile_id = index.profile_id(tid);
        if profile_id == NOVA_PROFILE_ID {
            continue;
        }
        let blocks = blocks_for(tid, &root_id);

        match row.kind {
            AwaitingKind::Approval => {
                let mut found_native = false;
                if let Some(svc) = &gate_sources.approvals {
                    let scope = caller_turn_scope(caller, &row.thread_id);
                    if let Ok(resp) = svc
                        .list_pending(ListPendingApprovalsRequest {
                            scope,
                            actor: actor.clone(),
                        })
                        .await
                    {
                        for ap in resp.approvals {
                            found_native = true;
                            let source_ref = ap.gate_ref.as_str().to_string();
                            let key = (AttentionKind::Approval, source_ref.clone());
                            if !seen_keys.insert(key.clone()) {
                                continue;
                            }
                            let tool_name = match &ap.action {
                                ApprovalInteractionActionView::Dispatch { capability_id }
                                | ApprovalInteractionActionView::SpawnCapability {
                                    capability_id,
                                } => Some(capability_id.as_str().to_string()),
                                ApprovalInteractionActionView::Other => None,
                            };
                            let ask = approval_ask(gate_sources, caller, &row.thread_id, &ap).await;
                            let mark = marks.get(&key);
                            items.push(AttentionItem {
                                kind: AttentionKind::Approval,
                                source_ref,
                                thread_id: tid.to_string(),
                                root_thread_id: root_id.clone(),
                                profile_id: profile_id.clone(),
                                project_title: project_title.clone(),
                                task_title: task_title.clone(),
                                subagent_title: subagent_title.clone(),
                                tool_name,
                                question: ask.as_ref().map_or(ap.summary, ask_in_brief),
                                why: None,
                                // Approvals NEVER preselect a choice (ARCHITECTURE.md §9.3).
                                choices: vec![
                                    AttentionChoice {
                                        id: "approve_once".into(),
                                        label: "Approve".into(),
                                        description: None,
                                        recommended: false,
                                    },
                                    AttentionChoice {
                                        id: "always_allow".into(),
                                        label: "Always allow".into(),
                                        description: None,
                                        recommended: false,
                                    },
                                    AttentionChoice {
                                        id: "deny".into(),
                                        label: "Decline".into(),
                                        description: None,
                                        recommended: false,
                                    },
                                ],
                                nova_suggestion: None,
                                raised_at: row.since,
                                blocks,
                                seen_at: mark.and_then(|m| m.seen_at),
                                nudged_at: mark.and_then(|m| m.nudged_at),
                                run_id: Some(ap.run_id.to_string()),
                                question_field_id: None,
                                question_open: false,
                                approval: ask,
                            });
                        }
                    }
                }
                if !found_native {
                    let source_ref = row
                        .run_id
                        .clone()
                        .unwrap_or_else(|| format!("approval:{tid}"));
                    let key = (AttentionKind::Approval, source_ref.clone());
                    if seen_keys.insert(key.clone()) {
                        let mark = marks.get(&key);
                        items.push(AttentionItem {
                            kind: AttentionKind::Approval,
                            source_ref,
                            thread_id: tid.to_string(),
                            root_thread_id: root_id,
                            profile_id,
                            project_title,
                            task_title,
                            subagent_title,
                            tool_name: None,
                            question: "It waits for your approval".into(),
                            why: None,
                            choices: vec![
                                AttentionChoice {
                                    id: "approve_once".into(),
                                    label: "Approve".into(),
                                    description: None,
                                    recommended: false,
                                },
                                AttentionChoice {
                                    id: "deny".into(),
                                    label: "Decline".into(),
                                    description: None,
                                    recommended: false,
                                },
                            ],
                            nova_suggestion: None,
                            raised_at: row.since,
                            blocks,
                            seen_at: mark.and_then(|m| m.seen_at),
                            nudged_at: mark.and_then(|m| m.nudged_at),
                            run_id: row.run_id.clone(),
                            question_field_id: None,
                            question_open: false,
                            approval: None,
                        });
                    }
                }
            }
            AwaitingKind::Auth => {
                let mut found_auth = false;
                if let Some(svc) = &gate_sources.auth {
                    let scope = caller_turn_scope(caller, &row.thread_id);
                    if let Ok(resp) = svc
                        .list_pending(ListPendingAuthInteractionsRequest {
                            scope,
                            actor: actor.clone(),
                        })
                        .await
                    {
                        for auth in resp.auth_interactions {
                            found_auth = true;
                            let source_ref = auth.auth_request_ref.as_str().to_string();
                            let key = (AttentionKind::SignIn, source_ref.clone());
                            if !seen_keys.insert(key.clone()) {
                                continue;
                            }
                            let mark = marks.get(&key);
                            items.push(AttentionItem {
                                kind: AttentionKind::SignIn,
                                source_ref,
                                thread_id: tid.to_string(),
                                root_thread_id: root_id.clone(),
                                profile_id: profile_id.clone(),
                                project_title: project_title.clone(),
                                task_title: task_title.clone(),
                                subagent_title: subagent_title.clone(),
                                tool_name: Some(auth.provider.as_str().to_string()),
                                question: format!("Sign in to {}", capital(auth.provider.as_str())),
                                why: None,
                                choices: vec![
                                    AttentionChoice {
                                        id: "open_sign_in".into(),
                                        label: "Sign in".into(),
                                        description: None,
                                        recommended: false,
                                    },
                                    AttentionChoice {
                                        id: "deny".into(),
                                        label: "Decline".into(),
                                        description: None,
                                        recommended: false,
                                    },
                                ],
                                nova_suggestion: None,
                                raised_at: row.since,
                                blocks,
                                seen_at: mark.and_then(|m| m.seen_at),
                                nudged_at: mark.and_then(|m| m.nudged_at),
                                run_id: Some(auth.run_id.to_string()),
                                question_field_id: None,
                                question_open: false,
                                approval: None,
                            });
                        }
                    }
                }
                if !found_auth {
                    let service = awaited_service(gate_sources, caller, row).await;
                    let ask = match &service {
                        Some(service) => format!("Sign in to {}", capital(service)),
                        None => "It needs you to sign in".to_string(),
                    };
                    push_fallback_awaiting(
                        &mut items,
                        &mut seen_keys,
                        &marks,
                        row,
                        AttentionKind::SignIn,
                        (&ask, service),
                        &root_id,
                        &profile_id,
                        &project_title,
                        task_title,
                        subagent_title,
                        blocks,
                    );
                }
            }
            AwaitingKind::Question => {
                let mut found_question = false;
                if let (Some(catalog), Some(raw_run)) =
                    (&gate_sources.external_tools, row.run_id.as_deref())
                    && let Ok(uuid) = uuid::Uuid::parse_str(raw_run)
                    && let Ok(Some((call_id, form))) = native_questions::pending_question(
                        catalog.as_ref(),
                        TurnRunId::from_uuid(uuid),
                    )
                    .await
                {
                    found_question = true;
                    let key = (AttentionKind::Question, call_id);
                    if seen_keys.insert(key.clone()) {
                        let mark = marks.get(&key);
                        items.extend(question_item(
                            form,
                            AttentionItem {
                                source_ref: key.1,
                                thread_id: tid.to_string(),
                                root_thread_id: root_id.clone(),
                                profile_id: profile_id.clone(),
                                project_title: project_title.clone(),
                                task_title: task_title.clone(),
                                subagent_title: subagent_title.clone(),
                                raised_at: row.since,
                                blocks,
                                seen_at: mark.and_then(|m| m.seen_at),
                                nudged_at: mark.and_then(|m| m.nudged_at),
                                run_id: row.run_id.clone(),
                                ..blank(AttentionKind::Question)
                            },
                        ));
                    }
                }
                if !found_question {
                    push_fallback_awaiting(
                        &mut items,
                        &mut seen_keys,
                        &marks,
                        row,
                        AttentionKind::Question,
                        ("It has a question for you", None),
                        &root_id,
                        &profile_id,
                        &project_title,
                        task_title,
                        subagent_title,
                        blocks,
                    );
                }
            }
        }
    }

    // What was put away asks nothing until it is taken out again.
    let put_away: HashSet<&str> = threads
        .iter()
        .filter(|t| {
            let record = records.get(t.thread_id.as_str());
            classify(&t.facts, record, epoch, now).0 == InboxState::Settled
        })
        .map(|t| t.thread_id.as_str())
        .collect();

    // 4. Open CLI approvals (`orch_cli_approvals`).
    for ap in cli_approvals {
        let tid = ap.thread_id.as_str();
        let profile_id = index.profile_id(tid);
        if profile_id == NOVA_PROFILE_ID || put_away.contains(tid) {
            continue;
        }
        // A coding agent's question waits in the same ledger as its approvals.
        let form = question_record(&ap).map(|(form, _)| form);
        let kind = match form {
            Some(_) => AttentionKind::Question,
            None => AttentionKind::CliApproval,
        };
        let key = (kind, ap.gate_ref.clone());
        if !seen_keys.insert(key.clone()) {
            continue;
        }
        let (root_id, project_title, task_title, subagent_title) = index.lineage(tid, records);
        let mark = marks.get(&key);
        if let Some(form) = form {
            items.extend(question_item(
                form,
                AttentionItem {
                    source_ref: ap.gate_ref,
                    thread_id: tid.to_string(),
                    blocks: blocks_for(tid, &root_id),
                    root_thread_id: root_id,
                    profile_id,
                    project_title,
                    task_title,
                    subagent_title,
                    raised_at: ap.requested_at,
                    seen_at: mark.and_then(|m| m.seen_at),
                    nudged_at: mark.and_then(|m| m.nudged_at),
                    run_id: Some(ap.run_id),
                    ..blank(AttentionKind::Question)
                },
            ));
            continue;
        }
        let ask = ApprovalAsk::of_tool(&ap.tool_name, ap.body);
        items.push(AttentionItem {
            kind: AttentionKind::CliApproval,
            source_ref: ap.gate_ref,
            thread_id: tid.to_string(),
            root_thread_id: root_id.clone(),
            profile_id,
            project_title,
            task_title,
            subagent_title,
            tool_name: Some(ap.tool_name),
            question: ask_in_brief(&ask),
            why: None,
            choices: vec![
                AttentionChoice {
                    id: "allow".into(),
                    label: "Approve".into(),
                    description: None,
                    recommended: false,
                },
                AttentionChoice {
                    id: "deny".into(),
                    label: "Decline".into(),
                    description: None,
                    recommended: false,
                },
            ],
            nova_suggestion: None,
            raised_at: ap.requested_at,
            blocks: blocks_for(tid, &root_id),
            seen_at: mark.and_then(|m| m.seen_at),
            nudged_at: mark.and_then(|m| m.nudged_at),
            run_id: Some(ap.run_id),
            question_field_id: None,
            question_open: false,
            approval: Some(ask),
        });
    }

    // 5. Open agent requests (`orch_agent_requests`: secret, link_computer).
    for req in agent_requests {
        let tid = req.thread_id.as_str();
        let profile_id = index.profile_id(tid);
        if profile_id == NOVA_PROFILE_ID {
            continue;
        }
        let (kind, question, why) = match &req.kind {
            AgentRequestKind::Secret { label, reason, .. } => (
                AttentionKind::Secret,
                label.clone(),
                (!reason.trim().is_empty()).then(|| reason.clone()),
            ),
            AgentRequestKind::EnvironmentLink { hint, .. } => (
                AttentionKind::LinkComputer,
                format!(
                    "Link computer: {}",
                    hint.as_deref().unwrap_or("remote machine")
                ),
                None,
            ),
        };
        let key = (kind, req.id.clone());
        if !seen_keys.insert(key.clone()) {
            continue;
        }
        let (root_id, project_title, task_title, subagent_title) = index.lineage(tid, records);
        let mark = marks.get(&key);
        items.push(AttentionItem {
            kind,
            source_ref: req.id,
            thread_id: tid.to_string(),
            root_thread_id: root_id.clone(),
            profile_id,
            project_title,
            task_title,
            subagent_title,
            tool_name: None,
            question,
            why,
            choices: vec![
                AttentionChoice {
                    id: "open_sheet".into(),
                    label: "Open request".into(),
                    description: None,
                    recommended: false,
                },
                AttentionChoice {
                    id: "decline".into(),
                    label: "Decline".into(),
                    description: None,
                    recommended: false,
                },
            ],
            nova_suggestion: None,
            raised_at: req.created_at,
            blocks: blocks_for(tid, &root_id),
            seen_at: mark.and_then(|m| m.seen_at),
            nudged_at: mark.and_then(|m| m.nudged_at),
            run_id: None,
            question_field_id: None,
            question_open: false,
            approval: None,
        });
    }

    // 6. Goal checks needing attention (`orch_goals`).
    for (tid, goal) in goals {
        let Some(check) = &goal.check else { continue };
        if !matches!(
            check.status,
            GoalCheckStatus::NeedsYou | GoalCheckStatus::Failed | GoalCheckStatus::AwaitingApproval
        ) {
            continue;
        }
        let profile_id = index.profile_id(tid);
        if profile_id == NOVA_PROFILE_ID {
            continue;
        }
        let source_ref = format!("goal:{tid}:{}", check.revision);
        let key = (AttentionKind::CheckFailed, source_ref.clone());
        if !seen_keys.insert(key.clone()) {
            continue;
        }
        let (root_id, project_title, task_title, subagent_title) = index.lineage(tid, records);
        let mark = marks.get(&key);
        let question = match check.status {
            GoalCheckStatus::AwaitingApproval => {
                format!("Approve goal check `{}`", check.command)
            }
            _ => format!("Goal check failed: `{}`", check.command),
        };
        items.push(AttentionItem {
            kind: AttentionKind::CheckFailed,
            source_ref,
            thread_id: tid.clone(),
            root_thread_id: root_id.clone(),
            profile_id,
            project_title,
            task_title,
            subagent_title,
            tool_name: Some("goal_check".into()),
            question,
            why: check.output_tail.clone(),
            choices: vec![
                AttentionChoice {
                    id: "retry_check".into(),
                    label: match check.status {
                        GoalCheckStatus::AwaitingApproval => "Run it",
                        _ => "Retry check",
                    }
                    .into(),
                    description: None,
                    recommended: check.status != GoalCheckStatus::AwaitingApproval,
                },
                AttentionChoice {
                    id: "open_sheet".into(),
                    label: "Inspect".into(),
                    description: None,
                    recommended: false,
                },
            ],
            nova_suggestion: None,
            raised_at: check.ran_at.unwrap_or(goal.updated_at),
            blocks: blocks_for(tid, &root_id),
            seen_at: mark.and_then(|m| m.seen_at),
            nudged_at: mark.and_then(|m| m.nudged_at),
            run_id: None,
            question_field_id: None,
            question_open: false,
            approval: None,
        });
    }

    // 7. Broken / interrupted turns on unsettled threads.
    for thread in threads {
        let tid = thread.thread_id.as_str();
        let profile_id = index.profile_id(tid);
        if profile_id == NOVA_PROFILE_ID {
            continue;
        }
        let rec = records.get(tid);
        if rec.and_then(|r| r.side_chat_of.as_ref()).is_some() {
            continue;
        }
        let (state, status) = classify(&thread.facts, rec, epoch, now);
        if state == InboxState::Settled {
            continue;
        }
        if !matches!(status, Some(InboxStatus::Failed | InboxStatus::Interrupted)) {
            continue;
        }
        let source_ref = format!("broken:{tid}:{}", thread.facts.last_activity_at);
        let key = (AttentionKind::Broken, source_ref.clone());
        if !seen_keys.insert(key.clone()) {
            continue;
        }
        let (root_id, project_title, task_title, subagent_title) = index.lineage(tid, records);
        let mark = marks.get(&key);
        let is_interrupted = status == Some(InboxStatus::Interrupted);
        let why = outcomes.get(tid).map(super::super::outcomes::in_words);
        items.push(AttentionItem {
            kind: AttentionKind::Broken,
            source_ref,
            thread_id: tid.to_string(),
            root_thread_id: root_id.clone(),
            profile_id,
            project_title,
            task_title,
            subagent_title,
            tool_name: None,
            question: if is_interrupted {
                "A restart cut it off".into()
            } else {
                "It stopped before it was done".into()
            },
            why,
            choices: vec![
                AttentionChoice {
                    id: "continue".into(),
                    label: if is_interrupted { "Continue" } else { "Retry" }.into(),
                    description: None,
                    recommended: true,
                },
                AttentionChoice {
                    id: "open_sheet".into(),
                    label: "Inspect".into(),
                    description: None,
                    recommended: false,
                },
            ],
            nova_suggestion: None,
            raised_at: thread
                .facts
                .last_ended_at
                .unwrap_or(thread.facts.last_activity_at),
            blocks: blocks_for(tid, &root_id),
            seen_at: mark.and_then(|m| m.seen_at),
            nudged_at: mark.and_then(|m| m.nudged_at),
            run_id: None,
            question_field_id: None,
            question_open: false,
            approval: None,
        });
    }

    // Blocking items first, then oldest first (ARCHITECTURE.md §9.5).
    items.sort_by(|a, b| {
        (b.blocks > 0)
            .cmp(&(a.blocks > 0))
            .then_with(|| b.blocks.cmp(&a.blocks))
            .then_with(|| a.raised_at.cmp(&b.raised_at))
    });
    Ok(items)
}

#[expect(clippy::too_many_arguments)]
fn push_fallback_awaiting(
    items: &mut Vec<AttentionItem>,
    seen_keys: &mut HashSet<(AttentionKind, String)>,
    marks: &HashMap<(AttentionKind, String), ironclaw_orchestrator::attention_marks::AttentionMark>,
    row: &AwaitingRow,
    kind: AttentionKind,
    (question, tool_name): (&str, Option<String>),
    root_id: &str,
    profile_id: &str,
    project_title: &str,
    task_title: Option<String>,
    subagent_title: Option<String>,
    blocks: u32,
) {
    let tid = row.thread_id.as_str();
    let source_ref = row
        .run_id
        .clone()
        .unwrap_or_else(|| format!("{}:{tid}", kind.as_str()));
    let key = (kind, source_ref.clone());
    if !seen_keys.insert(key.clone()) {
        return;
    }
    let mark = marks.get(&key);
    // A sign-in whose first link ran out is still one press away.
    let (choice, label) = match kind {
        AttentionKind::SignIn => ("open_sign_in", "Sign in"),
        _ => ("open_sheet", "Open"),
    };
    items.push(AttentionItem {
        kind,
        source_ref,
        thread_id: tid.to_string(),
        root_thread_id: root_id.to_string(),
        profile_id: profile_id.to_string(),
        project_title: project_title.to_string(),
        task_title,
        subagent_title,
        tool_name,
        question: question.to_string(),
        why: None,
        choices: vec![AttentionChoice {
            id: choice.into(),
            label: label.into(),
            description: None,
            recommended: false,
        }],
        nova_suggestion: None,
        raised_at: row.since,
        blocks,
        seen_at: mark.and_then(|m| m.seen_at),
        nudged_at: mark.and_then(|m| m.nudged_at),
        run_id: row.run_id.clone(),
        question_field_id: None,
        question_open: false,
        approval: None,
    });
}

/// The service a run waits for a sign-in to once its link has run out.
async fn awaited_service(
    sources: &MissionGateSources,
    caller: &ProductSurfaceCaller,
    row: &AwaitingRow,
) -> Option<String> {
    let run = uuid::Uuid::parse_str(row.run_id.as_deref()?).ok()?;
    let request = ListPendingAuthInteractionsRequest {
        scope: caller_turn_scope(caller, &row.thread_id),
        actor: TurnActor::new(caller.user_id.clone()),
    };
    let asked = sources.auth.as_ref()?;
    match asked
        .awaited_provider(request, TurnRunId::from_uuid(run))
        .await
    {
        Ok(provider) => provider.map(|p| p.as_str().to_string()),
        Err(error) => {
            tracing::debug!(%error, "could not read what a run waits to sign in to");
            None
        }
    }
}

/// A service's id as a name: with a capital.
fn capital(id: &str) -> String {
    let mut letters = id.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}
