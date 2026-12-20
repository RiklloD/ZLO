//! The mission store: the last [`MissionMap`], what changed since the one
//! before (by stable id), the changes the person makes here before the
//! backend confirms them, and the rules that need no model (escalation,
//! stacking).
//!
//! Each local change returns the wire request that tells the backend, so
//! the caller sends it; the next map from the backend replaces the local
//! state either way.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use zlo_client::mission::{
    AttentionItem, AttentionKind, AttentionMarkAction, MapEnvironment, MapProfile, MapProject,
    MapProjectState, MapTask, MapTaskState, MissionAttentionMarkRequest, MissionHintEvent,
    MissionHintKind, MissionLiveVerb, MissionMap, MissionMarkReadRequest, MissionPresenceMode,
    MissionSettleRequest,
};

use super::layout::Placed;

/// An approval, sign-in, secret or link request left unseen this long is
/// escalated; anything else (a question, a failed check) waits longer.
pub const BLOCKING_NUDGE_MS: i64 = 2 * 60 * 1000;
pub const QUESTION_NUDGE_MS: i64 = 10 * 60 * 1000;
/// Settles kept for undo.
const UNDO_DEPTH: usize = 20;

/// What a node is, with its stable id.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum NodeId {
    Profile(String),
    Project(String),
    Task(String),
    /// A profile's "+ n more" node, and its "Parked" node (by profile id).
    More(String),
    Parked(String),
}

impl NodeId {
    /// The element key of the node's dot.
    pub fn key(&self) -> String {
        match self {
            Self::Profile(id) => format!("mc-core-{id}"),
            Self::Project(id) => format!("mc-p-{id}"),
            Self::Task(id) => format!("mc-t-{id}"),
            Self::More(id) => format!("mc-more-{id}"),
            Self::Parked(id) => format!("mc-parked-{id}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Enter(NodeId),
    /// Same place, different content.
    Update(NodeId),
    /// A new place; `from` is where it was.
    Move {
        id: NodeId,
        from: [f32; 2],
        to: [f32; 2],
    },
    Exit(NodeId),
}

/// One settle, kept so it can be put back.
#[derive(Clone, Debug)]
struct Settled {
    profile_id: String,
    index: usize,
    project: MapProject,
}

/// Decisions that can be answered together: the same kind of gate on the
/// same tool within one project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttentionStack {
    pub kind: AttentionKind,
    pub tool_name: Option<String>,
    pub root_thread_id: String,
    /// Indexes into the attention list, oldest first.
    pub items: Vec<usize>,
}

#[derive(Default)]
pub struct Store {
    pub map: MissionMap,
    undo: Vec<Settled>,
}

impl Store {
    /// Take a map from the backend. An older revision than the one held is
    /// dropped (a slow reply overtaken by a newer one).
    pub fn replace(&mut self, map: MissionMap) -> bool {
        if map.revision < self.map.revision {
            return false;
        }
        // The backend's word on what is settled wins over a local undo list
        // that names projects it no longer lists.
        self.undo.retain(|u| {
            map.profiles
                .iter()
                .any(|p| p.profile_id == u.profile_id && !has_project(p, &u.project.project_id))
        });
        self.map = map;
        self.keep_idle_on_the_map();
        true
    }

    /// Idle work stays on the map. The gateway lists apart ("parked") a
    /// project nobody prompted for two days, or one that was stopped. To
    /// the person it is still open: it is tracked until they settle it. So
    /// it is drawn with the open ones, at rest (`MapProjectState::Parked`
    /// is its "idle" look), after them.
    fn keep_idle_on_the_map(&mut self) {
        for profile in &mut self.map.profiles {
            let idle = std::mem::take(&mut profile.parked_projects);
            profile.projects.extend(idle);
        }
    }

    /// Apply a stream hint. `true` means the map must be fetched again: the
    /// hint changed structure, attention or outcomes, or a revision was
    /// skipped. An activity hint is applied here and needs no fetch.
    pub fn apply_hint(&mut self, hint: &MissionHintEvent) -> bool {
        let gap = hint.revision > self.map.revision.saturating_add(1);
        match hint.kind {
            MissionHintKind::Activity => {
                if let Some(verb) = &hint.live_verb {
                    self.set_live_verb(verb);
                }
                if !gap {
                    self.map.revision = self.map.revision.max(hint.revision);
                }
                gap
            }
            MissionHintKind::Present => gap,
            MissionHintKind::Structure | MissionHintKind::Attention | MissionHintKind::Outcome => {
                true
            }
        }
    }

    /// What a working thread is doing right now. Held in memory only.
    pub fn set_live_verb(&mut self, verb: &MissionLiveVerb) -> bool {
        for profile in &mut self.map.profiles {
            for project in &mut profile.projects {
                if project.lead_thread_id == verb.thread_id {
                    if verb.activity_seq < project.activity_seq {
                        return false;
                    }
                    project.live_verb = Some(verb.verb.clone());
                    project.activity_seq = verb.activity_seq;
                    return true;
                }
                if let Some(task) = project
                    .tasks
                    .iter_mut()
                    .find(|t| t.thread_id == verb.thread_id)
                {
                    if verb.activity_seq < task.activity_seq {
                        return false;
                    }
                    task.live_verb = Some(verb.verb.clone());
                    task.activity_seq = verb.activity_seq;
                    return true;
                }
            }
        }
        false
    }

    /// The person looked at an attention item: its ping stops.
    pub fn mark_seen(
        &mut self,
        source_ref: &str,
        now_ms: i64,
    ) -> Option<MissionAttentionMarkRequest> {
        let item = self
            .map
            .attention
            .iter_mut()
            .find(|a| a.source_ref == source_ref && a.seen_at.is_none())?;
        item.seen_at = Some(now_ms);
        Some(MissionAttentionMarkRequest {
            kind: item.kind,
            source_ref: item.source_ref.clone(),
            action: AttentionMarkAction::Seen,
        })
    }

    /// The person read a project's outcome: it and its new results dim.
    pub fn mark_read(&mut self, project_id: &str, now_ms: i64) -> Option<MissionMarkReadRequest> {
        let project = self.project_mut(project_id)?;
        let unread = project.state == MapProjectState::CompleteUnread
            || project
                .tasks
                .iter()
                .any(|t| t.state == MapTaskState::NewResult);
        if !unread {
            return None;
        }
        if project.state == MapProjectState::CompleteUnread {
            project.state = MapProjectState::CompleteRead;
        }
        for task in &mut project.tasks {
            if task.state == MapTaskState::NewResult {
                task.state = MapTaskState::Done;
            }
        }
        project.visited_at = Some(now_ms);
        Some(MissionMarkReadRequest {
            thread_id: project.lead_thread_id.clone(),
        })
    }

    /// Pin a project to the map (or let it go).
    pub fn toggle_keep(&mut self, project_id: &str) -> Option<bool> {
        let project = self.project_mut(project_id)?;
        project.keep = !project.keep;
        Some(project.keep)
    }

    /// Whether settling `project_id` is allowed: unread work never settles,
    /// nor does a project with a task still open.
    pub fn can_settle(&self, project_id: &str) -> bool {
        self.project(project_id).is_some_and(|p| {
            matches!(
                p.state,
                MapProjectState::CompleteRead | MapProjectState::Parked
            ) && p
                .tasks
                .iter()
                .all(|t| matches!(t.state, MapTaskState::Done | MapTaskState::Broken))
        })
    }

    /// Fold a project into its profile's core. Kept for [`Store::undo_settle`].
    pub fn settle(&mut self, project_id: &str, now_ms: i64) -> Option<MissionSettleRequest> {
        if !self.can_settle(project_id) {
            return None;
        }
        // A parked project settles from its profile's Parked list.
        for profile in &mut self.map.profiles {
            if let Some(at) = profile
                .parked_projects
                .iter()
                .position(|p| p.project_id == project_id)
            {
                let project = profile.parked_projects.remove(at);
                profile.settled_count += 1;
                profile.last_settled_at = Some(now_ms);
                return Some(settle_request(&project, true));
            }
        }
        let profile = self
            .map
            .profiles
            .iter_mut()
            .find(|p| has_project(p, project_id))?;
        let index = profile
            .projects
            .iter()
            .position(|p| p.project_id == project_id)?;
        let project = profile.projects.remove(index);
        profile.settled_count += 1;
        profile.last_settled_at = Some(now_ms);
        profile.recent_settled_notches.push(now_ms);
        let request = settle_request(&project, true);
        self.undo.push(Settled {
            profile_id: profile.profile_id.clone(),
            index,
            project,
        });
        if self.undo.len() > UNDO_DEPTH {
            self.undo.remove(0);
        }
        Some(request)
    }

    /// The title of the settle `undo_settle` would put back.
    pub fn last_settled(&self) -> Option<&str> {
        self.undo.last().map(|u| u.project.title.as_str())
    }

    /// An answered item leaves the list at once; the next map confirms it.
    pub fn drop_attention(&mut self, source_ref: &str) -> Option<AttentionItem> {
        let at = self
            .map
            .attention
            .iter()
            .position(|a| a.source_ref == source_ref)?;
        Some(self.map.attention.remove(at))
    }

    /// A project just asked for: a planning node until the gateway lists it.
    pub fn add_planning(&mut self, profile_id: &str, title: &str, now_ms: i64) -> Option<String> {
        let profile = self
            .map
            .profiles
            .iter_mut()
            .find(|p| p.profile_id == profile_id)?;
        let id = format!("starting:{profile_id}:{now_ms}");
        let engine = profile
            .projects
            .first()
            .map(|p| p.engine.clone())
            .unwrap_or(zlo_client::inbox::InboxEngine {
                runtime_id: String::new(),
                provider: None,
                model: None,
            });
        profile.last_activity_at = Some(now_ms);
        profile.projects.push(MapProject {
            project_id: id.clone(),
            lead_thread_id: id.clone(),
            title: title.to_string(),
            goal: None,
            keep: false,
            state: MapProjectState::Planning,
            outcome: None,
            outcome_source: None,
            live_verb: Some("Starting".into()),
            working_since: Some(now_ms),
            last_activity_at: now_ms,
            last_ended_at: None,
            visited_at: None,
            limit_reset_at: None,
            engine,
            runs_on: None,
            worktree_branch: None,
            live_subagents: 0,
            total_subagents: 0,
            activity_seq: 0,
            heat: None,
            tasks: Vec::new(),
        });
        Some(id)
    }

    /// The read, finished project whose settle time comes first, and when:
    /// `hours` after it was read. Kept projects never settle by themselves.
    pub fn next_auto_settle(&self, hours: u32) -> Option<(String, i64)> {
        let wait = i64::from(hours) * 60 * 60 * 1000;
        self.map
            .profiles
            .iter()
            .flat_map(|p| p.projects.iter())
            .filter(|p| p.state == MapProjectState::CompleteRead && !p.keep)
            .filter(|p| self.can_settle(&p.project_id))
            .filter_map(|p| Some((p.project_id.clone(), p.visited_at?.saturating_add(wait))))
            .min_by_key(|(id, at)| (*at, id.clone()))
    }

    /// Every read, finished project of a profile ("Settle all read").
    pub fn settleable(&self, profile_id: &str) -> Vec<String> {
        self.map
            .profiles
            .iter()
            .filter(|p| p.profile_id == profile_id)
            .flat_map(|p| p.projects.iter())
            .filter(|p| p.state == MapProjectState::CompleteRead && !p.keep)
            .filter(|p| self.can_settle(&p.project_id))
            .map(|p| p.project_id.clone())
            .collect()
    }

    /// Put the last settled project back where it was.
    pub fn undo_settle(&mut self) -> Option<MissionSettleRequest> {
        let last = self.undo.pop()?;
        let profile = self
            .map
            .profiles
            .iter_mut()
            .find(|p| p.profile_id == last.profile_id)?;
        profile.settled_count = profile.settled_count.saturating_sub(1);
        profile.recent_settled_notches.pop();
        let request = settle_request(&last.project, false);
        let at = last.index.min(profile.projects.len());
        profile.projects.insert(at, last.project);
        Some(request)
    }

    pub fn project(&self, project_id: &str) -> Option<&MapProject> {
        self.map
            .profiles
            .iter()
            .flat_map(|p| p.projects.iter().chain(&p.parked_projects))
            .find(|p| p.project_id == project_id)
    }

    fn project_mut(&mut self, project_id: &str) -> Option<&mut MapProject> {
        self.map
            .profiles
            .iter_mut()
            .flat_map(|p| p.projects.iter_mut().chain(&mut p.parked_projects))
            .find(|p| p.project_id == project_id)
    }

    /// The profile and project a thread belongs to (a lead or one of its tasks).
    pub fn locate(&self, thread_id: &str) -> Option<(&MapProfile, &MapProject)> {
        self.map.profiles.iter().find_map(|profile| {
            profile
                .projects
                .iter()
                .chain(&profile.parked_projects)
                .find(|p| {
                    p.lead_thread_id == thread_id
                        || p.tasks.iter().any(|t| t.thread_id == thread_id)
                })
                .map(|project| (profile, project))
        })
    }

    pub fn task(&self, thread_id: &str) -> Option<&MapTask> {
        self.map
            .profiles
            .iter()
            .flat_map(|p| p.projects.iter())
            .flat_map(|p| p.tasks.iter())
            .find(|t| t.thread_id == thread_id)
    }

    /// Unseen items, oldest first.
    pub fn unseen(&self) -> impl Iterator<Item = &AttentionItem> {
        self.map.attention.iter().filter(|a| a.seen_at.is_none())
    }

    /// Items whose escalation time has passed and that were not nudged yet
    /// are marked nudged; returns the marks to send.
    pub fn escalate(
        &mut self,
        now_ms: i64,
        mode: MissionPresenceMode,
    ) -> Vec<MissionAttentionMarkRequest> {
        self.map
            .attention
            .iter_mut()
            .filter(|a| a.nudged_at.is_none() && nudge_at(a, mode).is_some_and(|at| at <= now_ms))
            .map(|a| {
                a.nudged_at = Some(now_ms);
                MissionAttentionMarkRequest {
                    kind: a.kind,
                    source_ref: a.source_ref.clone(),
                    action: AttentionMarkAction::Nudged,
                }
            })
            .collect()
    }

    /// When the next item escalates, if any is still to.
    pub fn next_escalation(&self, mode: MissionPresenceMode) -> Option<i64> {
        self.map
            .attention
            .iter()
            .filter(|a| a.nudged_at.is_none())
            .filter_map(|a| nudge_at(a, mode))
            .min()
    }
}

fn has_project(profile: &MapProfile, project_id: &str) -> bool {
    profile.projects.iter().any(|p| p.project_id == project_id)
}

fn settle_request(project: &MapProject, settle: bool) -> MissionSettleRequest {
    MissionSettleRequest {
        thread_ids: std::iter::once(project.lead_thread_id.clone())
            .chain(project.tasks.iter().map(|t| t.thread_id.clone()))
            .collect(),
        settle,
    }
}

/// When an unseen item is escalated (layer 1 of the ladder): never in Quiet
/// mode, at once in Away mode, else after its kind's wait.
pub fn nudge_at(item: &AttentionItem, mode: MissionPresenceMode) -> Option<i64> {
    if item.seen_at.is_some() {
        return None;
    }
    match mode {
        MissionPresenceMode::Quiet => None,
        MissionPresenceMode::Away => Some(item.raised_at),
        MissionPresenceMode::Here => {
            let wait = if item.kind.forbids_preselect() {
                BLOCKING_NUDGE_MS
            } else {
                QUESTION_NUDGE_MS
            };
            Some(item.raised_at.saturating_add(wait))
        }
    }
}

/// The attention list as stacks. Only approvals that name their tool stack
/// (three read-only shell approvals in one project); every other item is a
/// stack of one, because two questions are never the same question.
pub fn stacks(items: &[AttentionItem]) -> Vec<AttentionStack> {
    let mut out: Vec<AttentionStack> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let stackable = matches!(
            item.kind,
            AttentionKind::Approval | AttentionKind::CliApproval
        ) && item.tool_name.is_some();
        let found = stackable
            .then(|| {
                out.iter_mut().find(|s| {
                    s.kind == item.kind
                        && s.tool_name == item.tool_name
                        && s.root_thread_id == item.root_thread_id
                })
            })
            .flatten();
        match found {
            Some(stack) => stack.items.push(index),
            None => out.push(AttentionStack {
                kind: item.kind,
                tool_name: item.tool_name.clone(),
                root_thread_id: item.root_thread_id.clone(),
                items: vec![index],
            }),
        }
    }
    out
}

/// One map out of this computer's and every linked computer's. The same
/// profile id is one profile; a linked computer's projects and tasks carry
/// where they run (and whether that computer can be reached now); what
/// needs the person is one list, oldest first within the gateway's order.
pub fn merge(local: &MissionMap, peers: &[(MapEnvironment, &MissionMap)]) -> MissionMap {
    let mut out = local.clone();
    for (env, map) in peers {
        for theirs in &map.profiles {
            let mut theirs = theirs.clone();
            for project in theirs
                .projects
                .iter_mut()
                .chain(&mut theirs.parked_projects)
            {
                let on = |runs_on: &mut Option<MapEnvironment>| match runs_on {
                    // Already somewhere else again (moved on from there).
                    Some(other) if other.environment_id != env.environment_id => {}
                    _ => *runs_on = Some(env.clone()),
                };
                on(&mut project.runs_on);
                project.tasks.iter_mut().for_each(|t| on(&mut t.runs_on));
            }
            match out
                .profiles
                .iter_mut()
                .find(|p| p.profile_id == theirs.profile_id)
            {
                Some(ours) => {
                    // A thread moved between computers is listed once.
                    theirs.projects.retain(|p| !has_any(ours, &p.project_id));
                    theirs
                        .parked_projects
                        .retain(|p| !has_any(ours, &p.project_id));
                    ours.projects.append(&mut theirs.projects);
                    ours.parked_projects.append(&mut theirs.parked_projects);
                    ours.settled_count += theirs.settled_count;
                    ours.last_settled_at = ours.last_settled_at.max(theirs.last_settled_at);
                    ours.last_activity_at = ours.last_activity_at.max(theirs.last_activity_at);
                    ours.recent_settled_notches
                        .extend(theirs.recent_settled_notches);
                    ours.recent_settled_notches.sort_unstable();
                    let over = ours
                        .recent_settled_notches
                        .len()
                        .saturating_sub(zlo_client::mission::MAX_RECENT_SETTLED_NOTCHES);
                    ours.recent_settled_notches.drain(..over);
                }
                None => out.profiles.push(theirs),
            }
        }
        // An unreachable computer's questions cannot be answered now.
        if env.reachable {
            for item in &map.attention {
                if !out
                    .attention
                    .iter()
                    .any(|a| a.kind == item.kind && a.source_ref == item.source_ref)
                {
                    out.attention.push(item.clone());
                }
            }
        }
    }
    out
}

fn has_any(profile: &MapProfile, project_id: &str) -> bool {
    profile
        .projects
        .iter()
        .chain(&profile.parked_projects)
        .any(|p| p.project_id == project_id)
}

/// Whether a node's computer cannot be reached now (it draws dimmed).
pub fn unreachable(runs_on: &Option<MapEnvironment>) -> bool {
    runs_on.as_ref().is_some_and(|env| !env.reachable)
}

/// Every node of a layout with its place and a fingerprint of what it shows.
fn nodes(map: &MissionMap, placed: &Placed) -> HashMap<NodeId, ([f32; 2], u64)> {
    let mut out = HashMap::new();
    for pp in &placed.profiles {
        let Some(profile) = map.profiles.get(pp.index) else {
            continue;
        };
        out.insert(
            NodeId::Profile(pp.profile_id.clone()),
            (
                pp.center,
                print(&(
                    &profile.display_name,
                    profile.settled_count,
                    pp.dormant,
                    pp.needs,
                    pp.working,
                    pp.fresh,
                )),
            ),
        );
        for pj in &pp.projects {
            let Some(project) = profile.projects.get(pj.index) else {
                continue;
            };
            out.insert(
                NodeId::Project(pj.project_id.clone()),
                (
                    pj.pos,
                    print(&(
                        &project.title,
                        project.state,
                        project.keep,
                        &project.outcome,
                        &project.live_verb,
                        project.activity_seq,
                    )),
                ),
            );
            for pt in &pj.tasks {
                let Some(task) = project.tasks.get(pt.index) else {
                    continue;
                };
                out.insert(
                    NodeId::Task(pt.thread_id.clone()),
                    (
                        pt.pos,
                        print(&(
                            &task.title,
                            task.state,
                            &task.outcome,
                            &task.live_verb,
                            task.live_subagents,
                            task.activity_seq,
                        )),
                    ),
                );
            }
        }
    }
    out
}

fn print(value: &impl Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

/// What changed between two maps as they were laid out, by stable id.
pub fn diff(old: (&MissionMap, &Placed), new: (&MissionMap, &Placed)) -> Vec<Change> {
    let before = nodes(old.0, old.1);
    let after = nodes(new.0, new.1);
    let mut changes = Vec::new();
    for (id, (to, mark)) in &after {
        match before.get(id) {
            None => changes.push(Change::Enter(id.clone())),
            Some((from, _)) if from != to => changes.push(Change::Move {
                id: id.clone(),
                from: *from,
                to: *to,
            }),
            Some((_, was)) if was != mark => changes.push(Change::Update(id.clone())),
            Some(_) => {}
        }
    }
    for id in before.keys() {
        if !after.contains_key(id) {
            changes.push(Change::Exit(id.clone()));
        }
    }
    changes
}
