//! Mission Control joined read model (`mission.map`, `mission.attention`,
//! `mission.ledger`) and commands (`mission.attention.mark`,
//! `mission.project.mark_read`, `mission.project.settle`, `mission.start`,
//! `mission.nova.thread`, `mission.present`, `mission.read_answer`).
//!
//! Architecture invariants (ARCHITECTURE.md):
//! - `mission.map` selects ALL unsettled/open work without the inbox's 100-row
//!   recency page cap. Settled work leaves the map and becomes core notches +
//!   the paginated searchable `mission.ledger`.
//! - `mission.attention` is derived on read across all five live gate stores
//!   (native approvals, native auth, native `ask_user`, CLI approvals, agent
//!   requests, failed goal checks, broken turns) joined with `orch_attention_marks`.
//! - `forbids_preselect()` kinds (approval, cli_approval, sign_in, secret,
//!   link_computer) NEVER carry `recommended = true` or `nova_suggestion`.
//! - Projects started by Nova (`origin = Nova`) need the person's word (their
//!   own message, or the proposal they confirmed), and then run at their
//!   profile's own access mode, like one the person starts.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_host_api::turn::TurnScope;
use ironclaw_orchestrator::care::CareState;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::inbox::{InboxRecord, InboxThread, classify};
use ironclaw_orchestrator::mission_reads::MissionTaskEdge;
use ironclaw_orchestrator::model::{Millis, ProfileId, TaskStatus, now_ms};
use ironclaw_orchestrator::outcomes::OutcomeRecord;
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_orchestrator::rules::RuleRecord;
use ironclaw_product_contracts::inbox::{InboxEngine, InboxState, InboxStatus};
use ironclaw_product_contracts::mission::*;
use ironclaw_product_contracts::profiles::{DEFAULT_PROFILE_ID, NOVA_PROFILE_ID};
use ironclaw_product_contracts::surface::{
    ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceValidationCode,
};
use ironclaw_turns::ExternalToolCatalog;

use super::ahead;
use super::inbox::is_hidden_parent;
use super::outcomes::in_words;
use super::profiles::{self, ProfileHome};
use super::surface::scope_of;
use crate::approval_interaction::ApprovalInteractionService;
use crate::auth_interaction::AuthInteractionService;
use crate::mission_hints::MissionHintBus;

/// Idle duration after which an unpinned project needing nothing parks (48 h).
const DEFAULT_PARK_IDLE_MS: Millis = 48 * 60 * 60 * 1000;
/// How far back what the person decided is shown with its work, how much of it
/// one read looks at, and how much one project carries.
const DECIDED_FOR_MS: Millis = 30 * 24 * 3_600_000;
const DECIDED_MAX: u32 = 200;
const DECIDED_SHOWN: usize = 3;
/// How far back results nobody has seen are told of, besides each last one.
const EARLIER_FOR_MS: Millis = 30 * 24 * 3_600_000;
/// Window for profile core notches (14 days).
const NOTCH_WINDOW_MS: Millis = 14 * 24 * 60 * 60 * 1000;
/// Context-fill percentage threshold that raises a static warm heat ring.
const HEAT_CONTEXT_PCT_THRESHOLD: f64 = 80.0;
const DEFAULT_LEDGER_LIMIT: usize = 50;
const MAX_LEDGER_LIMIT: usize = 200;

/// Optional kernel/product gate sources injected from composition so
/// `mission.attention` reads real payloads for native approvals, auth gates,
/// and `ask_user` questions without duplicating authority.
#[derive(Clone, Default)]
pub struct MissionGateSources {
    pub approvals: Option<Arc<dyn ApprovalInteractionService>>,
    pub auth: Option<Arc<dyn AuthInteractionService>>,
    pub external_tools: Option<Arc<dyn ExternalToolCatalog>>,
    /// The stored requests behind `approvals`: what each one asks, and
    /// exactly what a yes lets through.
    pub approval_requests: Option<Arc<dyn ironclaw_approvals::ApprovalRequestStorePort>>,
}

/// The documents a thread's latest outcome hands over.
fn made_of(outcome: Option<&ironclaw_orchestrator::outcomes::OutcomeRecord>) -> Vec<MadeFile> {
    outcome.and_then(|o| o.made.clone()).unwrap_or_default()
}

/// The task tree without hidden parents: a link's and an outside agent's
/// session thread hold no work of their own, so what was delegated through
/// one stands as a project of its own, as it does in the inbox.
fn without_hidden_parents(tasks: Vec<MissionTaskEdge>) -> (Vec<MissionTaskEdge>, Freed) {
    let freed: Freed = tasks
        .iter()
        .filter(|e| is_hidden_parent(e.parent_thread.as_str()))
        .filter_map(|e| Some((e.child_thread.as_ref()?.to_string(), e.title.clone())))
        .collect();
    let parents: HashMap<ThreadId, ThreadId> = tasks
        .iter()
        .filter_map(|e| Some((e.child_thread.clone()?, e.parent_thread.clone())))
        .collect();
    let kept = tasks
        .into_iter()
        .filter(|e| !is_hidden_parent(e.parent_thread.as_str()))
        .map(|mut edge| {
            if is_hidden_parent(edge.root_thread.as_str()) {
                let mut root = edge.parent_thread.clone();
                // Bounded: a damaged tree must not hang the map.
                for _ in 0..edge.depth {
                    match parents.get(&root) {
                        Some(up) if !is_hidden_parent(up.as_str()) => root = up.clone(),
                        _ => break,
                    }
                }
                edge.root_thread = root;
                edge.depth = edge.depth.saturating_sub(1);
            }
            edge
        })
        .collect();
    (kept, freed)
}

/// Threads whose parent is hidden, and the titles they were delegated under.
type Freed = HashMap<String, String>;

/// Whether `thread` heads a project: nothing hands it work, and it is no
/// hidden parent itself.
fn heads_a_project(thread: &InboxThread, index: &ThreadIndex<'_>) -> bool {
    let tid = thread.thread_id.as_str();
    !is_hidden_parent(tid)
        && thread
            .parent_thread_id
            .as_ref()
            .is_none_or(|parent| is_hidden_parent(parent.as_str()))
        && index.depth_of.get(tid).copied().unwrap_or(0) == 0
}

/// A thread somebody opened and never wrote in: it ran nothing, sent nobody,
/// and has no name (and, for the caller to know, no goal and no outcome). It
/// is no work, in the garden or in the
/// history.
fn is_blank(thread: &InboxThread, index: &ThreadIndex<'_>, record: Option<&InboxRecord>) -> bool {
    let facts = &thread.facts;
    let named = |title: Option<&str>| title.is_some_and(|t| !t.trim().is_empty());
    let ran = facts.running
        || facts.live_children
        || facts.awaiting_elsewhere
        || facts.failed
        || facts.interrupted
        || facts.stopped
        || facts.last_ended_at.is_some()
        || facts.working_since.is_some()
        || facts.limit_reset_at.is_some();
    !ran && !named(thread.title.as_deref())
        && !named(record.and_then(|r| r.title.as_deref()))
        && record.and_then(|r| r.pinned_at).is_none()
        && !index.heads.contains_key(thread.thread_id.as_str())
}

struct ThreadIndex<'a> {
    by_id: HashMap<&'a str, &'a InboxThread>,
    parent_of: HashMap<&'a str, &'a str>,
    root_of: HashMap<&'a str, &'a str>,
    depth_of: HashMap<&'a str, u32>,
    task_edge_by_child: HashMap<&'a str, &'a MissionTaskEdge>,
    /// Who has sent work to somebody, and the first thing they sent.
    heads: HashMap<&'a str, &'a MissionTaskEdge>,
    freed: &'a Freed,
}

impl<'a> ThreadIndex<'a> {
    fn build(threads: &'a [InboxThread], tasks: &'a [MissionTaskEdge], freed: &'a Freed) -> Self {
        let by_id: HashMap<&'a str, &'a InboxThread> =
            threads.iter().map(|t| (t.thread_id.as_str(), t)).collect();
        let mut parent_of = HashMap::new();
        let mut root_of = HashMap::new();
        let mut depth_of = HashMap::new();
        let mut task_edge_by_child = HashMap::new();
        let mut heads: HashMap<&'a str, &'a MissionTaskEdge> = HashMap::new();
        for edge in tasks {
            let first = heads.entry(edge.parent_thread.as_str()).or_insert(edge);
            if edge.created_at < first.created_at {
                *first = edge;
            }
            if let Some(child) = &edge.child_thread {
                let c = child.as_str();
                parent_of.insert(c, edge.parent_thread.as_str());
                root_of.insert(c, edge.root_thread.as_str());
                depth_of.insert(c, edge.depth);
                task_edge_by_child.insert(c, edge);
            }
        }
        Self {
            by_id,
            parent_of,
            root_of,
            depth_of,
            task_edge_by_child,
            heads,
            freed,
        }
    }

    fn root_thread(&self, thread_id: &'a str) -> &'a str {
        self.root_of.get(thread_id).copied().unwrap_or(thread_id)
    }

    fn profile_id(&self, thread_id: &str) -> String {
        let root = self.root_of.get(thread_id).copied().unwrap_or(thread_id);
        self.by_id
            .get(thread_id)
            .or_else(|| self.by_id.get(root))
            .and_then(|t| t.profile_id.as_ref())
            .map_or_else(
                || DEFAULT_PROFILE_ID.to_string(),
                |p| p.as_str().to_string(),
            )
    }

    fn title_of(&self, thread_id: &str, records: &HashMap<String, InboxRecord>) -> String {
        if let Some(saved) = records.get(thread_id).and_then(|r| r.title.as_deref())
            && !saved.trim().is_empty()
        {
            return saved.to_string();
        }
        if let Some(title) = self
            .task_edge_by_child
            .get(thread_id)
            .map(|edge| &edge.title)
            .or_else(|| self.freed.get(thread_id))
            && !title.trim().is_empty()
        {
            return title.clone();
        }
        if let Some(t) = self.by_id.get(thread_id)
            && let Some(title) = t.title.as_deref()
            && !title.trim().is_empty()
        {
            return title.to_string();
        }
        // Nobody named it: the first thing it had done says what it is.
        if let Some(first) = self.heads.get(thread_id)
            && !first.title.trim().is_empty()
        {
            return first.title.clone();
        }
        "Untitled project".to_string()
    }

    /// Resolve `(root_thread_id, project_title, task_title, subagent_title)`
    /// so a subagent question three levels down surfaces its full lineage.
    fn lineage(
        &self,
        thread_id: &'a str,
        records: &HashMap<String, InboxRecord>,
    ) -> (String, String, Option<String>, Option<String>) {
        let root = self.root_thread(thread_id);
        let project_title = self.title_of(root, records);
        let depth = self.depth_of.get(thread_id).copied().unwrap_or(0);
        if depth == 0 || root == thread_id {
            return (root.to_string(), project_title, None, None);
        }
        if depth == 1 {
            return (
                root.to_string(),
                project_title,
                Some(self.title_of(thread_id, records)),
                None,
            );
        }
        // Walk up to the depth-1 task ancestor.
        let mut cursor = thread_id;
        let mut task_id = thread_id;
        for _ in 0..8 {
            let Some(&parent) = self.parent_of.get(cursor) else {
                break;
            };
            if parent == root {
                task_id = cursor;
                break;
            }
            cursor = parent;
        }
        (
            root.to_string(),
            project_title,
            Some(self.title_of(task_id, records)),
            Some(self.title_of(thread_id, records)),
        )
    }
}

fn caller_turn_scope(caller: &ProductSurfaceCaller, thread_id: &ThreadId) -> TurnScope {
    TurnScope::new_with_owner(
        caller.tenant_id.clone(),
        caller.agent_id.clone(),
        caller.project_id.clone(),
        thread_id.clone(),
        Some(caller.user_id.clone()),
    )
}

fn map_orch_error(error: OrchestratorError) -> ProductSurfaceError {
    match error {
        error if super::devices::is_elsewhere(&error) => super::surface::refusal(error),
        OrchestratorError::Request { code, .. } if code.contains("not_found") => {
            ProductSurfaceError::not_found()
        }
        OrchestratorError::Request { .. } => {
            ProductSurfaceError::validation("request", ProductSurfaceValidationCode::InvalidValue)
        }
        other => ProductSurfaceError::internal_from(other),
    }
}

mod actions;
mod attention;

pub(in crate::orchestration) use actions::{dispatch_command, dispatch_query, name_project};
use attention::collect_attention;
pub(in crate::orchestration) use attention::is_handed_back;

fn compute_heat(
    telemetry: Option<&ironclaw_orchestrator::telemetry::ThreadTelemetryRecord>,
    is_working: bool,
) -> Option<TaskHeat> {
    if !is_working {
        return None;
    }
    let rec = telemetry?;
    let pct = rec.telemetry.context_pct()?;
    if pct >= HEAT_CONTEXT_PCT_THRESHOLD {
        return Some(TaskHeat {
            tool_calls: 0,
            cost_usd_cents: None,
            reason: format!("Context {:.0}% full", pct),
        });
    }
    None
}

/// Build the full `MissionMap` read model for `caller`.
/// `whole`: with what waits in the projects Nova looks after, which else is
/// not shown to the person.
pub(in crate::orchestration) async fn mission_map(
    engine: &Engine,
    caller: &ProductSurfaceCaller,
    home: Option<&ProfileHome>,
    gate_sources: &MissionGateSources,
    mission_hints: &MissionHintBus,
    whole: bool,
) -> Result<MissionMap, ProductSurfaceError> {
    let owner = ProfileOwner::from(&scope_of(caller));
    let store = engine.store();
    let now = now_ms();

    let profiles_list = store.profiles(&owner).await.map_err(map_orch_error)?;
    let threads = store.inbox_threads(&owner).await.map_err(map_orch_error)?;
    let records = store.inbox_records(&owner).await.map_err(map_orch_error)?;
    let epoch = store.inbox_epoch().await.map_err(map_orch_error)?;
    let tasks = store
        .all_mission_tasks_for_owner(&owner)
        .await
        .map_err(map_orch_error)?;
    let goals = store
        .all_goals_for_owner(&owner)
        .await
        .map_err(map_orch_error)?;
    // The last of each thread, and what came before it: newest first.
    let mut outcomes: HashMap<String, OutcomeRecord> = HashMap::new();
    let mut earlier: HashMap<String, Vec<OutcomeRecord>> = HashMap::new();
    let recent = store.outcomes_since(&owner, now - EARLIER_FOR_MS).await;
    for outcome in recent.map_err(map_orch_error)? {
        match outcomes.entry(outcome.thread_id.to_string()) {
            Entry::Vacant(last) => {
                last.insert(outcome);
            }
            Entry::Occupied(last) => {
                let before = earlier.entry(last.key().clone()).or_default();
                before.push(outcome);
            }
        }
    }
    let since = now - ahead::DECIDED_FOR;
    let decisions = store
        .decisions(&owner, None, since, DECIDED_MAX)
        .await
        .map_err(map_orch_error)?;
    let telemetry_map = store
        .all_telemetry_for_owner(&owner)
        .await
        .map_err(map_orch_error)?;
    let worktree_branches = store
        .live_worktree_branches()
        .await
        .map_err(map_orch_error)?;
    let moved = store.thread_moves(&owner).await.map_err(map_orch_error)?;
    let cares = store.care_for_owner(&owner).await.map_err(map_orch_error)?;
    let devices = engine.map_devices().await.map_err(map_orch_error)?;
    // Hers is where she runs; elsewhere it is an old one.
    let nova_thread_id = match devices.as_ref().is_none_or(|d| d.nova_lives_here()) {
        true => store.nova_thread_id(&owner).await.map_err(map_orch_error)?,
        false => None,
    }
    .map(|id| id.to_string());

    let (tasks, freed) = without_hidden_parents(tasks);
    let index = ThreadIndex::build(&threads, &tasks, &freed);

    let mut attention = collect_attention(
        engine,
        caller,
        &owner,
        gate_sources,
        &index,
        &threads,
        &tasks,
        &records,
        &goals,
        &outcomes,
        epoch,
        now,
    )
    .await?;

    // What a project left to Nova asks, and where it stops, is hers first.
    let looking = |root: &str| {
        cares
            .get(root)
            .is_some_and(|c| matches!(c.state, CareState::Looking | CareState::Ready))
    };
    attention.retain(|a| {
        whole
            || !matches!(a.kind, AttentionKind::Question | AttentionKind::Broken)
            || !looking(&a.root_thread_id)
    });
    for (root, care) in &cares {
        let Some(note) = care.note.as_ref().filter(|_| {
            care.state == CareState::HandedBack
                && attention.iter().all(|a| a.root_thread_id != *root)
                && records.get(root).is_none_or(|r| {
                    r.settled_at.is_none() && !attention::was_taken_note_of(care, r.visited_at)
                })
                && !moved.contains_key(root)
        }) else {
            continue;
        };
        attention.push(attention::handed_back(
            root,
            index.profile_id(root),
            index.title_of(root, &records),
            note,
            care.updated_at,
        ));
    }

    let attention_threads: HashSet<&str> = attention.iter().map(|a| a.thread_id.as_str()).collect();
    let attention_roots: HashSet<&str> = attention
        .iter()
        .map(|a| a.root_thread_id.as_str())
        .collect();

    // Group depth-1 tasks by root_thread and depth >= 2 subagents by parent/root.
    let mut depth1_by_root: HashMap<&str, Vec<&MissionTaskEdge>> = HashMap::new();
    let mut subagent_counts: HashMap<&str, (u32, u32)> = HashMap::new();
    for edge in &tasks {
        // Cancelled subagents already auto-settle and are not drawn (ARCHITECTURE.md §6.4).
        if edge.status == TaskStatus::Cancelled {
            continue;
        }
        if edge.depth == 1 {
            depth1_by_root
                .entry(edge.root_thread.as_str())
                .or_default()
                .push(edge);
        } else if edge.depth >= 2 {
            let entry = subagent_counts
                .entry(edge.parent_thread.as_str())
                .or_insert((0, 0));
            entry.1 += 1;
            if !edge.status.is_terminal() {
                entry.0 += 1;
            }
            let root_entry = subagent_counts
                .entry(edge.root_thread.as_str())
                .or_insert((0, 0));
            root_entry.1 += 1;
            if !edge.status.is_terminal() {
                root_entry.0 += 1;
            }
        }
    }

    let mut standings: HashMap<String, ProfileStanding> = store
        .standings(&owner)
        .await
        .map_err(map_orch_error)?
        .into_iter()
        .map(|note| {
            let standing = ProfileStanding {
                text: note.text,
                next: note.next,
                written_at: note.written_at,
            };
            (note.profile_id.as_str().to_string(), standing)
        })
        .collect();

    let mut dates: HashMap<String, Vec<MissionDate>> = HashMap::new();
    let today = ahead::kept(ahead::today());
    for date in store.dates(&owner, &today).await.map_err(map_orch_error)? {
        let of = dates.entry(date.profile_id.to_string()).or_default();
        if of.len() < ahead::SHOWN {
            of.push(ahead::on_map(date));
        }
    }

    // What every work of a profile is told, its own agents' or a new one's.
    let rules = store.rules(&owner).await.map_err(map_orch_error)?;
    let profile_of: HashMap<&str, &str> = threads
        .iter()
        .map(|t| {
            let of = t.profile_id.as_ref().map(|p| p.as_str());
            (t.thread_id.as_str(), of.unwrap_or(DEFAULT_PROFILE_ID))
        })
        .collect();
    let holds = |profile: &ProfileId| -> Vec<HeldWord> {
        let own = |r: &&RuleRecord| r.profile_id.as_ref().is_none_or(|p| p == profile);
        let answers = decisions
            .iter()
            .filter(|d| profile_of.get(d.thread_id.as_str()) == Some(&profile.as_str()));
        rules
            .iter()
            .filter(own)
            .map(ahead::rule_on_map)
            .chain(answers.take(ahead::DECIDED_MAX).map(ahead::answer_on_map))
            .collect()
    };

    let own_worktrees = store.settings().await.map_err(map_orch_error)?;
    let own_worktrees = own_worktrees.own_worktrees;

    // Prepare profile buckets.
    let mut profile_map: HashMap<String, MapProfile> = HashMap::new();
    for prof in &profiles_list {
        let pid = prof.profile_id.as_str().to_string();
        if pid == NOVA_PROFILE_ID {
            continue;
        }
        let (git_branch, folder, icon_revision, own_worktree) = match home {
            Some(h) => {
                let info = profiles::info(h, prof.clone());
                let folder = Path::new(&info.effective_folder);
                let rev = super::profile_icon::revision(folder);
                let own = engine
                    .may_have_worktree(prof, folder)
                    .then_some(own_worktrees);
                (info.git_branch, Some(info.effective_folder), rev, own)
            }
            None => (None, None, None, None),
        };
        profile_map.insert(
            pid.clone(),
            MapProfile {
                profile_id: pid,
                display_name: prof.settings.display_name.clone(),
                icon_revision,
                section: prof.settings.section.clone(),
                about: prof.settings.about.clone(),
                standing: standings.remove(prof.profile_id.as_str()),
                dates: dates.remove(prof.profile_id.as_str()).unwrap_or_default(),
                holds: holds(&prof.profile_id),
                git_branch,
                own_worktree,
                folder,
                last_activity_at: prof.last_used_at,
                settled_count: 0,
                last_settled_at: None,
                recent_settled_notches: Vec::new(),
                private_to_nova: prof.settings.private_to_nova,
                in_games: prof.settings.in_games,
                projects: Vec::new(),
                parked_projects: Vec::new(),
            },
        );
    }

    // Place every root thread into its profile (open / unread / read / parked / settled).
    for thread in &threads {
        let tid = thread.thread_id.as_str();
        // Skip delegated children — they appear as tasks/subagents under their root project.
        if !heads_a_project(thread, &index) {
            continue;
        }
        let rec = records.get(tid);
        // Side chats and moved threads are never map nodes (ARCHITECTURE.md §2.2, §6.4).
        if rec.and_then(|r| r.side_chat_of.as_ref()).is_some() || moved.contains_key(tid) {
            continue;
        }
        let profile_id = thread.profile_id.as_ref().map_or_else(
            || DEFAULT_PROFILE_ID.to_string(),
            |p| p.as_str().to_string(),
        );
        if profile_id == NOVA_PROFILE_ID {
            continue;
        }
        let Some(bucket) = profile_map.get_mut(&profile_id) else {
            continue;
        };

        let (inbox_state, inbox_status) = classify(&thread.facts, rec, epoch, now);
        let has_attention = attention_roots.contains(tid) || attention_threads.contains(tid);
        let said = goals.contains_key(tid) || outcomes.contains_key(tid);
        if !has_attention && !said && is_blank(thread, &index, rec) {
            continue;
        }
        let keep = rec.and_then(|r| r.pinned_at).is_some();

        // Update profile latest activity timestamp.
        bucket.last_activity_at = Some(
            bucket
                .last_activity_at
                .map_or(thread.facts.last_activity_at, |a| {
                    a.max(thread.facts.last_activity_at)
                }),
        );

        // Snoozed projects leave the map until they wake (ARCHITECTURE.md §6.3).
        if inbox_state == InboxState::Snoozed && !has_attention {
            continue;
        }

        // Settled projects leave the map and become core notches + ledger rows.
        if inbox_state == InboxState::Settled && !has_attention {
            bucket.settled_count += 1;
            let settled_at = rec
                .and_then(|r| r.settled_at)
                .unwrap_or(thread.facts.last_activity_at);
            bucket.last_settled_at = Some(
                bucket
                    .last_settled_at
                    .map_or(settled_at, |prev| prev.max(settled_at)),
            );
            if now - settled_at <= NOTCH_WINDOW_MS {
                bucket.recent_settled_notches.push(settled_at);
            }
            continue;
        }

        // Build depth-1 task list for this project.
        let mut project_tasks: Vec<MapTask> = Vec::new();
        let mut any_task_live = false;
        let mut any_task_unread = false;
        if let Some(edges) = depth1_by_root.get(tid) {
            for edge in edges {
                let child_tid = edge
                    .child_thread
                    .as_ref()
                    .map(|c| c.as_str())
                    .unwrap_or(edge.task_id.as_str());
                let child_thread = index.by_id.get(child_tid).copied();
                let child_rec = records.get(child_tid);
                let child_needs_you = attention_threads.contains(child_tid)
                    || child_thread.is_some_and(|t| t.facts.awaiting_input);
                let child_working = edge.status == TaskStatus::Running
                    || child_thread.is_some_and(|t| t.facts.running);
                let child_limited = edge.limit_reset_at.is_some()
                    || child_thread.is_some_and(|t| t.facts.limit_reset_at.is_some());
                let child_failed =
                    matches!(edge.status, TaskStatus::Failed | TaskStatus::Interrupted)
                        || child_thread.is_some_and(|t| t.facts.failed || t.facts.interrupted);
                let child_ended = edge
                    .finished_at
                    .or_else(|| child_thread.and_then(|t| t.facts.last_ended_at));
                let child_visited = child_rec.and_then(|r| r.visited_at).unwrap_or(epoch);
                // One without a thread here (it ran on another computer) has
                // nothing to visit: it is read when its project is.
                let child_visited = match child_thread {
                    Some(_) => child_visited,
                    None => child_visited.max(rec.and_then(|r| r.visited_at).unwrap_or(epoch)),
                };
                let child_unread = child_ended.is_some_and(|e| e > child_visited);

                let task_state = if child_needs_you {
                    MapTaskState::NeedsYou
                } else if child_failed {
                    MapTaskState::Broken
                } else if child_limited {
                    MapTaskState::Limited
                } else if child_working {
                    MapTaskState::Working
                } else if matches!(edge.status, TaskStatus::Starting | TaskStatus::Waiting) {
                    MapTaskState::Queued
                } else if child_unread {
                    MapTaskState::NewResult
                } else {
                    MapTaskState::Done
                };

                if matches!(
                    task_state,
                    MapTaskState::Working | MapTaskState::Queued | MapTaskState::NeedsYou
                ) {
                    any_task_live = true;
                }
                if task_state == MapTaskState::NewResult {
                    any_task_unread = true;
                }

                let outcome = outcomes.get(child_tid);
                let (live_verb, activity_seq) = mission_hints
                    .live_verb(child_tid)
                    .map_or((None, 0), |(v, seq)| (Some(v), seq));
                let (live_subs, total_subs) =
                    subagent_counts.get(child_tid).copied().unwrap_or((0, 0));

                // Handed to a linked computer, its thread is there.
                let afar = edge.afar.as_ref();
                let thread_id = afar.and_then(|a| a.thread.as_deref()).unwrap_or(child_tid);
                project_tasks.push(MapTask {
                    thread_id: thread_id.to_string(),
                    title: edge.title.clone(),
                    state: task_state,
                    working_since: edge
                        .started_at
                        .or_else(|| child_thread.and_then(|t| t.facts.working_since)),
                    last_activity_at: child_thread
                        .map(|t| t.facts.last_activity_at)
                        .or(edge.finished_at)
                        .unwrap_or(edge.created_at),
                    limit_reset_at: edge
                        .limit_reset_at
                        .or_else(|| child_thread.and_then(|t| t.facts.limit_reset_at)),
                    outcome: outcome.map(in_words).or_else(|| edge.summary.clone()),
                    outcome_source: outcome
                        .map(|o| o.source)
                        .or_else(|| edge.summary.as_ref().map(|_| OutcomeSource::ChildResult)),
                    made: made_of(outcome),
                    changed: outcome.and_then(|o| o.changed),
                    live_verb: if child_working { live_verb } else { None },
                    // Held at a question, it is still as far as it is.
                    plan: (child_working || child_needs_you)
                        .then(|| mission_hints.live_plan(child_tid))
                        .flatten(),
                    pulse: child_working
                        .then(|| mission_hints.live_pulse(child_tid))
                        .flatten(),
                    engine: InboxEngine {
                        runtime_id: edge.runtime_id.clone(),
                        provider: edge.provider.clone(),
                        model: edge.model.clone(),
                    },
                    runs_on: afar.map(|a| MapEnvironment {
                        reachable: engine.answered_lately(&a.environment_id).unwrap_or(true),
                        environment_id: a.environment_id.clone(),
                        label: a.label.clone(),
                    }),
                    worktree_branch: worktree_branches.get(child_tid).cloned(),
                    live_subagents: live_subs,
                    total_subagents: total_subs,
                    activity_seq,
                    heat: compute_heat(telemetry_map.get(child_tid), child_working),
                });
            }
        }

        let lead_running = thread.facts.running || thread.facts.live_children;
        let care = cares.get(tid).filter(|c| c.state != CareState::TakenBack);
        // Between two turns it is not over: Nova has it.
        let with_nova = looking(tid) && !thread.facts.stopped;
        let is_live = lead_running || any_task_live || has_attention || with_nova;
        let visited_at = rec.and_then(|r| r.visited_at);
        let seen_cutoff = visited_at.unwrap_or(epoch);
        let lead_unread = thread
            .facts
            .last_ended_at
            .is_some_and(|ended| ended > seen_cutoff)
            || inbox_status == Some(InboxStatus::Woke)
            // Opened before Nova called it finished: what came of it is new.
            || care.is_some_and(|c| c.state == CareState::Done && c.updated_at > seen_cutoff);
        let idle_age = now.saturating_sub(thread.facts.last_activity_at);
        let is_stopped = thread.facts.stopped;
        let should_park = !keep
            && !is_live
            && !has_attention
            && (is_stopped
                || (!lead_unread && !any_task_unread && idle_age >= DEFAULT_PARK_IDLE_MS));

        let project_state = if should_park {
            MapProjectState::Parked
        } else if thread.facts.running
            && project_tasks.is_empty()
            && thread.facts.last_ended_at.is_none()
        {
            MapProjectState::Planning
        } else if is_live {
            MapProjectState::Open
        } else if lead_unread || any_task_unread {
            MapProjectState::CompleteUnread
        } else {
            MapProjectState::CompleteRead
        };

        let outcome = outcomes.get(tid);
        // At work again, its last result is one of those on the way.
        let running = thread.facts.running;
        let on_the_way = outcome.filter(|_| running).into_iter();
        let before = earlier.get(tid).map(Vec::as_slice).unwrap_or_default();
        let unseen: Vec<&OutcomeRecord> = on_the_way
            .chain(before)
            .filter(|o| o.created_at > seen_cutoff)
            .collect();
        let (live_verb, activity_seq) = mission_hints
            .live_verb(tid)
            .map_or((None, 0), |(v, seq)| (Some(v), seq));
        let (live_subs, total_subs) = subagent_counts.get(tid).copied().unwrap_or((0, 0));
        let engine_info = thread.engines.first().cloned().unwrap_or(InboxEngine {
            runtime_id: "ironclaw".into(),
            provider: None,
            model: None,
        });

        let project = MapProject {
            project_id: tid.to_string(),
            lead_thread_id: tid.to_string(),
            title: index.title_of(tid, &records),
            goal: goals.get(tid).cloned(),
            keep,
            state: project_state,
            // What came of it all, where she saw it through.
            outcome: care
                .filter(|c| c.state == CareState::Done && !running)
                .and_then(|c| c.note.clone())
                .or_else(|| outcome.map(in_words)),
            outcome_source: outcome.map(|o| o.source),
            earlier: unseen
                .iter()
                .take(MAX_EARLIER_RESULTS)
                .map(|o| EarlierResult {
                    text: in_words(o),
                    at: o.created_at,
                })
                .collect(),
            earlier_more: u32::try_from(unseen.len().saturating_sub(MAX_EARLIER_RESULTS))
                .unwrap_or(u32::MAX),
            next: outcome.map(|o| o.next.clone()).unwrap_or_default(),
            decided: decisions
                .iter()
                .filter(|d| {
                    let asked = d.thread_id.as_str();
                    now - d.decided_at < DECIDED_FOR_MS
                        && (asked == tid || project_tasks.iter().any(|t| t.thread_id == asked))
                })
                .take(DECIDED_SHOWN)
                .map(|d| SettledQuestion {
                    question: d.question.clone(),
                    answer: d.answer.clone(),
                    at: d.decided_at,
                })
                .collect(),
            made: made_of(outcome),
            changed: outcome.and_then(|o| o.changed),
            live_verb: if thread.facts.running {
                live_verb
            } else {
                None
            },
            plan: (thread.facts.running || has_attention)
                .then(|| mission_hints.live_plan(tid))
                .flatten(),
            pulse: thread
                .facts
                .running
                .then(|| mission_hints.live_pulse(tid))
                .flatten(),
            working_since: thread.facts.working_since,
            last_activity_at: thread.facts.last_activity_at,
            last_ended_at: thread.facts.last_ended_at,
            visited_at,
            limit_reset_at: thread.facts.limit_reset_at,
            engine: engine_info,
            runs_on: None,
            worktree_branch: worktree_branches.get(tid).cloned(),
            live_subagents: live_subs,
            total_subagents: total_subs,
            activity_seq,
            heat: compute_heat(telemetry_map.get(tid), thread.facts.running),
            nova: care.map(|c| NovaCare {
                state: match c.state {
                    CareState::Done => NovaCareState::Done,
                    CareState::HandedBack => NovaCareState::HandedBack,
                    CareState::Looking | CareState::Ready | CareState::TakenBack => {
                        NovaCareState::Looking
                    }
                },
                note: c.note.clone(),
                left: c.is_left() || c.state == CareState::Ready,
            }),
            tasks: project_tasks,
        };

        if project_state == MapProjectState::Parked {
            bucket.parked_projects.push(project);
        } else {
            bucket.projects.push(project);
        }
    }

    // Finalize ordering: newest notches trimmed to 18; profiles preserve stable recency order.
    let mut profiles_out: Vec<MapProfile> = profiles_list
        .iter()
        .filter_map(|p| profile_map.remove(p.profile_id.as_str()))
        .collect();
    for prof in &mut profiles_out {
        prof.recent_settled_notches.sort_by(|a, b| b.cmp(a));
        prof.recent_settled_notches
            .truncate(MAX_RECENT_SETTLED_NOTCHES);
        prof.projects
            .sort_by_key(|a| std::cmp::Reverse(a.last_activity_at));
        prof.parked_projects
            .sort_by_key(|a| std::cmp::Reverse(a.last_activity_at));
    }

    Ok(MissionMap {
        revision: mission_hints.revision(),
        profiles: profiles_out,
        devices,
        attention,
        nova_thread_id,
        looked_at: mission_hints.looked_at(caller, now),
        side_chats: true,
    })
}

/// Paginated, searchable settled history (`mission.ledger`), of one profile or
/// of all of them.
pub(in crate::orchestration) async fn mission_ledger(
    engine: &Engine,
    caller: &ProductSurfaceCaller,
    request: MissionLedgerRequest,
) -> Result<MissionLedgerPage, ProductSurfaceError> {
    let owner = ProfileOwner::from(&scope_of(caller));
    let store = engine.store();
    let now = now_ms();

    let threads = store.inbox_threads(&owner).await.map_err(map_orch_error)?;
    let records = store.inbox_records(&owner).await.map_err(map_orch_error)?;
    let epoch = store.inbox_epoch().await.map_err(map_orch_error)?;
    let tasks = store
        .all_mission_tasks_for_owner(&owner)
        .await
        .map_err(map_orch_error)?;
    let goals = store
        .all_goals_for_owner(&owner)
        .await
        .map_err(map_orch_error)?;
    let outcomes = store
        .latest_outcomes_for_owner(&owner)
        .await
        .map_err(map_orch_error)?;
    let moved = store.thread_moves(&owner).await.map_err(map_orch_error)?;
    let (tasks, freed) = without_hidden_parents(tasks);
    let index = ThreadIndex::build(&threads, &tasks, &freed);

    let mut task_counts: HashMap<&str, u32> = HashMap::new();
    for edge in &tasks {
        if edge.depth == 1 && edge.status != TaskStatus::Cancelled {
            *task_counts.entry(edge.root_thread.as_str()).or_insert(0) += 1;
        }
    }

    let needle = request
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);

    let mut rows: Vec<MissionLedgerRow> = Vec::new();
    for thread in &threads {
        let tid = thread.thread_id.as_str();
        if !heads_a_project(thread, &index) {
            continue;
        }
        let profile_id = thread
            .profile_id
            .as_ref()
            .map_or(DEFAULT_PROFILE_ID, |p| p.as_str());
        if profile_id == NOVA_PROFILE_ID
            || request
                .profile_id
                .as_deref()
                .is_some_and(|only| only != profile_id)
        {
            continue;
        }
        let rec = records.get(tid);
        // What went on elsewhere is in the history of the computer it is on.
        if rec.and_then(|r| r.side_chat_of.as_ref()).is_some() || moved.contains_key(tid) {
            continue;
        }
        let (state, _) = classify(&thread.facts, rec, epoch, now);
        let said = goals.contains_key(tid) || outcomes.contains_key(tid);
        if state != InboxState::Settled || (!said && is_blank(thread, &index, rec)) {
            continue;
        }
        let title = index.title_of(tid, &records);
        let goal_objective = goals.get(tid).map(|g| g.objective.clone());
        let outcome = outcomes.get(tid);
        if let Some(ref q) = needle {
            let matches_title = title.to_lowercase().contains(q);
            let matches_goal = goal_objective
                .as_deref()
                .is_some_and(|g| g.to_lowercase().contains(q));
            let matches_outcome = outcome.is_some_and(|o| in_words(o).to_lowercase().contains(q));
            let mut made = outcome.iter().flat_map(|o| o.made.iter().flatten());
            let matches_made = made.any(|m| m.name.to_lowercase().contains(q));
            if !matches_title && !matches_goal && !matches_outcome && !matches_made {
                continue;
            }
        }
        rows.push(MissionLedgerRow {
            thread_id: tid.to_string(),
            profile_id: profile_id.to_string(),
            title,
            goal_objective,
            outcome: outcome.map(in_words),
            outcome_source: outcome.map(|o| o.source),
            made: made_of(outcome),
            changed: outcome.and_then(|o| o.changed),
            settled_at: rec
                .and_then(|r| r.settled_at)
                .unwrap_or(thread.facts.last_activity_at),
            last_activity_at: thread.facts.last_activity_at,
            task_count: task_counts.get(tid).copied().unwrap_or(0),
        });
    }

    rows.sort_by(|a, b| {
        b.settled_at
            .cmp(&a.settled_at)
            .then_with(|| a.thread_id.cmp(&b.thread_id))
    });
    let total_count = rows.len() as u64;
    let offset = request
        .cursor
        .as_deref()
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0)
        .min(rows.len());
    let limit = request
        .limit
        .map(|l| (l as usize).clamp(1, MAX_LEDGER_LIMIT))
        .unwrap_or(DEFAULT_LEDGER_LIMIT);
    let end = (offset + limit).min(rows.len());
    let next_cursor = (end < rows.len()).then(|| end.to_string());
    let page_rows = rows[offset..end].to_vec();

    Ok(MissionLedgerPage {
        rows: page_rows,
        next_cursor,
        total_count,
    })
}
