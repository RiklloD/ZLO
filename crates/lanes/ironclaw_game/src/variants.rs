//! Playable variants: the same game in several working copies, each with one
//! direction taken, started side by side and switched between by a key.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ironclaw_product_contracts::games::GameCaller;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{Answer, GameError, args};
use crate::project::{self, now_ms};
use crate::run;
use crate::{Found, Inner};

const FILE: &str = "local/variants.json";
const GIT_WITHIN: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Variant {
    pub(crate) id: String,
    pub(crate) label: String,
    /// What it tries: "weighty, with momentum".
    pub(crate) direction: String,
    /// Its working copy; empty for the game's own folder with other values.
    pub(crate) path: Option<PathBuf>,
    pub(crate) branch: Option<String>,
    /// Values it is played with, for a variant that is numbers alone.
    pub(crate) params: Value,
    /// `preparing` or `ready`.
    pub(crate) state: String,
    pub(crate) wall: i64,
    /// ZLO made its working copy and may take it away.
    pub(crate) own_copy: bool,
}

impl Variant {
    pub(crate) fn dir(&self, found: &Found) -> PathBuf {
        self.path.clone().unwrap_or_else(|| found.game.dir.clone())
    }
}

/// The game's variants. A repository may bring such a file along: a path in it
/// that nobody took in here leads nowhere.
pub(crate) fn list(found: &Found) -> Result<Vec<Variant>, GameError> {
    let mut all: Vec<Variant> = project::read(&found.game.dir, FILE)?.unwrap_or_default();
    all.retain(|v| {
        v.path
            .as_ref()
            .is_none_or(|p| found.game.copies.contains(p))
    });
    Ok(all)
}

pub(crate) fn named(found: &Found, name: &str) -> Result<Variant, GameError> {
    list(found)?
        .into_iter()
        .find(|v| v.id == name || v.label.eq_ignore_ascii_case(name))
        .ok_or_else(|| GameError::not_found(format!("No variant is called {name:?}.")))
}

/// The variant whose working copy is `dir`.
pub(crate) fn at(found: &Found, dir: &Path) -> Option<Variant> {
    list(found)
        .ok()? // silent-ok: variants that cannot be read are told of by `variants`
        .into_iter()
        .find(|v| {
            v.path
                .as_deref()
                .is_some_and(|path| path == dir || dir.canonicalize().is_ok_and(|dir| dir == path))
        })
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Given {
    label: String,
    direction: String,
    /// A working copy that is there already, an agent's own.
    path: Option<PathBuf>,
    params: Value,
    ready: bool,
}

impl Inner {
    pub(crate) fn variants(&self, found: &Found) -> Answer {
        let all = list(found)?;
        let states: Vec<Value> = self.with_session(found.id(), |s| {
            all.iter()
                .map(|v| {
                    let mut view = json!(v);
                    view["running"] = json!(s.client(Some(&v.id)).map(crate::live::Client::state));
                    view
                })
                .collect()
        });
        Ok(json!({"variants": states}))
    }

    pub(crate) async fn variant_add(
        &self,
        caller: &GameCaller,
        found: &Found,
        raw: &Value,
    ) -> Answer {
        let a: Given = args(raw)?;
        let label = a.label.trim();
        if label.is_empty() {
            return Err(GameError::invalid("label is required: a short name for it"));
        }
        let mut all = list(found)?;
        let id = project::slug(label);
        let known = all.iter().position(|v| v.id == id);
        let numbers = a.params.as_object().is_some_and(|p| !p.is_empty());
        // An agent in a working copy of its own means that one.
        let copy = a.path.clone().or_else(|| {
            (caller.thread_id.is_some() && found.dir != found.game.dir).then(|| found.dir.clone())
        });
        let before = known.map(|ix| all[ix].clone());
        let (path, branch, own_copy) = match (copy, &before) {
            (Some(path), _) => {
                let path = path
                    .canonicalize()
                    .map_err(|e| GameError::io(path.display(), e))?;
                if !is_copy_of(&path, found).await {
                    return Err(GameError::invalid(format!(
                        "{} is no working copy of this game: make one with `git worktree add`, or \
                         leave path out and ZLO does",
                        path.display()
                    )));
                }
                (Some(path), None, false)
            }
            (None, Some(v)) => (v.path.clone(), v.branch.clone(), v.own_copy),
            (None, None) if numbers => (None, None, false),
            (None, None) => {
                let (path, branch) = self.copy_of(found, &id).await?;
                (Some(path), Some(branch), true)
            }
        };
        if let Some(path) = path.as_ref().filter(|p| !found.game.copies.contains(p)) {
            self.change_record(found.id(), |g| g.copies.push(path.clone()))?;
        }
        let variant = Variant {
            id: id.clone(),
            label: label.to_string(),
            direction: a.direction.trim().to_string(),
            path,
            branch,
            params: a.params,
            state: if a.ready || numbers {
                "ready"
            } else {
                "preparing"
            }
            .into(),
            wall: before.map_or_else(now_ms, |v| v.wall),
            own_copy,
        };
        match known {
            Some(ix) => all[ix] = variant.clone(),
            None => all.push(variant.clone()),
        }
        project::local(&found.game.dir)?;
        project::write(&found.game.dir, FILE, &all)?;
        self.touch_project(found.id());
        Ok(json!({
            "variant": variant,
            "number": all.iter().position(|v| v.id == id).map(|n| n + 1),
            "hint": "Make the change in its path, then variant_add again with ready=true. \
                     action=play variant=<id> starts it.",
        }))
    }

    /// A working copy on a branch of its own, from the game as it is committed.
    async fn copy_of(&self, found: &Found, id: &str) -> Result<(PathBuf, String), GameError> {
        let folder = self.home.join("variants").join(found.id()).join(id);
        let branch = free_branch(found, id).await?;
        let quoted = folder.to_string_lossy().replace('\'', "'\\''");
        // `id` is a slug and the game's id was made here: neither needs quoting.
        let line =
            format!("git worktree add -b {branch} '{quoted}' HEAD && git rev-parse --show-prefix");
        let done = run::to_the_end(&line, &found.game.dir, GIT_WITHIN).await?;
        if done.code != 0 {
            return Err(GameError::new(
                "no_copy",
                format!(
                    "Git could not make a working copy (the game must be in a repository with a \
                     commit):\n{}",
                    done.tail()
                ),
            ));
        }
        // The game may be a folder within its repository.
        let prefix = done
            .out
            .lines()
            .last()
            .unwrap_or_default()
            .trim()
            .to_string();
        let path = folder.join(prefix);
        let path = path
            .canonicalize()
            .map_err(|e| GameError::io(path.display(), e))?;
        // What Git leaves out but the game needs to start.
        let packages = "node_modules";
        let (from, to) = (found.game.dir.join(packages), path.join(packages));
        if from.is_dir() && !to.exists() {
            link(&from, &to);
        }
        Ok((path, branch))
    }

    pub(crate) async fn variant_remove(&self, found: &Found, raw: &Value) -> Answer {
        let gone = named(found, raw["variant"].as_str().unwrap_or_default())?;
        self.stop(found, &json!({"variant": gone.id}))?;
        let mut all = list(found)?;
        all.retain(|v| v.id != gone.id);
        project::write(&found.game.dir, FILE, &all)?;
        if let Some(path) = &gone.path {
            self.change_record(found.id(), |g| g.copies.retain(|p| p != path))?;
        }
        let mut kept = Value::Null;
        if gone.own_copy
            && let Some(path) = &gone.path
        {
            let quoted = path.to_string_lossy().replace('\'', "'\\''");
            // Work nobody committed is not thrown away: Git refuses, and says so.
            let line =
                format!("git worktree remove \"$(git -C '{quoted}' rev-parse --show-toplevel)\"");
            let done = run::to_the_end(&line, &found.game.dir, GIT_WITHIN).await?;
            if done.code != 0 {
                kept = json!({"path": path, "why": done.tail()});
            }
        }
        self.touch_project(found.id());
        Ok(json!({"removed": gone.id, "branch": gone.branch, "copy_kept": kept}))
    }

    /// `⌘2` in the game itself: the second one comes to the front.
    pub(crate) fn switch_to(&self, game: &str, number: usize) {
        let Some(found) = self.record_dir(game) else {
            return;
        };
        let variants = list(&found).unwrap_or_default(); // silent-ok: without variants there is only the game itself
        self.with_session(game, |s| {
            let wanted = match number {
                0 => Some("p1".to_string()),
                n => variants.get(n - 1).map(|v| v.id.clone()),
            };
            if let Some(id) = wanted
                && s.client(Some(&id)).is_some_and(|c| !c.gone)
            {
                s.front = Some(id);
            }
        });
    }
}

/// A branch for a new variant. One of an earlier variant of that name keeps
/// what was committed to it.
async fn free_branch(found: &Found, id: &str) -> Result<String, GameError> {
    let line = "git for-each-ref --format='%(refname:short)' refs/heads/game";
    let done = run::to_the_end(line, &found.game.dir, GIT_WITHIN).await?;
    let taken: Vec<&str> = done.out.lines().map(str::trim).collect();
    let mut branch = format!("game/{id}");
    let mut n = 2;
    while taken.contains(&branch.as_str()) {
        branch = format!("game/{id}-{n}");
        n += 1;
    }
    Ok(branch)
}

/// Whether `path` is the same game elsewhere: its manifest says so, or it is
/// the same folder of the same repository.
async fn is_copy_of(path: &Path, found: &Found) -> bool {
    let given: Option<Value> = project::read(path, "game.json").ok().flatten(); // silent-ok: a folder without a readable manifest may still be a copy
    if given.is_some_and(|g| g["id"] == found.id()) {
        return true;
    }
    let line = "git rev-parse --path-format=absolute --git-common-dir --show-prefix";
    let (there, here) = (
        run::to_the_end(line, path, GIT_WITHIN).await,
        run::to_the_end(line, &found.game.dir, GIT_WITHIN).await,
    );
    matches!((there, here), (Ok(a), Ok(b)) if a.code == 0 && b.code == 0 && a.out == b.out)
}

fn link(from: &Path, to: &Path) {
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(from, to);
    // A junction: a symbolic link needs a right most accounts do not have.
    #[cfg(windows)]
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(to)
        .arg(from)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .and_then(|done| match done.success() {
            true => Ok(()),
            false => Err(std::io::Error::other(format!("mklink ended with {done}"))),
        });
    if let Err(error) = made {
        tracing::debug!(%error, "a variant could not borrow the game's packages");
    }
}
