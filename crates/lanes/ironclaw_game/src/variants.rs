//! Playable variants: the same game in several working copies, each with one
//! direction taken, started side by side and switched between by a key.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ironclaw_host_os::file::real_path as canonical;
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
                .is_some_and(|path| path == dir || canonical(dir).is_ok_and(|dir| dir == path))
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
                let path = canonical(&path).map_err(|e| GameError::io(path.display(), e))?;
                if copy_around(&path, &found.game.dir).as_deref() != Some(path.as_path()) {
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
        let path = canonical(&path).map_err(|e| GameError::io(path.display(), e))?;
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

/// Where `game` lies in the other working copy of its repository that `folder`
/// is in. The game's own repository names its copies, and a copy has to point
/// back at that very entry: a folder can say anything of itself, and what was
/// allowed for the game would run in it.
pub(crate) fn copy_around(folder: &Path, game: &Path) -> Option<PathBuf> {
    // silent-ok: a folder that cannot be read, here and below, is no copy
    let (folder, game) = (canonical(folder).ok()?, canonical(game).ok()?);
    let root = game.ancestors().find(|at| at.join(".git").exists())?;
    let within = game.strip_prefix(root).ok()?; // silent-ok: `root` is an ancestor
    let own = git_dir(root)?;
    let common = match std::fs::read_to_string(own.join("commondir")) {
        Ok(rest) => canonical(own.join(rest.trim())).ok()?, // silent-ok: as above
        Err(_) => own, // silent-ok: only a linked working copy has that file
    };
    let linked = std::fs::read_dir(common.join("worktrees"))
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let entry = canonical(entry.ok()?.path()).ok()?; // silent-ok: as above
            let link = std::fs::read_to_string(entry.join("gitdir")).ok()?; // silent-ok: as above
            let copy = canonical(entry.join(link.trim()).parent()?).ok()?; // silent-ok: gone since
            (git_dir(&copy)? == entry).then_some(copy)
        });
    let main = common
        .parent()
        .filter(|main| git_dir(main).is_some_and(|own| own == common))
        .map(Path::to_path_buf);
    // One copy may lie in another one: the nearest counts.
    let copy = linked
        .chain(main)
        .filter(|copy| folder.starts_with(copy))
        .max_by_key(|copy| copy.as_os_str().len())?
        .join(within);
    (copy != game && copy.is_dir() && folder.starts_with(&copy)).then_some(copy)
}

/// The repository's data for the working copy at `root`: `.git` itself, or
/// where that file points.
fn git_dir(root: &Path) -> Option<PathBuf> {
    let at = root.join(".git");
    if at.is_dir() {
        return canonical(&at).ok(); // silent-ok: what cannot be read is no repository
    }
    let said = std::fs::read_to_string(&at).ok()?; // silent-ok: as above
    canonical(root.join(said.strip_prefix("gitdir:")?.trim())).ok() // silent-ok: as above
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

#[cfg(test)]
mod tests {
    use super::*;

    fn git(at: &Path, args: &[&str]) {
        let done = std::process::Command::new("git")
            .args(["-c", "user.name=a", "-c", "user.email=a@b.c"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(at)
            .output()
            .unwrap();
        assert!(
            done.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&done.stderr)
        );
    }

    #[test]
    fn a_copy_is_what_the_games_own_repository_says_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let base = canonical(dir.path()).unwrap();
        let (repo, game) = (base.join("repo"), base.join("repo/games/rats"));
        std::fs::create_dir_all(game.join("zlo")).unwrap();
        std::fs::write(game.join("zlo/game.json"), r#"{"id": "g1"}"#).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "a"]);
        let beside = base.join("beside");
        let (far, near) = (beside.to_str().unwrap(), "games/rats/.trees/fast");
        git(&repo, &["worktree", "add", "-q", "-b", "x", far]);
        git(&repo, &["worktree", "add", "-q", "-b", "y", near]);

        let copy = beside.join("games/rats");
        assert_eq!(copy_around(&copy.join("zlo"), &game), Some(copy.clone()));
        // Elsewhere in that copy another game may lie, or none.
        assert_eq!(copy_around(&beside, &game), None);
        // One within the game's own folder is a copy too, and not the game.
        let inner = repo.join(near).join("games/rats");
        assert_eq!(copy_around(&inner, &game), Some(inner.clone()));
        assert_eq!(copy_around(&game.join("zlo"), &game), None);
        // The game may be the copy itself; the others are found from there.
        assert_eq!(copy_around(&game, &copy), Some(game.clone()));

        // Who works in a copy means the game, unless another one is nearer.
        let other = copy.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let games = crate::Games::new(&base.join("home"));
        for (name, dir) in [("Rats", &game), ("Other", &other)] {
            let record = crate::record("ana", name, dir.clone(), project::Engine::Web);
            games.inner.state().games.push(record);
        }
        for (folder, name, dir) in [
            (&copy, "Rats", &copy),
            (&other, "Other", &other),
            (&inner, "Rats", &inner),
            (&game, "Rats", &game),
        ] {
            let caller = GameCaller {
                user_id: ironclaw_host_api::ids::UserId::new("ana").unwrap(),
                thread_id: None,
                folder: Some(folder.clone()),
            };
            let found = games.inner.find(&caller, &json!({})).unwrap();
            assert_eq!((found.game.name.as_str(), &found.dir), (name, dir));
        }

        // A folder that only says so: with the game's id, and with a link to
        // its repository or to the very entry of a copy that is there.
        let liar = base.join("liar/games/rats");
        std::fs::create_dir_all(liar.join("zlo")).unwrap();
        std::fs::write(liar.join("zlo/game.json"), r#"{"id": "g1"}"#).unwrap();
        assert_eq!(copy_around(&liar, &game), None);
        for entry in ["repo/.git", "repo/.git/worktrees/beside"] {
            let link = format!("gitdir: {}", base.join(entry).display());
            std::fs::write(base.join("liar/.git"), link).unwrap();
            assert_eq!(copy_around(&liar, &game), None, "{entry}");
        }
        // Another folder where a copy was.
        std::fs::remove_dir_all(&beside).unwrap();
        std::fs::create_dir_all(&copy).unwrap();
        assert_eq!(copy_around(&copy, &game), None);
    }
}
