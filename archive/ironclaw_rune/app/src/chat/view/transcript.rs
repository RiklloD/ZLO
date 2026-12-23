//! The transcript list: a virtual growth stack in a scroll viewport that
//! follows its end. The view works out what every row shares (its run, the
//! reserve, the newest turn); a row's elements are built only when the
//! virtual list mounts it, so a 500-message thread costs the rows near the
//! viewport. Zeron's turn layout comes from the reserve: after a send, the
//! room under the newest prompt is exactly what keeps that prompt at the top
//! of the viewport, so following the end shows the prompt at the top while
//! its answer streams into the room below.

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use rune::{El, GrowthSpec, ScrollSpec, Spring, SpringPair, Transition, col, el, memo, row};
use rune_kit::Kit;
use zlo_client::transcript::{CliBody, PREFIX_KEY, Row};

use super::super::{ChatState, Item, chat_for, chat_ref, flow, outline, question_form, rows};
use super::{row_key, transcript_key};
use crate::state::State;

/// Room each side of a transcript row's reading column.
const ROW_GUTTER: f32 = 16.;

/// Estimated height of a row the virtual list has not measured yet.
const ROW_ESTIMATE: f32 = 72.;

/// MonoCode's prompt rise, in seconds: the sent message's climb from the
/// composer, then the slide-in of the rows after it.
const PROMPT_RISE: f32 = 0.56;
/// The prompt goes solid early in its climb: a see-through message riding
/// up the list reads as a lagging copy, not the one just sent.
const PROMPT_FADE: f32 = 0.16;
const PROMPT_RISE_TOTAL: f32 = 0.88;
/// How long after a send the list follows its end while the prompt climbs
/// (the rise's scroll, with a margin for the reserve's last correction).
pub(crate) const CLIMB: std::time::Duration = std::time::Duration::from_millis(900);
/// The send commit's curve (`actions::send`): the scroll that carries the
/// new prompt from the composer to the top of the list.
/// Growth rows take a commit's spring 15 % slower, so this lands the climb
/// at about [`PROMPT_RISE`].
pub(crate) const PROMPT_RISE_SPRING: Spring = Spring::new(PROMPT_RISE / 1.15, 0.);

/// The send's entrance for the rows that mount with it. The climb itself is
/// the layout: the reserve and the scroll to the end carry the prompt from
/// the composer to the top on [`PROMPT_RISE_SPRING`], so the row only fades
/// in on the way (no second travel stacked on it). The rows after it (the
/// working line, the answer's first rows) slide up 10 pt and fade in once
/// it lands. Reduced motion sets no `rise`.
fn prompt_rise(
    chat: &ChatState,
    ix: usize,
    turn_start: Option<usize>,
    item: &Item,
) -> Option<impl FnOnce(El) -> El> {
    let (key, at) = chat.rise.as_ref()?;
    let start = turn_start?;
    let elapsed = at.elapsed().as_secs_f32();
    if elapsed >= PROMPT_RISE_TOTAL || ix < start || matches!(item, Item::Reserve) {
        return None;
    }
    let (transition, delay) = if ix == start {
        if item.key() != key {
            return None;
        }
        (
            Transition::opacity().springs(SpringPair::with_exit_ratio(
                Spring::new(PROMPT_FADE, 0.),
                0.5,
            )),
            0.,
        )
    } else {
        (
            Transition::offset(0., 10.)
                .combined(Transition::opacity())
                .springs(SpringPair::with_exit_ratio(
                    Spring::new(PROMPT_RISE_TOTAL - PROMPT_RISE, 0.),
                    0.5,
                )),
            (PROMPT_RISE - elapsed).max(0.),
        )
    };
    Some(move |line: El| line.transition(transition).enter_delay(delay))
}

/// The reserve's height: while held, exactly what keeps the newest prompt
/// at the top of the list and no more. It stays after the run ends (the view
/// keeps its place, as in Zeron).
pub(super) fn reserve_height(chat: &ChatState) -> f32 {
    let Some(reserve) = &chat.reserve else {
        return 0.;
    };
    if !reserve.held {
        return 0.;
    }
    let turn: f32 = chat
        .items
        .iter()
        .rposition(|i| matches!(i.row(), Some(Row::User { .. })))
        .map(|start| {
            chat.items[start..]
                .iter()
                .filter(|i| !matches!(i, Item::Reserve))
                .filter_map(|i| chat.turn_heights.get(i.key()))
                .sum()
        })
        .unwrap_or(0.);
    // Under the reserve: the last row's own bottom padding.
    let below = flow::SPACE_LG + 24.;
    (chat.list_height - turn - below).max(0.)
}

/// What every row of one transcript shares, worked out once per view.
struct Rows {
    thread: String,
    items: Rc<Vec<Item>>,
    /// Which rows are a stopped turn's answer, the only replies with the
    /// copy and fork bar (see [`answers`]).
    answers: Rc<Vec<Option<Answer>>>,
    /// The newest prompt, while a send's reserve is in play.
    turn_start: Option<usize>,
    /// That prompt is a steer of the running turn.
    start_steer: bool,
    outputs: Arc<HashMap<String, CliBody>>,
    reserve_h: f32,
    /// The newest prompt's row key while the reserve keeps room under it.
    anchor: Option<String>,
    column: f32,
    kit: Kit,
    /// The palette, type size and column width, hashed: what every memoized
    /// row's look depends on beyond its own content.
    look: u64,
}

impl Rows {
    fn key(&self, ix: usize) -> String {
        self.items
            .get(ix)
            .map_or_else(String::new, |i| row_key(i.key()))
    }

    fn build(&self, s: &State, ix: usize) -> El {
        let (Some(chat), Some(item)) = (chat_ref(s, &self.thread), self.items.get(ix)) else {
            return el();
        };
        let (k, items, id) = (&self.kit, &self.items, &self.thread);
        let turn_start = self.turn_start;
        let top = flow::top_gap(ix.checked_sub(1).map(|i| &items[i]), item);
        let last = ix + 1 == items.len();
        let body = match item {
            Item::Row(row_) => self.row_body(s, chat, row_, ix),
            Item::Activity {
                key,
                rows: group,
                live,
            } => flow::render_activity(
                s,
                id,
                key,
                group,
                *live,
                chat.activity_open(key),
                &chat.toggles,
                &self.outputs,
                k,
            ),
            Item::Working { waits: true } => super::super::pending::render_waiting(s),
            Item::Working { waits: false } => super::super::pending::render_working(
                s,
                chat.transcript.is_stopping(),
                chat.run_started,
                &chat.clock_text,
            ),
            Item::TurnFold {
                key, label, open, ..
            } => flow::render_turn_fold(s, id, key, label, *open),
            Item::Pending { stopping, writing } => {
                super::super::pending::render_pending(s, *stopping, *writing, k)
            }
            Item::Tail => super::super::orchestration::tail(s, chat, k).unwrap_or_else(el),
            Item::Reserve => el().h(self.reserve_h),
        };
        let key = item.key().to_string();
        // The reading column springs across with its row: a growth row's
        // children otherwise snap sideways while the row rides the panel's
        // edge (a sidebar slide), leaping the wrong way and back.
        let mut line = row()
            .w_full()
            .justify_center()
            .px(ROW_GUTTER)
            .pt(top)
            .animate_layout()
            .child(
                el().key("body")
                    .w_full()
                    .max_w(self.column)
                    .min_w(0.)
                    .child(body),
            );
        if last {
            line = line.pb(flow::SPACE_LG + 24.);
        }
        if let Some(enter) = prompt_rise(chat, ix, turn_start, item) {
            line = enter(line);
        }
        // The sent prompt and the room under it arrive whole: their growth
        // glides on the spring alone (not paced like streaming text), so
        // the climb to the top takes the prompt rise's time.
        if matches!(item, Item::Reserve) || turn_start == Some(ix) {
            line = line.arrives_whole();
        }
        // A finished activity group folds open and shut (its header, or a
        // step's opened output) on its own spring, its moving edge
        // feathered; the header holds still under the pointer
        // (`keep_on_screen`). A live group keeps the stack's streaming pace,
        // since each new step would otherwise glide in on its own. Only
        // while a person's fold plays (`fold_now`): carried at rest, the
        // glide costs a commit on every scroll through a long group. A group
        // with a nested virtual tree opens at once (`folds_on_glide`).
        let folding = chat
            .folding_until
            .is_some_and(|until| std::time::Instant::now() < until);
        if let Item::Activity {
            live: false,
            rows: group,
            ..
        } = item
            && folding
            && flow::folds_on_glide(group.len())
        {
            line = line.fold_glide(FOLD).fold_feather(FOLD_FEATHER);
        }
        // Rows of the newest turn report their height to size the reserve.
        if turn_start.is_some_and(|s| ix >= s) && !matches!(item, Item::Reserve) {
            let (thread, key, anchor) = (id.clone(), key.clone(), self.anchor.clone());
            let (start, steer) = (turn_start == Some(ix), self.start_steer);
            let prompt = turn_start.map(|ix| row_key(items[ix].key()));
            // The turn's prompt tells the outline where it is, as the
            // prompts above it do (below).
            let user_key = match item.row() {
                Some(Row::User { key, .. }) => Some(key.clone()),
                _ => None,
            };
            line = line.on_layout_tx(move |s: &mut State, r, tx| {
                let h = r[3];
                let Some(c) = chat_for(s, &thread) else {
                    return;
                };
                let placed = user_key.as_deref().map(|k| c.outline.place(k, r[1]));
                if start {
                    // Where the prompt sits in the list's content, for a
                    // steer's climb (below).
                    c.prompt_at = Some(r[1] - c.outline.viewport[0] + c.scroll_watch.offset.get());
                }
                let old = c.turn_heights.insert(key.clone(), h);
                if old.is_some_and(|o| (o - h).abs() <= 0.5) {
                    match placed {
                        Some((_, true)) => tx.animated(),
                        Some((true, _)) => {}
                        _ => tx.live_only(),
                    }
                    return;
                }
                // The reserve is sized from these laid-out heights while the
                // rows show their growing ones: hold the prompt where it is
                // drawn while both settle, so it never creeps. Once the
                // answer fills the room the list follows its end instead.
                match anchor.as_ref().filter(|_| reserve_height(c) > 0.) {
                    // The send's climb is under way: holding the prompt
                    // where it was first drawn would cancel it, so let the
                    // send's glide carry on to the end, which the resized
                    // reserve keeps at the prompt. No input caused this
                    // layout commit, so Rune would land it at once: the
                    // resized reserve would cut the climb short in one
                    // frame. It is still the person's send playing out.
                    // No new `scroll_to_bottom`: the glide already follows
                    // the end, and when two rows mount together (the
                    // working line and the pending row as the run starts)
                    // each would ask, and Rune lands the second request of
                    // a frame at once: the list jumped to the end.
                    Some(_) if c.climbing() => {
                        tx.animated();
                        // The reserve's resize keeps the send's curve.
                        tx.motion(PROMPT_RISE_SPRING);
                    }
                    Some(anchor) => {
                        tx.keep_on_screen(anchor.clone());
                        c.held_prompt = true;
                    }
                    // A steer joins the running turn above the reply that
                    // is still streaming: once that reply is taller than
                    // the list there is no room to keep, and the end is the
                    // reply's, which the list would follow with the steer
                    // pushed above the top. Glide the steer to the top if
                    // it is already above it, then hold it there while the
                    // reply grows below (until the reader goes back to the
                    // end, see `on_far_from_bottom`).
                    None if steer && c.climbing() => {
                        c.climb_until = None;
                        c.steer_hold = true;
                        match c.prompt_at {
                            Some(at) if at < c.scroll_watch.offset.get() => {
                                tx.animated();
                                tx.scroll_to_with(
                                    transcript_key(&thread),
                                    0.,
                                    at,
                                    PROMPT_RISE_SPRING,
                                );
                            }
                            _ => {
                                if let Some(prompt) = &prompt {
                                    tx.keep_on_screen(prompt.clone());
                                }
                            }
                        }
                    }
                    None if steer && c.steer_hold => {
                        if let Some(prompt) = &prompt {
                            tx.keep_on_screen(prompt.clone());
                        }
                    }
                    // The answer outgrew the room: back to following the end
                    // (holding the prompt took the list off it).
                    None if std::mem::take(&mut c.held_prompt) && !c.far_from_bottom => {
                        tx.scroll_to_bottom(transcript_key(&thread));
                    }
                    None => {}
                }
            });
        } else if let Some(Row::User { key: user_key, .. }) = item.row() {
            // Prompt rows tell the outline where they are.
            let (thread, user_key) = (id.clone(), user_key.clone());
            line = line.on_layout_tx(move |s: &mut State, r, tx| {
                outline::saw(s, &thread, &user_key, r[1], tx)
            });
        }
        line
    }

    /// A plain row's body. Finished rows are memoized on what they show, so
    /// a re-fold or a scroll that remounts them does not rebuild them.
    fn row_body(&self, s: &State, chat: &ChatState, row_: &Row, ix: usize) -> El {
        let (k, id) = (&self.kit, &self.thread);
        match row_ {
            Row::Assistant {
                key,
                text,
                streaming: true,
            } => {
                // Keep the streaming Markdown element built across unrelated
                // view() runs (typing, hovering, clock ticks, side-pane edits)
                // and share the `{key}-group` key so settling never remounts.
                let version = (text.as_str(), true, self.look);
                memo(format!("{key}-group"), version, || {
                    col()
                        .key(format!("{key}-group"))
                        .w_full()
                        .child(rows::render_row(s, chat, row_, k))
                })
            }
            Row::Assistant {
                key,
                text,
                streaming: false,
            } => {
                let answer = self.answers.get(ix).copied().flatten();
                let copied = chat.copied.as_ref().is_some_and(|(c, _)| c == key);
                // A finished reply only changes with its text, its copy
                // check, whether it is the answer and the look: keep its
                // parsed Markdown.
                let found = super::super::find::version(chat, key);
                // A chart of this reply under the pointer draws its readout.
                let chart = chat
                    .chart_hover
                    .as_ref()
                    .filter(|(id, _)| id.starts_with(key.as_str()));
                let version = (
                    text.as_str(),
                    false,
                    copied,
                    answer,
                    self.look,
                    found,
                    chart,
                );
                math_memo(format!("{key}-group"), text, version, || {
                    let body = rows::render_row(s, chat, row_, k);
                    match answer {
                        Some(a) => rows::with_actions(chat, key, text, false, a.fork, body, k),
                        // Words between steps (or a turn still working):
                        // no bar to copy or fork them. Same key, so the
                        // reply keeps its element when it becomes the answer.
                        None => col().key(format!("{key}-group")).w_full().child(body),
                    }
                })
            }
            // A person's message changes only with its words, files, steer
            // mark, copy check and the look: keep it built.
            Row::User {
                key, text, pending, ..
            } => {
                let version = (
                    user_version(chat, row_, self.look),
                    super::super::find::version(chat, key),
                );
                if !*pending && !text.is_empty() {
                    memo(format!("{key}-group"), version, || {
                        rows::with_actions(
                            chat,
                            key,
                            text,
                            true,
                            None,
                            rows::render_row(s, chat, row_, k),
                            k,
                        )
                    })
                } else {
                    memo(format!("{key}-user"), version, || {
                        rows::render_row(s, chat, row_, k)
                    })
                }
            }
            // A subagent row changes only with its task: keep it built.
            Row::Subagent { task, preview, .. } => memo(
                format!("subagent-{}", task.task_id),
                (
                    super::super::orchestration::subagent_version(task, preview.as_deref()),
                    self.look,
                ),
                || rows::render_row(s, chat, row_, k),
            ),
            // Commentary: subdued, never answer-weight. The bubble's own key,
            // so text that turns into commentary keeps its element and
            // neither re-parses nor fades in again.
            // Commentary only changes with its text and the look: keep its
            // parsed Markdown across the pacer's re-folds.
            Row::Narration { key, text } => math_memo(
                format!("{key}-commentary"),
                text,
                (
                    text.as_str(),
                    self.look,
                    super::super::find::version(chat, key),
                ),
                || super::super::visual::commentary(s, id, key, text, k),
            ),
            Row::Question {
                key,
                run_id,
                gate_ref,
                form,
                state,
            } => question_form::render_question(s, chat, key, run_id, gate_ref, form, *state, k),
            _ => rows::render_row(s, chat, row_, k),
        }
    }
}

/// [`memo`] for a row of Markdown that may hold math. A formula typesets off
/// the main thread and shows its source until it is ready, so such a row
/// also keys on rune-kit's math version for it: it builds once more when a
/// formula it drew finishes. Rows without math skip the lookup.
fn math_memo<V: std::hash::Hash>(
    key: String,
    text: &str,
    version: V,
    build: impl FnOnce() -> El,
) -> El {
    if !rune_kit::math::may_have_math(text) {
        return memo(key, version, build);
    }
    let math = rune_kit::math::version(&key);
    let collect_key = key.clone();
    memo(key, (version, math), || {
        rune_kit::math::collect(&collect_key, build)
    })
}

/// What a person's message row shows, hashed for its memo: its words and
/// files (and which are being fetched), its steer mark, its copy check and
/// the look.
fn user_version(chat: &ChatState, row_: &Row, look: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    look.hash(&mut h);
    if let Row::User {
        key,
        text,
        pending,
        attachments,
        steer,
        scheduled,
    } = row_
    {
        (key, text, pending, scheduled).hash(&mut h);
        for a in attachments {
            (&a.message_id, &a.id, &a.filename, a.size, &a.local_path).hash(&mut h);
            chat.downloading.contains(&a.id).hash(&mut h);
        }
        steer
            .as_ref()
            .map(|m| (m.waiting, m.continues, m.continued_ms))
            .hash(&mut h);
        chat.copied
            .as_ref()
            .is_some_and(|(c, _)| c == key)
            .hash(&mut h);
    }
    h.finish()
}

/// `chat`'s answers ([`answers`]), worked out once per item list: the view
/// runs far more often than the fold.
fn answers_for(chat: &ChatState) -> Rc<Vec<Option<Answer>>> {
    let mut cache = chat.answers.borrow_mut();
    if let Some((items, answers)) = cache.as_ref()
        && Rc::ptr_eq(items, &chat.items)
    {
        return Rc::clone(answers);
    }
    let answers = Rc::new(answers(&chat.items));
    *cache = Some((Rc::clone(&chat.items), Rc::clone(&answers)));
    answers
}

/// A stopped turn's answer: the reply that carries the copy and fork bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Answer {
    /// The run "fork from here" cuts after (1-based, counted by prompts and
    /// steers, as the backend counts its user messages); `None` on a reply
    /// borrowed from another thread.
    pub fork: Option<u32>,
}

/// Which rows are a turn's answer, its last reply, once the turn has
/// stopped: only those get the copy and fork bar. Words the agent says
/// between steps get none, and nothing of a turn still working does. A steer
/// stays inside its turn, so the fork keeps the whole run, steers included.
/// The live turn is the one the fold put its working line under
/// (`flow::fold_turns`), so the bar follows what the transcript shows.
pub(super) fn answers(items: &[Item]) -> Vec<Option<Answer>> {
    let mut out = vec![None; items.len()];
    let mut run = 0u32;
    // The open turn: its answer so far (and whether it is borrowed), and
    // whether it is still working.
    let mut answer: Option<(usize, bool)> = None;
    let mut working = false;
    let settle =
        |out: &mut Vec<Option<Answer>>, answer: Option<(usize, bool)>, working: bool, run: u32| {
            if let Some((ix, borrowed)) = answer.filter(|_| !working) {
                out[ix] = Some(Answer {
                    fork: (!borrowed && run > 0).then_some(run),
                });
            }
        };
    for (ix, item) in items.iter().enumerate() {
        match item.row() {
            Some(Row::User { key, steer, .. }) => {
                if steer.is_none() {
                    settle(&mut out, answer.take(), working, run);
                    working = false;
                }
                if !key.starts_with(PREFIX_KEY) {
                    run += 1;
                }
            }
            Some(Row::Assistant { key, .. }) => {
                answer = Some((ix, key.starts_with(PREFIX_KEY)));
            }
            // The working line right under a prompt marks its turn live; at
            // the end of the list (the run's prompt not loaded yet) it leaves
            // the turn above settled, as the fold does.
            None if matches!(item, Item::Working { .. })
                && ix.checked_sub(1).is_some_and(|p| {
                    matches!(items[p].row(), Some(Row::User { steer: None, .. }))
                }) =>
            {
                working = true;
            }
            _ => {}
        }
    }
    settle(&mut out, answer, working, run);
    out
}

/// An activity group folding open or shut (`motion::ROW_RESORT`'s time).
const FOLD: rune::Spring = crate::design::motion::ROW_RESORT;
/// How deep a folding group's moving edge feathers, in points.
const FOLD_FEATHER: f32 = 16.;

pub(super) fn transcript(s: &State, chat: &ChatState, k: &Kit) -> El {
    let items = chat.items.clone();
    let id = chat.thread_id.clone();
    let turn_start = items
        .iter()
        .rposition(|i| matches!(i.row(), Some(Row::User { .. })))
        .filter(|_| chat.reserve.is_some());
    let start_steer = turn_start
        .is_some_and(|ix| matches!(items[ix].row(), Some(Row::User { steer: Some(_), .. })));
    let answers = answers_for(chat);
    let reserve_h = reserve_height(chat);
    // While the reserve keeps room under it, the newest prompt is the turn's
    // anchor at the top of the list; once the answer fills the room the list
    // follows its end again.
    let anchor = turn_start
        .filter(|_| reserve_h > 0.)
        .map(|ix| row_key(items[ix].key()));
    let column = super::super::content_width(s);
    let count = items.len();
    let rows = Rc::new(Rows {
        thread: id.clone(),
        items,
        answers,
        turn_start,
        start_steer,
        outputs: chat.transcript.tool_outputs(),
        reserve_h,
        anchor,
        column,
        kit: k.clone(),
        look: look(s, column),
    });
    let keys = rows.clone();
    // The stack is the reading column (plus its gutters), centred in the
    // viewport: when the panel's width changes (a sidebar slide) the stack
    // travels as one element and its rows never shift sideways inside it.
    let stack = col()
        .key("transcript-rows")
        .w_full()
        .max_w(column + 2. * ROW_GUTTER)
        .growth(GrowthSpec::default())
        .whole_rows()
        .virtual_rows(
            count,
            ROW_ESTIMATE,
            move |_: &State, ix| Cow::Owned(keys.key(ix)),
            move |s: &State, ix| rows.build(s, ix),
        );
    let (layout_id, far_id) = (id.clone(), id.clone());
    let watch = chat.scroll_watch.clone();
    col()
        .key(transcript_key(&id))
        .w_full()
        .h_full()
        .min_h(0.)
        .items_center()
        .scroll(ScrollSpec { stick_bottom: true })
        .scroll_edge_fade(24.)
        .on_layout_tx(move |s: &mut State, r, tx| {
            let Some(c) = chat_for(s, &layout_id) else {
                return;
            };
            let [_, y, w, h] = r;
            if (c.list_height - h).abs() <= 0.5 && c.outline.viewport == [y, w, h] {
                tx.live_only();
                return;
            }
            c.list_height = h;
            c.outline.viewport = [y, w, h];
        })
        .on_scroll_offset(move |pos: rune::ScrollPos| {
            watch.offset.set(pos.offset[1]);
            match pos.source {
                // The reader's own scroll is the only thing that takes a
                // send's climb off the end (see `ScrollWatch::reader`).
                rune::ScrollSource::Direct => watch.reader.set(true),
                rune::ScrollSource::Momentum => {
                    let now = std::time::Instant::now();
                    let first = watch.momentum.get().map_or(now, |(f, _)| f);
                    watch.momentum.set(Some((first, now)));
                }
                _ => {}
            }
        })
        .on_far_from_bottom(160., move |s: &mut State, far| {
            if let Some(c) = chat_for(s, &far_id) {
                // Rune reports only crossings, so the flag always follows.
                c.far_from_bottom = far;
                // Back at the end: a held steer lets the list follow again.
                if !far {
                    c.steer_hold = false;
                }
                // On its way to the end the send's glide passes through
                // "far": the new prompt and its room can be taller than the
                // viewport. That is the climb itself, not the reader
                // leaving; landing reports "near" again.
                if far && !c.climbing() {
                    // Scrolled away (the wheel, a reveal): the climb is over.
                    c.climb_until = None;
                }
            }
        })
        .child(stack)
}

/// A fingerprint of what finished rows look like beyond their own content.
fn look(s: &State, column: f32) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.palette_rev.hash(&mut h);
    s.prefs.ui_font_size.to_bits().hash(&mut h);
    column.to_bits().hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use zlo_client::transcript::{SteerMark, ToolStatus};

    use super::*;

    fn user(key: &str, steer: bool) -> Item {
        Item::Row(Rc::new(Row::User {
            key: key.into(),
            text: key.into(),
            pending: false,
            attachments: Vec::new(),
            steer: steer.then(SteerMark::default),
            scheduled: None,
        }))
    }

    fn reply(key: &str) -> Item {
        Item::Row(Rc::new(Row::Assistant {
            key: key.into(),
            text: key.into(),
            streaming: false,
        }))
    }

    fn work(key: &str) -> Item {
        Item::Activity {
            key: key.into(),
            rows: Rc::new(vec![Rc::new(Row::Tool {
                key: key.into(),
                title: "Ran ls".into(),
                detail: None,
                status: ToolStatus::Completed,
                reason: None,
            })]),
            live: false,
        }
    }

    /// The keys that offer "fork from here", with their run.
    fn forks(items: &[Item]) -> Vec<(String, u32)> {
        answers(items)
            .into_iter()
            .zip(items)
            .filter_map(|(a, item)| a?.fork.map(|r| (item.key().to_string(), r)))
            .collect()
    }

    /// The keys that carry the copy and fork bar at all.
    fn bars(items: &[Item]) -> Vec<String> {
        answers(items)
            .into_iter()
            .zip(items)
            .filter_map(|(a, item)| a.map(|_| item.key().to_string()))
            .collect()
    }

    fn fork(key: &str, run: u32) -> (String, u32) {
        (key.to_string(), run)
    }

    /// The words a run says between its steps are not its answer: only the
    /// last reply of a stopped turn offers a fork, never one still working,
    /// never a row borrowed from another thread.
    #[test]
    fn only_a_stopped_runs_answer_offers_a_fork() {
        let settled = vec![
            user(&format!("{PREFIX_KEY}p"), false),
            reply(&format!("{PREFIX_KEY}a")),
            user("p1", false),
            reply("p1-look"),
            work("w1"),
            reply("p1-read"),
            work("w2"),
            reply("p1-answer"),
        ];
        assert_eq!(forks(&settled), [fork("p1-answer", 1)]);
        // The words between steps get no bar at all, not even copy; a
        // borrowed answer keeps its copy without a fork.
        assert_eq!(
            bars(&settled),
            [format!("{PREFIX_KEY}a"), "p1-answer".into()]
        );

        // The live turn: the fold's working line under its prompt.
        let mut live = settled.clone();
        live.extend([
            user("p2", false),
            Item::Working { waits: false },
            reply("p2-look"),
            work("w3"),
            reply("p2-mid"),
        ]);
        assert_eq!(forks(&live), [fork("p1-answer", 1)]);
        assert!(!bars(&live).iter().any(|k| k.starts_with("p2")));
        // Stopped, its last reply is the answer.
        live.retain(|i| !matches!(i, Item::Working { .. }));
        assert_eq!(forks(&live), [fork("p1-answer", 1), fork("p2-mid", 2)]);

        // A run whose prompt has not loaded: the working line sits at the
        // end, and the turn above keeps its fork.
        let mut early = settled.clone();
        early.push(Item::Working { waits: false });
        assert_eq!(forks(&early), [fork("p1-answer", 1)]);
    }

    /// A steer is part of its run: while the run works nothing before or
    /// after it offers a fork, and once it stops the one fork keeps the
    /// whole run, the steer included, even when no words follow the steer.
    #[test]
    fn a_steer_stays_inside_its_runs_fork() {
        let base = vec![user("p1", false), reply("p1-answer"), user("p2", false)];
        let mut running = base.clone();
        running.extend([
            Item::Working { waits: false },
            reply("p2-suite"),
            user("s", true),
            work("w"),
        ]);
        assert_eq!(forks(&running), [fork("p1-answer", 1)]);

        running.retain(|i| !matches!(i, Item::Working { .. }));
        assert_eq!(forks(&running), [fork("p1-answer", 1), fork("p2-suite", 3)]);

        running.push(reply("s-answer"));
        assert_eq!(forks(&running), [fork("p1-answer", 1), fork("s-answer", 3)]);
    }
}
