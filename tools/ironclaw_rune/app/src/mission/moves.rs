//! What could follow a result: the words the person would most likely say to
//! it now, a press or a number key away. They are written on the thread's own
//! line, where they can be said better before `Enter` sends them.

use rune::{Cursor, El, Tx, col, el, row, text};
use zlo_client::mission::MapProjectState;

use super::model::NodeId;
use super::{optics, round, sheet};
use crate::design::motion;
use crate::state::State;

const STEP_H: f32 = 28.;

/// What could follow what came of `id`, while it rests and asks nothing.
pub(super) fn of<'a>(s: &'a State, id: &NodeId) -> &'a [String] {
    let store = &s.mission.store;
    let project = match id {
        NodeId::Project(id) => store.project(id),
        _ => None,
    };
    let rests = project.filter(|p| {
        matches!(
            p.state,
            MapProjectState::CompleteUnread | MapProjectState::CompleteRead
        ) && !store
            .map
            .attention
            .iter()
            .any(|a| a.root_thread_id == p.project_id)
    });
    rests.map_or(&[], |p| p.next.as_slice())
}

/// How tall [`view`] stands.
pub(super) fn height(s: &State, id: &NodeId) -> f32 {
    of(s, id).len() as f32 * STEP_H
}

/// One under the other, numbered like the answers to a question.
pub(super) fn view(s: &State, id: &NodeId) -> Option<El> {
    let p = &s.palette;
    let next = of(s, id);
    if next.is_empty() {
        return None;
    }
    let rows = next.iter().enumerate().map(|(i, words)| {
        let of = id.clone();
        row()
            .key(format!("mc-move-{}-{}", id.key(), i + 1))
            .h(STEP_H)
            .max_w_full()
            .px(10.)
            .gap(9.)
            .center_y()
            .radius(optics::CONTROL_RADIUS)
            .hover_group()
            .hover_fill(optics::wash(p))
            .press_scale(motion::press())
            .role("button")
            .cursor(Cursor::Pointer)
            .label(format!("Tell it: {words}"))
            .child(
                text((i + 1).to_string())
                    .font(optics::small())
                    .color(p.text_faint)
                    .a11y_hidden(),
            )
            .child(
                el().shrink().min_w(0.).child(
                    text(words.clone())
                        .font(optics::word())
                        .color(p.text_muted)
                        .group_color(p.text)
                        .truncate(),
                ),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                take(s, &of, i, tx);
            })
    });
    Some(
        col()
            .key(format!("mc-moves-{}", id.key()))
            .items_start()
            .max_w_full()
            .role("group")
            .label("What could follow")
            .children(rows),
    )
}

/// Write the `nth` on the line of what it is about.
fn take(s: &mut State, id: &NodeId, nth: usize, tx: &mut Tx) -> bool {
    let Some(words) = of(s, id).get(nth).cloned() else {
        return false;
    };
    tx.animated();
    if sheet::shown(s).as_ref() != Some(id) {
        super::open_node(s, id, tx);
    }
    let line = &mut s.mission.reply;
    if line.text.trim().is_empty() {
        line.replace_text(&words);
        sheet::write(s, "")
    } else {
        // What is being written stays, with this after it.
        sheet::write(s, &format!("\n{words}"))
    }
}

/// A number key: the move with that number, of the open sheet or of what is
/// being told on the way.
pub(super) fn take_number(s: &mut State, n: usize, tx: &mut Tx) -> bool {
    let about = sheet::shown(s).or_else(|| round::told_of(s));
    let Some(id) = about.filter(|id| !of(s, id).is_empty()) else {
        return false;
    };
    // The key is taken whether or not there are so many.
    take(s, &id, n.wrapping_sub(1), tx);
    true
}
