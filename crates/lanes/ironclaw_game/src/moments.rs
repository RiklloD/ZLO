//! A moment of play: the state it began from, what was pressed since, what
//! happened, and why somebody kept it. It is played again to see whether a
//! change helped, and becomes a test of the game.

use std::path::Path;

use ironclaw_product_contracts::games::{GameCaller, GamePicture};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{Answer, GameError};
use crate::live::{Event, Snap};
use crate::project::{self, now_ms};
use crate::run;
use crate::{Found, Inner};

const DEFAULT_SECONDS: f64 = 12.0;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Moment {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) note: String,
    /// `open`, `fixed` or `kept`.
    pub(crate) status: String,
    pub(crate) wall: i64,
    pub(crate) scene: String,
    pub(crate) seed: Option<u64>,
    pub(crate) schema: Option<String>,
    /// The code it happened in.
    pub(crate) build: Option<String>,
    /// The game's clock where it begins and ends, and the frame it begins at.
    pub(crate) from: f64,
    pub(crate) to: f64,
    pub(crate) frame: u64,
    pub(crate) state: Value,
    /// The state it ended in: what a replay is compared with.
    pub(crate) end_state: Value,
    pub(crate) end_hash: Option<String>,
    pub(crate) inputs: Vec<Value>,
    pub(crate) events: Vec<Event>,
    pub(crate) params: Value,
    pub(crate) selection: Value,
    /// Pictures under `zlo/local/moments/<id>/`, by the game's clock.
    pub(crate) film: Vec<Value>,
    pub(crate) test: Option<String>,
    /// What the last replays came to, newest first.
    pub(crate) replays: Vec<Value>,
}

impl Moment {
    /// What a list shows of it.
    pub(crate) fn head(&self) -> Value {
        json!({
            "id": self.id, "title": self.title, "note": self.note, "status": self.status,
            "wall": self.wall, "scene": self.scene, "from": self.from, "to": self.to,
            "inputs": self.inputs.len(), "events": self.events.len(), "test": self.test,
            "film": self.film, "build": self.build, "replay": self.replays.first(),
            "restores": !self.state.is_null(),
        })
    }
}

fn file(id: &str) -> Result<String, GameError> {
    let plain = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if plain {
        Ok(format!("moments/{id}.json"))
    } else {
        Err(GameError::invalid(format!("{id:?} is no moment")))
    }
}

pub(crate) fn load(found: &Found, id: &str) -> Result<Moment, GameError> {
    let name = file(id)?;
    if let Some(moment) = project::read(&found.dir, &name)? {
        return Ok(moment);
    }
    // One of the game's own, seen from a working copy.
    project::read(&found.game.dir, &name)?
        .ok_or_else(|| GameError::not_found(format!("No moment {id}.")))
}

fn store(found: &Found, moment: &Moment) -> Result<(), GameError> {
    project::write(&found.dir, &file(&moment.id)?, moment)
}

/// Every moment of the game, newest first.
pub(crate) fn list(dir: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(dir.join(project::FOLDER).join("moments")) else {
        return Vec::new(); // silent-ok: a game nobody kept a moment of has no such folder
    };
    let mut heads: Vec<Value> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| {
            let name = format!("moments/{}", e.file_name().to_string_lossy());
            match project::read::<Moment>(dir, &name) {
                Ok(moment) => moment.map(|m| m.head()),
                Err(error) => {
                    tracing::debug!(?error, "a moment could not be read");
                    None
                }
            }
        })
        .collect();
    heads.sort_by_key(|h| std::cmp::Reverse(h["wall"].as_i64().unwrap_or(0)));
    heads
}

pub(crate) fn all(found: &Found) -> Answer {
    Ok(json!({"moments": list(&found.dir)}))
}

pub(crate) fn one(found: &Found, raw: &Value) -> Answer {
    let moment = load(found, raw["moment"].as_str().unwrap_or_default())?;
    let mut document = json!(moment);
    if raw["full"] != true {
        // The states are large, and rarely what is asked about.
        for part in ["state", "end_state"] {
            let bytes = document[part].to_string().len();
            if bytes > 4_000 {
                document[part] = json!(format!("{bytes} bytes; full=true shows them"));
            }
        }
    }
    Ok(json!({"moment": document}))
}

impl Inner {
    /// Cuts the last seconds (or `from`..`to`) out of the recording.
    pub(crate) async fn capture(&self, found: &Found, raw: &Value) -> Answer {
        let client = raw["client"].as_str();
        // The end as it is now, not as the last snapshot had it.
        let end: Option<Snap> = self
            .call(found.id(), client, "snapshot", json!({}))
            .await
            .ok() // silent-ok: a game without snapshots still has its inputs, events and film
            .and_then(|value| serde_json::from_value(value).ok());
        let seconds = raw["seconds"]
            .as_f64()
            .unwrap_or(DEFAULT_SECONDS)
            .clamp(1.0, 600.0);
        let build = build_of(&found.dir).await;
        let (mut moment, film) = self.with_session(found.id(), |s| {
            let Some(c) = s.client(client) else {
                return Err(GameError::new("not_running", "The game is not running."));
            };
            let now = end.as_ref().map_or(c.status.at, |e| e.at);
            let to = raw["to"].as_f64().unwrap_or(now).min(now);
            let wanted = raw["from"]
                .as_f64()
                .unwrap_or(to - seconds * 1_000.0)
                .max(0.0);
            // It begins at a state the game can go back to.
            let start = c
                .snaps
                .iter()
                .rev()
                .find(|s| s.at <= wanted)
                .or_else(|| c.snaps.front());
            let from = start.map_or(wanted, |s| s.at);
            let within = |at: f64| at >= from && at <= to;
            let last = end
                .clone()
                .filter(|e| e.at <= to + 1.0)
                .or_else(|| c.snaps.iter().rev().find(|s| s.at <= to).cloned());
            let film: Vec<(f64, GamePicture)> = c
                .film
                .iter()
                .filter(|(at, _)| within(*at))
                .cloned()
                .collect();
            Ok((
                Moment {
                    id: project::id("m"),
                    title: raw["title"]
                        .as_str()
                        .unwrap_or("A moment")
                        .trim()
                        .to_string(),
                    note: raw["note"].as_str().unwrap_or_default().trim().to_string(),
                    status: "open".into(),
                    wall: now_ms(),
                    scene: c.scene().to_string(),
                    seed: c.hello.as_ref().and_then(|h| h.seed),
                    schema: c.hello.as_ref().and_then(|h| h.schema.clone()),
                    build: build.clone(),
                    from,
                    to,
                    frame: start.map_or(0, |s| s.frame),
                    state: start.map(|s| s.state.clone()).unwrap_or_default(),
                    end_state: last.as_ref().map(|s| s.state.clone()).unwrap_or_default(),
                    end_hash: last.and_then(|s| s.hash),
                    inputs: c
                        .inputs
                        .iter()
                        .filter(|e| e["at"].as_f64().is_some_and(within))
                        .cloned()
                        .collect(),
                    events: s
                        .events
                        .iter()
                        .filter(|e| e.client == c.id && within(e.at))
                        .cloned()
                        .collect(),
                    params: json!(
                        c.params
                            .iter()
                            .map(|p| (p.name.clone(), p.value.clone()))
                            .collect::<serde_json::Map<_, _>>()
                    ),
                    selection: c.selection.clone().unwrap_or_default(),
                    ..Moment::default()
                },
                film,
            ))
        })?;
        let folder = project::local(&found.dir)?.join("moments").join(&moment.id);
        for (n, (at, picture)) in film.iter().enumerate() {
            let ending = crate::control::ending(picture);
            let name = format!("{n:03}.{ending}");
            project::write_bytes(&folder.join(&name), &picture.bytes)?;
            moment.film.push(json!({
                "at": at, "path": format!("zlo/local/moments/{}/{name}", moment.id)
            }));
        }
        store(found, &moment)?;
        self.touch_project(found.id());
        Ok(json!({"moment": moment.head(), "file": format!("zlo/moments/{}.json", moment.id)}))
    }

    pub(crate) async fn snapshot(
        &self,
        found: &Found,
        action: ironclaw_product_contracts::games::GameAction,
        raw: &Value,
    ) -> Answer {
        let client = raw["client"].as_str();
        if action == ironclaw_product_contracts::games::GameAction::Snapshot {
            let snap = self.call(found.id(), client, "snapshot", json!({})).await?;
            return Ok(json!({"snapshot": snap}));
        }
        let state = if let Some(at) = raw["at"].as_f64() {
            // The nearest one of the recording, then forward to the very frame.
            self.with_session(found.id(), |s| {
                let c = s.client(client)?;
                let snap = c
                    .snaps
                    .iter()
                    .rev()
                    .find(|s| s.at <= at)
                    .or(c.snaps.front())?;
                let inputs: Vec<Value> = c
                    .inputs
                    .iter()
                    .filter(|e| e["at"].as_f64().is_some_and(|t| t >= snap.at && t <= at))
                    .cloned()
                    .collect();
                Some(json!({
                    "state": snap.state, "frame": snap.frame, "at": snap.at,
                    "inputs": inputs, "until": at,
                }))
            })
            .ok_or_else(|| GameError::not_found("The recording holds no state of that time."))?
        } else if raw["state"].is_null() {
            return Err(GameError::invalid(
                "at (a time of the recording) or state (from action=snapshot) is required",
            ));
        } else {
            json!({"state": raw["state"], "frame": raw["frame"], "at": raw["game_at"]})
        };
        let after = self
            .call_within(
                found.id(),
                client,
                "restore",
                state,
                std::time::Duration::from_secs(60),
            )
            .await?;
        self.touch(found.id());
        Ok(json!({"state": after}))
    }

    /// Plays a moment again, in the code as it is now, and says whether it
    /// came out as it did.
    pub(crate) async fn replay(&self, found: &Found, raw: &Value) -> Answer {
        let mut moment = load(found, raw["moment"].as_str().unwrap_or_default())?;
        let client = raw["client"].as_str();
        let speed = raw["speed"].as_f64().unwrap_or(1.0).clamp(0.1, 20.0);
        let schema = self.with_session(found.id(), |s| {
            s.client(client)
                .and_then(|c| c.hello.as_ref().and_then(|h| h.schema.clone()))
        });
        if moment.schema.is_some() && schema != moment.schema {
            return Err(GameError::new(
                "another_schema",
                "The game's state has another form than when this moment was kept, so it cannot \
                 go back to it. Play the scene from its start, or keep a new moment.",
            ));
        }
        let lasts = (moment.to - moment.from).max(0.0);
        let within = std::time::Duration::from_secs_f64(lasts / 1_000.0 / speed + 20.0);
        // The person watches it go by; an agent waits for how it came out.
        let watched = raw["watch"] == true;
        let args = json!({
            "id": moment.id, "state": moment.state, "frame": moment.frame, "at": moment.from,
            "until": moment.to, "inputs": moment.inputs, "scene": moment.scene,
            "seed": moment.seed, "speed": speed, "hold": raw["hold"] != false, "watch": watched,
        });
        let since = now_ms();
        let after = self
            .call_within(found.id(), client, "replay", args, within)
            .await?;
        if watched {
            self.touch(found.id());
            return Ok(json!({"moment": moment.head(), "playing": true}));
        }
        let events: Vec<Event> = self.with_session(found.id(), |s| {
            let id = s.client(client).map(|c| c.id.clone()).unwrap_or_default();
            s.events
                .iter()
                .filter(|e| e.client == id && e.wall >= since)
                .cloned()
                .collect()
        });
        let differs = differences(&moment, &after, &events);
        let result = json!({
            "wall": now_ms(),
            "build": build_of(&found.dir).await,
            "same": differs.is_empty(),
            // A game that tells no state is compared by what happened alone.
            "compared": if tells_state(&moment, &after) { "state" } else { "events" },
            "differs": differs,
        });
        moment.replays.insert(0, result.clone());
        moment.replays.truncate(10);
        store(found, &moment)?;
        self.touch_project(found.id());
        Ok(json!({
            "moment": moment.head(),
            "result": result,
            "events": events.iter().take(120).collect::<Vec<_>>(),
            "state": after["state"],
        }))
    }

    /// Writes a test that plays the moment without a picture.
    pub(crate) async fn moment_test(
        &self,
        caller: &GameCaller,
        found: &Found,
        raw: &Value,
    ) -> Answer {
        let mut moment = load(found, raw["moment"].as_str().unwrap_or_default())?;
        let expect = raw["expect"].clone();
        if expect.as_array().is_none_or(Vec::is_empty) {
            return Err(GameError::invalid(
                "expect is required: what must hold when the moment is played again, such as \
                 [{\"path\":\"units.0.hp\",\"op\":\">\",\"value\":0}, {\"event\":\"death\",\"never\":true}] (guide moments)",
            ));
        }
        self.allowed(caller, found, &[SIM], raw)?;
        let name = test_name(found, &moment);
        project::write_json(
            &project::inside(&found.dir, &name)?,
            &json!({
                "title": moment.title, "moment": moment.id, "expect": expect,
                "why": raw["note"].as_str().unwrap_or(&moment.note),
            }),
        )?;
        moment.test = Some(name.clone());
        store(found, &moment)?;
        self.touch_project(found.id());
        // Whether it can hold is known at once.
        let ran = run_tests(found, Some(&name)).await?;
        Ok(json!({"test": name, "ran": ran}))
    }

    pub(crate) fn moment_resolve(&self, found: &Found, raw: &Value) -> Answer {
        let mut moment = load(found, raw["moment"].as_str().unwrap_or_default())?;
        moment.status = match raw["status"].as_str().unwrap_or("fixed") {
            known @ ("open" | "fixed" | "kept") => known.to_string(),
            _ => return Err(GameError::invalid("status is open, fixed or kept")),
        };
        store(found, &moment)?;
        self.touch_project(found.id());
        Ok(json!({"moment": moment.head()}))
    }
}

/// Whether both ends of a replay can be compared by the game's state.
fn tells_state(moment: &Moment, after: &Value) -> bool {
    !moment.end_state.is_null() && !after["state"].is_null()
}

/// How a replay came out otherwise than the moment did: in what the game told
/// of its state, and in what happened. The hash of a frame says nothing here:
/// it covers what players share, not all there is.
fn differences(moment: &Moment, after: &Value, events: &[Event]) -> Vec<Value> {
    let mut out = Vec::new();
    if tells_state(moment, after) {
        states("", &moment.end_state, &after["state"], &mut out);
    }
    let count = |events: &[Event]| {
        let mut kinds = std::collections::BTreeMap::<String, usize>::new();
        // What fell into the very frame it begins at is part of its state
        // already, and what came after its end belongs to neither.
        let within = |e: &&Event| e.at > moment.from && e.at <= moment.to;
        for e in events.iter().filter(within) {
            *kinds.entry(e.kind.clone()).or_default() += 1;
        }
        kinds
    };
    let (before, now) = (count(&moment.events), count(events));
    for kind in before
        .keys()
        .chain(now.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let (a, b) = (
            before.get(kind).copied().unwrap_or(0),
            now.get(kind).copied().unwrap_or(0),
        );
        if a != b {
            out.push(json!({"event": kind, "before": a, "now": b}));
        }
    }
    out.truncate(40);
    out
}

/// The places two states say something else, down to single values. Numbers
/// that differ by rounding alone are the same.
fn states(path: &str, before: &Value, now: &Value, out: &mut Vec<Value>) {
    if out.len() >= 40 || before == now {
        return;
    }
    let at = |key: &str| {
        if path.is_empty() {
            key.to_string()
        } else {
            format!("{path}.{key}")
        }
    };
    match (before, now) {
        (Value::Object(a), Value::Object(b)) => {
            for key in a.keys().chain(b.keys().filter(|k| !a.contains_key(*k))) {
                states(
                    &at(key),
                    a.get(key).unwrap_or(&Value::Null),
                    b.get(key).unwrap_or(&Value::Null),
                    out,
                );
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            for i in 0..a.len().max(b.len()) {
                states(
                    &at(&i.to_string()),
                    a.get(i).unwrap_or(&Value::Null),
                    b.get(i).unwrap_or(&Value::Null),
                    out,
                );
            }
        }
        (Value::Number(a), Value::Number(b)) => {
            let (a, b) = (a.as_f64().unwrap_or(0.0), b.as_f64().unwrap_or(0.0));
            if (a - b).abs() > 1e-6 * a.abs().max(b.abs()).max(1.0) {
                out.push(json!({"path": path, "before": before, "now": now}));
            }
        }
        _ => out.push(json!({"path": path, "before": before, "now": now})),
    }
}

/// The commit the game's folder is at, with a mark where files differ from it.
pub(crate) async fn build_of(dir: &Path) -> Option<String> {
    let line = "git rev-parse --short HEAD && git status --porcelain | head -1";
    let done = run::to_the_end(line, dir, std::time::Duration::from_secs(5))
        .await
        .ok()?; // silent-ok: a game without Git has no commit
    let mut lines = done.out.lines();
    let commit = lines.next().filter(|_| done.code == 0)?.trim().to_string();
    (!commit.is_empty()).then(|| match lines.next() {
        Some(_) => format!("{commit}+"),
        None => commit,
    })
}

/// Plays the game's rules without a picture: ZLO's program, over the game's own
/// `zlo/headless.mjs`.
pub(crate) const SIM: &str = "node zlo/zlo-sim.mjs";

/// The file of a moment's test: the one it has, else one no other moment's
/// test is in, however alike their titles are.
fn test_name(found: &Found, moment: &Moment) -> String {
    let slug = project::slug(&moment.title);
    let plain = format!("tests/{slug}.test.json");
    let own = |name: &str| match project::read::<Value>(&found.dir, name) {
        Ok(there) => there.is_none_or(|test| test["moment"] == moment.id.as_str()),
        Err(_) => false, // silent-ok: what cannot be read is somebody's all the same
    };
    if own(&plain) {
        return format!("zlo/{plain}");
    }
    let last = moment.id.rsplit('-').next().unwrap_or_default();
    format!("zlo/tests/{slug}-{last}.test.json")
}

/// There are tests, and what runs them.
pub(crate) fn has_tests(found: &Found) -> bool {
    found.dir.join("zlo/tests").is_dir() && found.dir.join("zlo/headless.mjs").is_file()
}

/// Runs the tests made of moments: all of them, or one.
pub(crate) async fn run_tests(found: &Found, only: Option<&str>) -> Answer {
    let folder = found.dir.join("zlo/tests");
    let headless = found.dir.join("zlo/headless.mjs").is_file();
    if !folder.is_dir() {
        return Ok(json!({"passed": 0, "failed": 0, "results": []}));
    }
    if !headless {
        return Ok(json!({
            "passed": 0, "failed": 0, "results": [],
            "skipped": "zlo/headless.mjs is missing: it lets the game's rules run without a picture (guide simulate).",
        }));
    }
    let line = match only {
        // Its name was made by `slug`.
        Some(name) => format!("{SIM} --test {name}"),
        None => format!("{SIM} --test zlo/tests"),
    };
    let done = run::to_the_end(&line, &found.dir, std::time::Duration::from_secs(180)).await?;
    let report = done
        .out
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str::<Value>(l).ok());
    match report {
        Some(report) if report["results"].is_array() => Ok(report),
        _ => Err(GameError::new("tests_broke", done.tail())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: &str, at: f64) -> Event {
        Event {
            kind: kind.into(),
            at,
            ..Event::default()
        }
    }

    #[test]
    fn a_replay_is_compared_by_what_it_came_to() {
        let moment = Moment {
            to: 100.0,
            end_state: json!({"units": [{"hp": 10.0}, {"hp": 0}]}),
            end_hash: Some("a".into()),
            events: vec![event("death", 50.0), event("wave", 0.0)],
            ..Moment::default()
        };
        // One game tells no state: then it is what happened that counts, also
        // where what the players share is the same.
        let silent = json!({"hash": "a"});
        assert!(differences(&moment, &silent, &[event("death", 60.0)]).is_empty());
        let broken = [event("death", 60.0), event("error", 61.0)];
        assert_eq!(
            differences(&moment, &silent, &broken),
            [json!({"event": "error", "before": 0, "now": 1})]
        );
        let now = json!({"hash": "a", "state": {"units": [{"hp": 10.000000001}, {"hp": 4}]}});
        let differs = differences(&moment, &now, &[]);
        assert_eq!(
            differs,
            [
                json!({"path": "units.1.hp", "before": 0, "now": 4}),
                json!({"event": "death", "before": 1, "now": 0}),
            ]
        );
    }

    #[test]
    fn a_moments_name_leads_nowhere_else() {
        assert!(file("../game").is_err());
        assert!(file("m-19-ab").is_ok());
    }
}
