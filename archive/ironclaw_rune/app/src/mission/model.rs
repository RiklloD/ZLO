//! The mission store: the last [`MissionMap`], what changed since the one
//! before (by stable id), the changes the person makes here before the
//! backend confirms them, and the rules that need no model (escalation,
//! stacking).
//!
//! Each local change returns the wire request that tells the backend, so
//! the caller sends it; the next map from the backend replaces the local
//! state either way.

use std::collections::{HashMap, HashSet};

use zlo_client::mission::{
    AttentionItem, AttentionKind, AttentionMarkAction, MapEnvironment, MapProfile, MapProject,
    MapProjectState, MapTask, MapTaskState, MissionAttentionMarkRequest, MissionHintEvent,
    MissionHintKind, MissionLiveVerb, MissionMap, MissionMarkReadRequest, MissionPresenceMode,
    MissionSettleRequest, ProfileStanding,
};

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
    /// The projects past what a profile's planet carries (by profile id).
    More(String),
}

impl NodeId {
    /// The element key of the node's dot.
    pub fn key(&self) -> String {
        match self {
            Self::Profile(id) => format!("mc-core-{id}"),
            Self::Project(id) => format!("mc-p-{id}"),
            Self::Task(id) => format!("mc-t-{id}"),
            Self::More(id) => format!("mc-more-{id}"),
        }
    }
}

/// One settle, kept so it can be put back.
#[derive(Clone, Debug)]
struct Settled {
    profile_id: String,
    index: usize,
    project: MapProject,
    /// Settled with others in one go: they come back together.
    batch: u64,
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

/// The person read `project`: it and its new results dim. `false` when
/// nothing in it was new.
fn read(project: &mut MapProject, now_ms: i64) -> bool {
    let unread = project.state == MapProjectState::CompleteUnread
        || project
            .tasks
            .iter()
            .any(|t| t.state == MapTaskState::NewResult);
    if !unread {
        return false;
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
    true
}

/// The same on one computer's own map, by the project's lead thread: its
/// gateway was not told yet.
pub(super) fn read_there(map: &mut MissionMap, lead_thread_id: &str, now_ms: i64) {
    let projects = map
        .profiles
        .iter_mut()
        .flat_map(|p| p.projects.iter_mut().chain(&mut p.parked_projects));
    for project in projects.filter(|p| p.lead_thread_id == lead_thread_id) {
        read(project, now_ms);
    }
}

#[derive(Default)]
pub struct Store {
    pub map: MissionMap,
    undo: Vec<Settled>,
    batch: u64,
}

impl Store {
    /// Take a map from the backend. Its revision says nothing of its age: a
    /// restarted gateway counts from the start, and a linked computer's news
    /// comes with this one's old count. `live::fetch` drops a slow reply
    /// overtaken by a newer one.
    pub fn replace(&mut self, map: MissionMap) {
        // The backend's word on what is settled wins over a local undo list
        // that names projects it no longer lists.
        self.undo.retain(|u| {
            map.profiles
                .iter()
                .any(|p| p.profile_id == u.profile_id && !has_project(p, &u.project.project_id))
        });
        self.map = map;
        // The gateway has a service's id ("Github"); people have its name.
        for item in &mut self.map.attention {
            if let (AttentionKind::SignIn, Some(service)) = (item.kind, &item.tool_name) {
                let named = zlo_client::transcript::service_name(service);
                item.question = format!("Sign in to {named}");
            }
        }
        self.keep_idle_on_the_map();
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
        read(project, now_ms).then(|| MissionMarkReadRequest {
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

    /// What settles from here on is undone apart from what settled before.
    pub fn next_batch(&mut self) {
        self.batch += 1;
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
            batch: self.batch,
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
            next: Vec::new(),
            decided: Vec::new(),
            made: Vec::new(),
            changed: None,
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

    /// Put what settled last back where it was, with whatever settled in the
    /// same go: a request for each, as each may be on another computer. None:
    /// nothing was left to undo.
    pub fn undo_settle(&mut self) -> Vec<MissionSettleRequest> {
        let Some(batch) = self.undo.last().map(|u| u.batch) else {
            return Vec::new();
        };
        let mut back = Vec::new();
        while let Some(last) = self.undo.pop_if(|u| u.batch == batch) {
            let mut profiles = self.map.profiles.iter_mut();
            let Some(profile) = profiles.find(|p| p.profile_id == last.profile_id) else {
                continue;
            };
            profile.settled_count = profile.settled_count.saturating_sub(1);
            profile.recent_settled_notches.pop();
            back.push(settle_request(&last.project, false));
            let at = last.index.min(profile.projects.len());
            profile.projects.insert(at, last.project);
        }
        back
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
                if !env.reachable {
                    quieten(project);
                }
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
                    // One profile, two computers: the newer word counts.
                    let newer = |x: &Option<ProfileStanding>| x.as_ref().map(|x| x.written_at);
                    if newer(&theirs.standing) > newer(&ours.standing) {
                        ours.standing.clone_from(&theirs.standing);
                    }
                    ours.dates.append(&mut theirs.dates);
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
    fold_handed_over(&mut out);
    out
}

/// A computer that is away tells nothing of now: what was at work or waited
/// when it was last heard of is neither here.
fn quieten(project: &mut MapProject) {
    project.working_since = None;
    project.live_verb = None;
    if project.state == MapProjectState::Planning {
        project.state = MapProjectState::Open;
    }
    for task in &mut project.tasks {
        task.live_verb = None;
        if matches!(task.state, MapTaskState::Working | MapTaskState::NeedsYou) {
            task.state = MapTaskState::Queued;
        }
    }
}

/// Work one computer's agent handed to another is that agent's task, not a
/// project of its own beside it: it stands once, under who asked for it, with
/// what its own computer knows of it. While the asking computer is away it
/// stands by itself, where it can be answered.
fn fold_handed_over(map: &mut MissionMap) {
    let here = |on: &Option<MapEnvironment>| on.as_ref().is_none_or(|e| e.reachable);
    // Task thread → the project that asked for it.
    let mut askers: HashMap<String, (String, String)> = HashMap::new();
    for project in map.profiles.iter().flat_map(|p| &p.projects) {
        if !here(&project.runs_on) {
            continue;
        }
        for task in project.tasks.iter().filter(|t| t.runs_on.is_some()) {
            let asker = (project.project_id.clone(), project.title.clone());
            askers.insert(task.thread_id.clone(), asker);
        }
    }
    askers.retain(|task, (asker, _)| task != asker);
    if askers.is_empty() {
        return;
    }
    let mut there: HashMap<String, MapProject> = HashMap::new();
    for profile in &mut map.profiles {
        for list in [&mut profile.projects, &mut profile.parked_projects] {
            for project in list.extract_if(.., |p| askers.contains_key(&p.lead_thread_id)) {
                there.insert(project.lead_thread_id.clone(), project);
            }
        }
    }
    let mut asks: HashSet<String> = HashSet::new();
    for item in &mut map.attention {
        if !there.contains_key(&item.root_thread_id) {
            continue;
        }
        if let Some((asker, title)) = askers.get(&item.root_thread_id) {
            asks.insert(std::mem::replace(&mut item.root_thread_id, asker.clone()));
            item.project_title = title.clone();
        }
    }
    let tasks = map.profiles.iter_mut().flat_map(|p| &mut p.projects);
    for task in tasks.flat_map(|p| &mut p.tasks) {
        let Some(own) = there.get(&task.thread_id) else {
            continue;
        };
        if asks.contains(&task.thread_id) {
            task.state = MapTaskState::NeedsYou;
        }
        task.engine = own.engine.clone();
        task.live_verb = own.live_verb.clone();
        task.heat = own.heat.clone();
        task.activity_seq = own.activity_seq;
        task.live_subagents = own.live_subagents;
        task.total_subagents = own.total_subagents;
        task.last_activity_at = task.last_activity_at.max(own.last_activity_at);
        if own.outcome.is_some() {
            task.outcome = own.outcome.clone();
        }
    }
}

fn has_any(profile: &MapProfile, project_id: &str) -> bool {
    profile
        .projects
        .iter()
        .chain(&profile.parked_projects)
        .any(|p| p.project_id == project_id)
}
