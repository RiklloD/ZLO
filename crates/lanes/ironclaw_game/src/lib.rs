//! The Game Bridge: ZLO's side of a game under development.
//!
//! A game links to it while it runs, through a small development-only plugin
//! of its engine (`sdk/`). From then on ZLO knows what a player cannot see:
//! which entity stands where, its state, every input and event, how long each
//! frame took. Agents reach that through the `zlo_game` tool, the person
//! through the app; both go through [`GameBridge`].
//!
//! | Module | Holds |
//! |---|---|
//! | `project` | a game's record and the `zlo/` folder in its repository |
//! | `live` | a running game: clients, timeline, the rolling recording |
//! | `run`, `play` | starting and ending what a launch needs |
//! | `control` | looking, playing, tuning, time |
//! | `moments` | moments of play: kept, played again, made into tests |
//! | `lab` | simulations: win rates, spreads, candidates side by side |
//! | `perf` | frame times, spikes, budgets |
//! | `design`, `art`, `assets` | the living design document, art direction, asset tools |
//! | `variants`, `findings` | playable variants; what playtests found |
//! | `asks` | what the person points at, as a message for the agent |

#![deny(clippy::let_underscore_must_use)]

mod art;
mod asks;
mod asset_tools;
mod assets;
mod control;
mod design;
mod error;
mod findings;
mod lab;
mod live;
mod moments;
mod perf;
mod play;
mod project;
mod run;
mod setup;
mod sound;
mod variants;
mod views;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ironclaw_host_api::ids::UserId;
use ironclaw_product_contracts::games::{
    GameAction, GameBridge, GameCaller, GameLinkError, GamePicture,
};
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};

use crate::error::{Answer, GameError};
use crate::live::{Heard, Session, Up};
use crate::project::{Engine, GameRecord, Manifest, now_ms};
use crate::run::Running;

/// Numbers that go on all the time are told of this often.
const MOVED_EVERY: Duration = Duration::from_millis(220);
/// How long a game may take to answer one command.
const ANSWERS_WITHIN: Duration = Duration::from_secs(8);
const MAX_WAIT: Duration = Duration::from_secs(25);

/// Every game on this computer. One per backend.
pub struct Games {
    inner: Arc<Inner>,
}

pub(crate) struct Inner {
    /// `<ZLO home>/games`.
    pub(crate) home: PathBuf,
    state: Mutex<State>,
    changed: watch::Sender<u64>,
    base: RwLock<Option<String>>,
    calls: AtomicU64,
}

#[derive(Default)]
struct State {
    loaded: bool,
    games: Vec<GameRecord>,
    live: HashMap<String, Live>,
    /// The key of a launch, and the game and client it is for.
    keys: HashMap<String, (String, String)>,
    rev: u64,
    /// What the list shows changed last at, and each game's own two.
    list_rev: u64,
    revs: HashMap<String, Revs>,
    /// What lay in each game's files at which of its revisions, and when that
    /// was looked at (`views`).
    seen: HashMap<String, (u64, Instant, Value)>,
}

#[derive(Clone, Copy, Default)]
struct Revs {
    live: u64,
    project: u64,
    moved_at: Option<Instant>,
    /// Something moved since that nobody was told of yet.
    owed: bool,
}

#[derive(Default)]
struct Live {
    session: Session,
    running: Vec<Running>,
    minded: bool,
}

/// The game an action is about, and the folder it means: the game's own, or
/// a working copy of it (an agent's worktree, a playable variant).
#[derive(Clone)]
pub(crate) struct Found {
    pub(crate) game: GameRecord,
    pub(crate) dir: PathBuf,
}

impl Found {
    pub(crate) fn id(&self) -> &str {
        &self.game.id
    }

    pub(crate) fn manifest(&self) -> Result<Manifest, GameError> {
        Manifest::read(&self.dir)
    }
}

impl Games {
    /// `home`: ZLO's data folder. Nothing is read or started yet.
    pub fn new(home: &std::path::Path) -> Self {
        Self {
            inner: Arc::new(Inner {
                home: home.join("games"),
                state: Mutex::default(),
                changed: watch::channel(0).0,
                base: RwLock::default(),
                calls: AtomicU64::new(1),
            }),
        }
    }
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.loaded {
            state.loaded = true;
            match std::fs::read(self.home.join("games.json")) {
                Ok(bytes) => match serde_json::from_slice(&bytes) {
                    Ok(games) => state.games = games,
                    Err(error) => {
                        tracing::warn!(%error, "games.json could not be read; it is left as it is beside a new one");
                        let aside = self.home.join(format!("games-{}.json", now_ms()));
                        if let Err(error) = std::fs::write(aside, bytes) {
                            tracing::warn!(%error, "games.json could not be put aside");
                        }
                    }
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => tracing::warn!(%error, "games.json could not be read"),
            }
        }
        state
    }

    fn save(&self, games: &[GameRecord]) -> Result<(), GameError> {
        project::write_json(&self.home.join("games.json"), &games)
    }

    /// Changes one record and stores all of them.
    pub(crate) fn change_record(
        &self,
        id: &str,
        change: impl FnOnce(&mut GameRecord),
    ) -> Result<(), GameError> {
        let mut state = self.state();
        let Some(record) = state.games.iter_mut().find(|g| g.id == id) else {
            return Err(GameError::not_found("That game is not here any more."));
        };
        change(record);
        self.save(&state.games)?;
        drop(state);
        self.touch_project(id);
        Ok(())
    }

    /// The game's session as it is now; made when there is none.
    pub(crate) fn with_session<T>(&self, game: &str, f: impl FnOnce(&mut Session) -> T) -> T {
        let mut state = self.state();
        f(&mut state.live.entry(game.to_string()).or_default().session)
    }

    pub(crate) fn with_running<T>(&self, game: &str, f: impl FnOnce(&mut Vec<Running>) -> T) -> T {
        let mut state = self.state();
        f(&mut state.live.entry(game.to_string()).or_default().running)
    }

    /// A key for a client of `game`, which its launch hands to it.
    pub(crate) fn key_for(&self, game: &str, client: &str) -> String {
        let key = uuid::Uuid::new_v4().simple().to_string();
        let mut state = self.state();
        state.keys.retain(|_, (g, c)| !(g == game && c == client));
        state
            .keys
            .insert(key.clone(), (game.to_string(), client.to_string()));
        key
    }

    /// The keys of clients that are over open nothing any more.
    pub(crate) fn drop_keys(&self, game: &str) {
        let mut state = self.state();
        let State { keys, live, .. } = &mut *state;
        let clients = live.get(game).map(|l| l.session.clients.as_slice());
        keys.retain(|key, (g, _)| {
            g != game || clients.is_some_and(|all| all.iter().any(|c| c.key == *key && !c.over))
        });
    }

    pub(crate) fn base(&self) -> Result<String, GameError> {
        self.base
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| {
                GameError::new(
                    "not_serving",
                    "Games link to a running backend: start it with `zlo serve` or the app.",
                )
            })
    }

    /// Something of the running game changed that is worth a look at once.
    pub(crate) fn touch(&self, game: &str) {
        self.bump(game, |revs, rev| revs.live = rev, true);
    }

    /// Its numbers went on.
    pub(crate) fn moved(&self, game: &str) {
        let now = Instant::now();
        {
            let mut state = self.state();
            let revs = state.revs.entry(game.to_string()).or_default();
            if revs
                .moved_at
                .is_some_and(|at| now.duration_since(at) < MOVED_EVERY)
            {
                // The last one of many is told as well: by whoever waits (`owed`).
                revs.owed = true;
                return;
            }
            revs.moved_at = Some(now);
            revs.owed = false;
        }
        self.bump(game, |revs, rev| revs.live = rev, false);
    }

    /// Whether something moved that is yet to be told. Tells it once it is due.
    fn owed(&self, game: &str) -> bool {
        let due = {
            let state = self.state();
            match state.revs.get(game).filter(|revs| revs.owed) {
                Some(revs) => revs.moved_at.is_none_or(|at| at.elapsed() >= MOVED_EVERY),
                None => return false,
            }
        };
        if due {
            self.moved(game);
        }
        !due
    }

    /// A file of the game's `zlo/` folder, or its record, changed.
    pub(crate) fn touch_project(&self, game: &str) {
        self.bump(game, |revs, rev| revs.project = rev, true);
    }

    fn bump(&self, game: &str, set: impl FnOnce(&mut Revs, u64), list: bool) {
        let rev = {
            let mut state = self.state();
            state.rev += 1;
            let rev = state.rev;
            if list {
                state.list_rev = rev;
            }
            set(state.revs.entry(game.to_string()).or_default(), rev);
            rev
        };
        self.changed.send_replace(rev);
    }

    /// The game `args` names, else the one the caller's folder belongs to.
    pub(crate) fn find(&self, caller: &GameCaller, args: &Value) -> Result<Found, GameError> {
        let owner = caller.user_id.as_str();
        let named = args["game"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mine: Vec<GameRecord> = {
            let state = self.state();
            state
                .games
                .iter()
                .filter(|g| g.owner == owner)
                .cloned()
                .collect()
        };
        if let Some(name) = named {
            let hit = mine.iter().find(|g| g.id == name).or_else(|| {
                mine.iter()
                    .find(|g| g.name.eq_ignore_ascii_case(name) || g.dir.as_os_str() == name)
            });
            let Some(game) = hit.cloned() else {
                return Err(GameError::not_found(format!(
                    "No game is called {name:?}. action=list names them; action=add takes in a folder."
                )));
            };
            let dir = caller
                .folder
                .as_deref()
                .and_then(|folder| working_copy(folder, &game))
                .unwrap_or_else(|| game.dir.clone());
            return Ok(Found { game, dir });
        }
        let Some(folder) = caller.folder.as_deref() else {
            return match mine.as_slice() {
                [only] => Ok(Found {
                    dir: only.dir.clone(),
                    game: only.clone(),
                }),
                _ => Err(GameError::invalid("Say which game: pass its id as `game`.")),
            };
        };
        if let Some(game) = mine
            .iter()
            .filter(|g| folder.starts_with(&g.dir))
            .max_by_key(|g| g.dir.as_os_str().len())
        {
            return Ok(Found {
                dir: game.dir.clone(),
                game: game.clone(),
            });
        }
        for game in &mine {
            if let Some(dir) = working_copy(folder, game) {
                return Ok(Found {
                    game: game.clone(),
                    dir,
                });
            }
        }
        match mine.as_slice() {
            [only] => Ok(Found {
                dir: only.dir.clone(),
                game: only.clone(),
            }),
            _ => Err(GameError::not_found(
                "This folder is no game ZLO knows. action=setup makes it one, or pass `game` \
                 (action=list names them).",
            )),
        }
    }

    /// Tells a client to do `op` and waits for its answer.
    pub(crate) async fn call(
        &self,
        game: &str,
        client: Option<&str>,
        op: &str,
        args: Value,
    ) -> Answer {
        self.call_within(game, client, op, args, ANSWERS_WITHIN)
            .await
    }

    pub(crate) async fn call_within(
        &self,
        game: &str,
        client: Option<&str>,
        op: &str,
        args: Value,
        within: Duration,
    ) -> Answer {
        let id = self.calls.fetch_add(1, Ordering::Relaxed);
        let answer = self.with_session(game, |session| {
            let client = session
                .client_mut(client)
                .filter(|c| !c.gone && c.hello.is_some())
                .ok_or_else(|| {
                    GameError::new(
                        "not_running",
                        "The game is not running. action=play starts it.",
                    )
                })?;
            let (tell, told) = oneshot::channel();
            client.answers.insert(id, tell);
            client.tell(json!({"id": id, "op": op, "args": args}));
            Ok::<_, GameError>(told)
        })?;
        match tokio::time::timeout(within, answer).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(refused))) => Err(GameError::new("game_refused", refused)),
            Ok(Err(_)) => Err(GameError::new("not_running", "The game ended.")),
            Err(_) => {
                self.with_session(game, |s| {
                    if let Some(c) = s.client_mut(client) {
                        c.answers.remove(&id);
                    }
                });
                Err(GameError::new(
                    "no_answer",
                    format!(
                        "The game did not answer `{op}` within {} s.",
                        within.as_secs()
                    ),
                ))
            }
        }
    }

    async fn dispatch(
        self: &Arc<Self>,
        caller: &GameCaller,
        action: GameAction,
        args: Value,
    ) -> Answer {
        use GameAction as A;
        match action {
            A::List => return Ok(self.list(caller.user_id.as_str())),
            A::New => return self.new_game(caller, &args),
            A::Add | A::Setup => return self.set_up(caller, &args, action == A::Setup),
            A::Guide => return setup::guide(&args),
            _ => {}
        }
        let found = self.find(caller, &args)?;
        match action {
            A::List | A::New | A::Add | A::Setup | A::Guide => {
                Err(GameError::invalid("unreachable"))
            }
            A::Remove => self.remove(&found),
            A::Update => self.update(&found, &args),
            A::Status => Ok(self.status(&found)),
            A::Play => self.play(caller, &found, &args).await,
            A::Stop => self.stop(&found, &args),
            A::Pause | A::Resume | A::Step | A::Speed | A::Restart | A::Reload | A::Scene => {
                self.steer(&found, action, &args).await
            }
            A::Logs => Ok(self.logs(&found, &args)),
            A::Network => self.network(&found, &args).await,
            A::Entities | A::Inspect | A::Pick | A::Highlight => {
                self.look(&found, action, &args).await
            }
            A::Shot => self.shot(&found, &args).await,
            A::Events => Ok(self.events(&found, &args)),
            A::Input => self.input(&found, &args).await,
            A::Snapshot | A::Restore => self.snapshot(&found, action, &args).await,
            A::Capture => self.capture(&found, &args).await,
            A::Moments => moments::all(&found),
            A::Moment => moments::one(&found, &args),
            A::Replay => self.replay(&found, &args).await,
            A::MomentTest => self.moment_test(caller, &found, &args).await,
            A::MomentResolve => self.moment_resolve(&found, &args),
            A::Params | A::Tune | A::TuneApply | A::TuneReset => {
                self.tune(&found, action, &args).await
            }
            A::Simulate => self.simulate(caller, &found, &args).await,
            A::Labs => lab::all(&found),
            A::Lab => lab::one(&found, &args),
            A::Profile => self.profile(&found, &args).await,
            A::Check => self.check(caller, &found, &args).await,
            A::Variants => self.variants(&found),
            A::VariantAdd => self.variant_add(caller, &found, &args).await,
            A::VariantRemove => self.variant_remove(&found, &args).await,
            A::Findings => findings::all(&found),
            A::FindingAdd | A::FindingResolve => self.finding(&found, action, &args),
            A::Design => design::read(&found),
            A::DesignSet | A::RuleSet | A::RuleConfirm | A::Decide => {
                self.design(&found, action, &args)
            }
            A::Art | A::ArtCheck => art::read(&found, action, &args),
            A::ArtSet => self.art(&found, &args),
            A::Assets => assets::read(&found, &args),
            A::AssetNote => self.asset_note(&found, &args),
            A::AssetMake => self.asset_make(&found, &args).await,
            A::Ask => self.ask(&found, &args).await,
            A::AskTaken => self.ask_taken(&found, &args),
            A::Ready => self.ready(&found, &args),
        }
    }

    /// What a client said, one message after the other.
    fn hear(self: &Arc<Self>, game: &str, client: &str, ups: &[Value]) {
        let span = self.span(game);
        let (mut changed, mut moved) = (false, false);
        for up in ups {
            let bytes = if up["t"] == "snap" {
                up.to_string().len()
            } else {
                0
            };
            let message: Up = match serde_json::from_value(up.clone()) {
                Ok(message) => message,
                Err(error) => {
                    // A newer plugin may say more than this version knows.
                    tracing::debug!(%error, "a game said something unknown");
                    continue;
                }
            };
            match self.with_session(game, |s| s.hear(client, message, bytes, span)) {
                Heard::Nothing => {}
                Heard::Moved => moved = true,
                Heard::Changed => changed = true,
                Heard::Asked { client, text } => {
                    let (inner, game) = (Arc::clone(self), game.to_string());
                    tokio::spawn(async move { inner.asked(&game, &client, &text).await });
                    changed = true;
                }
                Heard::Try { client, moment } => {
                    let (inner, game) = (Arc::clone(self), game.to_string());
                    tokio::spawn(async move {
                        let Some(found) = inner.record_dir(&game) else {
                            return;
                        };
                        inner.with_session(&game, |s| s.ready = None);
                        let again = json!({"moment": moment, "client": client, "watch": true, "hold": false});
                        if let Err(error) = inner.replay(&found, &again).await {
                            tracing::debug!(
                                message = error.message,
                                "a moment was not played again"
                            );
                        }
                        inner.touch(&game);
                    });
                }
                Heard::Switch { number } => {
                    self.switch_to(game, number);
                    changed = true;
                }
            }
        }
        if changed {
            self.touch(game);
        } else if moved {
            self.moved(game);
        }
    }

    /// How much of a game's play is kept, in milliseconds.
    fn span(&self, game: &str) -> f64 {
        let dir = self
            .state()
            .games
            .iter()
            .find(|g| g.id == game)
            .map(|g| g.dir.clone());
        let seconds = dir
            .and_then(|dir| Manifest::read(&dir).ok()) // silent-ok: a manifest that cannot be read is told of by `status`
            .map_or(60, |m| m.record_seconds.clamp(10, 600));
        std::time::Duration::from_secs(seconds).as_secs_f64() * 1_000.0
    }
}

/// `folder` (or one above it) as a working copy of `game`: its manifest says
/// the same id.
fn working_copy(folder: &std::path::Path, game: &GameRecord) -> Option<PathBuf> {
    if folder.starts_with(&game.dir) {
        return None;
    }
    folder.ancestors().take(6).find_map(|dir| {
        let given: Option<Value> = project::read(dir, "game.json").ok().flatten(); // silent-ok: a folder without a readable manifest is no copy
        (given?["id"] == game.id.as_str()).then(|| dir.to_path_buf())
    })
}

#[async_trait]
impl GameBridge for Games {
    async fn act(&self, caller: &GameCaller, action: GameAction, args: Value) -> Value {
        match self.inner.dispatch(caller, action, args).await {
            Ok(mut document) => {
                if let Some(map) = document.as_object_mut() {
                    map.entry("ok").or_insert(Value::Bool(true));
                    document
                } else {
                    json!({"ok": true, "value": document})
                }
            }
            Err(error) => error.document(),
        }
    }

    async fn watch(&self, user: &UserId, game: Option<&str>, after: u64, wait: Duration) -> Value {
        let until = Instant::now() + wait.min(MAX_WAIT);
        let mut changed = self.inner.changed.subscribe();
        loop {
            changed.borrow_and_update();
            let owed = game.is_some_and(|game| self.inner.owed(game));
            // It may read files of the game.
            let look = {
                let (inner, user) = (Arc::clone(&self.inner), user.as_str().to_string());
                let game = game.map(str::to_string);
                move || inner.newer(&user, game.as_deref(), after)
            };
            match tokio::task::spawn_blocking(look).await {
                Ok(Some(document)) => return document,
                Ok(None) => {}
                Err(error) => tracing::debug!(%error, "a look at a game was cut short"),
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return json!({"rev": after, "same": true});
            }
            let left = if owed { left.min(MOVED_EVERY) } else { left };
            // Either way it is looked at once more.
            drop(tokio::time::timeout(left, changed.changed()).await);
        }
    }

    async fn picture(
        &self,
        user: &UserId,
        game: &str,
        client: Option<&str>,
        after: u64,
        wait: Duration,
    ) -> Option<GamePicture> {
        let owned = |state: &State| {
            state
                .games
                .iter()
                .any(|g| g.id == game && g.owner == user.as_str())
        };
        if !owned(&self.inner.state()) {
            return None;
        }
        let until = Instant::now() + wait.min(Duration::from_secs(2));
        loop {
            let newest = self.inner.with_session(game, |s| {
                let c = s.client_mut(client)?;
                control::keep_streaming(c);
                c.picture.clone()
            });
            if let Some(picture) = newest
                && picture.seq > after
            {
                return Some(picture);
            }
            if Instant::now() >= until {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
    }

    async fn file(&self, user: &UserId, game: &str, path: &str) -> Option<(String, Vec<u8>)> {
        let dir = self
            .inner
            .state()
            .games
            .iter()
            .find(|g| g.id == game && g.owner == user.as_str())
            .map(|g| g.dir.clone())?;
        assets::raw(&dir, path)
    }

    async fn link(&self, message: Value) -> Result<Value, GameLinkError> {
        let key = message["key"].as_str().ok_or(GameLinkError::Malformed)?;
        let (game, client) = self
            .inner
            .state()
            .keys
            .get(key)
            .cloned()
            .ok_or(GameLinkError::UnknownKey)?;
        if let Some(ups) = message["up"].as_array() {
            self.inner.hear(&game, &client, ups);
        }
        // Only the call that waits takes what there is to do: the others send.
        let Some(wait) = message["wait_ms"].as_u64() else {
            return Ok(json!({"down": []}));
        };
        let until = Instant::now() + Duration::from_millis(wait).min(Duration::from_secs(20));
        loop {
            let (down, bell) = self.inner.with_session(&game, |s| {
                let Some(c) = s.clients.iter_mut().find(|c| c.key == key && !c.over) else {
                    return (Vec::new(), None);
                };
                c.seen = now_ms();
                (
                    c.down.drain(..).collect::<Vec<Value>>(),
                    Some(Arc::clone(&c.bell)),
                )
            });
            let left = until.saturating_duration_since(Instant::now());
            let Some(bell) = bell else {
                return Err(GameLinkError::UnknownKey);
            };
            if !down.is_empty() || left.is_zero() {
                return Ok(json!({"down": down}));
            }
            // Either way it is looked at once more.
            drop(tokio::time::timeout(left, bell.notified()).await);
        }
    }

    async fn link_picture(&self, header: Value, bytes: Vec<u8>) -> Result<(), GameLinkError> {
        let key = header["key"].as_str().ok_or(GameLinkError::Malformed)?;
        let mime_type = match bytes.get(..4) {
            Some([0xff, 0xd8, ..]) => "image/jpeg",
            Some([0x89, b'P', b'N', b'G']) => "image/png",
            _ => return Err(GameLinkError::Malformed),
        };
        let (game, client) = self
            .inner
            .state()
            .keys
            .get(key)
            .cloned()
            .ok_or(GameLinkError::UnknownKey)?;
        let side = |name: &str| u32::try_from(header[name].as_u64().unwrap_or(0)).unwrap_or(0);
        self.inner.with_session(&game, |s| {
            if let Some(c) = s.clients.iter_mut().find(|c| c.id == client) {
                c.seen = now_ms();
                let seq = c.picture.as_ref().map_or(1, |p| p.seq + 1);
                c.keep_picture(GamePicture {
                    seq,
                    mime_type: mime_type.into(),
                    width: side("w"),
                    height: side("h"),
                    bytes: Arc::new(bytes),
                });
            }
        });
        Ok(())
    }

    fn reachable_at(&self, base: String) {
        // Nothing was launched yet: profiles that are here were left behind
        // by a backend that did not end in order.
        let left = self.inner.home.join("browsers");
        if let Err(error) = std::fs::remove_dir_all(left)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::debug!(%error, "old browser profiles could not be taken away");
        }
        *self
            .inner
            .base
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(base);
    }

    async fn stop_all(&self) {
        // Nothing is started or heard any more.
        self.inner.state().keys.clear();
        let running: Vec<Running> = {
            let mut state = self.inner.state();
            state
                .live
                .values_mut()
                .flat_map(|live| std::mem::take(&mut live.running))
                .collect()
        };
        run::end_all(running).await;
    }
}

/// A new record of a game, not stored yet.
pub(crate) fn record(owner: &str, name: &str, dir: PathBuf, engine: Engine) -> GameRecord {
    GameRecord {
        id: project::id("game"),
        owner: owner.to_string(),
        name: name.to_string(),
        dir,
        engine,
        added_at: now_ms(),
        last_played: None,
        profile: None,
        thread: None,
        trusted: Vec::new(),
        named: Vec::new(),
        copies: Vec::new(),
    }
}
