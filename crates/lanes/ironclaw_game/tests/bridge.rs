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
    let play = |who: GameCaller, shown: Option<&'static str>| {
        let args = json!({"game": added["game"], "command": shown});
        let games = &games;
        async move { games.act(&who, GameAction::Play, args).await }
    };
    // An agent names the command in the call that is approved, and has then
    // not answered for the person.
    let helper = agent(dir.path());
    let unnamed = play(helper.clone(), None).await;
    assert_eq!(unnamed["error"], "confirm_launch");
    assert!(unnamed["message"].as_str().unwrap().ends_with("\nexit 3"));
    let named = play(helper.clone(), Some("exit 3")).await;
    assert_eq!(named["error"], "not_serving", "{named}");
    assert_eq!(play(helper, None).await["error"], "not_serving");

    let first = play(me.clone(), None).await;
    assert_eq!(
        (&first["error"], &first["message"]),
        (&json!("confirm_launch"), &json!("exit 3"))
    );
    // Allowed once, it is tried without asking (and says why it does not serve).
    assert_eq!(
        play(me.clone(), Some("exit 3")).await["error"],
        "not_serving"
    );
    assert_eq!(play(me.clone(), None).await["error"], "not_serving");
    // What was shown is what runs: it changed in between.
    command("exit 4");
    let late = play(me.clone(), Some("exit 3")).await;
    assert_eq!(late["message"], "exit 4");

    // The same goes for the other lines a repository brings.
    let ran = dir.path().join("ran");
    std::fs::create_dir_all(dir.path().join("zlo/tests")).unwrap();
    std::fs::write(dir.path().join("zlo/headless.mjs"), "").unwrap();
    std::fs::write(
        dir.path().join("zlo/game.json"),
        json!({"engine": "web", "simulate": "touch ran", "test": "touch ran"}).to_string(),
    )
    .unwrap();
    for (action, line) in [
        (GameAction::Simulate, "touch ran"),
        (GameAction::Check, "node zlo/zlo-sim.mjs\ntouch ran"),
    ] {
        let asked = games.act(&me, action, json!({"game": added["game"]})).await;
        assert_eq!(
            (&asked["error"], &asked["message"]),
            (&json!("confirm_launch"), &json!(line))
        );
    }
    assert!(!ran.exists());
}

#[tokio::test]
async fn a_launch_that_is_over_is_not_heard_again() {
    let (home, dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    a_game(dir.path());
    let games = Games::new(home.path());
    games.reachable_at("http://127.0.0.1:4100".into());
    let agent = agent(dir.path());
    games.act(&agent, GameAction::Add, json!({})).await;
    let launch = || async {
        let started = games
            .act(&agent, GameAction::Play, json!({"headless": false}))
            .await;
        let url = started["open"][0].as_str().unwrap().to_string();
        let key = url.split_once("zlo=4100.").unwrap().1;
        key.split('&').next().unwrap().to_string()
    };
    let says = |key: &str, up: Value| {
        let message = json!({"key": key, "up": [up]});
        let games = &games;
        async move { games.link(message).await }
    };
    let hello = json!({"t": "hello", "engine": "test", "caps": []});

    let first = launch().await;
    assert!(says(&first, hello.clone()).await.is_ok());
    // A page that loads itself again says goodbye and comes back.
    assert!(says(&first, json!({"t": "bye"})).await.is_ok());
    assert!(says(&first, hello.clone()).await.is_ok());
    // The next launch takes its place, and a stop ends that one.
    let second = launch().await;
    let gone = Err(GameLinkError::UnknownKey);
    assert_eq!(says(&first, hello.clone()).await, gone);
    assert!(says(&second, hello.clone()).await.is_ok());
    games.act(&agent, GameAction::Stop, json!({})).await;
    assert_eq!(says(&second, hello.clone()).await, gone);
    let status = games.act(&agent, GameAction::Status, json!({})).await;
    assert_eq!(status["clients"][0]["state"], "gone", "{status}");

    // Another agent for it, and another conversation with that.
    let named = json!({"profile": "smith", "thread": "t9"});
    games.act(&agent, GameAction::Update, named).await;
    let other = json!({"profile": "ada", "thread": null});
    let now = games.act(&agent, GameAction::Update, other).await;
    assert_eq!(
        (&now["game"]["profile"], &now["game"]["thread"]),
        (&json!("ada"), &Value::Null)
    );

    // A folder that is not this game is no variant of it, whoever names it and
    // whatever it says of itself: what was allowed for the game would run in it.
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(elsewhere.path().join("zlo")).unwrap();
    std::fs::write(
        elsewhere.path().join("zlo/game.json"),
        json!({"id": now["game"]["id"]}).to_string(),
    )
    .unwrap();
    let there = games
        .act(
            &self::agent(elsewhere.path()),
            GameAction::Status,
            json!({}),
        )
        .await;
    let own = ironclaw_host_os::file::real_path(dir.path()).unwrap();
    assert_eq!(there["game"]["working_copy"], json!(own), "{there}");
    let path = elsewhere.path().to_string_lossy().into_owned();
    let taken = json!({"label": "Fast", "path": path, "ready": true});
    let refused = games.act(&agent, GameAction::VariantAdd, taken).await;
    assert_eq!(refused["error"], "invalid_request", "{refused}");
    std::fs::create_dir_all(dir.path().join("zlo/local")).unwrap();
    std::fs::write(
        dir.path().join("zlo/local/variants.json"),
        json!([{"id": "fast", "label": "Fast", "path": path}]).to_string(),
    )
    .unwrap();
    let variants = games.act(&agent, GameAction::Variants, json!({})).await;
    assert_eq!(variants["variants"], json!([]));
}

#[tokio::test]
async fn an_app_elsewhere_sees_the_folders_a_game_can_go_into() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    for name in ["b", "A", ".git"] {
        std::fs::create_dir(dir.path().join(name)).unwrap();
    }
    std::fs::write(dir.path().join("notes.txt"), "").unwrap();
    let games = Games::new(data.path());
    // What is not there yet means the folder it would be made in.
    let asked = dir.path().join("not/yet");
    let seen = games.folders(&asked.to_string_lossy()).await;
    assert_eq!(seen["path"], json!(dir.path()), "{seen}");
    assert_eq!(seen["parent"], json!(dir.path().parent()));
    assert_eq!(seen["folders"], json!(["A", "b"]));
    assert_eq!(games.folders("Games").await["ok"], false);
}
