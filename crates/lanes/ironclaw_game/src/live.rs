//! A game while it runs: its clients, what each of them said last, and the
//! rolling recording a moment is cut from.
//!
//! All of it is memory of this launch. What is worth keeping becomes a moment
//! (`crate::moments`), which is a file of the game.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Instant;

use ironclaw_product_contracts::games::GamePicture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot};

use crate::project::now_ms;

const MAX_EVENTS: usize = 6_000;
const MAX_LOGS: usize = 2_000;
const MAX_INPUTS: usize = 60_000;
const MAX_PERF: usize = 2_400;
/// What one sample, event or input may hold: a game is not trusted to be brief.
const MAX_FRAMES: usize = 600;
const MAX_MARKS: usize = 64;
const MAX_TEXT: usize = 1_000;
const MAX_DATA_BYTES: usize = 16 * 1024;
const MAX_INPUT_BYTES: usize = 2 * 1024;
const MAX_SELECTION_BYTES: usize = 256 * 1024;
const MAX_PARAMS: usize = 1_000;
const MAX_DOWN: usize = 512;
/// What was said in the game and not taken up yet.
pub(crate) const MAX_ASKS: usize = 20;
/// All snapshots of one client's recording together.
const MAX_SNAP_BYTES: usize = 48 * 1024 * 1024;
const MAX_FILM_BYTES: usize = 24 * 1024 * 1024;
/// One small picture this often goes into the film of the recording.
const FILM_EVERY_MS: i64 = 1_000;
/// A client that said nothing this long is gone. It says something every
/// 20 seconds at the least.
pub(crate) const LOST_MS: i64 = 45_000;
const LOOKS_BEFORE_LOST: u8 = 8;

/// What a running game says.
#[derive(Debug, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(crate) enum Up {
    Hello(Hello),
    Perf(Perf),
    Event(Event),
    Input {
        events: Vec<Value>,
    },
    Snap(Snap),
    Params {
        list: Vec<Param>,
    },
    Selected {
        selection: Value,
        /// What the person wants of it, said in the game itself.
        #[serde(default)]
        text: Option<String>,
    },
    Scene {
        name: String,
    },
    Status(Status),
    Reply {
        id: u64,
        ok: bool,
        #[serde(default)]
        value: Value,
        #[serde(default)]
        error: Option<String>,
    },
    Variant {
        number: usize,
    },
    /// "That moment again", pressed over the game.
    Try {
        moment: String,
    },
    Bye,
}

/// Who a client is, said first.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Hello {
    pub(crate) engine: String,
    pub(crate) name: String,
    pub(crate) scene: String,
    /// What it can do beyond being seen: `pause`, `step`, `snapshot`,
    /// `restore`, `input`, `pick`, `entities`, `tune`, `simulate`, `network`.
    pub(crate) caps: Vec<String>,
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) seed: Option<u64>,
    /// Snapshots of another schema cannot be restored in it.
    pub(crate) schema: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Perf {
    /// The game's own clock, in milliseconds since it started.
    pub(crate) at: f64,
    pub(crate) fps: f64,
    /// Every frame since the last of these, in milliseconds.
    pub(crate) ms: Vec<f32>,
    pub(crate) draws: Option<f64>,
    pub(crate) triangles: Option<f64>,
    pub(crate) entities: Option<f64>,
    pub(crate) memory_mb: Option<f64>,
    pub(crate) texture_mb: Option<f64>,
    /// How long the game's own parts took, by the names it gave them.
    pub(crate) marks: BTreeMap<String, f64>,
    /// When it was heard of: the game's clock goes back, this one does not.
    #[serde(skip)]
    pub(crate) wall: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Event {
    pub(crate) at: f64,
    pub(crate) kind: String,
    pub(crate) text: String,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub(crate) data: Value,
    /// `info`, `warn` or `error`.
    pub(crate) level: String,
    #[serde(skip_deserializing)]
    pub(crate) client: String,
    #[serde(skip_deserializing)]
    pub(crate) wall: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Snap {
    pub(crate) at: f64,
    pub(crate) frame: u64,
    pub(crate) state: Value,
    /// Over what every client of a match must agree on.
    pub(crate) hash: Option<String>,
    #[serde(skip)]
    pub(crate) bytes: usize,
}

/// A number the person can turn while the game runs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Param {
    pub(crate) name: String,
    pub(crate) group: String,
    pub(crate) label: String,
    pub(crate) value: Value,
    /// What the source says, which `reset` goes back to.
    pub(crate) default: Value,
    pub(crate) min: Option<f64>,
    pub(crate) max: Option<f64>,
    pub(crate) step: Option<f64>,
    pub(crate) unit: String,
    /// `number`, `bool`, `color`, `choice` or `curve`.
    pub(crate) kind: String,
    pub(crate) choices: Vec<Value>,
    /// The file that holds it, when the game says so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Status {
    pub(crate) paused: bool,
    pub(crate) at: f64,
    pub(crate) frame: u64,
    pub(crate) speed: f64,
    /// A moment is being played back.
    pub(crate) replaying: bool,
}

pub(crate) struct Client {
    pub(crate) id: String,
    pub(crate) key: String,
    /// The playable variant it runs, when it is one.
    pub(crate) variant: Option<String>,
    pub(crate) url: Option<String>,
    /// Values it is given as soon as it links: a variant of numbers alone.
    pub(crate) wears: Value,
    /// Nobody sees its window: it runs in a browser without one.
    pub(crate) headless: bool,
    pub(crate) hello: Option<Hello>,
    pub(crate) status: Status,
    /// When it was started, by the wall clock: its recording holds nothing older.
    since: i64,
    pub(crate) seen: i64,
    /// It is not there now. A page may come back: it loads itself again.
    pub(crate) gone: bool,
    /// Its launch is over, and with it its key: it does not come back.
    pub(crate) over: bool,
    /// How many looks in a row found it silent.
    quiet: u8,
    /// What it is told next, and the answers waited for.
    pub(crate) down: VecDeque<Value>,
    pub(crate) bell: Arc<Notify>,
    pub(crate) answers: HashMap<u64, oneshot::Sender<Result<Value, String>>>,
    pub(crate) perf: VecDeque<Perf>,
    pub(crate) inputs: VecDeque<Value>,
    pub(crate) snaps: VecDeque<Snap>,
    snap_bytes: usize,
    pub(crate) params: Vec<Param>,
    pub(crate) selection: Option<Value>,
    pub(crate) network: Option<Value>,
    pub(crate) picture: Option<GamePicture>,
    /// Small pictures of the recording: the game's clock and the picture.
    pub(crate) film: VecDeque<(f64, GamePicture)>,
    film_bytes: usize,
    filmed: i64,
    /// When it was asked for pictures last (`crate::control::keep_streaming`).
    pub(crate) watched: Option<Instant>,
}

impl Client {
    pub(crate) fn new(id: String, key: String) -> Self {
        Self {
            id,
            key,
            variant: None,
            url: None,
            wears: Value::Null,
            headless: false,
            hello: None,
            status: Status::default(),
            since: now_ms(),
            seen: now_ms(),
            gone: false,
            over: false,
            quiet: 0,
            down: VecDeque::new(),
            bell: Arc::new(Notify::new()),
            answers: HashMap::new(),
            perf: VecDeque::new(),
            inputs: VecDeque::new(),
            snaps: VecDeque::new(),
            snap_bytes: 0,
            params: Vec::new(),
            selection: None,
            network: None,
            picture: None,
            film: VecDeque::new(),
            film_bytes: 0,
            filmed: 0,
            watched: None,
        }
    }

    /// `starting`, `playing`, `paused`, `replaying` or `gone`.
    pub(crate) fn state(&self) -> &'static str {
        if self.gone {
            "gone"
        } else if self.hello.is_none() {
            "starting"
        } else if self.status.replaying {
            "replaying"
        } else if self.status.paused {
            "paused"
        } else {
            "playing"
        }
    }

    pub(crate) fn scene(&self) -> &str {
        self.hello.as_ref().map_or("", |h| h.scene.as_str())
    }

    pub(crate) fn tell(&mut self, command: Value) {
        self.down.push_back(command);
        // One that does not listen is told the newest things once it does.
        while self.down.len() > MAX_DOWN {
            self.down.pop_front();
        }
        self.bell.notify_one();
    }

    /// Its launch ended: what still runs under its key is not heard again.
    pub(crate) fn end(&mut self) {
        self.over = true;
        self.leave();
    }

    /// It went away: whoever waits for an answer of it is told so.
    pub(crate) fn leave(&mut self) {
        self.gone = true;
        self.watched = None;
        for (_, waiting) in self.answers.drain() {
            // A caller that gave up is told nothing.
            drop(waiting.send(Err("the game ended".into())));
        }
        self.bell.notify_one();
    }

    fn keep_snap(&mut self, mut snap: Snap, bytes: usize, span: f64) {
        snap.bytes = bytes;
        self.snap_bytes += bytes;
        let oldest = snap.at - span;
        // A restored game counts from an earlier time: what lay ahead of it
        // did not happen in this run.
        while self.snaps.back().is_some_and(|s| s.at > snap.at) {
            self.drop_snap(false);
        }
        self.snaps.push_back(snap);
        while self.snaps.len() > 2
            && (self.snap_bytes > MAX_SNAP_BYTES
                // One older than the span stays: the span starts from it.
                || self.snaps.get(1).is_some_and(|s| s.at < oldest))
        {
            self.drop_snap(true);
        }
    }

    fn drop_snap(&mut self, oldest: bool) {
        let gone = if oldest {
            self.snaps.pop_front()
        } else {
            self.snaps.pop_back()
        };
        self.snap_bytes = self.snap_bytes.saturating_sub(gone.map_or(0, |s| s.bytes));
    }

    /// Takes a picture. True when it is one somebody may want to look at.
    pub(crate) fn keep_picture(&mut self, picture: GamePicture) {
        let now = now_ms();
        if now - self.filmed >= FILM_EVERY_MS && picture.bytes.len() < 400_000 {
            self.filmed = now;
            self.film_bytes += picture.bytes.len();
            self.film.push_back((self.status.at, picture.clone()));
            while self.film_bytes > MAX_FILM_BYTES {
                let Some((_, old)) = self.film.pop_front() else {
                    break;
                };
                self.film_bytes = self.film_bytes.saturating_sub(old.bytes.len());
            }
        }
        self.picture = Some(picture);
    }

    /// The newest `n` frame times.
    pub(crate) fn frames(&self, n: usize) -> Vec<f32> {
        let mut out: Vec<f32> = Vec::with_capacity(n);
        for sample in self.perf.iter().rev() {
            for ms in sample.ms.iter().rev() {
                if out.len() >= n {
                    out.reverse();
                    return out;
                }
                out.push(*ms);
            }
        }
        out.reverse();
        out
    }

    pub(crate) fn view(&self) -> Value {
        let last = self.perf.back();
        json!({
            "id": self.id,
            "state": self.state(),
            "variant": self.variant,
            "url": self.url,
            "headless": self.headless,
            "engine": self.hello.as_ref().map(|h| h.engine.as_str()),
            "scene": self.scene(),
            "caps": self.hello.as_ref().map(|h| h.caps.clone()).unwrap_or_default(),
            "w": self.hello.as_ref().map_or(0, |h| h.w),
            "h": self.hello.as_ref().map_or(0, |h| h.h),
            "seed": self.hello.as_ref().and_then(|h| h.seed),
            "at": self.status.at,
            "frame": self.status.frame,
            "speed": if self.status.speed > 0.0 { self.status.speed } else { 1.0 },
            "since": self.since,
            "from": self.snaps.front().map_or(self.status.at, |s| s.at),
            "fps": last.map_or(0.0, |p| p.fps),
            "draws": last.and_then(|p| p.draws),
            "triangles": last.and_then(|p| p.triangles),
            "entities": last.and_then(|p| p.entities),
            "memory_mb": last.and_then(|p| p.memory_mb),
            "frames": self.frames(120),
            "params": self.params,
            "selection": self.selection,
            "network": self.network,
            "picture": self.picture.as_ref().map_or(0, |p| p.seq),
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct LogLine {
    pub(crate) wall: i64,
    /// `out`, `err` or `zlo`.
    pub(crate) from: &'static str,
    pub(crate) text: String,
}

/// What the person wants of the game, on its way to the agent.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Ask {
    pub(crate) id: String,
    pub(crate) game: String,
    pub(crate) text: String,
    /// The whole message for the agent.
    pub(crate) prompt: String,
    pub(crate) moment: Option<String>,
    pub(crate) wall: i64,
}

/// An agent's change that waits to be tried.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Ready {
    pub(crate) id: String,
    pub(crate) note: String,
    pub(crate) moment: Option<String>,
    pub(crate) variant: Option<String>,
    pub(crate) wall: i64,
}

/// One launch of a game, with all its clients.
#[derive(Default)]
pub(crate) struct Session {
    pub(crate) clients: Vec<Client>,
    pub(crate) events: VecDeque<Event>,
    pub(crate) logs: VecDeque<LogLine>,
    pub(crate) asks: Vec<Ask>,
    pub(crate) ready: Option<Ready>,
    /// The client on screen.
    pub(crate) front: Option<String>,
    pub(crate) diverged: Option<Value>,
}

impl Session {
    pub(crate) fn client(&self, id: Option<&str>) -> Option<&Client> {
        let wanted = id.or(self.front.as_deref());
        let named = wanted.and_then(|id| {
            self.clients
                .iter()
                .find(|c| c.id == id || c.variant.as_deref() == Some(id))
        });
        match (named, id) {
            (Some(client), _) => Some(client),
            (None, Some(_)) => None,
            (None, None) => self
                .clients
                .iter()
                .find(|c| !c.gone)
                .or_else(|| self.clients.first()),
        }
    }

    pub(crate) fn client_mut(&mut self, id: Option<&str>) -> Option<&mut Client> {
        let id = self.client(id)?.id.clone();
        self.clients.iter_mut().find(|c| c.id == id)
    }

    pub(crate) fn plays(&self) -> bool {
        self.clients.iter().any(|c| !c.gone)
    }

    pub(crate) fn log(&mut self, from: &'static str, text: impl Into<String>) {
        let text: String = text.into();
        // A line without an end is no line of a log.
        let text: String = text.chars().take(2_000).collect();
        self.logs.push_back(LogLine {
            wall: now_ms(),
            from,
            text,
        });
        while self.logs.len() > MAX_LOGS {
            self.logs.pop_front();
        }
    }

    pub(crate) fn event(&mut self, event: Event) {
        // An error the plugin reports and then lets through is heard of twice;
        // the second time it says where.
        if self.events.back().is_some_and(|last| {
            last.level == "error"
                && event.level == "error"
                && last.client == event.client
                && last.at == event.at
                && event.text.ends_with(&last.text)
        }) {
            self.events.pop_back();
        }
        self.events.push_back(event);
        while self.events.len() > MAX_EVENTS {
            self.events.pop_front();
        }
    }

    /// Takes one message of client `id`. `bytes` is about how long it was.
    /// Answers what is left for the bridge to do.
    /// `key`: of the launch that says it. An earlier launch of the same player
    /// is not heard any more.
    pub(crate) fn hear(&mut self, key: &str, up: Up, bytes: usize, span: f64) -> Heard {
        let Some(ix) = self.clients.iter().position(|c| c.key == key && !c.over) else {
            return Heard::Nothing;
        };
        let client = &mut self.clients[ix];
        client.seen = now_ms();
        match up {
            Up::Hello(hello) => {
                let again = client.hello.is_some();
                client.gone = false;
                client.watched = None;
                client.hello = Some(hello);
                client.status.paused = false;
                if client.wears.as_object().is_some_and(|w| !w.is_empty()) {
                    let values = client.wears.clone();
                    client.tell(json!({"op": "tune", "args": {"values": values}}));
                }
                let name = client.id.clone();
                self.log(
                    "zlo",
                    if again {
                        format!("{name} loaded again")
                    } else {
                        format!("{name} is linked")
                    },
                );
                return Heard::Changed;
            }
            Up::Perf(mut perf) => {
                perf.wall = now_ms();
                perf.ms.truncate(MAX_FRAMES);
                while perf.marks.len() > MAX_MARKS {
                    perf.marks.pop_last();
                }
                client.status.at = client.status.at.max(perf.at);
                client.perf.push_back(perf);
                while client.perf.len() > MAX_PERF {
                    client.perf.pop_front();
                }
            }
            Up::Event(mut event) => {
                event.client = client.id.clone();
                event.wall = now_ms();
                for words in [&mut event.kind, &mut event.text] {
                    if words.chars().count() > MAX_TEXT {
                        *words = words.chars().take(MAX_TEXT).collect();
                    }
                }
                if event.data.to_string().len() > MAX_DATA_BYTES {
                    event.data = json!("too large to keep");
                }
                if event.level.is_empty() {
                    event.level = "info".into();
                }
                let loud = event.level != "info";
                self.event(event);
                return if loud { Heard::Changed } else { Heard::Moved };
            }
            Up::Input { events } => {
                let brief = |e: &Value| e.to_string().len() <= MAX_INPUT_BYTES;
                client.inputs.extend(events.into_iter().filter(brief));
                let oldest = client.status.at - span;
                while client.inputs.len() > MAX_INPUTS
                    || client
                        .inputs
                        .front()
                        .is_some_and(|e| e["at"].as_f64().is_some_and(|at| at < oldest))
                {
                    client.inputs.pop_front();
                }
            }
            Up::Snap(snap) => {
                client.status.at = snap.at;
                client.status.frame = snap.frame;
                let (hash, frame, name) = (snap.hash.clone(), snap.frame, client.id.clone());
                client.keep_snap(snap, bytes, span);
                if let Some(hash) = hash {
                    return self.compare(&name, frame, &hash);
                }
            }
            Up::Params { mut list } => {
                list.truncate(MAX_PARAMS);
                client.params = list;
                return Heard::Changed;
            }
            Up::Selected { selection, text } => {
                client.selection = (!selection.is_null()
                    && selection.to_string().len() <= MAX_SELECTION_BYTES)
                    .then_some(selection);
                let said = text.filter(|t| !t.trim().is_empty());
                return match said {
                    Some(text) => Heard::Asked {
                        client: client.id.clone(),
                        text,
                    },
                    None => Heard::Changed,
                };
            }
            Up::Scene { name } => {
                if let Some(hello) = client.hello.as_mut() {
                    hello.scene = name;
                }
                return Heard::Changed;
            }
            Up::Status(status) => {
                let changed = client.status.paused != status.paused
                    || client.status.replaying != status.replaying
                    || client.status.speed != status.speed;
                client.status = status;
                return if changed {
                    Heard::Changed
                } else {
                    Heard::Moved
                };
            }
            Up::Reply {
                id: call,
                ok,
                value,
                error,
            } => {
                if let Some(waiting) = client.answers.remove(&call) {
                    let answer = if ok {
                        Ok(value)
                    } else {
                        Err(error.unwrap_or_else(|| "the game refused".into()))
                    };
                    // A caller that gave up is told nothing.
                    drop(waiting.send(answer));
                }
                return Heard::Nothing;
            }
            Up::Variant { number } => return Heard::Switch { number },
            Up::Try { moment } => {
                return Heard::Try {
                    client: client.id.clone(),
                    moment,
                };
            }
            Up::Bye => {
                client.leave();
                return Heard::Changed;
            }
        }
        Heard::Moved
    }

    /// Clients of one match that say different things of the same frame. A
    /// variant played beside the source is another game and may well differ.
    fn compare(&mut self, client: &str, frame: u64, hash: &str) -> Heard {
        let plays = self.client(Some(client)).and_then(|c| c.variant.clone());
        let other = self.clients.iter().find(|c| {
            c.id != client
                && !c.gone
                && c.variant == plays
                && c.snaps
                    .iter()
                    .any(|s| s.frame == frame && s.hash.as_deref().is_some_and(|h| h != hash))
        });
        let Some(other) = other.map(|c| c.id.clone()) else {
            return Heard::Moved;
        };
        if self.diverged.is_some() {
            return Heard::Moved;
        }
        self.diverged = Some(json!({"frame": frame, "clients": [other, client]}));
        let at = self.client(Some(client)).map_or(0.0, |c| c.status.at);
        self.event(Event {
            at,
            kind: "divergence".into(),
            text: format!("{client} and {other} disagree about frame {frame}"),
            level: "error".into(),
            client: client.to_string(),
            wall: now_ms(),
            ..Event::default()
        });
        Heard::Changed
    }

    /// Clients that fell silent. True when one did.
    pub(crate) fn mind(&mut self) -> bool {
        let now = now_ms();
        let mut any = false;
        for client in self.clients.iter_mut().filter(|c| !c.over) {
            // Before it linked it may be compiled, or wait for the editor.
            let silent = client.hello.is_some() && now - client.seen > LOST_MS;
            client.quiet = if silent { client.quiet + 1 } else { 0 };
            // A computer that slept finds every client silent at first.
            if client.quiet > LOOKS_BEFORE_LOST {
                client.end();
                any = true;
            }
        }
        any
    }

    /// A launch is on: something runs, or may still come back.
    pub(crate) fn open(&self) -> bool {
        self.clients.iter().any(|c| !c.over)
    }
}

/// What a message leaves to do.
#[derive(Debug, PartialEq)]
pub(crate) enum Heard {
    Nothing,
    /// Numbers went on, as they do all the time.
    Moved,
    Changed,
    Asked {
        client: String,
        text: String,
    },
    /// The person turned to another playable variant, from the game itself.
    Switch {
        number: usize,
    },
    Try {
        client: String,
        moment: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> Session {
        let mut s = Session::default();
        for id in ["p1", "p2"] {
            s.clients.push(Client::new(id.into(), id.into()));
        }
        s
    }

    fn say(s: &mut Session, client: &str, message: Value) -> Heard {
        let bytes = message.to_string().len();
        // A client's key is its name here.
        s.hear(
            client,
            serde_json::from_value(message).unwrap(),
            bytes,
            10_000.0,
        )
    }

    #[test]
    fn the_recording_keeps_the_snapshot_its_span_starts_from() {
        let mut s = session();
        for at in (0..30_000).step_by(1_000) {
            say(
                &mut s,
                "p1",
                json!({"t": "snap", "at": at, "frame": at / 16, "state": {}}),
            );
        }
        let first = s.clients[0].snaps.front().unwrap().at;
        assert!((18_000.0..=19_000.0).contains(&first), "{first}");
        // Back in time: what lay ahead is dropped.
        say(
            &mut s,
            "p1",
            json!({"t": "snap", "at": 25_500, "frame": 9, "state": {}}),
        );
        assert_eq!(s.clients[0].snaps.back().unwrap().at, 25_500.0);
        assert!(s.clients[0].snaps.iter().all(|x| x.at <= 25_500.0));
    }

    #[test]
    fn two_clients_that_disagree_about_a_frame_are_found_out_once() {
        let mut s = session();
        say(
            &mut s,
            "p1",
            json!({"t": "snap", "at": 1, "frame": 60, "state": 1, "hash": "a"}),
        );
        let other = json!({"t": "snap", "at": 1, "frame": 60, "state": 2, "hash": "b"});
        s.client_mut(Some("p2")).unwrap().variant = Some("arcade".into());
        assert_eq!(say(&mut s, "p2", other.clone()), Heard::Moved);
        s.client_mut(Some("p2")).unwrap().variant = None;
        let heard = say(&mut s, "p2", other);
        assert_eq!(heard, Heard::Changed);
        assert_eq!(s.diverged.as_ref().unwrap()["frame"], 60);
        say(
            &mut s,
            "p2",
            json!({"t": "snap", "at": 2, "frame": 61, "state": 2, "hash": "b"}),
        );
        assert_eq!(
            s.events.iter().filter(|e| e.kind == "divergence").count(),
            1
        );
    }

    #[test]
    fn an_error_that_is_thrown_on_counts_once() {
        let mut s = session();
        for text in [
            "x is no function",
            "TypeError: x is no function",
            "y is null",
        ] {
            say(
                &mut s,
                "p1",
                json!({"t": "event", "at": 5, "kind": "error", "level": "error", "text": text}),
            );
        }
        let told: Vec<&str> = s.events.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(told, ["TypeError: x is no function", "y is null"]);
    }

    #[test]
    fn words_said_over_a_selection_are_for_the_agent() {
        let mut s = session();
        let heard = say(
            &mut s,
            "p1",
            json!({"t": "selected", "selection": {"entities": []}, "text": "too floaty"}),
        );
        assert_eq!(
            heard,
            Heard::Asked {
                client: "p1".into(),
                text: "too floaty".into()
            }
        );
        assert!(s.clients[0].selection.is_some());
    }
}
