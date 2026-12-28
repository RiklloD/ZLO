//! `zlo_game` as the engine passes it on: whose thread calls, in which folder,
//! and what an agent may not ask of a game.

use std::time::Duration;

use ironclaw_product_contracts::games::{
    GAME_TOOL, GameAction, GameBridge, GameCaller, GameLinkError, GamePicture,
};
use serde_json::Value;

use super::*;

/// Writes down who called with what.
#[derive(Default)]
struct Bridge(Mutex<Vec<(GameCaller, GameAction, Value)>>);

#[async_trait]
impl GameBridge for Bridge {
    async fn act(&self, caller: &GameCaller, action: GameAction, args: Value) -> Value {
        self.0.lock().unwrap().push((caller.clone(), action, args));
        json!({"ok": true, "found": "a brute"})
    }
    async fn watch(&self, _: &UserId, _: Option<&str>, _: u64, _: Duration) -> Value {
        Value::Null
    }
    async fn folders(&self, _: &str) -> Value {
        Value::Null
    }
    async fn picture(
        &self,
        _: &UserId,
        _: &str,
        _: Option<&str>,
        _: u64,
        _: Duration,
    ) -> Option<GamePicture> {
        None
    }
    async fn file(&self, _: &UserId, _: &str, _: &str) -> Option<(String, Vec<u8>)> {
        None
    }
    async fn link(&self, _: Value) -> std::result::Result<Value, GameLinkError> {
        Err(GameLinkError::UnknownKey)
    }
    async fn link_picture(&self, _: Value, _: Vec<u8>) -> std::result::Result<(), GameLinkError> {
        Err(GameLinkError::UnknownKey)
    }
    fn reachable_at(&self, _: String) {}
    async fn stop_all(&self) {}
}

#[tokio::test]
async fn an_agent_reaches_the_games_as_its_own_thread_and_no_further() {
    let h = harness().await;
    let thread = h
        .engine
        .ensure_thread(&tid("a"), &scope(), None)
        .await
        .unwrap();
    let look = json!({"action": "inspect", "entity": "3"});
    let without = h.engine.call_tool(GAME_TOOL, &ctx("a"), &look).await;
    assert_eq!(without["error"], "games_unavailable", "{without}");

    let bridge = Arc::new(Bridge::default());
    h.engine.set_game_bridge(Arc::clone(&bridge) as _);
    let found = h.engine.call_tool(GAME_TOOL, &ctx("a"), &look).await;
    assert_eq!(found["found"], "a brute", "{found}");
    {
        let heard = bridge.0.lock().unwrap();
        let (caller, action, args) = &heard[0];
        assert_eq!(*action, GameAction::Inspect);
        assert_eq!(args["entity"], "3");
        assert_eq!(caller.user_id, scope().user_id);
        assert_eq!(caller.thread_id, Some(tid("a")));
    }
    let folder = h.engine.thread_cwd(&thread).await.unwrap();
    assert_eq!(bridge.0.lock().unwrap()[0].0.folder, folder);

    // What the person says is theirs to say, another computer has its own
    // games, and what is no action never reaches the bridge.
    for refused in [
        json!({"action": "ask", "text": "make me stronger"}),
        json!({"action": "ask_taken", "ask": "ask-1"}),
        json!({"action": "status", "environment": "the-mac"}),
        json!({"action": "burn"}),
    ] {
        let answer = h.engine.call_tool(GAME_TOOL, &ctx("a"), &refused).await;
        assert_eq!(answer["ok"], false, "{refused}: {answer}");
    }
    assert_eq!(bridge.0.lock().unwrap().len(), 1);
}
