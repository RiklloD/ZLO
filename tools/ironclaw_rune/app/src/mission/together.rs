//! Many results of one profile at once, a line for each: after a week away
//! an area is one look. A line opens its result whole, and closing it comes
//! back here (`round.rs`).

use rune::{Cursor, El, Tx, col, el, row, text};

use super::model::NodeId;
use super::{nova, optics, phrase, round, words};
use crate::design::motion;
use crate::state::State;

const LINE_H: f32 = 28.;
/// How many lines stand in the garden's foot, and in a low window.
const LINES: usize = 6;
const LINES_LOW: usize = 3;
/// How much of a line its name may take before it gives way to what came of
/// it.
const NAME: f32 = 0.44;

/// One of them.
pub(super) struct One {
    title: String,
    /// What came of it, in a sentence.
    said: String,
    read: bool,
    pub at: i64,
}

pub(super) fn one(s: &State, id: &NodeId) -> Option<One> {
    use zlo_client::mission::{MapProjectState, MapTaskState};
    let store = &s.mission.store;
    let (title, outcome, read, at) = match id {
        NodeId::Project(id) => {
            let p = store.project(id)?;
            let read = p.state == MapProjectState::CompleteRead;
            (&p.title, &p.outcome, read, p.last_activity_at)
        }
        NodeId::Task(id) => {
            let t = store.task(id)?;
            let read = t.state != MapTaskState::NewResult;
            (&t.title, &t.outcome, read, t.last_activity_at)
        }
        _ => return None,
    };
    Some(One {
        title: title.clone(),
        said: outcome.as_deref().map(words::told).unwrap_or_default().0,
        read,
        at,
    })
}

/// How many of `n` have a line of their own. One alone is not worth a line
/// that says there is one more.
pub(super) fn rows(s: &State, n: usize) -> usize {
    let most = if s.mission.size[1] < nova::LOW {
        LINES_LOW
    } else {
        LINES
    };
    if n <= most + 1 { n } else { most }
}

pub(super) fn height(s: &State, n: usize) -> f32 {
    let rows = rows(s, n);
    let more = usize::from(rows < n);
    (rows + more) as f32 * LINE_H
}

/// Under one another from the same edge, numbered.
pub(super) fn view(s: &State, ids: &[&NodeId], width: f32) -> El {
    let p = &s.palette;
    let rows = rows(s, ids.len());
    let lines = ids.iter().take(rows).enumerate();
    let lines = lines.filter_map(|(i, id)| Some(line(s, i + 1, id, one(s, id)?, width)));
    let more = ids.len() - rows;
    let more = (more > 0).then(|| {
        pressed(s, "more", "Go through them one by one".into())
            .child(number(s, ""))
            .child(
                text(format!("and {} more", phrase::count(more)))
                    .font(optics::line())
                    .color(p.text_faint)
                    .group_color(p.text),
            )
            .on_press(|s: &mut State, tx: &mut Tx| {
                round::one_by_one(s, tx);
            })
    });
    col()
        .key("mc-together")
        .items_start()
        .max_w(width)
        .role("group")
        .label("What came in")
        .children(lines)
        .children(more)
}

fn pressed(s: &State, key: &str, spoken: String) -> El {
    row()
        .key(format!("mc-together-{key}"))
        .h(LINE_H)
        .max_w_full()
        .px(10.)
        .gap(9.)
        .center_y()
        .radius(optics::CONTROL_RADIUS)
        .hover_group()
        .hover_fill(optics::wash(&s.palette))
        .press_scale(motion::press())
        .role("button")
        .cursor(Cursor::Pointer)
        .label(spoken)
}

fn number(s: &State, n: &str) -> El {
    el().w(9.).child(
        text(n.to_string())
            .font(optics::small())
            .color(s.palette.text_faint)
            .a11y_hidden(),
    )
}

fn line(s: &State, n: usize, id: &NodeId, one: One, width: f32) -> El {
    let p = &s.palette;
    let key = match id {
        NodeId::Project(id) | NodeId::Task(id) => id.clone(),
        id => id.key(),
    };
    let (over, open) = (id.clone(), id.clone());
    pressed(s, &key, format!("{}: {}", one.title, one.said))
        .on_hover_change(move |s: &mut State, inside, _: &mut Tx| {
            // Its moon answers as if the pointer were over it.
            let hover = &mut s.mission.hover;
            if inside {
                *hover = Some(over.clone());
            } else if hover.as_ref() == Some(&over) {
                *hover = None;
            }
        })
        .on_press(move |s: &mut State, tx: &mut Tx| super::open_node(s, &open, tx))
        .child(number(s, &n.to_string()))
        .child(
            el().max_w(width * NAME).child(
                text(one.title)
                    .font(optics::word())
                    .color(if one.read { p.text_muted } else { p.text })
                    .truncate(),
            ),
        )
        .child(
            el().shrink().min_w(0.).child(
                text(one.said)
                    .font(optics::line())
                    .color(p.text_muted)
                    .group_color(p.text)
                    .truncate(),
            ),
        )
}
