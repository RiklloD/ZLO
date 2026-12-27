//! What is done to a game that runs: held, stepped, looked into, played,
//! tuned.

use std::time::{Duration, Instant};

use ironclaw_product_contracts::games::{GameAction, GamePicture};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{Answer, GameError, args};
use crate::live::Client;
use crate::project;
use crate::{Found, Inner};

/// A client that is looked at is asked for pictures again this often; it
/// stops by itself a while after it was asked last.
const ASKED_EVERY: Duration = Duration::from_secs(3);
const STREAMS_FOR_MS: u64 = 7_000;

/// Somebody looks at `client`: it sends pictures for as long as that goes on.
pub(crate) fn keep_streaming(client: &mut Client) {
    if client.gone || client.hello.is_none() {
        return;
    }
    let now = Instant::now();
    if client
        .watched
        .is_some_and(|asked| now.duration_since(asked) < ASKED_EVERY)
    {
        return;
    }
    client.watched = Some(now);
    client.tell(
        json!({"op": "stream", "args": {"for_ms": STREAMS_FOR_MS, "fps": 30, "width": 1280}}),
    );
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Steer {
    client: Option<String>,
    frames: Option<u64>,
    speed: Option<f64>,
    name: Option<String>,
    seed: Option<u64>,
    keep: Option<bool>,
}

/// How the file of a picture ends.
pub(crate) fn ending(picture: &GamePicture) -> &'static str {
    if picture.mime_type == "image/png" {
        "png"
    } else {
        "jpg"
    }
}

/// Bare ground is pointed at too ("a door here"). Outside the picture is
/// nowhere, which is how a selection is let go.
fn spot(raw: &Value) -> Value {
    match (raw["x"].as_f64(), raw["y"].as_f64()) {
        (Some(x), Some(y)) if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) => {
            json!({"kind": "point", "point": [x, y], "entities": []})
        }
        _ => Value::Null,
    }
}

impl Inner {
    pub(crate) async fn steer(&self, found: &Found, action: GameAction, raw: &Value) -> Answer {
        let a: Steer = args(raw)?;
        let client = a.client.as_deref();
        let (op, args) = match action {
            GameAction::Pause => ("pause", json!({})),
            GameAction::Resume => ("resume", json!({})),
            GameAction::Step => (
                "step",
                json!({"frames": a.frames.unwrap_or(1).clamp(1, 3_600)}),
            ),
            GameAction::Speed => (
                "speed",
                json!({"x": a.speed.unwrap_or(1.0).clamp(0.05, 8.0)}),
            ),
            GameAction::Restart => ("restart", json!({"seed": a.seed})),
            GameAction::Reload => ("reload", json!({"keep": a.keep.unwrap_or(true)})),
            _ => {
                let name = a
                    .name
                    .filter(|n| !n.is_empty())
                    .ok_or_else(|| GameError::invalid("name is required: the scene to go to"))?;
                ("scene", json!({"name": name}))
            }
        };
        let value = self.call(found.id(), client, op, args).await?;
        self.touch(found.id());
        Ok(json!({"state": value}))
    }

    pub(crate) fn logs(&self, found: &Found, raw: &Value) -> Value {
        let tail = usize::try_from(raw["tail"].as_u64().unwrap_or(80)).unwrap_or(80);
        let lines = self.with_session(found.id(), |s| {
            let skip = s.logs.len().saturating_sub(tail.min(2_000));
            s.logs.iter().skip(skip).cloned().collect::<Vec<_>>()
        });
        json!({"logs": lines})
    }

    /// How bad the network of a client is.
    pub(crate) async fn network(&self, found: &Found, raw: &Value) -> Answer {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Net {
            client: Option<String>,
            latency_ms: f64,
            jitter_ms: f64,
            loss: f64,
            offline: bool,
        }
        let a: Net = args(raw)?;
        let network = json!({
            "latency_ms": a.latency_ms.clamp(0.0, 10_000.0),
            "jitter_ms": a.jitter_ms.clamp(0.0, 10_000.0),
            "loss": a.loss.clamp(0.0, 1.0),
            "offline": a.offline,
        });
        let ids: Vec<String> = match &a.client {
            Some(client) => vec![client.clone()],
            None => self.with_session(found.id(), |s| {
                s.clients
                    .iter()
                    .filter(|c| !c.gone && c.hello.is_some())
                    .map(|c| c.id.clone())
                    .collect()
            }),
        };
        if ids.is_empty() {
            return Err(GameError::new("not_running", "The game is not running."));
        }
        for id in &ids {
            self.call(found.id(), Some(id), "network", network.clone())
                .await?;
            self.with_session(found.id(), |s| {
                if let Some(c) = s.client_mut(Some(id)) {
                    c.network = Some(network.clone());
                }
            });
        }
        self.touch(found.id());
        Ok(json!({"clients": ids, "network": network}))
    }

    pub(crate) async fn look(&self, found: &Found, action: GameAction, raw: &Value) -> Answer {
        let client = raw["client"].as_str();
        let op = match action {
            GameAction::Entities => "entities",
            GameAction::Inspect => "inspect",
            GameAction::Pick => "pick",
            _ => "highlight",
        };
        let mut value = self.call(found.id(), client, op, raw.clone()).await?;
        if action == GameAction::Pick && value.is_null() {
            value = spot(raw);
        }
        if action == GameAction::Pick || action == GameAction::Inspect {
            // Which file makes this entity what it is.
            self.with_code(found, &mut value);
        }
        if action == GameAction::Pick && raw["keep"] != false {
            self.with_session(found.id(), |s| {
                if let Some(c) = s.client_mut(client) {
                    c.selection = (!value.is_null()).then(|| value.clone());
                }
            });
            self.touch(found.id());
        }
        Ok(json!({"found": value}))
    }

    /// Adds where the code and pictures of the entities in `value` are, where
    /// the game did not say so itself.
    pub(crate) fn with_code(&self, found: &Found, value: &mut Value) {
        let one = |entity: &mut Value, files: &[(std::path::PathBuf, std::fs::Metadata)]| {
            if !entity["source"].is_null() {
                return;
            }
            let words: Vec<String> = ["type", "name", "texture"]
                .iter()
                .filter_map(|key| entity[*key].as_str())
                .map(|word| project::slug(word).replace('-', ""))
                .filter(|word| word.len() >= 3)
                .collect();
            let hits: Vec<String> = files
                .iter()
                .filter(|(path, _)| {
                    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                    let stem = project::slug(&stem).replace('-', "");
                    stem.len() >= 3
                        && words
                            .iter()
                            .any(|w| w.contains(&stem) || stem.contains(w.as_str()))
                })
                .take(6)
                .map(|(path, _)| project::slashed(path))
                .collect();
            if !hits.is_empty() {
                entity["likely_files"] = json!(hits);
            }
        };
        let files = project::files(&found.dir, 6_000);
        // Never by index: that would write an `entities: null` into the value.
        if let Some(entities) = value.get_mut("entities").and_then(Value::as_array_mut) {
            for entity in entities {
                one(entity, &files);
            }
        } else if value.is_object() {
            one(value, &files);
        }
    }

    /// The picture on screen as a file, which an agent can look at.
    pub(crate) async fn shot(&self, found: &Found, raw: &Value) -> Answer {
        let picture = self
            .fresh_picture(found.id(), raw["client"].as_str())
            .await?;
        let folder = project::local(&found.dir)?.join("shots");
        let path = folder.join(format!("{}.{}", project::id("shot"), ending(&picture)));
        project::write_bytes(&path, &picture.bytes)?;
        Ok(json!({"path": path, "width": picture.width, "height": picture.height}))
    }

    /// A picture of now: one the game sends after it was asked.
    pub(crate) async fn fresh_picture(
        &self,
        game: &str,
        client: Option<&str>,
    ) -> Result<GamePicture, GameError> {
        let before = self.with_session(game, |s| {
            s.client(client)
                .and_then(|c| c.picture.as_ref().map(|p| p.seq))
                .unwrap_or(0)
        });
        self.call(game, client, "shot", json!({})).await?;
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            let newest =
                self.with_session(game, |s| s.client(client).and_then(|c| c.picture.clone()));
            if let Some(picture) = newest
                && picture.seq > before
            {
                return Ok(picture);
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        Err(GameError::new(
            "no_picture",
            "The game sent no picture: it draws into no canvas the plugin found.",
        ))
    }

    pub(crate) fn events(&self, found: &Found, raw: &Value) -> Value {
        let from = raw["from"].as_f64().unwrap_or(f64::MIN);
        let to = raw["to"].as_f64().unwrap_or(f64::MAX);
        let kind = raw["kind"].as_str();
        let text = raw["query"].as_str().map(str::to_lowercase);
        let most = usize::try_from(raw["limit"].as_u64().unwrap_or(200)).unwrap_or(200);
        let client = raw["client"].as_str();
        let mut events = self.with_session(found.id(), |s| {
            s.events
                .iter()
                .rev()
                .filter(|e| e.at >= from && e.at <= to)
                .filter(|e| kind.is_none_or(|k| e.kind == k))
                .filter(|e| client.is_none_or(|c| e.client == c))
                .filter(|e| {
                    text.as_ref().is_none_or(|t| {
                        e.text.to_lowercase().contains(t)
                            || e.data.to_string().to_lowercase().contains(t)
                    })
                })
                .take(most.min(1_000))
                .cloned()
                .collect::<Vec<_>>()
        });
        events.reverse();
        json!({"events": events})
    }

    /// Plays: keys, pointer and gamepad, or an action the game names itself.
    pub(crate) async fn input(&self, found: &Found, raw: &Value) -> Answer {
        let events = raw["events"]
            .as_array()
            .filter(|e| !e.is_empty())
            .ok_or_else(|| {
                GameError::invalid(
                    "events is required: [{\"kind\":\"tap\",\"key\":\"Space\"}, {\"kind\":\"click\",\"x\":0.5,\"y\":0.5}, …] (guide input)",
                )
            })?;
        if events.len() > 500 {
            return Err(GameError::invalid("at most 500 inputs at once"));
        }
        // The hands of the person on the live picture: nothing is waited for.
        if raw["quick"] == true {
            let told = self.with_session(found.id(), |s| {
                s.client_mut(raw["client"].as_str())
                    .filter(|c| !c.gone)
                    .map(|c| c.tell(json!({"op": "input", "args": {"events": events}})))
                    .is_some()
            });
            return Ok(json!({"ok": told}));
        }
        let lasts: f64 = events
            .iter()
            .map(|e| e["ms"].as_f64().unwrap_or(0.0) + e["wait"].as_f64().unwrap_or(0.0))
            .sum();
        let within =
            Duration::from_secs(10) + Duration::from_millis(lasts.clamp(0.0, 120_000.0) as u64);
        let after = self
            .call_within(
                found.id(),
                raw["client"].as_str(),
                "input",
                json!({"events": events}),
                within,
            )
            .await?;
        Ok(json!({"after": after}))
    }

    pub(crate) async fn tune(&self, found: &Found, action: GameAction, raw: &Value) -> Answer {
        let client = raw["client"].as_str();
        if action == GameAction::Params {
            let params =
                self.with_session(found.id(), |s| s.client(client).map(|c| c.params.clone()));
            return Ok(json!({"params": params.unwrap_or_default()}));
        }
        if action == GameAction::TuneApply {
            return self.tune_apply(found, client, raw).await;
        }
        let args = if action == GameAction::TuneReset {
            json!({"reset": raw["names"].as_array().cloned()})
        } else {
            let mut values = raw["values"].as_object().cloned().unwrap_or_default();
            if let Some(name) = raw["name"].as_str() {
                values.insert(name.to_string(), raw["value"].clone());
            }
            if values.is_empty() {
                return Err(GameError::invalid(
                    "name and value, or values, are required",
                ));
            }
            json!({"values": values})
        };
        let params = self.call(found.id(), client, "tune", args).await?;
        // The game tells its numbers a moment later; what is applied next is already these.
        // A plugin that only says yes has told them just before.
        let params = self.with_session(found.id(), |s| {
            let Some(c) = s.client_mut(client) else {
                return params;
            };
            match serde_json::from_value(params) {
                Ok(turned) => c.params = turned,
                Err(error) => tracing::debug!(%error, "a game answered without its numbers"),
            }
            json!(c.params)
        });
        self.touch(found.id());
        Ok(json!({"params": params}))
    }

    /// Writes the values the person settled on where the source keeps them.
    async fn tune_apply(&self, found: &Found, client: Option<&str>, raw: &Value) -> Answer {
        let only: Option<Vec<&str>> = raw["names"]
            .as_array()
            .map(|names| names.iter().filter_map(Value::as_str).collect());
        let (params, variant) = self.with_session(found.id(), |s| {
            s.client(client)
                .map(|c| (c.params.clone(), c.variant.clone()))
                .unwrap_or_default()
        });
        let dir = match variant {
            Some(variant) => match crate::variants::named(found, &variant) {
                Ok(variant) => variant.dir(found),
                // An agent's working copy that was started without being named one.
                Err(_) if found.dir != found.game.dir => found.dir.clone(),
                Err(error) => return Err(error),
            },
            None => found.dir.clone(),
        };
        let turned: Vec<_> = params
            .into_iter()
            .filter(|p| p.value != p.default)
            .filter(|p| {
                only.as_ref()
                    .is_none_or(|names| names.contains(&p.name.as_str()))
            })
            .collect();
        if turned.is_empty() {
            return Err(GameError::invalid(
                "Nothing differs from what the source says.",
            ));
        }
        let (mut written, mut left) = (Vec::new(), Vec::new());
        for param in turned {
            match crate::setup::write_param(&dir, &param)? {
                Some((file, line)) => written.push(json!({
                    "name": param.name, "from": param.default, "to": param.value,
                    "file": file, "line": line,
                })),
                None => left.push(json!({
                    "name": param.name, "from": param.default, "to": param.value
                })),
            }
        }
        let names: Vec<&str> = written.iter().filter_map(|w| w["name"].as_str()).collect();
        if !names.is_empty() {
            // What was written is what the source says now.
            self.call(found.id(), client, "tune", json!({"settled": names}))
                .await?;
        }
        self.touch(found.id());
        Ok(json!({
            "written": written,
            "left": left,
            "hint": if left.is_empty() { Value::Null } else {
                json!("Values under `left` are not written as a plain literal: change them in the code.")
            },
        }))
    }
}
