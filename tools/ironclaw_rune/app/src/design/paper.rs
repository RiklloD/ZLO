//! Paper texture, after HyperOS's paper reading mode: an even film grain
//! over the whole window, so a flat panel reads matte rather than glowing.
//! The grain is only that, fine specks a pixel or two across, lighter and
//! darker in equal measure, with no pattern, fibres or blotches to find:
//! the eye sees texture, not a picture.
//!
//! One seamless tile is painted once per brightness on first use (pure
//! code, a few milliseconds) and Rune repeats it across the window
//! (`El::pixels_tile`). Nothing animates and nothing runs while idle.
//! Appearance → Paper texture: "auto" shows it on night themes
//! (`ThemeSeed::night`), "on" on every theme, "off" never.

use std::cell::OnceCell;
use std::sync::Mutex;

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

/// Prewarmed 512×512 tile bytes, consumed (moved, not copied) when `layer()`
/// first creates its `Pixels` texture so we never keep a duplicate 1 MiB copy.
static PREWARMED_DARK: Mutex<Option<Vec<u8>>> = Mutex::new(None);
static PREWARMED_LIGHT: Mutex<Option<Vec<u8>>> = Mutex::new(None);

fn take_or_build_tile(light: bool) -> Vec<u8> {
    let slot = if light {
        &PREWARMED_LIGHT
    } else {
        &PREWARMED_DARK
    };
    if let Some(bytes) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
        return bytes;
    }
    tile(TILE, light)
}

/// Pre-generate the 512×512 retina paper grain tile on a background worker
/// during app launch when the theme brightness is explicitly configured
/// (`prefs.scheme != "system"`), so frame 1 pays zero hashing cost on the UI
/// thread without speculating the wrong brightness for `"system"`.
pub fn prewarm_background(prefs: &Prefs) {
    if prefs.paper == "off" || prefs.scheme == "system" {
        return;
    }
    let palette = crate::design::resolve(prefs, prefs.scheme == "dark");
    if !enabled(prefs, palette.night) {
        return;
    }
    let light = palette.light;
    let _ = zlo_client::spawn_blocking(move || {
        let bytes = tile(TILE, light);
        let slot = if light {
            &PREWARMED_LIGHT
        } else {
            &PREWARMED_DARK
        };
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(bytes);
        }
    });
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
        pixels.set(TILE, TILE, take_or_build_tile(light));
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

/// A seamless `size`×`size` grain tile (`size` even), straight-alpha RGBA.
pub fn tile(size: u32, light: bool) -> Vec<u8> {
    let n = size as usize;
    // Near-Gaussian specks (the sum of four uniforms), mostly one texel
    // each with a little two-texel clumping, as film grain has. The clumps
    // sit on a 2×2 grid that divides the tile, so it stays seamless.
    let speck = |x: u32, y: u32, seed: u32| {
        (hash(x, y, seed) + hash(x, y, seed + 1) + hash(x, y, seed + 2) + hash(x, y, seed + 3) - 2.)
            * 1.73
    };
    // Grain shows more on dark paper; keep it a whisper on light.
    let strength = if light { 0.03 } else { 0.042 };
    let mut out = Vec::with_capacity(n * n * 4);
    for y in 0..size {
        for x in 0..size {
            let v = speck(x, y, 1) * 0.8 + speck(x / 2, y / 2, 9) * 0.45;
            let alpha = (v.abs() * strength).min(0.11);
            let rgb = if v >= 0. { [255, 246, 230] } else { [12, 8, 4] };
            out.extend_from_slice(&rgb);
            out.push((alpha * 255.).round() as u8);
        }
    }
    out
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

    /// Faint enough to keep text crisp, present everywhere, light and dark
    /// in balance (it adds texture, not tone) and even: no block of the tile
    /// is busier or brighter than another, so there is no pattern to see.
    #[test]
    fn the_grain_is_faint_balanced_and_even() {
        for light in [false, true] {
            let size = 256u32;
            let px = tile(size, light);
            assert_eq!(px.len(), (size * size * 4) as usize);
            let at = |x: u32, y: u32| {
                let i = ((y * size + x) * 4) as usize;
                let a = px[i + 3] as f32 / 255.;
                if px[i] > 128 { a } else { -a }
            };
            let all: Vec<f32> = (0..size)
                .flat_map(|y| (0..size).map(move |x| (x, y)))
                .map(|(x, y)| at(x, y))
                .collect();
            let max = all.iter().fold(0f32, |m, v| m.max(v.abs()));
            assert!(max <= 0.111, "a speck reaches {max}");
            let covered = all.iter().filter(|v| v.abs() > 0.).count();
            assert!(covered * 10 > all.len() * 9, "the grain covers the tile");
            let mean: f32 = all.iter().sum::<f32>() / all.len() as f32;
            assert!(mean.abs() < 0.002, "the grain shifts the tone by {mean}");
            // 32×32 blocks: each one's net tone stays near zero.
            for by in 0..size / 32 {
                for bx in 0..size / 32 {
                    let mut sum = 0.;
                    for y in 0..32 {
                        for x in 0..32 {
                            sum += at(bx * 32 + x, by * 32 + y);
                        }
                    }
                    let block = sum / 1024.;
                    assert!(block.abs() < 0.006, "block {bx},{by} at {block}");
                }
            }
        }
    }
}
