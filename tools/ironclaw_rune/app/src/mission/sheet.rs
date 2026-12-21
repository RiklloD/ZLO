//! What one task or project is, readable in five seconds: whose it is, its
//! name, how it stands, then the one thing that matters now (the question it
//! asks, what it is doing, or what came of it). It hosts the thread's own
//! `ChatState`, the one the classic view shows, in a **brief** presentation:
//! no reasoning, no tool rows.
//!
//! The person's own prompt is quoted, quieter than the answer. Everything
//! that acts on the thread sits at the foot, under a field to answer or go
//! on in: "Show the work" swaps the brief for the whole transcript in place,
//! "Open full thread" leaves for the classic chat. Closing it touches
//! nothing about the run.

use rune::{Cursor, El, Tx, col, el, row, text};
use rune_kit::Kit;
use zlo_client::mission::{MapProjectState, MapTaskState};
use zlo_client::orchestration::TaskStatus;
use zlo_client::transcript::Row;

use super::model::NodeId;
use super::pane::{self, Face, GUTTER, WORD_PAD, word};
use super::sky::{Sign, sign_of};
use super::{ask, optics, words};
use crate::state::{Page, State};

/// The open sheet. The body it stands beside is `MissionState::selected`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sheet {
    /// The thread it shows; `None` while Nova's is being made.
    pub thread: Option<String>,
    pub title: String,
    pub nova: bool,
    /// "Show the work": the whole transcript instead of the brief.
    pub work: bool,
}

/// Make the thread's chat the open one without leaving the garden.
fn host(s: &mut State, thread_id: &str) {
    if s.chat.as_ref().is_none_or(|c| c.thread_id != thread_id) {
        crate::workspace::open_thread(s, thread_id.to_string());
    }
    s.page = Page::Mission;
    if let Some(c) = s.chat.as_mut() {
        c.composer.focused = false;
    }
}

/// Open a thread's sheet. `remote`: it runs on a linked computer, whose
/// transcript this gateway does not hold, so the brief shows what the map
/// knows.
pub fn open(s: &mut State, thread_id: &str, title: String, remote: bool, tx: &mut Tx) {
    tx.animated();
    leave_draft(s);
    s.mission.ledger = None;
    s.mission.drawer = None;
    s.mission.sheet = Some(Sheet {
        thread: Some(thread_id.to_string()),
        title,
        nova: false,
        work: false,
    });
    if !remote {
        host(s, thread_id);
    }
    take_draft(s);
}

/// Open Nova's thread in the sheet (`mod+n`, a press on its glyph). The
/// thread is made on first use; closing the sheet never stops Nova.
pub fn open_nova(s: &mut State, tx: &mut Tx) {
    tx.animated();
    let thread = s.mission.store.map.nova_thread_id.clone();
    leave_draft(s);
    s.mission.ledger = None;
    s.mission.drawer = None;
    s.mission.selected = None;
    s.mission.sheet = Some(Sheet {
        thread: thread.clone(),
        title: "Nova".into(),
        nova: true,
        work: true,
    });
    match thread {
        Some(thread_id) => host(s, &thread_id),
        None => super::live::send(s, super::live::Request::NovaThread),
    }
}

/// Close the sheet. The run it showed is untouched.
pub fn close(s: &mut State) -> bool {
    leave_draft(s);
    if s.mission.sheet.take().is_none() {
        return false;
    }
    s.mission.selected = None;
    true
}

/// Leave the garden for the thread's full chat: steer, queue, goal, files.
pub fn open_full(s: &mut State) {
    let Some(thread) = s.mission.sheet.as_ref().and_then(|x| x.thread.clone()) else {
        return;
    };
    close(s);
    super::open_thread(s, &thread);
}

/// The open sheet's own chat, when this computer holds it.
fn chat(s: &State) -> Option<&crate::chat::ChatState> {
    let thread = s.mission.sheet.as_ref()?.thread.as_deref()?;
    crate::chat::chat_ref(s, thread)
}

/// Put the keys in the open sheet's field, with `typed` as its next
/// characters. `false` when it has none.
pub(super) fn write(s: &mut State, typed: &str) -> bool {
    if chat(s).is_none() {
        return false;
    }
    let reply = &mut s.mission.reply;
    reply.focused = true;
    if !typed.is_empty() {
        reply.insert(typed);
    }
    true
}

/// Whether the open sheet's field has the keys.
pub(super) fn writing(s: &State) -> bool {
    s.mission.reply.focused && chat(s).is_some()
}

/// Hand the keys back to the garden. What was typed stays in the field.
pub(super) fn rest(s: &mut State) {
    s.mission.reply.focused = false;
}

/// The field starts with the thread's own draft, and leaves what was not
/// sent there: the full thread and the next visit go on from it. (It is not
/// the composer itself: the chat stays mounted under the garden, and one
/// text cannot have its caret in two fields.)
fn take_draft(s: &mut State) {
    let draft = chat(s).map(|c| c.composer.text.to_string());
    s.mission.reply.replace_text(draft.unwrap_or_default());
    s.mission.reply.focused = false;
}

pub(super) fn leave_draft(s: &mut State) {
    if chat(s).is_none() {
        return;
    }
    rest(s);
    let State { chat, mission, .. } = s;
    if let Some(c) = chat.as_mut()
        && c.composer.text != mission.reply.text
    {
        c.composer.replace_text(mission.reply.text.to_string());
    }
}

/// Send the field: an answer, a word while it works, or the next turn. The
/// sheet stays, and shows what comes of it.
fn say(s: &mut State, tx: &mut Tx) {
    let words = s.mission.reply.text.trim().to_string();
    if words.is_empty() || chat(s).is_none() {
        return;
    }
    s.mission.reply.replace_text("");
    leave_draft(s);
    s.mission.reply.focused = true;
    #[cfg(test)]
    if let Some(thread_id) = s.chat.as_ref().map(|c| c.thread_id.clone()) {
        s.mission.live.sent.push(super::live::Request::Message {
            thread_id,
            text: words.clone(),
        });
    }
    if !s.fixture {
        // Files already waiting on the thread's draft go along.
        let files = s.chat.as_mut().map(|c| std::mem::take(&mut c.staged));
        crate::chat::send_text(s, words, Vec::new(), files.unwrap_or_default(), None, tx);
    }
}

/// What the sheet reads off the map for the open thread.
#[derive(Default)]
struct Facts {
    profile_id: String,
    project_id: String,
    /// The project a task belongs to: its id and name.
    under: Option<(String, String)>,
    standing: Option<words::Standing>,
    /// What it holds up, where it runs, and on which branch.
    also: Vec<String>,
    /// The computer it runs on, when that is another one.
    computer: Option<String>,
    doing: Option<String>,
    /// Why a long run may want a look.
    heat: Option<String>,
    outcome: Option<String>,
    goal: Option<String>,
    keep: bool,
    unread: bool,
    idle: bool,
    live_subagents: u32,
}

fn facts(s: &State, thread: &str) -> Option<Facts> {
    let store = &s.mission.store;
    let (profile, project) = store.locate(thread)?;
    let task = store.task(thread);
    let now = s.mission.now_ms();
    let asked: Vec<_> = store
        .map
        .attention
        .iter()
        .filter(|a| a.thread_id == thread || a.root_thread_id == thread)
        .collect();
    let raised = asked.iter().map(|a| a.raised_at).min();
    let (runs_on, branch) = match task {
        Some(t) => (&t.runs_on, &t.worktree_branch),
        None => (&project.runs_on, &project.worktree_branch),
    };
    let mut also = Vec::new();
    match asked.iter().map(|a| a.blocks).sum::<u32>() {
        0 => {}
        1 => also.push("holding up a task".to_string()),
        n => also.push(format!("holding up {n} tasks")),
    }
    if let Some(env) = runs_on {
        also.push(if env.reachable {
            format!("on {}", env.label)
        } else {
            format!("on {}, which cannot be reached", env.label)
        });
    }
    also.extend(branch.clone());
    let sign = sign_of(&store.map, project);
    let (standing, doing, outcome) = match task {
        Some(t) => (
            words::task_standing(t, raised, now),
            &t.live_verb,
            &t.outcome,
        ),
        None => (
            words::project_standing(project, sign, raised, now),
            &project.live_verb,
            &project.outcome,
        ),
    };
    let working = standing.sign == Sign::Working;
    Some(Facts {
        profile_id: profile.profile_id.clone(),
        project_id: project.project_id.clone(),
        under: task.map(|_| (project.project_id.clone(), project.title.clone())),
        standing: Some(standing),
        also,
        computer: runs_on.as_ref().map(|e| e.label.clone()),
        doing: doing.as_ref().filter(|_| working).cloned(),
        heat: task
            .map_or(project.heat.as_ref(), |t| t.heat.as_ref())
            .filter(|_| working)
            .map(|h| h.reason.clone()),
        outcome: outcome
            .as_deref()
            .map(words::gist)
            .filter(|x| !x.is_empty()),
        goal: project.goal.as_ref().map(|g| g.objective.clone()),
        keep: project.keep,
        unread: project.state == MapProjectState::CompleteUnread
            || project
                .tasks
                .iter()
                .any(|t| t.state == MapTaskState::NewResult),
        idle: task.is_none() && project.state == MapProjectState::Parked && sign == Sign::Still,
        live_subagents: task.map_or(project.live_subagents, |t| t.live_subagents),
    })
}

/// The one title, and how it stands.
fn header(s: &State, sheet: &Sheet, f: &Facts) -> El {
    let p = &s.palette;
    let place = if f.profile_id.is_empty() {
        el()
    } else {
        pane::place(s, &f.profile_id, f.under.clone())
    };
    let mut name = col().w_full().gap(5.).child(
        text(sheet.title.clone())
            .font(optics::title())
            .color(p.text)
            .w_full()
            .wrap_anywhere()
            .max_lines(3),
    );
    if let Some(standing) = &f.standing {
        let ink = words::sign_ink(p, standing.sign);
        let mut line = row()
            .key("mc-sheet-state")
            .w_full()
            .child(text(standing.said.clone()).font(optics::word()).color(ink));
        if !f.also.is_empty() {
            line = line.child(
                el().shrink().min_w(0.).child(
                    text(format!(", {}", f.also.join(", ")))
                        .font(optics::line())
                        .color(p.text_muted)
                        .truncate(),
                ),
            );
        }
        name = name.child(line);
    }
    col()
        .key("mc-sheet-head")
        .w_full()
        .pl(GUTTER)
        .pr(GUTTER - 8.)
        .pt(16.)
        .gap(12.)
        .child(pane::head(place, pane::close(s, "mc-sheet-close")))
        .child(el().w_full().pr(8.).child(name))
}

/// One line of who is on it: a name, and how that one stands.
fn hand(s: &State, title: String, word: &str, sign: Sign) -> El {
    let p = &s.palette;
    let quiet = sign == Sign::Still;
    row()
        .w_full()
        .h(34.)
        .px(WORD_PAD)
        .gap(12.)
        .center_y()
        .radius(optics::CONTROL_RADIUS)
        .child(
            el().grow(1.).min_w(0.).child(
                text(title)
                    .font(optics::name())
                    .color(if quiet { p.text_muted } else { p.text })
                    .truncate(),
            ),
        )
        .child(
            text(word.to_string())
                .font(optics::line())
                .color(match sign {
                    Sign::Still => p.text_faint,
                    other => words::sign_ink(p, other),
                }),
        )
}

/// Who is on it: a project's tasks, each the way to its own sheet, or a
/// task's subagents.
fn hands(s: &State, thread: &str, f: &Facts) -> Option<El> {
    let p = &s.palette;
    let mut rows = Vec::new();
    let mut heading = "Tasks".to_string();
    if let Some(project) = s.mission.store.project(thread)
        && !project.tasks.is_empty()
    {
        rows.extend(project.tasks.iter().map(|t| {
            let id = NodeId::Task(t.thread_id.clone());
            let label = words::task_state_label(t.state);
            hand(s, t.title.clone(), label, Sign::of_task(t.state))
                .key(format!("mc-sheet-task-{}", t.thread_id))
                .role("button")
                .cursor(Cursor::Pointer)
                .hover_fill(optics::wash(p))
                .label(format!("{}, {label}", t.title))
                .on_press(move |s: &mut State, tx: &mut Tx| super::open_node(s, &id, tx))
        }));
    } else if let Some(c) = chat(s).filter(|c| !c.orchestration.tasks.is_empty()) {
        heading = "Subagents".into();
        rows.extend(c.orchestration.tasks.iter().map(|t| {
            let (word, sign) = match t.status {
                TaskStatus::Starting | TaskStatus::Running => ("Working", Sign::Working),
                TaskStatus::Waiting | TaskStatus::WaitingChildren => ("Waiting", Sign::Working),
                TaskStatus::Completed => ("Done", Sign::Still),
                TaskStatus::Failed | TaskStatus::Interrupted => ("Stopped", Sign::Broken),
                TaskStatus::Cancelled | TaskStatus::Unknown => ("Cancelled", Sign::Still),
            };
            hand(s, t.title.clone(), word, sign)
        }));
    } else if f.live_subagents > 0 {
        let line = match f.live_subagents {
            1 => "One subagent is on it.".to_string(),
            n => format!("{n} subagents are on it."),
        };
        return Some(
            text(line)
                .key("mc-sheet-subs")
                .font(optics::line())
                .color(p.text_muted),
        );
    }
    if rows.is_empty() {
        return None;
    }
    Some(
        col()
            .key("mc-sheet-subs")
            .w_full()
            .gap(4.)
            .child(text(heading).font(optics::small()).color(p.text_faint))
            .child(col().mx(-WORD_PAD).children(rows)),
    )
}

/// What needs the person, what it is doing, then what was asked and what
/// came of it.
fn brief(s: &State, f: &Facts, k: &Kit) -> El {
    let p = &s.palette;
    let thread = s
        .mission
        .sheet
        .as_ref()
        .and_then(|x| x.thread.as_deref())
        .unwrap_or_default();
    let rows = chat(s).map(|c| c.rows.as_slice()).unwrap_or_default();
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
    let waiting = ask::waiting(s);
    let mut body = col()
        .key("mc-sheet-brief-body")
        .w_full()
        .px(GUTTER)
        .pt(24.)
        .pb(20.)
        .gap(28.)
        .children(ask::view(s, &waiting));

    if let Some(doing) = &f.doing {
        let mut now = col().key("mc-sheet-doing").w_full().gap(6.).child(
            text(doing.clone())
                .font(optics::lead())
                .color(p.text)
                .w_full()
                .wrap_anywhere()
                .max_lines(3),
        );
        if let Some(why) = &f.heat {
            now = now.child(
                text(why.clone())
                    .font(optics::reading())
                    .color(p.text_muted)
                    .wrap(),
            );
        }
        body = body.child(now);
    }

    let mut story = col().key("mc-sheet-story").w_full().gap(14.);
    let mut told = false;
    if let Some(asked) = asked {
        told = true;
        story = story.child(
            text(format!("\u{201c}{}\u{201d}", asked.trim()))
                .key("mc-sheet-asked")
                .font(optics::line().lh(19.))
                .color(p.text_muted)
                .w_full()
                .wrap_anywhere()
                .max_lines(3),
        );
    }
    if let Some((key, said)) = answer {
        told = true;
        story = story.child(
            el().key("mc-sheet-answer")
                .w_full()
                .child(crate::chat::answer_view(s, thread, key, said, k)),
        );
    } else if let Some(outcome) = &f.outcome {
        told = true;
        story = story.child(
            text(outcome.clone())
                .key("mc-sheet-outcome")
                .font(optics::reading())
                .color(p.text)
                .w_full()
                .wrap(),
        );
    }
    let nothing_else = waiting.is_empty() && f.doing.is_none();
    if !told && nothing_else {
        let line = match &f.computer {
            Some(name) => format!("What it did is on {name}."),
            None => "There is nothing to read yet.".into(),
        };
        story = story.child(
            text(line)
                .font(optics::reading())
                .color(p.text_muted)
                .wrap(),
        );
        told = true;
    }
    if told {
        body = body.child(story);
    }
    body.children(hands(s, thread, f))
}

/// The field to answer or go on in: the thread's own composer.
fn field(s: &State, asking: bool, working: bool) -> Option<El> {
    chat(s)?;
    let p = &s.palette;
    let hint = if asking {
        "Or answer in your own words"
    } else if working {
        "Tell it something"
    } else {
        "What next?"
    };
    const SIZE: f32 = 14.;
    let line = crate::workspace::ui::plain_area_line(SIZE);
    let edit = crate::workspace::ui::grow_box(
        crate::workspace::ui::plain_area(&s.mission.reply, SIZE, hint, p)
            .key("mc-sheet-input")
            .label("Message")
            .on_edit(rune::edit_access(|s: &mut State| &mut s.mission.reply))
            .on_submit(say),
        line,
        1,
        6,
    );
    let ready = !s.mission.reply.text.trim().is_empty();
    let send = el()
        .key("mc-sheet-send")
        .size(28., 28.)
        .radius(14.)
        .center()
        .fill(if ready { p.text } else { p.text.alpha(0.) })
        .press_scale(crate::design::motion::press())
        .child(rune::icon(&crate::icons::ARROW_UP, 16.).color(if ready {
            p.bg
        } else {
            p.text_faint
        }));
    let send = if ready {
        send.role("button")
            .cursor(Cursor::Pointer)
            .label("Send")
            .on_press(say)
    } else {
        send.inert().a11y_hidden()
    };
    Some(
        row()
            .key("mc-sheet-field")
            .preserve_focus_on_press(true)
            .w_full()
            .pl(14.)
            .pr(7.)
            .py(7.)
            .gap(8.)
            .items_end()
            .radius(14.)
            .fill(optics::wash(p))
            .cursor(Cursor::Text)
            .on_press(|s: &mut State| {
                write(s, "");
            })
            .child(el().grow(1.).min_w(0.).py((28. - line) / 2.).child(edit))
            .child(send),
    )
}

/// What can be done about it, out of the way and always in one place.
fn acts(s: &State, sheet: &Sheet, f: &Facts) -> El {
    let mut line = row().mx(-WORD_PAD).center_y();
    if chat(s).is_some() {
        let (key, label) = if sheet.work {
            ("mc-sheet-brief", "Show the brief")
        } else {
            ("mc-sheet-work", "Show the work")
        };
        line = line.child(word(s, key, label).on_press(|s: &mut State, tx: &mut Tx| {
            tx.animated();
            if let Some(sheet) = s.mission.sheet.as_mut() {
                sheet.work = !sheet.work;
            }
        }));
    }
    let full = match &f.computer {
        Some(name) => format!("Open on {name}"),
        None => "Open full thread".into(),
    };
    line = line
        .child(word(s, "mc-sheet-full", &full).on_press(open_full))
        .child(el().grow(1.));
    if f.project_id.is_empty() {
        return line;
    }
    let (keep, read, settle) = (
        f.project_id.clone(),
        f.project_id.clone(),
        f.project_id.clone(),
    );
    if f.unread {
        line = line.child(
            word(s, "mc-sheet-read", "Mark read")
                .on_press(move |s: &mut State| super::mark_read(s, &read)),
        );
    }
    line = line.child(
        word(s, "mc-sheet-keep", if f.keep { "Kept" } else { "Keep" })
            .help("Kept work stays in the garden until you settle it")
            .on_press(move |s: &mut State| super::toggle_keep(s, &keep)),
    );
    if s.mission.store.can_settle(&f.project_id) {
        line = line.child(
            word(s, "mc-sheet-settle", "Settle")
                .help("Put it away into its planet  E")
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    super::settle(s, &settle, tx);
                }),
        );
    }
    line
}

pub(super) fn view(s: &State, k: &Kit) -> Option<Face> {
    let sheet = s.mission.sheet.as_ref()?;
    let thread = sheet.thread.as_deref().unwrap_or_default();
    let f = facts(s, thread).unwrap_or_default();
    let transcript = sheet.work.then(|| chat(s)).flatten();
    let sign = f.standing.as_ref().map(|x| x.sign).unwrap_or_default();
    let tall = transcript.is_some() || pane::covers(s) || sheet.nova;
    let body = match transcript {
        Some(chat) => el()
            .key("mc-sheet-chat")
            .w_full()
            .grow(1.)
            .min_h(0.)
            .pt(10.)
            // The transcript brings sixteen points of its own.
            .px(GUTTER - 16.)
            .child(crate::chat::transcript_view(s, chat, k)),
        None if sheet.nova => el().grow(1.),
        None => {
            let brief = pane::scroll("mc-sheet-scroll", brief(s, &f, k));
            if tall { brief.grow(1.) } else { brief }
        }
    };
    let mut foot = col()
        .key("mc-sheet-foot")
        .w_full()
        .px(GUTTER)
        .pt(4.)
        .pb(12.)
        .gap(8.);
    if !sheet.nova {
        // An idle one goes on when the person says so: it was never put away.
        if f.idle {
            let lead = thread.to_string();
            foot = foot.child(
                row().child(
                    word(s, "mc-sheet-resume", "Resume")
                        .h(38.)
                        .px(16.)
                        .fill(optics::wash(&s.palette))
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            tx.animated();
                            super::live::send(
                                s,
                                super::live::Request::Continue {
                                    thread_id: lead.clone(),
                                    run_id: None,
                                },
                            );
                        }),
                ),
            );
        }
        foot = foot
            .children(field(s, sign == Sign::Asks, sign == Sign::Working))
            .child(acts(s, sheet, &f));
    }
    let content = col()
        .key("mc-sheet")
        .w_full()
        .shrink()
        .min_h(0.)
        .label(format!("Sheet: {}", sheet.title))
        .child(header(s, sheet, &f))
        .child(body)
        .child(foot);
    Some(Face {
        key: if thread.is_empty() {
            "nova".into()
        } else {
            thread.to_string()
        },
        tall,
        body: if tall { content.h_full() } else { content },
    })
}
