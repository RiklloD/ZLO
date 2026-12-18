//! Motion the map's agents cause, without commits.
//!
//! Rune lands a commit no input caused at once, and almost everything that
//! moves here is caused by an agent. So structure changes by ordinary
//! commits and motion runs on `Live` values: a node that entered is built
//! at scale 0 and its scale springs to 1; a node that moved is offset back
//! to where it was and springs home; a report travels along a link as one
//! spring.
//!
//! Three things repeat, each capped and each only while it means something:
//! the amber ping (a paced scale loop and an opacity cycle, 15 fps, while an
//! item is unseen), the planning ring (a dashed border whose phase this
//! module steps at 15 fps) and nothing else. With the window in the
//! background, the battery saver on or reduced motion asked for, none run.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use rune::{Color, Cycle, El, Live, LoopSpec, Spring, el};

use super::model::{Change, NodeId};

/// A node growing in, and moving to a new place.
const ENTER: Spring = Spring::new(0.38, 0.18);
const MOVE: Spring = Spring::new(0.45, 0.0);
/// A report along a link: out on a slow spring, back unseen.
const PULSE_OUT: Spring = Spring::new(0.7, 0.0);
const PULSE_FADE: Spring = Spring::new(0.5, 0.0);
const PULSE_HOLD: Duration = Duration::from_millis(160);

/// Frames a second for the ping and the planning ring.
pub const PACED_FPS: f32 = 15.;
const PACED_STEP: Duration = Duration::from_millis(66);
/// One ping: the ring grows from the dot and fades.
const PING_PERIOD: f32 = 2.2;
const PING_FADE: &[(f32, f32)] = &[(0., 0.75), (1., 0.)];
/// Points of dash phase a second.
const DASH_SPEED: f32 = 14.;
pub const DASH: (f32, f32) = (3., 4.);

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

    /// Bind a node's element: it grows in and glides to a new place.
    pub fn bind(&self, node: El) -> El {
        node.live_scale(self.scale.smooth(ENTER))
            .live_offset(self.offset.smooth(MOVE))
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

pub struct Motion {
    nodes: HashMap<NodeId, NodeLive>,
    /// Nodes built at their start pose, to be let go on the next poll (a
    /// binding reads its value when the element mounts, so the target is
    /// set one frame later).
    pending: Vec<NodeId>,
    /// The planning rings' shared dash phase, and when it last stepped.
    dash: Live<f32>,
    dash_stepped: Option<Instant>,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            nodes: HashMap::new(),
            pending: Vec::new(),
            dash: Live::new(0.),
            dash_stepped: None,
        }
    }
}

impl Motion {
    pub fn node(&self, id: &NodeId) -> Option<&NodeLive> {
        self.nodes.get(id)
    }

    /// Take a diff: entering nodes start small, moved ones start where they
    /// were, gone ones drop their values. Under reduced motion everything
    /// lands. Returns whether a poll must follow to let them go.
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
        !self.pending.is_empty()
    }

    /// Let the pending nodes go: each springs to its resting pose.
    pub fn release(&mut self) {
        for id in self.pending.drain(..) {
            if let Some(node) = self.nodes.get(&id) {
                node.scale.set(1.);
                node.offset.set([0., 0.]);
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

    /// A project folds into its core: `delta` away and down to nothing. The
    /// caller removes it from the map once [`SETTLE_TIME`] has passed.
    pub fn settle(&self, id: &NodeId, delta: [f32; 2]) {
        if let Some(node) = self.nodes.get(id) {
            node.offset.set(delta);
            node.scale.set(0.);
        }
    }

    /// Step the planning rings' dash phase if a paced frame is due. Returns
    /// how long until the next one.
    pub fn step_dash(&mut self, now: Instant) -> Duration {
        let since = self
            .dash_stepped
            .map_or(PACED_STEP, |at| now.saturating_duration_since(at));
        if since >= PACED_STEP {
            let step = since.min(PACED_STEP * 4).as_secs_f32() * DASH_SPEED;
            self.dash.set((self.dash.get() + step) % (DASH.0 + DASH.1));
            self.dash_stepped = Some(now);
            PACED_STEP
        } else {
            PACED_STEP - since
        }
    }

    /// The planning ring's loop stopped (nothing plans, or the window rests).
    pub fn rest_dash(&mut self) {
        self.dash_stepped = None;
    }

    /// A planning project's dashed ring, `d` points across.
    pub fn planning_ring(&self, key: String, d: f32, color: Color) -> El {
        el().key(key)
            .size(d, d)
            .radius(d / 2.)
            .border(1.25, color)
            .border_dash(DASH.0, DASH.1)
            .live_dash_phase(&self.dash)
            .inert()
    }
}

/// How long a settling project takes to reach its core.
pub const SETTLE_TIME: Duration = Duration::from_millis(380);

/// The amber ping behind an unseen attention dot: a ring `d` points across
/// that grows and fades, 15 times a second. `on` is false once the item is
/// seen, the window rests or motion is reduced: then there is no ring and
/// no frame is asked for.
pub fn ping(key: &str, d: f32, color: Color, on: bool) -> Option<El> {
    on.then(|| {
        el().key(format!("{key}-ping"))
            .size(d, d)
            .inert()
            .looping(LoopSpec::scale(f64::from(PING_PERIOD), 0., 1., 2.8).fps(PACED_FPS))
            .child(
                el().key(format!("{key}-ping-ring"))
                    .size(d, d)
                    .radius(d / 2.)
                    .border(1.25, color)
                    .cycle(Cycle {
                        period: PING_PERIOD,
                        phase: 0.,
                        stops: PING_FADE,
                        still: 0.,
                        fps: PACED_FPS,
                    }),
            )
    })
}
