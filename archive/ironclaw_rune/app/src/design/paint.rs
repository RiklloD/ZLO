//! Wallpaper painting on the CPU, free of any UI toolkit so it runs on a
//! background thread (and in a plain test): a painted scene or a picture,
//! redrawn through one of Zeron's background effects. The app lays it over the
//! window at the opacity the person picked.
//!
//! Pure image code, no UI. The work happens once per wallpaper, area size or theme change; the
//! result is one static image in a `rune::Pixels`, nothing runs while idle.

use image::{Rgba, RgbaImage};

pub type Rgb = [f32; 3];

/// Painted scenes: (id, name). "auto" picks Sky on light and Dusk on dark.
pub const SCENES: [(&str, &str); 6] = [
    ("sky", "Sky"),
    ("dusk", "Dusk"),
    ("night", "Night"),
    ("alpenglow", "Alpenglow"),
    ("galaxy", "Galaxy"),
    ("nebula", "Nebula"),
];

/// Background effects: (id, name).
pub const EFFECTS: [(&str, &str); 5] = [
    ("none", "None"),
    ("dither", "Dither"),
    ("halftone", "Halftone"),
    ("ascii", "ASCII"),
    ("scanlines", "Scanlines"),
];

/// A floating-point picture, row-major.
#[derive(Clone)]
pub struct Canvas {
    pub w: u32,
    pub h: u32,
    pub(super) px: Vec<Rgb>,
}

impl Canvas {
    pub(super) fn new(w: u32, h: u32) -> Self {
        Self {
            w,
            h,
            px: vec![[0.; 3]; (w * h) as usize],
        }
    }

    pub fn from_image(img: &RgbaImage) -> Self {
        let mut c = Self::new(img.width(), img.height());
        for (i, p) in img.pixels().enumerate() {
            c.px[i] = [p[0] as f32 / 255., p[1] as f32 / 255., p[2] as f32 / 255.];
        }
        c
    }

    /// Opaque RGBA; the app sets the opacity when it draws the picture.
    pub fn to_image(&self) -> RgbaImage {
        let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
        RgbaImage::from_fn(self.w, self.h, |x, y| {
            let c = self.px[(y * self.w + x) as usize];
            Rgba([byte(c[0]), byte(c[1]), byte(c[2]), 255])
        })
    }

    fn at(&self, x: u32, y: u32) -> Rgb {
        self.px[(y * self.w + x) as usize]
    }

    /// Bilinear resample to `w`×`h`.
    fn resized(&self, w: u32, h: u32) -> Self {
        let mut out = Self::new(w, h);
        let (sx, sy) = (self.w as f32 / w as f32, self.h as f32 / h as f32);
        for y in 0..h {
            let fy = ((y as f32 + 0.5) * sy - 0.5).clamp(0., (self.h - 1) as f32);
            let (y0, ty) = (fy.floor() as u32, fy.fract());
            let y1 = (y0 + 1).min(self.h - 1);
            for x in 0..w {
                let fx = ((x as f32 + 0.5) * sx - 0.5).clamp(0., (self.w - 1) as f32);
                let (x0, tx) = (fx.floor() as u32, fx.fract());
                let x1 = (x0 + 1).min(self.w - 1);
                let top = mix(self.at(x0, y0), self.at(x1, y0), tx);
                let bottom = mix(self.at(x0, y1), self.at(x1, y1), tx);
                out.px[(y * w + x) as usize] = mix(top, bottom, ty);
            }
        }
        out
    }
}

/// Whether a scene holds detail finer than a point (stars, ridgelines), so
/// it gains from being painted in device pixels.
pub fn fine(id: &str) -> bool {
    matches!(id, "alpenglow" | "galaxy" | "nebula")
}

/// Paint a scene at `w`×`h`. Unknown ids paint Sky.
pub fn scene(id: &str, w: u32, h: u32) -> Canvas {
    let look = match id {
        "alpenglow" => return alpenglow(w, h),
        "galaxy" => return super::space::galaxy(w, h),
        "nebula" => return super::space::nebula(w, h),
        "dusk" => &DUSK,
        "night" => &NIGHT,
        _ => &SKY,
    };
    // Clouds are soft, so they are computed at half size and scaled up;
    // the effects then work at full size.
    let (hw, hh) = ((w / 2).max(2), (h / 2).max(2));
    let aspect = hw as f32 / hh as f32;
    let mut density = vec![0f32; (hw * hh) as usize];
    for y in 0..hh {
        for x in 0..hw {
            let (u, v) = (x as f32 / hw as f32, y as f32 / hh as f32);
            density[(y * hw + x) as usize] = clouds(u * aspect, v, look.seed) + framing(u, v);
        }
    }
    // Light falls from `sun`: a cloud is lit where density drops toward it.
    let reach = (hh as f32 * 0.025).max(1.);
    let (dx, dy) = (
        (look.sun[0] * reach).round() as i32,
        (look.sun[1] * reach).round() as i32,
    );
    let sample = |x: i32, y: i32| {
        let x = x.clamp(0, hw as i32 - 1) as u32;
        let y = y.clamp(0, hh as i32 - 1) as u32;
        density[(y * hw + x) as usize]
    };
    let mut small = Canvas::new(hw, hh);
    for y in 0..hh {
        let v = y as f32 / hh as f32;
        let sky = gradient(look.sky, v);
        for x in 0..hw {
            let d = sample(x as i32, y as i32);
            let alpha = smoothstep(0.52, 0.6, d);
            let lit =
                ((d - sample(x as i32 + dx, y as i32 + dy)) * 6. + look.ambient).clamp(0., 1.);
            let body = mix(look.shadow, look.lit, lit);
            let body = mix(body, look.glow, smoothstep(0.7, 1., lit) * 0.8);
            // Thin edges let the sky through, as in a painted cloud.
            let edge = smoothstep(0.6, 0.52, d) * 0.3;
            small.px[(y * hw + x) as usize] = mix(sky, mix(body, sky, edge), alpha);
        }
    }
    let mut out = small.resized(w, h);
    if look.stars {
        for y in 0..h {
            for x in 0..w {
                let n = hash(x as i32, y as i32, 7);
                if n > 0.9982 {
                    let v = y as f32 / h as f32;
                    let k = (n - 0.9982) / 0.0018 * smoothstep(0.7, 0.2, v);
                    let c = &mut out.px[(y * w + x) as usize];
                    // Stars hide behind clouds: only bright where the sky is dark.
                    let dark = 1. - luma(*c).min(1.) * 2.;
                    for ch in c.iter_mut() {
                        *ch += k * dark.max(0.);
                    }
                }
            }
        }
    }
    out
}

// Build the curves once per column. Keep the sun round even in a narrow
// sidebar by measuring its radius against the shorter side.
fn columns<F: Fn(f32) -> Rgb>(w: u32, h: u32, column: impl Fn(f32) -> F) -> Canvas {
    let mut c = Canvas::new(w, h);
    for x in 0..w {
        let shade = column((x as f32 + 0.5) / w as f32);
        for y in 0..h {
            let color = shade((y as f32 + 0.5) / h as f32);
            // A little grain breaks up long gradients, especially at low opacity.
            let grain = (hash(x as i32, y as i32, 82) - 0.5) * 0.025;
            c.px[(y * w + x) as usize] = color.map(|ch| (ch + grain).clamp(0., 1.));
        }
    }
    c
}

fn alpenglow(w: u32, h: u32) -> Canvas {
    let scale = w.min(h) as f32;
    columns(w, h, |u| {
        let x = (u - 0.69) * w as f32 / scale;
        let ridges = [
            (0.40, 0.16, [0.86, 0.29, 0.42]),
            (0.48, 0.12, [0.57, 0.18, 0.44]),
            (0.58, 0.09, [0.30, 0.12, 0.37]),
            (0.67, 0.06, [0.09, 0.07, 0.24]),
        ]
        .map(|(base, height, color)| {
            let rock = fbm(u * 6., base * 33., 8, 73);
            (
                base + height * (1.9 - 2. * rock - 2. * (0.69 - u).abs()),
                color,
            )
        });
        move |v| {
            // Mirror the ridges below the waterline and break up the reflection
            // with short horizontal ripples that grow toward the foreground.
            let water = (v - 0.71).max(0.);
            let ripple = noise(u * 47., v * 370., 33) - 0.5;
            let y = v - water * (2. + ripple * 0.27);
            let r = (x * x + ((y - 0.42) * h as f32 / scale).powi(2)).sqrt();
            let sky = gradient(
                &[
                    (0., [0.23, 0.12, 0.54]),
                    (0.29, [1., 0.32, 0.43]),
                    (0.54, [1., 0.76, 0.35]),
                    (0.71, [1., 0.91, 0.65]),
                ],
                y,
            );
            let mut c = mix(sky, [1., 0.81, 0.34], 0.75 / (1. + 9. * r * r));
            c = mix(c, [1., 0.98, 0.78], smoothstep(0.109, 0.106, r));
            for (edge, color) in ridges {
                let haze = smoothstep(edge, 0.76, y) * 0.28;
                c = mix(
                    c,
                    mix(color, sky, haze),
                    smoothstep(edge - 0.001, edge + 0.001, y),
                );
            }
            if water > 0. {
                c = mix(c, [0.12, 0.03, 0.32], water * 1.85);
                let path = 1. / (1. + (x * 11.).powi(2));
                c = mix(c, [1., 0.78, 0.38], path * (0.5 + ripple));
            }
            c
        }
    })
}

/// Redraw the picture through an effect id from [`EFFECTS`]. The effects
/// are Zeron's (`new_thread_background_effects.rs`, MIT), on our canvas.
pub fn effect(c: &mut Canvas, id: &str, light: bool) {
    match id {
        "dither" => dither(c),
        "halftone" => halftone(c, light),
        "scanlines" => scanlines(c, light),
        "ascii" => ascii(c, light),
        _ => {}
    }
}

/// Zeron's dither: one dot per 2×2 cell, lit at full saturation where the
/// color clears its Bayer threshold, nearly black where it does not. The
/// picture comes back as a field of glowing dots.
fn dither(c: &mut Canvas) {
    const BAYER: [[f32; 4]; 4] = [
        [0., 8., 2., 10.],
        [12., 4., 14., 6.],
        [3., 11., 1., 9.],
        [15., 7., 13., 5.],
    ];
    for y in (0..c.h).step_by(2) {
        for x in (0..c.w).step_by(2) {
            let src = c.at((x + 1).min(c.w - 1), (y + 1).min(c.h - 1));
            let threshold = BAYER[(y / 2 % 4) as usize][(x / 2 % 4) as usize];
            let peak = src[0].max(src[1]).max(src[2]).clamp(0., 1.);
            let bright = peak > (threshold + 0.5) / 16.;
            let gain = if bright {
                1. / peak.max(1. / 255.)
            } else {
                0.08
            };
            let dot = src.map(|ch| (ch * gain).clamp(0., 1.));
            for dy in 0..2.min(c.h - y) {
                for dx in 0..2.min(c.w - x) {
                    c.px[((y + dy) * c.w + x + dx) as usize] = dot;
                }
            }
        }
    }
}

/// Zeron's halftone: a dot per 4×4 cell, larger where the picture is
/// brighter (darker in light themes), laid 40 % over the picture itself.
fn halftone(c: &mut Canvas, light: bool) {
    let src = c.clone();
    let paper = if light { 1. } else { 0. };
    let at = |x: u32, y: u32| src.at(x.min(src.w - 1), y.min(src.h - 1));
    for y in (0..c.h).step_by(4) {
        for x in (0..c.w).step_by(4) {
            let l = luma(at(x, y)).clamp(0., 1.);
            let l = if light { 1. - l } else { l };
            let radius = 2. * (0.3 + 0.7 * l.sqrt());
            let dot = at(x + 2, y + 2);
            for dy in 0..4.min(c.h - y) {
                for dx in 0..4.min(c.w - x) {
                    let d = ((dx as f32 - 1.5).powi(2) + (dy as f32 - 1.5).powi(2)).sqrt();
                    let cover = (radius + 0.5 - d).clamp(0., 1.);
                    let s = src.at(x + dx, y + dy);
                    let i = ((y + dy) * c.w + x + dx) as usize;
                    c.px[i] = [0, 1, 2]
                        .map(|k| s[k] * 0.6 + (dot[k] * cover + paper * (1. - cover)) * 0.4);
                }
            }
        }
    }
}

/// Zeron's scanlines: every third row at half strength.
fn scanlines(c: &mut Canvas, light: bool) {
    for y in (0..c.h).step_by(3) {
        for x in 0..c.w {
            let p = &mut c.px[(y * c.w + x) as usize];
            for ch in p.iter_mut() {
                *ch = if light {
                    *ch + (1. - *ch) * 0.48
                } else {
                    *ch * 0.52
                };
            }
        }
    }
}

/// Zeron's ASCII: 5×7 bitmap glyphs on a 6×8 grid, denser where the
/// picture is brighter, laid 40 % over the picture so its color stays.
fn ascii(c: &mut Canvas, light: bool) {
    const GLYPHS: [[u8; 7]; 10] = [
        [0, 0, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 4, 0],
        [0, 4, 0, 0, 4, 0, 0],
        [0, 0, 0, 14, 0, 0, 0],
        [0, 0, 14, 0, 14, 0, 0],
        [0, 4, 4, 31, 4, 4, 0],
        [0, 21, 14, 31, 14, 21, 0],
        [10, 10, 31, 10, 31, 10, 10],
        [17, 2, 4, 4, 8, 16, 17],
        [14, 17, 23, 21, 23, 16, 14],
    ];
    let src = c.clone();
    let paper = if light { 1. } else { 0. };
    for y in 0..c.h {
        for x in 0..c.w {
            let (sx, sy) = ((x / 6 * 6 + 3).min(c.w - 1), (y / 8 * 8 + 4).min(c.h - 1));
            let cell = src.at(sx, sy);
            let l = luma(cell).clamp(0., 1.);
            let density = if light { 1. - l } else { l };
            let glyph = GLYPHS[((density.sqrt() * 9.) as usize).min(9)];
            let ink = x % 6 < 5 && y % 8 < 7 && glyph[(y % 8) as usize] & (1 << (4 - x % 6)) != 0;
            let base = src.at(x, y);
            c.px[(y * c.w + x) as usize] =
                [0, 1, 2].map(|k| base[k] * 0.6 + if ink { cell[k] } else { paper } * 0.4);
        }
    }
}

struct Look {
    seed: u32,
    /// (stop 0..1 of height, color) top to bottom.
    sky: &'static [(f32, Rgb)],
    lit: Rgb,
    glow: Rgb,
    shadow: Rgb,
    /// Where the light comes from, in pixels per step (y grows down).
    sun: [f32; 2],
    /// Lighting at rest: low keeps most of a cloud in its shadow color.
    ambient: f32,
    stars: bool,
}

/// Pastel day sky: periwinkle above, pink and peach cumulus at the sides.
const SKY: Look = Look {
    seed: 11,
    sky: &[
        (0., [0.30, 0.40, 0.86]),
        (0.32, [0.50, 0.58, 0.95]),
        (0.58, [0.80, 0.80, 0.97]),
        (0.85, [0.93, 0.91, 0.95]),
    ],
    lit: [1.0, 0.82, 0.80],
    glow: [1.0, 0.96, 0.91],
    shadow: [0.66, 0.60, 0.88],
    sun: [-1., -1.],
    ambient: 0.5,
    stars: false,
};

/// Late sunset: indigo above, an ember horizon lighting clouds from below.
const DUSK: Look = Look {
    seed: 23,
    sky: &[
        (0., [0.06, 0.06, 0.17]),
        (0.28, [0.16, 0.11, 0.30]),
        (0.48, [0.46, 0.22, 0.40]),
        (0.64, [0.90, 0.52, 0.42]),
    ],
    lit: [0.98, 0.56, 0.46],
    glow: [1.0, 0.80, 0.58],
    shadow: [0.20, 0.13, 0.30],
    sun: [0.4, 1.],
    ambient: 0.18,
    stars: true,
};

/// Moonlit night: deep blue, silver-edged clouds and a few stars.
const NIGHT: Look = Look {
    seed: 37,
    sky: &[
        (0., [0.02, 0.03, 0.09]),
        (0.45, [0.05, 0.08, 0.19]),
        (0.8, [0.11, 0.15, 0.29]),
    ],
    lit: [0.48, 0.54, 0.72],
    glow: [0.80, 0.84, 0.95],
    shadow: [0.06, 0.07, 0.16],
    sun: [-0.6, -1.],
    ambient: 0.3,
    stars: true,
};

/// Cloud density near 0.5, warped so the shapes billow.
fn clouds(u: f32, v: f32, seed: u32) -> f32 {
    let wx = fbm(u * 1.1, v * 1.1, 3, seed + 101);
    let wy = fbm(u * 1.1 + 5.2, v * 1.1 + 1.3, 3, seed + 202);
    // Billows: the absolute value folds the noise into rounded lobes.
    let base = fbm(u * 2.0 + 0.7 * wx, v * 2.6 + 0.7 * wy, 5, seed);
    let puff = 1. - (fbm(u * 5.0, v * 6.0, 3, seed + 303) - 0.5).abs() * 2.;
    base * 0.82 + puff * 0.18
}

/// Where clouds gather: banks at both sides, wisps across the top, a clear
/// middle for the composer and none in the lower half.
fn framing(u: f32, v: f32) -> f32 {
    let side = smoothstep(0.2, 0.95, (u - 0.5).abs() * 2.);
    let top = smoothstep(0.5, 0.0, v);
    let keep = 1. - smoothstep(0.42, 0.7, v);
    ((0.8 * side + 0.32 * top).min(1.) * keep - 0.62) * 0.42
}

fn gradient(stops: &[(f32, Rgb)], v: f32) -> Rgb {
    let mut prev = stops[0];
    for &(at, c) in stops {
        if v <= at {
            let t = if at > prev.0 {
                (v - prev.0) / (at - prev.0)
            } else {
                1.
            };
            return mix(prev.1, c, smoothstep(0., 1., t));
        }
        prev = (at, c);
    }
    prev.1
}

fn fbm(mut x: f32, mut y: f32, octaves: u32, seed: u32) -> f32 {
    let (mut sum, mut amp, mut norm) = (0., 0.5, 0.);
    for i in 0..octaves {
        sum += amp * noise(x, y, seed.wrapping_add(i));
        norm += amp;
        // Rotate each octave so the grid never lines up.
        let (nx, ny) = (0.8 * x - 0.6 * y, 0.6 * x + 0.8 * y);
        x = nx * 2.03 + 1.7;
        y = ny * 2.03 + 9.2;
        amp *= 0.5;
    }
    sum / norm
}

fn noise(x: f32, y: f32, seed: u32) -> f32 {
    let (fx, fy) = (x.floor(), y.floor());
    let (tx, ty) = (x - fx, y - fy);
    let (ux, uy) = (tx * tx * (3. - 2. * tx), ty * ty * (3. - 2. * ty));
    let (ix, iy) = (fx as i32, fy as i32);
    let a = hash(ix, iy, seed);
    let b = hash(ix + 1, iy, seed);
    let c = hash(ix, iy + 1, seed);
    let d = hash(ix + 1, iy + 1, seed);
    a + (b - a) * ux + (c - a) * uy + (a - b - c + d) * ux * uy
}

pub(super) fn hash(x: i32, y: i32, seed: u32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x27d4_eb2d)
        ^ (y as u32).wrapping_mul(0x1656_67b1)
        ^ seed.wrapping_mul(0x9e37_79b9);
    h = (h ^ (h >> 15)).wrapping_mul(0x85eb_ca6b);
    h = (h ^ (h >> 13)).wrapping_mul(0xc2b2_ae35);
    (h ^ (h >> 16)) as f32 / u32::MAX as f32
}

pub(super) fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn luma(c: Rgb) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}
