//! The page: the garden, the names in it, what lies over it, and the hands
//! on it.
//!
//! **One axis in, one axis round.** A scroll up or a pinch pulls the camera
//! into the planet under the pointer (else the nearest one), a scroll down
//! backs out; sideways, or a drag, circles the garden. Let go, the camera
//! goes on to the nearest whole place. All of it lands on `Live` values: no
//! hand builds the view until the camera arrives somewhere else.

use std::time::Duration;

use rune::{Cursor, Cx, El, GesturePhase, Phase, Tx, el};
use rune_kit::Kit;
use rune_kit::shell::TOOLBAR_HEIGHT;
use zlo_client::mission::AttentionItem;

use super::model::{self, NodeId};
use super::orrery::Look;
use super::{
    ambient, back, focus_profile, lively, names, nova, optics, overview, pane, panel_room, resized,
};
use super::{open_node, see, thread_of};
use crate::state::State;

/// A drag shorter than this is a click.
pub(super) const SLOP: f32 = 4.;
/// The garden runs on under the titlebar.
pub(super) const BAND: f32 = TOOLBAR_HEIGHT;
/// Points of scroll from the garden to a planet.
const DIVE: f32 = 250.;
/// Radians the garden turns for a point of scroll or of drag.
const TURN: f32 = 0.0046;
/// Between two notches of a mouse wheel that each move one level.
const NOTCH_REST: f64 = 0.22;
/// A scroll that rested this long is over: what comes next is a new one.
/// Not every touchpad says when the fingers land.
const SCROLL_REST: f64 = 0.28;

/// What the hand on the garden is doing.
#[derive(Debug, Default)]
pub struct Hand {
    /// This scroll goes round (`true`) or in and out, once it is clear.
    round: Option<bool>,
    /// The pull was let go: what its momentum still brings is spent.
    spent: bool,
    /// Fingers are on the pad: it says itself when they leave.
    touching: bool,
    /// When this scroll last moved.
    scrolled: f64,
    notched: f64,
    /// Bodies passed under the pointer in flight, and the view was not told.
    pub passing: bool,
    pub dragging: bool,
    was: f32,
}

/// The planet a pull goes into: the one under the pointer, else the nearest.
fn towards(s: &State) -> Option<String> {
    let m = &s.mission;
    match &m.hover {
        Some(NodeId::Profile(id)) => Some(id.clone()),
        _ => m.rig.front().map(str::to_string),
    }
}

/// The camera was let go between two places: go on to `level`.
pub(super) fn arrive(s: &mut State, level: u8, tx: &mut Tx) {
    tx.animated();
    match level {
        0 if s.mission.focus.is_some() => overview(s),
        1 if s.mission.focus.is_none() => {
            if let Some(id) = s.mission.rig.entered().map(str::to_string) {
                focus_profile(s, &id);
            }
        }
        // Out of a moon. A pull that began at the planet closes nothing.
        1 if s.mission.selected.is_some() => super::close_panels(s),
        _ => {}
    }
}

/// A press or a key sends the camera somewhere: a pull still in the hand
/// lets go, and what is left of that scroll is spent.
pub(super) fn hand_over(s: &mut State) {
    if s.mission.rig.drop_pull() {
        s.mission.hand.spent = true;
    }
}

fn pull(s: &mut State, by: f32, tx: &mut Tx) {
    let to = towards(s);
    let clock = tx.clock();
    if !s.mission.rig.pull(by, to.as_deref(), clock) {
        tx.live_only();
    }
    tx.wake_after(Duration::ZERO);
}

fn wheel(s: &mut State, e: rune::WheelEvent, tx: &mut Tx) -> bool {
    let clock = tx.clock();
    if !e.precise || e.notch {
        // A mouse wheel: a notch is a whole step in or out.
        if e.dx.abs() > e.dy.abs() {
            s.mission.rig.circle(-e.dx.signum() * 0.22, 0., true);
            s.mission.rig.let_go();
        } else if e.dy != 0. && clock - s.mission.hand.notched > NOTCH_REST {
            s.mission.hand.notched = clock;
            tx.animated();
            if e.dy < 0. {
                back(s);
            } else if s.mission.focus.is_none()
                && let Some(id) = towards(s)
            {
                focus_profile(s, &id);
            }
        }
        return true;
    }
    let hand = &mut s.mission.hand;
    let rested = clock - std::mem::replace(&mut hand.scrolled, clock) > SCROLL_REST;
    if !e.momentum {
        let began = e.phase == GesturePhase::Began;
        if began || (rested && !hand.touching) {
            hand.round = None;
            hand.spent = false;
        }
        hand.touching = (began || hand.touching) && e.phase != GesturePhase::Ended;
    }
    let round = match hand.round {
        Some(round) => round,
        None if e.dx.abs() + e.dy.abs() < 1. => {
            tx.live_only();
            return true;
        }
        None => *hand.round.insert(e.dx.abs() > e.dy.abs() * 1.2),
    };
    if round {
        s.mission.rig.circle(-e.dx * TURN, 0., false);
        s.mission.rig.let_go();
        tx.live_only();
        tx.wake_after(Duration::ZERO);
        return true;
    }
    if hand.spent {
        tx.live_only();
        return true;
    }
    if e.phase == GesturePhase::Ended && !e.momentum {
        hand.spent = true;
        if let Some(level) = s.mission.rig.released(clock, true) {
            arrive(s, level, tx);
        }
        return true;
    }
    pull(s, e.dy / DIVE, tx);
    true
}

/// A drag anywhere in the garden circles it, and tips it a little. Returns
/// whether the gesture ended as a press instead.
pub(super) fn dragged(s: &mut State, d: &rune::Drag, tx: &mut Tx) -> bool {
    let hand = &mut s.mission.hand;
    match d.phase {
        Phase::Down => {
            hand.dragging = false;
            hand.was = 0.;
            tx.live_only();
            false
        }
        Phase::Move => {
            if !hand.dragging && d.dx.abs().max(d.dy.abs()) <= SLOP {
                tx.live_only();
                return false;
            }
            // The first move closes the hand; the rest only turn the garden.
            if std::mem::replace(&mut hand.dragging, true) {
                tx.live_only();
            }
            let by = d.dx - hand.was;
            hand.was = d.dx;
            s.mission.rig.circle(-by * TURN, 0., false);
            s.mission.rig.tip(d.dy * 0.0016);
            tx.wake_after(Duration::ZERO);
            false
        }
        Phase::Up => {
            let turned = std::mem::take(&mut hand.dragging);
            if turned {
                s.mission.rig.coast(-d.velocity()[0] * TURN);
            } else {
                tx.live_only();
            }
            !turned && !d.cancelled()
        }
    }
}

/// What the page tells the rig this frame.
pub(super) fn frame(s: &mut State, clock: f64, tx: &mut Tx) -> bool {
    if s.mission.size[0] < 1. {
        return false;
    }
    let mut changed = false;
    if let Some(level) = s.mission.rig.released(clock, false) {
        s.mission.hand.spent = true;
        arrive(s, level, tx);
        changed = true;
    }
    if crate::design::look::motion_reduced() {
        s.mission.rig.still();
    }
    let p = &s.palette;
    let [w, h] = s.mission.size;
    let edges = edges(s);
    let attends = nova::attends(s);
    let line = if p.light {
        rune::Color::srgb(0x4a4238).alpha(0.42)
    } else {
        rune::Color::srgb(0xe9ddcb).alpha(0.30)
    };
    let lines = [
        line,
        optics::orange(p).alpha(0.7),
        optics::crimson(p).alpha(0.75),
    ];
    let (light, ground) = (p.light, p.bg);
    let room = nova::room(s);
    let (thinking, ambient) = (nova::thinking(s) && lively(s), ambient(s));
    let m = &mut s.mission;
    let (section, profiles) = (&m.section, &m.store.map.profiles);
    let stepped = m.rig.frame(
        &m.sky,
        &Look {
            size: [w, h + BAND],
            stage: [edges[0] + 24., BAND + 6., w - edges[1] + 24., room],
            focus: m.focus.as_deref(),
            selected: m.selected.as_ref(),
            hover: m.hover.as_ref(),
            hidden: &|x| {
                section.is_some() && profiles.get(x.index).is_none_or(|p| &p.section != section)
            },
            leaving: m.settling.as_ref().map(|(id, _)| id.as_str()),
            attends: attends.as_deref(),
            thinking,
            ambient,
            light,
            ground,
            lines,
        },
        clock,
    );
    if stepped.moving {
        tx.wake_after(Duration::ZERO);
    }
    if s.mission.hand.passing && !s.mission.rig.flying() {
        s.mission.hand.passing = false;
        changed = true;
    }
    changed | stepped.rebuild
}

/// The garden's left and right edges in page points: what a side panel
/// leaves of it.
pub(super) fn edges(s: &State) -> [f32; 2] {
    [0., s.mission.size[0] - panel_room(s)]
}

pub fn view(s: &State, cx: &mut Cx<State>, k: &Kit, _layer: &mut Vec<El>) -> El {
    // With no line to write on the garden has the keys: they never fall to
    // whichever button of the titlebar comes next.
    cx.no_focus_rescue();
    let m = &s.mission;
    let garden = el()
        .key("mc-garden-bleed")
        .pin(Some(0.), Some(-BAND), Some(0.), Some(0.))
        .inert()
        .child(m.rig.view());
    let hands = el()
        .key("mc-viewport")
        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
        .cursor(if m.hand.dragging {
            Cursor::Grabbing
        } else {
            Cursor::Default
        })
        .on_wheel(wheel)
        .on_magnify(|s: &mut State, e: rune::MagnifyEvent, tx: &mut Tx| {
            if e.phase == GesturePhase::Ended {
                let clock = tx.clock();
                if let Some(level) = s.mission.rig.released(clock, true) {
                    arrive(s, level, tx);
                }
            } else {
                pull(s, e.delta * 1.3, tx);
            }
            true
        })
        .on_pointer_move_local(|s: &mut State, e: rune::PointerEvent, tx: &mut Tx| {
            tx.live_only();
            if lively(s) && !s.fixture && !s.mission.hand.dragging {
                let (x, y) = (e.x / e.w.max(1.) - 0.5, e.y / e.h.max(1.) - 0.5);
                s.mission.rig.sway(x * 2., y * 2.);
                tx.wake_after(Duration::ZERO);
            }
        })
        .on_drag(|s: &mut State, d: &mut rune::Drag, tx: &mut Tx| {
            if dragged(s, d, tx) {
                // A press on bare sand steps one place back.
                tx.animated();
                back(s);
            }
        })
        .child(
            el().key("mc-links")
                .pin(Some(0.), Some(-BAND), Some(0.), Some(0.))
                .inert()
                .a11y_hidden()
                .live_shape(m.rig.links()),
        )
        .child(
            el().key("mc-names")
                .pin(Some(0.), Some(-BAND), Some(0.), Some(0.))
                .children(names::view(s))
                .children(nova::lantern(s)),
        );
    let mut page = el()
        .key("mission")
        .w_full()
        .h_full()
        .on_layout(|s: &mut State, rect: [f32; 4]| resized(s, [rect[2], rect[3]]))
        .child(garden)
        .child(hands);
    if let Some(side) = pane::view(s, k) {
        page = page.child(side);
    }
    page.children(super::drawer::view(s))
        .children(nova::view(s, k))
        .child(super::titlebar::band(s, k))
}

/// `Space`: go to the next thing that needs the person, oldest first, round
/// and round. The camera goes to its planet and its moon opens.
pub fn next_attention(s: &mut State, tx: &mut Tx) -> bool {
    // One stop per stack: three approvals of the same tool in one project
    // are one thing to look at.
    let items = &s.mission.store.map.attention;
    let stacks = model::stacks(items);
    if stacks.is_empty() {
        return false;
    }
    let after = s
        .mission
        .walked
        .as_ref()
        .and_then(|last| {
            stacks
                .iter()
                .position(|stack| stack.items.iter().any(|i| &items[*i].source_ref == last))
        })
        .map_or(0, |i| (i + 1) % stacks.len());
    let Some(item) = stacks[after].items.first().map(|i| items[*i].clone()) else {
        return false;
    };
    go_to_attention(s, &item, tx);
    true
}

/// Open the node an attention item sits on. It becomes the decision `Enter`
/// answers (where the rules allow a default at all).
pub(super) fn go_to_attention(s: &mut State, item: &AttentionItem, tx: &mut Tx) {
    tx.animated();
    let id = if s.mission.store.task(&item.thread_id).is_some() {
        NodeId::Task(item.thread_id.clone())
    } else {
        NodeId::Project(item.root_thread_id.clone())
    };
    if thread_of(s, &id).is_some() && s.mission.store.locate(&item.root_thread_id).is_some() {
        open_node(s, &id, tx);
    } else {
        focus_profile(s, &item.profile_id);
    }
    s.mission.walked = Some(item.source_ref.clone());
    // Nova looks where the person went.
    super::queue::spot_on(s, &item.source_ref);
    let now = s.mission.now_ms();
    see(s, &item.source_ref, now);
}
