//! Motion the map's agents cause, without commits.
//!
//! Rune lands a commit no input caused at once, and almost everything that
//! moves here is caused by an agent. So structure changes by ordinary
//! commits and motion runs on `Live` values: a node that entered is built
//! at scale 0 and its scale springs to 1; a node that moved is offset back
//! to where it was and springs home; a report travels along a link as one
//! spring.
//!
//! Nothing here repeats. What happens is a finite event with an origin, a
//! path and a destination, and between events every state is still:
//!
//! - **A journey between tiers** ([`Journey`]): flying into a profile, its
//!   nodes mount at the size the painted tier drew them and grow on the
//!   camera's own spring, so the swap from paint to elements does not show;
//!   names wait for the branches and then come in one after another.
//!   Escape runs the same steps backwards.
//! - **Cues** on a node ([`Cue`]): a new branch unfolds from its core to
//!   its slot; finished work accelerates back into its core.
//! - **Flares** ([`Flare`]): the core taking a hit (a flash on it and a
//!   ring it sends out), and the light that runs out to a new slot: a few
//!   short-lived elements in the world layer, over the paint or the
//!   elements alike.
//!
//! A binding reads its value when its element mounts, so a node built at
//! its start pose is let go only once the frame that mounted it is on
//! screen ([`release_after_present`]). What waits for its moment (a hit
//! that lands after Nova's light has travelled) waits on its animation's
//! own delay, so it keeps to the frame clock. `poll` only ends what has
//! landed ([`land`]). Under reduced motion none of it runs.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use rune::{Anim, AnimExt, Color, Curve, Easing, El, Live, Spring, Tx, el};

use super::camera::FLY;
use super::model::{Change, NodeId};
use crate::state::State;

/// A node growing in, and moving to a new place.
const ENTER: Spring = Spring::new(0.38, 0.18);
const MOVE: Spring = Spring::new(0.45, 0.0);
/// A report along a link: out on a slow spring, back unseen.
const PULSE_OUT: Spring = Spring::new(0.7, 0.0);
const PULSE_FADE: Spring = Spring::new(0.5, 0.0);
const PULSE_HOLD: Duration = Duration::from_millis(160);

/// Frames a second the planning ring was once stepped at (kept for the
/// shared dash's pattern; nothing steps it now).
pub const DASH: (f32, f32) = (3., 4.);
/// The key of the flow's carrier among its siblings.
pub const FLOW_KEY: &str = "mc-flow";

/// How long a journey between tiers takes to land: the fly spring reads
/// as landed by 0.3 s.
pub const JOURNEY: Duration = Duration::from_millis(380);
/// Names wait for the branches: they start as the camera lands, one after
/// another, and are all in by about half a second.
const NAMES_AFTER: f32 = 0.2;
const NAME_STAGGER: f32 = 0.026;
const NAME_STAGGER_MAX: f32 = 0.16;
const NAME_IN: f32 = 0.16;
const NAME_OUT: f32 = 0.09;

/// A branch unfolding from its core to its slot.
const UNFOLD: Spring = Spring::new(0.5, 0.06);
/// Work drawn into its core: it accelerates in, as something taken.
const ABSORB: f32 = 0.34;
/// When a sent command's light reaches its profile (Nova's pulse, `bar.rs`).
const ARRIVE_AFTER: f32 = 0.5;
/// The branch leaves the core just after the hit.
const UNFOLD_AFTER: f32 = 0.58;
/// When the light that leaves the core with it has reached the new slot
/// (its unfold spring reads as landed about 0.4 s after it leaves): the
/// painted profile shows the new project from then.
const LANDS_AFTER: Duration = Duration::from_millis(1_000);
/// How long a cue or a flare is kept. Its motion runs on the frame clock
/// and is over (faded out, at rest) within a second; this ends on the wall
/// clock, so it keeps a wide margin: a spent flare is an unseen element
/// that draws nothing until it goes.
const CUE_TIME: Duration = Duration::from_secs(6);
/// A flare's hit ring, and the light that runs out to a new slot.
const FLARE_RING_D: f32 = 44.;
const FLARE_GROW: f32 = 0.42;
const FLARE_FADE: f32 = 0.36;
const FLARE_DOT_D: f32 = 6.;
const FLASH_D: f32 = 14.;

/// One node's live values.
pub struct NodeLive {
    scale: Live<f32>,
    offset: Live<[f32; 2]>,
    pulse_at: Live<[f32; 2]>,
    pulse_alpha: Live<f32>,
}

impl NodeLive {
    fn at_rest() -> Self {
        Self::starting(1.)
    }

    fn starting(scale: f32) -> Self {
        Self {
            scale: Live::new(scale),
            offset: Live::new([0., 0.]),
            pulse_at: Live::new([0., 0.]),
            pulse_alpha: Live::new(0.),
        }
    }

    /// Bind the report dot that travels this node's link.
    pub fn bind_pulse(&self, dot: El) -> El {
        dot.live_offset(
            self.pulse_at
                .smooth(PULSE_OUT)
                .rest_with(rune::Anim::INSTANT),
        )
        .live_opacity(self.pulse_alpha.smooth(PULSE_FADE))
    }
}

/// How a node moves while something happens to it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cue {
    /// A new branch: it leaves its core for its slot, after the hit.
    Unfold,
    /// Finished work drawn into its core.
    Absorb,
}

/// A flight between the tiers, and the profile whose elements stay while
/// it flies back out.
#[derive(Clone, Debug)]
struct Journey {
    leaving: Option<String>,
    /// The nodes that ride it.
    ids: Vec<NodeId>,
    until: Instant,
}

/// An event drawn over a painted profile: a ring the hit sends out from the
/// core, and the light that runs from the core to a new slot.
pub struct Flare {
    pub key: String,
    /// Seconds before it plays, from when it is let go.
    delay: f32,
    /// World points: the core, and where the light runs to.
    pub at: [f32; 2],
    pub to: Option<[f32; 2]>,
    grow: Live<f32>,
    shown: Live<f32>,
    gone: Live<f32>,
    travel: Live<[f32; 2]>,
}

pub struct Motion {
    nodes: HashMap<NodeId, NodeLive>,
    /// Nodes built at their start pose, to be let go once the frame that
    /// mounted them is on screen.
    pending: Vec<NodeId>,
    /// A release is already asked for.
    release_asked: bool,
    /// The planning rings' shared dash phase (still).
    dash: Live<f32>,
    /// What Nova's optic shader reads as its clock. Nothing steps it: the
    /// map does not breathe.
    clock: Live<f32>,
    /// The focused profile's names: 0 while its branches resolve, then 1.
    names: Live<f32>,
    journey: Option<Journey>,
    /// The profile last drawn as elements, as the last refit left it.
    pub(super) near: Option<String>,
    cues: HashMap<NodeId, Cue>,
    /// Projects a sent command just made, by profile: left out of the
    /// painted profile until the light reaches their slot.
    landing: HashMap<String, (Vec<String>, Instant)>,
    cues_until: Option<Instant>,
    flares: Vec<Flare>,
    /// Flares built since the last release.
    flares_pending: bool,
    serial: u64,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            nodes: HashMap::new(),
            pending: Vec::new(),
            release_asked: false,
            dash: Live::new(0.),
            clock: Live::new(0.),
            names: Live::new(1.),
            journey: None,
            near: None,
            cues: HashMap::new(),
            landing: HashMap::new(),
            cues_until: None,
            flares: Vec::new(),
            flares_pending: false,
            serial: 0,
        }
    }
}

impl Motion {
    pub fn node(&self, id: &NodeId) -> Option<&NodeLive> {
        self.nodes.get(id)
    }

    /// Bind a node's element: it grows in and glides to a new place, rides
    /// the camera's spring between the tiers, and moves as its cue says.
    pub fn bind(&self, id: &NodeId, node: El) -> El {
        let Some(live) = self.nodes.get(id) else {
            return node;
        };
        let absorb: Anim = Curve::tween(ABSORB, Easing::EASE_IN).into();
        let (scale, offset) = (&live.scale, &live.offset);
        match self.cues.get(id) {
            Some(Cue::Absorb) => node
                .live_scale(scale.smooth_with(absorb).rest_with(absorb))
                .live_offset(offset.smooth_with(absorb)),
            _ if self.journey.is_some() => node
                .live_scale(scale.smooth(FLY).rest(FLY))
                .live_offset(offset.smooth(MOVE)),
            Some(Cue::Unfold) => {
                let unfold = Anim::from(UNFOLD).delay(UNFOLD_AFTER);
                node.live_scale(scale.smooth_with(unfold).rest_with(unfold))
                    .live_offset(offset.smooth_with(unfold))
            }
            None => node
                .live_scale(scale.smooth(ENTER))
                .live_offset(offset.smooth(MOVE)),
        }
    }

    /// Bind `label` as the `rank`th name of the focused profile: in after
    /// the branches, one after another; out at once.
    pub fn name_fade(&self, rank: usize, label: El) -> El {
        let delay = NAMES_AFTER + (rank as f32 * NAME_STAGGER).min(NAME_STAGGER_MAX);
        label.live_opacity(
            self.names
                .smooth_with(Curve::tween(NAME_IN, Easing::EASE_OUT).delay(delay))
                .rest_with(Curve::tween(NAME_OUT, Easing::EASE_IN)),
        )
    }

    /// Take a diff: entering nodes start small, moved ones start where they
    /// were, gone ones drop their values. Under reduced motion everything
    /// lands. Returns whether a release must follow to let them go.
    pub fn apply(&mut self, changes: &[Change], reduced: bool) -> bool {
        for change in changes {
            match change {
                Change::Enter(id) => {
                    let start = if reduced { 1. } else { 0. };
                    self.nodes.insert(id.clone(), NodeLive::starting(start));
                    if !reduced {
                        self.pending.push(id.clone());
                    }
                }
                Change::Move { id, from, to } => {
                    let node = self
                        .nodes
                        .entry(id.clone())
                        .or_insert_with(NodeLive::at_rest);
                    if !reduced {
                        node.offset.snap([from[0] - to[0], from[1] - to[1]]);
                        self.pending.push(id.clone());
                    }
                }
                Change::Exit(id) => {
                    self.nodes.remove(id);
                    self.cues.remove(id);
                }
                Change::Update(_) => {}
            }
        }
        !self.pending.is_empty()
    }

    /// Nodes that exist without having entered (the first map) rest.
    pub fn ensure(&mut self, ids: impl IntoIterator<Item = NodeId>) {
        for id in ids {
            self.nodes.entry(id).or_insert_with(NodeLive::at_rest);
        }
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty() || self.flares_pending
    }

    /// Let the pending nodes go: each springs to its resting pose; the
    /// names come in; new flares run.
    pub fn release(&mut self) {
        self.release_asked = false;
        for id in self.pending.drain(..) {
            if let Some(node) = self.nodes.get(&id) {
                node.scale.set(1.);
                node.offset.set([0., 0.]);
            }
        }
        if self.journey.as_ref().is_some_and(|j| j.leaving.is_none()) {
            self.names.set(1.);
        }
        if std::mem::take(&mut self.flares_pending) {
            for flare in &self.flares {
                flare.grow.set(1.);
                flare.shown.set(1.);
                flare.gone.set(0.);
                if let Some(to) = flare.to {
                    flare.travel.set([to[0] - flare.at[0], to[1] - flare.at[1]]);
                }
            }
        }
    }

    /// A task did something: one dot travels `delta` (to its project) and
    /// fades. Nothing under reduced motion.
    pub fn pulse(&self, id: &NodeId, delta: [f32; 2], reduced: bool) {
        if reduced {
            return;
        }
        if let Some(node) = self.nodes.get(id) {
            node.pulse_at.pulse(delta, [0., 0.], PULSE_HOLD * 3);
            node.pulse_alpha.pulse(0.9, 0., PULSE_HOLD);
        }
    }

    /// Finished work is drawn into its core: each of `ids` (a project and
    /// its tasks) goes to its `delta` and down to nothing, accelerating, and
    /// the core at `core` takes the hit as they land. The caller removes
    /// them from the map once [`SETTLE_TIME`] has passed.
    pub fn settle(&mut self, ids: &[(NodeId, [f32; 2])], core: [f32; 2], now: Instant) {
        for (id, delta) in ids {
            if let Some(node) = self.nodes.get(id) {
                node.offset.set(*delta);
                node.scale.set(0.);
                self.cues.insert(id.clone(), Cue::Absorb);
            }
        }
        self.flare(core, None, ABSORB * 0.9);
        self.hold_cues(now);
    }

    /// A command reached the profile whose core is at `core`: the core
    /// takes the hit as Nova's light lands, and each new branch in `born`
    /// (node, its offset back to the core) unfolds from it to its slot just
    /// after.
    pub fn arrive(
        &mut self,
        profile_id: &str,
        core: [f32; 2],
        born: &[(NodeId, [f32; 2])],
        now: Instant,
    ) {
        let projects: Vec<String> = born
            .iter()
            .filter_map(|(id, _)| match id {
                NodeId::Project(project_id) => Some(project_id.clone()),
                _ => None,
            })
            .collect();
        if !projects.is_empty() {
            self.landing
                .insert(profile_id.to_string(), (projects, now + LANDS_AFTER));
        }
        // The light runs to the first new slot (its offset back is `-delta`).
        let to = born
            .first()
            .map(|(_, back)| [core[0] - back[0], core[1] - back[1]]);
        self.flare(core, to, ARRIVE_AFTER);
        for (id, back) in born {
            let Some(node) = self.nodes.get(id) else {
                continue;
            };
            // It waits at the core, and leaves it on its animation's delay.
            node.scale.snap(0.);
            node.offset.snap(*back);
            self.cues.insert(id.clone(), Cue::Unfold);
            if !self.pending.contains(id) {
                self.pending.push(id.clone());
            }
        }
        self.hold_cues(now);
    }

    /// A hit on the core at `at` (world points), `delay` seconds after it
    /// is let go, and the light running out `to` a new slot after it.
    fn flare(&mut self, at: [f32; 2], to: Option<[f32; 2]>, delay: f32) {
        self.serial += 1;
        self.flares.push(Flare {
            key: format!("mc-flare-{}", self.serial),
            delay,
            at,
            to,
            grow: Live::new(0.3),
            shown: Live::new(0.),
            gone: Live::new(1.),
            travel: Live::new([0., 0.]),
        });
        self.flares_pending = true;
    }

    fn hold_cues(&mut self, now: Instant) {
        let until = now + CUE_TIME;
        self.cues_until = Some(self.cues_until.map_or(until, |u| u.max(until)));
    }

    /// A flight into a profile begins: each of `nodes` (with the scale that
    /// matches what the painted tier drew) starts there and grows with the
    /// camera; the names wait. A profile that was flying back out goes on
    /// from where it is.
    pub fn promote(&mut self, profile_id: &str, nodes: &[(NodeId, f32)], now: Instant) {
        let resumed = self.leaving() == Some(profile_id);
        if !resumed {
            self.end_journey();
        }
        self.journey = Some(Journey {
            leaving: None,
            ids: nodes.iter().map(|(id, _)| id.clone()).collect(),
            until: now + JOURNEY,
        });
        if resumed {
            for (id, _) in nodes {
                if let Some(node) = self.nodes.get(id) {
                    node.scale.set(1.);
                }
            }
            self.names.set(1.);
            return;
        }
        for (id, start) in nodes {
            if let Some(node) = self.nodes.get(id) {
                node.scale.snap(*start);
                self.pending.push(id.clone());
            }
        }
        self.names.snap(0.);
    }

    /// A flight back out of `profile_id` begins: its names fold away, its
    /// nodes shrink with the camera to the size the painted tier draws them
    /// at, and its elements stay until the camera lands.
    pub fn leave(&mut self, profile_id: &str, nodes: &[(NodeId, f32)], now: Instant) {
        for (id, end) in nodes {
            if let Some(node) = self.nodes.get(id) {
                self.pending.retain(|p| p != id);
                node.scale.set(*end);
            }
        }
        // Names fold at once: laid out for where the camera is going, they
        // would only be in the way.
        self.names.snap(0.);
        self.journey = Some(Journey {
            leaving: Some(profile_id.to_string()),
            ids: nodes.iter().map(|(id, _)| id.clone()).collect(),
            until: now + JOURNEY,
        });
    }

    /// The profile whose elements stay while the camera flies back out.
    pub fn leaving(&self) -> Option<&str> {
        self.journey.as_ref().and_then(|j| j.leaving.as_deref())
    }

    /// Whether a flight between the tiers is on its way.
    pub fn journeying(&self) -> bool {
        self.journey.is_some()
    }

    /// Land a journey now (an instant refit, reduced motion): every node at
    /// rest, every name shown.
    pub fn end_journey(&mut self) {
        let Some(journey) = self.journey.take() else {
            return;
        };
        for id in &journey.ids {
            if let Some(node) = self.nodes.get(id) {
                node.scale.snap(1.);
            }
            self.pending.retain(|p| p != id);
        }
        self.names.snap(1.);
    }

    /// Flares over painted profiles, to draw.
    pub fn flares(&self) -> &[Flare] {
        &self.flares
    }

    /// End what has landed: a journey between the tiers, spent cues and
    /// flares. Returns whether the view must be built again, and the next
    /// deadline.
    fn land(&mut self, now: Instant) -> (bool, Option<Instant>) {
        let mut changed = false;
        if self.journey.as_ref().is_some_and(|j| j.until <= now) {
            if let Some(journey) = self.journey.take()
                && journey.leaving.is_some()
            {
                // Its elements go with this commit: they wait at rest for
                // the next flight in, and so do the names.
                for id in &journey.ids {
                    if let Some(node) = self.nodes.get(id) {
                        node.scale.snap(1.);
                    }
                }
                self.names.snap(1.);
            }
            changed = true;
        }
        let before = self.landing.len();
        self.landing.retain(|_, (_, until)| *until > now);
        changed |= self.landing.len() != before;
        if self.cues_until.is_some_and(|u| u <= now) {
            self.cues_until = None;
            self.cues.clear();
            self.flares.clear();
            changed = true;
        }
        let next = [self.journey.as_ref().map(|j| j.until), self.cues_until]
            .into_iter()
            .flatten()
            .chain(self.landing.values().map(|(_, until)| *until))
            .min();
        (changed, next)
    }

    /// The projects of `profile_id` still waiting for the light to land.
    pub fn landing(&self, profile_id: &str) -> Vec<String> {
        self.landing
            .get(profile_id)
            .map(|(ids, _)| ids.clone())
            .unwrap_or_default()
    }

    /// The planning dash's phase (still: a dashed ring says "not started").
    pub fn planning_ring(&self, key: String, d: f32, color: Color) -> El {
        el().key(key)
            .size(d, d)
            .radius(d / 2.)
            .border(1.25, color)
            .border_dash(DASH.0, DASH.1)
            .live_dash_phase(&self.dash)
            .inert()
    }

    /// What Nova's optic shader reads as its clock (still).
    pub fn clock(&self) -> &Live<f32> {
        &self.clock
    }
}

/// Let the pending nodes and flares go once the frame that mounted them is
/// on screen. `poll` calls this; one release is asked for at a time.
pub(super) fn release_after_present(s: &mut State, tx: &mut Tx) {
    let motion = &mut s.mission.motion;
    if !motion.has_pending() || motion.release_asked {
        return;
    }
    motion.release_asked = true;
    tx.after_presented(|s: &mut State, _, _: &mut Tx| s.mission.motion.release());
}

/// `poll`'s part: land journeys, drop spent cues and flares. Returns
/// whether the view changed, and when to look again.
pub(super) fn land(s: &mut State, now: Instant) -> (bool, Option<Instant>) {
    s.mission.motion.land(now)
}

/// How long a settling project takes to reach its core.
pub const SETTLE_TIME: Duration = Duration::from_millis(380);

/// The amber mark round an unseen attention dot: a crisp ring standing off
/// the dot, still. `on` is false once the item is seen: then there is no
/// ring. Unseen is unmistakable without moving.
pub fn ping(key: &str, d: f32, color: Color, on: bool) -> Option<El> {
    on.then(|| {
        let ring = d * 2.;
        let off = (ring - d) / 2.;
        el().key(format!("{key}-ping")).size(d, d).inert().child(
            el().key(format!("{key}-ping-ring"))
                .pin(Some(-off), Some(-off), None, None)
                .size(ring, ring)
                .radius(ring / 2.)
                .border(1.5, color.alpha(0.9)),
        )
    })
}

/// A working ring's mark: one arc of light that fades along its tail, on a
/// ring `d` points across and `width` thick, resting where `at` puts it
/// (radians from twelve o'clock). Still: work shows by the arc, not by
/// motion.
pub fn sheen(key: String, d: f32, width: f32, ink: Color, at: f32, _period: f64, _on: bool) -> El {
    let r = d / 2.;
    el().key(key)
        .size(d, d)
        .radius(r)
        .inert()
        .conic_gradient(
            [0.5, 0.5],
            at,
            [
                (0., ink.alpha(0.)),
                (0.55, ink.alpha(0.)),
                (0.9, ink.alpha(ink.a * 0.55)),
                (0.995, ink),
                (1., ink.alpha(0.)),
            ],
        )
        .cutout_circle([r, r], r - width - 0.5, r - width + 0.5)
}

/// The flow's carrier: an unseen point that rests at zero. Light no longer
/// runs along links by itself; a report travels its link once
/// ([`Motion::pulse`]).
pub fn flow(_period: f64, _on: bool) -> El {
    el().key(FLOW_KEY).size(1., 1.).inert()
}

/// A flare's elements, as world-layer children: a flash on the core and
/// the ring it sends out as it takes the hit, then the light that runs out
/// to the new slot. Each fades out by itself; `poll` removes them later.
pub fn flare_els(flare: &Flare, ink: Color) -> Vec<El> {
    let [x, y] = [
        super::camera::HALF + flare.at[0],
        super::camera::HALF + flare.at[1],
    ];
    let hit = flare.delay;
    let tween = |secs: f32, easing: Easing, delay: f32| Curve::tween(secs, easing).delay(delay);
    // A screen-sized mark centred on world point `(x, y)`.
    let mark = |key: String, d: f32| {
        el().key(key)
            .pin(Some(x - d / 2.), Some(y - d / 2.), None, None)
            .size(d, d)
            .screen_box(true)
            .inert()
    };
    let d = FLARE_RING_D;
    let ring = mark(format!("{}-ring", flare.key), d)
        .live_opacity(flare.shown.smooth_with(tween(0.04, Easing::EASE_OUT, hit)))
        .child(
            el().size(d, d)
                .radius(d / 2.)
                .border(1.5, ink)
                .live_scale(
                    flare
                        .grow
                        .smooth_with(tween(FLARE_GROW, Easing::EASE_OUT, hit))
                        .rest_with(Anim::INSTANT),
                )
                .live_opacity(flare.gone.smooth_with(tween(
                    FLARE_FADE,
                    Easing::EASE_IN,
                    hit + 0.06,
                ))),
        );
    // The core lights up and swells a little as the hit lands.
    let f = FLASH_D;
    let flash = mark(format!("{}-flash", flare.key), f)
        .live_opacity(flare.shown.smooth_with(tween(0.04, Easing::EASE_OUT, hit)))
        .child(
            el().size(f, f)
                .radius(f / 2.)
                .fill(Color::WHITE.mix(ink, 0.35))
                .shadow(0., 16., ink.alpha(0.9))
                .live_scale(
                    flare
                        .grow
                        .smooth_with(tween(0.16, Easing::EASE_OUT, hit))
                        .rest_with(Anim::INSTANT),
                )
                .live_opacity(
                    flare
                        .gone
                        .smooth_with(tween(0.3, Easing::EASE_IN, hit + 0.08)),
                ),
        );
    let mut out = vec![ring, flash];
    if flare.to.is_some() {
        let unfold = hit + (UNFOLD_AFTER - ARRIVE_AFTER);
        let dd = FLARE_DOT_D;
        out.push(
            mark(format!("{}-light", flare.key), dd)
                .live_offset(flare.travel.smooth_with(Anim::from(UNFOLD).delay(unfold)))
                .live_opacity(
                    flare
                        .shown
                        .smooth_with(tween(0.05, Easing::EASE_OUT, unfold)),
                )
                .child(
                    el().size(dd, dd)
                        .radius(dd / 2.)
                        .fill(Color::WHITE.mix(ink, 0.3))
                        .shadow(0., 10., ink.alpha(0.8))
                        .live_opacity(flare.gone.smooth_with(tween(
                            0.25,
                            Easing::EASE_IN,
                            unfold + 0.45,
                        ))),
                ),
        );
    }
    out
}
