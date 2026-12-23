//! What an agent changed in the code: how many files and lines, under what
//! is said of its result, and the change itself on the pane, one press away.
//! The engine keeps it with the result (`GitDiffScope::Result`), so it is the
//! same tomorrow, on whichever computer the work was done.

use rune::{Cursor, El, TextStyle, Tx, col, icon, row, text};
use rune_kit::Kit;
use rune_kit::diff::{DiffLook, DiffMode, DiffState, DiffView, LineRange, Side};
use zlo_client::mission::{CodeChange, MapProject, MapProjectState};
use zlo_client::repo_calls::{GitDiffScope, GitStatusView, ThreadGitAction};

use super::model::NodeId;
use super::reader::{self, Page, Subject};
use super::{live, notice, optics, phrase};
use crate::chat::side::ui;
use crate::icons;
use crate::state::State;

/// Files named over the change; the others are met on the way down.
const NAMED: usize = 7;
/// A line longer than this is not quoted, only numbered.
const QUOTED: usize = 90;

/// What `id`'s result changed, and the thread that did it.
pub(super) fn of<'a>(s: &'a State, id: &NodeId) -> Option<(&'a str, CodeChange)> {
    let store = &s.mission.store;
    match id {
        NodeId::Task(id) => {
            let task = store.task(id)?;
            Some((task.thread_id.as_str(), task.changed?))
        }
        NodeId::Project(id) => in_project(store.project(id)?),
        _ => None,
    }
}

/// A project's own, else that of the newest of its tasks that has any.
fn in_project(project: &MapProject) -> Option<(&str, CodeChange)> {
    if let Some(change) = project.changed {
        return Some((&project.lead_thread_id, change));
    }
    let tasks = project
        .tasks
        .iter()
        .filter_map(|t| Some((t, t.changed?)))
        .max_by_key(|(t, _)| t.last_activity_at);
    tasks.map(|(t, change)| (t.thread_id.as_str(), change))
}

/// 1204 as "1,204".
fn thousands(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "6 files changed", and "+120 −40", or that it was undone since.
fn words(change: CodeChange) -> (String, String) {
    let files = match change.files {
        1 => "1 file changed".to_string(),
        n => format!("{} files changed", thousands(n)),
    };
    let since = if change.undone {
        "undone".to_string()
    } else {
        lines(change.added, change.removed)
    };
    (files, since)
}

fn lines(added: u32, removed: u32) -> String {
    match (added, removed) {
        // Files that hold no lines, such as pictures.
        (0, 0) => String::new(),
        (n, 0) => format!("+{}", thousands(n)),
        (0, n) => format!("\u{2212}{}", thousands(n)),
        (a, r) => format!("+{} \u{2212}{}", thousands(a), thousands(r)),
    }
}

/// Figures that stand in columns.
fn figures() -> TextStyle {
    optics::line().features("'tnum' 1")
}

/// The change among what a result hands over: a press reads it.
pub(super) fn slip(s: &State, key: &str, thread: &str, change: CodeChange) -> El {
    let p = &s.palette;
    let (files, lines) = words(change);
    let thread = thread.to_string();
    row()
        .key(format!("{key}-changed"))
        .role("button")
        .cursor(Cursor::Pointer)
        .label(format!("See the change: {files}, {lines}"))
        .h(24.)
        .pl(6.)
        .pr(9.)
        .gap(6.)
        .center_y()
        .radius(8.)
        .fill(optics::wash(p))
        .hover_fill(optics::wash_hover(p))
        .press_scale(crate::design::motion::press_card())
        .child(icon(&icons::FILE_DIFF, 13.).color(p.text_muted))
        .child(text(files).font(optics::line()).color(p.text).nowrap())
        .child(text(lines).font(figures()).color(p.text_muted).nowrap())
        .on_press(move |s: &mut State, tx: &mut Tx| open(s, &thread, change, tx))
}

/// Read what `thread` changed. Who reads it has taken the result in, as who
/// opens a document of it has.
pub(super) fn open(s: &mut State, thread: &str, change: CodeChange, tx: &mut Tx) {
    let of_a_result = s.mission.store.locate(thread).filter(|(_, project)| {
        s.mission.round.is_none() && project.state == MapProjectState::CompleteUnread
    });
    if let Some(project) = of_a_result.map(|(_, project)| project.project_id.clone()) {
        super::mark_read(s, &project);
    }
    let who = live::runs_on(s, thread);
    if who.is_some() && !live::reaches(s, thread) {
        let there = who.as_deref().and_then(|key| live::label(s, key));
        let there = there.unwrap_or_else(|| "a computer".into());
        return notice(s, format!("The change is on {there}, which is away."), tx);
    }
    reader::show(s, thread, Subject::Change(change), tx);
    if s.fixture {
        return;
    }
    let (asked, thread) = (thread.to_string(), thread.to_string());
    live::ask(
        s,
        &who,
        move |c| async move {
            let change = c
                .thread_git_diff(&asked, GitDiffScope::Result, None)
                .await?;
            // silent-ok: not knowing it offers nothing.
            let now = c.thread_git_status(&asked).await.ok();
            Ok((change, now))
        },
        move |s, got, tx| {
            let mut loose = false;
            let page = match got.map(|(view, now)| {
                loose = now.is_some_and(|now| is_loose(&view.patch, &now));
                view
            }) {
                Ok(view) if view.patch.trim().is_empty() => {
                    Page::Failed("It was not kept. The work itself has it.".into())
                }
                Ok(view) => page_of(&view.patch, view.truncated),
                Err(e) => Page::Failed(e.to_string()),
            };
            reader::land(s, &thread, &Subject::Change(change), page, tx);
            if let Some(reading) = s.mission.reading.as_mut().filter(|r| r.thread == thread) {
                reading.loose = loose;
            }
        },
    );
}

/// Whether a file `patch` touched is not committed as it is now.
fn is_loose(patch: &str, now: &GitStatusView) -> bool {
    let files = rune_kit::diff::parse(patch);
    let mut files = files.iter().map(|file| file.path());
    files.any(|path| now.changes.iter().any(|c| c.path == path))
}

/// What the agent is told when the person likes what they read.
const COMMIT: &str = "Commit what you just changed, and only that, with a message that says what \
     it does and why.";

/// Take back what `thread` changed, or put it back: where the work is, all of
/// it or nothing. The page says how it is now.
fn undo(s: &mut State, thread: &str, change: CodeChange, tx: &mut Tx) {
    let who = live::runs_on(s, thread);
    let (asked, thread) = (thread.to_string(), thread.to_string());
    let again = change.undone;
    if s.fixture {
        return undone(s, &thread, !again, tx);
    }
    live::ask(
        s,
        &who,
        move |c| async move {
            let action = ThreadGitAction::UndoResult { again };
            c.thread_git_change(&asked, &action).await
        },
        move |s, got, tx| match got {
            Ok(done) => {
                undone(s, &thread, !again, tx);
                notice(s, done.note.unwrap_or_default(), tx);
            }
            Err(error) => notice(s, phrase::refusal(&error), tx),
        },
    );
}

/// Every place that tells of `thread`'s change says whether it was undone.
pub(super) fn undone(s: &mut State, thread: &str, undone: bool, tx: &mut Tx) {
    tx.animated();
    let say = |change: &mut Option<CodeChange>| {
        if let Some(change) = change {
            change.undone = undone;
        }
    };
    let m = &mut s.mission;
    let all = m.store.map.profiles.iter_mut();
    for project in all.flat_map(|p| p.projects.iter_mut().chain(&mut p.parked_projects)) {
        if project.lead_thread_id == thread {
            say(&mut project.changed);
        }
        let tasks = project.tasks.iter_mut();
        tasks
            .filter(|t| t.thread_id == thread)
            .for_each(|t| say(&mut t.changed));
    }
    let rows = m.ledger.iter_mut().flat_map(|l| &mut l.rows);
    rows.filter(|r| r.thread_id == thread)
        .for_each(|r| say(&mut r.changed));
    if let Some(reading) = m.reading.as_mut().filter(|r| r.thread == thread)
        && let Subject::Change(change) = &mut reading.subject
    {
        change.undone = undone;
    }
}

/// What can be done about the change that is read: have the agent commit it
/// where it did not, and take it back. Of a long one only the start was kept:
/// nothing to take back.
pub(super) fn acts(s: &State, reading: &reader::Reading, change: CodeChange) -> Vec<El> {
    let Page::Change(_, cut) = &reading.page else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if reading.loose && !change.undone && super::sheet::hears(s) {
        out.push(
            super::pane::word(s, "mc-change-commit", "Commit it")
                .on_press(|s: &mut State, tx: &mut Tx| super::sheet::tell(s, COMMIT.into(), tx)),
        );
    }
    let words = if change.undone {
        "Put it back"
    } else {
        "Undo this change"
    };
    let thread = reading.thread.clone();
    if !cut {
        out.push(
            super::pane::word(s, "mc-change-undo", words)
                .on_press(move |s: &mut State, tx: &mut Tx| undo(s, &thread, change, tx)),
        );
    }
    out
}

/// A patch as it is read.
pub(super) fn page_of(patch: &str, cut: bool) -> Page {
    let mut diff = DiffState::new(rune_kit::diff::parse(patch));
    diff.set_mode(DiffMode::Unified);
    diff.set_wrap(true);
    Page::Change(Box::new(diff), cut)
}

fn diff_of(s: &State) -> &DiffState {
    match s.mission.reading.as_ref().map(|r| &r.page) {
        Some(Page::Change(diff, _)) => diff,
        _ => ui::empty_diff(),
    }
}

fn diff_of_mut(s: &mut State) -> &mut DiffState {
    match s.mission.reading.as_mut().map(|r| &mut r.page) {
        Some(Page::Change(diff, _)) => diff,
        _ => ui::spare_diff(),
    }
}

/// Where `range` is, as the words about it begin. Its own words are among
/// them: the next change moves the numbers.
fn place(diff: &DiffState, range: LineRange) -> Option<String> {
    let path = diff.files().get(range.file)?.path().to_string();
    let (first, last) = if range.start.line <= range.end.line {
        (range.start, range.end)
    } else {
        (range.end, range.start)
    };
    let lines = if first.line == last.line {
        format!("line {}", first.line)
    } else {
        format!("lines {} to {}", first.line, last.line)
    };
    let gone = if last.side == Side::Old {
        ", which you took out"
    } else {
        ""
    };
    let code = diff.line_text(range.file, first).unwrap_or_default().trim();
    let code = if code.is_empty() || code.contains('`') || code.chars().count() > QUOTED {
        String::new()
    } else {
        format!(" (`{code}`)")
    };
    Some(format!("In `{path}`, {lines}{gone}{code}: "))
}

/// The person points at `range`: their words about it go on from where it is.
pub(super) fn point(s: &mut State, range: LineRange, tx: &mut Tx) {
    let Some(place) = place(diff_of(s), range) else {
        return;
    };
    tx.animated();
    let written = !s.mission.reply.text.trim().is_empty();
    let place = if written { format!("\n{place}") } else { place };
    let end = s.mission.reply.text.len();
    s.mission.reply.set_selection(end, end);
    super::sheet::write(s, &place);
}

/// What stands where a document has its name.
pub(super) fn title(change: CodeChange) -> String {
    let (files, lines) = words(change);
    let between = if change.undone { ", " } else { "  " };
    format!("{files}{between}{lines}").trim_end().to_string()
}

/// What to know before reading it.
fn notes(s: &State, change: CodeChange, cut: bool) -> Vec<El> {
    let p = &s.palette;
    let note = |words: &str| {
        text(words.to_string())
            .font(optics::line())
            .color(p.text_muted)
            .w_full()
            .wrap()
    };
    let mut out = Vec::new();
    if change.undone {
        out.push(note(
            "You took this back. The files are as they were before it.",
        ));
    }
    if change.mixed {
        out.push(note(
            "Another agent worked in this folder at the same time. Some of this may be its work.",
        ));
    }
    if cut {
        out.push(note("It is long: only the start of it is shown."));
    }
    out
}

/// The files it touched, each a way down to it.
fn files(s: &State, diff: &DiffState) -> Option<El> {
    let p = &s.palette;
    let all = diff.files();
    if all.len() < 2 {
        return None; // The one is what follows.
    }
    let lines_of = |file: &rune_kit::diff::FileDiff| {
        let n = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        lines(n(file.additions()), n(file.deletions()))
    };
    let shown = if all.len() > NAMED + 1 {
        NAMED
    } else {
        all.len()
    };
    let rows = all.iter().take(shown).enumerate().map(|(i, file)| {
        let path = file.path().to_string();
        let (folder, name) = match path.rsplit_once('/') {
            Some((folder, name)) => (format!("{folder}/"), name.to_string()),
            None => (String::new(), path.clone()),
        };
        row()
            .key(format!("mc-change-file-{i}"))
            .role("button")
            .cursor(Cursor::Pointer)
            .label(format!("Go to {path}"))
            .w_full()
            .h(26.)
            .px(super::pane::WORD_PAD)
            .gap(12.)
            .center_y()
            .radius(8.)
            .hover_fill(optics::wash(p))
            .child(
                row()
                    .grow(1.)
                    .min_w(0.)
                    .child(
                        text(folder)
                            .font(optics::line())
                            .color(p.text_muted)
                            .min_w(0.)
                            .shrink()
                            .truncate(),
                    )
                    .child(text(name).font(optics::line()).color(p.text).nowrap()),
            )
            .child(
                text(lines_of(file))
                    .font(figures())
                    .color(p.text_muted)
                    .nowrap(),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.animated();
                diff_of_mut(s).scroll_to_file(i, tx);
            })
    });
    let mut list = col()
        .key("mc-change-files")
        .mx(-super::pane::WORD_PAD)
        .children(rows);
    if all.len() > shown {
        let more = format!("and {} more below", all.len() - shown);
        list = list.child(
            row()
                .h(26.)
                .px(super::pane::WORD_PAD)
                .center_y()
                .child(text(more).font(optics::line()).color(p.text_faint)),
        );
    }
    Some(list)
}

/// The change, from what it touched to every line of it.
pub(super) fn view(s: &State, change: CodeChange, diff: &DiffState, cut: bool, k: &Kit) -> El {
    let inset = super::pane::GUTTER;
    let notes = notes(s, change, cut);
    let mut head = col().w_full().px(inset).pt(4.).pb(10.).gap(8.);
    let nothing = notes.is_empty() && diff.files().len() < 2;
    head = head.children(notes).children(files(s, diff));
    // Ink, not the kit's blue: a colour in the garden means something.
    let (ink, paper) = (s.palette.text, s.palette.bg);
    let look = DiffLook::from_kit(k)
        .selected(ink.alpha(0.09), ink.alpha(0.14))
        .accent(ink, paper);
    col()
        .key("mc-change")
        .w_full()
        .grow(1.)
        .min_h(0.)
        .children((!nothing).then_some(head))
        .child(
            DiffView::new(diff_of, diff_of_mut)
                .key("mc-change-diff")
                .syntax_theme(crate::design::syntax_theme(&s.palette, k))
                .look(look)
                .on_comment(point)
                .build(s, k)
                // What is no more is read as such.
                .opacity(if change.undone { 0.5 } else { 1. })
                .grow(1.)
                .min_h(0.),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_about_a_line_say_which_one() {
        use rune_kit::diff::LineRef;
        let Page::Change(diff, _) = page_of(super::super::chrome_scenes::CHANGE, false) else {
            panic!("a change");
        };
        let at = |side, line| LineRef { side, line };
        let said = |file, start, end| place(&diff, LineRange { file, start, end });
        let one = at(Side::New, 6);
        assert_eq!(
            said(2, one, one).as_deref(),
            Some(
                "In `tests/cold_start.rs`, line 6 (`let window = Start::new(&home).run().await.expect(\"it starts\");`): "
            )
        );
        assert_eq!(
            said(2, at(Side::New, 8), at(Side::New, 7)).as_deref(),
            Some("In `tests/cold_start.rs`, lines 7 to 8 (`assert!(window.frames() > 0);`): ")
        );
        let old = at(Side::Old, 31);
        let said = said(1, old, old).unwrap_or_default();
        assert!(
            said.starts_with("In `src/cold/threads.rs`, line 31, which you took out ("),
            "{said}"
        );
        assert_eq!(
            place(
                &diff,
                LineRange {
                    file: 9,
                    start: one,
                    end: one
                }
            ),
            None
        );
    }

    #[test]
    fn a_change_is_loose_while_one_of_its_files_is_not_committed() {
        let now = |path: &str| {
            let now = serde_json::json!({"repo_root": "/r", "branch": {"name": "main", "ahead": 0, "behind": 0},
                "changes": [{"path": path, "index": " ", "worktree": "M"}],
                "truncated": false, "checkpoint": false});
            serde_json::from_value::<GitStatusView>(now).expect("a status")
        };
        let change = super::super::chrome_scenes::CHANGE;
        assert!(is_loose(change, &now("tests/cold_start.rs")));
        assert!(!is_loose(change, &now("tests/other.rs")));
    }

    #[test]
    fn a_change_is_said_in_files_and_lines() {
        let say = |files, added, removed| {
            let mixed = false;
            title(CodeChange {
                files,
                added,
                removed,
                mixed,
                undone: false,
            })
        };
        assert_eq!(say(6, 120, 40), "6 files changed  +120 \u{2212}40");
        assert_eq!(say(1, 1_204, 0), "1 file changed  +1,204");
        assert_eq!(say(1_000, 0, 12), "1,000 files changed  \u{2212}12");
        assert_eq!(say(2, 0, 0), "2 files changed");
        let undone = CodeChange {
            files: 2,
            undone: true,
            ..CodeChange::default()
        };
        assert_eq!(title(undone), "2 files changed, undone");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }
}
