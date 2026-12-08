//! Agents: the whole delegation family of the open conversation — the main
//! agent at the top and every subagent under it, nested — whichever member
//! is open. A subagent's chat shows its parent and siblings too, so the tab
//! is never empty just because the open thread delegated nothing itself.
//!
//! Two sources, joined per subagent:
//! - the sidebar inbox (`GET /inbox`, polled while anything works): which
//!   threads exist, who delegated them, and whether they run now. It is the
//!   same live list the sidebar shows, so a subagent appears here the moment
//!   it appears there;
//! - the orchestrator's tasks (`/tasks`): titles, engines, summaries and
//!   errors. The open thread's come from its chat (`chat::orchestration`);
//!   the other parents' (the main agent, when a subagent is open) are read
//!   here, and kept across thread switches.
//!
//! While the tab is shown it re-reads both every few seconds (with the
//! window in front), so it updates while agents work, not only when they
//! finish. Opening an agent from the tab leaves a trail: a Back row returns
//! to where the person came from, step by step.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use chrono::Utc;
use rune::{Color, El, col, el, icon, row};
use rune_kit::Kit;
use zlo_client::ClientError;
use zlo_client::inbox::{InboxRow, InboxStatus};
use zlo_client::orchestration::{TaskStatus, TaskView};

use super::bridge;
use super::ui::{self, sm, sm_med, tiny, xs};
use super::{Dock, Tab};
use crate::design::Palette;
use crate::icons;
use crate::jobs;
use crate::state::State;

/// Refresh period while a family member works.
const LIVE_POLL: Duration = Duration::from_secs(3);
/// Refresh period while nothing does (a new delegation still shows up).
const IDLE_POLL: Duration = Duration::from_secs(15);
/// Delegation depth followed before giving up (cycles are guarded too).
const MAX_DEPTH: usize = 12;
/// Parents whose tasks one refresh reads.
const MAX_FETCH: usize = 8;
/// Steps the Back trail remembers.
const MAX_TRAIL: usize = 32;
/// Parents whose tasks are kept: past this, parents outside the open
/// thread's family are dropped (read again if the person goes back).
const MAX_TASK_PARENTS: usize = 64;
/// How the backend titles a delegated child before it has a real title.
const CHILD_PROMPT_TITLE: &str = "You are a delegated child agent";

/// The tab's memory across thread switches (`s.workspace.agents`).
#[derive(Default)]
pub struct AgentsNav {
    /// Threads left by opening an agent from this tab, oldest first.
    trail: Vec<String>,
    /// The thread the last tab click opened: the trail holds while it is
    /// the open one, and resets once the person goes elsewhere.
    landed: Option<String>,
    /// Tasks of family parents other than the open thread, by parent id.
    tasks: HashMap<String, Vec<TaskView>>,
    loading: bool,
    /// Another refresh was asked for while one was in flight.
    stale: bool,
    polling: bool,
    /// Turns the bounded parent reads so every parent gets read in time.
    turn: usize,
    /// The group the list is narrowed to (`None` shows every agent).
    filter: Option<Group>,
    /// Agents whose summary is shown in full, by member key.
    unfolded: HashSet<String>,
}

impl AgentsNav {
    /// A computer switch: the old computer's tasks and trail mean nothing
    /// there, and a read in flight will never land (`jobs::run` drops it).
    /// The refresh loop runs on; it stops by itself once the tab hides.
    pub(crate) fn reset_for_switch(&mut self) {
        crate::chat::orchestration::forget_delegations();
        let polling = self.polling;
        *self = Self {
            polling,
            ..Self::default()
        };
    }
}

// ── family model ──

/// One agent in the family tree.
struct Member<'a> {
    /// Its conversation; `None` for a task that has not started one yet.
    thread: Option<String>,
    key: String,
    depth: usize,
    row: Option<&'a InboxRow>,
    task: Option<&'a TaskView>,
}

/// A subagent before it is placed: its conversation, inbox row and task.
type Child<'a> = (Option<String>, Option<&'a InboxRow>, Option<&'a TaskView>);

fn open_id(s: &State) -> Option<&str> {
    s.chat.as_ref().map(|c| c.thread_id.as_str())
}

/// Tasks `thread` delegated, from its chat when open, else from the tab's reads.
fn tasks_of<'a>(s: &'a State, thread: &str) -> &'a [TaskView] {
    if open_id(s) == Some(thread) {
        return bridge::tasks(s);
    }
    s.workspace
        .agents
        .tasks
        .get(thread)
        .map_or(&[], Vec::as_slice)
}

/// Who delegated `thread`: the inbox, the chat's lineage, or a task read here.
fn parent_of(s: &State, thread: &str) -> Option<String> {
    if let Some(p) = s
        .workspace
        .inbox
        .row(thread)
        .and_then(|r| r.parent_thread_id.clone())
    {
        return Some(p);
    }
    if let Some(task) = crate::chat::orchestration::delegation(thread)
        && !task.parent_thread_id.is_empty()
    {
        return Some(task.parent_thread_id);
    }
    s.workspace.agents.tasks.iter().find_map(|(parent, tasks)| {
        tasks
            .iter()
            .any(|t| t.child_thread_id.as_deref() == Some(thread))
            .then(|| parent.clone())
    })
}

/// `thread` and its delegators up to the main agent, innermost first.
fn ancestry(s: &State, thread: &str) -> Vec<String> {
    let mut chain = vec![thread.to_string()];
    let mut seen = HashSet::from([thread.to_string()]);
    while chain.len() <= MAX_DEPTH {
        let Some(parent) = chain.last().and_then(|t| parent_of(s, t)) else {
            break;
        };
        if !seen.insert(parent.clone()) {
            break;
        }
        chain.push(parent);
    }
    chain
}

/// Whether the inbox or a task says this agent runs now.
fn is_live(s: &State, row: Option<&InboxRow>, task: Option<&TaskView>) -> bool {
    row.is_some_and(|r| {
        matches!(
            s.workspace.inbox.shown_status(r),
            Some(InboxStatus::Working | InboxStatus::Background | InboxStatus::NeedsInput)
        )
    }) || task.is_some_and(|t| t.status.is_live())
}

/// `parent`'s direct subagents: its tasks joined with the inbox rows that
/// name it as parent (a row without a task yet still shows). Live first,
/// newest first.
fn children_of<'a>(s: &'a State, parent: &str) -> Vec<Child<'a>> {
    let inbox = &s.workspace.inbox;
    let mut out: Vec<Child<'_>> = Vec::new();
    let mut threads = HashSet::new();
    for task in tasks_of(s, parent) {
        let thread = task.child_thread_id.clone();
        if let Some(t) = &thread
            && !threads.insert(t.clone())
        {
            continue;
        }
        let row = thread.as_deref().and_then(|t| inbox.row(t));
        out.push((thread, row, Some(task)));
    }
    for row in &inbox.list.rows {
        if row.parent_thread_id.as_deref() == Some(parent)
            && row.thread_id != parent
            && threads.insert(row.thread_id.clone())
        {
            out.push((Some(row.thread_id.clone()), Some(row), None));
        }
    }
    let born = |row: Option<&InboxRow>, task: Option<&TaskView>| {
        task.map(|t| t.created_at)
            .or_else(|| row.and_then(|r| r.working_since))
            .or_else(|| row.map(|r| r.last_activity_at))
            .unwrap_or(0)
    };
    // Agents waiting on the person lead, then the working ones.
    let rank = |row: Option<&InboxRow>, task: Option<&TaskView>| match status(s, row, task).1 {
        Group::Needs => 0,
        _ if is_live(s, row, task) => 1,
        _ => 2,
    };
    out.sort_by_key(|(_, row, task)| (rank(*row, *task), -born(*row, *task)));
    out
}

/// The family of the open thread: the main agent (depth 0) and every
/// subagent under it, depth first. Empty when the open thread neither
/// delegated nor was delegated.
fn family(s: &State) -> Vec<Member<'_>> {
    let Some(open) = open_id(s) else {
        return Vec::new();
    };
    let root = ancestry(s, open).pop().unwrap_or_else(|| open.to_string());
    let mut out = vec![Member {
        thread: Some(root.clone()),
        key: root.clone(),
        depth: 0,
        row: s.workspace.inbox.row(&root),
        task: None,
    }];
    let mut seen = HashSet::from([root.clone()]);
    let mut stack: Vec<(usize, Child<'_>)> = children_of(s, &root)
        .into_iter()
        .rev()
        .map(|c| (1, c))
        .collect();
    while let Some((depth, (thread, row, task))) = stack.pop() {
        let key = match (&thread, task) {
            (Some(t), _) => t.clone(),
            (None, Some(task)) => format!("task-{}", task.task_id),
            (None, None) => continue,
        };
        if !seen.insert(key.clone()) {
            continue;
        }
        if let Some(t) = &thread
            && depth < MAX_DEPTH
        {
            stack.extend(children_of(s, t).into_iter().rev().map(|c| (depth + 1, c)));
        }
        out.push(Member {
            thread,
            key,
            depth,
            row,
            task,
        });
    }
    if out.len() == 1 && open == root {
        // Nobody delegated anything: no family to show.
        out.clear();
    }
    out
}

/// (working, total) subagents in the open thread's family, for the tab's
/// pill, badge and status line.
pub(super) fn summary(s: &State) -> (usize, usize) {
    summary_of(s, &family(s))
}

/// [`summary`] over a family already worked out.
fn summary_of(s: &State, fam: &[Member<'_>]) -> (usize, usize) {
    let subs = fam.iter().filter(|m| m.depth > 0);
    let live = subs.clone().filter(|m| is_live(s, m.row, m.task)).count();
    (live, subs.count())
}

// ── navigation ──

impl AgentsNav {
    /// The person goes from `from` to `target` through the tab.
    fn record(&mut self, from: Option<&str>, target: &str) {
        if let Some(from) = from.filter(|f| *f != target) {
            if self.landed.as_deref() != Some(from) {
                // The person went elsewhere since the last tab click.
                self.trail.clear();
            }
            match self.trail.iter().position(|t| t == target) {
                // Back to a thread already on the trail: drop the steps after it.
                Some(i) => self.trail.truncate(i),
                None => {
                    self.trail.push(from.to_string());
                    if self.trail.len() > MAX_TRAIL {
                        self.trail.remove(0);
                    }
                }
            }
        }
        self.landed = Some(target.to_string());
    }
}

/// Open `target` from the tab, remembering where the person was.
fn open_tracked(s: &mut State, target: String) {
    let from = open_id(s).map(str::to_string);
    s.workspace.agents.record(from.as_deref(), &target);
    crate::workspace::open_thread(s, target);
    ensure_poll(s);
}

/// One step back along the trail.
fn back(s: &mut State) {
    let nav = &mut s.workspace.agents;
    let Some(prev) = nav.trail.pop() else { return };
    nav.landed = Some(prev.clone());
    crate::workspace::open_thread(s, prev);
    ensure_poll(s);
}

/// Where Back goes, while the trail holds.
fn back_target(s: &State) -> Option<&str> {
    let nav = &s.workspace.agents;
    let open = open_id(s)?;
    (nav.landed.as_deref() == Some(open))
        .then(|| nav.trail.last().map(String::as_str))
        .flatten()
}

// ── refresh ──

/// The trail holds only while the tab's last click is the open thread:
/// any other way of changing threads (sidebar, search) drops it, so a
/// later return there does not bring an old Back row back. Cheap: the
/// app's poll calls it.
pub(crate) fn sync_trail(s: &mut State) {
    let open = open_id(s).map(str::to_string);
    let nav = &mut s.workspace.agents;
    if nav.landed.is_some() && nav.landed != open {
        nav.landed = None;
        nav.trail.clear();
    }
}

/// The tab is on screen for an open chat, with the window in front and
/// the battery saver off: only then does it keep itself fresh.
fn visible(s: &State) -> bool {
    s.chat.is_some()
        && s.page == crate::state::Page::Chat
        && crate::workspace::window_active(s)
        && !crate::design::look::saving(s)
        && super::dock_open(s, Dock::Side)
        && super::dock_tab(s, Dock::Side) == Tab::Agents
}

/// The tab was shown: read now, and keep reading while it shows.
pub(super) fn load(s: &mut State) {
    if s.workspace.agents.polling {
        crate::workspace::refresh_inbox(s);
        refresh(s);
    } else {
        // Starting the loop reads at once.
        ensure_poll(s);
    }
}

/// Start the tab's refresh loop if it shows and none runs. It stops once
/// the tab hides, the window goes behind or the battery saver holds; the
/// app's poll calls this, so coming back restarts it with a read at once.
pub(crate) fn ensure_poll(s: &mut State) {
    if s.workspace.agents.polling || !visible(s) {
        return;
    }
    s.workspace.agents.polling = true;
    crate::workspace::refresh_inbox(s);
    refresh(s);
    schedule_tick(s);
}

fn schedule_tick(s: &State) {
    let live = summary(s).0 > 0
        || open_id(s).is_some_and(|id| {
            s.workspace
                .inbox
                .row(id)
                .is_some_and(|r| is_live(s, Some(r), None))
        });
    let delay = if live { LIVE_POLL } else { IDLE_POLL };
    jobs::after_if(s, delay, |s, _| {
        if !visible(s) {
            s.workspace.agents.polling = false;
            return false;
        }
        // The inbox's own poll stops when nothing it lists works; a
        // sibling started elsewhere must still show up here.
        crate::workspace::refresh_inbox(s);
        refresh(s);
        schedule_tick(s);
        false
    });
}

/// Re-read the open thread's orchestration and the other family parents'
/// tasks. Coalesces like the chat's refresh.
pub(crate) fn refresh(s: &mut State) {
    let Some(open) = open_id(s).map(str::to_string) else {
        return;
    };
    // The open chat polls its own tasks while anything moves; read them
    // here only when it does not, so the two never double up.
    if !crate::chat::orchestration::polling(s, &open) {
        crate::chat::orchestration::refresh(s, &open);
    }
    // Parents to read: the open thread's delegators, and every family
    // member the inbox says delegated something — except the open thread,
    // whose chat reads its own.
    let mut parents: Vec<String> = ancestry(s, &open).into_iter().skip(1).collect();
    for m in family(s) {
        let Some(t) = m.thread else { continue };
        let delegated = s
            .workspace
            .inbox
            .list
            .rows
            .iter()
            .any(|r| r.parent_thread_id.as_deref() == Some(t.as_str()));
        if delegated && t != open && !parents.contains(&t) {
            parents.push(t);
        }
    }
    let nav = &mut s.workspace.agents;
    if parents.is_empty() {
        return;
    }
    // Bounded: parents never read come first, then the rest in turns, so
    // a large family's every parent is read within a few ticks.
    let (mut fresh, mut known): (Vec<String>, Vec<String>) = parents
        .into_iter()
        .partition(|p| !nav.tasks.contains_key(p));
    if !known.is_empty() {
        let at = nav.turn % known.len();
        known.rotate_left(at);
    }
    nav.turn = nav.turn.wrapping_add(MAX_FETCH);
    fresh.append(&mut known);
    let mut parents = fresh;
    parents.truncate(MAX_FETCH);
    if nav.loading {
        nav.stale = true;
        return;
    }
    nav.loading = true;
    jobs::run(
        s,
        "agents",
        move |c| async move {
            let reads = parents.iter().map(|p| c.thread_tasks(p));
            let results = futures::future::join_all(reads).await;
            Ok::<_, ClientError>(parents.into_iter().zip(results).collect::<Vec<_>>())
        },
        |s, result, _| {
            let nav = &mut s.workspace.agents;
            nav.loading = false;
            if let Ok(results) = result {
                for (parent, read) in results {
                    match read {
                        Ok(t) => {
                            nav.tasks.insert(parent, t.tasks);
                        }
                        // silent-ok: a thread the orchestrator never saw
                        // delegated nothing.
                        Err(e) if e.is_not_found() => {
                            nav.tasks.remove(&parent);
                        }
                        Err(e) => tracing::debug!(error = %e, "family tasks read failed"),
                    }
                }
            }
            if s.workspace.agents.tasks.len() > MAX_TASK_PARENTS {
                let family: HashSet<String> =
                    family(s).into_iter().filter_map(|m| m.thread).collect();
                let tasks = &mut s.workspace.agents.tasks;
                tasks.retain(|parent, _| family.contains(parent));
                // Still too many (one huge family): keep an arbitrary bound.
                while tasks.len() > MAX_TASK_PARENTS {
                    let Some(k) = tasks.keys().next().cloned() else {
                        break;
                    };
                    tasks.remove(&k);
                }
            }
            let nav = &mut s.workspace.agents;
            if std::mem::take(&mut nav.stale) {
                refresh(s);
            }
            // Fetch titles of members the inbox has not titled.
            let missing: Vec<String> = family(s)
                .into_iter()
                .filter_map(|m| m.thread)
                .filter(|t| s.workspace.inbox.row(t).is_none())
                .collect();
            crate::workspace::titles_ensure(s, missing);
        },
    );
}

/// Cancel a live task. The open thread's goes through its chat; another
/// parent's is cancelled here and re-read.
fn cancel(s: &mut State, parent: String, task_id: String) {
    if open_id(s) == Some(parent.as_str()) {
        bridge::cancel_task(s, task_id);
        return;
    }
    jobs::run(
        s,
        "agents",
        move |c| async move { c.cancel_task(&task_id).await },
        |s, result, tx| {
            tx.animated();
            if let Err(e) = result
                && let Some(open) = open_id(s).map(str::to_string)
            {
                crate::chat::report_error(s, &open, format!("Couldn't cancel the subagent: {e}"));
            }
            refresh(s);
        },
    );
}

// ── view ──

/// What an agent is up to, as the tab groups and filters it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Group {
    /// Waits on the person.
    Needs,
    Working,
    Done,
    /// Failed, interrupted, or stopped by a usage limit.
    Failed,
    /// Stopped or cancelled, or never ran.
    Stopped,
}

impl Group {
    const ALL: [Group; 5] = [
        Group::Needs,
        Group::Working,
        Group::Done,
        Group::Failed,
        Group::Stopped,
    ];

    fn label(self) -> &'static str {
        match self {
            Group::Needs => "Needs you",
            Group::Working => "Working",
            Group::Done => "Done",
            Group::Failed => "Failed",
            Group::Stopped => "Stopped",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Group::Needs => "needs",
            Group::Working => "working",
            Group::Done => "done",
            Group::Failed => "failed",
            Group::Stopped => "stopped",
        }
    }

    fn color(self, p: &Palette) -> Color {
        match self {
            Group::Needs => p.warning,
            Group::Working => p.accent,
            Group::Done => p.success,
            Group::Failed => p.danger,
            Group::Stopped => p.text_faint,
        }
    }
}

/// What an agent is doing now: its group, and the words for it. The inbox
/// says what the thread is doing now (a follow-up in a subagent's chat can
/// fail after its task completed), so it wins while it has something to
/// say; otherwise the task's outcome speaks.
fn status(s: &State, row: Option<&InboxRow>, task: Option<&TaskView>) -> (&'static str, Group) {
    let shown = row.and_then(|r| s.workspace.inbox.shown_status(r));
    match (shown, task) {
        (Some(InboxStatus::NeedsInput), _) => ("Needs you", Group::Needs),
        (Some(InboxStatus::Working), _) => ("Working", Group::Working),
        (Some(InboxStatus::Background), _) => ("Waiting on its subagents", Group::Working),
        (Some(InboxStatus::Limited), _) => ("Usage limit", Group::Failed),
        (Some(InboxStatus::Interrupted), _) => ("Interrupted", Group::Failed),
        (Some(InboxStatus::Failed), _) => ("Failed", Group::Failed),
        (Some(InboxStatus::Stopped), _) => ("Stopped", Group::Stopped),
        (_, Some(t)) => (
            t.status.label(),
            match t.status {
                TaskStatus::Completed => Group::Done,
                TaskStatus::Failed | TaskStatus::Interrupted => Group::Failed,
                status if status.is_live() => Group::Working,
                _ => Group::Stopped,
            },
        ),
        _ => ("Idle", Group::Stopped),
    }
}

/// "3 min" from Unix milliseconds to now (or to the finish).
pub(super) fn elapsed(task: &TaskView) -> Option<String> {
    let start = task.started_at.unwrap_or(task.created_at);
    if start <= 0 {
        return None;
    }
    let end = task
        .finished_at
        .unwrap_or_else(|| Utc::now().timestamp_millis());
    Some(span((end - start) / 1000))
}

fn span(secs: i64) -> String {
    match secs.max(0) {
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min", s / 60),
        s => format!("{} h {} min", s / 3600, (s % 3600) / 60),
    }
}

/// A row's own title, unless it is still the delegation prompt.
fn row_title(row: Option<&InboxRow>) -> Option<String> {
    row.and_then(|r| r.title.clone())
        .filter(|t| !t.trim().is_empty() && !t.starts_with(CHILD_PROMPT_TITLE))
}

fn title(s: &State, m: &Member<'_>) -> String {
    let task_title = m
        .task
        .map(|t| t.title.trim().to_string())
        .filter(|t| !t.is_empty() && !t.starts_with(CHILD_PROMPT_TITLE));
    let fallback = if m.depth == 0 {
        "Main agent"
    } else {
        "Subagent"
    };
    // A subagent's task title says what it was asked; the main agent's
    // conversation title says what the thread is about.
    let picked = if m.depth == 0 {
        row_title(m.row).or(task_title)
    } else {
        task_title.or_else(|| row_title(m.row))
    };
    picked
        .or_else(|| {
            m.thread
                .as_deref()
                .and_then(|t| crate::workspace::title_of(s, t))
                .filter(|t| !t.starts_with(CHILD_PROMPT_TITLE))
        })
        .unwrap_or_else(|| fallback.into())
}

/// The Agents tab's fork button, for the dock's title row.
pub(super) fn actions(k: &Kit) -> Vec<El> {
    vec![
        ui::ibtn(&icons::GIT_FORK, "Fork this conversation")
            .on_press(bridge::fork)
            .build(k)
            .key("agents-fork"),
    ]
}

/// The mark at a row's start: what the agent is doing, readable without
/// its colour. A live agent's dot pulses.
fn mark(p: &Palette, key: &str, group: Group, idle: bool) -> El {
    let color = group.color(p);
    let inner = match group {
        Group::Needs | Group::Working => {
            crate::design::kit::loops::status_dot(&format!("{key}-dot"), color, true)
        }
        Group::Done => icon(&icons::CHECK, 13.).color(color),
        Group::Failed => icon(&icons::CLOSE, 13.).color(color),
        // Never ran: a hollow dot. Stopped: a dash.
        Group::Stopped if idle => el().size(7., 7.).radius(3.5).border(1.5, color),
        Group::Stopped => icon(&icons::MINUS, 13.).color(color),
    };
    el().size(16., 18.).center().a11y_hidden().child(inner)
}

/// The model an agent runs on: its provider's logo and the model's name.
fn engine(s: &State, m: &Member<'_>) -> Option<(El, String)> {
    let (runtime, provider, model) = match (m.task, m.row.and_then(|r| r.engines.first())) {
        (Some(t), _) => (
            t.runtime.as_str(),
            t.provider.as_deref(),
            t.model.as_deref(),
        ),
        (None, Some(e)) => (
            e.runtime_id.as_str(),
            e.provider.as_deref(),
            e.model.as_deref(),
        ),
        (None, None) => return None,
    };
    let name = model.or(provider).unwrap_or(runtime).trim();
    if name.is_empty() {
        return None;
    }
    let ids: Vec<&str> = provider.into_iter().chain([runtime]).chain(model).collect();
    Some((
        crate::design::brands::provider_logo(s, &ids, 12.),
        name.to_string(),
    ))
}

/// A note worth a "More" button: longer than two lines can hold.
fn long_note(note: &str) -> bool {
    note.chars().count() > 96 || note.trim().contains('\n')
}

/// One agent's row. The whole row opens its conversation.
fn agent(s: &State, k: &Kit, m: &Member<'_>, open: Option<&str>, flat: bool) -> El {
    let p = &s.palette;
    let (word, group) = status(s, m.row, m.task);
    let live = matches!(group, Group::Needs | Group::Working);
    let here = m.thread.as_deref().is_some_and(|t| Some(t) == open);
    let name = title(s, m);
    let time = match m.task {
        Some(task) => elapsed(task),
        None if live => m
            .row
            .and_then(|r| r.working_since)
            .map(|ms| span((Utc::now().timestamp_millis() - ms) / 1000)),
        None => None,
    };

    let mut head = row().w_full().gap(6.).items_center().child(
        ui::line(
            name.clone(),
            if m.depth == 0 { sm_med() } else { sm() },
            p.text,
        )
        .shrink()
        .min_w(0.)
        .help_when_truncated(name.clone()),
    );
    if m.depth == 0 {
        head = head.child(ui::line("Main", tiny(), p.text_faint));
    }
    head = head.child(ui::grow());
    if here {
        head = head.child(row().child(ui::line("Viewing", tiny(), p.text_faint)));
    } else if let Some(time) = time {
        // In a row of its own, so a long title shortens and the time stays whole.
        head = head.child(row().child(ui::line(time, xs(), p.text_faint)));
    }
    if let Some(task) = m.task
        && task.status.is_live()
        && !task.cancel_requested
    {
        let (parent, id) = (task.parent_thread_id.clone(), task.task_id.clone());
        head = head.child(
            ui::ibtn(&icons::SQUARE, "Stop this subagent")
                .on_press(move |s: &mut State| cancel(s, parent.clone(), id.clone()))
                .build(k)
                .key(format!("agent-cancel-{}", task.task_id)),
        );
    }

    let mut meta = row().w_full().gap(5.).items_center().min_h(16.);
    if let Some((logo, model)) = engine(s, m) {
        meta = meta
            .child(logo)
            .child(ui::line(model, xs(), p.text_muted).shrink().min_w(0.))
            .child(ui::line("·", xs(), p.text_faint));
    }
    meta = meta.child(
        ui::line(
            word,
            xs(),
            match group {
                Group::Needs | Group::Failed => group.color(p),
                _ => p.text_faint,
            },
        )
        .shrink()
        .min_w(0.),
    );

    let mut body = col().grow(1.).min_w(0.).gap(1.).child(head).child(meta);
    // A live agent says what it is on; a finished one what came of it.
    let progress = m.task.filter(|_| live).and_then(|t| t.progress.as_ref());
    let note = m.task.and_then(|t| {
        t.error
            .clone()
            .or_else(|| progress.and_then(|g| g.latest_output.clone().or(g.last_tool.clone())))
            .or_else(|| t.summary.clone())
            .filter(|n| !n.trim().is_empty())
            .map(|n| (n, t.error.is_some()))
    });
    if let Some((note, failed)) = note {
        let unfolded = s.workspace.agents.unfolded.contains(&m.key);
        let ink = if failed { p.danger } else { p.text_muted };
        let lines = match (progress.is_some(), unfolded) {
            (true, _) => 1,
            (false, true) => 24,
            (false, false) => 2,
        };
        body = body.child(
            ui::para(note.trim().to_string(), xs(), ink)
                .max_lines(lines)
                .pt(3.),
        );
        if progress.is_none() && long_note(&note) {
            let key = m.key.clone();
            body = body.child(
                row().pt(2.).child(
                    row()
                        .key(format!("agent-more-{}", m.key))
                        .role("button")
                        .label(if unfolded { "Show less" } else { "Show more" })
                        .gap(3.)
                        .items_center()
                        .cursor(rune::Cursor::Pointer)
                        .hover_group()
                        .child(
                            ui::line(if unfolded { "Less" } else { "More" }, xs(), p.text_faint)
                                .group_color(p.text),
                        )
                        .child(crate::design::kit::chevron(
                            "chevron",
                            unfolded,
                            crate::design::kit::Turn::Flip,
                            10.,
                            p.text_faint,
                        ))
                        .on_press(move |s: &mut State| {
                            let set = &mut s.workspace.agents.unfolded;
                            if !set.remove(&key) {
                                set.insert(key.clone());
                            }
                        }),
                ),
            );
        }
    }

    // A subagent's own subagents hang under it on a rail.
    let rails = if flat {
        0
    } else {
        m.depth.saturating_sub(1).min(4)
    };
    let mut line = row()
        .key(format!("agent-{}", m.key))
        // Live-sorted: a resort glides, an arrival wipes in, in commits
        // that animate.
        .motion(crate::design::motion::ROW_RESORT)
        .transition(rune::Transition::reveal(rune::Edge::Top))
        .w_full()
        .pl(8.)
        .pr(8.)
        .py(7.)
        .gap(8.)
        .radius(8.)
        .fill(if here { p.active } else { Color::TRANSPARENT });
    for _ in 0..rails {
        line = line.child(
            el().w(8.)
                .self_stretch()
                .child(el().absolute(7., -7.).w(1.).h_full().fill(p.border)),
        );
    }
    line = line
        .child(mark(p, &m.key, group, m.task.is_none() && word == "Idle"))
        .child(body);
    let opens = m.thread.clone().filter(|_| !here);
    let line = match opens {
        Some(thread) => line
            .role("button")
            .label(format!("Open {name}"))
            .focusable(true)
            .focus_ring(2., -2., crate::design::kit(p).c.border_focus)
            .hover(p.hover)
            .press(p.hover)
            .hover_motion(crate::design::motion::HOVER, crate::design::motion::HOVER)
            .press_scale(crate::design::motion::PRESS_CARD)
            .cursor(rune::Cursor::Pointer)
            .on_press(move |s: &mut State| open_tracked(s, thread.clone())),
        None => line,
    };
    el().w_full().px(6.).child(line)
}

/// One filter chip: a group's name and how many agents are in it.
fn chip(s: &State, group: Option<Group>, count: usize, on: bool) -> El {
    let p = &s.palette;
    let label = group.map_or("All", Group::label);
    let mut chip = row()
        .key(format!("agents-chip-{}", group.map_or("all", Group::id)))
        .role("button")
        .label(format!("{label}: {count}"))
        .focusable(true)
        .focus_ring(2., 2., crate::design::kit(p).c.border_focus)
        .h(24.)
        .px(9.)
        .gap(5.)
        .items_center()
        .radius(12.)
        .fill(if on { p.active } else { Color::TRANSPARENT })
        .border(1., if on { p.border_strong } else { p.border })
        .hover(p.hover)
        .press(p.hover)
        .hover_motion(crate::design::motion::HOVER, crate::design::motion::HOVER)
        .press_scale(crate::design::motion::PRESS)
        .motion(crate::design::motion::SLIDE)
        .cursor(rune::Cursor::Pointer);
    if let Some(group) = group {
        chip = chip.child(ui::dot(group.color(p), 6.));
    }
    chip.child(ui::line(
        label,
        ui::xs_med(),
        if on { p.text } else { p.text_muted },
    ))
    .child(ui::line(count.to_string(), xs(), p.text_faint))
    .on_press(move |s: &mut State| s.workspace.agents.filter = group)
}

/// How many subagents are in each group, in [`Group::ALL`]'s order.
fn tally(s: &State, fam: &[Member<'_>]) -> [usize; 5] {
    let mut out = [0; 5];
    for m in fam.iter().filter(|m| m.depth > 0) {
        let group = status(s, m.row, m.task).1;
        if let Some(ix) = Group::ALL.iter().position(|g| *g == group) {
            out[ix] += 1;
        }
    }
    out
}

/// The filter in force: the picked group while any agent is in it.
fn filter_of(s: &State, counts: &[usize; 5]) -> Option<Group> {
    s.workspace.agents.filter.filter(|g| {
        Group::ALL
            .iter()
            .position(|x| x == g)
            .is_some_and(|ix| counts[ix] > 0)
    })
}

/// The strip over the subagents: how the work stands as one bar, and a
/// chip per group to narrow the list to it.
fn overview(s: &State, counts: &[usize; 5], filter: Option<Group>) -> El {
    let p = &s.palette;
    let total: usize = counts.iter().sum();
    let mut bar = row()
        .key("agents-progress")
        .w_full()
        .h(3.)
        .gap(2.)
        .a11y_hidden();
    // Done first, so the bar fills from the left as the work lands.
    for group in [
        Group::Done,
        Group::Working,
        Group::Needs,
        Group::Failed,
        Group::Stopped,
    ] {
        let n = Group::ALL
            .iter()
            .position(|g| *g == group)
            .map_or(0, |ix| counts[ix]);
        if n > 0 {
            bar = bar.child(
                el().key(format!("agents-progress-{}", group.id()))
                    .grow(n as f32)
                    .h_full()
                    .radius(1.5)
                    .fill(match group {
                        Group::Done => p.text_muted,
                        Group::Stopped => p.border_strong,
                        other => other.color(p),
                    })
                    .motion(crate::design::motion::SLIDE),
            );
        }
    }
    let mut chips =
        row()
            .w_full()
            .gap(6.)
            .flex_wrap()
            .child(chip(s, None, total, filter.is_none()));
    for (group, n) in Group::ALL.iter().zip(counts) {
        if *n > 0 {
            chips = chips.child(chip(s, Some(*group), *n, filter == Some(*group)));
        }
    }
    col()
        .w_full()
        .px(14.)
        .pt(12.)
        .pb(6.)
        .gap(10.)
        .child(bar)
        .child(chips)
}

pub(super) fn view(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let open = open_id(s);
    let mut list = col().w_full().pt(4.);

    if let Some(prev) = back_target(s) {
        let name = crate::workspace::title_of(s, prev)
            .or_else(|| row_title(s.workspace.inbox.row(prev)))
            .filter(|t| !t.starts_with(CHILD_PROMPT_TITLE))
            .unwrap_or_else(|| "previous agent".into());
        list = list.child(
            el().w_full().px(6.).child(
                ui::hover_row(s, "agents-back")
                    .child(icon(&icons::ARROW_LEFT, 13.).color(p.text_muted))
                    .child(
                        ui::line(format!("Back to {name}"), sm(), p.text_muted)
                            .grow(1.)
                            .min_w(0.),
                    )
                    .on_press(back),
            ),
        );
    }

    let fam = family(s);
    if fam.is_empty() {
        list = list.child(ui::blank(
            s,
            &icons::BOT,
            "No subagents",
            "When this conversation hands work to other agents they show up here, each with what it is doing. Type @ in a message to bring in another profile.",
            Some(
                ui::outline("Fork this conversation")
                    .icon(&icons::GIT_FORK)
                    .on_press(bridge::fork)
                    .build(k)
                    .key("agents-fork-empty"),
            ),
        ));
    } else {
        let counts = tally(s, &fam);
        let filter = filter_of(s, &counts);
        let mut members = fam.iter();
        if let Some(root) = members.next() {
            list = list.child(agent(s, k, root, open, false));
        }
        list = list.child(overview(s, &counts, filter));
        for m in members {
            if filter.is_none_or(|g| status(s, m.row, m.task).1 == g) {
                list = list.child(agent(s, k, m, open, filter.is_some()));
            }
        }
    }

    let mut related: Vec<(&'static str, String)> = Vec::new();
    if let Some(lineage) = bridge::lineage(s) {
        if let Some(from) = &lineage.forked_from {
            related.push(("Forked from", from.source_thread.clone()));
        }
        for fork in &lineage.forks {
            if let Some(target) = &fork.target_thread {
                related.push(("Fork", target.clone()));
            }
        }
    }
    if !related.is_empty() {
        list = list.child(ui::heading(s, "Forks"));
        for (label, thread) in related {
            let title = bridge::title(s, &thread).unwrap_or_else(|| "Conversation".into());
            list = list.child(
                el().w_full().px(6.).child(
                    ui::hover_row(s, format!("agent-fork-{thread}"))
                        .child(icon(&icons::GIT_FORK, 12.).color(p.text_faint))
                        .child(ui::line(title, sm(), p.text).grow(1.).min_w(0.))
                        .child(ui::line(label, xs(), p.text_faint))
                        .on_press(move |s: &mut State| open_tracked(s, thread.clone())),
                ),
            );
        }
    }
    ui::scroll("agents-list", list)
}

/// Scenes: tasks `parent` delegated, as the tab would have read them.
pub(super) fn fixture_tasks(s: &mut State, parent: &str, tasks: Vec<TaskView>) {
    s.workspace.agents.tasks.insert(parent.into(), tasks);
}

#[cfg(test)]
mod tests {
    use zlo_client::inbox::{InboxState, InboxStatus};

    use super::*;
    use crate::state::State;

    fn task(id: &str, parent: &str, child: Option<&str>, status: &str, title: &str) -> TaskView {
        serde_json::from_value(serde_json::json!({
            "taskId": id, "title": title, "status": status, "parentThreadId": parent,
            "childThreadId": child, "createdAt": 1_000,
        }))
        .expect("task json")
    }

    fn row(id: &str, parent: Option<&str>, status: Option<InboxStatus>) -> InboxRow {
        let mut r = crate::workspace::fixtures::row(
            id,
            "You are a delegated child agent (T3 orchestrator task task_1",
            "default",
            InboxState::Inbox,
            1,
        );
        r.parent_thread_id = parent.map(Into::into);
        r.status = status;
        r
    }

    /// `open` is the open chat; the inbox lists `main` working on two
    /// subagents, one of which (`b`) has no task read yet.
    fn state(open: &str) -> State {
        let mut s = crate::chat::fixtures::test_state();
        let mut main = row("main", None, Some(InboxStatus::Background));
        main.title = Some("Subagents running in parallel".into());
        s.workspace.inbox.list.rows = vec![
            main,
            row("a", Some("main"), Some(InboxStatus::Working)),
            row("b", Some("main"), Some(InboxStatus::Working)),
        ];
        s.chat = Some(crate::chat::ChatState::new(open.into()));
        s
    }

    fn keys(s: &State) -> Vec<(String, usize)> {
        family(s).into_iter().map(|m| (m.key, m.depth)).collect()
    }

    #[test]
    fn a_subagents_chat_shows_its_whole_family() {
        let mut s = state("a");
        // Before any task read the inbox alone gives the tree.
        let fam = keys(&s);
        assert_eq!(fam[0], ("main".into(), 0));
        assert!(fam.contains(&("a".into(), 1)) && fam.contains(&("b".into(), 1)));
        assert_eq!(summary(&s), (2, 2), "both subagents work");

        // The main agent's tasks, read by the tab, title them.
        s.workspace.agents.tasks.insert(
            "main".into(),
            vec![task(
                "t1",
                "main",
                Some("a"),
                "running",
                "River-crossing designer",
            )],
        );
        let fam = family(&s);
        let a = fam.iter().find(|m| m.key == "a").expect("a listed");
        assert_eq!(title(&s, a), "River-crossing designer");
        let b = fam.iter().find(|m| m.key == "b").expect("b listed");
        assert_eq!(
            title(&s, b),
            "Subagent",
            "the delegation prompt is never a title"
        );
        assert_eq!(title(&s, &fam[0]), "Subagents running in parallel");
    }

    #[test]
    fn the_main_agent_lists_subagents_before_its_tasks_are_read() {
        let s = state("main");
        assert_eq!(summary(&s), (2, 2));
    }

    #[test]
    fn a_thread_that_delegated_nothing_has_no_family() {
        let mut s = state("solo");
        s.workspace.inbox.list.rows.push(row("solo", None, None));
        assert!(family(&s).is_empty());
        assert_eq!(summary(&s), (0, 0));
    }

    #[test]
    fn a_finished_task_outranks_an_idle_inbox_row() {
        let mut s = state("main");
        s.workspace.inbox.list.rows[1].status = None;
        let t = task("t1", "main", Some("a"), "completed", "Done thing");
        let (word, group) = status(&s, s.workspace.inbox.row("a"), Some(&t));
        assert_eq!((word, group), ("Done", Group::Done));
        // While the inbox says it works, that wins over a stale task.
        let (word, group) = status(&s, s.workspace.inbox.row("b"), Some(&t));
        assert_eq!((word, group), ("Working", Group::Working));
    }

    #[test]
    fn subagents_are_counted_by_what_they_are_doing() {
        let mut s = state("main");
        s.workspace.inbox.list.rows[1].status = Some(InboxStatus::NeedsInput);
        s.workspace.inbox.list.rows[2].status = None;
        s.workspace.agents.tasks.clear();
        let done = task("t2", "main", Some("b"), "completed", "Done thing");
        s.chat.as_mut().expect("chat").orchestration.tasks = vec![done];
        let fam = family(&s);
        let counts = tally(&s, &fam);
        // [needs, working, done, failed, stopped]; the main agent is not counted.
        assert_eq!(counts, [1, 0, 1, 0, 0]);
        // The agent waiting on the person leads the list.
        assert_eq!(fam[1].key, "a");

        // A filter holds only while an agent is in its group.
        s.workspace.agents.filter = Some(Group::Done);
        assert_eq!(filter_of(&s, &counts), Some(Group::Done));
        s.workspace.agents.filter = Some(Group::Failed);
        assert_eq!(
            filter_of(&s, &counts),
            None,
            "an emptied group shows everyone"
        );
    }

    #[test]
    fn only_long_summaries_offer_more() {
        assert!(!long_note("All twelve pages ported; scenes render."));
        assert!(long_note("one\ntwo"));
        assert!(long_note(&"word ".repeat(30)));
    }

    #[test]
    fn nested_subagents_hang_under_their_parent() {
        let mut s = state("main");
        s.workspace
            .inbox
            .list
            .rows
            .push(row("a1", Some("a"), Some(InboxStatus::Working)));
        let fam = keys(&s);
        let a = fam.iter().position(|m| m.0 == "a").expect("a");
        assert_eq!(fam[a + 1], ("a1".into(), 2), "a's own subagent follows it");
    }

    #[test]
    fn a_delegation_cycle_ends() {
        let mut s = state("a");
        s.workspace.inbox.list.rows[0].parent_thread_id = Some("a".into());
        // Terminates, and lists each thread once.
        let fam = keys(&s);
        let mut seen = HashSet::new();
        assert!(fam.iter().all(|(k, _)| seen.insert(k.clone())));
    }

    /// [`open_tracked`] without the chat machinery: the open thread is
    /// swapped by hand.
    fn go(s: &mut State, target: &str) {
        let from = open_id(s).map(str::to_string);
        s.workspace.agents.record(from.as_deref(), target);
        s.chat = Some(crate::chat::ChatState::new(target.into()));
    }

    #[test]
    fn the_trail_leads_back_step_by_step() {
        let mut s = state("main");
        assert_eq!(back_target(&s), None);
        go(&mut s, "a");
        assert_eq!(back_target(&s), Some("main"));
        go(&mut s, "b");
        assert_eq!(back_target(&s), Some("a"));
        // Clicking the main agent's card is going back: no loop.
        go(&mut s, "main");
        assert_eq!(back_target(&s), None);
        assert!(s.workspace.agents.trail.is_empty());
    }

    #[test]
    fn a_failed_follow_up_outranks_a_completed_task() {
        let mut s = state("main");
        s.workspace.inbox.list.rows[1].status = Some(InboxStatus::Failed);
        let t = task("t1", "main", Some("a"), "completed", "Done thing");
        let (word, group) = status(&s, s.workspace.inbox.row("a"), Some(&t));
        assert_eq!((word, group), ("Failed", Group::Failed));
    }

    #[test]
    fn a_sidebar_detour_does_not_revive_the_trail() {
        let mut s = state("main");
        go(&mut s, "a");
        // The sidebar goes to b, then back to a.
        s.chat = Some(crate::chat::ChatState::new("b".into()));
        sync_trail(&mut s);
        s.chat = Some(crate::chat::ChatState::new("a".into()));
        sync_trail(&mut s);
        assert_eq!(back_target(&s), None);
    }

    #[test]
    fn a_computer_switch_forgets_tasks_and_unblocks_reads() {
        let mut s = state("a");
        go(&mut s, "b");
        let nav = &mut s.workspace.agents;
        nav.loading = true;
        nav.polling = true;
        nav.tasks.insert("main".into(), Vec::new());
        nav.reset_for_switch();
        assert!(!nav.loading && nav.tasks.is_empty() && nav.trail.is_empty());
        assert!(nav.polling, "the live loop keeps its flag and ends itself");
    }

    #[test]
    fn going_elsewhere_drops_the_trail() {
        let mut s = state("main");
        go(&mut s, "a");
        // The sidebar opened another thread, not the tab.
        s.chat = Some(crate::chat::ChatState::new("b".into()));
        assert_eq!(
            back_target(&s),
            None,
            "Back only shows where the tab took you"
        );
        go(&mut s, "a");
        assert_eq!(s.workspace.agents.trail, vec!["b".to_string()]);
    }
}
