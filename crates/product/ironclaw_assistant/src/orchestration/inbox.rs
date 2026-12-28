//! The inbox and goal views and commands (v2 stage 5, t3code's inbox).
//!
//! `inbox.list` joins, for the caller, the orchestrator's threads (profile,
//! engines of the whole delegation tree, live and recovery state), the
//! session thread list (titles, activity) and automation runs (which the
//! thread list leaves out), applies the durable pin/snooze/settle/visit
//! marks and returns rows ready to render, so the desktop app does one
//! request. `inbox.mutate` writes one mark for a thread on that list and
//! answers with the list re-read. Goals are one objective per engine thread.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex, PoisonError, Weak};

use chrono::{DateTime, Utc};
use futures::StreamExt;
use ironclaw_host_api::ids::{ActivityId, ThreadId};
use ironclaw_orchestrator::engine::{Engine, TurnCompletedListener};
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::inbox::{InboxFacts, InboxRecord, SavedTitle, classify};
use ironclaw_orchestrator::model::{Millis, ThreadRecord, now_ms};
use ironclaw_orchestrator::profiles::{ProfileOwner, ProfileRecord};
use ironclaw_product_contracts::inbound_requests::{
    ProductListAutomationsRequest, ProductListThreadsRequest,
};
use ironclaw_product_contracts::inbox::*;
use ironclaw_product_contracts::product_wire::{
    RebornAutomationRecentRunInfo, RebornAutomationRecentRunStatus,
};
use ironclaw_product_contracts::profiles::DEFAULT_PROFILE_ID;
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceQueryRequest,
};
use serde::Deserialize;
use serde_json::Value;

use super::inbox_cache::{Built, InboxCache};
use super::profiles::{self, ProfileHome};
use super::surface::scope_of;
use ironclaw_product_contracts::task_models::{
    BackgroundTask, RETITLE_EVERY_REPLIES, TASK_COMPLETE_COMMAND, TaskCompletionRequest,
    TaskCompletionResult, TaskRoute,
};

use crate::inbox_hints::InboxHintBus;
use crate::reborn_services::{
    AUTOMATIONS_VIEW, RebornListThreadsResponse, THREADS_VIEW, TIMELINE_VIEW,
};

/// One page of the session list; older threads stay reachable by search in
/// the Files and Memory pages.
const SESSION_THREADS: u32 = 100;
const AUTOMATIONS: u32 = 50;
const RUNS_PER_AUTOMATION: u32 = 5;
const IRONCLAW_RUNTIME: &str = "ironclaw";

/// What the joins collect per thread before classification.
struct Draft {
    title: Option<String>,
    profile_id: String,
    engines: Vec<InboxEngine>,
    facts: InboxFacts,
    parent_thread_id: Option<String>,
    automation: bool,
}

fn millis(at: Option<DateTime<Utc>>) -> Option<Millis> {
    at.map(|t| t.timestamp_millis())
}

fn ironclaw_engine() -> InboxEngine {
    InboxEngine {
        runtime_id: IRONCLAW_RUNTIME.into(),
        provider: None,
        model: None,
    }
}

async fn query_view(
    inner: &Arc<dyn ProductSurface>,
    caller: &ProductSurfaceCaller,
    view_id: &str,
    input: Value,
) -> Result<Value, ProductSurfaceError> {
    let page = inner
        .query(
            caller.clone(),
            ProductSurfaceQueryRequest {
                view_id: view_id.to_string(),
                input,
                cursor: None,
                limit: None,
            },
        )
        .await?;
    Ok(page.items.into_iter().next().unwrap_or(Value::Null))
}

/// Recent automation runs that reached a thread, newest first per automation.
async fn automation_runs(
    inner: &Arc<dyn ProductSurface>,
    caller: &ProductSurfaceCaller,
) -> Vec<(String, RebornAutomationRecentRunInfo)> {
    let request = ProductListAutomationsRequest {
        limit: Some(AUTOMATIONS),
        run_limit: Some(RUNS_PER_AUTOMATION),
        include_completed: true,
    };
    let input = match serde_json::to_value(request) {
        Ok(input) => input,
        Err(error) => {
            tracing::debug!(%error, "inbox automations request did not encode");
            return Vec::new();
        }
    };
    // Automations are optional: a deployment without them still has an inbox.
    let doc = match query_view(inner, caller, AUTOMATIONS_VIEW.id, input).await {
        Ok(doc) => doc,
        Err(error) => {
            tracing::debug!(?error, "inbox skips automation runs");
            return Vec::new();
        }
    };
    #[derive(Deserialize)]
    struct Automation {
        #[serde(default)]
        name: String,
        #[serde(default)]
        recent_runs: Vec<RebornAutomationRecentRunInfo>,
    }
    #[derive(Deserialize)]
    struct Automations {
        #[serde(default)]
        automations: Vec<Automation>,
    }
    match serde_json::from_value::<Automations>(doc) {
        Ok(list) => list
            .automations
            .into_iter()
            .flat_map(|a| {
                let name = a.name;
                a.recent_runs
                    .into_iter()
                    .map(move |run| (name.clone(), run))
            })
            .collect(),
        Err(error) => {
            tracing::debug!(%error, "inbox could not read automation runs");
            Vec::new()
        }
    }
}

fn group(state: InboxState) -> u8 {
    match state {
        InboxState::Pinned => 0,
        InboxState::Inbox | InboxState::Working => 1,
        InboxState::Snoozed => 2,
        InboxState::Settled => 3,
    }
}

/// Pinned by pin time, the main list by recency, snoozed by wake time,
/// settled newest first.
fn sort_rows(rows: &mut [InboxRow], records: &HashMap<String, InboxRecord>) {
    let pinned_at = |r: &InboxRow| {
        records
            .get(&r.thread_id)
            .and_then(|rec| rec.pinned_at)
            .unwrap_or(0)
    };
    rows.sort_by(|a, b| {
        group(a.state)
            .cmp(&group(b.state))
            .then_with(|| match a.state {
                InboxState::Pinned => pinned_at(a).cmp(&pinned_at(b)),
                InboxState::Snoozed => a.snooze_until.cmp(&b.snooze_until),
                InboxState::Settled => b.settled_at.cmp(&a.settled_at),
                _ => b.last_activity_at.cmp(&a.last_activity_at),
            })
            .then_with(|| a.thread_id.cmp(&b.thread_id))
    });
}

/// A subagent waiting on the person brings every thread above it back from
/// the Working shelf to the inbox: the sidebar folds subagents under their
/// parent, and the parent's row is where the person sees "1 needs you".
/// Statuses stay each thread's own, so the parent's line counts only the
/// threads that really wait, and a working parent still reads as working.
fn surface_waiting_subagents(rows: &mut [InboxRow]) {
    let parents: HashMap<String, String> = rows
        .iter()
        .filter_map(|r| Some((r.thread_id.clone(), r.parent_thread_id.clone()?)))
        .collect();
    let mut waiting_above = std::collections::HashSet::new();
    for row in rows.iter() {
        if row.status != Some(InboxStatus::NeedsInput) {
            continue;
        }
        let mut at = row.parent_thread_id.as_ref();
        // Delegation is at most a few levels deep; the set ends a cycle.
        while let Some(parent) = at {
            if !waiting_above.insert(parent.clone()) {
                break;
            }
            at = parents.get(parent);
        }
    }
    for row in rows.iter_mut() {
        if !waiting_above.contains(&row.thread_id) {
            continue;
        }
        if row.state == InboxState::Working {
            row.state = InboxState::Inbox;
        }
    }
}

/// Threads that are no chat the person keeps: a linked computer's hidden
/// parent (`peer-link-<device>`) and an outside agent's MCP session thread
/// (`outside-agent-<device>-<session>`, which has no conversation, so
/// opening it was a 404).
pub(super) fn is_hidden_parent(thread_id: &str) -> bool {
    ironclaw_orchestrator::peer::is_link_thread_id(thread_id)
        || ironclaw_orchestrator::peer::is_outside_agent_thread_id(thread_id)
}

/// A hidden parent ([`is_hidden_parent`]) has no row. Its children (what
/// that computer or outside agent delegated here) stay, each a top-level
/// row of its own instead of folding under a parent nobody sees.
fn hide_parent_only_threads(drafts: &mut HashMap<String, Draft>) {
    drafts.retain(|id, _| !is_hidden_parent(id));
    for draft in drafts.values_mut() {
        if draft
            .parent_thread_id
            .as_deref()
            .is_some_and(is_hidden_parent)
        {
            draft.parent_thread_id = None;
        }
    }
}

/// What the stores say of a caller's inbox, as the read model keeps it.
pub(super) struct Joined {
    /// Classified and sorted; `title_pending` is set when read.
    rows: Vec<InboxRow>,
    /// Picker order. Their folders' branch and logo are read when read.
    profiles: Vec<ProfileRecord>,
}

pub(super) type InboxReadModel = InboxCache<Joined>;

/// The caller's inbox: the stores' join from the read model when it is
/// current (rebuilt otherwise), with what only this process and the disk
/// know laid over it now.
pub(super) async fn list(
    engine: &Engine,
    home: Option<&ProfileHome>,
    inner: &Arc<dyn ProductSurface>,
    caller: &ProductSurfaceCaller,
    cache: &InboxReadModel,
    hints: &InboxHintBus,
) -> Result<InboxListResponse, ProductSurfaceError> {
    let joined = cache
        .get_or_build(caller, hints, || join(engine, inner, caller))
        .await?;
    let mut rows = joined.rows.clone();
    for row in &mut rows {
        row.title_pending =
            ThreadId::new(row.thread_id.as_str()).is_ok_and(|id| engine.after_turn_busy(&id));
    }
    let last_used_profile_id = joined
        .profiles
        .first()
        .filter(|r| r.last_used_at.is_some())
        .map(|r| r.profile_id.to_string());
    let profiles = joined
        .profiles
        .iter()
        .cloned()
        .map(|record| inbox_profile(home, record))
        .collect();
    Ok(InboxListResponse {
        rows,
        profiles,
        last_used_profile_id,
    })
}

/// Join the stores into the caller's inbox. The reads do not depend on each
/// other, so they run together rather than one after the other.
async fn join(
    engine: &Engine,
    inner: &Arc<dyn ProductSurface>,
    caller: &ProductSurfaceCaller,
) -> Result<Built<Joined>, ProductSurfaceError> {
    let store = engine.store();
    let owner = ProfileOwner::from(&scope_of(caller));
    let internal = ProductSurfaceError::internal_from;
    let request = ProductListThreadsRequest::default().set_limit(SESSION_THREADS);
    let input = serde_json::to_value(request).map_err(ProductSurfaceError::internal_from)?;
    let (
        threads,
        records,
        epoch,
        profile_records,
        imported,
        worktree_branches,
        moves,
        sessions,
        runs,
    ) = tokio::join!(
        store.inbox_threads(&owner),
        store.inbox_records(&owner),
        store.inbox_epoch(),
        store.profiles(&owner),
        store.imported_thread_sources(&owner),
        store.live_worktree_branches(),
        store.thread_moves(&owner),
        query_view(inner, caller, THREADS_VIEW.id, input),
        automation_runs(inner, caller),
    );
    let threads = threads.map_err(internal)?;
    let records = records.map_err(internal)?;
    let epoch = epoch.map_err(internal)?;
    let profile_records = profile_records.map_err(internal)?;
    let imported = imported.map_err(internal)?;
    let worktree_branches = worktree_branches.map_err(internal)?;
    let moves = moves.map_err(internal)?;
    let sessions: RebornListThreadsResponse =
        serde_json::from_value(sessions?).map_err(ProductSurfaceError::internal_from)?;

    let mut drafts: HashMap<String, Draft> = HashMap::new();
    for t in threads {
        drafts.insert(
            t.thread_id.to_string(),
            Draft {
                title: t.title,
                profile_id: t
                    .profile_id
                    .map_or_else(|| DEFAULT_PROFILE_ID.to_string(), |p| p.to_string()),
                engines: t.engines,
                facts: t.facts,
                parent_thread_id: t.parent_thread_id.map(|p| p.to_string()),
                automation: false,
            },
        );
    }
    for s in sessions.threads {
        let activity = millis(s.updated_at.or(s.created_at)).unwrap_or(0);
        let draft = drafts
            .entry(s.thread_id.to_string())
            .or_insert_with(|| Draft {
                title: None,
                profile_id: DEFAULT_PROFILE_ID.into(),
                engines: vec![ironclaw_engine()],
                facts: InboxFacts {
                    last_activity_at: activity,
                    ..InboxFacts::default()
                },
                parent_thread_id: None,
                automation: false,
            });
        // The list route computes titles; the engine's copy may be stale.
        // Not a delegated child's: it keeps the title its parent gave it,
        // where the list route would show its brief's first words.
        let delegated = draft.parent_thread_id.is_some() && draft.title.is_some();
        if !delegated && s.title.as_deref().is_some_and(|t| !t.trim().is_empty()) {
            draft.title = s.title;
        }
        draft.facts.last_activity_at = draft.facts.last_activity_at.max(activity);
    }
    for (name, run) in runs {
        let Some(thread_id) = run.thread_id else {
            continue;
        };
        let submitted = run.submitted_at.timestamp_millis();
        let ended = millis(run.completed_at);
        let draft = drafts
            .entry(thread_id.to_string())
            .or_insert_with(|| Draft {
                title: None,
                profile_id: DEFAULT_PROFILE_ID.into(),
                engines: vec![ironclaw_engine()],
                facts: InboxFacts::default(),
                parent_thread_id: None,
                automation: true,
            });
        draft.automation = true;
        if draft.title.is_none() && !name.trim().is_empty() {
            draft.title = Some(name);
        }
        let f = &mut draft.facts;
        f.last_activity_at = f.last_activity_at.max(ended.unwrap_or(submitted));
        f.last_ended_at = f.last_ended_at.max(ended);
        f.running |= run.status == RebornAutomationRecentRunStatus::Running;
        f.failed |= run.status == RebornAutomationRecentRunStatus::Error;
    }

    hide_parent_only_threads(&mut drafts);
    let now = now_ms();
    // The one thing the clock alone changes: a snooze coming due.
    let wakes_at = records
        .values()
        .filter_map(|r| r.snooze_until)
        .filter(|until| *until > now)
        .min();
    let mut rows: Vec<InboxRow> = drafts
        .into_iter()
        .map(|(thread_id, d)| {
            let record = records.get(&thread_id);
            let (state, status) = classify(&d.facts, record, epoch, now);
            InboxRow {
                // A generated title wins over the first-message one.
                title: record.and_then(|r| r.title.clone()).or(d.title),
                profile_id: d.profile_id,
                state,
                status,
                engines: d.engines,
                last_activity_at: d.facts.last_activity_at,
                snooze_until: (state == InboxState::Snoozed)
                    .then(|| record.and_then(|r| r.snooze_until))
                    .flatten(),
                settled_at: (state == InboxState::Settled)
                    .then(|| record.and_then(|r| r.settled_at))
                    .flatten(),
                limit_reset_at: d.facts.limit_reset_at,
                working_since: d.facts.working_since.filter(|_| d.facts.running),
                parent_thread_id: d.parent_thread_id,
                automation: d.automation,
                // Set on every read ([`list`]): the titler says, not a store.
                title_pending: false,
                imported: imported.get(&thread_id).map(|i| i.source.clone()),
                imported_app: imported.get(&thread_id).and_then(|i| i.app),
                worktree_branch: worktree_branches.get(&thread_id).cloned(),
                side_chat_of: record.and_then(|r| r.side_chat_of.clone()),
                moved_to: moves.get(&thread_id).cloned(),
                thread_id,
            }
        })
        .collect();
    surface_waiting_subagents(&mut rows);
    sort_rows(&mut rows, &records);

    Ok(Built {
        joined: Joined {
            rows,
            profiles: profile_records,
        },
        wakes_at,
    })
}

/// A profile as the inbox shows it; its folder's branch and logo are read
/// from disk here.
fn inbox_profile(home: Option<&ProfileHome>, record: ProfileRecord) -> InboxProfile {
    let last_used_at = record.last_used_at;
    let section = record.settings.section.clone();
    let (git_branch, display_name, profile_id, folder, icon_revision) = match home {
        Some(home) => {
            let info = profiles::info(home, record);
            let icon_revision = super::profile_icon::revision(Path::new(&info.effective_folder));
            (
                info.git_branch,
                info.settings.display_name,
                info.profile_id,
                Some(info.effective_folder),
                icon_revision,
            )
        }
        None => (
            None,
            record.settings.display_name,
            record.profile_id.to_string(),
            None,
            None,
        ),
    };
    InboxProfile {
        profile_id,
        display_name,
        git_branch,
        last_used_at,
        folder,
        icon_revision,
        section,
    }
}

/// Write one mark on a thread of the caller's inbox, then re-read it.
pub(super) async fn mutate(
    engine: &Engine,
    home: Option<&ProfileHome>,
    inner: &Arc<dyn ProductSurface>,
    caller: &ProductSurfaceCaller,
    cache: &InboxReadModel,
    hints: &InboxHintBus,
    request: InboxMutationRequest,
) -> Result<Result<InboxListResponse, OrchestratorError>, ProductSurfaceError> {
    let thread = match ThreadId::new(request.thread_id.as_str()) {
        Ok(id) => id,
        Err(error) => return Ok(Err(error.into())),
    };
    // Only a thread the caller can see gets a record.
    let before = list(engine, home, inner, caller, cache, hints).await?;
    if !before.rows.iter().any(|r| r.thread_id == request.thread_id) {
        return Ok(Err(OrchestratorError::not_found(
            "thread_not_found",
            format!("No thread {thread} for this user."),
        )));
    }
    let owner = ProfileOwner::from(&scope_of(caller));
    let store = engine.store();
    let written = match request.action {
        InboxAction::MarkSideChat | InboxAction::UnmarkSideChat => {
            // The parent is one of the caller's own threads too.
            let parent = match (request.action, request.side_chat_of.as_deref()) {
                (InboxAction::UnmarkSideChat, _) => None,
                (_, Some(parent)) if before.rows.iter().any(|r| r.thread_id == parent) => {
                    // One level only, so links never form a chain or a cycle
                    // that would hide every thread in it.
                    let nested = before.rows.iter().any(|r| {
                        (r.thread_id == parent && r.side_chat_of.is_some())
                            || r.side_chat_of.as_deref() == Some(request.thread_id.as_str())
                    });
                    if nested {
                        return Ok(Err(OrchestratorError::invalid(
                            "a side chat hangs off a top-level thread: the parent is itself a \
                             side chat, or this thread already has side chats",
                        )));
                    }
                    match ThreadId::new(parent) {
                        Ok(id) => Some(id),
                        Err(error) => return Ok(Err(error.into())),
                    }
                }
                (_, Some(parent)) => {
                    return Ok(Err(OrchestratorError::not_found(
                        "thread_not_found",
                        format!("No thread {parent} for this user."),
                    )));
                }
                (_, None) => {
                    return Ok(Err(OrchestratorError::invalid(
                        "mark_side_chat needs `side_chat_of`, another thread of yours",
                    )));
                }
            };
            store
                .inbox_set_side_chat(&owner, &thread, parent.as_ref(), now_ms())
                .await
        }
        action => {
            let cared = match action {
                InboxAction::HandToNova => store.care_begin(&thread, now_ms()).await,
                InboxAction::TakeFromNova => store.care_end(&thread, now_ms()).await,
                _ => Ok(()),
            };
            if let Err(error) = cared {
                return Ok(Err(error));
            }
            store
                .inbox_mark(&owner, &thread, action, request.until, now_ms())
                .await
        }
    };
    // Whatever the write did, the answer is read back from the stores.
    cache.invalidate(&owner);
    if let Err(error) = written {
        return Ok(Err(error));
    }
    list(engine, home, inner, caller, cache, hints)
        .await
        .map(Ok)
}

const TITLE_SYSTEM_PROMPT: &str = include_str!("../../prompts/thread_title.md");
const TITLE_MAX_CHARS: usize = 80;
/// Each message given to the title model, and how many of them.
const TITLE_MESSAGE_CHARS: usize = 600;
const TITLE_MESSAGES: usize = 6;
/// Timeline pages read back to find them past long tool runs.
const TITLE_PAGE_SIZE: u32 = 200;
const TITLE_MAX_PAGES: usize = 5;
/// Room for reasoning models, which think before they write the title.
const TITLE_MAX_TOKENS: u32 = 400;

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum TitleMessageKind {
    User,
    Assistant,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct TitleMessage {
    kind: TitleMessageKind,
    #[serde(default)]
    content: Option<String>,
}

#[derive(Deserialize, Default)]
struct TitleTimeline {
    #[serde(default)]
    messages: Vec<TitleMessage>,
    #[serde(default)]
    next_cursor: Option<String>,
}

pub(super) fn clip_chars(text: &str, max: usize) -> &str {
    text.char_indices()
        .nth(max)
        .map_or(text, |(at, _)| &text[..at])
}

/// The text of a user message or reply; tool and system rows have none.
fn exchange_text(m: &TitleMessage) -> Option<&str> {
    if !matches!(m.kind, TitleMessageKind::User | TitleMessageKind::Assistant) {
        return None;
    }
    m.content
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
}

/// The current title, if any, and the latest messages, oldest first.
fn title_prompt(recent: &[TitleMessage], current: Option<&str>) -> String {
    let mut prompt = match current {
        Some(title) => format!("Current title:\n{title}\n\nLatest messages:"),
        None => "Messages:".to_string(),
    };
    for m in recent {
        let who = if m.kind == TitleMessageKind::User {
            "User"
        } else {
            "Assistant"
        };
        let text = exchange_text(m).unwrap_or_default();
        prompt.push_str(&format!(
            "\n\n{who}:\n{}",
            clip_chars(text, TITLE_MESSAGE_CHARS)
        ));
    }
    prompt
}

/// One line, no wrapping quotes or trailing period, bounded.
fn clean_title(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line
        .trim_start_matches(|c: char| c == '#' || c.is_whitespace())
        .trim_start_matches("Title:")
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '*' | '“' | '”'))
        .trim_end_matches('.')
        .trim();
    (!line.is_empty()).then(|| clip_chars(line, TITLE_MAX_CHARS).trim().to_string())
}

/// The earliest user message read, as a title.
fn first_message_title(recent: &[TitleMessage]) -> Option<String> {
    recent
        .iter()
        .filter(|m| m.kind == TitleMessageKind::User)
        .find_map(|m| exchange_text(m).and_then(title_of_message))
}

/// A thread's name from a message that opened it: an automation's own name,
/// or the first words of what was typed.
fn title_of_message(words: &str) -> Option<String> {
    clean_title(ironclaw_orchestrator::schedules::run_title(words).unwrap_or(words))
}

/// Call a thread by the first words sent to it, until its first reply lets
/// the title model name it: a long first turn left it "Untitled project" the
/// whole time it worked. A thread with a name, or one its parent named,
/// keeps it.
pub(super) async fn name_from_first_words(
    engine: &Engine,
    scope: &ironclaw_orchestrator::model::ThreadScope,
    thread: &ThreadId,
    words: &str,
) -> Result<(), OrchestratorError> {
    let store = engine.store();
    let owner = ProfileOwner::from(scope);
    // A side chat's first message carries the conversation it came from.
    let typed = ironclaw_orchestrator::handoff::strip_context(words).unwrap_or(words);
    let Some(title) = title_of_message(typed) else {
        return Ok(());
    };
    if store.inbox_title(&owner, thread).await?.is_some()
        || store.task_for_child(thread).await?.is_some()
        || store.completed_replies(thread).await? > 0
    {
        return Ok(());
    }
    // No count: the first reply asks the title model.
    let title = SavedTitle {
        title,
        replies: None,
    };
    store
        .inbox_set_title(&owner, thread, &title, None, now_ms())
        .await?;
    Ok(())
}

/// Ask the "Thread titles" task model. `Ok(None)`: no model is set or it
/// gave no usable line.
async fn generate_title(
    surface: &dyn ProductSurface,
    caller: ProductSurfaceCaller,
    recent: &[TitleMessage],
    current: Option<&str>,
) -> Result<Option<String>, ProductSurfaceError> {
    let completion = TaskCompletionRequest {
        task: BackgroundTask::ThreadTitles,
        on: TaskRoute::Own,
        system: TITLE_SYSTEM_PROMPT.to_string(),
        prompt: title_prompt(recent, current),
        max_tokens: TITLE_MAX_TOKENS,
    };
    let response = surface
        .invoke(
            caller,
            ProductSurfaceInvokeRequest {
                operation_id: TASK_COMPLETE_COMMAND.capability_id()?,
                input: serde_json::to_value(completion)
                    .map_err(ProductSurfaceError::internal_from)?,
                activity_id: ActivityId::new(),
            },
        )
        .await?;
    let result: TaskCompletionResult =
        serde_json::from_value(response.output).map_err(ProductSurfaceError::internal_from)?;
    Ok(result.text.as_deref().and_then(clean_title))
}

/// The last [`TITLE_MESSAGES`] user messages and replies, oldest first,
/// paging back through the timeline past tool rows. The read is scoped to
/// the thread's owner.
async fn recent_exchange(
    surface: &dyn ProductSurface,
    caller: &ProductSurfaceCaller,
    thread: &ThreadId,
) -> Result<Vec<TitleMessage>, ProductSurfaceError> {
    let mut recent: Vec<TitleMessage> = Vec::new();
    let mut cursor = None;
    for _ in 0..TITLE_MAX_PAGES {
        let page = surface
            .query(
                caller.clone(),
                ProductSurfaceQueryRequest {
                    view_id: TIMELINE_VIEW.id.to_string(),
                    input: serde_json::json!({
                        "thread_id": thread.as_str(),
                        "limit": TITLE_PAGE_SIZE,
                    }),
                    cursor: cursor.take(),
                    limit: None,
                },
            )
            .await?;
        let next_page = page.next_cursor;
        let timeline = page
            .items
            .into_iter()
            .next()
            .map(serde_json::from_value::<TitleTimeline>)
            .transpose()
            .map_err(ProductSurfaceError::internal_from)?
            .unwrap_or_default(); // silent-ok: no page item is a thread with no messages yet
        // Each page runs oldest first and is older than the one before.
        let mut older: Vec<TitleMessage> = timeline
            .messages
            .into_iter()
            .filter(|m| exchange_text(m).is_some())
            .collect();
        older.append(&mut recent);
        recent = older;
        cursor = timeline.next_cursor.or(next_page);
        if recent.len() >= TITLE_MESSAGES || cursor.is_none() {
            break;
        }
    }
    let keep = recent.len().saturating_sub(TITLE_MESSAGES);
    recent.drain(..keep);
    Ok(recent)
}

/// Titles threads on the "Thread titles" task model as their turns
/// complete: after the first reply, then every [`RETITLE_EVERY_REPLIES`]
/// replies, so the title follows the topic. Replies are counted from the
/// orchestrator's turn log, so the count survives capped CLI histories and
/// provider switches, and titles come with no window open.
pub(super) struct ThreadTitler {
    engine: Weak<Engine>,
    /// The orchestrating surface: its timeline reads stitch CLI and
    /// switched-provider threads.
    surface: Weak<dyn ProductSurface>,
    /// Threads with a title call running, and whether another turn
    /// completed meanwhile (the call then runs again once it ends).
    running: StdMutex<HashMap<ThreadId, bool>>,
    /// Told when a title is saved (it lands after the turn's own hint).
    hints: Option<Arc<crate::inbox_hints::InboxHintBus>>,
}

/// Replies this recent are checked at startup: the journal replays turns
/// that ended during a crash before the titler is wired.
const STARTUP_SCAN_MS: Millis = 24 * 60 * 60 * 1000;
/// How long after a start that check waits: the person's first screen and
/// first message have the computer to themselves.
pub(super) const STARTUP_SCAN_AFTER: std::time::Duration = std::time::Duration::from_secs(5);
/// How many threads it checks at a time.
const STARTUP_SCAN_AT_ONCE: usize = 2;

impl ThreadTitler {
    fn new(
        engine: Weak<Engine>,
        surface: Weak<dyn ProductSurface>,
        hints: Option<Arc<crate::inbox_hints::InboxHintBus>>,
    ) -> Self {
        Self {
            engine,
            surface,
            running: StdMutex::new(HashMap::new()),
            hints,
        }
    }

    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<ThreadId, bool>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run the title check for `thread`, or mark it for one more pass when
    /// a check is already running.
    fn schedule(self: &Arc<Self>, thread: ThreadRecord) {
        if self.claim(&thread.thread_id) {
            let titler = Arc::clone(self);
            tokio::spawn(async move { titler.check(&thread).await });
        }
    }

    /// Whether the caller is to [`Self::check`] the thread; if not, the check
    /// already running does it once more.
    fn claim(&self, thread: &ThreadId) -> bool {
        let mut running = self.running();
        if let Some(again) = running.get_mut(thread) {
            *again = true;
            return false;
        }
        running.insert(thread.clone(), false);
        true
    }

    /// Title a claimed thread, again for as long as turns completed meanwhile.
    async fn check(&self, thread: &ThreadRecord) {
        loop {
            let titled = self.title_if_due(thread).await;
            if let (Ok(Some(_)), Some(hints)) = (&titled, &self.hints) {
                let (scope, id) = (&thread.scope, thread.thread_id.as_str());
                let user = Some(scope.user_id.clone());
                hints.notify(scope.tenant_id.clone(), user, Some(id.to_string()));
            } else if let Err(error) = titled {
                tracing::debug!(?error, "thread title skipped");
            }
            let mut running = self.running();
            match running.get_mut(&thread.thread_id) {
                Some(again) if *again => *again = false,
                _ => {
                    running.remove(&thread.thread_id);
                    break;
                }
            }
        }
    }

    /// Check the threads whose latest reply no title was made for, a few at a
    /// time. The engine is held for one thread at a time, so a shutdown ends it.
    async fn scan_recent(self: Arc<Self>) -> Result<(), OrchestratorError> {
        let Some(engine) = self.engine.upgrade() else {
            return Ok(()); // silent-ok: the backend is shutting down
        };
        let since = now_ms() - STARTUP_SCAN_MS;
        let due = engine
            .store()
            .threads_due_a_title(since, RETITLE_EVERY_REPLIES as i64)
            .await?;
        drop(engine);
        futures::stream::iter(due)
            .for_each_concurrent(STARTUP_SCAN_AT_ONCE, |id| self.check_by_id(id))
            .await;
        Ok(())
    }

    async fn check_by_id(&self, id: ThreadId) {
        let Some(engine) = self.engine.upgrade() else {
            return; // silent-ok: the backend is shutting down
        };
        match engine.store().thread(&id).await {
            Ok(Some(thread)) if self.claim(&id) => self.check(&thread).await,
            Ok(_) => {}
            Err(error) => {
                tracing::debug!(%error, thread_id = %id, "thread not read for its title");
            }
        }
    }

    /// Title the thread now if it is due: by the task model, or from the
    /// first message while none answers. `Ok(None)`: nothing was due, there
    /// was nothing to name it from, or another writer saved first.
    async fn title_if_due(
        &self,
        thread: &ThreadRecord,
    ) -> Result<Option<String>, ProductSurfaceError> {
        let (Some(engine), Some(surface)) = (self.engine.upgrade(), self.surface.upgrade()) else {
            return Ok(None); // silent-ok: the backend is shutting down
        };
        let store = engine.store();
        let id = &thread.thread_id;
        // A delegated child keeps the title its parent gave it.
        if store
            .task_for_child(id)
            .await
            .map_err(ProductSurfaceError::internal_from)?
            .is_some()
        {
            return Ok(None);
        }
        let owner = ProfileOwner::from(&thread.scope);
        let saved = store
            .inbox_title(&owner, id)
            .await
            .map_err(ProductSurfaceError::internal_from)?;
        let replies = store
            .completed_replies(id)
            .await
            .map_err(ProductSurfaceError::internal_from)?;
        let due = match &saved {
            None => replies >= 1,
            // A title saved before the count existed is checked now.
            Some(s) => s
                .replies
                .is_none_or(|at| replies - at >= RETITLE_EVERY_REPLIES as i64),
        };
        if !due {
            return Ok(None);
        }
        let caller = ProductSurfaceCaller::new(
            thread.scope.tenant_id.clone(),
            thread.scope.user_id.clone(),
            thread.scope.agent_id.clone(),
            thread.scope.project_id.clone(),
        );
        let recent = recent_exchange(surface.as_ref(), &caller, id).await?;
        let has = |kind| recent.iter().any(|m| m.kind == kind);
        // A first title needs the person's words, not the reply alone.
        if !has(TitleMessageKind::Assistant) || (saved.is_none() && !has(TitleMessageKind::User)) {
            return Ok(None);
        }
        let current = saved.as_ref().map(|s| s.title.as_str());
        let generated = generate_title(surface.as_ref(), caller, &recent, current)
            .await
            .unwrap_or_else(|error| {
                tracing::debug!(?error, "title model failed");
                None // silent-ok: the thread keeps its name until the next reply
            });
        // No title model is set, or it gave nothing: the thread keeps its
        // title, or gets the person's words for one (a CLI thread has no
        // other). The count says that this reply was asked about: the next
        // one asks again, a restart does not.
        let asked = replies - RETITLE_EVERY_REPLIES as i64 + 1;
        let (title, counted, new) = match (generated, &saved) {
            (Some(title), _) => (title, replies, true),
            (None, Some(saved)) => (saved.title.clone(), asked, false),
            (None, None) => match first_message_title(&recent) {
                Some(title) => (title, asked, true),
                None => return Ok(None),
            },
        };
        let next = SavedTitle {
            title,
            replies: Some(counted),
        };
        let read = saved.and_then(|s| s.replies);
        let written = store
            .inbox_set_title(&owner, id, &next, read, now_ms())
            .await
            .map_err(ProductSurfaceError::internal_from)?;
        Ok((written && new).then_some(next.title))
    }
}

/// Title `engine`'s threads as their turns complete, reading through the
/// orchestrating `surface`. Weak handles: the engine keeps the listener for
/// the life of the process. What no titler saw is looked for `scan_after`.
pub(super) fn title_on_completion(
    engine: &Arc<Engine>,
    surface: &Arc<dyn ProductSurface>,
    hints: Option<Arc<crate::inbox_hints::InboxHintBus>>,
    scan_after: std::time::Duration,
) -> Arc<ThreadTitler> {
    let titler = Arc::new(ThreadTitler::new(
        Arc::downgrade(engine),
        Arc::downgrade(surface),
        hints,
    ));
    engine.set_turn_listener(Arc::new(TitleOnCompletion(Arc::clone(&titler))));
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        let scan = Arc::clone(&titler);
        runtime.spawn(async move {
            tokio::time::sleep(scan_after).await;
            if let Err(error) = scan.scan_recent().await {
                tracing::warn!(%error, "startup title scan failed");
            }
        });
    }
    titler
}

/// Spawns the title work so the journal observer is not held up.
struct TitleOnCompletion(Arc<ThreadTitler>);

impl TurnCompletedListener for TitleOnCompletion {
    fn turn_completed(&self, thread: &ThreadRecord) {
        self.0.schedule(thread.clone());
    }

    fn busy(&self, thread: &ThreadId) -> bool {
        self.0.running().contains_key(thread)
    }
}

pub(super) async fn goal(
    engine: &Engine,
    caller: &ProductSurfaceCaller,
    raw_thread: &str,
) -> Result<ThreadGoalResponse, OrchestratorError> {
    let thread = ThreadId::new(raw_thread)?;
    engine.owned_thread(&thread, &scope_of(caller)).await?;
    Ok(ThreadGoalResponse {
        thread_id: thread.to_string(),
        goal: engine.store().goal(&thread).await?,
    })
}

pub(super) async fn set_goal(
    engine: &Engine,
    caller: &ProductSurfaceCaller,
    request: ThreadGoalSetRequest,
) -> Result<ThreadGoalResponse, OrchestratorError> {
    let thread = ThreadId::new(request.thread_id.as_str())?;
    engine.owned_thread(&thread, &scope_of(caller)).await?;
    let store = engine.store();
    let now = now_ms();
    // Objective/status first (that creates the goal), then its check, then
    // the action; an empty request clears the goal.
    if request.is_clear() {
        // A cleared goal's check must not keep running.
        engine.stop_goal_check(&thread).await?;
    }
    let mut goal = if request.objective.is_some() || request.status.is_some() || request.is_clear()
    {
        store
            .set_goal(&thread, request.objective.as_deref(), request.status, now)
            .await?
    } else {
        store.goal(&thread).await?
    };
    if let Some(check) = &request.check {
        goal = engine.set_goal_check(&thread, Some(check), now).await?;
    } else if request.clear_check {
        goal = engine.set_goal_check(&thread, None, now).await?;
    }
    if let Some(action) = request.check_action {
        goal = store
            .goal_check_action(&thread, action, request.check_revision, now)
            .await?;
    }
    Ok(ThreadGoalResponse {
        thread_id: thread.to_string(),
        goal,
    })
}

#[cfg(test)]
#[path = "inbox_tests.rs"]
mod tests;
