//! The game's assets: what is there, what it costs, where it is used and
//! where it came from (`zlo/assets.json`).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{Answer, GameError, args};
use crate::project::{self, now_ms};
use crate::{Found, Inner};

const FILE: &str = "assets.json";
const MOST: usize = 4_000;
const MAX_RAW_BYTES: u64 = 24 * 1024 * 1024;

/// Where an asset came from.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Origin {
    /// `made`, `generated`, `bought`, `free` or `placeholder`.
    pub(crate) origin: String,
    pub(crate) license: String,
    pub(crate) author: String,
    pub(crate) url: String,
    /// What it was generated with, each time.
    pub(crate) history: Vec<Value>,
    pub(crate) note: String,
}

pub(crate) fn kind(path: &Path) -> Option<&'static str> {
    let ending = path.extension()?.to_string_lossy().to_lowercase();
    Some(match ending.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "aseprite" | "ase" | "tga" | "ktx2" => {
            "picture"
        }
        "glb" | "gltf" | "fbx" | "obj" | "blend" | "vox" => "model",
        "wav" | "ogg" | "mp3" | "flac" | "m4a" => "sound",
        "glsl" | "wgsl" | "frag" | "vert" | "hlsl" | "gdshader" | "shader" => "shader",
        "ttf" | "otf" | "woff2" => "font",
        _ => return None,
    })
}

/// Everything there is to see in a file without drawing or playing it.
fn facts(dir: &Path, rel: &Path, kind: &str, bytes: u64) -> Value {
    let whole = dir.join(rel);
    let mut out = json!({"path": project::slashed(rel), "kind": kind, "bytes": bytes});
    match kind {
        "picture" => {
            if let Ok((w, h)) = image::image_dimensions(&whole) {
                out["w"] = json!(w);
                out["h"] = json!(h);
                // As it lies on the graphics card, without compression.
                out["texture_mb"] = json!(crate::lab::round(
                    f64::from(w) * f64::from(h) * 4.0 / 1_048_576.0
                ));
            }
            // A sheet's frames, as Aseprite and TexturePacker write them.
            if let Some(sheet) = beside(&whole, "json") {
                let frames = match &sheet["frames"] {
                    Value::Array(frames) => frames.len(),
                    Value::Object(frames) => frames.len(),
                    _ => 0,
                };
                if frames > 0 {
                    out["frames"] = json!(frames);
                    out["animations"] = json!(
                        sheet["meta"]["frameTags"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|t| t["name"].as_str())
                            .collect::<Vec<_>>()
                    );
                }
            }
        }
        "sound" => {
            if let Some(sound) = crate::sound::Sound::open(&whole) {
                out["seconds"] = json!(crate::lab::round(sound.seconds()));
                out["loudness_db"] = json!(crate::lab::round(sound.loudness()));
                out["peak"] = json!(crate::lab::round(sound.peak()));
                out["wave"] = json!(sound.wave(48));
            }
        }
        "model" => {
            if let Some(model) = gltf(&whole) {
                for (key, value) in model.as_object().into_iter().flatten() {
                    out[key.as_str()] = value.clone();
                }
            }
        }
        _ => {}
    }
    out
}

fn beside(path: &Path, ending: &str) -> Option<Value> {
    let bytes = std::fs::read(path.with_extension(ending)).ok()?; // silent-ok: most pictures are no sheet
    serde_json::from_slice(&bytes).ok()
}

/// What a glTF says of itself: its document is JSON, alone or first in a glb.
fn gltf(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(path).ok()?; // silent-ok: a model that cannot be read shows its size only
    let document: Value = if bytes.starts_with(b"glTF") {
        let length = u32::from_le_bytes(bytes.get(12..16)?.try_into().ok()?);
        serde_json::from_slice(bytes.get(20..20 + usize::try_from(length).ok()?)?).ok()?
    } else if path.extension().is_some_and(|x| x == "gltf") {
        serde_json::from_slice(&bytes).ok()?
    } else {
        return None;
    };
    let accessors = document["accessors"].as_array();
    let count = |ix: &Value| -> u64 {
        ix.as_u64()
            .and_then(|ix| accessors?.get(usize::try_from(ix).ok()?))
            .and_then(|a| a["count"].as_u64())
            .unwrap_or(0)
    };
    let triangles: u64 = document["meshes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|m| m["primitives"].as_array().into_iter().flatten())
        .map(|p| {
            let points = if p["indices"].is_null() {
                count(&p["attributes"]["POSITION"])
            } else {
                count(&p["indices"])
            };
            points / 3
        })
        .sum();
    let names = |key: &str| {
        document[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x["name"].as_str())
            .take(40)
            .collect::<Vec<_>>()
    };
    let bones: usize = document["skins"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| s["joints"].as_array().map_or(0, Vec::len))
        .sum();
    // `name_LOD1` is how levels of detail are told apart everywhere.
    let levels = names("nodes")
        .iter()
        .filter(|n| n.to_lowercase().contains("lod"))
        .count();
    Some(json!({
        "triangles": triangles, "materials": names("materials"), "animations": names("animations"),
        "bones": bones, "textures": document["textures"].as_array().map_or(0, Vec::len),
        "levels_of_detail": levels,
    }))
}

pub(crate) fn read(found: &Found, raw: &Value) -> Answer {
    let dir = &found.dir;
    let wanted = raw["kind"].as_str();
    let query = raw["query"].as_str().map(str::to_lowercase);
    let origins: BTreeMap<String, Origin> = project::read(dir, FILE)?.unwrap_or_default();
    let files = project::files(dir, MOST * 4);
    // The names of assets as code writes them.
    let code: Vec<(String, String)> = files
        .iter()
        .filter(|(path, meta)| kind(path).is_none() && meta.len() < 400_000 && is_code(path))
        .filter_map(|(path, _)| {
            let text = std::fs::read_to_string(dir.join(path)).ok()?; // silent-ok: code that is no text names no asset
            Some((project::slashed(path), text))
        })
        .collect();
    let mut totals: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    let mut items = Vec::new();
    for (path, meta) in &files {
        let Some(kind) = kind(path) else { continue };
        let entry = totals.entry(kind).or_default();
        entry.0 += 1;
        entry.1 += meta.len();
        let name = project::slashed(path);
        if wanted.is_some_and(|w| w != kind)
            || query
                .as_ref()
                .is_some_and(|q| !name.to_lowercase().contains(q))
            || items.len() >= MOST
        {
            continue;
        }
        let mut item = facts(dir, path, kind, meta.len());
        let file = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let stem = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let used: Vec<&str> = code
            .iter()
            .filter(|(_, text)| {
                text.contains(&file)
                    || (stem.len() >= 4
                        && (text.contains(&format!("\"{stem}\""))
                            || text.contains(&format!("'{stem}'"))))
            })
            .map(|(path, _)| path.as_str())
            .take(8)
            .collect();
        item["used_by"] = json!(used);
        // Left out where nobody noted one.
        if let Some(origin) = origins.get(&name) {
            item["origin"] = json!(origin);
        }
        items.push(item);
    }
    let unused: Vec<&str> = items
        .iter()
        .filter(|i| i["used_by"].as_array().is_some_and(Vec::is_empty))
        .filter_map(|i| i["path"].as_str())
        .take(60)
        .collect();
    let unlicensed: Vec<&str> = items
        .iter()
        .filter(|i| {
            let origin = &i["origin"];
            origin.is_null() || (origin["origin"] != "made" && origin["license"] == "")
        })
        .filter_map(|i| i["path"].as_str())
        .take(60)
        .collect();
    let limit = usize::try_from(raw["limit"].as_u64().unwrap_or(300)).unwrap_or(300);
    Ok(json!({
        "totals": totals.iter().map(|(kind, (n, bytes))| json!({"kind": kind, "count": n, "bytes": bytes}))
            .collect::<Vec<_>>(),
        "unused": unused, "origin_unknown": unlicensed,
        "assets": items.into_iter().take(limit).collect::<Vec<_>>(),
    }))
}

fn is_code(path: &Path) -> bool {
    path.extension().is_some_and(|x| {
        matches!(
            x.to_string_lossy().to_lowercase().as_str(),
            "js" | "mjs"
                | "ts"
                | "tsx"
                | "jsx"
                | "json"
                | "html"
                | "css"
                | "gd"
                | "tscn"
                | "tres"
                | "rs"
                | "ron"
                | "toml"
                | "cs"
                | "unity"
                | "prefab"
                | "cpp"
                | "h"
                | "lua"
                | "py"
        )
    })
}

/// A picture or sound for the app to show.
pub(crate) fn raw(dir: &Path, path: &str) -> Option<(String, Vec<u8>)> {
    let whole = project::inside(dir, path).ok()?; // silent-ok: a path outside the game is no file of it
    let mime = match whole.extension()?.to_string_lossy().to_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "mp3" => "audio/mpeg",
        _ => return None,
    };
    let meta = std::fs::metadata(&whole).ok()?; // silent-ok: a file that is gone is not shown
    if !meta.is_file() || meta.len() > MAX_RAW_BYTES {
        return None;
    }
    Some((mime.to_string(), std::fs::read(whole).ok()?))
}

/// Notes where the asset at `path` came from, beside what was known.
pub(crate) fn note(
    dir: &Path,
    path: &str,
    change: impl FnOnce(&mut Origin),
) -> Result<Origin, GameError> {
    project::inside(dir, path)?;
    let mut all: BTreeMap<String, Origin> = project::read(dir, FILE)?.unwrap_or_default();
    let entry = all.entry(path.replace('\\', "/")).or_default();
    change(entry);
    let noted = entry.clone();
    project::write(dir, FILE, &all)?;
    Ok(noted)
}

impl Inner {
    pub(crate) fn asset_note(&self, found: &Found, raw: &Value) -> Answer {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Given {
            path: String,
            origin: Option<String>,
            license: Option<String>,
            author: Option<String>,
            url: Option<String>,
            note: Option<String>,
            /// What it was generated with: `{"prompt", "model"}`.
            generated: Option<Value>,
        }
        let a: Given = args(raw)?;
        if !found.dir.join(&a.path).is_file() {
            return Err(GameError::not_found(format!(
                "{:?} is no file of the game.",
                a.path
            )));
        }
        let noted = note(&found.dir, &a.path, |o| {
            for (field, given) in [
                (&mut o.origin, a.origin),
                (&mut o.license, a.license),
                (&mut o.author, a.author),
                (&mut o.url, a.url),
                (&mut o.note, a.note),
            ] {
                if let Some(given) = given {
                    *field = given;
                }
            }
            if let Some(mut generated) = a.generated
                && generated.is_object()
            {
                generated["wall"] = json!(now_ms());
                o.history.push(generated);
                if o.origin.is_empty() {
                    o.origin = "generated".into();
                }
            }
        })?;
        self.touch_project(found.id());
        Ok(json!({"path": a.path, "origin": noted}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_tells_its_triangles_and_animations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hero.gltf");
        let document = json!({
            "accessors": [{"count": 300}, {"count": 99}],
            "meshes": [{"primitives": [{"indices": 0, "attributes": {"POSITION": 1}}, {"attributes": {"POSITION": 1}}]}],
            "animations": [{"name": "run"}], "nodes": [{"name": "Hero_LOD1"}],
        });
        std::fs::write(&path, document.to_string()).unwrap();
        let facts = gltf(&path).unwrap();
        assert_eq!(facts["triangles"], 133);
        assert_eq!(facts["animations"], json!(["run"]));
        assert_eq!(facts["levels_of_detail"], 1);
    }
}
