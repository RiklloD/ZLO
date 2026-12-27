//! A stand-in game on the real link: started, looked into, recorded, played
//! again and tuned, as an agent and as the person. What a browser does with
//! the plugin is seen in the running app, not here.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ironclaw_game::Games;
use ironclaw_host_api::ids::{ThreadId, UserId};
use ironclaw_product_contracts::games::{GameAction, GameBridge, GameCaller, GameLinkError};
use serde_json::{Value, json};

fn person() -> GameCaller {
    GameCaller {
        user_id: UserId::new("ana").unwrap(),
        thread_id: None,
        folder: None,
    }
}

fn agent(dir: &Path) -> GameCaller {
    GameCaller {
        user_id: UserId::new("ana").unwrap(),
        thread_id: Some(ThreadId::new("t1").unwrap()),
        folder: Some(dir.to_path_buf()),
    }
}

/// Answers what the bridge asks as a game with one unit would.
async fn stand_in(games: Arc<Games>, key: String) {
    let say = |up: Value| {
        let (games, key) = (Arc::clone(&games), key.clone());
        async move { games.link(json!({"key": key, "up": [up]})).await }
    };
    say(json!({"t": "hello", "engine": "test", "scene": "arena", "caps": ["snapshot"], "seed": 7, "schema": "1", "w": 640, "h": 360}))
        .await
        .unwrap();
    say(json!({"t": "params", "list": [{"name": "Unit.hp", "value": 9, "default": 10}]}))
        .await
        .unwrap();
    for second in 0..5u64 {
        say(json!({"t": "snap", "at": second * 1000, "frame": second * 60, "state": {"game": {"hp": 10 - second}}, "hash": second.to_string()}))
            .await
            .unwrap();
    }
    say(json!({"t": "input", "events": [{"k": "key", "code": "Space", "at": 2500, "f": 150}]}))
        .await
        .unwrap();
    say(json!({"t": "event", "at": 2600, "kind": "hit", "text": "Rat loses 1"}))
        .await
        .unwrap();
    while let Ok(answer) = games.link(json!({"key": key, "wait_ms": 5000})).await {
        for order in answer["down"].as_array().unwrap() {
            let value = match order["op"].as_str().unwrap() {
                "snapshot" => {
                    json!({"at": 4000, "frame": 240, "state": {"game": {"hp": 6}}, "hash": "4"})
                }
                // It comes out otherwise: the unit lost one point more.
                "replay" => {
                    assert_eq!(order["args"]["inputs"][0]["code"], "Space");
                    say(json!({"t": "event", "at": 2600, "kind": "hit", "text": "Rat loses 2"}))
                        .await
                        .unwrap();
                    json!({"at": 4000, "frame": 240, "state": {"game": {"hp": 5}}, "hash": "x"})
                }
                "pick" => {
                    json!({"kind": "entity", "entities": [{"id": "1", "type": "rat", "name": "Rat"}]})
                }
                _ => json!({}),
            };
            if order["id"].is_number() {
                say(json!({"t": "reply", "id": order["id"], "ok": true, "value": value}))
                    .await
                    .unwrap();
            }
        }
    }
}

fn a_game(dir: &Path) {
    std::fs::create_dir_all(dir.join("zlo")).unwrap();
    std::fs::write(
        dir.join("rat.js"),
        "export const hp = ZLO.tune('Unit.hp', 10);\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("zlo/game.json"),
        json!({"name": "Rats", "engine": "web", "launch": [{"name": "dev", "url": "http://127.0.0.1:9/"}]}).to_string(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_moment_of_play_is_kept_played_again_and_told_apart() {
    let (home, dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    a_game(dir.path());
    let games = Arc::new(Games::new(home.path()));
    games.reachable_at("http://127.0.0.1:4100".into());
    let agent = agent(dir.path());

    let added = games.act(&agent, GameAction::Add, json!({})).await;
    assert_eq!(added["ok"], true, "{added}");
    let game = added["game"].as_str().unwrap().to_string();

    let started = games
        .act(&person(), GameAction::Play, json!({"game": game}))
        .await;
    let url = started["open"][0].as_str().unwrap();
    let key = url
        .split_once("zlo=4100.")
        .unwrap()
        .1
        .split('&')
        .next()
        .unwrap();
    // A key of another launch opens nothing.
    assert_eq!(
        games.link(json!({"key": "0".repeat(32), "up": []})).await,
        Err(GameLinkError::UnknownKey)
    );
    let playing = tokio::spawn(stand_in(Arc::clone(&games), key.to_string()));

    // The app sees it link and its numbers.
    let mut seen = json!({"rev": 0});
    for _ in 0..50 {
        let after = seen["rev"].as_u64().unwrap();
        seen = games
            .watch(
                &person().user_id,
                Some(&game),
                after,
                Duration::from_secs(2),
            )
            .await;
        if seen["live"]["clients"][0]["at"] == 4000.0 {
            break;
        }
    }
    assert_eq!(seen["live"]["clients"][0]["state"], "playing", "{seen}");
    // Another person sees no such game.
    let stranger = UserId::new("ben").unwrap();
    let other = games.watch(&stranger, Some(&game), 0, Duration::ZERO).await;
    assert_eq!(other["error"], "not_found");

    let picked = games
        .act(&agent, GameAction::Pick, json!({"x": 0.5, "y": 0.5}))
        .await;
    assert_eq!(
        picked["found"]["entities"][0]["likely_files"],
        json!(["rat.js"]),
        "{picked}"
    );

    // What the person says becomes a message with the moment in it.
    let asked = games
        .act(
            &person(),
            GameAction::Ask,
            json!({"game": game, "text": "It dies too fast", "seconds": 2}),
        )
        .await;
    let ask = &asked["ask"];
    let moment = ask["moment"].as_str().unwrap();
    let prompt = ask["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("It dies too fast") && prompt.contains(moment) && prompt.contains("rat.js"),
        "{prompt}"
    );
    let list = games
        .watch(&person().user_id, None, 0, Duration::ZERO)
        .await;
    assert_eq!(list["games"][0]["live"]["asks"][0]["id"], ask["id"]);

    // It begins at the snapshot before the two seconds, with the key pressed since.
    let kept = games
        .act(
            &agent,
            GameAction::Moment,
            json!({"moment": moment, "full": true}),
        )
        .await;
    assert_eq!(kept["moment"]["from"], 2000.0);
    assert_eq!(kept["moment"]["inputs"].as_array().unwrap().len(), 1);
    let again = games
        .act(&agent, GameAction::Replay, json!({"moment": moment}))
        .await;
    assert_eq!(again["result"]["same"], false, "{again}");
    assert_eq!(
        again["result"]["differs"],
        json!([{"path": "game.hp", "before": 6, "now": 5}])
    );

    // The number the person settled on goes into the source.
    let applied = games
        .act(&person(), GameAction::TuneApply, json!({"game": game}))
        .await;
    assert_eq!(applied["written"][0]["file"], "rat.js", "{applied}");
    let source = std::fs::read_to_string(dir.path().join("rat.js")).unwrap();
    assert!(source.contains("ZLO.tune('Unit.hp', 9)"), "{source}");

    games.act(&agent, GameAction::Remove, json!({})).await;
    assert!(dir.path().join("rat.js").is_file(), "the folder stays");
    playing.await.unwrap();
}

#[tokio::test]
async fn the_person_sees_a_command_before_it_runs_and_again_when_it_changes() {
    let (home, dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    a_game(dir.path());
    let command = |line: &str| {
        std::fs::write(
            dir.path().join("zlo/game.json"),
            json!({"engine": "web", "launch": [{"name": "dev", "command": line, "url": "http://127.0.0.1:{port}/"}]}).to_string(),
        )
        .unwrap();
    };
    command("exit 3");
    let games = Games::new(home.path());
    games.reachable_at("http://127.0.0.1:4100".into());
    let me = person();
    let dir_name = dir.path().to_string_lossy().into_owned();
    let added = games
        .act(&me, GameAction::Add, json!({"dir": dir_name}))
        .await;
    let play = |confirm: bool| {
        games.act(
            &me,
            GameAction::Play,
            json!({"game": added["game"], "confirm": confirm}),
        )
    };
    let first = play(false).await;
    assert_eq!(
        (&first["error"], &first["message"]),
        (&json!("confirm_launch"), &json!("exit 3"))
    );
    // Allowed once, it is tried without asking (and says why it does not serve).
    assert_eq!(play(true).await["error"], "not_serving");
    assert_eq!(play(false).await["error"], "not_serving");
    command("exit 4");
    assert_eq!(play(false).await["error"], "confirm_launch");
}
