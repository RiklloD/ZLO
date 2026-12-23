//! The transcript as the list shows it: t3code's timeline. A turn is its
//! prompt, then the agent's words and its work in arrival order, then the
//! answer. Activity (reasoning, tool calls, skills, settled approvals)
//! between the words folds into one line per group: a single step's own
//! line, or the group's summary ("Ran 3 commands and edited 2 files"),
//! opening to the steps. A run's task list ("Tasks 4/6 · …") is its own
//! line between the groups, opening to every step. While a run is live,
//! "Working for …" sits under its prompt, the trailing group's line follows
//! the newest step and a "Thinking" line ("Writing" under words that are
//! still growing) closes the turn otherwise. Once the run settles,
//! everything before the answer folds under "Worked for …" (the work after
//! a steer under "Continued for …"). Sizes are at a 16 px base that the
//! font-size setting scales ([`ui`]).

use std::borrow::Borrow;
use std::collections::HashMap;
use std::rc::Rc;

use ironclaw_host_api::agent_plan::AgentPlan;
use rune::{El, Icon, TextStyle, Transition, col, el, row, text};
use rune_kit::{Kit, RollingText};
use zlo_client::GateDecision;
use zlo_client::transcript::{CliBody, GateState, QuestionState, Row, ToolStatus};

use crate::icons;
use crate::state::State;

/// Zeron's spacing ladder.
pub const SPACE_SM: f32 = 8.;
pub const SPACE_MD: f32 = 12.;
pub const SPACE_LG: f32 = 16.;

/// A work line's height (t3code's `min-h-6`).
const TREE_ROW_HEIGHT: f32 = 24.;

#[path = "flow/commentary.rs"]
pub(crate) mod commentary;
#[path = "flow/timeline.rs"]
mod timeline;
/// The icon's column at the head of a work line.
const ICON_COLUMN: f32 = 20.;
const ICON_SIZE: f32 = 14.;
const TEXT_GAP: f32 = 6.;
const LABEL_SIZE: f32 = 13.;
const LABEL_LINE: f32 = 20.;
/// Lines of a command's output tail a row shows.
const OUTPUT_LINES: usize = 14;

/// A size designed at Zeron's 16 px baseline, scaled by the font-size
/// setting (Appearance → Font size; 0 is the default 16).
pub fn ui(s: &State, px_at_16: f32) -> f32 {
    let base = if s.prefs.ui_font_size > 0. {
        s.prefs.ui_font_size
    } else {
        16.
    };
    px_at_16 * base / 16.
}

/// Text at `size` (at 16 px) on a `line` line, both scaled.
pub fn type_at(s: &State, size: f32, line: f32, weight: f32) -> TextStyle {
    TextStyle::new(ui(s, size), weight).lh(ui(s, line))
}

/// Reading text (a reply's prose) at `size` on a `line` line. Night themes
/// open it up: light text on a dark ground looks bolder and tighter than it
/// is (irradiation), so it gets a little more leading and letter spacing,
/// which keeps long reads from blurring together late at night.
pub fn reading_type(s: &State, size: f32, line: f32) -> TextStyle {
    let mut style = type_at(s, size, line, 400.);
    if s.palette.night {
        style = style.lh(ui(s, line + 2.5));
        style.tracking += ui(s, size) * 0.012;
    }
    style
}

/// An entering row's motion: it rises `y` points while it fades in.
pub fn rise(y: f32) -> Transition {
    let mut t = Transition::offset(0., y);
    t.insertion.opacity = 0.;
    t.removal.opacity = 0.;
    t
}

#[derive(Clone, PartialEq)]
pub enum Item {
    /// Shared with `ChatState::rows`: a fold clones the pointer, not the row.
    Row(Rc<Row>),
    /// Consecutive activity rows, keyed by the first one: one line, a tool
    /// call's own or the group's summary, that opens to the steps
    /// (t3code's work row and tool-group toggle).
    Activity {
        key: String,
        rows: Rc<Vec<Rc<Row>>>,
        /// The live turn's trailing group: its line follows the newest step.
        live: bool,
    },
    /// The live turn's line under its prompt: "Working for 1m 3s"
    /// (t3code's working row), or that it waits on the person: `waits`, while
    /// a question or an approval of the turn is open.
    Working {
        waits: bool,
    },
    /// A settled turn's work, or the work after one of its steers, folded
    /// under one line: "Worked for 31m 12s" (t3code's turn fold). The
    /// answer stays below it. `hidden` lists the rows it holds while shut,
    /// so a search hit inside can open it.
    TurnFold {
        key: String,
        label: String,
        open: bool,
        hidden: Vec<String>,
    },
    Pending {
        stopping: bool,
        /// The words over it are still being written.
        writing: bool,
    },
    /// Live subagents, the goal and queued turns, after the newest content.
    Tail,
    Reserve,
}

impl Item {
    /// The row this item draws, when it is a plain row.
    pub fn row(&self) -> Option<&Row> {
        match self {
            Item::Row(row) => Some(row),
            _ => None,
        }
    }

    /// Whether two items draw the same thing, comparing rows by pointer:
    /// after the fold, an unchanged row is the very `Rc` it was before, so
    /// telling a new item list from the last one costs no text compares.
    pub fn same(&self, other: &Item) -> bool {
        match (self, other) {
            (Item::Row(a), Item::Row(b)) => Rc::ptr_eq(a, b),
            (
                Item::Activity { key, rows, live },
                Item::Activity {
                    key: k2,
                    rows: r2,
                    live: l2,
                },
            ) => {
                key == k2
                    && live == l2
                    && (Rc::ptr_eq(rows, r2) || super::pace::same_rows(rows, r2))
            }
            (a, b) => a == b,
        }
    }

    pub fn key(&self) -> &str {
        match self {
            Item::Row(row) => row.key(),
            Item::Activity { key, .. } | Item::TurnFold { key, .. } => key,
            Item::Working { .. } => "\u{0}working",
            Item::Pending { .. } => "\u{0}pending",
            Item::Tail => "\u{0}tail",
            Item::Reserve => "\u{0}reserve",
        }
    }
}

/// Rows that fold into a group. A settled approval is part of the work it
/// unblocked; an open one stays a card, because it waits on the person. A
/// task list is never summed into a group: it breaks it and stands as its
/// own line ([`render_tasks`]).
fn is_activity(row: &Row) -> bool {
    matches!(
        row,
        Row::Thinking { .. }
            | Row::Tool { .. }
            | Row::Skills { .. }
            | Row::WorkSummary { .. }
            | Row::Gate {
                state: GateState::Closed(_),
                ..
            }
            | Row::Question {
                state: QuestionState::Closed(_),
                ..
            }
    )
}

/// A person's message that starts a turn (a steer joins the turn it steers).
fn is_prompt(item: &Item) -> bool {
    matches!(item.row(), Some(Row::User { steer: None, .. }))
}

/// Whether two item lists draw the same, rows compared by pointer
/// ([`Item::same`]).
pub fn same_items(a: &[Item], b: &[Item]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.same(y))
}

/// A row the fold can share: an `Rc` it clones, or (in tests and fixtures)
/// a plain row it wraps once.
pub trait FoldRow: Borrow<Row> {
    fn shared(&self) -> Rc<Row>;
}

impl FoldRow for Rc<Row> {
    fn shared(&self) -> Rc<Row> {
        Rc::clone(self)
    }
}

impl FoldRow for Row {
    fn shared(&self) -> Rc<Row> {
        Rc::new(self.clone())
    }
}

/// What a fold reads besides the rows.
#[derive(Clone, Copy)]
pub struct Folding<'a> {
    /// Each settled prompt's worked time (`Transcript::turn_spans`).
    pub spans: &'a HashMap<String, i64>,
    /// The folds and groups the reader opened or shut.
    pub toggles: &'a HashMap<String, bool>,
    /// The running turn's prompt is among the rows
    /// (`Transcript::shows_running_prompt`): false while a run started
    /// elsewhere waits for its prompt, so the newest prompt shown is not
    /// taken for the live turn's.
    pub prompt_shown: bool,
}

/// Fold `rows` into list items, t3code's timeline: each turn is its
/// prompt, the agent's words and tool groups in arrival order, and the
/// answer. `live` marks a run in flight: its turn gets the working line
/// under the prompt and its trailing group follows the newest step. A
/// settled turn folds everything before its answer under "Worked for …",
/// shut unless the reader opened it.
pub fn fold<R: FoldRow>(
    rows: &[R],
    live: bool,
    stopping: bool,
    tail: bool,
    reserve: bool,
    ctx: &Folding,
) -> Vec<Item> {
    // A model that re-announces its plan before every call says it once.
    let rows = commentary::collapse(rows);
    let mut grouped: Vec<Item> = Vec::with_capacity(rows.len() + 2);
    for row in rows {
        let plain: &Row = (*row).borrow();
        if is_activity(plain) {
            // Still building: the group's `Rc` is unshared, so this pushes
            // in place.
            if let Some(Item::Activity { rows, .. }) = grouped.last_mut() {
                Rc::make_mut(rows).push(row.shared());
                continue;
            }
            grouped.push(Item::Activity {
                key: format!("act-{}", plain.key()),
                rows: Rc::new(vec![row.shared()]),
                live: false,
            });
        } else {
            grouped.push(Item::Row(row.shared()));
        }
    }
    // A call that waits for a yes has not run, and its card shows it.
    for ix in 1..grouped.len() {
        let asked = matches!(
            grouped[ix].row(),
            Some(Row::Gate {
                state: GateState::Open,
                ..
            })
        );
        if asked && let Item::Activity { rows, .. } = &mut grouped[ix - 1] {
            Rc::make_mut(rows).retain(|row| {
                !matches!(
                    **row,
                    Row::Tool {
                        status: ToolStatus::Running,
                        ..
                    }
                )
            });
        }
    }
    // A run restating its status, with no step beside it, has nothing to say:
    // it drew as an icon with no words. The live turn reads "Thinking".
    grouped.retain(|item| {
        let Item::Activity { rows, .. } = item else {
            return true;
        };
        !rows.iter().all(|r| matches!(**r, Row::WorkSummary { .. }))
    });
    if live && let Some(Item::Activity { live, .. }) = grouped.last_mut() {
        *live = true;
    }
    let working = (live || stopping).then(|| !stopping && grouped.iter().any(waits));
    let mut items = fold_turns(grouped, working, ctx);
    // The delegated-result marker only tells the fold where a turn's
    // subagents end: the results read on the subagent rows.
    items.retain(|i| !matches!(i.row(), Some(Row::Delegated { .. })));
    // The thinking line closes the live turn, unless its trailing group
    // already shows the step at work, or an open card says what it waits for.
    let shown =
        working == Some(true) || matches!(items.last(), Some(Item::Activity { live: true, .. }));
    if stopping || (live && !shown) {
        let last = items.last().and_then(Item::row);
        let writing = matches!(last, Some(Row::Assistant { streaming, .. }) if *streaming);
        items.push(Item::Pending { stopping, writing });
    }
    if tail {
        items.push(Item::Tail);
    }
    if reserve {
        items.push(Item::Reserve);
    }
    items
}

/// Whether `item` is a card the run cannot go on without.
fn waits(item: &Item) -> bool {
    matches!(
        item.row(),
        Some(
            Row::Question {
                state: QuestionState::Open,
                ..
            } | Row::Gate {
                state: GateState::Open,
                ..
            }
        )
    )
}

/// Split `items` into turns at each prompt: the live (newest) turn gets its
/// working line, every settled turn folds its work. A run whose prompt has
/// not loaded yet gets its working line at the end. `working`: a run is in
/// flight, and whether it waits on the person.
fn fold_turns(items: Vec<Item>, working: Option<bool>, ctx: &Folding) -> Vec<Item> {
    let starts: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(ix, item)| is_prompt(item).then_some(ix))
        .collect();
    let Some(&first) = starts.first() else {
        let mut items = items;
        items.extend(working.map(|waits| Item::Working { waits }));
        return items;
    };
    let mut out = Vec::with_capacity(items.len() + starts.len() + 1);
    out.extend_from_slice(&items[..first]);
    for (n, &start) in starts.iter().enumerate() {
        let end = starts.get(n + 1).copied().unwrap_or(items.len());
        let prompt = &items[start];
        out.push(prompt.clone());
        let body = &items[start + 1..end];
        if let Some(waits) = working.filter(|_| ctx.prompt_shown && n + 1 == starts.len()) {
            out.push(Item::Working { waits });
            out.extend_from_slice(body);
        } else {
            fold_turn(prompt.key(), body, ctx.spans, ctx.toggles, &mut out);
        }
    }
    if !ctx.prompt_shown {
        out.extend(working.map(|waits| Item::Working { waits }));
    }
    out
}

/// One settled turn after its prompt. Its answer is its last reply; the
/// words and work before it fold, and so does finished work after it. The
/// work after each steer folds on its own, under "Continued for …", so the
/// steer stays between the work it split. A run that failed or was stopped
/// keeps everything in view, as do open cards and dividers.
fn fold_turn(
    prompt_key: &str,
    body: &[Item],
    spans: &HashMap<String, i64>,
    toggles: &HashMap<String, bool>,
    out: &mut Vec<Item>,
) {
    if body
        .iter()
        .any(|i| matches!(i.row(), Some(Row::RunNotice { .. })))
    {
        out.extend_from_slice(body);
        return;
    }
    // A turn with no answer row (every reply flagged commentary, or the
    // run ended on a call) keeps its last words in view as the answer.
    let answer = body
        .iter()
        .rposition(|i| matches!(i.row(), Some(Row::Assistant { .. })))
        .or_else(|| {
            body.iter()
                .rposition(|i| matches!(i.row(), Some(Row::Narration { .. })))
        });
    let hides = |ix: usize, item: &Item| {
        let after = answer.is_some_and(|a| ix > a);
        match item {
            // The live run's work is never folded into an older turn.
            Item::Activity { live: true, .. } => false,
            Item::Activity { rows, .. } => {
                !after
                    || rows.iter().all(|r| {
                        !matches!(
                            **r,
                            Row::Tool {
                                status: ToolStatus::Running
                                    | ToolStatus::Failed
                                    | ToolStatus::Stopped
                                    | ToolStatus::Declined,
                                ..
                            }
                        )
                    })
            }
            Item::Row(row) if matches!(**row, Row::Narration { .. } | Row::Assistant { .. }) => {
                Some(ix) != answer && !after
            }
            // The task list is part of the work it tracked.
            Item::Row(row) if matches!(**row, Row::Plan { .. }) => !after,
            _ => false,
        }
    };
    // Segments: the work before the first steer, then after each steer.
    let mut segment_start = 0;
    let mut label = spans.get(prompt_key).map_or_else(
        || "Worked".to_string(),
        |ms| match duration(*ms) {
            none if none == "0s" => "Worked for a moment".to_string(),
            time => format!("Worked for {time}"),
        },
    );
    let mut fold_key = format!("fold-{prompt_key}");
    for ix in 0..=body.len() {
        let steer = body.get(ix).and_then(|item| match item.row() {
            Some(Row::User {
                key,
                steer: Some(mark),
                ..
            }) => Some((key, mark)),
            _ => None,
        });
        if ix < body.len() && steer.is_none() {
            continue;
        }
        let segment = segment_start..ix;
        let hidden: Vec<usize> = segment.clone().filter(|&i| hides(i, &body[i])).collect();
        if !hidden.is_empty() {
            let open = toggles.get(&fold_key).copied().unwrap_or(false);
            let keys = if open {
                Vec::new()
            } else {
                hidden.iter().flat_map(|&i| item_keys(&body[i])).collect()
            };
            // A shut turn's subagents sit above its fold (t3code), so each
            // opens without opening the turn.
            // Not past a delegated result: what follows it is the next turn's.
            let handed_back = segment
                .clone()
                .find(|&i| matches!(body[i].row(), Some(Row::Delegated { .. })));
            let hoisted = |i: usize| {
                !open
                    && matches!(body[i].row(), Some(Row::Subagent { .. }))
                    && handed_back.is_none_or(|d| i < d)
            };
            out.extend(
                segment
                    .clone()
                    .filter(|&i| hoisted(i))
                    .map(|i| body[i].clone()),
            );
            out.push(Item::TurnFold {
                key: fold_key.clone(),
                label: label.clone(),
                open,
                hidden: keys,
            });
            for i in segment {
                if (open || !hidden.contains(&i)) && !hoisted(i) {
                    out.push(body[i].clone());
                }
            }
        } else {
            out.extend_from_slice(&body[segment]);
        }
        if let Some((key, mark)) = steer {
            out.push(body[ix].clone());
            segment_start = ix + 1;
            fold_key = format!("fold-{key}");
            label = super::dispatch::continued_label(mark.continued_ms);
        }
    }
}

/// The row keys an item holds, for a search hit inside a shut fold.
fn item_keys(item: &Item) -> Vec<String> {
    match item {
        Item::Activity { key, rows, .. } => std::iter::once(key.clone())
            .chain(rows.iter().map(|r| r.key().to_string()))
            .collect(),
        other => vec![other.key().to_string()],
    }
}

/// A line of the work log: a tool group or the task list.
fn is_work_line(item: &Item) -> bool {
    matches!(item, Item::Activity { .. }) || matches!(item.row(), Some(Row::Plan { .. }))
}

/// t3code's turn length: "45s", "31m 12s", "1h 2m 3s".
pub(crate) fn duration(ms: i64) -> String {
    let secs = (ms.max(0) + 500) / 1000;
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    match (h, m) {
        (0, 0) => format!("{s}s"),
        (0, _) => format!("{m}m {s}s"),
        _ => format!("{h}h {m}m {s}s"),
    }
}

/// Zeron's `top_gap_for`: a turn opens 16 above the person's message, a tool
/// group gets 12 on either side, everything else sits 8 apart.
pub fn top_gap(prev: Option<&Item>, item: &Item) -> f32 {
    match (prev, item) {
        (None, _) => SPACE_LG,
        (_, Item::Reserve) => 0.,
        (_, Item::Row(row)) if matches!(**row, Row::User { .. }) => SPACE_LG + SPACE_SM,
        (_, Item::Pending { .. }) => SPACE_SM,
        (_, Item::Tail) => SPACE_LG,
        // The working line and a turn's fold sit close under the prompt;
        // their hairline gets room below.
        (_, Item::Working { .. } | Item::TurnFold { .. }) => SPACE_SM,
        (Some(Item::Working { .. } | Item::TurnFold { .. }), _) => SPACE_MD,
        // Work lines, the task list among them, stack like one list
        // (t3code's work log).
        (Some(a), b) if is_work_line(a) && is_work_line(b) => 2.,
        _ => SPACE_SM,
    }
}

/// What a tool did, for the summary and the row label: Zeron's verbs.
#[derive(Clone, Copy, PartialEq)]
enum ToolKind {
    Command,
    Edit,
    Read,
    Search,
    Fetch,
    Other,
}

fn tool_kind(title: &str) -> ToolKind {
    let name = title
        .split_whitespace()
        .next()
        .unwrap_or(title)
        .to_ascii_lowercase();
    let mut words: Vec<&str> = name.split(|c: char| !c.is_ascii_alphanumeric()).collect();
    // A CLI agent's calls arrive as `cli.<tool>`.
    if words.len() > 1 && words[0] == "cli" {
        words.remove(0);
    }
    let has = |list: &[&str]| words.iter().any(|w| list.contains(w));
    // An MCP server's tools are "called", whatever they are named.
    if words.first() == Some(&"mcp") {
        ToolKind::Other
    } else if has(&[
        "shell", "exec", "bash", "zsh", "command", "terminal", "process", "run",
    ]) {
        ToolKind::Command
    } else if has(&[
        "write",
        "edit",
        "multiedit",
        "notebookedit",
        "patch",
        "apply",
        "create",
        "delete",
        "move",
    ]) {
        ToolKind::Edit
    } else if has(&["read", "list", "ls", "cat", "view", "get", "open"]) {
        ToolKind::Read
    } else if has(&[
        "search",
        "grep",
        "glob",
        "find",
        "query",
        "recall",
        "websearch",
    ]) {
        ToolKind::Search
    } else if has(&[
        "fetch", "webfetch", "http", "web", "browse", "url", "download",
    ]) {
        ToolKind::Fetch
    } else {
        ToolKind::Other
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// "a", "a and b", "a, b and c".
fn join_clauses(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [head @ .., last] => format!("{} and {last}", head.join(", ")),
    }
}

/// One pass over a group's rows: what its summary line and icon read.
struct Tally {
    counts: [usize; 6],
    first: [usize; 6],
    thoughts: usize,
    /// Calls that were cut off, and calls the person said no to: neither
    /// did what its kind says.
    stopped: usize,
    declined: usize,
    others: usize,
    /// The one kind of tool call in the group: `None` before any call,
    /// `Some(None)` once two kinds mixed.
    kind: Option<Option<ToolKind>>,
    /// Every row is a thought.
    all_thinking: bool,
}

fn tally<R: Borrow<Row>>(rows: &[R]) -> Tally {
    let mut t = Tally {
        counts: [0; 6],
        first: [usize::MAX; 6],
        thoughts: 0,
        stopped: 0,
        declined: 0,
        others: 0,
        kind: None,
        all_thinking: true,
    };
    for (ix, row) in rows.iter().enumerate() {
        let row = row.borrow();
        t.all_thinking &= matches!(row, Row::Thinking { .. });
        match row {
            Row::Thinking { .. } => t.thoughts += 1,
            Row::Tool { title, status, .. } => {
                let kind = tool_kind(title);
                t.kind = match t.kind {
                    None => Some(Some(kind)),
                    Some(Some(k)) if k == kind => Some(Some(k)),
                    _ => Some(None),
                };
                match status {
                    ToolStatus::Stopped => t.stopped += 1,
                    ToolStatus::Declined => t.declined += 1,
                    _ => {
                        let kind = kind as usize;
                        t.counts[kind] += 1;
                        t.first[kind] = t.first[kind].min(ix);
                    }
                }
            }
            // A run's restated status is not a step.
            Row::WorkSummary { .. } => {}
            _ => t.others += 1,
        }
    }
    t
}

/// A group's one line, t3code's tool-group summary: the two leading kinds
/// of work (commands and edits first), then a count of the rest — "Ran 3
/// commands and edited 2 files", "Read 4 files, searched 2 times and
/// performed 1 other action". Thoughts alone read "Thought".
#[cfg(test)]
pub(crate) fn summary<R: Borrow<Row>>(rows: &[R]) -> String {
    summary_of(&tally(rows))
}

fn summary_of(t: &Tally) -> String {
    let (counts, first, thoughts, others) = (&t.counts, &t.first, t.thoughts, t.others);
    let undone = [("Stopped", t.stopped), ("Declined", t.declined)];
    if counts.iter().all(|n| *n == 0) && others == 0 && undone.iter().all(|(_, n)| *n == 0) {
        return match thoughts {
            0 => String::new(),
            1 => "Thought".into(),
            n => format!("Thought (×{n})"),
        };
    }
    let verbs = [
        ("Ran", "command", "commands"),
        ("Edited", "file", "files"),
        ("Read", "file", "files"),
        ("Searched", "time", "times"),
        ("Fetched", "page", "pages"),
        ("Called", "tool", "tools"),
    ];
    let mut kinds: Vec<usize> = (0..counts.len()).filter(|k| counts[*k] > 0).collect();
    // Commands and edits lead; ties go to whichever came first.
    kinds.sort_by_key(|k| (usize::from(*k > ToolKind::Edit as usize), first[*k]));
    kinds.truncate(2);
    kinds.sort_by_key(|k| first[*k]);
    let mut parts: Vec<String> = kinds
        .iter()
        .map(|k| {
            let (verb, one, many) = verbs[*k];
            format!("{verb} {}", plural(counts[*k], one, many))
        })
        .collect();
    let rest =
        counts.iter().sum::<usize>() - kinds.iter().map(|k| counts[*k]).sum::<usize>() + others;
    if rest > 0 {
        let verb = if parts.is_empty() {
            "Performed"
        } else {
            "performed"
        };
        let what = if parts.is_empty() {
            "action"
        } else {
            "other action"
        };
        parts.push(format!(
            "{verb} {}",
            plural(rest, what, &format!("{what}s"))
        ));
    }
    for (verb, n) in undone {
        if n > 0 {
            parts.push(format!("{verb} {}", plural(n, "step", "steps")));
        }
    }
    let lowered: Vec<String> = parts
        .iter()
        .enumerate()
        .map(|(ix, part)| {
            if ix == 0 {
                part.clone()
            } else {
                lower_first(part)
            }
        })
        .collect();
    join_clauses(&lowered)
}

/// "Ran 2 commands" → "ran 2 commands", to follow a lead-in.
fn lower_first(line: &str) -> String {
    let mut out = line.to_string();
    if let Some(first) = out.get_mut(..1) {
        first.make_ascii_lowercase();
    }
    out
}

/// A group's icon: its kind of work when there is one kind, else a mix.
fn icon_of(t: &Tally) -> &'static Icon {
    match t.kind {
        None if t.all_thinking => &icons::BOT,
        Some(Some(kind)) => kind_icon(kind),
        _ => &icons::ACTIVITY,
    }
}

/// A settled group's icon and summary line, from one pass over its rows.
fn group_line<R: Borrow<Row>>(rows: &[R]) -> (&'static Icon, String) {
    let t = tally(rows);
    (icon_of(&t), summary_of(&t))
}

fn kind_icon(kind: ToolKind) -> &'static Icon {
    match kind {
        ToolKind::Command => &icons::SQUARE_TERMINAL,
        ToolKind::Edit => &icons::SQUARE_PEN,
        ToolKind::Read => &icons::FILE_TEXT,
        ToolKind::Search => &icons::SEARCH,
        ToolKind::Fetch => &icons::GLOBE,
        ToolKind::Other => &icons::ZAP,
    }
}

/// Whether a group (or one of its steps) is drawn open: shut until the
/// reader opens it, live or not (t3code's work rows).
pub fn is_open(key: &str, toggles: &HashMap<String, bool>) -> bool {
    toggles.get(key).copied().unwrap_or(false)
}

/// A tree row: the label (verb), its detail, an icon and whether it failed.
#[derive(Clone)]
struct Leaf {
    icon: &'static Icon,
    label: String,
    detail: String,
    /// The full text the row opens to, when there is more than one line.
    body: Option<String>,
    /// The streamed tail of a command's output (Codex), shown under the
    /// row while it runs and when opened after.
    output: Option<CliBody>,
    failed: bool,
    running: bool,
}

/// Characters of a live thought its preview keeps: about three lines.
const THOUGHT_PREVIEW_CHARS: usize = 280;
/// Characters of a cut first word the preview drops to start on a word.
const THOUGHT_WORD_SKIP: usize = 24;

/// The newest words of a thought being written, on one line: what the
/// preview under a live group's "Thinking" shows. Cut at a word, with an
/// ellipsis where earlier words were left out.
pub(crate) fn thought_tail(text: &str) -> String {
    let line = one_line(text);
    let count = line.chars().count();
    if count <= THOUGHT_PREVIEW_CHARS {
        return line;
    }
    let tail: String = line.chars().skip(count - THOUGHT_PREVIEW_CHARS).collect();
    // Skip the cut word only when a space comes soon: a long token (a URL,
    // a hash) must not take the whole preview with it.
    let tail = match tail.char_indices().find(|(_, c)| *c == ' ') {
        Some((at, _)) if tail[..at].chars().count() <= THOUGHT_WORD_SKIP => &tail[at + 1..],
        _ => tail.as_str(),
    };
    format!("…{tail}")
}

/// The tail thought of a live group, as Zeron draws it: a "Thinking" label,
/// its newest words previewed under the group (see [`thought_tail`]). The
/// whole thought shows once it ends, folded under "Thought".
fn live_thought_leaf() -> Leaf {
    Leaf {
        icon: &icons::BOT,
        label: "Thinking".into(),
        detail: String::new(),
        body: None,
        output: None,
        failed: false,
        running: true,
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A tool in a list of steps: "builtin.shell" → "Shell".
pub(super) fn tool_words(title: &str) -> String {
    let (_, words) = tool_name(title);
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => title.to_string(),
    }
}

/// "ironclaw.shell" → "Shell"; "mcp.yab-browser.open" → "yab-browser · open".
fn tool_name(title: &str) -> (String, String) {
    let (name, rest) = title.split_once(' ').unwrap_or((title, ""));
    let mut parts: Vec<&str> = name
        .split(['.', ':', '/'])
        .filter(|p| !p.is_empty())
        .collect();
    if parts
        .first()
        .is_some_and(|p| *p == "ironclaw" || *p == "builtin" || *p == "cli")
        && parts.len() > 1
    {
        parts.remove(0);
    }
    let mcp = parts.first().is_some_and(|p| p.eq_ignore_ascii_case("mcp"));
    if mcp {
        parts.remove(0);
    }
    let shown = parts.join(" · ").replace('_', " ");
    let label = if mcp {
        "MCP".to_string()
    } else {
        String::new()
    };
    let detail = [shown, rest.trim().to_string()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (label, detail)
}

fn leaf(row: &Row) -> Option<Leaf> {
    Some(match row {
        Row::Thinking { text, .. } => Leaf {
            icon: &icons::BOT,
            label: "Thought".into(),
            detail: one_line(text),
            body: (text.trim().len() > 80).then(|| text.trim().to_string()),
            output: None,
            failed: false,
            running: false,
        },
        Row::Tool {
            title,
            detail,
            status,
            reason,
            ..
        } => {
            // An agent waiting on the person reads as what it asked for,
            // its card under it (t3code's "Asking for a secret").
            if let Some((icon, label)) = person_request(title) {
                return Some(Leaf {
                    icon,
                    label: label.into(),
                    detail: detail.as_deref().map(one_line).unwrap_or_default(),
                    body: None,
                    output: None,
                    failed: *status == ToolStatus::Failed,
                    running: *status == ToolStatus::Running,
                });
            }
            let undone = matches!(status, ToolStatus::Stopped | ToolStatus::Declined);
            if let Some((icon, label)) = own_step(title).filter(|_| !undone) {
                return Some(Leaf {
                    icon,
                    label: label.into(),
                    detail: detail.as_deref().map(one_line).unwrap_or_default(),
                    body: None,
                    output: None,
                    failed: *status == ToolStatus::Failed,
                    running: *status == ToolStatus::Running,
                });
            }
            let kind = tool_kind(title);
            let (mcp, name) = tool_name(title);
            let is_mcp = !mcp.is_empty();
            let verb = match kind {
                _ if *status == ToolStatus::Stopped => "Stopped".into(),
                _ if *status == ToolStatus::Declined => "Declined".into(),
                _ if is_mcp => mcp,
                ToolKind::Command => "Ran".into(),
                ToolKind::Edit => "Edited".into(),
                ToolKind::Read => "Read".into(),
                ToolKind::Search => "Searched".into(),
                ToolKind::Fetch => "Fetched".into(),
                ToolKind::Other => "Called".into(),
            };
            let arg = detail.as_deref().map(one_line).unwrap_or_default();
            // A command reads as the command itself, a file step as its
            // path; other tools by name.
            let plain = !is_mcp && kind != ToolKind::Other;
            let shown = if plain && !arg.is_empty() {
                arg.clone()
            } else if arg.is_empty() {
                name
            } else {
                format!("{name} · {arg}")
            };
            Leaf {
                icon: if is_mcp {
                    &icons::NETWORK
                } else {
                    kind_icon(kind)
                },
                label: verb,
                detail: shown,
                body: super::approval_reason::leaf_body(
                    reason.as_deref(),
                    detail
                        .as_deref()
                        .map(str::trim)
                        .filter(|d| d.len() > 90 || d.contains('\n'))
                        .map(str::to_string),
                ),
                output: None,
                failed: *status == ToolStatus::Failed,
                running: *status == ToolStatus::Running,
            }
        }
        Row::Question {
            form,
            state: QuestionState::Closed(sent),
            ..
        } => Leaf {
            icon: if *sent == Some(false) {
                &icons::CIRCLE_X
            } else {
                &icons::CHECK
            },
            label: match sent {
                Some(true) => "Answered",
                Some(false) => "Dismissed",
                None => "Asked",
            }
            .into(),
            detail: form
                .fields
                .first()
                .map(|f| one_line(&f.label))
                .unwrap_or_default(),
            body: None,
            output: None,
            failed: false,
            running: false,
        },
        Row::Skills { names, .. } => Leaf {
            icon: &icons::BOOK_OPEN,
            label: "Loaded".into(),
            detail: names.join(", "),
            body: None,
            output: None,
            failed: false,
            running: false,
        },
        row if tells_nothing(row) => return None,
        Row::Gate {
            headline,
            body,
            state: GateState::Closed(decision),
            reason,
            ..
        } => {
            // A "no" is an answer, never drawn as something broken.
            let (icon, verdict): (&'static Icon, &str) = match decision {
                Some(GateDecision::Approve { always: true }) => {
                    (&icons::CIRCLE_CHECK, "Always allowed")
                }
                Some(GateDecision::Approve { always: false }) => (&icons::CIRCLE_CHECK, "Approved"),
                Some(GateDecision::Decline) => (&icons::BAN, "Declined"),
                None => (&icons::CHECK, "Answered"),
            };
            let text = body.clone().unwrap_or_else(|| headline.clone());
            Leaf {
                icon,
                label: verdict.into(),
                detail: one_line(&text),
                body: super::approval_reason::leaf_body(
                    reason.as_deref(),
                    (text.len() > 90).then_some(text),
                ),
                output: None,
                failed: false,
                running: false,
            }
        }
        _ => return None,
    })
}

/// Whether a finished group of `rows` folds on its own glide. A group long
/// enough to nest its tree as a virtual list (`timeline::NEST_AFTER`) opens
/// at once: gliding it open leaves the nested list committing on every
/// scroll through it afterwards, for a fold that shows only its first
/// screen anyway.
pub(crate) fn folds_on_glide(rows: usize) -> bool {
    rows <= timeline::NEST_AFTER
}

/// A settled turn's fold, t3code's: "Worked for 31m 12s" and a chevron over
/// a hairline. Opening it puts the turn's words and work back above the
/// answer; the line holds still under the pointer meanwhile.
pub fn render_turn_fold(s: &State, thread: &str, key: &str, label: &str, open: bool) -> El {
    let p = &s.palette;
    let font = type_at(s, LABEL_SIZE, LABEL_LINE, 400.);
    let head_key = format!("{key}-head");
    let (thread_id, toggle_key, keep) = (thread.to_string(), key.to_string(), head_key.clone());
    col()
        .key(format!("{key}-fold"))
        .w_full()
        .transition(rise(4.))
        .child(
            row()
                .key(head_key)
                .role("button")
                .label(label.to_string())
                .h(24.)
                .gap(4.)
                .px(2.)
                .center_y()
                .radius(design_radius())
                .cursor(rune::Cursor::Pointer)
                .child(text(label.to_string()).font(font).color(p.text_muted))
                .child(crate::design::kit::chevron(
                    "chevron",
                    open,
                    crate::design::kit::Turn::Disclose,
                    12.,
                    p.text_muted,
                ))
                .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                    let Some(c) = super::chat_for(s, &thread_id) else {
                        return;
                    };
                    let now = is_open(&toggle_key, &c.toggles);
                    c.toggles.insert(toggle_key.clone(), !now);
                    // The fold decides which rows exist: fold the list again.
                    c.folded = None;
                    super::fold_now(c, tx);
                    tx.keep_on_screen(keep.clone());
                    super::sync_items(s, &thread_id, tx);
                }),
        )
        .child(el().w_full().h(1.).mt(4.).fill(p.border))
}

/// A run's task list, t3code's: "Tasks 4/6 · Benchmark Claude + Gemini live"
/// on a work line, with a chevron at its end that opens it to every step.
/// Closed unless the reader opened it (`tasks:{key}` in the chat's toggles).
pub fn render_tasks(
    s: &State,
    thread: &str,
    key: &str,
    plan: &AgentPlan,
    toggles: &HashMap<String, bool>,
) -> El {
    let p = &s.palette;
    let toggle_key = format!("tasks:{key}");
    let open = is_open(&toggle_key, toggles);
    let label = super::tasks::label(plan);
    let font = type_at(s, LABEL_SIZE, LABEL_LINE, 400.);
    let head_key = format!("{key}-tasks");
    let (thread_id, keep) = (thread.to_string(), head_key.clone());
    let head = row()
        .key(head_key)
        .role("button")
        .label(label.clone())
        .w_full()
        .h(TREE_ROW_HEIGHT)
        .gap(TEXT_GAP)
        .center_y()
        .radius(design_radius())
        .cursor(rune::Cursor::Pointer)
        .transition(rise(4.))
        .child(
            el().w(ICON_COLUMN)
                .h(TREE_ROW_HEIGHT)
                .center()
                .child(rune::icon(&super::glyphs::LIST_CHECKS, ICON_SIZE).color(p.text_muted)),
        )
        .child(
            text(label)
                .font(font)
                .color(p.text_muted)
                .truncate()
                .min_w(0.)
                .shrink(),
        )
        .child(crate::design::kit::chevron(
            "chevron",
            open,
            crate::design::kit::Turn::Disclose,
            12.,
            p.text_muted,
        ))
        .on_press(move |s: &mut State, tx: &mut rune::Tx| {
            let Some(c) = super::chat_for(s, &thread_id) else {
                return;
            };
            let now = is_open(&toggle_key, &c.toggles);
            c.toggles.insert(toggle_key.clone(), !now);
            super::fold_now(c, tx);
            tx.keep_on_screen(keep.clone());
        });
    let mut out = col().key(format!("{key}-group")).w_full().child(head);
    if open {
        let mut list = col()
            .key(format!("{key}-steps"))
            .w_full()
            .gap(2.)
            .pl(ICON_COLUMN + TEXT_GAP)
            .pb(4.)
            .transition(rise(4.));
        if let Some(why) = &plan.explanation {
            list = list.child(
                text(why.clone())
                    .font(type_at(s, 12., 18., 400.))
                    .color(p.text_faint)
                    .wrap()
                    .pb(4.),
            );
        }
        for (ix, entry) in plan.entries.iter().enumerate() {
            list = list.child(super::tasks::entry_row(s, ix, entry));
        }
        out = out.child(list);
    }
    out
}

/// The orchestration tools that stop for the person, as their line reads
/// once answered: `t3_request_secret`, `t3_environment_link`, under any
/// prefix a runtime gives them (`mcp__zlo__…`, `cli.…`).
fn person_request(title: &str) -> Option<(&'static Icon, &'static str)> {
    let name = title.split_whitespace().next().unwrap_or(title);
    if name.ends_with("request_secret") {
        Some((&icons::KEY_ROUND, "Asked for a secret"))
    } else if name.ends_with("environment_link") {
        Some((&icons::NETWORK, "Asked to link a computer"))
    } else if name.ends_with("ask_user") {
        Some((&icons::MESSAGES_SQUARE, "Asked you"))
    } else {
        None
    }
}

/// ZLO's own tools whose names say little to a person, in words.
fn own_step(title: &str) -> Option<(&'static Icon, &'static str)> {
    let name = title.split_whitespace().next().unwrap_or(title);
    let is = |tool: &str| name.ends_with(tool);
    if is("tool_search") {
        Some((&icons::SEARCH, "Looked for a tool"))
    } else if is("tool_describe") || is("capability_info") {
        Some((&icons::SEARCH, "Looked up a tool"))
    } else if is("t3_delegate") {
        Some((&icons::BOT, "Handed over a task"))
    } else {
        None
    }
}

/// A step's line as it reads: its verb (present tense while it runs).
#[cfg(test)]
pub(crate) fn step_label(row: &Row) -> Option<String> {
    let leaf = leaf(row)?;
    Some(if leaf.running {
        present_tense(&leaf.label)
    } else {
        leaf.label
    })
}

/// A step's verb while it runs: "Ran" → "Running".
fn present_tense(verb: &str) -> String {
    match verb {
        "Asked for a secret" => "Asking for a secret",
        "Asked to link a computer" => "Asking to link a computer",
        "Asked you" => "Asking you",
        "Looked for a tool" => "Looking for a tool",
        "Looked up a tool" => "Looking up a tool",
        "Handed over a task" => "Handing over a task",
        "Ran" => "Running",
        "Edited" => "Editing",
        "Read" => "Reading",
        "Searched" => "Searching",
        "Fetched" => "Fetching",
        "Called" => "Calling",
        other => other,
    }
    .to_string()
}

/// An approval read back from a run's history, of which neither what it asked
/// nor what was answered is known any more: the engine then has only this
/// sentence for it. The step it let through stands right after it.
fn tells_nothing(row: &Row) -> bool {
    matches!(row, Row::Gate { headline, state: GateState::Closed(None), .. }
        if headline == "It needs your approval")
}

/// Whether `row` is a step of a group's tree ([`leaf`] draws it), without
/// building its line.
fn has_leaf(row: &Row) -> bool {
    !tells_nothing(row)
        && matches!(
            row,
            Row::Thinking { .. }
                | Row::Tool { .. }
                | Row::Skills { .. }
                | Row::Question {
                    state: QuestionState::Closed(_),
                    ..
                }
                | Row::Gate {
                    state: GateState::Closed(_),
                    ..
                }
        )
}

/// One step's line: its leaf, its streamed output and whether it shows
/// opened. `live_thought`: the step is the thought being written, which
/// reads "Thinking" until it ends.
fn line_of(
    row: &Row,
    live_thought: bool,
    toggles: &HashMap<String, bool>,
    outputs: &HashMap<String, CliBody>,
) -> Option<timeline::Line> {
    let mut leaf = leaf(row)?;
    let row_key = row.key();
    let open_key = format!("leaf:{row_key}");
    // The thought being written reads "Thinking"; its words show once
    // it ends, under "Thought".
    if live_thought && matches!(row, Row::Thinking { .. }) {
        leaf = live_thought_leaf();
    }
    if matches!(row, Row::Tool { .. }) {
        leaf.output = outputs
            .get(row_key)
            .filter(|o| !o.body.trim().is_empty())
            .cloned();
    }
    let opened = toggles.get(&open_key).copied();
    // A running command shows its output until closed; a finished one
    // folds it away until opened.
    let expanded = match (&leaf.output, opened) {
        (Some(_), Some(on)) => on,
        (Some(_), None) => leaf.running,
        (None, on) => leaf.body.is_some() && on.unwrap_or(false),
    };
    Some(timeline::Line {
        key: row_key.to_string(),
        leaf,
        expanded,
        open_key,
    })
}

/// An activity group, t3code's work row: a settled single step is its own
/// line; otherwise one line (the newest step while live, the summary after)
/// that opens to every step.
///
/// Only what shows is worked out: a shut group reads its icon and summary
/// in one pass (and a settled one is memoized on them), and an open group
/// long enough to window its tree builds each step's line only when the
/// window mounts it.
#[allow(clippy::too_many_arguments)]
pub fn render_activity(
    s: &State,
    thread: &str,
    key: &str,
    rows: &Rc<Vec<Rc<Row>>>,
    live: bool,
    open: bool,
    toggles: &HashMap<String, bool>,
    outputs: &std::sync::Arc<HashMap<String, CliBody>>,
    k: &Kit,
) -> El {
    let p = &s.palette;
    let mut steps = rows.iter().filter(|r| has_leaf(r));
    let count = steps.clone().count();
    let group = || col().key(format!("{key}-group")).w_full();
    // One settled step: the step is the line (t3code's single tool row).
    if !live
        && count == 1
        && let Some(line) = steps
            .next()
            .and_then(|r| line_of(r, false, toggles, outputs))
    {
        return group().children(tree_row(
            s,
            thread,
            &line.key,
            line.leaf,
            line.expanded,
            line.open_key,
        ));
    }
    // The newest step heads a live group.
    let newest = live
        .then(|| rows.iter().rev().find(|r| has_leaf(r)))
        .flatten()
        .and_then(|r| line_of(r, true, toggles, outputs));
    let (icon, label, busy) = match newest {
        Some(line) => {
            let leaf = line.leaf;
            let verb = if leaf.running {
                present_tense(&leaf.label)
            } else {
                leaf.label.clone()
            };
            let line = if leaf.detail.is_empty() {
                verb
            } else {
                format!("{verb} {}", leaf.detail)
            };
            (leaf.icon, line, true)
        }
        None => {
            let (icon, label) = group_line(rows);
            (icon, label, false)
        }
    };
    let build = || {
        let header = activity_header(s, thread, key, icon, label.clone(), busy, k);
        let mut group = group().child(header);
        if open {
            let tree = col()
                .key(format!("{key}-tree"))
                .w_full()
                .pl(ICON_COLUMN / 2.)
                .transition(rise(4.));
            let steps = timeline::Steps {
                rows: Rc::new(rows.iter().filter(|r| has_leaf(r)).cloned().collect()),
                live,
                outputs: std::sync::Arc::clone(outputs),
            };
            group = group.child(timeline::tree(s, thread, tree, steps, toggles));
        }
        // The thought being written, previewed subdued under the group.
        // Plain text, not Markdown: it changes every tick while live.
        match rows.last().map(|r| &**r) {
            Some(Row::Thinking { text: words, .. }) if live && !words.trim().is_empty() => group
                .child(
                    text(thought_tail(words))
                        .key(format!("{key}-thought"))
                        .font(type_at(s, LABEL_SIZE, 19., 400.))
                        .color(p.text_muted)
                        // The newest words stay; older ones elide at the head.
                        .max_lines(3)
                        .elide_head()
                        .pl(ICON_COLUMN + TEXT_GAP)
                        .w_full(),
                ),
            _ => group,
        }
    };
    if live || open {
        return build();
    }
    // A settled, shut group draws only its header: it changes with its
    // line, icon and the look, nothing else.
    let version = (
        label.as_str(),
        icon as *const Icon as usize,
        s.palette_rev,
        s.prefs.ui_font_size.to_bits(),
    );
    rune::memo(format!("{key}-group"), version, build)
}

/// A group's header line: its icon and its summary (or, while live, its
/// newest step), which opens and shuts the group.
fn activity_header(
    s: &State,
    thread: &str,
    key: &str,
    icon: &'static Icon,
    label: String,
    busy: bool,
    k: &Kit,
) -> El {
    // A failed step is red on its own line; the group's line stays quiet.
    let tint = s.palette.text_muted;
    let font = type_at(s, LABEL_SIZE, LABEL_LINE, 400.);
    let title = if busy {
        // The live line breathes while the run works (t3code's shimmer).
        text(label.clone()).font(font).color(tint).truncate().cycle(
            crate::design::kit::loops::breathe(1.6, 0., &crate::design::kit::loops::BREATH_55),
        )
    } else {
        RollingText::new(format!("{key}-title"), label.clone())
            .font(font)
            .color(tint)
            .build(k)
    };
    let toggle_key = key.to_string();
    let head_key = format!("{key}-head");
    let thread_id = thread.to_string();
    row()
        .key(head_key.clone())
        .role("button")
        .label(label)
        .w_full()
        .h(TREE_ROW_HEIGHT)
        .gap(TEXT_GAP)
        .center_y()
        .radius(design_radius())
        .cursor(rune::Cursor::Pointer)
        .transition(rise(4.))
        .child(el().w(ICON_COLUMN).h(TREE_ROW_HEIGHT).center().child(
            crate::design::kit::busy_glyph("head-glyph", icon, busy, ICON_SIZE, tint),
        ))
        .child(el().min_w(0.).shrink().child(title))
        // The header stays under the pointer while its rows open or shut.
        .on_press(move |s: &mut State, tx: &mut rune::Tx| {
            let Some(c) = super::chat_for(s, &thread_id) else {
                return;
            };
            let now = c.activity_open(&toggle_key);
            c.toggles.insert(toggle_key.clone(), !now);
            super::fold_now(c, tx);
            tx.keep_on_screen(head_key.clone());
        })
}

/// One step: its icon, verb and subject on one line, then its opened text
/// while open. The caller's `{key}-step` column holds both, so opening a
/// step never moves `{key}-leaf` under a new parent (which cut its motion
/// short).
fn tree_row(
    s: &State,
    thread: &str,
    key: &str,
    leaf: Leaf,
    expanded: bool,
    open_key: String,
) -> Vec<El> {
    let p = &s.palette;
    let tint = if leaf.failed { p.danger } else { p.text_muted };
    let expandable = leaf.body.is_some() || leaf.output.is_some();
    let font = type_at(s, LABEL_SIZE, LABEL_LINE, 400.);
    let mut words = row()
        .min_w(0.)
        .grow(1.)
        .gap(5.)
        .center_y()
        .child(text(leaf.label.clone()).font(font).color(tint));
    if !leaf.detail.is_empty() {
        words = words.child(
            text(leaf.detail.clone())
                .font(font)
                .color(if leaf.failed { p.danger } else { p.text_faint })
                .truncate()
                .min_w(0.)
                .shrink(),
        );
    }
    let mut line = row()
        .key(format!("{key}-leaf"))
        .w_full()
        .h(TREE_ROW_HEIGHT)
        .gap(TEXT_GAP)
        .center_y()
        .transition(rise(4.))
        .child(
            el().w(ICON_COLUMN)
                .h(TREE_ROW_HEIGHT)
                .center()
                // A running step's glyph breathes on the loaders' 15 fps
                // clock; its finish lands with the stream.
                .child(crate::design::kit::busy_glyph(
                    "leaf-glyph",
                    leaf.icon,
                    leaf.running,
                    ICON_SIZE,
                    tint,
                )),
        )
        .child(words);
    if expandable {
        let thread_id = thread.to_string();
        let leaf_key = format!("{key}-leaf");
        line = line
            .cursor(rune::Cursor::Pointer)
            .hover(p.hover)
            .radius(design_radius())
            .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                let Some(c) = super::chat_for(s, &thread_id) else {
                    return;
                };
                let on = c.toggles.get(&open_key).copied().unwrap_or(expanded);
                c.toggles.insert(open_key.clone(), !on);
                super::fold_now(c, tx);
                tx.keep_on_screen(leaf_key.clone());
            });
    }
    if !expanded || !expandable {
        return vec![line];
    }
    // An opened step's text hangs under its words.
    let small = type_at(s, 12., 18., 400.);
    let mut body_col = col()
        .grow(1.)
        .min_w(0.)
        .pl(ICON_COLUMN + TEXT_GAP)
        .pb(8.)
        .gap(4.);
    if let Some(body) = &leaf.body {
        body_col = body_col.child(
            text(body.clone())
                .font(small)
                .color(p.text_muted)
                .wrap()
                .max_lines(20)
                .selectable(true),
        );
    }
    if let Some(output) = &leaf.output {
        body_col = body_col.child(output_tail(s, output, leaf.running));
    }
    vec![
        line,
        row()
            .key(format!("{key}-detail"))
            .w_full()
            .transition(rise(4.))
            .child(body_col),
    ]
}

fn design_radius() -> f32 {
    crate::design::CONTROL_RADIUS
}

/// A command's streamed output: its newest lines in a monospace well.
fn output_tail(s: &State, output: &CliBody, running: bool) -> El {
    let p = &s.palette;
    let lines: Vec<&str> = output.body.trim_end_matches('\n').lines().collect();
    let skip = lines.len().saturating_sub(OUTPUT_LINES);
    let cut = output.truncated || skip > 0;
    let mono = type_at(s, 11., 15., 400.).mono();
    let mut well = col()
        .w_full()
        .px(8.)
        .py(4.)
        .radius(6.)
        .fill(p.text.alpha(0.04));
    if cut {
        well = well.child(text("…").font(mono).color(p.text_faint));
    }
    for (i, l) in lines[skip..].iter().enumerate() {
        well = well.child(
            text(l.to_string())
                .key(format!("out-{i}"))
                .font(mono)
                .color(p.text_muted)
                .truncate()
                .min_w(0.),
        );
    }
    if running {
        well = well.child(text("▍").font(mono).color(p.text_faint));
    }
    well
}

/// The person's message: Zeron's pill, right-aligned, at most 80 % of the
/// column, a faint wash rather than a colored bubble. It wears this look from
/// the moment it is sent: an unacked or queued message is never drawn faded,
/// so a send never reads as waiting on anything.
pub fn user_pill(s: &State, key: &str, body: El, column: f32) -> El {
    let p = &s.palette;
    // The composer's own surface and rim, so a sent message reads as the
    // card it was typed in: opaque, one step off the canvas. A light theme
    // whose card is the canvas's own white takes a faint ink wash instead,
    // so the bubble still reads.
    let (card, rim) = super::composer::composer_surface(p, false);
    let wash = if p.light && card.to_oklab()[0] >= p.bg.to_oklab()[0] - 0.005 {
        p.bg.mix(p.text, 0.05)
    } else {
        card
    };
    row().w_full().justify_end().child(
        // `shrink` on the pill and its body: without it the row lays the
        // body out at its unwrapped width and long lines run past the pill.
        el().key(format!("{key}-pill"))
            .shrink()
            .max_w(column * 0.8)
            .fill(wash)
            .border(1., rim)
            .radius(crate::design::COMPOSER_RADIUS)
            .px(16.)
            .py(10.)
            .transition(rise(6.))
            .child(body.shrink()),
    )
}
