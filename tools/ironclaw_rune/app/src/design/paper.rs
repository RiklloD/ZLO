//! Paper texture, after HyperOS's paper reading mode and TCL's NXTPAPER:
//! a fine grain, faint fibres and a soft mottle laid over the whole window,
//! so a flat panel reads like matte paper instead of glowing glass.
//!
//! One seamless tile is painted once per brightness on first use (pure
//! code, a few milliseconds) and Rune repeats it across the window
//! (`El::pixels_tile`). Nothing animates and nothing runs while idle.
//!
//! The tile is straight-alpha RGBA: warm light flecks and warm dark ones,
//! each at a few percent, so it adds texture without moving the palette's
//! contrast. Appearance → Paper texture: "auto" shows it on night themes
//! (`ThemeSeed::night`), "on" on every theme, "off" never.

use std::cell::OnceCell;

use rune::{El, Pixels, el};

use super::prefs::Prefs;
use crate::state::State;

/// Texels per tile side, drawn at half that in points, so one texel is one
/// pixel on a Retina screen.
const TILE: u32 = 512;
const TILE_POINTS: f32 = TILE as f32 / 2.;

/// The tiles, painted on first use: (dark, light).
#[derive(Default)]
pub struct PaperState {
    dark: OnceCell<Pixels>,
    light: OnceCell<Pixels>,
}

/// Whether the texture shows with these preferences on a palette.
pub fn enabled(prefs: &Prefs, night: bool) -> bool {
    match prefs.paper.as_str() {
        "on" => true,
        "off" => false,
        _ => night,
    }
}

/// The texture over the whole window: pinned to its container's edges,
/// inert and hidden from accessibility. Add it as the container's last
/// child so it lies over the content.
pub fn layer(s: &State) -> Option<El> {
    if !enabled(&s.prefs, s.palette.night) {
        return None;
    }
    let light = s.palette.light;
    let cell = if light {
        &s.look.paper.light
    } else {
        &s.look.paper.dark
    };
    let pixels = cell.get_or_init(|| {
        let pixels = Pixels::new();
        pixels.set(TILE, TILE, tile(TILE, light));
        pixels
    });
    Some(
        el().key("paper-texture")
            .pin(Some(0.), Some(0.), Some(0.), Some(0.))
            .inert()
            .a11y_hidden()
            .pixels_tile(pixels, [TILE_POINTS, TILE_POINTS]),
    )
}

/// A seamless `size`×`size` paper tile, straight-alpha RGBA.
pub fn tile(size: u32, light: bool) -> Vec<u8> {
    let n = size as usize;
    let mut v = vec![0f32; n * n];
    // Grain: every texel its own speck.
    for y in 0..size {
        for x in 0..size {
            v[y as usize * n + x as usize] = (hash(x, y, 1) * 2. - 1.) * 0.45;
        }
    }
    // Mottle: soft, wide clouds of slightly denser and thinner paper.
    for y in 0..size {
        for x in 0..size {
            let (u, w) = (x as f32 / size as f32, y as f32 / size as f32);
            let m = periodic_noise(u, w, 4, 2) * 0.65 + periodic_noise(u, w, 9, 3) * 0.35;
            v[y as usize * n + x as usize] += (m * 2. - 1.) * 0.35;
        }
    }
    // Fibres: short strokes at any angle, wrapped at the edges so the tile
    // stays seamless; most are dark, a few catch the light.
    let fibres = size * size / 900;
    for i in 0..fibres {
        let x0 = hash(i, 0, 11) * size as f32;
        let y0 = hash(i, 0, 12) * size as f32;
        let angle = hash(i, 0, 13) * std::f32::consts::TAU;
        let len = 5. + hash(i, 0, 14) * 16.;
        let sign = if hash(i, 0, 15) < 0.7 { -1. } else { 1. };
        let strength = 0.35 + hash(i, 0, 16) * 0.4;
        let (dx, dy) = (angle.cos(), angle.sin());
        // A gentle curl along the stroke.
        let curl = (hash(i, 0, 17) - 0.5) * 0.08;
        let steps = (len * 2.) as u32;
        for t in 0..steps {
            let t = t as f32 / 2.;
            let bend = curl * t * t;
            let px = x0 + dx * t - dy * bend;
            let py = y0 + dy * t + dx * bend;
            let ix = (px.floor() as i64).rem_euclid(size as i64) as usize;
            let iy = (py.floor() as i64).rem_euclid(size as i64) as usize;
            // Thinner toward both ends.
            let taper = 1. - ((t / len) * 2. - 1.).abs().powi(2);
            v[iy * n + ix] += sign * strength * taper;
        }
    }
    // Warm specks: on dark paper the light ones carry the grain, on light
    // paper the dark ones do.
    let (lift, shade) = if light { (0.05, 0.085) } else { (0.075, 0.06) };
    let mut out = Vec::with_capacity(n * n * 4);
    for value in v {
        let value = value.clamp(-1., 1.);
        let (rgb, alpha) = if value >= 0. {
            ([255, 244, 224], value * lift)
        } else {
            ([28, 18, 8], -value * shade)
        };
        out.extend_from_slice(&rgb);
        out.push((alpha * 255.).round() as u8);
    }
    out
}

/// Value noise in 0..1 over the unit square, `period` cells to a side and
/// wrapping at its edges.
fn periodic_noise(u: f32, w: f32, period: u32, seed: u32) -> f32 {
    let (x, y) = (u * period as f32, w * period as f32);
    let (fx, fy) = (x.floor(), y.floor());
    let (tx, ty) = (x - fx, y - fy);
    let (sx, sy) = (tx * tx * (3. - 2. * tx), ty * ty * (3. - 2. * ty));
    let (ix, iy) = (fx as u32 % period, fy as u32 % period);
    let (jx, jy) = ((ix + 1) % period, (iy + 1) % period);
    let a = hash(ix, iy, seed);
    let b = hash(jx, iy, seed);
    let c = hash(ix, jy, seed);
    let d = hash(jx, jy, seed);
    let top = a + (b - a) * sx;
    let bottom = c + (d - c) * sx;
    top + (bottom - top) * sy
}

fn hash(x: u32, y: u32, seed: u32) -> f32 {
    let mut h =
        x.wrapping_mul(0x27d4_eb2d) ^ y.wrapping_mul(0x1656_67b1) ^ seed.wrapping_mul(0x9e37_79b9);
    h = (h ^ (h >> 15)).wrapping_mul(0x85eb_ca6b);
    h = (h ^ (h >> 13)).wrapping_mul(0xc2b2_ae35);
    (h ^ (h >> 16)) as f32 / u32::MAX as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Auto follows the theme; On and Off override it.
    #[test]
    fn the_texture_follows_night_themes_unless_set() {
        let mut prefs = Prefs::default();
        assert_eq!(prefs.paper, "auto");
        assert!(enabled(&prefs, true));
        assert!(!enabled(&prefs, false));
        prefs.paper = "on".into();
        assert!(enabled(&prefs, false));
        prefs.paper = "off".into();
        assert!(!enabled(&prefs, true));
    }

    /// Faint enough to keep text crisp, present everywhere, and seamless:
    /// opposite edges continue each other as closely as neighbouring
    /// columns inside the tile do.
    #[test]
    fn the_tile_is_faint_textured_and_seamless() {
        for light in [false, true] {
            let size = 128u32;
            let px = tile(size, light);
            assert_eq!(px.len(), (size * size * 4) as usize);
            let max = (0..size * size)
                .map(|i| px[(i * 4 + 3) as usize])
                .max()
                .unwrap_or(0);
            assert!(max <= 26, "a speck reaches alpha {max}");
            let textured = (0..size * size)
                .filter(|&i| px[(i * 4 + 3) as usize] > 0)
                .count();
            assert!(
                textured * 2 > (size * size) as usize,
                "the grain covers the tile"
            );
            // The mottle, the slow part, must not jump at the seam.
            let mottle = |u: f32, w: f32| periodic_noise(u, w, 4, 2);
            for y in 0..size {
                let w = y as f32 / size as f32;
                let seam = (mottle(0., w) - mottle(1., w)).abs();
                assert!(seam < 1e-4, "mottle seam at row {y}");
            }
        }
    }
}
