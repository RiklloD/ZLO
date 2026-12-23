//! The scene's hold on the GPU: the picture of numbers, the sixteen vectors
//! the shader reads, and the element that shows it. Writing a frame touches
//! only `Live` values, so the garden moves without the view being built.

use std::sync::LazyLock;

use rune::{El, ElementShader, Live, Pixels, ShaderSpec, el};

use super::lens::Lens;
use super::pack::{self, Body};

const VECTORS: usize = 12;

static SPEC: LazyLock<ShaderSpec> = LazyLock::new(|| {
    // While the look is being worked on, a debug build takes the shader
    // from a file: one render is then a second, not a compile.
    #[cfg(debug_assertions)]
    if let Some(text) =
        std::env::var_os("ZLO_SCENE_WGSL").and_then(|p| std::fs::read_to_string(p).ok())
    {
        return ShaderSpec::new(text);
    }
    ShaderSpec::new(include_str!("orrery.wgsl"))
});

/// The light and the lantern this frame.
#[derive(Clone, Copy, Debug)]
pub struct Air {
    pub lamp: [f32; 3],
    pub lamp_r: f32,
    /// The lantern's colour (linear) and strength.
    pub warm: [f32; 3],
    pub power: f32,
    /// Its width and height against a ball, and how far its top leans.
    pub squash: [f32; 2],
    pub lean: [f32; 2],
    /// Thinking: where the rings of light are, and how strong.
    pub ripple: [f32; 2],
    /// How far out the lantern's light has got, while the app opens; 0 once
    /// it is everywhere.
    pub front: f32,
    /// The room's soft light on the bodies.
    pub key: f32,
    /// The room's floor (linear), and how far the garden goes.
    pub ground: [f32; 3],
    pub garden: f32,
    /// Where Nova looks (unit, over the floor) and how hard.
    pub beam: [f32; 3],
    pub foot: f32,
    pub orbits: [f32; 4],
    pub rake: f32,
    pub haze: f32,
    /// How much of the brass ring shows.
    pub ring: f32,
    /// How far the light running along the inlays has come.
    pub flow: f32,
    pub light: bool,
}

pub struct Scene {
    sheet: Pixels,
    params: [Live<[f32; 4]>; VECTORS],
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            sheet: Pixels::new(),
            params: std::array::from_fn(|_| Live::new([0.; 4])),
        }
    }
}

impl Scene {
    /// Show `bodies` through `lens` on a `size` page.
    pub fn write(&self, bodies: &[Body], lens: &Lens, size: [f32; 2], air: &Air) {
        pack::pack(&self.sheet, bodies, lens, size, air.lamp);
        let with = |v: [f32; 3], w: f32| [v[0], v[1], v[2], w];
        let rows = [
            with(lens.eye, lens.focal),
            with(lens.right, lens.center[0]),
            with(lens.up, lens.center[1]),
            with(lens.ahead, if air.light { 1. } else { 0. }),
            with(air.lamp, air.lamp_r),
            with(air.warm, air.power),
            [air.squash[0], air.squash[1], air.lean[0], air.lean[1]],
            [air.ripple[0], air.ripple[1], air.front, air.key],
            with(air.ground, air.garden),
            with(air.beam, air.foot),
            air.orbits,
            [air.rake, air.haze, air.flow, air.ring],
        ];
        for (live, row) in self.params.iter().zip(rows) {
            live.snap(row);
        }
    }

    pub fn view(&self) -> El {
        let mut shader = ElementShader::new(&*SPEC)
            .texture(&self.sheet)
            .hide_while_compiling();
        for live in &self.params {
            shader = shader.live_vec4(live);
        }
        el().key("mc-garden")
            .pin(Some(0.), Some(0.), Some(0.), Some(0.))
            .inert()
            .a11y_hidden()
            .shader(shader)
    }
}
