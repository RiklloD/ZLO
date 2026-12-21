//! The map's camera: a world layer moved with `El::live_offset` and scaled
//! with `El::live_scale_screen`, both bound to `Live` values.
//!
//! Panning, the wheel and a pinch write the values directly (they land in
//! the same frame, 1:1 with the fingers); `fly_to` sets them and the
//! bindings' spring carries the view there. None of it rebuilds the view.
//! Only a change of the semantic level (derived from the scale, with
//! hysteresis so a label never flickers at a boundary) asks for a commit.
//!
//! `rune_kit::zoom_pan::Canvas` is not used: it has no spring fly-to, scales
//! with a view property, and takes one padding for all four sides.

use rune::{El, Live, ScreenScale, Spring};

/// The world layer's side, in points. World `(0, 0)` is its middle.
pub const WORLD: f32 = 12_000.;
pub const HALF: f32 = WORLD / 2.;

pub const MIN_K: f32 = 0.18;
pub const MAX_K: f32 = 4.5;
/// The most the overview zooms in, and the most a focused profile does.
pub const OVERVIEW_MAX_K: f32 = 1.8;
pub const FOCUS_MAX_K: f32 = 3.1;

/// Below `L0_ENTER` profiles are a core, a ring and a name; back above
/// `L0_LEAVE` their projects show again.
const L0_ENTER: f32 = 0.42;
const L0_LEAVE: f32 = 0.47;
/// Above `L2_ENTER` one profile's nodes are real elements; below
/// `L2_LEAVE` it is painted again.
const L2_ENTER: f32 = 1.55;
const L2_LEAVE: f32 = 1.35;

/// The fly-to spring: quick, no bounce. Critically damped, it covers 95%
/// of the way in about 0.23 s and reads as landed by 0.3 s.
pub(super) const FLY: Spring = Spring::new(0.3, 0.0);
/// Where the spring counts as landed: half a point of offset, and a scale
/// step that moves the far edge of the stage by less than that. Without
/// these the last sub-pixel of a fly keeps drawing frames nobody can see.
const REST_OFFSET: f32 = 0.5;
const REST_SCALE: f32 = 0.0002;

/// How far away the map is seen from (the four distances).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    /// Everything: a core, a ring and a name per profile.
    L0,
    /// The overview.
    #[default]
    L1,
    /// One profile fills the stage.
    L2,
    /// A project or task is open.
    L3,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Self::L0 => "Everything",
            Self::L1 => "Overview",
            Self::L2 => "Profile",
            Self::L3 => "Sheet",
        }
    }
}

/// The level for scale `k`, coming from `prev`. `L3` is not a distance (a
/// node is open): it is set by the caller and kept while the scale stays in
/// the profile range.
pub fn level_for(prev: Level, k: f32) -> Level {
    match prev {
        Level::L0 if k > L0_LEAVE => level_for(Level::L1, k),
        Level::L0 => Level::L0,
        Level::L1 if k < L0_ENTER => Level::L0,
        Level::L1 if k > L2_ENTER => Level::L2,
        Level::L1 => Level::L1,
        Level::L2 | Level::L3 if k < L2_LEAVE => level_for(Level::L1, k),
        near => near,
    }
}

/// Room panels take from the stage, per side, in points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Insets {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

pub struct Camera {
    /// The world layer's offset in the viewport, and its scale.
    offset: Live<[f32; 2]>,
    scale: Live<f32>,
    /// Where the two are heading (what the handlers compute from).
    at: [f32; 2],
    k: f32,
    /// The viewport's size, from layout.
    pub viewport: [f32; 2],
    pub level: Level,
    /// The person moved the camera themselves: a resize no longer refits.
    pub touched: bool,
    /// The offset a drag started from.
    drag_from: Option<[f32; 2]>,
    /// A drag is moving the view (the hand is closed).
    pub panning: bool,
    /// 3D orbital angles for the overview planet system.
    yaw: f32,
    pitch: f32,
    orbit_zoom: f32,
    orbit_drag_from: Option<(f32, f32)>,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            offset: Live::new([0., 0.]),
            scale: Live::new(1.),
            at: [0., 0.],
            k: 1.,
            viewport: [0., 0.],
            level: Level::L1,
            touched: false,
            drag_from: None,
            panning: false,
            yaw: 0.,
            pitch: super::orbit::DEFAULT_PITCH,
            orbit_zoom: 1.,
            orbit_drag_from: None,
        }
    }
}

impl Camera {
    /// Bind the world layer: the values, smoothed by the fly spring. A
    /// `snap` (pan, wheel, pinch) passes straight through it. Strokes and
    /// text stay in screen units at every zoom.
    pub fn bind(&self, world: El) -> El {
        world
            .live_offset(self.offset.smooth(FLY).rest_within(REST_OFFSET))
            .live_scale_screen(
                self.scale.smooth(FLY).rest_within(REST_SCALE),
                ScreenScale::ALL,
            )
    }

    /// Bind an element that must move exactly as the world does without
    /// being in it (Nova's eye): the same offset and scale, the same spring.
    pub fn bind_twin(&self, twin: El) -> El {
        twin.live_offset(self.offset.smooth(FLY).rest_within(REST_OFFSET))
            .live_scale(self.scale.smooth(FLY).rest_within(REST_SCALE))
    }

    pub fn k(&self) -> f32 {
        self.k
    }

    /// Where the world layer's corner is heading, in viewport points.
    #[cfg(test)]
    pub fn at(&self) -> [f32; 2] {
        self.at
    }

    /// The world point at viewport point `(x, y)`.
    pub fn world_at(&self, x: f32, y: f32) -> [f32; 2] {
        [
            (x - self.at[0]) / self.k - HALF,
            (y - self.at[1]) / self.k - HALF,
        ]
    }

    /// Where world point `pos` is in the viewport once the camera rests.
    pub fn screen_of(&self, pos: [f32; 2]) -> [f32; 2] {
        [
            self.at[0] + (HALF + pos[0]) * self.k,
            self.at[1] + (HALF + pos[1]) * self.k,
        ]
    }

    /// Show the world rectangle `[x0, y0, x1, y1]` centred in what `insets`
    /// leave of the viewport, no closer than `max_k`. `instant` lands it
    /// without the spring (the first frame, reduced motion).
    pub fn fly_to(&mut self, rect: [f32; 4], insets: Insets, max_k: f32, instant: bool) {
        let k = self.fit_k(rect, insets, max_k);
        self.fly_scaled(k, rect.map(|v| v * k), insets, instant);
    }

    /// What `insets` leave of the viewport: `[width, height]`.
    pub fn free(&self, insets: Insets) -> [f32; 2] {
        [
            (self.viewport[0] - insets.left - insets.right).max(1.),
            (self.viewport[1] - insets.top - insets.bottom).max(1.),
        ]
    }

    /// The scale at which world rectangle `rect` just fits what `insets`
    /// leave, no closer than `max_k`.
    pub fn fit_k(&self, rect: [f32; 4], insets: Insets, max_k: f32) -> f32 {
        let [free_w, free_h] = self.free(insets);
        let (w, h) = ((rect[2] - rect[0]).max(1.), (rect[3] - rect[1]).max(1.));
        (free_w / w).min(free_h / h).clamp(MIN_K, max_k)
    }

    /// Go to scale `k` with `rect` centred in what `insets` leave. `rect`
    /// is in scaled points (world points times `k`), so it can hold things
    /// that keep their screen size, such as names.
    pub fn fly_scaled(&mut self, k: f32, rect: [f32; 4], insets: Insets, instant: bool) {
        let [free_w, free_h] = self.free(insets);
        let (cx, cy) = ((rect[0] + rect[2]) / 2., (rect[1] + rect[3]) / 2.);
        self.k = k;
        self.at = [
            insets.left + free_w / 2. - cx - HALF * k,
            insets.top + free_h / 2. - cy - HALF * k,
        ];
        if instant {
            self.offset.snap(self.at);
            self.scale.snap(self.k);
        } else {
            self.offset.set(self.at);
            self.scale.set(self.k);
        }
    }

    /// Scale by `factor` keeping the world point under viewport point
    /// `(x, y)` where it is. Lands at once, or glides there when `eased` (a
    /// wheel's notch): offset and scale ride the same spring, so the point
    /// under the pointer stays put on the way. Returns the level it leads to.
    pub fn zoom_about(&mut self, x: f32, y: f32, factor: f32, eased: bool) -> Level {
        if !factor.is_finite() || factor <= 0. {
            return self.level;
        }
        let k = (self.k * factor).clamp(MIN_K, MAX_K);
        let world = [(x - self.at[0]) / self.k, (y - self.at[1]) / self.k];
        self.at = [x - world[0] * k, y - world[1] * k];
        self.k = k;
        self.touched = true;
        if eased {
            self.offset.set(self.at);
            self.scale.set(self.k);
        } else {
            self.offset.snap(self.at);
            self.scale.snap(self.k);
        }
        level_for(self.level, k)
    }

    /// Move the view by `(dx, dy)` points. Lands at once.
    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        self.at = [self.at[0] + dx, self.at[1] + dy];
        self.touched = true;
        self.offset.snap(self.at);
    }

    /// A press that may become a drag: remember where the view was.
    pub fn begin_drag(&mut self) {
        self.drag_from = Some(self.at);
        self.panning = false;
    }

    /// The pointer has travelled `(dx, dy)` since the press: the view goes
    /// with it, at once. Returns whether this move began the pan.
    pub fn drag_to(&mut self, dx: f32, dy: f32) -> bool {
        let Some(from) = self.drag_from else {
            return false;
        };
        let began = !self.panning;
        self.at = [from[0] + dx, from[1] + dy];
        self.touched = true;
        self.panning = true;
        self.offset.snap(self.at);
        began
    }

    /// The press ended. Returns whether it had moved the view.
    pub fn end_drag(&mut self) -> bool {
        self.drag_from = None;
        self.orbit_drag_from = None;
        std::mem::take(&mut self.panning)
    }

    pub fn orbit_yaw(&self) -> f32 {
        self.yaw
    }

    pub fn orbit_pitch(&self) -> f32 {
        self.pitch
    }

    pub fn orbit_zoom(&self) -> f32 {
        self.orbit_zoom
    }

    pub fn orbit_by(&mut self, dyaw: f32, dpitch: f32) {
        self.yaw = (self.yaw + dyaw).rem_euclid(std::f32::consts::TAU);
        self.pitch = (self.pitch + dpitch).clamp(super::orbit::MIN_PITCH, super::orbit::MAX_PITCH);
        self.touched = true;
    }

    pub fn orbit_zoom_by(&mut self, factor: f32) {
        if !factor.is_finite() || factor <= 0. {
            return;
        }
        self.orbit_zoom =
            (self.orbit_zoom * factor).clamp(super::orbit::MIN_ZOOM, super::orbit::MAX_ZOOM);
        self.touched = true;
    }

    pub fn begin_orbit_drag(&mut self) {
        self.orbit_drag_from = Some((self.yaw, self.pitch));
        self.panning = false;
    }

    pub fn drag_orbit_to(&mut self, dx: f32, dy: f32) -> bool {
        let Some((yaw0, pitch0)) = self.orbit_drag_from else {
            return false;
        };
        let began = !self.panning;
        self.yaw = (yaw0 + dx * 0.0055).rem_euclid(std::f32::consts::TAU);
        self.pitch =
            (pitch0 + dy * 0.0038).clamp(super::orbit::MIN_PITCH, super::orbit::MAX_PITCH);
        self.touched = true;
        self.panning = true;
        began
    }

    pub fn reset_orbit(&mut self) {
        self.yaw = 0.;
        self.pitch = super::orbit::DEFAULT_PITCH;
        self.orbit_zoom = 1.;
    }
}
