//! Taking a game in: its record, `zlo/game.json`, and the plugin of its
//! engine. And writing a tuned number back into the source.

use std::path::{Path, PathBuf};

use ironclaw_product_contracts::games::GameCaller;
use serde_json::{Value, json};

use crate::error::{Answer, GameError};
use crate::live::Param;
use crate::project::{self, Engine, FOLDER, Launch, Manifest};
use crate::{Found, Inner};

/// A file ZLO puts into a game, and what is in it.
type Shipped = (&'static str, &'static str);

const WEB: &[Shipped] = &[
    ("zlo/zlo-game.js", include_str!("../sdk/web/zlo-game.js")),
    ("zlo/zlo-sim.mjs", include_str!("../sdk/web/zlo-sim.mjs")),
    ("zlo/serve.mjs", include_str!("../sdk/web/serve.mjs")),
];
const GODOT: &[Shipped] = &[
    (
        "addons/zlo_bridge/plugin.cfg",
        include_str!("../sdk/godot/addons/zlo_bridge/plugin.cfg"),
    ),
    (
        "addons/zlo_bridge/plugin.gd",
        include_str!("../sdk/godot/addons/zlo_bridge/plugin.gd"),
    ),
    (
        "addons/zlo_bridge/zlo_bridge.gd",
        include_str!("../sdk/godot/addons/zlo_bridge/zlo_bridge.gd"),
    ),
];
const UNITY: &[Shipped] = &[
    (
        "Assets/ZLO/ZloBridge.cs",
        include_str!("../sdk/unity/ZloBridge.cs"),
    ),
    (
        "Assets/ZLO/ZLO.asmdef",
        include_str!("../sdk/unity/ZLO.asmdef"),
    ),
];
const BEVY: &[Shipped] = &[(
    "src/zlo_bridge.rs",
    include_str!("../sdk/bevy/zlo_bridge.rs.txt"),
)];
const UNREAL: &[Shipped] = &[
    (
        "Plugins/ZloBridge/ZloBridge.uplugin",
        include_str!("../sdk/unreal/ZloBridge.uplugin"),
    ),
    (
        "Plugins/ZloBridge/Source/ZloBridge/ZloBridge.Build.cs",
        include_str!("../sdk/unreal/ZloBridge.Build.cs"),
    ),
    (
        "Plugins/ZloBridge/Source/ZloBridge/Public/ZloBridgeSubsystem.h",
        include_str!("../sdk/unreal/ZloBridgeSubsystem.h"),
    ),
    (
        "Plugins/ZloBridge/Source/ZloBridge/Private/ZloBridgeSubsystem.cpp",
        include_str!("../sdk/unreal/ZloBridgeSubsystem.cpp"),
    ),
];

/// A small game to begin with: melee in an arena, linked, tuned and testable.
const ARENA: &[Shipped] = &[
    ("index.html", include_str!("../templates/arena/index.html")),
    ("src/main.js", include_str!("../templates/arena/main.js")),
    ("src/rules.js", include_str!("../templates/arena/rules.js")),
    ("src/draw.js", include_str!("../templates/arena/draw.js")),
    (
        "zlo/headless.mjs",
        include_str!("../templates/arena/headless.mjs"),
    ),
    (
        "zlo/game.json",
        include_str!("../templates/arena/game.json"),
    ),
    (
        "zlo/design.json",
        include_str!("../templates/arena/design.json"),
    ),
    ("zlo/art.json", include_str!("../templates/arena/art.json")),
    ("README.md", include_str!("../templates/arena/README.md")),
];

const GUIDES: &[Shipped] = &[
    ("overview", include_str!("../guide/overview.md")),
    ("web", include_str!("../guide/web.md")),
    ("engines", include_str!("../guide/engines.md")),
    ("input", include_str!("../guide/input.md")),
    ("moments", include_str!("../guide/moments.md")),
    ("simulate", include_str!("../guide/simulate.md")),
    ("playtest", include_str!("../guide/playtest.md")),
    ("variants", include_str!("../guide/variants.md")),
    ("design", include_str!("../guide/design.md")),
    ("assets", include_str!("../guide/assets.md")),
];

pub(crate) fn guide(raw: &Value) -> Answer {
    let topic = raw["topic"].as_str().unwrap_or("overview");
    GUIDES
        .iter()
        .find(|(name, _)| *name == topic)
        .map(|(name, text)| json!({"topic": name, "guide": text}))
        .ok_or_else(|| {
            let names: Vec<&str> = GUIDES.iter().map(|g| g.0).collect();
            GameError::invalid(format!("topic is one of {}", names.join(", ")))
        })
}

fn shipped(engine: Engine) -> &'static [Shipped] {
    match engine {
        Engine::Web => WEB,
        Engine::Godot => GODOT,
        Engine::Unity => UNITY,
        Engine::Bevy => BEVY,
        Engine::Unreal => UNREAL,
    }
}

/// Writes `files` into `dir`. ZLO's own are brought up to date; a file of the
/// game that is there stays as it is.
fn place(dir: &Path, files: &[Shipped], own: bool) -> Result<Vec<&'static str>, GameError> {
    let mut written = Vec::new();
    for (name, text) in files {
        let path = project::inside(dir, name)?;
        let there = std::fs::read_to_string(&path).ok(); // silent-ok: a file that is not there is written
        if there.as_deref() == Some(*text) || (there.is_some() && !own) {
            continue;
        }
        project::write_bytes(&path, text.as_bytes())?;
        written.push(*name);
    }
    Ok(written)
}

/// ZLO's own files in a game speak with the engine that shipped them: before a
/// launch those that are there are brought up to its version. None is added.
pub(crate) fn refresh(dir: &Path, engine: Engine) -> Result<(), GameError> {
    for file in shipped(engine) {
        if project::inside(dir, file.0)?.is_file() {
            place(dir, std::slice::from_ref(file), true)?;
        }
    }
    Ok(())
}

/// Loads the plugin before anything else of the page: it has to be there
/// when the game asks for its first frame.
fn link_page(dir: &Path) -> Result<Option<String>, GameError> {
    const TAG: &str = "<script src=\"./zlo/zlo-game.js\"></script>";
    for name in ["index.html", "public/index.html", "src/index.html"] {
        let path = dir.join(name);
        let Ok(page) = std::fs::read_to_string(&path) else {
            continue; // silent-ok: the next place it may be in
        };
        if page.contains("zlo-game.js") {
            return Ok(None);
        }
        let lower = page.to_ascii_lowercase();
        let at = lower
            .find("<head>")
            .map(|i| i + "<head>".len())
            .or_else(|| lower.find("<script"))
            .or_else(|| lower.find("<body"));
        let Some(at) = at else { continue };
        let page = format!("{}\n    {TAG}\n{}", &page[..at], &page[at..]); // safety: found by `find` in its ASCII lower case, which has the same length
        project::write_bytes(&path, page.as_bytes())?;
        return Ok(Some(name.to_string()));
    }
    Ok(None)
}

impl Inner {
    fn folder(&self, caller: &GameCaller, raw: &Value) -> Result<PathBuf, GameError> {
        let given = raw["dir"].as_str().map(str::trim).filter(|d| !d.is_empty());
        let dir = match (given, &caller.folder) {
            (Some(dir), folder) => {
                let dir = PathBuf::from(dir);
                match (dir.is_absolute(), folder) {
                    (true, _) => dir,
                    (false, Some(folder)) => folder.join(dir),
                    (false, None) => {
                        return Err(GameError::invalid("dir must be a whole path"));
                    }
                }
            }
            (None, Some(folder)) => folder.clone(),
            (None, None) => return Err(GameError::invalid("dir is required: the game's folder")),
        };
        // Not a home folder or a drive: the whole of it would be the game.
        if dir.parent().is_none() || Some(dir.as_os_str()) == std::env::var_os("HOME").as_deref() {
            return Err(GameError::invalid(format!(
                "{} is no folder of one game",
                dir.display()
            )));
        }
        Ok(dir)
    }

    pub(crate) fn set_up(&self, caller: &GameCaller, raw: &Value, install: bool) -> Answer {
        let dir = self.folder(caller, raw)?;
        let dir = dir
            .canonicalize()
            .map_err(|e| GameError::io(dir.display(), e))?;
        if !dir.is_dir() {
            return Err(GameError::invalid(format!(
                "{} is no folder",
                dir.display()
            )));
        }
        let mut manifest = Manifest::read(&dir)?;
        if let Some(engine) = raw.get("engine").filter(|e| !e.is_null()) {
            manifest.engine = serde_json::from_value(engine.clone())
                .map_err(|_| GameError::invalid("engine is web, godot, bevy, unity or unreal"))?;
        }
        let name = raw["name"]
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .or_else(|| manifest.name.clone())
            .unwrap_or_else(|| {
                dir.file_name()
                    .map_or_else(|| "Game".into(), |n| n.to_string_lossy().into_owned())
            });
        let id = self.take_in(caller, &name, &dir, manifest.engine)?;
        let mut written: Vec<String> = Vec::new();
        if install {
            written.extend(
                place(&dir, shipped(manifest.engine), true)?
                    .into_iter()
                    .map(str::to_string),
            );
            if manifest.engine == Engine::Web {
                written.extend(link_page(&dir)?);
            }
        }
        manifest.name = Some(name);
        self.write_manifest(&dir, &id, &manifest)?;
        let next = match manifest.engine {
            Engine::Web => {
                "The page loads zlo/zlo-game.js, which does nothing unless ZLO started the game. Tell it of your entities, state and tuning (action=guide topic=web), then action=play."
            }
            Engine::Godot => {
                "Switch the ZLO Bridge plugin on (Project Settings → Plugins), then action=play. topic=engines says how nodes are named and tuned."
            }
            Engine::Bevy => {
                "Add `mod zlo_bridge;` and the `zlo` feature as topic=engines says, then action=play."
            }
            Engine::Unity | Engine::Unreal => {
                "Open the project in its editor and press Play: the plugin links by itself (action=guide topic=engines)."
            }
        };
        self.touch_project(&id);
        Ok(json!({
            "game": id, "engine": manifest.engine, "written": written,
            "launch": manifest.launch, "next": next,
        }))
    }

    pub(crate) fn new_game(&self, caller: &GameCaller, raw: &Value) -> Answer {
        let name = raw["name"].as_str().unwrap_or("Arena").trim().to_string();
        let dir = match raw["dir"].as_str() {
            Some(_) => self.folder(caller, raw)?,
            // Beside what the agent works on, else among ZLO's own games.
            None => caller
                .folder
                .clone()
                .unwrap_or_else(|| self.home.join("new"))
                .join(project::slug(&name)),
        };
        let taken = std::fs::read_dir(&dir).is_ok_and(|mut entries| entries.next().is_some());
        if taken {
            return Err(GameError::invalid(format!(
                "{} is not empty. action=setup takes in a game that is there.",
                dir.display()
            )));
        }
        std::fs::create_dir_all(&dir).map_err(|e| GameError::io(dir.display(), e))?;
        place(&dir, ARENA, false)?;
        let mut given = raw.clone();
        given["dir"] = json!(dir);
        given["name"] = json!(name);
        given["engine"] = json!("web");
        let mut answer = self.set_up(caller, &given, true)?;
        answer["dir"] = json!(dir);
        answer["next"] = json!(
            "A playable arena: src/rules.js holds the rules without a picture, src/draw.js the \
             picture, src/main.js ties both to ZLO. action=play starts it."
        );
        Ok(answer)
    }

    fn take_in(
        &self,
        caller: &GameCaller,
        name: &str,
        dir: &Path,
        engine: Engine,
    ) -> Result<String, GameError> {
        let owner = caller.user_id.as_str();
        let mut state = self.state();
        if let Some(known) = state
            .games
            .iter_mut()
            .find(|g| g.owner == owner && g.dir == dir)
        {
            known.name = name.to_string();
            known.engine = engine;
            if let Some(thread) = &caller.thread_id {
                known
                    .thread
                    .get_or_insert_with(|| thread.as_str().to_string());
            }
            let id = known.id.clone();
            self.save(&state.games)?;
            return Ok(id);
        }
        let mut record = crate::record(owner, name, dir.to_path_buf(), engine);
        record.thread = caller.thread_id.as_ref().map(|t| t.as_str().to_string());
        let id = record.id.clone();
        state.games.push(record);
        self.save(&state.games)?;
        Ok(id)
    }

    /// Keeps what the file says that this version does not know.
    fn write_manifest(&self, dir: &Path, id: &str, manifest: &Manifest) -> Result<(), GameError> {
        let mut whole: Value = project::read(dir, "game.json")?.unwrap_or_else(|| json!({}));
        let known = serde_json::to_value(manifest).map_err(|e| GameError::io("game.json", e))?;
        for (key, value) in known.as_object().into_iter().flatten() {
            whole[key.as_str()] = value.clone();
        }
        // A working copy is known by it.
        whole["id"] = json!(id);
        project::write(dir, "game.json", &whole)
    }

    pub(crate) fn update(&self, found: &Found, raw: &Value) -> Answer {
        if let Some(name) = raw["name"]
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            self.change_record(found.id(), |g| g.name = name.to_string())?;
        }
        if let Some(thread) = raw["thread"].as_str() {
            let profile = raw["profile"].as_str().map(str::to_string);
            self.change_record(found.id(), |g| {
                g.thread = (!thread.is_empty()).then(|| thread.to_string());
                g.profile = profile.or(g.profile.take());
            })?;
        }
        if let Some(front) = raw["front"].as_str() {
            self.with_session(found.id(), |s| {
                if s.client(Some(front)).is_some() {
                    s.front = Some(front.to_string());
                }
            });
            self.touch(found.id());
        }
        if let Some(changes) = raw["manifest"].as_object() {
            let mut whole = serde_json::to_value(found.manifest()?)
                .map_err(|e| GameError::io("game.json", e))?;
            for (key, value) in changes {
                whole[key.as_str()] = value.clone();
            }
            let manifest: Manifest = crate::error::args(&whole)?;
            for launch in &manifest.launch {
                let Launch { command, url, .. } = launch;
                if command.is_none() && url.is_none() {
                    return Err(GameError::invalid("a launch needs a command or a url"));
                }
            }
            self.write_manifest(&found.dir, found.id(), &manifest)?;
            self.touch_project(found.id());
        }
        Ok(self.status(found))
    }

    /// ZLO forgets the game; its folder stays as it is.
    pub(crate) fn remove(&self, found: &Found) -> Answer {
        self.stop(found, &Value::Null)?;
        {
            let mut state = self.state();
            state.games.retain(|g| g.id != found.game.id);
            state.live.remove(found.id());
            self.save(&state.games)?;
        }
        self.touch_project(found.id());
        Ok(json!({"removed": found.id(), "folder_kept": found.game.dir}))
    }
}

/// Writes `param`'s value where the source holds its default: a number in
/// `zlo/tuning.json`, else the literal in `ZLO.tune("name", 65`. `None` when
/// neither says it plainly, or it is said twice.
pub(crate) fn write_param(dir: &Path, param: &Param) -> Result<Option<String>, GameError> {
    let table = format!("{FOLDER}/tuning.json");
    if let Some(mut values) = project::read::<Value>(dir, "tuning.json")?
        && !values[param.name.as_str()].is_null()
    {
        values[param.name.as_str()] = param.value.clone();
        project::write(dir, "tuning.json", &values)?;
        return Ok(Some(table));
    }
    let Ok(value) = serde_json::to_string(&param.value) else {
        return Ok(None);
    };
    let mut hit: Option<(PathBuf, String)> = None;
    for (path, meta) in project::files(dir, 6_000) {
        let source = path.extension().is_some_and(|x| {
            matches!(
                x.to_string_lossy().as_ref(),
                "js" | "mjs" | "ts" | "tsx" | "jsx" | "gd" | "rs" | "cs" | "cpp" | "h"
            )
        });
        if !source || meta.len() > 1_000_000 {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(dir.join(&path)) else {
            continue; // silent-ok: a file that is no text holds no literal
        };
        for quote in ['"', '\'', '`'] {
            let name = format!("{quote}{}{quote}", param.name);
            let mut from = 0;
            while let Some(at) = text[from..].find(&name).map(|i| i + from) {
                from = at + name.len();
                let (before, after) = (&text[..at], &text[from..]); // safety: both from `find`
                let Some(start) = value_after(before, after).map(|n| from + n) else {
                    continue;
                };
                let Some(end) = literal(&text[start..]).map(|n| start + n) else {
                    continue;
                };
                if hit.is_some() {
                    // Which of the two counts is not for this to guess.
                    return Ok(None);
                }
                let new = format!("{}{value}{}", &text[..start], &text[end..]); // safety: both next to ASCII found by `find`
                hit = Some((path.clone(), new));
            }
        }
    }
    let Some((path, text)) = hit else {
        return Ok(None);
    };
    project::write_bytes(&dir.join(&path), text.as_bytes())?;
    Ok(Some(project::slashed(&path)))
}

/// Where the value of a name begins, counted from the end of the name: in a
/// call, `tune("name", VALUE`, or in a table the calls are made from,
/// `"name": VALUE` and `"name": [VALUE`.
fn value_after(before: &str, after: &str) -> Option<usize> {
    let skip = |at: usize| at + (after[at..].len() - after[at..].trim_start().len());
    let next = skip(0);
    let before = before.trim_end();
    if let Some(call) = before.strip_suffix('(') {
        let call = call.trim_end();
        let tunes = call.ends_with("tune") || call.ends_with("Tune");
        return (tunes && after[next..].starts_with(',')).then(|| skip(next + 1));
    }
    if !after[next..].starts_with(':') {
        return None;
    }
    let value = skip(next + 1);
    Some(if after[value..].starts_with('[') {
        skip(value + 1)
    } else {
        value
    })
}

/// How long the plain value `text` begins with is: a number, `true`, or a
/// quoted word.
fn literal(text: &str) -> Option<usize> {
    let first = text.chars().next()?;
    if first == '"' || first == '\'' {
        return text[1..].find(first).map(|i| i + 2);
    }
    for word in ["true", "false"] {
        if text.starts_with(word) {
            return Some(word.len());
        }
    }
    let end = text
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | 'e' | '_')))
        .unwrap_or(text.len());
    let number = text[..end].replace('_', ""); // safety: from `find`
    // `3 * SIZE` is no plain number.
    let after = text[end..].trim_start().chars().next();
    (number.parse::<f64>().is_ok() && matches!(after, Some(',' | ')' | ']' | '}') | None))
        .then_some(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn param(name: &str, value: Value) -> Param {
        Param {
            name: name.into(),
            value,
            ..Param::default()
        }
    }

    #[test]
    fn a_tuned_number_goes_back_to_where_the_source_says_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("combat.js");
        std::fs::write(
            &file,
            "const stop = ZLO.tune('heavy.stop', 65, { max: 200 });\nconst far = ZLO.tune(\"far\", 3 * TILE);\n",
        )
        .unwrap();
        let wrote = write_param(dir.path(), &param("heavy.stop", json!(82.5))).unwrap();
        assert_eq!(wrote.as_deref(), Some("combat.js"));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(
            text.starts_with("const stop = ZLO.tune('heavy.stop', 82.5, { max: 200 });"),
            "{text}"
        );
        // A table the calls are made from is as good.
        std::fs::write(
            dir.path().join("numbers.js"),
            "export const N = { 'Impact.hitstop': [55, { max: 220 }], 'Dodge.speed': 760 };\n",
        )
        .unwrap();
        for (name, value) in [("Impact.hitstop", 95), ("Dodge.speed", 800)] {
            let wrote = write_param(dir.path(), &param(name, json!(value))).unwrap();
            assert_eq!(wrote.as_deref(), Some("numbers.js"));
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("numbers.js")).unwrap(),
            "export const N = { 'Impact.hitstop': [95, { max: 220 }], 'Dodge.speed': 800 };\n"
        );
        // A sum is not replaced by its result, nor is a name nobody uses.
        assert_eq!(
            write_param(dir.path(), &param("far", json!(9))).unwrap(),
            None
        );
        assert_eq!(
            write_param(dir.path(), &param("gone", json!(9))).unwrap(),
            None
        );
    }

    #[test]
    fn the_plugin_is_loaded_before_the_game_and_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let page = dir.path().join("index.html");
        std::fs::write(
            &page,
            "<html><head><script src=\"g.js\"></script></head></html>",
        )
        .unwrap();
        assert_eq!(
            link_page(dir.path()).unwrap().as_deref(),
            Some("index.html")
        );
        let text = std::fs::read_to_string(&page).unwrap();
        assert!(text.find("zlo-game.js").unwrap() < text.find("g.js\"").unwrap());
        assert_eq!(link_page(dir.path()).unwrap(), None);
    }
}
