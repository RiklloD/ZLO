//! What ZLO knows of a game: its record (`<ZLO home>/games/games.json`) and
//! the `zlo/` folder in the game's own repository, which travels with it.
//!
//! | File in `zlo/` | Holds |
//! |---|---|
//! | `game.json` | how it is launched, simulated and tested; its budgets |
//! | `design.json`, `art.json` | the living design document and the art direction |
//! | `assets.json` | where assets came from |
//! | `findings.json`, `variants.json` | what playtests found; playable variants |
//! | `moments/`, `labs/` | moments of play to go back to; simulations and what they said |
//! | `local/` | pictures and logs of this computer, ignored by Git |

use std::path::{Component, Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::GameError;

/// The folder of a game that ZLO writes in.
pub(crate) const FOLDER: &str = "zlo";
/// No file of `zlo/` is read past this size.
const MAX_FILE_BYTES: u64 = 24 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Engine {
    #[default]
    Web,
    Godot,
    Bevy,
    Unity,
    Unreal,
}

impl Engine {
    /// By the files an engine always leaves in a project.
    pub(crate) fn of(dir: &Path) -> Self {
        if dir.join("project.godot").is_file() {
            return Self::Godot;
        }
        if dir.join("ProjectSettings/ProjectVersion.txt").is_file() {
            return Self::Unity;
        }
        let unreal = std::fs::read_dir(dir).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|e| e.path().extension().is_some_and(|x| x == "uproject"))
        });
        if unreal {
            return Self::Unreal;
        }
        let cargo = std::fs::read_to_string(dir.join("Cargo.toml"));
        if cargo.is_ok_and(|text| text.contains("bevy")) {
            return Self::Bevy;
        }
        Self::Web
    }
}

/// A game ZLO was told of.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GameRecord {
    pub(crate) id: String,
    pub(crate) owner: String,
    pub(crate) name: String,
    pub(crate) dir: PathBuf,
    #[serde(default)]
    pub(crate) engine: Engine,
    #[serde(default)]
    pub(crate) added_at: i64,
    #[serde(default)]
    pub(crate) last_played: Option<i64>,
    /// The agent that works on it: its profile and its conversation.
    #[serde(default)]
    pub(crate) profile: Option<String>,
    #[serde(default)]
    pub(crate) thread: Option<String>,
    /// Commands the person let this game run, by their digest: a repository
    /// that changes what "Play" starts is asked about again.
    #[serde(default)]
    pub(crate) trusted: Vec<String>,
    /// The same for commands an agent named in a call that was then allowed.
    /// The person was perhaps not asked, so they still see each once.
    #[serde(default)]
    pub(crate) named: Vec<String>,
    /// Working copies of it that were taken in as variants. A path the game's
    /// own files name is one only when it stands here too.
    #[serde(default)]
    pub(crate) copies: Vec<PathBuf>,
}

/// One way to start the game.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Launch {
    pub(crate) name: String,
    /// Runs in the game's folder. `{port}` becomes a free port.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) command: Option<String>,
    /// Where a game in a browser answers; `{port}` as above.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) url: Option<String>,
    /// Words the command prints once it is ready, when no `url` says so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ready: Option<String>,
    /// A server several clients meet at, started before them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) server: Option<String>,
    /// ZLO watches the files and has the game load itself again. Off where
    /// the dev server does that.
    pub(crate) hot_reload: bool,
}

/// What the game keeps to. Nothing is checked that is not set.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Budgets {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) frame_ms_p95: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) frame_ms_worst: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) draw_calls: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) entities: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) memory_mb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) texture_mb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) triangles: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Manifest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) name: Option<String>,
    pub(crate) engine: Engine,
    pub(crate) launch: Vec<Launch>,
    /// Plays the game without a picture (`guide simulate`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) simulate: Option<String>,
    /// The game's own tests, run by `check`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) test: Option<String>,
    pub(crate) budgets: Budgets,
    /// How far back the rolling recording goes.
    pub(crate) record_seconds: u64,
    pub(crate) scenes: Vec<String>,
}

impl Default for Manifest {
    fn default() -> Self {
        Self {
            name: None,
            engine: Engine::Web,
            launch: Vec::new(),
            simulate: None,
            test: None,
            budgets: Budgets::default(),
            record_seconds: 60,
            scenes: Vec::new(),
        }
    }
}

impl Manifest {
    pub(crate) fn read(dir: &Path) -> Result<Self, GameError> {
        Ok(read(dir, "game.json")?.unwrap_or_else(|| Self::guessed(dir)))
    }

    /// How a game without `zlo/game.json` is most likely started.
    pub(crate) fn guessed(dir: &Path) -> Self {
        let engine = Engine::of(dir);
        let launch = match engine {
            Engine::Web => vec![web_launch(dir)],
            Engine::Godot => vec![command("dev", "godot --path .")],
            Engine::Bevy => vec![command("dev", "cargo run --features zlo")],
            // Play mode starts in the editor, which the bridge plugin links.
            Engine::Unity | Engine::Unreal => Vec::new(),
        };
        Self {
            engine,
            launch,
            ..Self::default()
        }
    }

    pub(crate) fn launch(&self, name: Option<&str>) -> Result<Launch, GameError> {
        match name {
            Some(name) => self.launch.iter().find(|l| l.name == name).cloned(),
            None => self.launch.first().cloned(),
        }
        .ok_or_else(|| {
            GameError::new(
                "no_launch",
                "zlo/game.json names no way to start this game. Unity and Unreal are started from \
                 their editor, where the ZLO plugin links them.",
            )
        })
    }
}

fn command(name: &str, line: &str) -> Launch {
    Launch {
        name: name.into(),
        command: Some(line.into()),
        ..Launch::default()
    }
}

fn web_launch(dir: &Path) -> Launch {
    let package: Option<Value> = std::fs::read(dir.join("package.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok()); // silent-ok: a package.json that cannot be read names no script
    let script = package.as_ref().and_then(|p| {
        ["dev", "start", "serve"]
            .into_iter()
            .find(|s| p["scripts"][*s].is_string())
    });
    let Some(script) = script else {
        return Launch {
            name: "dev".into(),
            command: Some("node zlo/serve.mjs {port}".into()),
            url: Some("http://127.0.0.1:{port}/".into()),
            hot_reload: true,
            ..Launch::default()
        };
    };
    let runner = if dir.join("bun.lock").is_file() || dir.join("bun.lockb").is_file() {
        "bun"
    } else if dir.join("pnpm-lock.yaml").is_file() {
        "pnpm"
    } else if dir.join("yarn.lock").is_file() {
        "yarn"
    } else {
        "npm"
    };
    let vite = package
        .as_ref()
        .and_then(|p| p["scripts"][script].as_str())
        .is_some_and(|line| line.contains("vite"));
    let (command, url) = if vite {
        (
            format!("{runner} run {script} -- --port {{port}} --strictPort"),
            "http://localhost:{port}/",
        )
    } else {
        (
            format!("PORT={{port}} {runner} run {script}"),
            "http://localhost:{port}/",
        )
    };
    Launch {
        name: script.into(),
        command: Some(command),
        url: Some(url.into()),
        ..Launch::default()
    }
}

/// `zlo/<name>` of a game, `None` when it is not there.
pub(crate) fn read<T: DeserializeOwned>(dir: &Path, name: &str) -> Result<Option<T>, GameError> {
    if !dir.is_dir() {
        return Ok(None);
    }
    let path = inside(dir, &format!("{FOLDER}/{name}"))?;
    match std::fs::metadata(&path) {
        Ok(meta) if meta.len() > MAX_FILE_BYTES => {
            return Err(GameError::io(path.display(), "the file is too large"));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(GameError::io(path.display(), e)),
    }
    let bytes = std::fs::read(&path).map_err(|e| GameError::io(path.display(), e))?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| GameError::io(path.display(), e))
}

pub(crate) fn write<T: Serialize>(dir: &Path, name: &str, value: &T) -> Result<(), GameError> {
    write_json(&inside(dir, &format!("{FOLDER}/{name}"))?, value)
}

/// Written whole beside it and moved into place: a reader never sees half.
pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), GameError> {
    let mut text = serde_json::to_vec_pretty(value).map_err(|e| GameError::io("json", e))?;
    text.push(b'\n');
    write_bytes(path, &text)
}

pub(crate) fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), GameError> {
    let fail = |e: std::io::Error| GameError::io(path.display(), e);
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(fail)?;
    }
    // A name nobody else has, made anew: two writers never share one, and a
    // link lying there under that name is not written through.
    let mut beside = path.as_os_str().to_owned();
    beside.push(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    let beside = PathBuf::from(beside);
    let put = || {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&beside)?;
        std::io::Write::write_all(&mut file, bytes)?;
        // A script stays one that can be run.
        if let Ok(before) = std::fs::metadata(path) {
            file.set_permissions(before.permissions())?;
        }
        drop(file);
        std::fs::rename(&beside, path)
    };
    put().map_err(|error| {
        if let Err(left) = std::fs::remove_file(&beside) {
            tracing::debug!(error = %left, "half a file was left behind");
        }
        fail(error)
    })
}

/// `zlo/local`, which Git never sees.
pub(crate) fn local(dir: &Path) -> Result<PathBuf, GameError> {
    let folder = inside(dir, &format!("{FOLDER}/local"))?;
    std::fs::create_dir_all(&folder).map_err(|e| GameError::io(folder.display(), e))?;
    let ignore = folder.join(".gitignore");
    if !ignore.exists() {
        write_bytes(&ignore, b"*\n")?;
    }
    Ok(folder)
}

/// `path` inside `dir`. Links are followed first, so none leads out of it.
pub(crate) fn inside(dir: &Path, path: &str) -> Result<PathBuf, GameError> {
    let outside = || GameError::invalid(format!("{path} is not in the game's folder"));
    let given = Path::new(path);
    let plain = given
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if !plain && !given.is_absolute() {
        return Err(outside());
    }
    let whole = dir.join(given);
    let root = dir
        .canonicalize()
        .map_err(|e| GameError::io(dir.display(), e))?;
    // A file still to be made is judged by the folder it will be in.
    let mut known = whole.as_path();
    let real = loop {
        match known.canonicalize() {
            Ok(real) => break real,
            // A link that leads nowhere yet would be written through.
            Err(_) if known.symlink_metadata().is_ok() => return Err(outside()),
            Err(_) => known = known.parent().ok_or_else(outside)?,
        }
    };
    if real.starts_with(&root) && !whole.components().any(|c| c == Component::ParentDir) {
        Ok(whole)
    } else {
        Err(outside())
    }
}

/// Folders of a game that hold nothing somebody made by hand.
pub(crate) fn skipped(name: &str) -> bool {
    matches!(
        name,
        "node_modules"
            | "target"
            | "dist"
            | "build"
            | "Library"
            | "Temp"
            | "Intermediate"
            | "Saved"
            | "DerivedDataCache"
            | "Binaries"
            | "obj"
            | "zlo"
    ) || name.starts_with('.')
}

/// The files of a game, by their path from its folder; `most` at the most.
pub(crate) fn files(dir: &Path, most: usize) -> Vec<(PathBuf, std::fs::Metadata)> {
    let mut found = Vec::new();
    let mut open = vec![dir.to_path_buf()];
    while let Some(folder) = open.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue; // silent-ok: a folder that cannot be read lists nothing
        };
        for entry in entries.flatten() {
            if found.len() >= most {
                return found;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            // A link is not followed: it may lead round in a circle.
            let Ok(kind) = entry.file_type() else {
                continue; // silent-ok: the file went away while the folder was read
            };
            if kind.is_dir() {
                if !skipped(&name) {
                    open.push(entry.path());
                }
            } else if kind.is_file()
                && let (Ok(meta), Ok(rel)) = (
                    entry.metadata(),
                    entry.path().strip_prefix(dir).map(Path::to_path_buf),
                )
            {
                found.push((rel, meta));
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

/// A path as every file of `zlo/` writes it.
pub(crate) fn slashed(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// A short name for a file or branch, from words.
pub(crate) fn slug(words: &str) -> String {
    let mut out = String::new();
    for c in words.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 40 {
            break;
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() { "game".into() } else { out }
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// An id that sorts by when it was made.
pub(crate) fn id(prefix: &str) -> String {
    let chance = uuid::Uuid::new_v4().simple().to_string();
    let short: String = chance.chars().take(6).collect();
    format!("{prefix}-{:x}-{short}", now_ms())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_stays_inside_the_game() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("art")).unwrap();
        assert!(inside(dir.path(), "art/new.png").is_ok());
        assert!(inside(dir.path(), "../secret").is_err());
        assert!(inside(dir.path(), "/etc/passwd").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", dir.path().join("art/out")).unwrap();
            assert!(inside(dir.path(), "art/out/passwd").is_err());
            // One that leads nowhere yet would be written through, and a whole
            // folder that is a link takes everything in it outside.
            let away = tempfile::tempdir().unwrap();
            let link = std::os::unix::fs::symlink::<PathBuf, PathBuf>;
            link(away.path().join("new"), dir.path().join("art/later")).unwrap();
            assert!(inside(dir.path(), "art/later").is_err());
            link(away.path().into(), dir.path().join(FOLDER)).unwrap();
            assert!(write(dir.path(), "findings.json", &1).is_err());
            assert!(local(dir.path()).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_file_is_replaced_whole_and_stays_what_it_was() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (tool, secret) = (dir.path().join("tool.sh"), dir.path().join("secret"));
        std::fs::write(&tool, "one").unwrap();
        std::fs::write(&secret, "mine").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Where an earlier version put its half-written file.
        std::os::unix::fs::symlink(&secret, dir.path().join("tool.sh.tmp")).unwrap();
        write_bytes(&tool, b"two").unwrap();
        assert_eq!(std::fs::read(&tool).unwrap(), b"two");
        assert_eq!(std::fs::read(&secret).unwrap(), b"mine");
        let mode = std::fs::metadata(&tool).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn a_game_without_a_manifest_is_started_by_what_its_folder_shows() {
        let dir = tempfile::tempdir().unwrap();
        let plain = Manifest::read(dir.path()).unwrap();
        assert!(plain.launch[0].hot_reload);
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"dev":"vite"}}"#,
        )
        .unwrap();
        let vite = Manifest::read(dir.path()).unwrap();
        assert_eq!(
            vite.launch[0].command.as_deref(),
            Some("npm run dev -- --port {port} --strictPort")
        );
        std::fs::write(dir.path().join("project.godot"), "").unwrap();
        assert_eq!(Manifest::read(dir.path()).unwrap().engine, Engine::Godot);
    }
}
