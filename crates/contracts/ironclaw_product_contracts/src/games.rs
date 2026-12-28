//! Games across the product boundary: the [`GameBridge`] port between ZLO
//! and a game that runs on this computer.
//!
//! Three sides meet at it. An agent plays and looks through the `zlo_game`
//! tool (`ironclaw_orchestrator`), the person through the app's routes
//! (`ironclaw_webui`), and the running game itself through the loopback link
//! its launch gave it a key for. `ironclaw_game` implements it. The port is
//! declared here because product may not name a `runtimes` crate and the
//! orchestrator sits below both.
//!
//! Every action answers with a JSON document and never fails the host: a
//! refused action says `{"ok": false, "error", "message"}`, which the agent or
//! the person can act on.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_host_api::ids::{ThreadId, UserId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The one tool agents have for games.
pub const GAME_TOOL: &str = "zlo_game";

/// `GET ?after=<rev>`: every game of the person and what runs now.
pub const GAMES_PATH: &str = "/api/webchat/v2/games";
/// `POST {"action", "game"?, ...}`: one action, answered with its document.
pub const GAMES_ACT_PATH: &str = "/api/webchat/v2/games/act";
/// `GET ?path=`: the folders in a folder of this computer, by name, so that an
/// app on another one can choose where a game goes.
pub const GAMES_FOLDERS_PATH: &str = "/api/webchat/v2/games/folders";
/// `GET ?after=<rev>`: one game in full.
pub const GAME_PATH: &str = "/api/webchat/v2/games/{game_id}";
/// `GET ?client=&after=<seq>`: the newest picture of the running game.
pub const GAME_FRAME_PATH: &str = "/api/webchat/v2/games/{game_id}/frame";
/// `GET ?path=`: a picture or sound of the game's folder.
pub const GAME_FILE_PATH: &str = "/api/webchat/v2/games/{game_id}/file";

/// Where a running game talks to ZLO: loopback only, with the launch's key.
pub const GAME_LINK_PATH: &str = "/api/game/link";
/// A picture from the game: one line of JSON (`{"key","seq","w","h"}`), then the
/// picture's bytes.
pub const GAME_LINK_FRAME_PATH: &str = "/api/game/link/frame";

/// The most a running game may send at once.
pub const MAX_GAME_LINK_BYTES: u64 = 8 * 1024 * 1024;

/// Who asks. Built by the host, never from what the caller says.
#[derive(Debug, Clone)]
pub struct GameCaller {
    pub user_id: UserId,
    /// The agent's thread; `None` for the person in the app.
    pub thread_id: Option<ThreadId>,
    /// The folder that thread works in: an action that names no game means
    /// the one that lives there.
    pub folder: Option<PathBuf>,
}

/// Everything that can be asked about a game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameAction {
    // The project.
    List,
    New,
    Add,
    Setup,
    Remove,
    Update,
    Status,
    Guide,
    // Running it.
    Play,
    Stop,
    Pause,
    Resume,
    Step,
    Speed,
    Restart,
    Reload,
    Scene,
    Logs,
    Network,
    // Looking.
    Entities,
    Inspect,
    Pick,
    Shot,
    Events,
    // Playing.
    Input,
    Highlight,
    // Time.
    Snapshot,
    Restore,
    Capture,
    Moments,
    Moment,
    Replay,
    MomentTest,
    MomentResolve,
    // Feel.
    Params,
    Tune,
    TuneApply,
    TuneReset,
    // The laboratory.
    Simulate,
    Labs,
    Lab,
    // Performance and quality.
    Profile,
    Check,
    // Playable variants.
    Variants,
    VariantAdd,
    VariantRemove,
    // Findings of a playtest.
    Findings,
    FindingAdd,
    FindingResolve,
    // Design and art.
    Design,
    DesignSet,
    RuleSet,
    RuleConfirm,
    Decide,
    Art,
    ArtSet,
    ArtCheck,
    // Assets.
    Assets,
    AssetNote,
    AssetMake,
    // Between the person and the agent.
    Ask,
    AskTaken,
    Ready,
}

impl GameAction {
    /// Changes nothing outside ZLO's own view of the game: such a call runs
    /// without asking for approval.
    pub fn reads_only(self) -> bool {
        matches!(
            self,
            Self::List
                | Self::Status
                | Self::Guide
                | Self::Logs
                | Self::Entities
                | Self::Inspect
                | Self::Pick
                | Self::Shot
                | Self::Events
                | Self::Moments
                | Self::Moment
                | Self::Params
                | Self::Labs
                | Self::Lab
                | Self::Variants
                | Self::Findings
                | Self::Design
                | Self::Art
                | Self::ArtCheck
                | Self::Assets
        )
    }

    /// The action a call's input names; `None` for one there is not.
    pub fn named(input: &Value) -> Option<Self> {
        serde_json::from_value(input.get("action")?.clone()).ok()
    }
}

/// A picture of the running game as it sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamePicture {
    pub seq: u64,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub bytes: std::sync::Arc<Vec<u8>>,
}

/// Why what a running game sent was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GameLinkError {
    /// No launch has this key, or it ended.
    #[error("no launch has this key")]
    UnknownKey,
    #[error("the message is not one a game sends")]
    Malformed,
}

/// Implemented by `ironclaw_game::Games`.
#[async_trait]
pub trait GameBridge: Send + Sync {
    /// One action for `caller`. `args` holds the action's own fields.
    async fn act(&self, caller: &GameCaller, action: GameAction, args: Value) -> Value;

    /// The games of `user`, or `game` in full; waits up to `wait` for
    /// something newer than revision `after`.
    async fn watch(&self, user: &UserId, game: Option<&str>, after: u64, wait: Duration) -> Value;

    /// The newest picture of a client of `game` after `after`.
    async fn picture(
        &self,
        user: &UserId,
        game: &str,
        client: Option<&str>,
        after: u64,
        wait: Duration,
    ) -> Option<GamePicture>;

    /// A picture or sound inside the game's folder, with its media type.
    async fn file(&self, user: &UserId, game: &str, path: &str) -> Option<(String, Vec<u8>)>;

    /// The folders in `path` (empty: where games are usually kept), or in the
    /// nearest one above it that is there.
    async fn folders(&self, path: &str) -> Value;

    /// What a running game says, and what it is to do next.
    async fn link(&self, message: Value) -> Result<Value, GameLinkError>;

    /// A picture from a running game: its header line and bytes.
    async fn link_picture(&self, header: Value, bytes: Vec<u8>) -> Result<(), GameLinkError>;

    /// Where this backend listens on this computer (`http://127.0.0.1:PORT`),
    /// so a launched game can find it.
    fn reachable_at(&self, base: String);

    /// The backend stops: everything it launched ends.
    async fn stop_all(&self);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_action_is_named_in_snake_case_and_only_looking_needs_no_approval() {
        let named = |name: &str| GameAction::named(&json!({"action": name}));
        assert_eq!(named("variant_add"), Some(GameAction::VariantAdd));
        assert_eq!(named("rm -rf"), None);
        assert!(named("inspect").is_some_and(GameAction::reads_only));
        // What starts a program, writes a file or steers the game asks.
        for acts in ["play", "simulate", "input", "tune_apply", "variant_add"] {
            assert!(!named(acts).is_some_and(GameAction::reads_only), "{acts}");
        }
    }
}
