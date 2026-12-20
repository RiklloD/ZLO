//! Which task names a profile keeps. A profile with a few tasks names them
//! all. One with thirty cannot: the names would lie on each other and on the
//! nodes, and nothing could be read. So a crowded profile names only the
//! work that matters now (asking, running, newly back); the rest are their
//! dots, and say their name under the pointer. And at any size, a name that
//! still lies on another is dropped, the quietest first.

use zlo_client::mission::MapTaskState;

use super::labels::Rect;

/// The most tasks a profile shows with every name written out.
pub(super) const NAMES_FULL: usize = 12;
/// How far one name may lie on another, both ways, before one is dropped.
const CROWD: f32 = 3.;

/// How much a task's name matters now: 0 is work at rest.
pub(super) fn voice(state: MapTaskState) -> u8 {
    match state {
        MapTaskState::NeedsYou => 3,
        MapTaskState::Working => 2,
        MapTaskState::NewResult => 1,
        MapTaskState::Queued
        | MapTaskState::Limited
        | MapTaskState::Broken
        | MapTaskState::Done => 0,
    }
}

/// Whether `a` lies on `b` by more than a hair both ways.
pub(super) fn crowds(a: Rect, b: Rect) -> bool {
    a[2].min(b[2]) - a[0].max(b[0]) > CROWD && a[3].min(b[3]) - a[1].max(b[1]) > CROWD
}

/// A name in line to be kept or dropped.
pub(super) struct Spoken {
    pub rect: Rect,
    pub voice: u8,
    /// Under the pointer or selected: it stays whatever it covers.
    pub held: bool,
}

/// Which of `names` to drop so that none lies on another or on a `fixed`
/// room (a node, a project's name; `Some(i)` marks the node of name `i`,
/// which its own name may touch). The quietest go first, and of two alike
/// the later.
pub(super) fn dropped(names: &[Spoken], fixed: &[(Rect, Option<usize>)]) -> Vec<bool> {
    let mut out = vec![false; names.len()];
    let mut order: Vec<usize> = (0..names.len()).collect();
    order.sort_by_key(|&i| (names[i].voice, std::cmp::Reverse(i)));
    for &i in &order {
        if names[i].held {
            continue;
        }
        let rect = names[i].rect;
        let on_fixed = fixed
            .iter()
            .any(|(room, own)| *own != Some(i) && crowds(rect, *room));
        let on_name = names
            .iter()
            .enumerate()
            .any(|(j, other)| j != i && !out[j] && crowds(rect, other.rect));
        out[i] = on_fixed || on_name;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(x: f32, voice: u8) -> Spoken {
        Spoken {
            rect: [x, 0., x + 100., 18.],
            voice,
            held: false,
        }
    }

    #[test]
    fn of_two_names_on_each_other_the_quieter_goes() {
        let names = [name(0., 0), name(40., 3), name(300., 0)];
        assert_eq!(dropped(&names, &[]), [true, false, false]);
    }

    #[test]
    fn a_name_on_a_node_goes_unless_the_node_is_its_own() {
        let names = [name(0., 1), name(200., 1)];
        let node = [50., 0., 70., 18.];
        assert_eq!(dropped(&names, &[(node, None)]), [true, false]);
        assert_eq!(dropped(&names, &[(node, Some(0))]), [false, false]);
    }

    #[test]
    fn a_held_name_stays_and_what_it_covers_goes() {
        let mut names = [name(0., 0), name(40., 3)];
        names[0].held = true;
        assert_eq!(dropped(&names, &[]), [false, true]);
    }
}
