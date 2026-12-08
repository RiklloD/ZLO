//! Drawing the Agents tab: how each agent stands (its group, mark and
//! words), the bar and filter chips over the list, and the rows.

use chrono::Utc;
use rune::{Color, El, col, el, icon, row};
use rune_kit::Kit;
use zlo_client::inbox::{InboxRow, InboxStatus};
use zlo_client::orchestration::{TaskStatus, TaskView};

use super::super::bridge;
use super::super::ui::{self, sm, sm_med, tiny, xs};
use super::{CHILD_PROMPT_TITLE, Member, back, back_target, cancel, family, open_id, open_tracked};
use crate::design::Palette;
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

/// The Agents tab's fork button, for the dock's title row.
pub(in crate::chat::side) fn actions(k: &Kit) -> Vec<El> {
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
pub(super) fn long_note(note: &str) -> bool {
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
                // Through the row's own padding, so rails of rows in a run meet.
                .child(
                    el().pin(Some(7.), Some(-7.), None, Some(-7.))
                        .w(1.)
                        .fill(p.border),
                ),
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

/// The filter in force: the picked group, in the family it was picked in,
/// while any agent is in it.
pub(super) fn filter_of(s: &State, root: &str, counts: &[usize; 5]) -> Option<Group> {
    let (picked_in, group) = s.workspace.agents.filter.as_ref()?;
    (picked_in == root
        && Group::ALL
            .iter()
            .position(|g| g == group)
            .is_some_and(|ix| counts[ix] > 0))
    .then_some(*group)
}

/// The strip over the subagents: how the work stands as one bar, and a
/// chip per group to narrow the list to it.
fn overview(s: &State, root: &str, counts: &[usize; 5], filter: Option<Group>) -> El {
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
            .child(chip(s, root, None, total, filter.is_none()));
    for (group, n) in Group::ALL.iter().zip(counts) {
        if *n > 0 {
            chips = chips.child(chip(s, root, Some(*group), *n, filter == Some(*group)));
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

pub(in crate::chat::side) fn view(s: &State, k: &Kit) -> El {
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
        let root = fam[0].key.clone();
        let filter = filter_of(s, &root, &counts);
        let mut members = fam.iter();
        if let Some(root) = members.next() {
            list = list.child(agent(s, k, root, open, false));
        }
        list = list.child(overview(s, &root, &counts, filter));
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
