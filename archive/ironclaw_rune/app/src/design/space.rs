//! The two space scenes, Galaxy and Nebula, painted the way a telescope
//! picture forms: light is added up in linear units (starlight, glowing gas),
//! dust in front absorbs it and reddens what gets through, bright parts
//! bloom, and only then is the sum folded into display colours.
//!
//! Pure image code like `paint`; rows are painted on a few threads so a
//! full window takes a fraction of a second.

use std::sync::LazyLock;

use super::paint::{Canvas, Rgb, hash, smoothstep};

const TAU: f32 = std::f32::consts::TAU;

/// Unit vectors for the gradient noise, so no trigonometry runs per sample.
static GRADIENTS: LazyLock<[(f32, f32); 256]> = LazyLock::new(|| {
    let mut table = [(0., 0.); 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let (sin, cos) = (i as f32 / 256. * TAU).sin_cos();
        *slot = (cos, sin);
    }
    table
});

/// Gradient noise in about -1..1. Smoother and less grid-bound than the
/// value noise the cloud scenes use, which matters for thin filaments.
fn noise(x: f32, y: f32, seed: u32) -> f32 {
    let (fx, fy) = (x.floor(), y.floor());
    let (tx, ty) = (x - fx, y - fy);
    let (ix, iy) = (fx as i32, fy as i32);
    let table = &*GRADIENTS;
    let corner = |cx: i32, cy: i32| {
        let (gx, gy) = table[(hash(ix + cx, iy + cy, seed) * 255.99) as usize];
        gx * (tx - cx as f32) + gy * (ty - cy as f32)
    };
    let fade = |t: f32| t * t * t * (t * (t * 6. - 15.) + 10.);
    let (u, v) = (fade(tx), fade(ty));
    let (a, b, c, d) = (corner(0, 0), corner(1, 0), corner(0, 1), corner(1, 1));
    (a + (b - a) * u + (c - a) * v + (a - b - c + d) * u * v) * 1.5
}

/// Layered noise in about -1..1.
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

/// Layered ridges in 0..1: thin bright creases, the shape of shock fronts
/// and filaments.
fn ridged(mut x: f32, mut y: f32, octaves: u32, seed: u32) -> f32 {
    let (mut sum, mut amp, mut norm, mut carry) = (0., 0.5, 0., 1.);
    for i in 0..octaves {
        let crease = 1. - noise(x, y, seed.wrapping_add(i)).abs().min(1.);
        let crease = crease * crease;
        sum += amp * crease * carry;
        norm += amp;
        carry = crease;
        let (nx, ny) = (0.8 * x - 0.6 * y, 0.6 * x + 0.8 * y);
        x = nx * 2.07 + 3.1;
        y = ny * 2.07 + 5.7;
        amp *= 0.5;
    }
    sum / norm
}

fn add(c: &mut Rgb, tint: Rgb, amount: f32) {
    for (ch, t) in c.iter_mut().zip(tint) {
        *ch += t * amount;
    }
}

/// Dust dims blue more than red, which is why lanes look brown.
fn through_dust(c: Rgb, depth: f32) -> Rgb {
    [
        c[0] * (-depth * 0.72).exp(),
        c[1] * (-depth * 1.0).exp(),
        c[2] * (-depth * 1.32).exp(),
    ]
}

/// One value per pixel from `shade(x, y)`, row-major, the rows shared
/// between threads.
fn each_pixel<T: Clone + Default + Send>(
    w: u32,
    h: u32,
    shade: impl Fn(u32, u32) -> T + Sync,
) -> Vec<T> {
    let mut px = vec![T::default(); (w * h) as usize];
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    let rows = (h as usize).div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (band, chunk) in px.chunks_mut(rows * w as usize).enumerate() {
            let shade = &shade;
            scope.spawn(move || {
                for (i, out) in chunk.iter_mut().enumerate() {
                    let (x, y) = (i as u32 % w, (band * rows) as u32 + i as u32 / w);
                    *out = shade(x, y);
                }
            });
        }
    });
    px
}

/// A linear-light picture, row-major.
struct Light {
    w: u32,
    h: u32,
    px: Vec<Rgb>,
}

impl Light {
    fn paint(w: u32, h: u32, shade: impl Fn(u32, u32) -> Rgb + Sync) -> Self {
        Self {
            w,
            h,
            px: each_pixel(w, h, shade),
        }
    }

    fn splat(&mut self, x: f32, y: f32, radius: f32, tint: Rgb, amount: f32) {
        let span = (radius * 3.).ceil() as i32;
        let (cx, cy) = (x.floor() as i32, y.floor() as i32);
        for py in (cy - span).max(0)..=(cy + span).min(self.h as i32 - 1) {
            for px in (cx - span).max(0)..=(cx + span).min(self.w as i32 - 1) {
                let (dx, dy) = (px as f32 + 0.5 - x, py as f32 + 0.5 - y);
                let fall = (-(dx * dx + dy * dy) / (radius * radius)).exp();
                add(
                    &mut self.px[(py as u32 * self.w + px as u32) as usize],
                    tint,
                    amount * fall,
                );
            }
        }
    }

    /// Light scattered in the optics: what is brighter than `floor` spreads
    /// into a soft glow around it.
    fn bloom(&mut self, radius: f32, floor: f32, strength: f32) {
        const STEP: u32 = 4;
        let (sw, sh) = (self.w.div_ceil(STEP), self.h.div_ceil(STEP));
        let mut small = vec![[0f32; 3]; (sw * sh) as usize];
        for y in 0..self.h {
            for x in 0..self.w {
                let c = self.px[(y * self.w + x) as usize];
                let over = c.map(|ch| (ch - floor).clamp(0., 4.));
                add(
                    &mut small[(y / STEP * sw + x / STEP) as usize],
                    over,
                    1. / (STEP * STEP) as f32,
                );
            }
        }
        let reach = ((radius / STEP as f32).round() as i32).max(1);
        for _ in 0..3 {
            small = box_blur(&small, sw, sh, reach, true);
            small = box_blur(&small, sw, sh, reach, false);
        }
        for y in 0..self.h {
            let fy = ((y as f32 + 0.5) / STEP as f32 - 0.5).clamp(0., (sh - 1) as f32);
            let (y0, ty) = (fy.floor() as u32, fy.fract());
            let y1 = (y0 + 1).min(sh - 1);
            for x in 0..self.w {
                let fx = ((x as f32 + 0.5) / STEP as f32 - 0.5).clamp(0., (sw - 1) as f32);
                let (x0, tx) = (fx.floor() as u32, fx.fract());
                let x1 = (x0 + 1).min(sw - 1);
                let at = |x: u32, y: u32| small[(y * sw + x) as usize];
                let c = &mut self.px[(y * self.w + x) as usize];
                for (ch, out) in c.iter_mut().enumerate() {
                    let top = at(x0, y0)[ch] + (at(x1, y0)[ch] - at(x0, y0)[ch]) * tx;
                    let bottom = at(x0, y1)[ch] + (at(x1, y1)[ch] - at(x0, y1)[ch]) * tx;
                    *out += (top + (bottom - top) * ty) * strength;
                }
            }
        }
    }

    /// Fold the light into display colours: a soft shoulder so bright cores
    /// keep their shape, then the display curve, then a trace of grain.
    fn develop(self, exposure: f32) -> Canvas {
        let mut out = Canvas::new(self.w, self.h);
        for (i, c) in self.px.iter().enumerate() {
            let (x, y) = (i as u32 % self.w, i as u32 / self.w);
            let grain = (hash(x as i32, y as i32, 82) - 0.5) * 0.012;
            out.px[i] = c.map(|ch| {
                let folded = 1. - (-ch.max(0.) * exposure).exp();
                (folded.powf(1. / 2.2) + grain).clamp(0., 1.)
            });
        }
        out
    }
}

fn box_blur(src: &[Rgb], w: u32, h: u32, reach: i32, across: bool) -> Vec<Rgb> {
    let mut out = vec![[0f32; 3]; src.len()];
    let (lines, len) = if across { (h, w) } else { (w, h) };
    let at = |line: u32, i: i32| {
        let i = i.clamp(0, len as i32 - 1) as u32;
        if across {
            src[(line * w + i) as usize]
        } else {
            src[(i * w + line) as usize]
        }
    };
    let width = (2 * reach + 1) as f32;
    for line in 0..lines {
        let mut sum = [0f32; 3];
        for i in -reach..=reach {
            add(&mut sum, at(line, i), 1.);
        }
        for i in 0..len as i32 {
            let slot = if across {
                (line * w + i as u32) as usize
            } else {
                (i as u32 * w + line) as usize
            };
            out[slot] = sum.map(|ch| ch / width);
            add(&mut sum, at(line, i + reach + 1), 1.);
            add(&mut sum, at(line, i - reach), -1.);
        }
    }
    out
}

/// A star's colour from cool (0) to hot (1): amber, white, blue-white.
fn star_tint(heat: f32) -> Rgb {
    const RAMP: [Rgb; 5] = [
        [1., 0.56, 0.30],
        [1., 0.80, 0.58],
        [1., 0.95, 0.88],
        [0.82, 0.89, 1.],
        [0.62, 0.76, 1.],
    ];
    let at = heat.clamp(0., 0.999) * 4.;
    let (i, t) = (at as usize, at.fract());
    [0, 1, 2].map(|ch| RAMP[i][ch] + (RAMP[i + 1][ch] - RAMP[i][ch]) * t)
}

/// Scatter foreground stars. Brightness follows a power law, as in the real
/// sky: for every bright star there are dozens of faint ones. `veil` is how
/// much dust lies in front of a point; stars behind it dim and redden.
fn stars(light: &mut Light, seed: u32, per_megapixel: f32, veil: impl Fn(f32, f32) -> f32) {
    let (w, h) = (light.w as f32, light.h as f32);
    let size = (w.min(h) / 900.).clamp(1., 2.5);
    let count = (per_megapixel * w * h / 1e6 / (size * size)) as i32;
    for i in 0..count {
        let x = hash(i, 0, seed) * w;
        let y = hash(i, 1, seed) * h;
        let rank = hash(i, 2, seed).max(1e-4);
        let flux = (0.018 * rank.powf(-0.95)).min(60.);
        // Bright stars lean blue-white, the faint crowd is warmer.
        let heat = hash(i, 3, seed) * 0.75 + 0.25 * smoothstep(0.2, 6., flux);
        let lit = through_dust(star_tint(heat), veil(x, y)).map(|ch| ch * flux);
        star(light, x, y, lit, flux, size);
    }
}

/// One star: a tight core, the faint wide skirt every lens adds, and for
/// the brightest a thin cross of diffraction spikes.
fn star(light: &mut Light, x: f32, y: f32, lit: Rgb, flux: f32, size: f32) {
    let core = 0.62 * size;
    let skirt = 1.5 * size;
    let spikes = smoothstep(4., 30., flux);
    let reach = size * (3. + 2.4 * flux.sqrt() + 26. * spikes);
    let span = reach.ceil() as i32;
    let (cx, cy) = (x.floor() as i32, y.floor() as i32);
    // The cross sits a little off the pixel grid, as a mounted mirror does.
    let (sin, cos) = (0.3f32).sin_cos();
    for py in (cy - span).max(0)..=(cy + span).min(light.h as i32 - 1) {
        for px in (cx - span).max(0)..=(cx + span).min(light.w as i32 - 1) {
            let (dx, dy) = (px as f32 + 0.5 - x, py as f32 + 0.5 - y);
            let d2 = dx * dx + dy * dy;
            let mut fall = (-d2 / (2. * core * core)).exp();
            fall += 0.012 / (1. + d2 / (skirt * skirt)).powf(1.7);
            if spikes > 0. {
                let (a, b) = (dx * cos + dy * sin, dy * cos - dx * sin);
                let (along, off) = if a.abs() > b.abs() { (a, b) } else { (b, a) };
                let thin = (-(off * off) / (0.4 * size * size)).exp();
                let length = size * (3. + 1.1 * flux.sqrt());
                fall += spikes * 0.012 * thin / (1. + (along / length).powi(2));
            }
            add(
                &mut light.px[(py as u32 * light.w + px as u32) as usize],
                lit,
                fall,
            );
        }
    }
}

/// Deep space is not quite black: a breath of blue from unresolved stars.
fn void(x: f32, y: f32) -> Rgb {
    let drift = 0.5 + 0.5 * fbm(x * 0.8 + 3., y * 0.8, 3, 11);
    [0.0010, 0.0013, 0.0030].map(|ch| ch * (0.5 + 1.2 * drift))
}

/// A few far galaxies, small smudges that give the dark its depth.
fn distant_galaxies(light: &mut Light, seed: u32, size: f32) {
    let (w, h) = (light.w as f32, light.h as f32);
    let count = (w * h / 150_000. / (size * size)) as i32;
    for i in 0..count {
        let (x, y) = (hash(i, 0, seed) * w, hash(i, 1, seed) * h);
        let long = size * (2.5 + 6. * hash(i, 2, seed).powi(2));
        let short = long * (0.3 + 0.6 * hash(i, 3, seed));
        let turn = hash(i, 4, seed) * TAU;
        let peak = 0.012 + 0.05 * hash(i, 5, seed).powi(2);
        let tint = star_tint(0.1 + 0.5 * hash(i, 6, seed));
        smudge(light, x, y, (long, short), turn, tint, peak);
    }
}

/// An unresolved galaxy: a soft ellipse, brightest at its heart.
fn smudge(light: &mut Light, x: f32, y: f32, radii: (f32, f32), turn: f32, tint: Rgb, peak: f32) {
    let (sin, cos) = turn.sin_cos();
    let span = (radii.0 * 5.).ceil() as i32;
    let (cx, cy) = (x.floor() as i32, y.floor() as i32);
    for py in (cy - span).max(0)..=(cy + span).min(light.h as i32 - 1) {
        for px in (cx - span).max(0)..=(cx + span).min(light.w as i32 - 1) {
            let (dx, dy) = (px as f32 + 0.5 - x, py as f32 + 0.5 - y);
            let (a, b) = (
                (dx * cos + dy * sin) / radii.0,
                (dy * cos - dx * sin) / radii.1,
            );
            let fall = peak / (1. + a * a + b * b).powf(1.8);
            add(
                &mut light.px[(py as u32 * light.w + px as u32) as usize],
                tint,
                fall,
            );
        }
    }
}

/// What the galaxy's disc holds at one point of its own plane.
struct Disc {
    /// Old yellow starlight.
    old: f32,
    /// Young blue starlight, in the arms.
    young: f32,
    /// Dust in front, as optical depth.
    dust: f32,
    /// How strongly this point belongs to an arm, 0..1.
    arm: f32,
}

/// The disc at (x, y) in its own plane, radius 1 near the visible edge.
fn disc(x: f32, y: f32) -> Disc {
    let r = (x * x + y * y).sqrt();
    // Arms are trailing spirals. Unwinding the rotation turns them into
    // straight spokes, and noise read in the unwound plane comes back
    // sheared along the arms, the way real clouds are.
    let (sin, cos) = (2.5 * (r + 0.09).ln()).sin_cos();
    let (ux, uy) = (x * cos + y * sin, y * cos - x * sin);
    let angle = uy.atan2(ux);
    let sway = fbm(ux * 1.2, uy * 1.2, 3, 42);
    let phase = 2. * angle + 1.5 * sway;
    let arm = (0.5 + 0.5 * phase.cos()).powf(3.0);
    let spur = (0.5 + 0.5 * (4. * angle + 2.6 * fbm(ux * 2., uy * 2., 3, 57)).cos()).powi(3);
    let clumps = 0.5 * fbm(ux * 3., uy * 3., 4, 25) + 0.6 * fbm(x * 6.5, y * 6.5, 5, 26);
    let fine = fbm(x * 19., y * 19., 6, 31);

    let inside = smoothstep(0.10, 0.34, r);
    let edge = smoothstep(2.4, 0.75, r);
    let arms = (arm + 0.3 * spur) * inside * edge;
    let young =
        (-r / 0.56).exp() * arms * (0.25 + 1.5 * (clumps + 0.35).max(0.)) * (1. + 0.6 * fine);
    let old = (-r / 0.40).exp() * (0.8 + 0.4 * arm) * edge.max(0.25);

    // Dust gathers on the inner edge of each arm.
    let lane = (0.5 + 0.5 * (phase + 0.85).cos()).powi(5);
    // Dust feathers cross the arms at a shallower angle than the arms wind.
    let (fs, fc) = (1.3 * (r + 0.09).ln()).sin_cos();
    let (wx, wy) = (x * fc + y * fs, y * fc - x * fs);
    let webs = 0.75 * ridged(wx * 4.5, wy * 4.5, 5, 73) + 0.45 * ridged(wx * 12., wy * 12., 4, 74);
    let dust = (3.4 * lane * (0.2 + 1.5 * webs) + 0.9 * (fine + 0.15).max(0.) * arm)
        * (-r / 1.1).exp()
        * smoothstep(0.06, 0.22, r)
        * edge;
    Disc {
        old,
        young,
        dust,
        arm: arms.min(1.),
    }
}

/// A spiral galaxy seen from outside: a tilted disc, a warm bulge of old
/// stars, blue arms threaded with dust and pink star-forming knots, alone
/// in a field of foreground stars.
pub fn galaxy(w: u32, h: u32) -> Canvas {
    let side = w.min(h) as f32;
    let (cx, cy) = (0.57 * w as f32, 0.48 * h as f32);
    let scale = 0.33 * side;
    let (sin, cos) = (-0.42f32).sin_cos();
    const TILT: f32 = 0.46;

    let mut light = Light::paint(w, h, |px, py| {
        let (sx, sy) = (
            (px as f32 + 0.5 - cx) / scale,
            (py as f32 + 0.5 - cy) / scale,
        );
        let (xr, yr) = (sx * cos + sy * sin, sy * cos - sx * sin);
        let at = disc(xr, yr / TILT);
        let r = (xr * xr + (yr / TILT).powi(2)).sqrt();

        let mut c = void(sx, sy);
        let mut stars: Rgb = [0.; 3];
        add(&mut stars, [1., 0.76, 0.50], at.old * 0.6);
        add(&mut stars, [0.22, 0.48, 1.], at.young * 2.6);
        // Individual stars never quite blend: a fine sparkle over the disc.
        let sparkle = 1. + 0.22 * (hash(px as i32, py as i32, 5) - 0.5);
        let stars = through_dust(stars, at.dust).map(|ch| ch * sparkle);
        add(&mut c, stars, 1.);
        add(&mut c, [0.55, 0.65, 1.], 0.012 * (-r / 1.0).exp());

        // The bulge stands out of the disc; dust only crosses its near side.
        let rb = xr * xr + (yr / 0.74).powi(2);
        let bulge = 1.5 / (1. + rb / 0.016).powf(1.35);
        let near = smoothstep(-0.05, 0.10, yr);
        add(
            &mut c,
            through_dust([1., 0.84, 0.60], at.dust * near),
            bulge,
        );
        c
    });

    // Star-forming knots and young clusters, strung along the arms.
    let size = (side / 900.).clamp(1., 2.5);
    // As many as the galaxy's size on screen can show.
    let room = (scale / 300.).powi(2) / size;
    let knots = (1500. * room) as i32;
    for i in 0..(16000. * room) as i32 {
        let r = 0.18 + 1.6 * hash(i, 0, 91).powf(0.8);
        let (s, c) = (hash(i, 1, 91) * TAU).sin_cos();
        let (x, y) = (r * c, r * s);
        let at = disc(x, y);
        if hash(i, 2, 91) > at.arm * at.arm * (1.2 - 0.5 * r) {
            continue;
        }
        let (yr, xr) = (y * TILT, x);
        let (sx, sy) = (xr * cos - yr * sin, xr * sin + yr * cos);
        let (px, py) = (cx + sx * scale, cy + sy * scale);
        let seen = (-at.dust * 0.6).exp();
        let kind = hash(i, 3, 91);
        let big = hash(i, 4, 91);
        if i >= knots {
            // The arms' brightest single stars, just resolved.
            light.splat(
                px,
                py,
                size * 0.6,
                [0.62, 0.78, 1.],
                seen * 0.22 * big * big,
            );
        } else if kind < 0.3 {
            light.splat(
                px,
                py,
                size * (0.7 + 1.3 * big * big),
                [1., 0.20, 0.32],
                seen * (0.12 + 0.4 * big),
            );
        } else {
            light.splat(
                px,
                py,
                size * (0.7 + 0.8 * big),
                [0.55, 0.74, 1.],
                seen * (0.12 + 0.5 * big * big),
            );
        }
    }

    // A small companion, the kind most large spirals keep.
    let (mx, my) = (cx - 1.02 * scale, cy - 0.72 * scale);
    smudge(
        &mut light,
        mx,
        my,
        (0.07 * scale, 0.05 * scale),
        0.5,
        [1., 0.82, 0.60],
        0.32,
    );
    distant_galaxies(&mut light, 23, size);
    stars(&mut light, 67, 1300., |_, _| 0.);
    light.bloom(side * 0.018, 0.55, 0.5);
    light.develop(1.4)
}

/// What the nebula holds at one pixel, before the dust's lit rims are found.
#[derive(Clone, Copy, Default)]
struct Gas {
    glow: Rgb,
    dust: f32,
    lit: f32,
}

/// Inside an emission nebula: hydrogen glowing red around the cavity a
/// young cluster has blown clear, oxygen teal at its heart, and dark dust
/// in front whose edges catch the light.
pub fn nebula(w: u32, h: u32) -> Canvas {
    let side = w.min(h) as f32;
    let (wf, hf) = (w as f32, h as f32);
    // A denser screen shows finer turbulence.
    let finer = if side > 1300. { 2 } else { 0 };
    // The cluster that lights it: right of centre, a little above.
    let (lx, ly) = ((0.61 - 0.5) * wf / side, (0.43 - 0.5) * hf / side);

    let field = |px: f32, py: f32| -> Gas {
        let (u, v) = (px / wf, py / hf);
        let (x, y) = ((u - 0.5) * wf / side, (v - 0.5) * hf / side);
        // Turbulence: bend the space the gas is read from, twice.
        let (ax, ay) = (
            fbm(x * 0.9, y * 0.9, 4, 81),
            fbm(x * 0.9 + 5.2, y * 0.9 + 1.3, 4, 37),
        );
        let (qx, qy) = (x + 0.42 * ax, y + 0.42 * ay);
        let (bx, by) = (
            fbm(qx * 1.9 + 1.7, qy * 1.9 + 9.2, 4, 13),
            fbm(qx * 1.9 + 8.3, qy * 1.9 + 2.8, 4, 58),
        );
        let (rx, ry) = (qx + 0.17 * bx, qy + 0.17 * by);

        let body = 0.5 + 0.5 * fbm(rx * 1.5, ry * 1.5, 7 + finer, 21);
        let threads = 0.7 * ridged(rx * 2.6 + 4., ry * 2.6, 6 + finer, 95)
            + 0.5 * ridged(rx * 6.3 + 1., ry * 6.3 + 7., 4 + finer, 44);

        // The cloud leans across the window and thins toward its corners.
        let (eu, ev) = (u - 0.56 + 0.16 * ax, v - 0.47 + 0.16 * ay);
        let along = eu * 0.86 - ev * 0.5;
        let across = eu * 0.5 + ev * 0.86;
        let gather = (-(along * along) / 0.22 - (across * across) / 0.07).exp();
        let gas = smoothstep(
            0.34,
            0.92,
            body * 0.55 + gather * 0.62 + threads * 0.12 - 0.02,
        );

        let (dx, dy) = (x - lx, y - ly);
        let far = (dx * dx + dy * dy).sqrt();
        let near = 1. / (1. + far * far / 0.05);
        // The cluster's wind has hollowed the gas around it.
        let hollow = smoothstep(0.02, 0.26, far + 0.16 * bx + 0.08 * by);

        let hydrogen = gas.powf(1.4)
            * (0.25 + 0.75 * hollow)
            * (0.07 + 0.95 * near)
            * (0.22 + 1.8 * threads.powf(1.3));
        let oxygen = gather
            * (1. / (1. + far * far / 0.028 + 0.9 * ax).max(1.))
            * (0.55 + 0.45 * fbm(qx * 1.3 + 9., qy * 1.3, 4, 29))
            * (0.35 + 0.65 * gas);

        let mut glow = [0f32; 3];
        add(&mut glow, [1., 0.12, 0.19], hydrogen * 1.0);
        add(&mut glow, [0.10, 0.66, 0.74], oxygen * 1.7);
        // Starlight on dust far from the cluster scatters blue.
        let (hu, hv) = (u - 0.27 + 0.2 * ay, v - 0.66 + 0.2 * ax);
        let haze = (-(hu * hu) / 0.05 - (hv * hv) / 0.06).exp();
        add(
            &mut glow,
            [0.14, 0.30, 1.],
            haze * (0.25 + 0.75 * body) * (0.5 + 0.9 * threads) * 0.34,
        );

        let clouds = 0.5 + 0.5 * fbm(qx * 1.7 + 8., qy * 1.7 + 3., 6 + finer, 71);
        // Small dark knots and wisps drift in front of the bright gas.
        let wisps = 0.5
            + 0.5
                * fbm(
                    x * 4.2 + 2. + 0.3 * ax,
                    y * 4.2 + 6. + 0.3 * ay,
                    5 + finer,
                    64,
                );
        let knots = 1.1 * smoothstep(0.60, 0.86, wisps) * gas * hollow;
        let dust = 4.2
            * smoothstep(0.46, 0.80, clouds)
            * (0.15 + 0.85 * hollow)
            * smoothstep(0.02, 0.5, gather + 0.4 * body);
        Gas {
            glow,
            dust: dust + knots,
            lit: near,
        }
    };

    let gas = each_pixel(w, h, |px, py| field(px as f32 + 0.5, py as f32 + 0.5));
    let dust_at = |x: f32, y: f32| {
        let (x, y) = (
            (x as i32).clamp(0, w as i32 - 1) as u32,
            (y as i32).clamp(0, h as i32 - 1) as u32,
        );
        gas[(y * w + x) as usize].dust
    };
    let (sx, sy) = (0.5 * wf + lx * side, 0.5 * hf + ly * side);
    let step = side * 0.014;

    let mut light = Light::paint(w, h, |px, py| {
        let (fx, fy) = (px as f32 + 0.5, py as f32 + 0.5);
        let g = gas[(py * w + px) as usize];
        let (x, y) = ((fx - 0.5 * wf) / side, (fy - 0.5 * hf) / side);
        let mut c = void(x, y);
        add(&mut c, through_dust(g.glow, g.dust), 1.);
        // Where dust faces the cluster its skin glows: a bright rim.
        let (tx, ty) = (sx - fx, sy - fy);
        let d = (tx * tx + ty * ty).sqrt().max(1.);
        let toward = dust_at(fx + tx / d * step, fy + ty / d * step);
        let rim = smoothstep(0.25, 1.4, g.dust - toward) * g.lit;
        add(&mut c, [1., 0.30, 0.30], rim * 0.35);
        c
    });

    // The cluster itself: a handful of hot stars in the hollow.
    let size = (side / 900.).clamp(1., 2.5);
    for i in 0..9 {
        let spread = 0.05 * side * hash(i, 0, 7).powf(0.7);
        let (s, c) = (hash(i, 1, 7) * TAU).sin_cos();
        let flux = 2. + 34. * hash(i, 2, 7).powi(3);
        let tint = star_tint(0.8 + 0.2 * hash(i, 3, 7));
        star(
            &mut light,
            sx + c * spread,
            sy + s * spread,
            tint.map(|ch| ch * flux),
            flux,
            size,
        );
    }
    stars(&mut light, 19, 2400., dust_at);
    light.bloom(side * 0.02, 0.5, 0.55);
    light.develop(1.45)
}
