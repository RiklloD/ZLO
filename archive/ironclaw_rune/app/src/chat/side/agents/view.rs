//! Drawing the Agents tab: the switch between this thread's family and
//! every computer's agents, then for the family how each agent stands
//! (its group, mark and words), the strip over the list (progress, filter
//! chips, what the fan-out bought), and the list itself. The lanes are in
//! `lane`, the finished agents' results and the empty state in `results`;
//! the Everywhere view is `side::machines`.

use chrono::Utc;
use rune::{Color, El, col, el, icon, row};
use rune_kit::Kit;
use zlo_client::inbox::{InboxRow, InboxStatus};
use zlo_client::orchestration::{TaskStatus, TaskView};

use super::super::bridge;
use super::super::machines;
use super::super::ui::{self, sm, xs};
use super::scale::Scale;
use super::{CHILD_PROMPT_TITLE, Member, Scope, back, back_target, family, open_id, open_tracked};
use super::{lane, results};
use crate::design::Palette;
use crate::design::motion;
use crate::icons;
use crate::state::State;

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

    pub(super) fn label(self) -> &'static str {
        match self {
            Group::Needs => "Needs you",
            Group::Working => "Working",
            Group::Done => "Done",
            Group::Failed => "Failed",
            Group::Stopped => "Stopped",
        }
    }

    pub(super) fn id(self) -> &'static str {
        match self {
            Group::Needs => "needs",
            Group::Working => "working",
            Group::Done => "done",
            Group::Failed => "failed",
            Group::Stopped => "stopped",
        }
    }

    pub(super) fn color(self, p: &Palette) -> Color {
        match self {
            Group::Needs => p.warning,
            Group::Working => p.accent,
            Group::Done => p.success,
            Group::Failed => p.danger,
            Group::Stopped => p.text_faint,
        }
    }
}

/// The ink for what came of an agent (its error field or summary): a
/// stop's reason ("answer found by parent") is news, not an alarm, so only
/// a real failure reads red; everything else keeps `calm`.
pub(super) fn outcome_ink(p: &Palette, group: Group, calm: Color) -> Color {
    if group == Group::Failed {
        p.danger
    } else {
        calm
    }
}

/// What an agent is doing now: its group, and the words for it. The inbox
/// says what the thread is doing now (a follow-up in a subagent's chat can
/// fail after its task completed), so it wins while it has something to
/// say; otherwise the task's outcome speaks.
pub(super) fn status(
    s: &State,
    row: Option<&InboxRow>,
    task: Option<&TaskView>,
) -> (&'static str, Group) {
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
pub(in crate::chat::side) fn elapsed(task: &TaskView) -> Option<String> {
    let start = task.started_at.unwrap_or(task.created_at);
    if start <= 0 {
        return None;
    }
    // A run that ended without a finish time (it failed before its first
    // turn) has no length to tell.
    let end = match task.finished_at {
        Some(end) => end,
        None if task.status.is_live() => Utc::now().timestamp_millis(),
        None => return None,
    };
    Some(span((end - start) / 1000))
}

pub(super) fn span(secs: i64) -> String {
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

pub(super) fn title(s: &State, m: &Member<'_>) -> String {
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

/// The tab's buttons in the dock's title row: the family's fork button,
/// or Everywhere's refresh and computer settings.
pub(in crate::chat::side) fn actions(s: &State, k: &Kit) -> Vec<El> {
    if super::everywhere(s) {
        return machines::actions(k);
    }
    vec![
        ui::ibtn(&icons::GIT_FORK, "Fork this conversation")
            .on_press(bridge::fork)
            .build(k)
            .key("agents-fork"),
    ]
}

/// The mark at a row's start: what the agent is doing, readable without
/// its colour. A live agent's dot pulses.
pub(super) fn mark(p: &Palette, key: &str, group: Group, idle: bool) -> El {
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
pub(super) fn engine(s: &State, m: &Member<'_>) -> Option<(El, String)> {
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

/// When an agent ran: its start and end (now, while it runs) in Unix
/// milliseconds. `None` for one that never started.
pub(super) fn run_of(s: &State, m: &Member<'_>, now: i64) -> Option<(i64, i64)> {
    let live = matches!(status(s, m.row, m.task).1, Group::Needs | Group::Working);
    match m.task {
        Some(task) => {
            let start = task.started_at.unwrap_or(task.created_at);
            // A run that ended without a finish time (it failed before
            // its first turn) has no length to draw.
            let end = if live {
                now
            } else {
                task.finished_at.unwrap_or(start)
            };
            (start > 0).then_some((start, end.max(start)))
        }
        None => m
            .row
            .and_then(|r| r.working_since)
            .filter(|_| live)
            .map(|start| (start, now.max(start))),
    }
}

/// One filter chip: a group's name and how many agents are in it.
fn chip(s: &State, root: &str, group: Option<Group>, count: usize, on: bool) -> El {
    let root = root.to_string();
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
        .hover_motion(motion::hover(), motion::hover())
        .press_scale(motion::press())
        .motion(motion::slide())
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
    .on_press(move |s: &mut State| {
        s.workspace.agents.filter = group.map(|g| (root.clone(), g));
    })
}

/// How many subagents are in each group, in [`Group::ALL`]'s order.
pub(super) fn tally(s: &State, fam: &[Member<'_>]) -> [usize; 5] {
    let mut out = [0; 5];
    for m in fam.iter().filter(|m| m.depth > 0) {
        let group = status(s, m.row, m.task).1;
        if let Some(ix) = Group::ALL.iter().position(|g| *g == group) {
            out[ix] += 1;
        }
    }
    out
}

fn count_of(counts: &[usize; 5], group: Group) -> usize {
    Group::ALL
        .iter()
        .position(|g| *g == group)
        .map_or(0, |ix| counts[ix])
}

/// The filter in force: the picked group, in the family it was picked in,
/// while any agent is in it.
pub(super) fn filter_of(s: &State, root: &str, counts: &[usize; 5]) -> Option<Group> {
    let (picked_in, group) = s.workspace.agents.filter.as_ref()?;
    (picked_in == root && count_of(counts, *group) > 0).then_some(*group)
}

/// "38 min of agent work in 9 min": what the fan-out bought. Only said
/// when agents overlapped enough for the two to differ.
pub(super) fn tempo(runs: &[(i64, i64)]) -> Option<String> {
    if runs.len() < 2 {
        return None;
    }
    let work: i64 = runs.iter().map(|(start, end)| end - start).sum();
    let mut sorted = runs.to_vec();
    sorted.sort();
    let mut wall = 0;
    let mut edge = i64::MIN;
    for (start, end) in sorted {
        wall += (end - start.max(edge)).max(0);
        edge = edge.max(end);
    }
    // "41 min of work in 20 min · 2.1×": short enough for the narrowest pane.
    (wall >= 60_000 && work * 10 >= wall * 13).then(|| {
        format!(
            "{} of work in {} · {:.1}×",
            span(work / 1000),
            span(wall / 1000),
            work as f64 / wall as f64
        )
    })
}

/// The strip over the lanes: how the work stands as one bar, a chip per
/// group to narrow the list to it, then what the fan-out bought, Stop all
/// and the switch to the finished agents' results.
fn overview(s: &State, k: &Kit, plan: &Plan<'_>) -> El {
    let p = &s.palette;
    let counts = &plan.counts;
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
        let n = count_of(counts, group);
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
                    .motion(motion::slide()),
            );
        }
    }
    let mut chips = row().w_full().gap(6.).flex_wrap().child(chip(
        s,
        plan.root,
        None,
        total,
        plan.filter.is_none(),
    ));
    for (group, n) in Group::ALL.iter().zip(counts) {
        if *n > 0 {
            chips = chips.child(chip(
                s,
                plan.root,
                Some(*group),
                *n,
                plan.filter == Some(*group),
            ));
        }
    }
    let mut out = col().w_full().px(14.).pt(12.).pb(4.).gap(10.).child(bar);
    // The results are of finished agents only: the groups do not apply.
    if !plan.results {
        out = out.child(chips);
    }

    // What it bought, and the controls over the whole family.
    let finished = count_of(counts, Group::Done) + count_of(counts, Group::Failed);
    let stoppable = super::stoppable(s).len();
    // The line wraps under a narrow pane: the words first, the controls
    // on a row of their own at the right.
    let mut tools = row().w_full().gap(8.).items_center().min_h(24.).flex_wrap();
    tools = tools.child(match &plan.tempo {
        Some(tempo) => row()
            .grow(1.)
            .child(ui::line(tempo.clone(), xs(), p.text_faint)),
        None => ui::grow(),
    });
    if stoppable >= 2 && !plan.results {
        let armed = s
            .workspace
            .agents
            .stop_armed
            .is_some_and(|at| at.elapsed() < super::STOP_ARMED_FOR);
        tools = tools.child(
            if armed {
                ui::outline(format!("Stop {stoppable} agents?"))
            } else {
                ui::btn("Stop all")
            }
            .on_press(super::stop_all)
            .build(k)
            .key("agents-stop-all"),
        );
    }
    if finished > 0 && total >= 2 {
        tools = tools.child(crate::design::kit::segmented(
            s,
            "agents-mode",
            &["Live", "Results"],
            usize::from(plan.results),
            false,
            |s: &mut State, ix| s.workspace.agents.results = ix == 1,
        ));
    }
    if plan.tempo.is_some() || stoppable >= 2 || (finished > 0 && total >= 2) {
        out = out.child(tools);
    }
    out
}

/// What one draw of the tab works out once and hands to its parts.
pub(super) struct Plan<'a> {
    pub root: &'a str,
    pub counts: [usize; 5],
    pub filter: Option<Group>,
    /// Finished agents' results show instead of the live lanes.
    pub results: bool,
    pub tempo: Option<String>,
    pub scale: Scale,
    /// A lane's track width.
    pub track_w: f32,
    pub now: i64,
    /// The lane whose drawer shows.
    pub selected: Option<&'a str>,
    /// The drawer opens under its lane (a narrow pane), not in the
    /// inspector beside the lanes.
    pub inline: bool,
}

/// From this pane width the lanes keep an inspector beside them.
const SPLIT_MIN: f32 = 720.;

/// The switch over the tab: this thread's family or every computer's
/// agents, each with how many it holds.
fn scope_bar(s: &State, scope: Scope) -> El {
    let count = |name: &str, n: usize| match n {
        0 => name.to_string(),
        n => format!("{name} · {n}"),
    };
    let labels = [
        count("This thread", super::summary(s).1),
        count("Everywhere", machines::running_count(s).unwrap_or(0)),
    ];
    row()
        .w_full()
        .px(12.)
        .pt(10.)
        .pb(4.)
        .child(crate::design::kit::segmented(
            s,
            "agents-scope",
            &[labels[0].as_str(), labels[1].as_str()],
            usize::from(scope == Scope::Everywhere),
            false,
            |s: &mut State, ix| {
                s.workspace.agents.scope = Some(if ix == 1 {
                    Scope::Everywhere
                } else {
                    Scope::Thread
                });
            },
        ))
}

pub(in crate::chat::side) fn view(s: &State, k: &Kit, width: f32) -> El {
    let scope = super::scope(s);
    let (key, body) = match scope {
        Scope::Thread => ("thread", thread_view(s, k, width)),
        Scope::Everywhere => ("everywhere", machines::view(s, k, width)),
    };
    ui::fill_col().child(scope_bar(s, scope)).child(
        ui::fill_col()
            .key(format!("agents-scope-{key}"))
            .transition(motion::fade())
            .child(body),
    )
}

/// This thread's family: the lanes, their strip and the forks.
fn thread_view(s: &State, k: &Kit, width: f32) -> El {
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
    let mut beside = None;
    if fam.is_empty() {
        list = list.child(results::empty(s, k));
    } else {
        let now = Utc::now().timestamp_millis();
        let counts = tally(s, &fam);
        let root = fam[0].key.clone();
        let runs: Vec<(i64, i64)> = fam
            .iter()
            .filter(|m| m.depth > 0)
            .filter_map(|m| run_of(s, m, now))
            .collect();
        let finished = count_of(&counts, Group::Done) + count_of(&counts, Group::Failed);
        let total: usize = counts.iter().sum();
        // The switch back to Live only shows for two agents or more.
        let results = s.workspace.agents.results && finished > 0 && total >= 2;
        let split = width >= SPLIT_MIN && !results;
        let lanes_w = if split { (width * 0.56).round() } else { width };
        // The lane's own padding on both sides of its track.
        let track_w = (lanes_w - 2. * (lane::OUTER + lane::INNER)).max(60.);
        // A wide pane always inspects someone: the picked agent, else the
        // first that needs the person or works, else the first.
        let picked = s
            .workspace
            .agents
            .drawer
            .as_deref()
            .filter(|key| fam.iter().any(|m| m.key == *key));
        let lead = fam
            .iter()
            .skip(1)
            .min_by_key(|m| match status(s, m.row, m.task).1 {
                Group::Needs => 0,
                Group::Working => 1,
                _ => 2,
            })
            .map(|m| m.key.as_str());
        let plan = Plan {
            root: &root,
            filter: filter_of(s, &root, &counts),
            results,
            tempo: tempo(&runs),
            scale: Scale::new(&runs, track_w),
            track_w,
            counts,
            now,
            selected: if split { picked.or(lead) } else { picked },
            inline: !split,
        };
        // The main agent's lane leads only from a subagent's chat, where
        // it is the way back up; in its own chat it would only say so.
        if open != Some(root.as_str()) {
            list = list.child(lane::lane(s, k, &fam[0], open, &plan));
        }
        list = list
            .child(lane::waiting(s, &fam, open))
            .child(overview(s, k, &plan));
        if plan.results {
            list = list.child(results::results(s, k, &fam, width));
        } else {
            list = list.child(lane::axis(s, &plan));
            for m in fam.iter().skip(1) {
                if plan.filter.is_none_or(|g| status(s, m.row, m.task).1 == g) {
                    list = list.child(lane::lane(s, k, m, open, &plan));
                }
            }
        }
        if split {
            beside = plan
                .selected
                .and_then(|key| fam.iter().find(|m| m.key == key))
                .map(|m| (lanes_w, lane::inspector(s, k, m, open)));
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
    match beside {
        Some((lanes_w, inspector)) => row()
            .w_full()
            .grow(1.)
            .min_h(0.)
            .child(
                col()
                    .w(lanes_w)
                    .h_full()
                    .child(ui::scroll("agents-list", list))
                    .child(
                        el().pin(None, Some(0.), Some(0.), Some(0.))
                            .w(1.)
                            .fill(p.border),
                    ),
            )
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .h_full()
                    .child(ui::scroll("agents-inspector", inspector)),
            ),
        None => ui::scroll("agents-list", list),
    }
}
