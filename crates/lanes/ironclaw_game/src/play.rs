//! `play` and `stop`: from a folder to a linked, running game.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ironclaw_product_contracts::games::{GAME_LINK_PATH, GameCaller};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error::{Answer, GameError, args};
use crate::live::Client;
use crate::project::{Engine, Launch, now_ms};
use crate::run::{self, Running, Start};
use crate::{Found, Inner};

const SERVES_WITHIN: Duration = Duration::from_secs(90);
const LINKS_WITHIN: Duration = Duration::from_secs(30);
/// A native game may have to be compiled first.
const BUILDS_WITHIN: Duration = Duration::from_secs(600);
const MAX_CLIENTS: usize = 12;
const LOOKS_EVERY: Duration = Duration::from_millis(900);

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Play {
    /// One of the manifest's launches; the first one otherwise.
    launch: Option<String>,
    variant: Option<String>,
    clients: Option<usize>,
    headless: Option<bool>,
    scene: Option<String>,
    seed: Option<u64>,
    moment: Option<String>,
    network: Option<Value>,
    /// The person read the command and lets it run.
    confirm: bool,
    width: Option<u32>,
    height: Option<u32>,
}

impl Inner {
    pub(crate) async fn play(
        self: &Arc<Self>,
        caller: &GameCaller,
        found: &Found,
        raw: &Value,
    ) -> Answer {
        let a: Play = args(raw)?;
        let base = self.base()?;
        let mut wears = Value::Null;
        let (dir, variant) = match a.variant.as_deref().filter(|v| !v.is_empty()) {
            Some(name) => {
                let variant = crate::variants::named(found, name)?;
                wears = variant.params.clone();
                (variant.dir(found), Some(variant.id))
            }
            None if found.dir != found.game.dir => {
                // A working copy is played as the variant it is, so it never
                // takes the place of the game itself.
                let known = crate::variants::at(found, &found.dir);
                let name = known.map_or_else(
                    || {
                        crate::project::slug(
                            &found.dir.file_name().unwrap_or_default().to_string_lossy(),
                        )
                    },
                    |v| v.id,
                );
                (found.dir.clone(), Some(name))
            }
            None => (found.dir.clone(), None),
        };
        let manifest = crate::project::Manifest::read(&dir)?;
        if manifest.launch.is_empty() && matches!(manifest.engine, Engine::Unity | Engine::Unreal) {
            return self.in_the_editor(found, &dir, &base);
        }
        let launch = manifest.launch(a.launch.as_deref())?;
        self.allowed(caller, found, &launch, a.confirm)?;
        crate::setup::refresh(&dir, manifest.engine)?;

        let clients = a.clients.unwrap_or(1).clamp(1, MAX_CLIENTS);
        let web = launch.url.is_some();
        // An agent has no window to look at; the person asks for what they want.
        let headless = web && a.headless.unwrap_or(caller.thread_id.is_some());
        let port = if web {
            Some(self.serve(found, &dir, &launch).await?)
        } else {
            None
        };

        let mut ids = Vec::new();
        let mut open = Vec::new();
        for number in 1..=clients {
            let id = match (&variant, clients) {
                (Some(variant), 1) => variant.clone(),
                (Some(variant), _) => format!("{variant}-p{number}"),
                (None, _) => format!("p{number}"),
            };
            self.forget_client(found.id(), &id);
            let key = self.key_for(found.id(), &id);
            let link_port = base.rsplit(':').next().unwrap_or_default().to_string();
            let url = launch.url.as_ref().zip(port).map(|(url, port)| {
                let url = url.replace("{port}", &port.to_string());
                let mark = if url.contains('?') { '&' } else { '?' };
                let mut url = format!("{url}{mark}zlo={link_port}.{key}&player={number}");
                if let Some(seed) = a.seed {
                    url.push_str(&format!("&seed={seed}"));
                }
                url
            });
            let mut client = Client::new(id.clone(), key.clone());
            client.variant = variant.clone();
            client.url = url.clone();
            client.wears = wears.clone();
            client.headless = headless;
            self.with_session(found.id(), |s| {
                s.clients.push(client);
                s.diverged = None;
                if number == 1 {
                    s.front = Some(id.clone());
                }
            });
            match (&url, headless) {
                (Some(url), true) => {
                    let size = (a.width.unwrap_or(1280), a.height.unwrap_or(720));
                    let browser = run::unseen(self, found.id(), &id, url, &dir, size)?;
                    self.with_running(found.id(), |r| r.push(browser));
                }
                (Some(url), false) => open.push(url.clone()),
                (None, _) => {
                    let line = launch.command.clone().unwrap_or_default();
                    let game = run::command(
                        self,
                        found.id(),
                        Start {
                            label: "the game",
                            line: &line,
                            dir: &dir,
                            port: None,
                            client: Some(&id),
                            env: vec![
                                ("ZLO_GAME_LINK", format!("{base}{GAME_LINK_PATH}")),
                                ("ZLO_GAME_KEY", key),
                                ("ZLO_GAME_PLAYER", number.to_string()),
                                ("ZLO_GAME_SEED", a.seed.unwrap_or_default().to_string()),
                            ],
                        },
                    )?;
                    self.with_running(found.id(), |r| r.push(game));
                }
            }
            ids.push(id);
        }
        self.change_record(found.id(), |g| g.last_played = Some(now_ms()))?;
        self.touch(found.id());
        self.keep_minding(found, &launch);

        // Somebody has to open the window first.
        if !open.is_empty() {
            return Ok(json!({"clients": ids, "open": open, "state": "starting"}));
        }
        let within = if web { LINKS_WITHIN } else { BUILDS_WITHIN };
        // The app shows the start as it goes; an agent waits for it.
        if caller.thread_id.is_none() {
            return Ok(json!({"clients": ids, "state": "starting"}));
        }
        for id in &ids {
            self.linked(found.id(), id, within).await?;
        }
        if let Some(scene) = &a.scene {
            self.call(
                found.id(),
                ids.first().map(String::as_str),
                "scene",
                json!({"name": scene}),
            )
            .await?;
        }
        if let Some(network) = &a.network {
            for id in &ids {
                self.call(found.id(), Some(id), "network", network.clone())
                    .await?;
            }
        }
        if let Some(moment) = &a.moment {
            return self
                .replay(found, &json!({"moment": moment, "client": ids.first()}))
                .await;
        }
        let mut answer = self.status(found);
        answer["clients"] = json!(ids);
        Ok(answer)
    }

    /// The editor starts the game itself: the plugin finds its key in a file.
    fn in_the_editor(&self, found: &Found, dir: &Path, base: &str) -> Answer {
        self.forget_client(found.id(), "p1");
        let key = self.key_for(found.id(), "p1");
        crate::project::local(dir)?;
        crate::project::write(
            dir,
            "local/link.json",
            &json!({"link": format!("{base}{GAME_LINK_PATH}"), "key": key}),
        )?;
        self.with_session(found.id(), |s| {
            s.clients.push(Client::new("p1".into(), key));
            s.front = Some("p1".into());
        });
        self.touch(found.id());
        Ok(json!({
            "clients": ["p1"], "state": "starting",
            "next": "Press Play in the editor: the ZLO plugin links by itself.",
        }))
    }

    /// A repository decides what "Play" runs. The person sees that command
    /// once, and again whenever it changes. An agent's call was approved
    /// like any other command.
    fn allowed(
        &self,
        caller: &GameCaller,
        found: &Found,
        launch: &Launch,
        confirm: bool,
    ) -> Result<(), GameError> {
        let lines: Vec<&str> = [&launch.server, &launch.command]
            .into_iter()
            .filter_map(|line| line.as_deref())
            .collect();
        if lines.is_empty() {
            return Ok(());
        }
        let mark = hex::encode(Sha256::digest(lines.join("\n")));
        if found.game.trusted.contains(&mark) {
            return Ok(());
        }
        if caller.thread_id.is_none() && !confirm {
            return Err(GameError::new("confirm_launch", lines.join("\n")));
        }
        self.change_record(found.id(), |g| g.trusted.push(mark))
    }

    /// The dev server for `dir`: the one that runs, or a new one.
    async fn serve(
        self: &Arc<Self>,
        found: &Found,
        dir: &Path,
        launch: &Launch,
    ) -> Result<u16, GameError> {
        let known = self.with_running(found.id(), |running| {
            running.retain(|r| !r.ended.is_over());
            running
                .iter()
                .find(|r| r.client.is_none() && r.dir == dir && r.label == "the dev server")
                .and_then(|r| r.port)
        });
        if let Some(port) = known {
            return Ok(port);
        }
        if let Some(line) = &launch.server {
            let server = run::command(
                self,
                found.id(),
                Start {
                    label: "the match server",
                    line,
                    dir,
                    port: None,
                    client: None,
                    env: Vec::new(),
                },
            )?;
            self.with_running(found.id(), |r| r.push(server));
        }
        let url = launch.url.clone().unwrap_or_default();
        let Some(line) = &launch.command else {
            // Somebody else serves it.
            return port_of(&url).ok_or_else(|| {
                GameError::invalid("The launch has neither a command nor a url with a port.")
            });
        };
        let port = if line.contains("{port}") || url.contains("{port}") {
            run::free_port()?
        } else {
            port_of(&url).ok_or_else(|| GameError::invalid("The launch's url names no port."))?
        };
        let line = line.replace("{port}", &port.to_string());
        self.with_session(found.id(), |s| s.log("zlo", format!("$ {line}")));
        let server = run::command(
            self,
            found.id(),
            Start {
                label: "the dev server",
                line: &line,
                dir,
                port: Some(port),
                client: None,
                env: Vec::new(),
            },
        )?;
        if !run::answers(&server, port, SERVES_WITHIN).await {
            let said = self.with_session(found.id(), |s| {
                let lines: Vec<String> = s
                    .logs
                    .iter()
                    .rev()
                    .take(12)
                    .map(|l| l.text.clone())
                    .collect();
                lines.into_iter().rev().collect::<Vec<_>>().join("\n")
            });
            return Err(GameError::new(
                "not_serving",
                format!("`{line}` does not answer on port {port}:\n{said}"),
            ));
        }
        self.with_running(found.id(), |r| r.push(server));
        Ok(port)
    }

    /// Waits until client `id` said hello.
    pub(crate) async fn linked(
        &self,
        game: &str,
        id: &str,
        within: Duration,
    ) -> Result<(), GameError> {
        let until = tokio::time::Instant::now() + within;
        loop {
            let state = self.with_session(game, |s| s.client(Some(id)).map(Client::state));
            match state {
                Some("starting") => {}
                Some("gone") | None => {
                    return Err(GameError::new(
                        "ended",
                        "The game ended before it linked. action=logs says why.",
                    ));
                }
                Some(_) => return Ok(()),
            }
            if tokio::time::Instant::now() >= until {
                return Err(GameError::new(
                    "not_linked",
                    "The game started but did not link to ZLO: is the ZLO plugin loaded? \
                     action=setup installs it, action=guide says how it is used, action=logs \
                     shows what the game printed.",
                ));
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }

    fn forget_client(&self, game: &str, id: &str) {
        self.with_running(game, |running| {
            running.retain(|r| r.client.as_deref() != Some(id));
        });
        self.with_session(game, |s| {
            if let Some(c) = s.client_mut(Some(id)).filter(|c| c.id == id) {
                c.leave();
            }
            s.clients.retain(|c| c.id != id);
        });
    }

    pub(crate) fn stop(&self, found: &Found, raw: &Value) -> Answer {
        let client = raw["client"].as_str().or(raw["variant"].as_str());
        let gone: Vec<Running> = match client {
            Some(client) => {
                self.with_session(found.id(), |s| {
                    if let Some(c) = s.client_mut(Some(client)) {
                        c.leave();
                    }
                });
                self.with_running(found.id(), |running| {
                    let (gone, stay) = std::mem::take(running)
                        .into_iter()
                        .partition(|r| r.client.as_deref() == Some(client));
                    *running = stay;
                    gone
                })
            }
            None => {
                self.with_session(found.id(), |s| {
                    for c in &mut s.clients {
                        c.leave();
                    }
                });
                self.with_running(found.id(), std::mem::take)
            }
        };
        let ended: Vec<String> = gone.iter().map(|r| r.label.clone()).collect();
        // Dropping one ends it.
        drop(gone);
        self.touch(found.id());
        Ok(json!({"stopped": ended}))
    }

    /// While a game runs: clients that fell silent, and files that changed.
    fn keep_minding(self: &Arc<Self>, found: &Found, launch: &Launch) {
        let game = found.id().to_string();
        {
            let mut state = self.state();
            let live = state.live.entry(game.clone()).or_default();
            if std::mem::replace(&mut live.minded, true) {
                return;
            }
        }
        let inner = Arc::clone(self);
        let reloads = launch.hot_reload && found.game.engine == Engine::Web;
        let own = found.game.dir.clone();
        tokio::spawn(async move {
            let mut seen: std::collections::HashMap<std::path::PathBuf, u64> = Default::default();
            loop {
                tokio::time::sleep(LOOKS_EVERY).await;
                let plays = inner.with_session(&game, |s| (s.mind(), s.plays()));
                if plays.0 {
                    inner.touch(&game);
                }
                let serving = inner.with_running(&game, |r| r.iter().any(|r| !r.ended.is_over()));
                if !plays.1 && !serving {
                    break;
                }
                if !reloads || !plays.1 {
                    continue;
                }
                let dirs: Vec<std::path::PathBuf> = inner.with_running(&game, |r| {
                    r.iter()
                        .filter(|r| r.client.is_none() && !r.ended.is_over())
                        .map(|r| r.dir.clone())
                        .collect()
                });
                for dir in dirs {
                    let look = dir.clone();
                    let Ok(mark) = tokio::task::spawn_blocking(move || mark_of(&look)).await else {
                        continue; // silent-ok: the look is taken again in a second
                    };
                    let before = seen.insert(dir.clone(), mark);
                    if before.is_some_and(|b| b != mark) {
                        inner.reload_copies(&game, &dir, dir == own);
                    }
                }
            }
            if let Some(live) = inner.state().live.get_mut(&game) {
                live.minded = false;
            }
            inner.touch(&game);
        });
    }

    /// The clients that run from `dir` load themselves again and go on where
    /// they were, as far as the new code can take the old state.
    fn reload_copies(&self, game: &str, dir: &Path, own: bool) {
        let variants: Vec<String> = self
            .record_dir(game)
            .map(|found| {
                crate::variants::at(&found, dir)
                    .map(|v| v.id)
                    .into_iter()
                    .collect()
            })
            .unwrap_or_default();
        self.with_session(game, |s| {
            for c in s
                .clients
                .iter_mut()
                .filter(|c| !c.gone && c.hello.is_some())
            {
                let runs_here = match &c.variant {
                    None => own,
                    Some(variant) => variants.contains(variant),
                };
                if runs_here {
                    c.tell(json!({"op": "reload", "args": {"keep": true}}));
                }
            }
            s.log("zlo", "files changed: the game loads itself again");
        });
        self.touch(game);
    }

    pub(crate) fn record_dir(&self, game: &str) -> Option<Found> {
        self.state()
            .games
            .iter()
            .find(|g| g.id == game)
            .cloned()
            .map(|game| Found {
                dir: game.dir.clone(),
                game,
            })
    }
}

/// A number that changes when a file a game is made of does.
fn mark_of(dir: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for (path, meta) in crate::project::files(dir, 6_000) {
        let made_of = path.extension().is_some_and(|x| {
            matches!(
                x.to_string_lossy().to_lowercase().as_str(),
                "js" | "mjs"
                    | "ts"
                    | "tsx"
                    | "jsx"
                    | "json"
                    | "html"
                    | "css"
                    | "glsl"
                    | "wgsl"
                    | "frag"
                    | "vert"
                    | "png"
                    | "jpg"
                    | "webp"
                    | "wav"
                    | "ogg"
                    | "mp3"
                    | "glb"
                    | "gltf"
            )
        });
        if made_of {
            path.hash(&mut hasher);
            meta.len().hash(&mut hasher);
            meta.modified().ok().hash(&mut hasher); // silent-ok: a system without times still has sizes
        }
    }
    hasher.finish()
}

fn port_of(url: &str) -> Option<u16> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', '?']).next()?;
    host.rsplit_once(':')?.1.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_url_says_its_port() {
        assert_eq!(port_of("http://localhost:5173/play?x=1"), Some(5173));
        assert_eq!(port_of("http://localhost/"), None);
    }

    #[test]
    fn only_a_changed_file_of_the_game_makes_it_load_again() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.js"), "1").unwrap();
        let first = mark_of(dir.path());
        std::fs::create_dir_all(dir.path().join("zlo/moments")).unwrap();
        std::fs::write(dir.path().join("zlo/moments/a.json"), "1").unwrap();
        assert_eq!(mark_of(dir.path()), first);
        std::fs::write(dir.path().join("a.js"), "22").unwrap();
        assert_ne!(mark_of(dir.path()), first);
    }
}
