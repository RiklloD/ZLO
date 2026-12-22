//! Find in the open thread (⌘F): a small bar over the transcript's top
//! right corner searches what the transcript shows, marks every match in
//! place and steps between them (Return and ⇧Return, or the arrows), with
//! the one it is on drawn stronger and scrolled into view. Escape closes it.
//!
//! It searches the rows on screen as top-level messages (yours, replies and
//! commentary); steps folded away under a turn's "Worked for…" line are not
//! opened. Replies are searched as rune-kit's Markdown renders them
//! (`markdown::find`), so a match across bold or a link still counts, and
//! the same ranges go to `Markdown::highlights` when a row builds
//! (`chat::visual`).

use std::ops::Range;
use std::rc::Rc;

use rune::{El, Key, KeyEvent, TextEdit, Tx, icon, row, text};
use rune_kit::{Case, Kit, TextInput, markdown};
use zlo_client::transcript::Row;

use super::{ChatState, Item, chat_for, file_links, flow};
use crate::design::motion;
use crate::icons;
use crate::state::State;

/// The key the current match carries (`markdown::Highlight::key`), for the
/// scroll that brings it into view.
const CURRENT_KEY: &str = "find-current";
const BAR_WIDTH: f32 = 300.;

#[derive(Default)]
pub(crate) struct FindState {
    pub(crate) edit: TextEdit,
    /// The query as last searched, trimmed.
    query: String,
    /// Each row with matches, in transcript order: its key and how many.
    hits: Vec<(String, usize)>,
    /// The match the bar is on, counted across `hits`.
    current: usize,
    /// The item list `hits` was counted over (by pointer).
    items: Option<Rc<Vec<Item>>>,
    /// Frames left to try scrolling the current match into view: its row
    /// may only mount the frame after the list scrolled to it.
    reveal: u8,
}

impl FindState {
    fn total(&self) -> usize {
        self.hits.iter().map(|(_, n)| n).sum()
    }

    /// The row the current match is in, and its place among that row's.
    fn current_in_row(&self) -> Option<(&str, usize)> {
        let mut left = self.current;
        for (key, n) in &self.hits {
            if left < *n {
                return Some((key, left));
            }
            left -= n;
        }
        None
    }
}

/// ASCII-lowercased, so byte offsets stay those of `text`.
fn plain_matches(text: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let (hay, needle) = (text.to_ascii_lowercase(), query.to_ascii_lowercase());
    hay.match_indices(&needle)
        .map(|(at, m)| at..at + m.len())
        .collect()
}

/// The Markdown source a settled reply's prose is drawn from.
fn prose_source(text: &str, streaming: bool) -> std::borrow::Cow<'_, str> {
    if streaming {
        text.into()
    } else {
        file_links::link_paths(text).into()
    }
}

/// How many matches a row shows.
fn count(row: &Row, query: &str) -> usize {
    // Cheap first: most rows don't hold the query at all. (A match split by
    // formatting, `**wor**ld`, is missed here; the price of not parsing
    // every reply on every keystroke.)
    let holds = |text: &str| {
        text.to_ascii_lowercase()
            .contains(&query.to_ascii_lowercase())
    };
    match row {
        Row::User { text, .. } if holds(text) => plain_matches(text, query).len(),
        Row::Assistant {
            text, streaming, ..
        } if holds(text) => {
            if text.contains("```visual") {
                zlo_client::visual::split(text, *streaming)
                    .iter()
                    .map(|segment| match segment {
                        zlo_client::visual::Segment::Text(t) => {
                            markdown_count(t, *streaming, query)
                        }
                        _ => 0,
                    })
                    .sum()
            } else {
                markdown_count(text, *streaming, query)
            }
        }
        Row::Narration { text, .. } if holds(text) => markdown_count(text, false, query),
        _ => 0,
    }
}

/// Matches in a stretch of a reply's text: in its prose, not in the
/// structured blocks rune-kit draws (`chat::notes`), as `chat::visual`
/// marks them.
fn markdown_count(text: &str, streaming: bool, query: &str) -> usize {
    super::notes::prose_of(text)
        .iter()
        .map(|prose| {
            markdown::find(&prose_source(prose, streaming), query, Case::Insensitive).len()
        })
        .sum()
}

/// Search `chat` again for its field's text. The current match stays on its
/// number when the list only grew; a new query starts at the first.
fn search(chat: &mut ChatState) {
    let Some(find) = chat.find.as_mut() else {
        return;
    };
    let query = find.edit.text.trim().to_string();
    let fresh = query != find.query;
    find.query = query;
    find.items = Some(chat.items.clone());
    find.hits = if find.query.is_empty() {
        Vec::new()
    } else {
        chat.items
            .iter()
            .filter_map(|item| {
                let row = item.row()?;
                let n = count(row, &find.query);
                (n > 0).then(|| (row.key().to_string(), n))
            })
            .collect()
    };
    let total = find.total();
    if fresh {
        find.current = 0;
    } else if find.current >= total {
        find.current = total.saturating_sub(1);
    }
}

/// ⌘F: open the bar on the open thread (or put the keys back in it).
pub(crate) fn open(s: &mut State) {
    if s.page != crate::state::Page::Chat {
        return;
    }
    let Some(chat) = s.chat.as_mut() else { return };
    chat.composer.focused = false;
    let find = chat.find.get_or_insert_with(FindState::default);
    find.edit.focused = true;
    let end = find.edit.text.len();
    find.edit.set_selection(0, end);
}

/// Close the bar, handing the keys back to the composer. True when it was
/// open.
pub(crate) fn close(s: &mut State) -> bool {
    let Some(chat) = s.chat.as_mut() else {
        return false;
    };
    if chat.find.take().is_none() {
        return false;
    }
    chat.composer.focused = true;
    true
}

/// Move to the next (or previous) match, around the ends, and bring it
/// into view.
fn step(s: &mut State, thread: &str, forward: bool, tx: &mut Tx) {
    let Some(chat) = chat_for(s, thread) else {
        return;
    };
    let Some(find) = chat.find.as_mut() else {
        return;
    };
    let total = find.total();
    if total == 0 {
        return;
    }
    find.current = if forward {
        (find.current + 1) % total
    } else {
        (find.current + total - 1) % total
    };
    motion::tick(tx);
    reveal(chat, tx);
}

/// Scroll the list to the current match's row now, and to the match itself
/// over the next frames ([`poll`]).
fn reveal(chat: &mut ChatState, tx: &mut Tx) {
    let Some(find) = chat.find.as_mut() else {
        return;
    };
    let Some((key, _)) = find.current_in_row() else {
        return;
    };
    // Somewhere to go: a send's climb stops chasing the end.
    let target = super::view::row_key(key);
    find.reveal = 3;
    chat.climb_until = None;
    tx.scroll_into_view(target);
    tx.wake_after(std::time::Duration::ZERO);
}

/// Keep the matches in step with the transcript, and finish a reveal.
pub(crate) fn poll(s: &mut State, thread: &str, tx: &mut Tx) -> bool {
    let Some(chat) = chat_for(s, thread) else {
        return false;
    };
    let Some(find) = chat.find.as_mut() else {
        return false;
    };
    let mut changed = false;
    if !find
        .items
        .as_ref()
        .is_some_and(|i| Rc::ptr_eq(i, &chat.items))
    {
        let before = (find.total(), find.current);
        search(chat);
        let find = chat.find.as_ref();
        changed = find.is_some_and(|f| (f.total(), f.current) != before);
    }
    if let Some(find) = chat.find.as_mut()
        && find.reveal > 0
    {
        find.reveal -= 1;
        tx.scroll_center(CURRENT_KEY);
        if find.reveal > 0 {
            tx.wake_after(std::time::Duration::ZERO);
        }
    }
    changed
}

/// What a row's memo keys on while the bar is open: the query, and where
/// the current match sits when it is in this row.
pub(crate) fn version<'a>(chat: &'a ChatState, row_key: &str) -> Option<(&'a str, Option<usize>)> {
    let find = chat.find.as_ref().filter(|f| !f.query.is_empty())?;
    let current = find
        .current_in_row()
        .filter(|(key, _)| *key == row_key)
        .map(|(_, ix)| ix);
    Some((find.query.as_str(), current))
}

/// One match for `Markdown::highlights`: its source ranges and how it is
/// drawn.
pub(crate) type Mark = (Vec<Range<usize>>, markdown::Highlight);

/// The highlights for a piece of a reply's Markdown `source`: its matches,
/// the `base`-th of the row's being its first, with the current one drawn
/// stronger and keyed for the scroll. Also how many it found, for the next
/// piece's `base`.
pub(crate) fn marks(
    chat: Option<&ChatState>,
    row_key: &str,
    source: &str,
    base: usize,
) -> (Vec<Mark>, usize) {
    let Some((query, current)) = chat.and_then(|c| version(c, row_key)) else {
        return (Vec::new(), 0);
    };
    let found = markdown::find(source, query, Case::Insensitive);
    let n = found.len();
    let marks = found
        .into_iter()
        .enumerate()
        .map(|(ix, ranges)| {
            let mark = if current == Some(base + ix) {
                markdown::Highlight::current().key(CURRENT_KEY)
            } else {
                markdown::Highlight::new()
            };
            (ranges, mark)
        })
        .collect();
    (marks, n)
}

/// A person's own message with its matches marked.
pub(crate) fn mark_text(s: &State, chat: &ChatState, row_key: &str, words: &str, body: El) -> El {
    let Some((query, current)) = version(chat, row_key) else {
        return body;
    };
    let p = &s.palette;
    let marks = plain_matches(words, query)
        .into_iter()
        .enumerate()
        .map(|(ix, r)| {
            let strong = current == Some(ix);
            rune::TextHighlight::new(r, p.accent.alpha(if strong { 0.55 } else { 0.25 }))
        });
    body.text_highlights(marks)
}

fn on_key(s: &mut State, thread: &str, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match ev.key {
        Key::Escape => close(s),
        Key::Enter => {
            step(s, thread, !ev.mods.shift, tx);
            true
        }
        _ => false,
    }
}

/// The bar over the transcript's top right corner, while it is open.
pub(crate) fn bar(s: &State, chat: &ChatState, k: &Kit) -> Option<El> {
    let find = chat.find.as_ref()?;
    let p = &s.palette;
    let id = chat.thread_id.clone();
    let (edit_id, change_id, key_id) = (id.clone(), id.clone(), id.clone());
    let input = TextInput::new(&find.edit)
        .placeholder("Find in thread")
        .label("Find in thread")
        .width(None)
        .leading_icon(&icons::SEARCH)
        .leading_icon_size(14.)
        .plain()
        .on_edit(
            move |s: &mut State| match chat_for(s, &edit_id).and_then(|c| c.find.as_mut()) {
                Some(find) => &mut find.edit,
                None => super::orphan_edit(),
            },
        )
        .on_change(move |s: &mut State, _| {
            if let Some(chat) = chat_for(s, &change_id) {
                search(chat);
            }
        })
        .on_key(move |s: &mut State, ev, tx| on_key(s, &key_id, ev, tx))
        .build(k)
        .key("find-input");
    let total = find.total();
    let status = if find.query.is_empty() {
        String::new()
    } else if total == 0 {
        "No matches".to_string()
    } else {
        format!("{} of {total}", find.current + 1)
    };
    let arrow = |key: &str, glyph: &'static rune::Icon, tip: &str, forward: bool| {
        let id = id.clone();
        let mut b = row()
            .key(key.to_string())
            .role("button")
            .label(tip.to_string())
            .help(tip.to_string())
            .size(24., 24.)
            .center()
            .radius(6.)
            .child(icon(glyph, 14.).color(if total == 0 {
                p.text_faint
            } else {
                p.text_muted
            }));
        if total > 0 {
            b = b
                .hover(p.hover)
                .cursor(rune::Cursor::Pointer)
                .press_scale(motion::press())
                .on_press(move |s: &mut State, tx: &mut Tx| step(s, &id, forward, tx));
        }
        b
    };
    let close_btn = row()
        .key("find-close")
        .role("button")
        .label("Close")
        .help("Close (Esc)")
        .size(24., 24.)
        .center()
        .radius(6.)
        .hover(p.hover)
        .cursor(rune::Cursor::Pointer)
        .press_scale(motion::press())
        .child(icon(&icons::CLOSE, 14.).color(p.text_muted))
        .on_press(|s: &mut State| {
            close(s);
        });
    let card = row()
        .key("find-card")
        .w(BAR_WIDTH)
        .h(36.)
        .pl(4.)
        .pr(6.)
        .gap(2.)
        .center_y()
        .radius(10.)
        .continuous_corners()
        .border(1., p.border_strong)
        .shadow(6., 18., rune::Color::BLACK.alpha(0.25))
        // A press on an arrow keeps the keys in the field.
        .preserve_focus_on_press(true)
        .child(row().grow(1.).min_w(0.).child(input))
        .child(
            text(status)
                .key("find-count")
                .font(flow::type_at(s, 12., 16., 400.))
                .color(p.text_faint)
                .single_line(),
        )
        .child(arrow(
            "find-prev",
            &icons::CHEVRON_UP,
            zlo_client::mac_or!("Previous  ⇧↩", "Previous  Shift+Enter"),
            false,
        ))
        .child(arrow(
            "find-next",
            &icons::CHEVRON_DOWN,
            zlo_client::mac_or!("Next  ↩", "Next  Enter"),
            true,
        ))
        .child(close_btn);
    let card = crate::design::look::frost(card, p.surface_overlay);
    Some(
        row()
            .key("find-bar")
            .pin(None, Some(8.), Some(48.), None)
            .transition(motion::pop(-6.))
            .child(card),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat_with(rows: Vec<Row>) -> State {
        let mut s = super::super::fixtures::test_state();
        super::super::fixtures::chat(&mut s);
        let chat = s.chat.as_mut().expect("chat");
        chat.items = Rc::new(rows.into_iter().map(|r| Item::Row(Rc::new(r))).collect());
        s
    }

    fn user(key: &str, text: &str) -> Row {
        Row::User {
            key: key.into(),
            text: text.into(),
            pending: false,
            attachments: Vec::new(),
            steer: None,
            scheduled: None,
        }
    }

    fn reply(key: &str, text: &str) -> Row {
        Row::Assistant {
            key: key.into(),
            text: text.into(),
            streaming: false,
        }
    }

    fn type_query(s: &mut State, q: &str) {
        open(s);
        let chat = s.chat.as_mut().expect("chat");
        chat.find.as_mut().expect("find").edit.replace_text(q);
        search(chat);
    }

    #[test]
    fn matches_count_across_rows_and_step_around_the_ends() {
        let mut s = chat_with(vec![
            user("u1", "Where is the Dock spring?"),
            reply(
                "a1",
                "The **dock** spring lives in `motion`; the dock flies on it.",
            ),
            reply("a2", "Nothing here."),
        ]);
        type_query(&mut s, "dock");
        let id = s.chat.as_ref().expect("chat").thread_id.clone();
        let find = |s: &State| {
            let f = s.chat.as_ref().and_then(|c| c.find.as_ref()).expect("find");
            (
                f.total(),
                f.current,
                f.current_in_row().map(|(k, i)| (k.to_string(), i)),
            )
        };
        assert_eq!(find(&s), (3, 0, Some(("u1".into(), 0))));
        let mut tx = Tx::default();
        step(&mut s, &id, true, &mut tx);
        assert_eq!(find(&s), (3, 1, Some(("a1".into(), 0))));
        step(&mut s, &id, true, &mut tx);
        step(&mut s, &id, true, &mut tx);
        assert_eq!(find(&s).1, 0, "past the last match it starts over");
        step(&mut s, &id, false, &mut tx);
        assert_eq!(find(&s), (3, 2, Some(("a1".into(), 1))));
    }

    #[test]
    fn a_reply_marks_its_current_match_for_the_scroll() {
        let mut s = chat_with(vec![reply("a1", "one dock, two dock")]);
        type_query(&mut s, "dock");
        let id = s.chat.as_ref().expect("chat").thread_id.clone();
        let mut tx = Tx::default();
        step(&mut s, &id, true, &mut tx);
        let chat = s.chat.as_ref();
        let (marks, n) = marks(chat, "a1", "one dock, two dock", 0);
        assert_eq!(n, 2);
        assert_eq!(marks[0].1, markdown::Highlight::new());
        assert_eq!(marks[1].1, markdown::Highlight::current().key(CURRENT_KEY));
        assert_eq!(version(chat.expect("chat"), "a1"), Some(("dock", Some(1))));
        assert_eq!(version(chat.expect("chat"), "other"), Some(("dock", None)));
    }

    #[test]
    fn closing_clears_the_marks_and_returns_the_keys() {
        let mut s = chat_with(vec![reply("a1", "dock")]);
        type_query(&mut s, "dock");
        assert!(close(&mut s));
        let chat = s.chat.as_ref().expect("chat");
        assert!(version(chat, "a1").is_none());
        assert!(chat.composer.focused);
        assert!(!close(&mut s), "nothing left to close");
    }
}
