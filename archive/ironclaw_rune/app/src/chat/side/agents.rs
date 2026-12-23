//! Agents: who works, in two views behind one switch.
//!
//! "This thread" is the whole delegation family of the open conversation —
//! the main agent at the top and every subagent under it, nested —
//! whichever member is open. A subagent's chat shows its parent and
//! siblings too, so the view is never empty just because the open thread
//! delegated nothing itself.
//!
//! "Everywhere" is every computer ZLO is connected to and what runs on it
//! (`super::machines`, the line map). It is what the tab shows by itself
//! for a conversation with no subagents, so the tab always has something
//! to say; a pick by hand holds until another conversation's family shows.
//!
//! The rest of this file is the family view:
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
use std::time::{Duration, Instant};

use chrono::Utc;
use rune::TextEdit;
use zlo_client::ClientError;
use zlo_client::inbox::{InboxRow, InboxStatus};
use zlo_client::orchestration::TaskView;

use super::bridge;
use super::{Dock, Tab};
use crate::jobs;
use crate::state::State;

mod lane;
mod results;
mod scale;
mod view;
pub(crate) use view::Group;
use view::status;
pub(super) use view::{actions, elapsed, view};

/// Which agents the tab shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Scope {
    /// The open conversation's delegation family.
    Thread,
    /// Every computer and what runs on it.
    Everywhere,
}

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
/// Beats kept per task: the trail is recent steps, not a full log.
const MAX_BEATS: usize = 60;
/// Tasks whose beats are kept before the oldest families' are dropped.
const MAX_BEAT_TASKS: usize = 200;
/// How long Stop all stays armed after its first press.
pub(super) const STOP_ARMED_FOR: Duration = Duration::from_secs(4);
/// Coming to Everywhere reads the map by itself at most this often (its
/// Refresh button always reads).
const MAP_READ_EVERY: Duration = Duration::from_secs(60);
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
    /// The group the list is narrowed to, and the main agent of the family
    /// it was picked in: another conversation's agents are never narrowed
    /// by it.
    filter: Option<(String, Group)>,
    /// The agent whose drawer is open, by member key: one at a time.
    drawer: Option<String>,
    /// The message being written to the drawer's agent, and whether one is
    /// on its way.
    reply: TextEdit,
    sending: bool,
    /// What each task was seen doing, oldest first, by task id: the
    /// progress the polls brought, kept ([`observe`]).
    beats: HashMap<String, Vec<Beat>>,
    /// The list shows finished agents' results instead of the live lanes.
    results: bool,
    /// The main agent of the family the tab last showed: what the person
    /// set up for one family (its filter, drawer, message, results view,
    /// an armed Stop all) ends when another conversation's family shows.
    root: Option<String>,
    /// The result card whose Copy was last pressed, for its own check.
    copied: Option<String>,
    /// When Stop all was pressed once: a second press within
    /// [`STOP_ARMED_FOR`] stops every running agent.
    stop_armed: Option<Instant>,
    /// The view picked by hand; `None` follows the conversation (its
    /// family when it has subagents, else Everywhere).
    pub(crate) scope: Option<Scope>,
    /// Everywhere was showing at the last look: coming to it reads what
    /// it shows that goes stale ([`sync_scope`]).
    map_shown: bool,
    /// When Everywhere last read by itself.
    map_read: Option<Instant>,
}

/// One thing an agent was seen doing: a change in its polled progress.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Beat {
    /// When the tab saw it (Unix milliseconds): the poll's time, so within
    /// a few seconds of when it happened.
    pub at: i64,
    pub tool: Option<String>,
    pub text: String,
    /// The person's own message to the agent, sent from its drawer.
    pub mine: bool,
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
    // Another conversation's family: what was set up for the last one
    // does not carry over.
    let root = open
        .as_deref()
        .map(|open| ancestry(s, open).pop().unwrap_or_else(|| open.to_string()));
    let nav = &mut s.workspace.agents;
    if nav.root != root {
        nav.root = root;
        nav.filter = None;
        nav.drawer = None;
        nav.reply.clear();
        nav.results = false;
        nav.stop_armed = None;
        nav.copied = None;
        nav.scope = None;
    }
    // A filter ends with its group or its conversation: it never comes
    // back by itself when a later agent lands in that group.
    if s.workspace.agents.filter.is_some() {
        let fam = family(s);
        let holds = fam
            .first()
            .is_some_and(|root| view::filter_of(s, &root.key, &view::tally(s, &fam)).is_some());
        if !holds {
            s.workspace.agents.filter = None;
        }
    }
}

/// The view in force: the one picked by hand, else the family when the
/// open conversation has subagents, else Everywhere.
pub(super) fn scope(s: &State) -> Scope {
    s.workspace.agents.scope.unwrap_or_else(|| {
        if summary(s).1 > 0 {
            Scope::Thread
        } else {
            Scope::Everywhere
        }
    })
}

pub(super) fn everywhere(s: &State) -> bool {
    scope(s) == Scope::Everywhere
}

/// Open the tab on every computer's agents (the Computer tab's link).
pub(super) fn show_everywhere(s: &mut State) {
    s.workspace.agents.scope = Some(Scope::Everywhere);
    super::show(s, Tab::Agents);
}

/// Coming to Everywhere (the tab shown on it, the switch pressed, a
/// conversation without subagents opened) refreshes what the map shows
/// that goes stale: the tailnet's online computers and the links. The
/// app's poll calls this.
pub(crate) fn sync_scope(s: &mut State) {
    // Not `visible`: the window going behind and coming back is not a
    // new look at the map, and the read probes the tailnet.
    let shown = s.chat.is_some()
        && s.page == crate::state::Page::Chat
        && super::dock_open(s, Dock::Side)
        && super::dock_tab(s, Dock::Side) == Tab::Agents
        && everywhere(s);
    let nav = &mut s.workspace.agents;
    let came = shown && !nav.map_shown;
    nav.map_shown = shown;
    if came && nav.map_read.is_none_or(|at| at.elapsed() >= MAP_READ_EVERY) {
        nav.map_read = Some(Instant::now());
        super::machines::load(s);
    }
}

/// Keep what the polls brought: a task whose progress reads differently
/// from its last beat gets a new one. Cheap (one pass over the tasks in
/// hand); the app's poll calls it, so the trail grows whether or not the
/// tab shows.
pub(crate) fn observe(s: &mut State) {
    let now = Utc::now().timestamp_millis();
    // The open thread's tasks come from its chat; a copy the tab read while
    // another thread was open is stale and would speak over them.
    let open = open_id(s);
    let seen: Vec<(String, Option<String>, String)> = bridge::tasks(s)
        .iter()
        .chain(
            s.workspace
                .agents
                .tasks
                .iter()
                .filter(|(parent, _)| Some(parent.as_str()) != open)
                .flat_map(|(_, tasks)| tasks),
        )
        .filter(|t| t.status.is_live())
        .filter_map(|t| {
            let progress = t.progress.as_ref()?;
            let text = progress
                .latest_output
                .clone()
                .or_else(|| progress.last_tool.clone())?;
            let text = text.trim().to_string();
            let beats = s.workspace.agents.beats.get(&t.task_id);
            let fresh = !text.is_empty()
                && beats
                    .and_then(|b| b.iter().rev().find(|b| !b.mine))
                    .is_none_or(|last| last.text != text || last.tool != progress.last_tool);
            fresh.then(|| (t.task_id.clone(), progress.last_tool.clone(), text))
        })
        .collect();
    let nav = &mut s.workspace.agents;
    for (task, tool, text) in seen {
        push_beat(
            nav,
            task,
            Beat {
                at: now,
                tool,
                text,
                mine: false,
            },
        );
    }
}

fn push_beat(nav: &mut AgentsNav, task: String, beat: Beat) {
    if nav.beats.len() >= MAX_BEAT_TASKS && !nav.beats.contains_key(&task) {
        // A long session: start over rather than grow without end.
        nav.beats.clear();
    }
    let beats = nav.beats.entry(task).or_default();
    beats.push(beat);
    if beats.len() > MAX_BEATS {
        beats.remove(0);
    }
}

/// Send the drawer's message to its agent's conversation, as a message
/// typed there would be: it steers the agent if it is working, and starts
/// a turn if it is not.
fn send_reply(s: &mut State, thread: String, task: Option<String>) {
    // The message belongs to the drawer it was written in.
    let drawer = s.workspace.agents.drawer.clone();
    let text = s.workspace.agents.reply.text.trim().to_string();
    let Some(channel) = s.chat.as_ref().and_then(|c| c.channel.clone()) else {
        return;
    };
    if text.is_empty() || s.workspace.agents.sending {
        return;
    }
    s.workspace.agents.sending = true;
    let (to, words) = (thread.clone(), text.clone());
    jobs::run(
        s,
        "agents",
        move |c| async move { c.send_message(&channel, &to, &words, Vec::new()).await },
        move |s, result, tx| {
            // The person's own send: its trace comes in with motion.
            tx.animated();
            let nav = &mut s.workspace.agents;
            nav.sending = false;
            match result {
                Ok(_) => {
                    // Words written meanwhile to another agent stay.
                    if nav.drawer == drawer {
                        nav.reply.clear();
                    }
                    if let Some(task) = task {
                        push_beat(
                            nav,
                            task,
                            Beat {
                                at: Utc::now().timestamp_millis(),
                                tool: None,
                                text,
                                mine: true,
                            },
                        );
                    }
                    crate::workspace::refresh_inbox(s);
                    refresh(s);
                }
                // The words stay in the field to send again.
                Err(e) => {
                    if let Some(open) = open_id(s).map(str::to_string) {
                        crate::chat::report_error(
                            s,
                            &open,
                            format!("Couldn't reach the subagent: {e}"),
                        );
                    }
                }
            }
        },
    );
}

/// Put an agent's result into the open conversation's message as a quote,
/// ready to be answered.
fn quote(s: &mut State, text: &str) {
    let quoted: String = text
        .trim()
        .lines()
        .map(|line| format!("> {line}\n"))
        .collect();
    bridge::composer_insert(s, &format!("{quoted}\n"));
}

/// A lane's right-click menu: go to its conversation, take its result,
/// stop it.
fn lane_menu(s: &State, key: &str, at: rune::PointerPress, tx: &mut rune::Tx) {
    use rune::{PopupItem, PopupMenu};
    let fam = family(s);
    let Some(m) = fam.iter().find(|m| m.key == key) else {
        return;
    };
    let thread = m.thread.clone().filter(|t| open_id(s) != Some(t.as_str()));
    // A subagent on a linked computer: its thread there.
    let remote = m
        .task
        .filter(|_| m.thread.is_none())
        .and_then(|t| t.remote_thread())
        .map(|(env, label, thread)| (env.to_string(), label.to_string(), thread.to_string()));
    let result = m
        .task
        .and_then(|t| t.error.clone().or_else(|| t.summary.clone()))
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    let stop = m
        .task
        .filter(|t| t.status.is_live() && !t.cancel_requested)
        .map(|t| (t.parent_thread_id.clone(), t.task_id.clone()));
    let mut menu = PopupMenu::new();
    if thread.is_some() {
        menu = menu.item(PopupItem::new("open", "Open conversation"));
    }
    if let Some((_, label, _)) = &remote {
        menu = menu.item(PopupItem::new("open_remote", format!("Open on {label}")));
    }
    if result.is_some() {
        menu = menu
            .item(PopupItem::new("copy", "Copy result"))
            .item(PopupItem::new("quote", "Quote in reply"));
    }
    if stop.is_some() {
        menu = menu.item(PopupItem::new("stop", "Stop"));
    }
    if thread.is_none() && remote.is_none() && result.is_none() && stop.is_none() {
        return;
    }
    tx.popup_menu(menu, at, move |s: &mut State, picked, tx| match picked {
        Some("open") => {
            if let Some(thread) = thread {
                open_tracked(s, thread);
            }
        }
        Some("open_remote") => {
            if let Some((env, label, thread)) = remote.clone()
                && let Err(hint) = crate::remote::peers::open_linked_thread(s, &env, &label, thread)
                && let Some(open) = open_id(s).map(str::to_string)
            {
                crate::chat::report_error(s, &open, hint);
            }
        }
        Some("copy") => tx.copy(result.unwrap_or_default()),
        Some("quote") => quote(s, &result.unwrap_or_default()),
        Some("stop") => {
            if let Some((parent, task)) = stop {
                cancel(s, parent, task);
            }
        }
        _ => {}
    });
}

/// The running agents Stop can reach: their parent and task ids.
fn stoppable(s: &State) -> Vec<(String, String)> {
    family(s)
        .iter()
        .filter_map(|m| m.task)
        .filter(|t| t.status.is_live() && !t.cancel_requested)
        .map(|t| (t.parent_thread_id.clone(), t.task_id.clone()))
        .collect()
}

/// Stop all: the first press arms it, a second within [`STOP_ARMED_FOR`]
/// stops every running agent.
fn stop_all(s: &mut State, tx: &mut rune::Tx) {
    tx.animated();
    let armed = s
        .workspace
        .agents
        .stop_armed
        .is_some_and(|at| at.elapsed() < STOP_ARMED_FOR);
    if !armed {
        let at = Instant::now();
        s.workspace.agents.stop_armed = Some(at);
        jobs::after(s, STOP_ARMED_FOR, move |s, tx| {
            if s.workspace.agents.stop_armed == Some(at) {
                s.workspace.agents.stop_armed = None;
                tx.animated();
            }
        });
        return;
    }
    s.workspace.agents.stop_armed = None;
    for (parent, task) in stoppable(s) {
        cancel(s, parent, task);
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

/// Scenes: steps seen for `task`, as (seconds ago, tool, text), oldest first.
pub(super) fn fixture_beats(s: &mut State, task: &str, steps: &[(i64, &str, &str)]) {
    let now = Utc::now().timestamp_millis();
    s.workspace.agents.beats.insert(
        task.into(),
        steps
            .iter()
            .map(|(ago, tool, text)| Beat {
                at: now - ago * 1000,
                tool: (!tool.is_empty()).then(|| (*tool).to_string()),
                text: (*text).to_string(),
                mine: *tool == "you",
            })
            .collect(),
    );
}

/// Scenes: the lane whose drawer is open, and the results view.
pub(super) fn fixture_open(s: &mut State, drawer: Option<&str>, results: bool) {
    // As after the family first showed: what is set up here is this
    // family's, and stays.
    s.workspace.agents.root =
        open_id(s).map(|open| ancestry(s, open).pop().unwrap_or_else(|| open.to_string()));
    s.workspace.agents.drawer = drawer.map(Into::into);
    s.workspace.agents.results = results;
}

/// Scenes: tasks `parent` delegated, as the tab would have read them.
pub(super) fn fixture_tasks(s: &mut State, parent: &str, tasks: Vec<TaskView>) {
    s.workspace.agents.tasks.insert(parent.into(), tasks);
}

#[cfg(test)]
mod tests {
    use zlo_client::inbox::{InboxState, InboxStatus};

    use super::view::{filter_of, tally, tempo, title};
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
        s.workspace.agents.filter = Some(("main".into(), Group::Done));
        assert_eq!(filter_of(&s, "main", &counts), Some(Group::Done));
        assert_eq!(
            filter_of(&s, "other", &counts),
            None,
            "another conversation's agents are not narrowed"
        );
        s.workspace.agents.filter = Some(("main".into(), Group::Failed));
        assert_eq!(
            filter_of(&s, "main", &counts),
            None,
            "an emptied group shows everyone"
        );
        // And it is dropped, so a later failure does not narrow the list.
        sync_trail(&mut s);
        assert_eq!(s.workspace.agents.filter, None);
    }

    #[test]
    fn the_polls_progress_is_kept_as_a_trail() {
        let mut s = state("main");
        let progress = |text: &str| {
            let mut t = task("t1", "main", Some("a"), "running", "Runner");
            t.progress = serde_json::from_value(serde_json::json!({
                "lastTool": "Edit", "latestOutput": text
            }))
            .ok();
            t
        };
        s.chat.as_mut().expect("chat").orchestration.tasks = vec![progress("first")];
        observe(&mut s);
        // The same reading again is not a new step.
        observe(&mut s);
        s.chat.as_mut().expect("chat").orchestration.tasks = vec![progress("second")];
        observe(&mut s);
        let texts: Vec<&str> = s.workspace.agents.beats["t1"]
            .iter()
            .map(|b| b.text.as_str())
            .collect();
        assert_eq!(texts, ["first", "second"]);
        // A finished task adds nothing more.
        let mut done = progress("third");
        done.status = serde_json::from_value(serde_json::json!("completed")).expect("status");
        s.chat.as_mut().expect("chat").orchestration.tasks = vec![done];
        observe(&mut s);
        assert_eq!(s.workspace.agents.beats["t1"].len(), 2);
    }

    #[test]
    fn a_live_agent_that_shows_nothing_new_is_called_quiet() {
        let beat = |at: i64| Beat {
            at,
            tool: None,
            text: "x".into(),
            mine: false,
        };
        let now = 1_000_000;
        assert_eq!(
            super::lane::quiet_for(&[beat(now - 30_000)], true, now),
            None
        );
        assert_eq!(
            super::lane::quiet_for(&[beat(now - 120_000)], true, now),
            Some(120_000)
        );
        assert_eq!(
            super::lane::quiet_for(&[beat(now - 120_000)], false, now),
            None,
            "a finished agent is not quiet"
        );
        assert_eq!(
            super::lane::quiet_for(&[], true, now),
            None,
            "never watched"
        );
    }

    #[test]
    fn the_fan_out_says_what_it_bought_only_when_agents_overlapped() {
        const MIN: i64 = 60_000;
        assert_eq!(
            tempo(&[(0, 10 * MIN), (0, 10 * MIN), (MIN, 9 * MIN)]).as_deref(),
            Some("28 min of work in 10 min · 2.8×")
        );
        assert_eq!(
            tempo(&[(0, 5 * MIN), (5 * MIN, 10 * MIN)]),
            None,
            "one after another"
        );
        assert_eq!(tempo(&[(0, 5 * MIN)]), None);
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
    fn only_a_failure_reads_red() {
        use super::view::outcome_ink;
        let s = crate::chat::fixtures::test_state();
        let p = &s.palette;
        // A parent stopping a child once the answer is in is good news.
        let mut stopped = task("t1", "main", Some("a"), "cancelled", "Neon");
        stopped.error = Some("Answer found by parent: GNM".into());
        let (_, group) = status(&s, None, Some(&stopped));
        assert_eq!(group, Group::Stopped);
        assert_eq!(outcome_ink(p, group, p.text_muted), p.text_muted);
        // A still-running child the stop has not reached yet stays calm too.
        assert_eq!(outcome_ink(p, Group::Working, p.text_muted), p.text_muted);
        let failed = task("t2", "main", Some("b"), "failed", "GLM");
        let (_, group) = status(&s, None, Some(&failed));
        assert_eq!(outcome_ink(p, group, p.text_muted), p.danger);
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
