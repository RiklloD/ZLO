//! The `zlo_game` tool: a game under development, reached through the
//! [`GameBridge`] the host plugs in. The engine knows whose thread calls and in
//! which folder it works; everything about games is the bridge's.

use std::sync::Arc;

use ironclaw_product_contracts::games::{GameAction, GameBridge, GameCaller};
use serde_json::{Map, Value, json};

use crate::engine::{CallContext, Engine, Result};
use crate::error::OrchestratorError;

pub(crate) const DESCRIPTION: &str = include_str!("../prompts/games.md");

/// The properties come in two halves: one `json!` of all of them is deeper than the compiler
/// expands.
pub(crate) fn schema() -> Value {
    let mut properties = where_and_when();
    properties.extend(what());
    json!({
        "type": "object",
        "properties": properties,
        "required": ["action"],
        "additionalProperties": true
    })
}

/// A JSON object's fields.
fn fields(of: Value) -> Map<String, Value> {
    match of {
        Value::Object(fields) => fields,
        _ => Map::new(),
    }
}

fn where_and_when() -> Map<String, Value> {
    fields(json!({
    "action": {"type": "string", "description": "What to do; action=guide explains them.", "enum": [
        "list", "new", "add", "setup", "remove", "update", "status", "guide",
        "play", "stop", "pause", "resume", "step", "speed", "restart", "reload", "scene", "logs", "network",
        "entities", "inspect", "pick", "shot", "events", "input", "highlight",
        "snapshot", "restore", "capture", "moments", "moment", "replay", "moment_test", "moment_resolve",
        "params", "tune", "tune_apply", "tune_reset", "simulate", "labs", "lab", "profile", "check",
        "variants", "variant_add", "variant_remove", "findings", "finding_add", "finding_resolve",
        "design", "design_set", "rule_set", "rule_confirm", "decide", "art", "art_set", "art_check",
        "assets", "asset_note", "asset_make", "ready"
    ]},
    "game": {"type": "string", "description": "Its id or name; omit for the game of this folder."},
    "client": {"type": "string", "description": "One of several running at once: p1, p2 or a variant's id."},
    "topic": {"type": "string", "description": "guide: web, engines, input, moments, simulate, playtest, variants, design, assets."},
    "name": {"type": "string", "description": "new, scene, tune."},
    "dir": {"type": "string", "description": "new, add, setup: its folder."},
    "engine": {"type": "string", "enum": ["web", "godot", "bevy", "unity", "unreal"]},
    "variant": {"type": "string"},
    "command": {"type": "string", "description": "play, simulate, check, moment_test: after confirm_launch, exactly the lines it names."},
    "clients": {"type": "integer", "description": "play: how many at once, for multiplayer."},
    "headless": {"type": "boolean", "description": "play: without a window (default for you)."},
    "frames": {"type": "integer", "description": "step."},
    "speed": {"type": "number"},
    "seconds": {"type": "number", "description": "capture, profile."},
    "entity": {"type": "string", "description": "inspect: id or name."},
    "x": {"type": "number", "description": "pick: 0 to 1 across the picture."},
    "y": {"type": "number"},
    "query": {"type": "string"},
    "kind": {"type": "string", "description": "events, assets, finding_add."},
    "from": {"type": "number", "description": "events, capture: the game's clock in ms."},
    "to": {"type": "number"},
    "at": {"type": "number", "description": "restore."}
    }))
}

fn what() -> Map<String, Value> {
    fields(json!({
    "limit": {"type": "integer"},
    "events": {"type": "array", "items": {"type": "object"}, "description": "input: such as [{\"kind\":\"tap\",\"key\":\"Space\"}]."},
    "moment": {"type": "string"},
    "expect": {"type": "array", "items": {"type": "object"}, "description": "moment_test."},
    "value": {"description": "tune."},
    "values": {"type": "object", "description": "tune: several by name."},
    "params": {"type": "object", "description": "simulate, variant_add: numbers by name."},
    "runs": {"type": "integer", "description": "simulate."},
    "seed": {"type": "integer"},
    "candidates": {"type": "array", "items": {"type": "object"}, "description": "simulate: [{name, params}]."},
    "question": {"type": "string", "description": "simulate."},
    "title": {"type": "string"},
    "label": {"type": "string", "description": "variant_add."},
    "direction": {"type": "string", "description": "variant_add: what it tries, in a player's words."},
    "ready": {"type": "boolean", "description": "variant_add: it can be played."},
    "severity": {"type": "string", "enum": ["blocker", "serious", "minor", "idea"]},
    "what": {"type": "string", "description": "finding_add."},
    "steps": {"type": "array", "items": {"type": "string"}},
    "evidence": {"type": "array", "items": {"type": "string"}},
    "proposal": {"type": "string"},
    "id": {"type": "string", "description": "A rule or finding."},
    "section": {"type": "string", "description": "design_set, rule_set."},
    "text": {"type": "string"},
    "why": {"type": "string", "description": "rule_set, decide."},
    "status": {"type": "string"},
    "files": {"type": "array", "items": {"type": "string"}, "description": "rule_set."},
    "proofs": {"type": "array", "items": {"type": "string"}},
    "art": {"type": "object", "description": "art_set."},
    "path": {"type": "string", "description": "art_check, asset_note, asset_make."},
    "op": {"type": "string", "description": "asset_make."},
    "note": {"type": "string", "description": "ready: what you changed, for the player."}
    }))
}

impl Engine {
    /// Plug in the games of this computer (first call wins).
    pub fn set_game_bridge(&self, games: Arc<dyn GameBridge>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "first call wins by contract; a later wiring is ignored"
        )]
        let _ = self.games.set(games);
    }

    pub fn game_bridge(&self) -> Option<Arc<dyn GameBridge>> {
        self.games.get().cloned()
    }

    pub(crate) async fn game_tool(&self, ctx: &CallContext, input: &Value) -> Result<Value> {
        let games = self.game_bridge().ok_or_else(|| {
            OrchestratorError::request("games_unavailable", "Games are not available here.")
        })?;
        let action = GameAction::named(input).ok_or_else(|| {
            OrchestratorError::invalid("action is required; action=guide says what there is")
        })?;
        // The person's own: what they said, and that somebody took it up.
        if matches!(action, GameAction::Ask | GameAction::AskTaken) {
            return Err(OrchestratorError::invalid("That is for the app."));
        }
        let thread = self.owned_thread(&ctx.thread_id, &ctx.scope).await?;
        let caller = GameCaller {
            user_id: ctx.scope.user_id.clone(),
            thread_id: Some(ctx.thread_id.clone()),
            folder: self.thread_cwd(&thread).await?,
        };
        Ok(games.act(&caller, action, input.clone()).await)
    }
}
