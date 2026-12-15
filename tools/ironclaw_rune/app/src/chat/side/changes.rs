//! Changes: MonoCode Native's `changes.rs` + `diff_view.rs` + session review
//! card (MIT), on rune-kit's `DiffView`:
//!
//! - the branch with Pull / Push, a commit box, staged and unstaged files
//!   with Stage / Unstage / Discard;
//! - every change in one virtualized, syntax-coloured diff, unified or split;
//! - comments on a line or a selected range (Zeron's review comments), sent
//!   to the composer as one message for the agent;
//! - the last turn's card: what the agent changed since its turn began (a
//!   `git stash create` checkpoint), with Review, Keep and Undo;
//! - on Codex threads, Codex's own diff, review and revert (`codex.rs`).

use std::time::{Duration, Instant};
use zlo_client::os_words::THIS_COMPUTER;

use rune::{El, TextEdit, Tx, col, el, icon, row};
use rune_kit::diff::{Annotation, DiffMode, DiffState, DiffView, LineRange, LineRef, Side};
use rune_kit::{ButtonVariant, Kit, RollingText, TextInput};

use super::ui::{self, xs, xs_med};
use super::{
    SideState, Tab, bridge, git, remote_repo, short_path, side, side_mut, side_of, side_total,
    thread_id,
};
use crate::design::motion;
use crate::icons;
use crate::jobs;
use crate::state::State;
use zlo_client::repo_calls::{GitDiffScope, GitStatusView, ThreadGitAction};

mod codex;
mod list;
mod notes;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(super) enum Scope {
    #[default]
    Working,
    Turn,
    /// The diff Codex reported for its turn.
    Codex,
}

pub(super) struct Comment {
    id: u64,
    range: LineRange,
    /// The file's path in the diff (repository-relative).
    path: String,
    text: String,
}

pub(super) struct Draft {
    range: LineRange,
    path: String,
    input: TextEdit,
}

#[derive(Default)]
pub(super) struct ChangesState {
    loaded: bool,
    loading: bool,
    stale: bool,
    error: Option<String>,
    branch: git::Branch,
    changes: Vec<git::Change>,
    scope: Scope,
    working_patch: String,
    /// Files, additions and deletions of `working_patch`.
    working_stats: (usize, usize, usize),
    diff: Option<DiffState>,
    /// The patch the viewer holds, so an unchanged refresh keeps its scroll.
    shown: String,
    split: bool,
    wrap: bool,
    pub(super) busy: Option<&'static str>,
    note: Option<String>,
    /// When `note` landed: it goes on its own after [`NOTE_FOR`].
    note_at: Option<Instant>,
    /// The annotation the person just added (the draft they opened, the
    /// comment they saved) and when: it wipes open once, never again as
    /// the diff scrolls it back in ([`FRESH_FOR`]).
    fresh: Option<(String, Instant)>,
    /// The destructive button waiting for its second click.
    confirm: Option<String>,
    commit: TextEdit,
    comments: Vec<Comment>,
    next_comment: u64,
    draft: Option<Draft>,
    checkpoint: Option<git::Checkpoint>,
    turn_patch: String,
    /// Files, additions and deletions of the last turn.
    turn_stats: Option<(usize, usize, usize)>,
    list_hidden: bool,
    codex: codex::CodexState,
}

/// How long a git action's success note stays.
const NOTE_FOR: Duration = Duration::from_secs(4);
/// How long after it is added an annotation still mounts with a reveal.
const FRESH_FOR: Duration = Duration::from_millis(500);

impl ChangesState {
    /// Whether annotation `id` was just added ([`FRESH_FOR`]).
    pub(super) fn fresh(&self, id: &str) -> bool {
        self.fresh
            .as_ref()
            .is_some_and(|(f, at)| f == id && at.elapsed() < FRESH_FOR)
    }

    pub(super) fn has_turn(&self) -> bool {
        self.turn_stats.is_some_and(|(files, _, _)| files > 0)
    }

    pub(super) fn count(&self) -> usize {
        self.changes.len()
    }

    fn set_working(&mut self, patch: String) {
        self.working_stats = stats(&rune_kit::diff::parse(&patch));
        self.working_patch = patch;
    }
}

/// What the thread details card shows of the working tree, once loaded.
pub(super) struct Summary<'a> {
    pub branch: &'a git::Branch,
    /// Something is uncommitted.
    pub dirty: bool,
    pub additions: usize,
    pub deletions: usize,
    /// The git action running ("pull", "push", "commit", ...).
    pub busy: Option<&'static str>,
}

pub(super) fn summary(x: &SideState) -> Option<Summary<'_>> {
    let state = &x.changes;
    state.loaded.then_some(Summary {
        branch: &state.branch,
        dirty: !state.changes.is_empty(),
        additions: state.working_stats.1,
        deletions: state.working_stats.2,
        busy: state.busy,
    })
}

/// Pull the branch (Changes' Pull button, and the details card's).
pub(super) fn pull(s: &mut State) {
    git_action(s, "pull", |repo| {
        git::pull(repo).map(|()| Some("Pulled.".into()))
    });
}

/// Push the branch (Changes' Push button, and the details card's).
pub(super) fn push(s: &mut State) {
    git_action(s, "push", |repo| {
        git::push(repo).map(|()| Some("Pushed.".into()))
    });
}

struct Loaded {
    branch: git::Branch,
    changes: Vec<git::Change>,
    working: Result<String, String>,
    turn: Option<Result<String, String>>,
}

fn stats(files: &[rune_kit::diff::FileDiff]) -> (usize, usize, usize) {
    files.iter().fold((0, 0, 0), |(n, a, d), f| {
        (n + 1, a + f.additions(), d + f.deletions())
    })
}

/// Re-read status, branch and both diffs. Coalesces like the orchestration poll.
pub(super) fn refresh(s: &mut State) {
    if remote_repo::remote(s) {
        return remote_refresh(s);
    }
    let Some(thread) = thread_id(s) else { return };
    let Some(x) = side_mut(s) else { return };
    let Some(repo) = x.repo.clone() else { return };
    let state = &mut x.changes;
    if state.loading {
        state.stale = true;
        return;
    }
    state.loading = true;
    let checkpoint = state.checkpoint.clone();
    let generation = x.folder_gen;
    jobs::blocking(
        s,
        move || {
            let changes = git::status(&repo);
            let branch = git::branch(&repo);
            let (changes, working) = match changes {
                Ok(changes) => {
                    let working = git::working_diff(&repo, &changes);
                    (changes, working)
                }
                Err(e) => (Vec::new(), Err(e)),
            };
            let turn = checkpoint.map(|cp| git::turn_diff(&repo, &cp));
            Loaded {
                branch,
                changes,
                working,
                turn,
            }
        },
        move |s, loaded, _| {
            let Some(x) = side_of(s, &thread).filter(|x| x.folder_gen == generation) else {
                return;
            };
            x.head = Some(loaded.branch.name.clone());
            let state = &mut x.changes;
            state.loading = false;
            state.loaded = true;
            state.branch = loaded.branch;
            state.changes = loaded.changes;
            match loaded.working {
                Ok(patch) => {
                    state.error = None;
                    state.set_working(patch);
                }
                Err(e) => state.error = Some(e),
            }
            match loaded.turn {
                Some(Ok(patch)) => {
                    state.turn_stats = Some(stats(&rune_kit::diff::parse(&patch)));
                    state.turn_patch = patch;
                }
                Some(Err(e)) => {
                    tracing::debug!(error = %e, "turn diff failed");
                    state.turn_stats = None;
                }
                None => state.turn_stats = None,
            }
            if state.scope == Scope::Turn && !state.has_turn() {
                state.scope = Scope::Working;
            }
            let stale = std::mem::take(&mut state.stale);
            apply(s);
            if stale {
                refresh(s);
            }
        },
    );
}

/// Feed the viewer the patch of the current scope.
fn apply(s: &mut State) {
    let codex = side(s)
        .is_some_and(|x| x.changes.scope == Scope::Codex)
        .then(|| codex::patch(s));
    let Some(x) = side_mut(s) else { return };
    let state = &mut x.changes;
    let patch = match state.scope {
        Scope::Working => state.working_patch.clone(),
        Scope::Turn => state.turn_patch.clone(),
        Scope::Codex => codex.unwrap_or_default(),
    };
    if state.diff.is_some() && patch == state.shown {
        return;
    }
    let files = rune_kit::diff::parse(&patch);
    state.shown = patch;
    let mode = if state.split {
        DiffMode::Split
    } else {
        DiffMode::Unified
    };
    match state.diff.as_mut() {
        Some(diff) => diff.set_files(files),
        None => {
            let mut diff = DiffState::new(files);
            diff.set_mode(mode);
            diff.set_wrap(state.wrap);
            state.diff = Some(diff);
        }
    }
    sync_annotations(s);
}

/// The diff's annotations: comments, the draft, and the latest Codex
/// review's findings on the lines they name.
fn sync_annotations(s: &mut State) {
    let findings = codex::findings(s);
    let Some(x) = side_mut(s) else { return };
    let state = &mut x.changes;
    let Some(diff) = state.diff.as_mut() else {
        return;
    };
    let mut notes: Vec<Annotation> = state
        .comments
        .iter()
        .map(|c| Annotation::new(c.range.file, c.range.end, format!("comment-{}", c.id)))
        .collect();
    for (ix, (path, f)) in findings.iter().enumerate() {
        if let Some(file) = diff.file_index(path) {
            notes.push(Annotation::new(
                file,
                LineRef::new(Side::New, f.end),
                format!("finding-{ix}"),
            ));
        }
    }
    if let Some(d) = &state.draft {
        notes.push(Annotation::new(d.range.file, d.range.end, "draft"));
    }
    diff.set_annotations(notes);
}

/// Record the working tree before a turn, for its card.
pub(super) fn checkpoint(s: &mut State) {
    if remote_repo::remote(s) {
        if side(s).is_some_and(|x| remote_repo::offered(x, Tab::Changes)) {
            remote_change(s, "checkpoint", ThreadGitAction::Checkpoint {});
        }
        return;
    }
    let Some(thread) = thread_id(s) else { return };
    let Some(repo) = side(s).and_then(|x| x.repo.clone()) else {
        return;
    };
    jobs::blocking(
        s,
        move || git::checkpoint(&repo),
        move |s, result, _| {
            let Some(x) = side_of(s, &thread) else { return };
            match result {
                Ok(cp) => {
                    x.changes.checkpoint = Some(cp);
                    x.changes.turn_stats = None;
                    x.changes.turn_patch.clear();
                }
                Err(e) => tracing::debug!(error = %e, "no turn checkpoint"),
            }
        },
    );
}

/// Another folder: a Codex workspace refusal was about the old one.
pub(super) fn folder_changed(x: &mut SideState) {
    x.changes.codex.mismatch = None;
}

/// Codex reported a new turn diff or review: the Codex scope and the findings
/// follow it. Area A calls this when the transcript's CLI diff or review
/// changes.
pub fn on_cli_report(s: &mut State) {
    let follow = side(s)
        .is_some_and(|x| x.changes.scope == Scope::Codex && x.changes.shown != codex::patch(s));
    if follow {
        apply(s);
    } else {
        sync_annotations(s);
    }
}

/// Run a git mutation off the UI thread, then refresh.
fn git_action(
    s: &mut State,
    label: &'static str,
    f: impl FnOnce(&std::path::Path) -> Result<Option<String>, String> + Send + 'static,
) {
    // Nothing on this Mac is mutated for a backend on another computer.
    if crate::remote::backend_is_remote(s) {
        return;
    }
    let Some(thread) = thread_id(s) else { return };
    let Some(x) = side_mut(s) else { return };
    let Some(repo) = x.repo.clone() else { return };
    if x.changes.busy.is_some() {
        return;
    }
    x.changes.busy = Some(label);
    x.changes.confirm = None;
    x.changes.note = None;
    jobs::blocking(
        s,
        move || f(&repo),
        move |s, result, tx| {
            // The answer to the person's own click: its note, error and
            // reshuffled rows move rather than snap.
            tx.animated();
            let Some(x) = side_of(s, &thread) else { return };
            x.changes.busy = None;
            match result {
                Ok(note) => show_note(s, &thread, note),
                Err(e) => x.changes.error = Some(e),
            }
            refresh(s);
            super::history::stale(s);
        },
    );
}

/// A git action's success `note` on `thread`'s Changes tab: it shows with
/// a check and goes on its own after [`NOTE_FOR`] (one timer, no loop),
/// unless a newer note took its place.
fn show_note(s: &mut State, thread: &str, note: Option<String>) {
    let Some(x) = side_of(s, thread) else { return };
    let at = Instant::now();
    x.changes.note_at = note.is_some().then_some(at);
    x.changes.note = note;
    if x.changes.note.is_none() {
        return;
    }
    let thread = thread.to_string();
    jobs::after(s, NOTE_FOR, move |s, tx| {
        let Some(x) = side_of(s, &thread) else { return };
        if x.changes.note_at == Some(at) {
            x.changes.note = None;
            x.changes.note_at = None;
            // The person's own confirmation leaving, as it came.
            tx.animated();
        }
    });
}

/// One git change: on the backend's machine when it is remote (`remote`),
/// else on this Mac (`local`). Same busy state and confirmations either way.
fn change(
    s: &mut State,
    label: &'static str,
    remote: ThreadGitAction,
    local: impl FnOnce(&std::path::Path) -> Result<Option<String>, String> + Send + 'static,
) {
    if remote_repo::remote(s) {
        remote_change(s, label, remote);
    } else {
        git_action(s, label, local);
    }
}

/// The first click arms a destructive action, the second runs it.
fn confirmed(s: &mut State, key: &str) -> bool {
    let Some(x) = side_mut(s) else { return false };
    if x.changes.confirm.as_deref() == Some(key) {
        x.changes.confirm = None;
        return true;
    }
    x.changes.confirm = Some(key.to_string());
    false
}

fn commit_now(s: &mut State, push: bool) {
    let Some(x) = side_mut(s) else { return };
    let message = x.changes.commit.text.trim().to_string();
    if message.is_empty() {
        x.changes.error = Some("Write a commit message first.".into());
        return;
    }
    x.changes.commit.clear();
    git_action(s, "commit", move |repo| {
        let sha = git::commit(repo, &message)?;
        if push {
            git::push(repo)?;
            return Ok(Some(format!("Committed {sha} and pushed.")));
        }
        Ok(Some(format!("Committed {sha}.")))
    });
}

fn set_scope(s: &mut State, scope: Scope) {
    if let Some(x) = side_mut(s) {
        x.changes.scope = scope;
        x.changes.comments.clear();
        x.changes.draft = None;
    }
    apply(s);
    sync_annotations(s);
}

/// The lines picked for a comment (or the latest comment's), new side only,
/// for the composer's `@` selection mention.
pub(super) fn selection(
    x: &SideState,
) -> Option<(std::path::PathBuf, zlo_client::mentions::LineRange)> {
    let state = &x.changes;
    let (range, path) = state
        .draft
        .as_ref()
        .map(|d| (&d.range, &d.path))
        .or_else(|| state.comments.last().map(|c| (&c.range, &c.path)))?;
    if range.start.side != Side::New || range.end.side != Side::New {
        return None;
    }
    let (a, b) = (range.start.line, range.end.line);
    let lines = zlo_client::mentions::LineRange::new(a.min(b), a.max(b))?;
    let repo = x.repo.as_ref()?;
    Some((repo.join(path), lines))
}

fn start_draft(s: &mut State, range: LineRange) {
    let Some(x) = side_mut(s) else { return };
    let path = x
        .changes
        .diff
        .as_ref()
        .and_then(|d| d.files().get(range.file))
        .map(|f| f.path().to_string())
        .unwrap_or_default();
    let mut input = TextEdit::new("");
    input.focused = true;
    x.changes.draft = Some(Draft { range, path, input });
    x.changes.fresh = Some(("draft".into(), Instant::now()));
    sync_annotations(s);
}

fn save_draft(s: &mut State) {
    let Some(x) = side_mut(s) else { return };
    let state = &mut x.changes;
    let Some(draft) = state.draft.take() else {
        return;
    };
    let text = draft.input.text.trim().to_string();
    if !text.is_empty() {
        state.next_comment += 1;
        state.fresh = Some((format!("comment-{}", state.next_comment), Instant::now()));
        state.comments.push(Comment {
            id: state.next_comment,
            range: draft.range,
            path: draft.path,
            text,
        });
    }
    sync_annotations(s);
}

/// All comments as one message in the composer, ready to send.
fn send_comments(s: &mut State) {
    let Some(x) = side_mut(s) else { return };
    if x.changes.comments.is_empty() {
        return;
    }
    let what = match x.changes.scope {
        Scope::Working => "uncommitted changes",
        Scope::Turn => "changes from your last turn",
        Scope::Codex => "changes Codex made in its last turn",
    };
    let folder = x.repo.as_deref().map(short_path).unwrap_or_default();
    let mut text = format!("Review comments on the {what} in {folder}:\n");
    for (ix, c) in x.changes.comments.iter().enumerate() {
        let side = match c.range.end.side {
            Side::Old => "old",
            Side::New => "new",
        };
        let lines = if c.range.start.line == c.range.end.line {
            format!("line {}", c.range.end.line)
        } else {
            format!("lines {}-{}", c.range.start.line, c.range.end.line)
        };
        text.push_str(&format!(
            "\n{}. {} {lines} ({side}): {}",
            ix + 1,
            c.path,
            c.text
        ));
    }
    x.changes.comments.clear();
    sync_annotations(s);
    // Inserted at the cursor, so file cards already in the draft stay.
    let gap = if bridge::composer_empty(s) {
        ""
    } else {
        "\n\n"
    };
    bridge::composer_insert(s, &format!("{gap}{text}"));
}

fn diff_of(s: &State) -> &DiffState {
    side(s)
        .and_then(|x| x.changes.diff.as_ref())
        .unwrap_or_else(|| ui::empty_diff())
}

fn diff_of_mut(s: &mut State) -> &mut DiffState {
    match side_mut(s).and_then(|x| x.changes.diff.as_mut()) {
        Some(d) => d,
        None => ui::spare_diff(),
    }
}

/// Scroll the diff to `path`'s file.
fn jump(s: &mut State, path: &str, tx: &mut Tx) {
    if let Some(diff) = side_mut(s).and_then(|x| x.changes.diff.as_mut())
        && let Some(file) = diff.file_index(path)
    {
        diff.scroll_to_file(file, tx);
    }
}

pub(super) fn view(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let Some(x) = side(s) else {
        return ui::loading(k);
    };
    let remote = remote_repo::remote(s);
    if remote && !x.changes.loaded {
        return ui::loading(k);
    }
    if x.repo.is_none() {
        if remote {
            let why = x.changes.error.clone().unwrap_or_else(|| {
                "This conversation has no git repository on its computer.".into()
            });
            return ui::empty_card(s, &icons::FILE_DIFF, "No git repository", why, None);
        }
        let pick = ui::outline("Choose another folder…")
            .icon(&icons::FOLDER_PLUS)
            .on_press(|_: &mut State, tx: &mut rune::Tx| super::pick_project_folder(tx))
            .build(k)
            .key("changes-pick-folder");
        return ui::empty_card(
            s,
            &icons::FILE_DIFF,
            "Not a git repository",
            "This folder isn't tracked by git, so there are no diffs to review here.",
            Some(pick),
        );
    }
    let state = &x.changes;
    if !state.loaded {
        return ui::loading(k);
    }
    let busy = state.busy;
    let scope = state.scope;

    // Branch strip.
    let b = &state.branch;
    let sync = match (b.ahead, b.behind) {
        (0, 0) => None,
        (a, 0) => Some(format!("↑{a}")),
        (0, d) => Some(format!("↓{d}")),
        (a, d) => Some(format!("↑{a} ↓{d}")),
    };
    let mut toolbar = row()
        .w_full()
        .px(8.)
        .gap(4.)
        .items_center()
        .child(icon(&icons::GIT_BRANCH, 12.).color(p.text_faint))
        .child(
            ui::line(b.name.clone(), xs(), p.text_muted)
                .shrink()
                .min_w(0.),
        );
    if let Some(sync) = sync {
        toolbar = toolbar.child(ui::line(sync, xs(), p.accent));
    }
    toolbar = toolbar
        .child(ui::grow())
        .child(
            ui::busy(ui::btn("Pull"), busy == Some("pull"))
                .help(match &b.upstream {
                    Some(up) => format!("Pull: bring in new commits from {up}"),
                    None => "Pull: this branch has no upstream to pull from yet".into(),
                })
                .disabled(busy.is_some() || b.upstream.is_none() || remote)
                .on_press(pull)
                .build(k)
                .key("changes-pull"),
        )
        .child(
            ui::busy(ui::btn("Push").icon(&icons::UPLOAD), busy == Some("push"))
                .help(match &b.upstream {
                    Some(up) => format!("Push: send your commits to {up}"),
                    None => "Push: publish this branch to the remote".into(),
                })
                .disabled(busy.is_some() || remote)
                .on_press(push)
                .build(k)
                .key("changes-push"),
        )
        .child(ui::selected(
            s,
            ui::ibtn(&icons::GIT_COMPARE, "Side-by-side diff")
                .on_press(|s: &mut State| {
                    if let Some(x) = side_mut(s) {
                        x.changes.split = !x.changes.split;
                        let mode = if x.changes.split {
                            DiffMode::Split
                        } else {
                            DiffMode::Unified
                        };
                        if let Some(diff) = x.changes.diff.as_mut() {
                            diff.set_mode(mode);
                        }
                    }
                })
                .build(k)
                .key("changes-split"),
            state.split,
        ))
        .child(ui::selected(
            s,
            ui::ibtn(&icons::REPLACE, "Wrap long lines")
                .on_press(|s: &mut State| {
                    if let Some(x) = side_mut(s) {
                        x.changes.wrap = !x.changes.wrap;
                        let wrap = x.changes.wrap;
                        if let Some(diff) = x.changes.diff.as_mut() {
                            diff.set_wrap(wrap);
                        }
                    }
                })
                .build(k)
                .key("changes-wrap"),
            state.wrap,
        ))
        .child(super::busy::refresh(
            k,
            "changes-refresh",
            "Refresh: re-read the working tree",
            state.loading,
            refresh,
        ));

    let mut col = ui::fill_col().child(toolbar);

    // The last turn's card.
    if let Some((files, add, del)) = state.turn_stats.filter(|s| s.0 > 0) {
        col = col.child(turn_card(s, k, state, files, add, del));
    }
    if bridge::thread_runtime(s) == Some("codex") {
        col = col.child(codex::card(s, k));
    }
    // Keyed, so they fade in and out without shifting their neighbours'
    // identities.
    if let Some(note) = state.note.clone() {
        col = col.child(
            row()
                .key("changes-note")
                .px(12.)
                .pt(4.)
                .gap(6.)
                .items_center()
                .transition(motion::reveal())
                .child(
                    icon(&icons::CHECK, 12.)
                        .key("changes-note-check")
                        .color(p.success)
                        .transition(motion::glyph_pop()),
                )
                .child(ui::line(note, xs(), p.success).grow(1.).min_w(0.)),
        );
    }
    if let Some(e) = state.error.clone() {
        col = col.child(ui::error_line(s, e).key("changes-error"));
    }
    if remote {
        col = col.child(
            ui::line(
                format!(
                    "Commit, push and pull run on {THIS_COMPUTER} only; {} is changed in place.",
                    crate::remote::computer_label(s)
                ),
                xs(),
                p.text_faint,
            )
            .px(12.)
            .pt(4.),
        );
    }

    // A clean working tree has nothing to commit or diff: one card says so
    // and where the branch stands, instead of an idle commit box over an
    // empty pane.
    let diff_empty = state.diff.as_ref().is_none_or(|d| d.files().is_empty());
    if scope == Scope::Working
        && state.changes.is_empty()
        && state.diff.is_some()
        && diff_empty
        && state.comments.is_empty()
    {
        return col.child(clean_card(s, b));
    }

    // Commit box and file list (working tree only).
    if scope == Scope::Working {
        let staged = state.changes.iter().any(git::Change::staged);
        let has = !state.changes.is_empty();
        col = col.child(
            col_box()
                .child(
                    TextInput::new(&state.commit)
                        .width(None)
                        .placeholder("Commit message")
                        .label("Commit message")
                        .on_edit(|s: &mut State| &mut side_total(s).changes.commit)
                        .on_submit(|s: &mut State, _| commit_now(s, false))
                        .build(k)
                        .key("changes-commit-message"),
                )
                .child(
                    row()
                        .gap(4.)
                        .child(
                            ui::busy(
                                ui::primary(if staged {
                                    "Commit staged"
                                } else {
                                    "Commit all"
                                })
                                .icon(&icons::CHECK),
                                busy == Some("commit"),
                            )
                            .disabled(busy.is_some() || !has || remote)
                            .on_press(|s: &mut State| commit_now(s, false))
                            .build(k)
                            .key("changes-commit"),
                        )
                        .child(
                            ui::outline("Commit & push")
                                .disabled(busy.is_some() || !has || remote)
                                .on_press(|s: &mut State| commit_now(s, true))
                                .build(k)
                                .key("changes-commit-push"),
                        ),
                ),
        );
        col = col.child(list::view(s, k, state));
    }

    // The diff.
    let body = match &state.diff {
        Some(_) if diff_empty => ui::empty(
            s,
            match scope {
                Scope::Working => "No uncommitted changes.",
                Scope::Turn => "The last turn changed nothing.",
                Scope::Codex => "Codex has not reported a diff for this turn.",
            },
        ),
        Some(_) => diff_view(s, k),
        None => ui::loading(k),
    };
    col = col
        .child(el().w_full().h(1.).mt(8.).fill(p.border))
        .child(ui::fill_col().child(body));

    // Comments waiting to be sent.
    let count = state.comments.len();
    if count > 0 {
        col = col.child(
            col_keyed("changes-comments")
                .transition(motion::reveal())
                .child(el().w_full().h(1.).fill(p.border))
                .child(comments_bar(s, k, count)),
        );
    }
    col
}

/// The clean working tree's card: nothing to commit, and how the branch
/// stands against its upstream.
fn clean_card(s: &State, b: &git::Branch) -> El {
    let plural = |n: u32| if n == 1 { "" } else { "s" };
    let why = match (&b.upstream, b.ahead, b.behind) {
        (None, _, _) => format!(
            "Nothing to commit. {} has no upstream yet; Push publishes it.",
            b.name
        ),
        (Some(up), 0, 0) => format!("Nothing to commit. {} is up to date with {up}.", b.name),
        (Some(up), a, 0) => format!(
            "Nothing to commit. {a} commit{} waiting to push to {up}.",
            plural(a)
        ),
        (Some(up), 0, d) => format!(
            "Nothing to commit. {d} new commit{} to pull from {up}.",
            plural(d)
        ),
        (Some(up), a, d) => format!(
            "Nothing to commit. {a} commit{} to push and {d} to pull from {up}.",
            plural(a)
        ),
    };
    ui::empty_card(s, &icons::CHECK, "Working tree clean", why, None).key("changes-clean")
}

/// The bar of comments waiting to be sent: how many, Clear, Add to message.
fn comments_bar(s: &State, k: &Kit, count: usize) -> El {
    let p = &s.palette;
    row()
        .w_full()
        .px(8.)
        .py(6.)
        .gap(4.)
        .items_center()
        .child(icon(&icons::MESSAGE_SQUARE_PLUS, 12.).color(p.accent))
        .child(
            ui::line(
                format!("{count} comment{}", if count == 1 { "" } else { "s" }),
                xs(),
                p.text,
            )
            .grow(1.),
        )
        .child(
            ui::btn("Clear")
                .on_press(|s: &mut State| {
                    if let Some(x) = side_mut(s) {
                        x.changes.comments.clear();
                    }
                    sync_annotations(s);
                })
                .build(k)
                .key("comments-clear"),
        )
        .child(
            ui::primary("Add to message")
                .on_press(send_comments)
                .build(k)
                .key("comments-send"),
        )
}

fn col_keyed(key: &str) -> El {
    col().key(key.to_string()).w_full()
}

fn col_box() -> El {
    col().w_full().px(8.).pt(8.).gap(4.)
}

fn turn_card(s: &State, k: &Kit, state: &ChangesState, files: usize, add: usize, del: usize) -> El {
    let p = &s.palette;
    let scope = state.scope;
    let undo_armed = state.confirm.as_deref() == Some("undo-turn");
    col()
        .key("changes-turn-card")
        .mx(8.)
        .mt(4.)
        .padding(8.)
        .gap(6.)
        .radius(8.)
        .fill(p.accent_wash)
        .border(1., p.accent.alpha(0.4))
        .child(
            row()
                .gap(8.)
                .items_center()
                .child(icon(&icons::SPARKLES, 12.).color(p.accent))
                .child(
                    ui::line(
                        format!(
                            "Last turn changed {files} file{}",
                            if files == 1 { "" } else { "s" }
                        ),
                        xs_med(),
                        p.text,
                    )
                    .grow(1.),
                )
                // The counts roll as a new turn or a refresh changes them.
                .child(
                    RollingText::new("changes-turn-add", format!("+{add}"))
                        .value(add as f64)
                        .font(xs())
                        .color(p.success)
                        .build(k),
                )
                .child(
                    RollingText::new("changes-turn-del", format!("−{del}"))
                        .value(del as f64)
                        .font(xs())
                        .color(p.danger)
                        .build(k),
                ),
        )
        .child(
            row()
                .gap(4.)
                .child(
                    ui::outline(if scope == Scope::Turn {
                        "Show all changes"
                    } else {
                        "Review"
                    })
                    .on_press(move |s: &mut State| {
                        set_scope(
                            s,
                            if scope == Scope::Turn {
                                Scope::Working
                            } else {
                                Scope::Turn
                            },
                        )
                    })
                    .build(k)
                    .key("turn-review"),
                )
                .child(
                    ui::btn("Keep")
                        .help("Accept these changes and dismiss the card")
                        .on_press(|s: &mut State| {
                            if remote_repo::remote(s) {
                                remote_change(s, "keep", ThreadGitAction::KeepTurn {});
                            }
                            let Some(x) = side_mut(s) else { return };
                            x.changes.checkpoint = None;
                            x.changes.turn_stats = None;
                            x.changes.turn_patch.clear();
                            if x.changes.scope == Scope::Turn {
                                set_scope(s, Scope::Working);
                            }
                        })
                        .build(k)
                        .key("turn-keep"),
                )
                .child(
                    ui::btn(if undo_armed {
                        "Undo? Click again"
                    } else {
                        "Undo"
                    })
                    .icon(&icons::UNDO_2)
                    .variant(if undo_armed {
                        ButtonVariant::Danger
                    } else {
                        ButtonVariant::Ghost
                    })
                    .disabled(state.busy.is_some())
                    .help("Put every file this turn touched back as it was")
                    .on_press(|s: &mut State| {
                        if !confirmed(s, "undo-turn") {
                            return;
                        }
                        if remote_repo::remote(s) {
                            if let Some(x) = side_mut(s) {
                                x.changes.scope = Scope::Working;
                            }
                            remote_change(s, "undo", ThreadGitAction::UndoTurn {});
                            return;
                        }
                        let Some(x) = side_mut(s) else { return };
                        let Some(cp) = x.changes.checkpoint.clone() else {
                            return;
                        };
                        x.changes.scope = Scope::Working;
                        git_action(s, "undo", move |repo| {
                            let n = git::undo_turn(repo, &cp)?;
                            Ok(Some(format!(
                                "Restored {n} file{}.",
                                if n == 1 { "" } else { "s" }
                            )))
                        });
                    })
                    .build(k)
                    .key("turn-undo")
                    // Arming widens it to "Undo? Click again": it grows
                    // rather than jumps.
                    .motion(motion::slide()),
                ),
        )
}

/// The viewer with comment annotations and a header button to open a file.
fn diff_view(s: &State, k: &Kit) -> El {
    let k2 = k.clone();
    let k3 = k.clone();
    DiffView::new(diff_of, diff_of_mut)
        .key("changes-diff")
        .syntax_theme(crate::design::syntax_theme(&s.palette, k))
        .on_comment(|s: &mut State, range, _| start_draft(s, range))
        .annotation(move |s: &State, a: &Annotation| notes::annotation(s, &k2, a))
        .header_actions(move |s: &State, file| {
            let path = side(s)
                .and_then(|x| {
                    Some((
                        x.repo.clone()?,
                        x.changes
                            .diff
                            .as_ref()?
                            .files()
                            .get(file)?
                            .path()
                            .to_string(),
                    ))
                })
                .map(|(repo, rel)| repo.join(rel));
            ui::ibtn(&icons::FILE, "Show the whole file")
                .on_press(move |s: &mut State| {
                    let Some(path) = path.clone() else { return };
                    super::show(s, Tab::Files);
                    super::project::open(s, path);
                })
                .build(&k3)
                .key(format!("diff-open-{file}"))
        })
        .build(s, k)
}

pub(super) use notes::{fixture, fixture_comment};

/// What a remote refresh brought back.
struct RemoteLoaded {
    status: GitStatusView,
    working: Result<String, String>,
    turn: Option<Result<String, String>>,
}

/// [`refresh`] on the backend's machine: status, then the working diff and
/// (when the backend holds a checkpoint) the last turn's.
fn remote_refresh(s: &mut State) {
    let Some(thread) = thread_id(s) else { return };
    let Some(x) = side_mut(s) else { return };
    if !remote_repo::offered(x, Tab::Changes) {
        return;
    }
    if x.changes.loading {
        x.changes.stale = true;
        return;
    }
    x.changes.loading = true;
    let asked = thread.clone();
    jobs::run(
        s,
        "changes",
        move |c| async move {
            let status = c.thread_git_status(&asked).await?;
            let working = c
                .thread_git_diff(&asked, GitDiffScope::Working, None)
                .await
                .map(|p| p.patch)
                .map_err(|e| e.to_string());
            let turn = if status.checkpoint {
                Some(
                    c.thread_git_diff(&asked, GitDiffScope::Turn, None)
                        .await
                        .map(|p| p.patch)
                        .map_err(|e| e.to_string()),
                )
            } else {
                None
            };
            Ok(RemoteLoaded {
                status,
                working,
                turn,
            })
        },
        move |s, result, _| remote_landed(s, &thread, result),
    );
}

/// Land a remote refresh like a local one. An older backend switches the
/// tab back to its "not available" line.
fn remote_landed(
    s: &mut State,
    thread: &str,
    result: Result<RemoteLoaded, zlo_client::ClientError>,
) {
    let Some(x) = side_of(s, thread) else { return };
    x.changes.loading = false;
    let loaded = match result {
        Ok(loaded) => loaded,
        Err(e) => {
            if !remote_repo::note(x, false, Err(&e)) {
                x.changes.loaded = true;
                x.changes.error = Some(e.to_string());
            }
            return;
        }
    };
    remote_repo::note(x, false, Ok(()));
    remote_repo::adopt_root(x, &loaded.status.repo_root);
    x.remote_repo.checkpoint = loaded.status.checkpoint;
    let branch = remote_repo::branch(loaded.status.branch);
    // The composer's place line shows the live branch, as for a local repo.
    x.head = Some(branch.name.clone());
    let state = &mut x.changes;
    state.loaded = true;
    state.branch = branch;
    state.changes = loaded
        .status
        .changes
        .into_iter()
        .map(remote_repo::change)
        .collect();
    match loaded.working {
        Ok(patch) => {
            state.error = None;
            state.set_working(patch);
        }
        Err(e) => state.error = Some(e),
    }
    match loaded.turn {
        Some(Ok(patch)) => {
            state.turn_stats = Some(stats(&rune_kit::diff::parse(&patch)));
            state.turn_patch = patch;
        }
        Some(Err(e)) => {
            tracing::debug!(error = %e, "remote turn diff failed");
            state.turn_stats = None;
        }
        None => state.turn_stats = None,
    }
    if state.scope == Scope::Turn && !state.has_turn() {
        state.scope = Scope::Working;
    }
    let stale = std::mem::take(&mut state.stale);
    apply(s);
    if stale {
        refresh(s);
    }
}

/// [`git_action`] on the backend's machine; its answer carries the status
/// read back after the change, then the diffs are reloaded.
fn remote_change(s: &mut State, label: &'static str, action: ThreadGitAction) {
    let Some(thread) = thread_id(s) else { return };
    let Some(x) = side_mut(s) else { return };
    if x.changes.busy.is_some() {
        return;
    }
    x.changes.busy = Some(label);
    x.changes.confirm = None;
    x.changes.note = None;
    let asked = thread.clone();
    jobs::run(
        s,
        "changes",
        move |c| async move { c.thread_git_change(&asked, &action).await },
        move |s, result, tx| {
            // As `git_action`: the person's own change lands with motion.
            tx.animated();
            let Some(x) = side_of(s, &thread) else { return };
            x.changes.busy = None;
            match result {
                Ok(done) => {
                    let note = done.note;
                    x.remote_repo.checkpoint = done.status.checkpoint;
                    x.changes.branch = remote_repo::branch(done.status.branch);
                    x.changes.changes = done
                        .status
                        .changes
                        .into_iter()
                        .map(remote_repo::change)
                        .collect();
                    show_note(s, &thread, note);
                }
                Err(e) => {
                    if remote_repo::note(x, false, Err(&e)) {
                        return;
                    }
                    x.changes.error = Some(e.to_string());
                }
            }
            refresh(s);
            super::history::stale(s);
        },
    );
}

#[cfg(test)]
mod remote_tests {
    use super::*;
    use zlo_client::repo_calls::{GitBranch, GitChange};

    fn remote_state() -> State {
        let mut s = crate::chat::fixtures::test_state();
        s.chat = Some(crate::chat::ChatState::new("t1".into()));
        s.onboarding.computer =
            crate::onboarding::gateway::Computer::remote("env-studio", "Studio");
        s
    }

    /// A remote refresh lands the backend's status and diff in the same
    /// state the local path fills, with the backend's repository root.
    #[test]
    fn a_remote_refresh_fills_the_tab_from_the_backend() {
        let mut s = remote_state();
        let status = GitStatusView {
            repo_root: "/srv/app".into(),
            branch: GitBranch {
                name: "main".into(),
                upstream: None,
                ahead: 2,
                behind: 0,
            },
            changes: vec![GitChange {
                path: "a.rs".into(),
                from: None,
                index: ' ',
                worktree: 'M',
            }],
            truncated: false,
            checkpoint: true,
        };
        let patch = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-a\n+b\n";
        remote_landed(
            &mut s,
            "t1",
            Ok(RemoteLoaded {
                status,
                working: Ok(patch.into()),
                turn: Some(Ok(patch.into())),
            }),
        );
        let x = side(&s).unwrap();
        assert_eq!(x.repo.as_deref(), Some(std::path::Path::new("/srv/app")));
        assert!(x.changes.loaded);
        assert_eq!(x.changes.branch.ahead, 2);
        assert_eq!(x.changes.changes[0].path, "a.rs");
        assert!(x.changes.changes[0].unstaged());
        assert_eq!(x.changes.working_patch, patch);
        assert!(
            x.changes.has_turn(),
            "the backend's checkpoint drives the turn card"
        );
        assert!(remote_repo::offered(x, Tab::Changes));
    }

    /// An older backend (no git route) puts the tab back to its
    /// "not available on Studio" line; a real failure is shown instead.
    #[test]
    fn an_older_backend_falls_back_to_the_unavailable_line() {
        let mut s = remote_state();
        let old = zlo_client::ClientError::Api {
            status: 404,
            message: "Not found".into(),
            body: Box::default(),
        };
        remote_landed(&mut s, "t1", Err(old));
        let x = side(&s).unwrap();
        assert!(!remote_repo::offered(x, Tab::Changes));
        assert!(!remote_repo::offered(x, Tab::History));
        assert!(x.changes.error.is_none());

        let mut s = remote_state();
        let refused = zlo_client::ClientError::Refused {
            code: "not_a_git_repository".into(),
            message: "This thread's folder is not a git repository.".into(),
        };
        remote_landed(&mut s, "t1", Err(refused));
        let x = side(&s).unwrap();
        assert!(remote_repo::offered(x, Tab::Changes));
        assert!(x.changes.loaded);
        assert_eq!(
            x.changes.error.as_deref(),
            Some("This thread's folder is not a git repository.")
        );
    }

    /// While remote, a refresh never runs local git: it goes to the backend
    /// (no folder on this Mac is needed), and not at all once unsupported.
    #[test]
    fn remote_refresh_asks_the_backend_not_this_mac() {
        let mut s = remote_state();
        assert!(side(&s).unwrap().repo.is_none());
        refresh(&mut s);
        assert!(
            side(&s).unwrap().changes.loading,
            "a backend request is out"
        );
        let mut s = remote_state();
        side_mut(&mut s).unwrap().remote_repo.git = remote_repo::Support::No;
        refresh(&mut s);
        assert!(!side(&s).unwrap().changes.loading);
    }
}
