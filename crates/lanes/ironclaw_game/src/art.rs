//! Art direction (`zlo/art.json`): what the game's pictures and sounds have in
//! common. Agents read it before they make an asset, and a picture can be
//! held against its palette.

use std::path::Path;

use ironclaw_product_contracts::games::GameAction;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{Answer, GameError, args};
use crate::project;
use crate::{Found, Inner};

/// A colour this near one of the palette's passes for it, in OKLab.
const NEAR: f64 = 0.055;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Art {
    /// `{"name", "colors": ["#rrggbb", …]}`
    pub(crate) palettes: Vec<Palette>,
    /// Approved pictures, by their path in the game or a link.
    pub(crate) references: Vec<Value>,
    pub(crate) proportions: String,
    pub(crate) lighting: String,
    pub(crate) typography: String,
    pub(crate) animation: String,
    pub(crate) sound: String,
    pub(crate) avoid: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Palette {
    pub(crate) name: String,
    pub(crate) colors: Vec<String>,
}

pub(crate) fn load(dir: &Path) -> Result<Art, GameError> {
    Ok(project::read(dir, "art.json")?.unwrap_or_default())
}

pub(crate) fn read(found: &Found, action: GameAction, raw: &Value) -> Answer {
    let art = load(&found.dir)?;
    if action == GameAction::Art {
        return Ok(json!({"art": art}));
    }
    let path = raw["path"]
        .as_str()
        .ok_or_else(|| GameError::invalid("path is required: a picture of the game"))?;
    let picture = crate::asset_tools::open(&found.dir, path)?;
    let colors: Vec<[f64; 3]> = art
        .palettes
        .iter()
        .filter(|p| raw["palette"].as_str().is_none_or(|name| p.name == name))
        .flat_map(|p| &p.colors)
        .filter_map(|c| hex(c))
        .map(oklab)
        .collect();
    if colors.is_empty() {
        return Err(GameError::invalid(
            "The art direction names no palette yet (action=art_set).",
        ));
    }
    let (mut seen, mut near) = (0u64, 0u64);
    let mut off: std::collections::HashMap<[u8; 3], u64> = Default::default();
    // Every pixel of a small picture, a grid over a large one.
    let step = ((picture.width() * picture.height()) / 40_000).max(1);
    for (n, pixel) in picture.pixels().enumerate() {
        if !(n as u32).is_multiple_of(step) || pixel.0[3] < 40 {
            continue;
        }
        let [r, g, b, _] = pixel.0;
        seen += 1;
        let lab = oklab([r, g, b]);
        if colors.iter().any(|c| distance(*c, lab) <= NEAR) {
            near += 1;
        } else {
            // Told by the shade, not by each pixel.
            *off.entry([r & 0xf0, g & 0xf0, b & 0xf0]).or_default() += 1;
        }
    }
    let mut strays: Vec<([u8; 3], u64)> = off.into_iter().collect();
    strays.sort_by_key(|s| std::cmp::Reverse(s.1));
    let share = near as f64 / (seen as f64).max(1.0);
    Ok(json!({
        "path": path,
        "on_palette": crate::lab::round(share),
        "holds": share >= 0.9,
        "strays": strays.iter().take(6).map(|([r, g, b], n)| json!({
            "color": format!("#{r:02x}{g:02x}{b:02x}"),
            "share": crate::lab::round(*n as f64 / (seen as f64).max(1.0)),
        })).collect::<Vec<_>>(),
    }))
}

pub(crate) fn hex(color: &str) -> Option<[u8; 3]> {
    let digits = color.trim().strip_prefix('#')?;
    if digits.len() != 6 || !digits.is_ascii() {
        return None;
    }
    let n = u32::from_str_radix(digits, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

/// Distances in it are about as large as they look.
pub(crate) fn oklab([r, g, b]: [u8; 3]) -> [f64; 3] {
    let line = |v: u8| {
        let v = f64::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = (line(r), line(g), line(b));
    let l = (0.412_221_47 * r + 0.536_332_54 * g + 0.051_445_99 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_55 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_84 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_05 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_04 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

pub(crate) fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(a, b)| (a - b).powi(2))
        .sum::<f64>()
        .sqrt()
}

impl Inner {
    pub(crate) fn art(&self, found: &Found, raw: &Value) -> Answer {
        let given: Value = raw["art"].clone();
        let Some(given) = given.as_object().filter(|g| !g.is_empty()) else {
            return Err(GameError::invalid(
                "art is required: the parts to set, such as {\"lighting\": \"…\", \"palettes\": [{\"name\": \"base\", \"colors\": [\"#1b1b2f\"]}]}",
            ));
        };
        // Parts nobody named stay as they are.
        let mut whole =
            serde_json::to_value(load(&found.dir)?).map_err(|e| GameError::io("art.json", e))?;
        for (part, value) in given {
            whole[part] = value.clone();
        }
        let art: Art = args(&whole)?;
        if let Some(bad) = art
            .palettes
            .iter()
            .flat_map(|p| &p.colors)
            .find(|c| hex(c).is_none())
        {
            return Err(GameError::invalid(format!(
                "{bad:?} is no colour like #1b1b2f"
            )));
        }
        project::write(&found.dir, "art.json", &art)?;
        self.touch_project(found.id());
        Ok(json!({"art": art}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shades_of_one_colour_are_near_and_another_is_not() {
        let near =
            |a: &str, b: &str| distance(oklab(hex(a).unwrap()), oklab(hex(b).unwrap())) <= NEAR;
        assert!(near("#d04040", "#cc4444"));
        assert!(!near("#d04040", "#40d040"));
        assert_eq!(hex("d04040"), None);
        assert_eq!(hex("#ééé"), None);
    }
}
