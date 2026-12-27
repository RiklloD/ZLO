//! What the app and an agent are shown: the list of games, and one of them
//! with everything that runs.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::error::{Answer, GameError};
use crate::live::Client;
use crate::project::GameRecord;
use crate::{Found, Inner};

/// How many of each kind a game has round it in the sky.
const ROUND: usize = 6;
const LOGS: usize = 160;
const EVENTS: usize = 400;
/// How long what lies in a game's files is shown without another look at them.
/// What ZLO itself changes shows at once.
const LOOKS_AGAIN: Duration = Duration::from_secs(10);

impl Inner {
    pub(crate) fn list(&self, owner: &str) -> Value {
        let games: Vec<GameRecord> = self
            .state()
            .games
            .iter()
            .filter(|g| g.owner == owner)
            .cloned()
            .collect();
        let games: Vec<Value> = games.iter().map(|g| self.head(g)).collect();
        json!({"games": games})
    }

    /// One game as a planet: what runs, and what stands round it.
    fn head(&self, game: &GameRecord) -> Value {
        let mut head = self.in_files(game);
        let live = self.with_session(&game.id, |s| {
            let front = s.client(None);
            json!({
                "state": front.map_or("resting", Client::state),
                "fps": front.and_then(|c| c.perf.back()).map(|p| p.fps),
                "scene": front.map(|c| c.scene().to_string()),
                "clients": s.clients.iter().filter(|c| !c.gone).count(),
                "ready": s.ready,
                "asks": s.asks,
                "errors": s.events.iter().rev().take(200).filter(|e| e.level == "error").count(),
            })
        });
        let known = json!({
            "id": game.id, "name": game.name, "engine": game.engine, "dir": game.dir,
            "profile": game.profile, "thread": game.thread,
            "added_at": game.added_at, "last_played": game.last_played,
            "live": live,
        });
        if let (Some(head), Value::Object(known)) = (head.as_object_mut(), known) {
            head.extend(known);
        }
        head
    }

    /// What of a planet lies in the game's files. Reading it means reading every
    /// moment and every file a design rule rests on, and a running game asks
    /// several times a second.
    fn in_files(&self, game: &GameRecord) -> Value {
        let rev = {
            let state = self.state();
            let rev = state.revs.get(&game.id).map_or(0, |r| r.project);
            if let Some((of, at, seen)) = state.seen.get(&game.id)
                && *of == rev
                && at.elapsed() < LOOKS_AGAIN
            {
                return seen.clone();
            }
            rev
        };
        let found = Found {
            game: game.clone(),
            dir: game.dir.clone(),
        };
        let moments = crate::moments::list(&game.dir);
        // silent-ok: a file that cannot be read is told of where the game is open
        let findings = crate::findings::list(&game.dir).unwrap_or_default();
        let variants = crate::variants::list(&found).unwrap_or_default(); // silent-ok: as above
        let doubts = crate::design::in_doubt(&found).map_or(0, |d| d.len());
        let seen = json!({
            "there": game.dir.is_dir(),
            "counts": {
                "moments": moments.len(),
                "open_moments": moments.iter().filter(|m| m["status"] == "open").count(),
                "findings": findings.iter().filter(|f| f.status == "open").count(),
                "variants": variants.len(), "rules_in_doubt": doubts,
            },
            "variants": variants.iter().take(ROUND).map(|v| json!({
                "id": v.id, "label": v.label, "direction": v.direction, "state": v.state,
            })).collect::<Vec<_>>(),
            "moments": moments.iter().filter(|m| m["status"] == "open").take(ROUND).map(|m| json!({
                "id": m["id"], "title": m["title"], "status": m["status"],
            })).collect::<Vec<_>>(),
            "findings": findings.iter().filter(|f| f.status == "open").take(ROUND).map(|f| json!({
                "id": f.id, "title": f.title, "severity": f.severity,
            })).collect::<Vec<_>>(),
        });
        let mut state = self.state();
        state
            .seen
            .insert(game.id.clone(), (rev, Instant::now(), seen.clone()));
        seen
    }

    /// What an agent reads first.
    pub(crate) fn status(&self, found: &Found) -> Value {
        let mut head = self.head(&found.game);
        let manifest = found.manifest();
        head["working_copy"] = json!(found.dir);
        head["manifest"] = match &manifest {
            Ok(manifest) => json!(manifest),
            Err(error) => error.document(),
        };
        let clients = self.with_session(found.id(), |s| {
            s.clients
                .iter()
                .map(|c| {
                    let mut view = c.view();
                    // The numbers of each frame are the app's to draw.
                    for part in ["frames", "params"] {
                        view[part] = Value::Null;
                    }
                    view
                })
                .collect::<Vec<_>>()
        });
        json!({"game": head, "clients": clients})
    }

    /// The document of `watch`, when it is newer than `after`.
    pub(crate) fn newer(&self, owner: &str, game: Option<&str>, after: u64) -> Option<Value> {
        let Some(id) = game else {
            let rev = self.state().list_rev;
            // The first look (`after` 0) is always answered.
            if after != 0 && rev <= after {
                return None;
            }
            let mut document = self.list(owner);
            document["rev"] = json!(rev.max(1));
            return Some(document);
        };
        let (record, revs, rev) = {
            let state = self.state();
            let record = state
                .games
                .iter()
                .find(|g| g.id == id && g.owner == owner)
                .cloned();
            (
                record,
                state.revs.get(id).copied().unwrap_or_default(),
                state.rev,
            )
        };
        let Some(record) = record else {
            return Some(GameError::not_found("That game is not here any more.").document());
        };
        if after != 0 && revs.live.max(revs.project) <= after {
            return None;
        }
        let found = Found {
            dir: record.dir.clone(),
            game: record.clone(),
        };
        let live = self.with_session(id, |s| {
            json!({
                "clients": s.clients.iter().map(Client::view).collect::<Vec<_>>(),
                "front": s.client(None).map(|c| c.id.clone()),
                "events": s.events.iter().rev().take(EVENTS).rev().collect::<Vec<_>>(),
                "logs": s.logs.iter().rev().take(LOGS).rev().collect::<Vec<_>>(),
                "ready": s.ready, "asks": s.asks, "diverged": s.diverged,
            })
        });
        // What lies in files is sent when it changed, not with every frame.
        let project = (after == 0 || revs.project > after).then(|| self.project(&found));
        Some(json!({
            "ok": true, "rev": rev.max(1), "game": self.head(&record), "live": live, "project": project,
        }))
    }

    fn project(&self, found: &Found) -> Value {
        let or_why = |answer: Answer, key: &str| match answer {
            Ok(document) => document[key].clone(),
            Err(error) => {
                tracing::debug!(
                    message = error.message,
                    "a part of a game could not be read"
                );
                Value::Null
            }
        };
        json!({
            "manifest": found.manifest().ok(), // silent-ok: `problem` says why
            "problem": found.manifest().err().map(|e| e.message),
            "moments": crate::moments::list(&found.dir),
            "findings": or_why(crate::findings::all(found), "findings"),
            "variants": or_why(self.variants(found), "variants"),
            "labs": crate::lab::list(&found.dir),
            "design": or_why(crate::design::read(found), "design"),
            "art": or_why(crate::art::read(found, ironclaw_product_contracts::games::GameAction::Art, &Value::Null), "art"),
        })
    }
}
