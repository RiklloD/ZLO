//! Getting sucked in: the sheet that opens over the map on a project, a
//! task or Nova. It is not another chat: it hosts the thread's own
//! `ChatState` (the one the classic view shows) in a **brief** presentation.
//!
//! 1. Where it sits: project and task, state, how long, where it runs.
//! 2. If it needs the person: the decision card, with its buttons.
//! 3. "You asked", the two-sentence outcome, the latest answer. No
//!    reasoning, no tool rows.
//! 4. The subagents, one line each.
//! 5. "Show the work" swaps the brief for the whole transcript in place;
//!    "Open full thread" leaves the map for the classic chat pane.
//!
//! `Esc` closes it and touches nothing about the run. The camera moves the
//! focused profile into what the sheet leaves free (`mission::insets`).

use rune::{El, ScrollSpec, TextStyle, Transition, Tx, col, el, row, text};
use rune_kit::Kit;
use zlo_client::mission::{MapEnvironment, MapProjectState, MapTaskState};
use zlo_client::orchestration::TaskStatus;
use zlo_client::transcript::Row;

use super::model::NodeId;
use super::near::{elapsed, project_state_label, task_state_label};
use super::queue::{self, Weight};
use crate::state::{Page, State};

pub const SHEET_W: f32 = 520.;

/// The open sheet. The map node it stands on is `MissionState::selected`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sheet {
    /// The thread it shows; `None` while Nova's is being made.
    pub thread: Option<String>,
    pub title: String,
    pub nova: bool,
    /// "Show the work": the whole transcript instead of the brief.
    pub work: bool,
    /// Where on screen it grew from (its node), as a part of the page.
    pub from: [f32; 2],
}

/// The sheet's width: beside the map, or all of it in a narrow window.
pub fn width(s: &State) -> f32 {
    let w = s.mission.camera.viewport[0];
    if covers(s) { w } else { SHEET_W.min(w * 0.46) }
}

/// A narrow window: the sheet covers the map and the bar stays.
pub fn covers(s: &State) -> bool {
    s.mission.camera.viewport[0] < super::INDEX_MIN_W
}

/// The room a side panel (sheet or ledger) takes from the map's right.
pub fn room(s: &State) -> f32 {
    let open = s.mission.sheet.is_some() || s.mission.ledger.is_some();
    if open && !covers(s) {
        width(s) + 12.
    } else {
        0.
    }
}

/// Make the thread's chat the open one without leaving the map.
fn host(s: &mut State, thread_id: &str) {
    if s.chat.as_ref().is_none_or(|c| c.thread_id != thread_id) {
        crate::workspace::open_thread(s, thread_id.to_string());
    }
    s.page = Page::Mission;
    if let Some(c) = s.chat.as_mut() {
        // The bar is the composer here.
        c.composer.focused = false;
    }
}

fn origin(s: &State, id: Option<&NodeId>) -> [f32; 2] {
    let [w, h] = s.mission.camera.viewport;
    id.and_then(|id| super::bar::screen_of(s, id))
        .map(|[x, y]| [(x / w.max(1.)).clamp(0., 1.), (y / h.max(1.)).clamp(0., 1.)])
        .unwrap_or([0.5, 1.])
}

/// Open a thread's sheet. `remote`: it runs on a linked computer, whose
/// transcript this gateway does not hold, so the brief shows what the map
/// knows.
pub fn open(s: &mut State, thread_id: &str, title: String, remote: bool, tx: &mut Tx) {
    tx.animated();
    let from = origin(s, s.mission.selected.as_ref());
    s.mission.ledger = None;
    s.mission.drawer = None;
    s.mission.sheet = Some(Sheet {
        thread: Some(thread_id.to_string()),
        title,
        nova: false,
        work: false,
        from,
    });
    if !remote {
        host(s, thread_id);
    }
}

/// Open Nova's thread in the sheet (`mod+n`, a press on its glyph). The
/// thread is made on first use; closing the sheet never stops Nova.
pub fn open_nova(s: &mut State, tx: &mut Tx) {
    tx.animated();
    let thread = s.mission.store.map.nova_thread_id.clone();
    s.mission.ledger = None;
    s.mission.drawer = None;
    s.mission.selected = None;
    s.mission.sheet = Some(Sheet {
        thread: thread.clone(),
        title: "Nova".into(),
        nova: true,
        work: true,
        from: [0.5, 1.],
    });
    match thread {
        Some(thread_id) => host(s, &thread_id),
        None => super::live::send(s, super::live::Request::NovaThread),
    }
    super::refit(s, false);
}

/// Close the sheet. The run it showed is untouched.
pub fn close(s: &mut State) -> bool {
    if s.mission.sheet.take().is_none() {
        return false;
    }
    s.mission.selected = None;
    true
}

/// Leave the map for the thread's full chat: steer, queue, goal, files.
pub fn open_full(s: &mut State) {
    let Some(thread) = s.mission.sheet.as_ref().and_then(|x| x.thread.clone()) else {
        return;
    };
    close(s);
    super::open_thread(s, &thread);
}

/// A small pill of the header.
fn pill(s: &State, words: String, ink: rune::Color) -> El {
    let p = &s.palette;
    row()
        .h(22.)
        .px(8.)
        .center_y()
        .radius(6.)
        .fill(p.surface_raised)
        .child(text(words).font(TextStyle::new(11.5, 500.)).color(ink))
}

fn section(s: &State, name: &str) -> El {
    text(name.to_uppercase())
        .font(TextStyle::new(10.5, 600.))
        .color(s.palette.text_faint)
}

/// What the header and the brief read off the map for the open node.
struct Facts {
    project_id: Option<String>,
    place: String,
    state: String,
    state_ink: rune::Color,
    since: Option<i64>,
    branch: Option<String>,
    runs_on: Option<MapEnvironment>,
    outcome: Option<String>,
    goal: Option<String>,
    keep: bool,
    unread: bool,
    subagents: (u32, u32),
}

fn facts(s: &State, sheet: &Sheet) -> Facts {
    let p = &s.palette;
    let store = &s.mission.store;
    let thread = sheet.thread.as_deref().unwrap_or_default();
    let located = store.locate(thread);
    let task = store.task(thread);
    let mut f = Facts {
        project_id: located.map(|(_, project)| project.project_id.clone()),
        place: sheet.title.clone(),
        state: String::new(),
        state_ink: p.text_muted,
        since: None,
        branch: None,
        runs_on: None,
        outcome: None,
        goal: None,
        keep: false,
        unread: false,
        subagents: (0, 0),
    };
    let Some((profile, project)) = located else {
        return f;
    };
    f.keep = project.keep;
    f.goal = project.goal.as_ref().map(|g| g.objective.clone());
    f.unread = project.state == MapProjectState::CompleteUnread
        || project
            .tasks
            .iter()
            .any(|t| t.state == MapTaskState::NewResult);
    match task {
        Some(task) => {
            f.place = format!("{} › {}", profile.display_name, project.title);
            f.state = task_state_label(task.state).into();
            if task.state == MapTaskState::NeedsYou {
                f.state_ink = p.warning;
            }
            f.since = task.working_since;
            f.branch = task.worktree_branch.clone();
            f.runs_on = task.runs_on.clone();
            f.outcome = task.outcome.clone();
            f.subagents = (task.live_subagents, task.total_subagents);
        }
        None => {
            f.place = profile.display_name.clone();
            f.state = project_state_label(project.state).into();
            f.since = project.working_since;
            f.branch = project.worktree_branch.clone();
            f.runs_on = project.runs_on.clone();
            f.outcome = project.outcome.clone();
            f.subagents = (project.live_subagents, project.total_subagents);
        }
    }
    f
}

fn header(s: &State, sheet: &Sheet, f: &Facts) -> El {
    let p = &s.palette;
    let mut pills = row().gap(6.).center_y();
    if !f.state.is_empty() {
        pills = pills.child(pill(s, f.state.clone(), f.state_ink).key("mc-sheet-state"));
    }
    if let Some(since) = f.since {
        pills = pills.child(pill(s, elapsed(since, s.mission.now_ms()), p.text_muted));
    }
    if let Some(branch) = &f.branch {
        pills = pills.child(pill(s, branch.clone(), p.text_muted));
    }
    if let Some(env) = &f.runs_on {
        let words = if env.reachable {
            format!("on {}", env.label)
        } else {
            format!("on {} · unreachable", env.label)
        };
        pills = pills.child(pill(s, words, p.text_muted).key("mc-sheet-runs-on"));
    }
    let mut actions = row().gap(2.).center_y();
    if let Some(project_id) = &f.project_id {
        let (keep, read, settle) = (project_id.clone(), project_id.clone(), project_id.clone());
        actions = actions.child(
            queue::button(
                s,
                "mc-sheet-keep".into(),
                if f.keep { "Kept" } else { "Keep" },
                if f.keep { Weight::Plain } else { Weight::Quiet },
            )
            .help("Keep on the map: it never settles or parks by itself")
            .on_press(move |s: &mut State| super::toggle_keep(s, &keep)),
        );
        if f.unread {
            actions = actions.child(
                queue::button(s, "mc-sheet-read".into(), "Mark read", Weight::Quiet)
                    .on_press(move |s: &mut State| super::mark_read(s, &read)),
            );
        }
        if s.mission.store.can_settle(project_id) {
            actions = actions.child(
                queue::button(s, "mc-sheet-settle".into(), "Settle", Weight::Quiet)
                    .help("Fold it into the profile's core  E")
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        tx.animated();
                        super::settle(s, &settle, tx);
                    }),
            );
        }
    }
    actions = actions.child(
        queue::button(s, "mc-sheet-close".into(), "Close", Weight::Quiet)
            .help("Close  Esc")
            .on_press(|s: &mut State, tx: &mut Tx| {
                tx.animated();
                super::back(s);
            }),
    );
    col()
        .key("mc-sheet-head")
        .w_full()
        .px(18.)
        .pt(14.)
        .pb(12.)
        .gap(8.)
        .child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .child(
                    el().grow(1.).min_w(0.).child(
                        text(f.place.clone())
                            .font(TextStyle::new(11.5, 500.))
                            .color(p.text_faint)
                            .truncate(),
                    ),
                )
                .child(actions),
        )
        .child(
            text(sheet.title.clone())
                .font(TextStyle::new(17., 600.))
                .color(p.text)
                .wrap()
                .max_lines(2),
        )
        .child(pills)
}

/// The subagents of the open thread, one line each: the Agents lanes' data
/// when the chat has it, else the counts the map carries.
fn subagents(s: &State, thread: &str, f: &Facts) -> Option<El> {
    let p = &s.palette;
    let tasks = crate::chat::chat_ref(s, thread)
        .map(|c| c.orchestration.tasks.as_slice())
        .unwrap_or_default();
    if tasks.is_empty() && f.subagents.1 == 0 {
        return None;
    }
    let mut strip = col()
        .key("mc-sheet-subs")
        .w_full()
        .gap(6.)
        .child(section(s, "Subagents"));
    if tasks.is_empty() {
        let (live, total) = f.subagents;
        return Some(
            strip.child(
                text(format!(
                    "{live} working, {} finished",
                    total.saturating_sub(live)
                ))
                .font(TextStyle::new(12.5, 400.))
                .color(p.text_muted),
            ),
        );
    }
    for task in tasks.iter().take(8) {
        let (word, ink) = match task.status {
            TaskStatus::Starting | TaskStatus::Running => ("working", p.text),
            TaskStatus::Waiting | TaskStatus::WaitingChildren => ("waiting", p.warning),
            TaskStatus::Completed => ("done", p.text_faint),
            TaskStatus::Failed | TaskStatus::Interrupted => ("stopped", p.warning),
            TaskStatus::Cancelled | TaskStatus::Unknown => ("cancelled", p.text_faint),
        };
        strip = strip.child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .child(el().size(5., 5.).radius(2.5).fill(ink))
                .child(
                    el().grow(1.).min_w(0.).child(
                        text(task.title.clone())
                            .font(TextStyle::new(12.5, 400.))
                            .color(p.text)
                            .truncate(),
                    ),
                )
                .child(
                    text(word)
                        .font(TextStyle::new(11.5, 400.))
                        .color(p.text_faint),
                ),
        );
    }
    if tasks.len() > 8 {
        strip = strip.child(
            text(format!("+ {} more", tasks.len() - 8))
                .font(TextStyle::new(11.5, 400.))
                .color(p.text_faint),
        );
    }
    Some(strip)
}

/// The brief: what needs the person, what was asked, what came of it.
fn brief(s: &State, sheet: &Sheet, f: &Facts, k: &Kit, inner: f32) -> El {
    let p = &s.palette;
    let thread = sheet.thread.as_deref().unwrap_or_default();
    let chat = crate::chat::chat_ref(s, thread);
    let rows = chat.map(|c| c.rows.as_slice()).unwrap_or_default();
    let asked = rows
        .iter()
        .rev()
        .find_map(|r| match r.as_ref() {
            Row::User { text, .. } => Some(text.clone()),
            _ => None,
        })
        .or_else(|| f.goal.clone());
    let answer = rows.iter().rev().find_map(|r| match r.as_ref() {
        Row::Assistant { key, text, .. } if !text.trim().is_empty() => Some((key, text)),
        _ => None,
    });
    let mut body = col().w_full().px(18.).pb(18.).gap(16.);

    // What needs the person comes first.
    let waiting: Vec<_> = queue::stacks(s)
        .into_iter()
        .filter(|stack| {
            stack
                .iter()
                .any(|a| a.thread_id == thread || a.root_thread_id == thread)
        })
        .collect();
    for stack in &waiting {
        body = body.child(queue::card(s, stack, true, inner));
    }
    if let Some(asked) = asked {
        body = body.child(
            col().w_full().gap(5.).child(section(s, "You asked")).child(
                text(asked)
                    .font(TextStyle::new(13.5, 400.))
                    .color(p.text)
                    .wrap()
                    .max_lines(6),
            ),
        );
    }
    if let Some(outcome) = &f.outcome {
        body = body.child(
            col()
                .key("mc-sheet-outcome")
                .w_full()
                .padding(12.)
                .gap(5.)
                .radius(10.)
                .fill(p.surface_raised)
                .child(section(s, "Outcome"))
                .child(
                    text(outcome.clone())
                        .font(TextStyle::new(14., 500.))
                        .color(p.text)
                        .wrap(),
                ),
        );
    }
    match answer {
        Some((key, words)) => {
            body = body.child(
                col()
                    .key("mc-sheet-answer")
                    .w_full()
                    .gap(5.)
                    .child(section(s, "Answer"))
                    .child(crate::chat::answer_view(s, thread, key, words, k)),
            );
        }
        None if f.outcome.is_none() && waiting.is_empty() => {
            let line = match f.runs_on.as_ref() {
                Some(env) => format!("This runs on {}. Its transcript is there.", env.label),
                None if f.since.is_some() => "Working. Nothing to read yet.".to_string(),
                None => "Nothing to read yet.".to_string(),
            };
            body = body.child(
                text(line)
                    .font(TextStyle::new(13., 400.))
                    .color(p.text_muted)
                    .wrap(),
            );
        }
        None => {}
    }
    if let Some(strip) = subagents(s, thread, f) {
        body = body.child(strip);
    }
    let mut foot = row().gap(6.).center_y();
    if chat.is_some() {
        foot = foot.child(
            queue::button(s, "mc-sheet-work".into(), "Show the work", Weight::Plain)
                .help("Every step and tool call, here")
                .on_press(|s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    if let Some(sheet) = s.mission.sheet.as_mut() {
                        sheet.work = true;
                    }
                }),
        );
    }
    foot = foot.child(
        queue::button(s, "mc-sheet-full".into(), "Open full thread", Weight::Quiet)
            .help("The classic chat: steer, queue, goal, files, outputs")
            .on_press(open_full),
    );
    body.child(foot)
}

/// The frame both side panels (the sheet, the ledger) sit in: on the right
/// of the map, or over all of it in a narrow window (the bar stays).
pub fn panel(s: &State, key: &str, from: [f32; 2], content: El) -> El {
    let p = &s.palette;
    let cover = covers(s);
    let frame = col()
        .key(key.to_string())
        .radius(if cover { 0. } else { 14. })
        .continuous_corners()
        .fill(p.surface_overlay)
        .border(if cover { 0. } else { 1. }, p.border_strong)
        .clip_rounded(if cover { 0. } else { 14. })
        // It grows out of its node and folds back into it.
        .origin(from[0], from[1])
        .transition(
            Transition::opacity()
                .combined(Transition::scale(0.9))
                .combined(Transition::offset(24., 0.))
                .springs(rune::SpringPair::with_exit_ratio(
                    crate::design::motion::pop_spring(),
                    0.7,
                )),
        )
        .role("group")
        .child(content);
    if cover {
        frame.pin(Some(0.), Some(0.), Some(0.), Some(super::bar::BAR_ROOM))
    } else {
        frame
            .pin(None, Some(10.), Some(10.), Some(10.))
            .w(width(s))
            .shadow(
                12.,
                32.,
                rune::Color::BLACK.alpha(if p.light { 0.1 } else { 0.4 }),
            )
    }
}

pub fn view(s: &State, k: &Kit) -> Option<El> {
    let p = &s.palette;
    let sheet = s.mission.sheet.as_ref()?;
    let f = facts(s, sheet);
    let inner = width(s) - 36.;
    let chat = sheet
        .thread
        .as_deref()
        .and_then(|thread| crate::chat::chat_ref(s, thread));
    let body = match (sheet.work, chat) {
        // The whole transcript. The bar below is its composer.
        (true, Some(chat)) => {
            let mut whole = col().w_full().grow(1.).min_h(0.);
            if !sheet.nova {
                whole = whole.child(
                    row().px(18.).pb(8.).gap(6.).child(
                        queue::button(s, "mc-sheet-brief".into(), "Back to the brief", Weight::Plain)
                            .on_press(|s: &mut State, tx: &mut Tx| {
                                tx.animated();
                                if let Some(sheet) = s.mission.sheet.as_mut() {
                                    sheet.work = false;
                                }
                            }),
                    )
                    .child(
                        queue::button(s, "mc-sheet-full".into(), "Open full thread", Weight::Quiet)
                            .on_press(open_full),
                    ),
                );
            }
            whole.child(
                el().key("mc-sheet-chat")
                    .w_full()
                    .grow(1.)
                    .min_h(0.)
                    .child(crate::chat::transcript_view(s, chat, k)),
            )
        }
        (true, None) if sheet.nova => col().w_full().grow(1.).px(18.).child(
            text("Nova watches every profile and starts work where it belongs. Write to it in the bar below.")
                .font(TextStyle::new(13.5, 400.))
                .color(p.text_muted)
                .wrap(),
        ),
        _ => col()
            .key("mc-sheet-scroll")
            .w_full()
            .grow(1.)
            .min_h(0.)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(brief(s, sheet, &f, k, inner)),
    };
    let key = match &sheet.thread {
        Some(thread) => format!("mc-sheet-{thread}"),
        None => "mc-sheet-nova".to_string(),
    };
    let content = col()
        .key("mc-sheet")
        .w_full()
        .h_full()
        .label(format!("Sheet: {}", sheet.title))
        .child(header(s, sheet, &f))
        .child(body);
    Some(panel(s, &key, sheet.from, content))
}
