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

use rune::{Cursor, El, Span, Tx, col, el, row, text};
use rune_kit::Kit;
use zlo_client::mission::{
    CodeChange, MadeFile, MapProjectState, MapTaskState, MissionLedgerRow, OutcomeSource,
    SettledQuestion,
};
use zlo_client::orchestration::TaskStatus;
use zlo_client::transcript::Row;

use super::model::NodeId;
use super::pane::{self, Face, GUTTER, WORD_PAD, word};
use super::sky::{Sign, sign_of};
use super::{afar, ask, ledger, live, made, optics, words};
use crate::state::{Page, State};

/// The open sheet. The body it stands beside is `MissionState::selected`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sheet {
    /// The thread it shows.
    pub thread: Option<String>,
    pub title: String,
    /// "Show the work": the whole transcript instead of the brief.
    pub work: bool,
    /// It was read from the history: what the map no longer says of it.
    pub past: Option<MissionLedgerRow>,
}

/// Make the thread's chat the open one without leaving the garden.
pub(super) fn host(s: &mut State, thread_id: &str) {
    if s.chat.as_ref().is_none_or(|c| c.thread_id != thread_id) {
        crate::workspace::open_thread(s, thread_id.to_string());
    }
    s.page = Page::Mission;
    s.mission.hosted = Some(thread_id.to_string());
    if let Some(c) = s.chat.as_mut() {
        c.composer.focused = false;
    }
}

/// Open a thread's sheet. One on a linked computer asks it for its last
/// turns.
pub fn open(s: &mut State, thread_id: &str, title: String, tx: &mut Tx) {
    tx.animated();
    s.mission.ledger = None;
    show(s, thread_id, title, None);
}

/// Have `thread_id`'s sheet stand behind what is about to be read of it:
/// its field is what the person answers in. `false` when it is there already,
/// or the map does not list the thread.
pub(super) fn bring(s: &mut State, thread_id: &str) -> bool {
    let sheet = s.mission.sheet.as_ref().and_then(|x| x.thread.as_deref());
    if sheet == Some(thread_id) {
        return false;
    }
    let store = &s.mission.store;
    let title = match (store.task(thread_id), store.locate(thread_id)) {
        (Some(task), _) => task.title.clone(),
        (None, Some((_, project))) => project.title.clone(),
        (None, None) => return false,
    };
    show(s, thread_id, title, None);
    true
}

/// How long an answer stands on the pane before a move counts as reading it:
/// a hand already on its way when it came in has read nothing.
const LANDED_MS: i64 = 1_500;

/// The person moves, with an answer on the pane that came in while it was
/// open: they are looking at it, so it is read. Nothing of this happens by
/// itself: an answer that comes in at an empty desk stays new. The walk
/// through what is new reads each of its stops itself.
pub(super) fn beheld(s: &mut State, tx: &mut Tx) -> bool {
    if s.mission.round.is_some() {
        return false;
    }
    let Some(thread) = s.mission.sheet.as_ref().and_then(|x| x.thread.as_deref()) else {
        return false;
    };
    let Some((_, project)) = s.mission.store.locate(thread) else {
        return false;
    };
    let landed = project.last_ended_at.unwrap_or(project.last_activity_at);
    if project.state != MapProjectState::CompleteUnread || s.mission.now_ms() - landed < LANDED_MS {
        return false;
    }
    let id = project.project_id.clone();
    tx.animated();
    super::mark_read(s, &id);
    true
}

/// Open the sheet of settled work. The history it was picked from stays
/// behind it, where the person was in it.
pub fn open_past(s: &mut State, past: MissionLedgerRow, tx: &mut Tx) {
    tx.animated();
    if let Some(ledger) = s.mission.ledger.as_mut() {
        ledger.query.focused = false;
    }
    let (thread_id, title) = (past.thread_id.clone(), past.title.clone());
    show(s, &thread_id, title, Some(past));
}

fn show(s: &mut State, thread_id: &str, title: String, past: Option<MissionLedgerRow>) {
    leave_draft(s);
    super::reader::close(s);
    s.mission.drawer = None;
    s.mission.sheet = Some(Sheet {
        thread: Some(thread_id.to_string()),
        title,
        work: false,
        past,
    });
    // The sheet has a line of its own: the one at the foot of the garden,
    // open for something else, is put away with what is on it.
    super::bar::rest(s);
    if live::runs_on(s, thread_id).is_some() {
        afar::open(s, thread_id);
    } else {
        host(s, thread_id);
    }
    take_draft(s);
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

/// Leave for the full thread to show one of its files beside it. `false`
/// when the thread is not open here yet: it is on another computer, which
/// the app now goes to.
pub(crate) fn open_beside(s: &mut State) -> bool {
    let here = chat(s).is_some();
    open_full(s);
    here
}

/// What the open sheet's result hands over, and the thread that made it.
pub(super) fn handed(s: &State) -> Option<(&str, &[MadeFile])> {
    let sheet = s.mission.sheet.as_ref()?;
    let thread = sheet.thread.as_deref()?;
    let store = &s.mission.store;
    let id = match (store.task(thread), store.locate(thread)) {
        (Some(_), _) => NodeId::Task(thread.to_string()),
        (None, Some((_, project))) => NodeId::Project(project.project_id.clone()),
        (None, None) => {
            let past = sheet.past.as_ref()?;
            return (!past.made.is_empty()).then_some((thread, past.made.as_slice()));
        }
    };
    made::of(s, &id)
}

/// What the open sheet's result changed in the code, and the thread that did.
fn changed(s: &State) -> Option<(&str, CodeChange)> {
    let sheet = s.mission.sheet.as_ref()?;
    let thread = sheet.thread.as_deref()?;
    let store = &s.mission.store;
    let id = match (store.task(thread), store.locate(thread)) {
        (Some(_), _) => NodeId::Task(thread.to_string()),
        (None, Some((_, project))) => NodeId::Project(project.project_id.clone()),
        (None, None) => return Some((thread, sheet.past.as_ref()?.changed?)),
    };
    super::changes::of(s, &id)
}

/// Open the document called `name`, if the open sheet's result hands one
/// over.
pub(crate) fn open_made(s: &mut State, name: &str, tx: &mut Tx) -> bool {
    let found = handed(s).and_then(|(thread, made)| {
        let file = made.iter().find(|f| f.name == name)?;
        Some((thread.to_string(), file.clone()))
    });
    let Some((thread, file)) = found else {
        return false;
    };
    made::open(s, &thread, &file, tx);
    true
}

/// The open sheet's own chat, when this computer holds it.
fn chat(s: &State) -> Option<&crate::chat::ChatState> {
    let thread = s.mission.sheet.as_ref()?.thread.as_deref()?;
    crate::chat::chat_ref(s, thread)
}

/// Whether the open sheet's thread can be written to.
pub(super) fn hears(s: &State) -> bool {
    chat(s).is_some() || afar::reachable(s) || away(s).is_some()
}

/// The computer the open sheet's thread is on, by name, while it is away:
/// what is written to it now waits for it. Not an answer: whether it is
/// still asked for is not known until then.
fn away(s: &State) -> Option<String> {
    let thread = s.mission.sheet.as_ref()?.thread.as_deref()?;
    let name = super::held::waits_for(s, thread)?;
    (chat(s).is_none() && ask::takes_words(s).is_none()).then_some(name)
}

/// Put the keys in the open sheet's field, with `typed` as its next
/// characters. `false` when it has none.
pub(super) fn write(s: &mut State, typed: &str) -> bool {
    if !hears(s) {
        return false;
    }
    let reply = &mut s.mission.reply;
    reply.focused = true;
    if !typed.is_empty() {
        reply.insert(typed);
    }
    true
}

/// What the open sheet shows of what is on the map.
pub(super) fn shown(s: &State) -> Option<NodeId> {
    let thread = s.mission.sheet.as_ref()?.thread.clone()?;
    let store = &s.mission.store;
    match store.task(&thread) {
        Some(_) => Some(NodeId::Task(thread)),
        None => store.project(&thread).map(|_| NodeId::Project(thread)),
    }
}

/// Whether the open sheet's field has the keys.
pub(super) fn writing(s: &State) -> bool {
    s.mission.reply.focused && hears(s)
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
    let draft = match chat(s) {
        Some(c) => Some(c.composer.text.to_string()),
        None => afar::draft(s),
    };
    s.mission.reply.replace_text(draft.unwrap_or_default());
    s.mission.reply.focused = false;
}

pub(super) fn leave_draft(s: &mut State) {
    if chat(s).is_none() {
        afar::keep_draft(s);
        rest(s);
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
    if words.is_empty() || !hears(s) {
        return;
    }
    s.mission.reply.replace_text("");
    leave_draft(s);
    // Told on the way through what is new, there is nothing left to do here:
    // the person goes on.
    let on_the_way = shown(s).is_some() && super::round::told_of(s) == shown(s);
    tell(s, words, tx);
    if on_the_way {
        super::round::next(s, tx);
    }
}

/// Say `words` to the open sheet's thread for the person.
pub(super) fn tell(s: &mut State, words: String, tx: &mut Tx) {
    super::reader::answered(s);
    // Its question takes words: they are the answer, not a message beside it.
    if let Some(source_ref) = ask::takes_words(s) {
        tx.animated();
        super::queue::answer_in_words(s, &source_ref, words);
        return;
    }
    s.mission.reply.focused = true;
    if chat(s).is_none() {
        tx.animated();
        afar::say(s, words);
        return;
    }
    #[cfg(test)]
    if let Some(thread_id) = s.chat.as_ref().map(|c| c.thread_id.clone()) {
        s.mission.live.sent.push(super::live::Request::Message {
            id: String::new(),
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

/// How tall a picture of what was made may stand.
const PICTURE_H: f32 = 300.;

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
    /// The same as somebody put it in words: said first where the answer
    /// itself is long.
    short: Option<String>,
    /// What the person answered when it asked them.
    decided: Vec<SettledQuestion>,
    goal: Option<String>,
    keep: bool,
    unread: bool,
    idle: bool,
    live_subagents: u32,
}

/// What the history said of settled work the map no longer lists.
fn past_facts(s: &State, past: &MissionLedgerRow) -> Facts {
    let ago = words::span(past.settled_at, s.mission.now_ms());
    let computer = live::runs_on(s, &past.thread_id).and_then(|key| live::label(s, &key));
    Facts {
        profile_id: past.profile_id.clone(),
        standing: Some(words::Standing {
            said: format!("Put away {ago} ago"),
            sign: Sign::Still,
        }),
        also: computer.iter().map(|name| format!("on {name}")).collect(),
        computer,
        outcome: past.outcome.as_deref().map(words::gist),
        short: in_words(past.outcome.as_ref(), past.outcome_source),
        goal: past.goal_objective.clone(),
        ..Facts::default()
    }
}

/// An answer longer than this is worth a line before it.
const LONG: usize = 500;

/// What came of it, when it was put in words and is no excerpt of the answer.
fn in_words(outcome: Option<&String>, source: Option<OutcomeSource>) -> Option<String> {
    outcome
        .filter(|_| source == Some(OutcomeSource::TaskModel))
        .cloned()
}

fn facts(s: &State, sheet: &Sheet) -> Option<Facts> {
    let store = &s.mission.store;
    let thread = sheet.thread.as_deref()?;
    let Some((profile, project)) = store.locate(thread) else {
        return sheet.past.as_ref().map(|past| past_facts(s, past));
    };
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
            format!("on {}, away now", env.label)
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
    let source = task.map_or(project.outcome_source, |t| t.outcome_source);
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
        short: in_words(outcome.as_ref(), source).filter(|_| !working),
        // A task's own is told with its project.
        decided: match task {
            Some(_) => Vec::new(),
            None => project.decided.clone(),
        },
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
            let label = words::task_label(t);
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
/// `said` is the person's answer to a question of a turn that did not wait
/// for it: the question, and under it what they answered.
fn answers(said: &str, decided: &[SettledQuestion]) -> bool {
    decided.iter().any(|d| {
        let rest = said.trim().strip_prefix(d.question.trim());
        rest.is_some_and(|rest| rest.trim_start().starts_with(d.answer.trim()))
    })
}

/// A question it asked, and the person's answer in full ink.
fn settled(p: &crate::design::Palette, decided: &SettledQuestion) -> El {
    let (question, answer) = (decided.question.trim(), decided.answer.trim());
    let from = question.len() + 1;
    let said = format!("{question} {answer}");
    let all = said.len();
    text(said)
        .font(optics::line().lh(19.))
        .color(p.text_muted)
        .spans([Span::new(from, all).color(p.text)])
        .w_full()
        .wrap_anywhere()
        .max_lines(3)
}

fn brief(s: &State, f: &Facts, k: &Kit) -> El {
    let p = &s.palette;
    let thread = s
        .mission
        .sheet
        .as_ref()
        .and_then(|x| x.thread.as_deref())
        .unwrap_or_default();
    let rows = chat(s).map_or_else(|| afar::rows(s), |c| c.rows.as_slice());
    let last = rows
        .iter()
        .rposition(|r| matches!(r.as_ref(), Row::User { .. }));
    // An answer that began a turn is told below, as what was decided.
    let asked = rows.iter().rev().find_map(|r| match r.as_ref() {
        Row::User { text, .. } if !answers(text, &f.decided) => Some(text.clone()),
        _ => None,
    });
    let asked = asked.or_else(|| f.goal.clone());
    // What was said before it was asked is no answer to it.
    let since = &rows[last.map_or(0, |i| i + 1)..];
    let answer = since.iter().rev().find_map(|r| match r.as_ref() {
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
    if !f.decided.is_empty() {
        told = true;
        let lines = f.decided.iter().rev().map(|d| settled(p, d));
        story = story.child(
            col()
                .key("mc-sheet-decided")
                .w_full()
                .gap(3.)
                .children(lines),
        );
    }
    if let Some((key, said)) = answer {
        told = true;
        let short = f.short.as_ref();
        story = story.children(short.filter(|_| said.chars().count() > LONG).map(|short| {
            text(short.trim().to_string())
                .key("mc-sheet-short")
                .font(optics::lead())
                .color(p.text)
                .w_full()
                .wrap_anywhere()
                .pb(6.)
        }));
        story = story.child(
            el().key("mc-sheet-answer")
                .w_full()
                .child(crate::chat::answer_view(s, thread, key, said, k)),
        );
    } else if let Some(outcome) = &f.outcome
        // Why it stopped stands above already, with what can be done.
        && !waiting.iter().flatten().any(|a| a.why.as_ref() == Some(outcome))
    {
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
            Some(name) if afar::reading(s) => format!("Reading it on {name}."),
            Some(name) if !afar::read_once(s) => format!("What it did is on {name}."),
            _ => "There is nothing to read yet.".into(),
        };
        story = story.child(
            text(line)
                .font(optics::reading())
                .color(p.text_muted)
                .wrap(),
        );
        told = true;
    }
    let (made, changed) = (handed(s), changed(s));
    if f.doing.is_none() && (made.is_some() || changed.is_some()) {
        let (thread, made) = made.unwrap_or_default();
        let room = [pane::width(s) - 2. * GUTTER, PICTURE_H];
        story = story.children(super::pictures::view(
            s,
            "mc-sheet-picture",
            thread,
            made,
            room,
        ));
        story = story.children(made::slips(s, "mc-sheet", thread, made, changed));
    }
    if told {
        body = body.child(story);
    }
    body.children(hands(s, thread, f))
        .children(super::held::view(s, thread))
}

/// The field to answer or go on in: the thread's own composer.
pub(super) fn field(s: &State, hint: &str) -> Option<El> {
    if !hears(s) {
        return None;
    }
    let p = &s.palette;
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
    // Put away: it comes back to the garden, and is open there.
    if f.project_id.is_empty()
        && let Some(past) = &sheet.past
    {
        let (keep, id) = (past.thread_id.clone(), past.thread_id.clone());
        return line
            .child(
                word(s, "mc-sheet-keep", "Keep")
                    .help("Put it back in the garden, and keep it there")
                    .on_press(move |s: &mut State, tx: &mut Tx| ledger::keep(s, &keep, tx)),
            )
            .child(
                word(s, "mc-sheet-reopen", "Reopen")
                    .help("Put it back in the garden")
                    .on_press(move |s: &mut State, tx: &mut Tx| ledger::reopen(s, &id, tx)),
            );
    }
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
    let f = facts(s, sheet).unwrap_or_default();
    let transcript = sheet.work.then(|| chat(s)).flatten();
    let sign = f.standing.as_ref().map(|x| x.sign).unwrap_or_default();
    let tall = transcript.is_some() || pane::covers(s);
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
    let hint = match sign {
        _ if ask::takes_words(s).is_some() => {
            if ask::offers_answers(s) {
                "Or answer in your own words"
            } else {
                "Your answer"
            }
        }
        Sign::Working | Sign::Asks => "Tell it something",
        _ => "What next?",
    };
    let later = away(s).map(|name| format!("Tell it when {name} is back"));
    let hint = later.as_deref().unwrap_or(hint);
    // "What next?" with the likeliest answers over it.
    let moves = shown(s).filter(|_| !sheet.work && s.mission.reply.text.trim().is_empty());
    let moves = moves.and_then(|id| super::moves::view(s, &id));
    foot = foot
        .children(moves.map(|x| el().w_full().mx(-10.).child(x)))
        .children(field(s, hint))
        .child(acts(s, sheet, &f));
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
        key: thread.to_string(),
        tall,
        body: if tall { content.h_full() } else { content },
    })
}
