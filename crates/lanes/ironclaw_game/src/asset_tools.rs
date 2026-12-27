//! What ZLO does to assets by itself: atlases, cut-outs, palettes, outlines
//! of sprites, sound effects, loops and loudness. Each writes a new file, or
//! says that one is in the way.

use std::path::{Path, PathBuf};

use image::{Rgba, RgbaImage};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{Answer, GameError, args};
use crate::project;
use crate::sound::{Effect, Sound};
use crate::{Found, Inner};

const MAX_SIDE: u32 = 8_192;
const MAX_PICTURE_BYTES: u64 = 64 * 1024 * 1024;

/// A PNG or JPEG of the game.
pub(crate) fn open(dir: &std::path::Path, path: &str) -> Result<RgbaImage, GameError> {
    let whole = project::inside(dir, path)?;
    let meta = std::fs::metadata(&whole).map_err(|e| GameError::io(path, e))?;
    if meta.len() > MAX_PICTURE_BYTES {
        return Err(GameError::invalid(format!("{path} is too large")));
    }
    image::open(&whole)
        .map(image::DynamicImage::into_rgba8)
        .map_err(|e| GameError::io(path, e))
}

fn png(picture: &RgbaImage) -> Result<Vec<u8>, GameError> {
    let mut out = std::io::Cursor::new(Vec::new());
    picture
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| GameError::io("the picture", e))?;
    Ok(out.into_inner())
}

/// A sheet's width and height, and where each picture lies on it.
type Sheet = (u32, u32, Vec<(u32, u32)>);

/// Lays pictures of these sizes into rows, tallest first, on a sheet whose
/// sides are powers of two.
fn lay(sizes: &[(u32, u32)], gap: u32) -> Option<Sheet> {
    let mut order: Vec<usize> = (0..sizes.len()).collect();
    order.sort_by_key(|i| std::cmp::Reverse((sizes[*i].1, sizes[*i].0)));
    let widest = sizes.iter().map(|s| s.0 + 2 * gap).max()?;
    let mut best: Option<Sheet> = None;
    let mut width = widest.next_power_of_two();
    while width <= MAX_SIDE {
        let mut places = vec![(0, 0); sizes.len()];
        let (mut x, mut y, mut row) = (gap, gap, 0);
        for i in &order {
            let (w, h) = sizes[*i];
            if x + w + gap > width {
                x = gap;
                y += row + gap;
                row = 0;
            }
            places[*i] = (x, y);
            x += w + gap;
            row = row.max(h);
        }
        let height = (y + row + gap).next_power_of_two();
        if height <= MAX_SIDE
            && best.as_ref().is_none_or(|(w, h, _)| {
                u64::from(width) * u64::from(height) < u64::from(*w) * u64::from(*h)
            })
        {
            best = Some((width, height, places));
        }
        width *= 2;
    }
    best
}

/// Takes the background away: what is joined to the edge and looks like it.
/// The rim is left half through, so it does not look sawn.
fn cut_out(picture: &mut RgbaImage, tolerance: f64) {
    let (w, h) = picture.dimensions();
    if w == 0 || h == 0 {
        return;
    }
    let lab = |p: &Rgba<u8>| crate::art::oklab([p.0[0], p.0[1], p.0[2]]);
    let ground = lab(picture.get_pixel(0, 0));
    let near = |p: &Rgba<u8>, by: f64| p.0[3] < 16 || crate::art::distance(lab(p), ground) <= by;
    let mut gone = vec![false; (w * h) as usize];
    let mut open: Vec<(u32, u32)> = (0..w)
        .flat_map(|x| [(x, 0), (x, h - 1)])
        .chain((0..h).flat_map(|y| [(0, y), (w - 1, y)]))
        .collect();
    while let Some((x, y)) = open.pop() {
        let ix = (y * w + x) as usize;
        if gone[ix] || !near(picture.get_pixel(x, y), tolerance) {
            continue;
        }
        gone[ix] = true;
        if x > 0 {
            open.push((x - 1, y));
        }
        if y > 0 {
            open.push((x, y - 1));
        }
        if x + 1 < w {
            open.push((x + 1, y));
        }
        if y + 1 < h {
            open.push((x, y + 1));
        }
    }
    for y in 0..h {
        for x in 0..w {
            let at = |x: u32, y: u32| gone[(y * w + x) as usize];
            if at(x, y) {
                picture.put_pixel(x, y, Rgba([0, 0, 0, 0]));
            } else {
                let rim = (x > 0 && at(x - 1, y))
                    || (y > 0 && at(x, y - 1))
                    || (x + 1 < w && at(x + 1, y))
                    || (y + 1 < h && at(x, y + 1));
                let p = picture.get_pixel_mut(x, y);
                if rim && near(p, tolerance * 2.0) {
                    p.0[3] /= 2;
                }
            }
        }
    }
}

/// Every pixel in the nearest colour of `colors`.
fn recolour(picture: &mut RgbaImage, colors: &[[u8; 3]]) {
    let labs: Vec<[f64; 3]> = colors.iter().map(|c| crate::art::oklab(*c)).collect();
    let mut known: std::collections::HashMap<[u8; 3], [u8; 3]> = Default::default();
    for p in picture.pixels_mut() {
        if p.0[3] == 0 {
            continue;
        }
        let own = [p.0[0], p.0[1], p.0[2]];
        let to = *known.entry(own).or_insert_with(|| {
            let lab = crate::art::oklab(own);
            labs.iter()
                .zip(colors)
                .min_by(|a, b| {
                    crate::art::distance(*a.0, lab).total_cmp(&crate::art::distance(*b.0, lab))
                })
                .map_or(own, |(_, c)| *c)
        });
        p.0[..3].copy_from_slice(&to); // safety: the bytes of one RGBA pixel
    }
}

/// The colours a picture is mostly made of, most frequent first.
fn main_colours(picture: &RgbaImage, most: usize) -> Vec<String> {
    let mut seen: std::collections::HashMap<[u8; 3], u64> = Default::default();
    for p in picture.pixels().filter(|p| p.0[3] > 127) {
        *seen
            .entry([p.0[0] & 0xf8, p.0[1] & 0xf8, p.0[2] & 0xf8])
            .or_default() += 1;
    }
    let mut all: Vec<([u8; 3], u64)> = seen.into_iter().collect();
    all.sort_by_key(|c| std::cmp::Reverse(c.1));
    let mut out: Vec<[u8; 3]> = Vec::new();
    for (color, _) in all {
        let lab = crate::art::oklab(color);
        if out
            .iter()
            .all(|c| crate::art::distance(crate::art::oklab(*c), lab) > 0.06)
        {
            out.push(color);
        }
        if out.len() >= most {
            break;
        }
    }
    out.iter()
        .map(|[r, g, b]| format!("#{r:02x}{g:02x}{b:02x}"))
        .collect()
}

/// The frames of a sheet that stand apart: rows of boxes round what is drawn.
fn frames_of(picture: &RgbaImage) -> Vec<[u32; 4]> {
    let (w, h) = picture.dimensions();
    let bare_row = |y: u32| (0..w).all(|x| picture.get_pixel(x, y).0[3] < 8);
    let runs = |n: u32, bare: &dyn Fn(u32) -> bool| {
        let mut out = Vec::new();
        let mut start = None;
        for i in 0..=n {
            let empty = i == n || bare(i);
            match (start, empty) {
                (None, false) => start = Some(i),
                (Some(s), true) => {
                    out.push((s, i - s));
                    start = None;
                }
                _ => {}
            }
        }
        out
    };
    let mut frames = Vec::new();
    for (y, tall) in runs(h, &bare_row) {
        let bare = |x: u32| (y..y + tall).all(|y| picture.get_pixel(x, y).0[3] < 8);
        for (x, wide) in runs(w, &bare) {
            frames.push([x, y, wide, tall]);
        }
    }
    frames
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Make {
    /// `atlas`, `cutout`, `recolour`, `colours`, `slice`, `scale`, `effect`,
    /// `loop` or `normalize`.
    op: String,
    path: String,
    paths: Vec<String>,
    out: Option<String>,
    replace: bool,
    gap: Option<u32>,
    tolerance: Option<f64>,
    palette: Option<String>,
    by: Option<u32>,
    seconds: Option<f64>,
    loudness_db: Option<f64>,
    effect: Option<Effect>,
}

impl Make {
    /// Where the answer goes. A file that is there is not written over unasked.
    fn target(&self, found: &Found, ending: &str) -> Result<(String, PathBuf), GameError> {
        let name = match &self.out {
            Some(out) => out.clone(),
            None if self.path.is_empty() => {
                return Err(GameError::invalid("out is required: the file to write"));
            }
            None => {
                let stem = self
                    .path
                    .rsplit_once('.')
                    .map_or(self.path.as_str(), |(s, _)| s);
                format!("{stem}-{}.{ending}", self.op)
            }
        };
        let whole = project::inside(&found.dir, &name)?;
        if whole.exists() && !self.replace {
            return Err(GameError::invalid(format!(
                "{name} is there already: pass replace=true to write over it, or another out"
            )));
        }
        Ok((name, whole))
    }
}

impl Inner {
    pub(crate) async fn asset_make(&self, found: &Found, raw: &Value) -> Answer {
        let a: Make = args(raw)?;
        let own = found.clone();
        let made = tokio::task::spawn_blocking(move || make(&own, &a))
            .await
            .map_err(|e| GameError::io("the asset tool", e))??;
        self.touch_project(found.id());
        Ok(made)
    }
}

fn make(found: &Found, a: &Make) -> Answer {
    let dir = &found.dir;
    let from = |op: &str| json!({"op": op, "from": a.path, "wall": project::now_ms()});
    let noted = |name: &str, history: Value| {
        crate::assets::note(dir, name, |o| {
            if o.origin.is_empty() {
                o.origin = "made".into();
            }
            o.history.push(history);
        })
    };
    match a.op.as_str() {
        "colours" => {
            let picture = open(dir, &a.path)?;
            Ok(json!({"colors": main_colours(&picture, 12)}))
        }
        "slice" => {
            let picture = open(dir, &a.path)?;
            let frames = frames_of(&picture);
            let sheet = json!({
                "frames": frames.iter().enumerate().map(|(i, [x, y, w, h])| json!({
                    "filename": format!("{i}"), "frame": {"x": x, "y": y, "w": w, "h": h}, "duration": 100
                })).collect::<Vec<_>>(),
                "meta": {"image": a.path.rsplit('/').next(), "size": {"w": picture.width(), "h": picture.height()}},
            });
            let (name, whole) = a.target(found, "json")?;
            project::write_json(&whole, &sheet)?;
            Ok(json!({"path": name, "frames": frames.len()}))
        }
        "atlas" => {
            if a.paths.is_empty() {
                return Err(GameError::invalid(
                    "paths is required: the pictures to pack",
                ));
            }
            let pictures = a
                .paths
                .iter()
                .map(|p| open(dir, p))
                .collect::<Result<Vec<_>, _>>()?;
            let gap = a.gap.unwrap_or(2).min(64);
            let sizes: Vec<(u32, u32)> = pictures.iter().map(RgbaImage::dimensions).collect();
            let (w, h, places) = lay(&sizes, gap).ok_or_else(|| {
                GameError::invalid(format!("They do not fit into {MAX_SIDE} × {MAX_SIDE}"))
            })?;
            let (name, whole) = a.target(found, "png")?;
            let map = project::inside(
                dir,
                &project::slashed(&Path::new(&name).with_extension("json")),
            )?;
            if map.exists() && !a.replace {
                return Err(GameError::invalid(format!(
                    "{} is there already: replace=true writes over it",
                    project::slashed(&Path::new(&name).with_extension("json"))
                )));
            }
            let mut sheet = RgbaImage::new(w, h);
            for (picture, (x, y)) in pictures.iter().zip(&places) {
                image::imageops::replace(&mut sheet, picture, i64::from(*x), i64::from(*y));
            }
            project::write_bytes(&whole, &png(&sheet)?)?;
            let frames: serde_json::Map<String, Value> = a
                .paths
                .iter()
                .zip(&places)
                .zip(&sizes)
                .map(|((path, (x, y)), (w, h))| {
                    let short = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
                    // Two of one name in different folders keep their folders.
                    let alike = a.paths.iter().filter(|p| short(p) == short(path)).count() > 1;
                    let key = if alike { path.clone() } else { short(path) };
                    (
                        key,
                        json!({"frame": {"x": x, "y": y, "w": w, "h": h},
                        "sourceSize": {"w": w, "h": h}, "rotated": false, "trimmed": false}),
                    )
                })
                .collect();
            project::write_json(
                &map,
                &json!({"frames": frames, "meta": {"image": name.rsplit('/').next(),
                    "size": {"w": w, "h": h}, "scale": "1", "app": "ZLO"}}),
            )?;
            noted(
                &name,
                json!({"op": "atlas", "from": a.paths, "wall": project::now_ms()}),
            )?;
            Ok(json!({"path": name, "w": w, "h": h, "frames": a.paths.len()}))
        }
        "cutout" | "recolour" | "scale" => {
            let mut picture = open(dir, &a.path)?;
            match a.op.as_str() {
                "cutout" => cut_out(&mut picture, a.tolerance.unwrap_or(0.07).clamp(0.001, 0.5)),
                "scale" => {
                    // Pixel art: every pixel becomes a square.
                    let by = a.by.unwrap_or(2).clamp(2, 16);
                    let (w, h) = picture.dimensions();
                    if w.max(h).saturating_mul(by) > MAX_SIDE {
                        return Err(GameError::invalid(format!("larger than {MAX_SIDE} pixels")));
                    }
                    picture = image::imageops::resize(
                        &picture,
                        w * by,
                        h * by,
                        image::imageops::FilterType::Nearest,
                    );
                }
                _ => {
                    let art = crate::art::load(dir)?;
                    let colors: Vec<[u8; 3]> = art
                        .palettes
                        .iter()
                        .filter(|p| a.palette.as_ref().is_none_or(|name| &p.name == name))
                        .flat_map(|p| &p.colors)
                        .filter_map(|c| crate::art::hex(c))
                        .collect();
                    if colors.is_empty() {
                        return Err(GameError::invalid(
                            "The art direction names no such palette (action=art_set).",
                        ));
                    }
                    recolour(&mut picture, &colors);
                }
            }
            let (name, whole) = a.target(found, "png")?;
            project::write_bytes(&whole, &png(&picture)?)?;
            noted(&name, from(&a.op))?;
            Ok(json!({"path": name, "w": picture.width(), "h": picture.height()}))
        }
        "effect" => {
            let effect = a.effect.clone().unwrap_or_default();
            let sound = effect.make();
            let (name, whole) = a.target(found, "wav")?;
            project::write_bytes(&whole, &sound.bytes())?;
            noted(
                &name,
                json!({"op": "effect", "preset": effect.preset, "seed": effect.seed, "wall": project::now_ms()}),
            )?;
            Ok(json!({"path": name, "seconds": crate::lab::round(sound.seconds())}))
        }
        "loop" | "normalize" => {
            let whole = project::inside(dir, &a.path)?;
            let sound = Sound::open(&whole)
                .ok_or_else(|| GameError::invalid("Only WAV sounds can be worked on here."))?;
            let sound = if a.op == "loop" {
                sound.looped(a.seconds.unwrap_or(0.25).clamp(0.005, 10.0))
            } else {
                sound.normalized(a.loudness_db.unwrap_or(-16.0).clamp(-60.0, -3.0))
            };
            let (name, whole) = a.target(found, "wav")?;
            project::write_bytes(&whole, &sound.bytes())?;
            noted(&name, from(&a.op))?;
            Ok(
                json!({"path": name, "seconds": crate::lab::round(sound.seconds()),
                "loudness_db": crate::lab::round(sound.loudness())}),
            )
        }
        _ => Err(GameError::invalid(
            "op is atlas, cutout, recolour, colours, slice, scale, effect, loop or normalize",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_pictures_do_not_overlap() {
        let sizes = [(30, 50), (64, 20), (10, 10), (33, 48), (64, 64)];
        let (w, h, places) = lay(&sizes, 2).unwrap();
        for (i, (x, y)) in places.iter().enumerate() {
            assert!(x + sizes[i].0 <= w && y + sizes[i].1 <= h);
            for (j, (ox, oy)) in places.iter().enumerate().skip(i + 1) {
                let apart = x + sizes[i].0 <= *ox
                    || ox + sizes[j].0 <= *x
                    || y + sizes[i].1 <= *oy
                    || oy + sizes[j].1 <= *y;
                assert!(apart, "{i} lies on {j}");
            }
        }
    }

    #[test]
    fn a_background_goes_and_the_same_colour_inside_stays() {
        let mut p = RgbaImage::from_pixel(9, 9, Rgba([255, 255, 255, 255]));
        for i in 2..7 {
            for (x, y) in [(i, 2), (i, 6), (2, i), (6, i)] {
                p.put_pixel(x, y, Rgba([200, 0, 0, 255]));
            }
        }
        cut_out(&mut p, 0.07);
        assert_eq!(p.get_pixel(0, 0).0[3], 0);
        assert_eq!(p.get_pixel(4, 4).0, [255, 255, 255, 255]);
        assert_eq!(p.get_pixel(2, 2).0[3], 255);
        assert_eq!(frames_of(&p), [[2, 2, 5, 5]]);
    }
}
