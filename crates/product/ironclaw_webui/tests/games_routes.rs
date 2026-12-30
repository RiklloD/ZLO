//! The routes of games under development through the composed `webui_v2_app`:
//! the app's are operator-only and reach the bridge as that person, the game's
//! own two are answered only on this computer and only by the key.
//!
//! Crate tier on purpose: what an action does is the bridge's
//! (`ironclaw_game/tests/bridge.rs` drives it over the same port); this tier
//! proves who may reach it over HTTP.

#![deny(clippy::let_underscore_must_use)]
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::support::shared::{MEMBER, OPERATOR, TwoBearers, request};
use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{HeaderValue, Method, Request, StatusCode, header};
use ironclaw_host_api::ids::{AgentId, ProjectId, TenantId, UserId};
use ironclaw_product_contracts::games::{
    GameAction, GameBridge, GameCaller, GameLinkError, GamePicture,
};
use ironclaw_webui::{WebuiServeConfig, game_route_mount, identity_listener_router, webui_v2_app};
use serde_json::{Value, json};
use tower::ServiceExt;

const GAMES: &str = "/api/webchat/v2/games";
const ACT: &str = "/api/webchat/v2/games/act";
const LINK: &str = "/api/game/link";
const FRAME: &str = "/api/game/link/frame";
const KEY: &str = "the-key-of-a-launch";

/// Writes down who reached it with what.
#[derive(Default)]
struct Bridge {
    heard: Mutex<Vec<String>>,
}

impl Bridge {
    fn note(&self, what: String) {
        self.heard.lock().expect("lock").push(what);
    }

    fn heard(&self) -> Vec<String> {
        self.heard.lock().expect("lock").clone()
    }
}

#[async_trait]
impl GameBridge for Bridge {
    async fn act(&self, caller: &GameCaller, action: GameAction, args: Value) -> Value {
        // The person in the app acts in no thread and in no folder of one.
        assert!(caller.thread_id.is_none() && caller.folder.is_none());
        self.note(format!("{} {action:?} {}", caller.user_id, args["game"]));
        json!({"ok": true})
    }

    async fn watch(&self, user: &UserId, game: Option<&str>, after: u64, wait: Duration) -> Value {
        self.note(format!("{user} watches {game:?} {after} {wait:?}"));
        json!({"ok": true, "rev": 7})
    }

    async fn picture(
        &self,
        _: &UserId,
        _: &str,
        _: Option<&str>,
        _: u64,
        _: Duration,
    ) -> Option<GamePicture> {
        Some(GamePicture {
            seq: 3,
            mime_type: "image/jpeg".into(),
            width: 2,
            height: 1,
            bytes: Arc::new(vec![1, 2, 3]),
        })
    }

    async fn file(&self, _: &UserId, _: &str, path: &str) -> Option<(String, Vec<u8>)> {
        (path == "art/hero.svg").then(|| ("image/svg+xml".into(), b"<svg/>".to_vec()))
    }

    async fn folders(&self, path: &str) -> Value {
        self.note(format!("folders of {path}"));
        json!({"ok": true})
    }

    async fn link(&self, message: Value) -> Result<Value, GameLinkError> {
        if message["key"] != KEY {
            return Err(GameLinkError::UnknownKey);
        }
        self.note("the game speaks".into());
        Ok(json!({"down": []}))
    }

    async fn link_picture(&self, header: Value, bytes: Vec<u8>) -> Result<(), GameLinkError> {
        if header["key"] != KEY {
            return Err(GameLinkError::UnknownKey);
        }
        self.note(format!("a picture of {} bytes", bytes.len()));
        Ok(())
    }

    fn reachable_at(&self, base: String) {
        self.note(format!("reachable at {base}"));
    }

    async fn stop_all(&self) {}
}

struct NoSurface;
impl ironclaw_product_contracts::surface::ProductSurfaceDouble for NoSurface {}

fn app(bridge: Arc<Bridge>) -> Router {
    let config = WebuiServeConfig::new(
        TenantId::new("tenant.test").expect("tenant"),
        Arc::new(TwoBearers),
        vec![HeaderValue::from_static("http://localhost:1234")],
    )
    .with_default_agent_id(AgentId::new("agent.test").expect("agent"))
    .with_default_project_id(ProjectId::new("project.test").expect("project"))
    .with_split_route_mount(game_route_mount(bridge, 4321));
    webui_v2_app(Arc::new(NoSurface), config).expect("app composes")
}

/// As a game sends it: no bearer, no kind of content that needs a preflight.
fn from_a_game(path: &str, peer: [u8; 4], body: impl Into<Body>) -> Request<Body> {
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::ORIGIN, "http://127.0.0.1:41705")
        .body(body.into())
        .expect("request");
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from((peer, 4000))));
    request
}

async fn status(app: &Router, request: Request<Body>) -> StatusCode {
    app.clone()
        .oneshot(request)
        .await
        .expect("response")
        .status()
}

#[tokio::test]
async fn games_are_the_operators_alone() {
    let bridge = Arc::new(Bridge::default());
    let app = app(Arc::clone(&bridge));
    assert_eq!(bridge.heard(), ["reachable at http://127.0.0.1:4321"]);
    let play = json!({"action": "play", "game": "g-1"});
    for (method, path, body) in [
        (Method::GET, GAMES.to_string(), None),
        (Method::GET, format!("{GAMES}/folders?path=/srv"), None),
        (Method::GET, format!("{GAMES}/g-1"), None),
        (Method::GET, format!("{GAMES}/g-1/frame"), None),
        (
            Method::GET,
            format!("{GAMES}/g-1/file?path=art/hero.svg"),
            None,
        ),
        (Method::POST, ACT.to_string(), Some(play.clone())),
    ] {
        let ask = |bearer| request(method.clone(), &path, bearer, body.clone());
        assert_eq!(
            status(&app, ask(None)).await,
            StatusCode::UNAUTHORIZED,
            "{path}"
        );
        assert_eq!(
            status(&app, ask(Some(MEMBER))).await,
            StatusCode::FORBIDDEN,
            "{path}"
        );
        // Without a bearer or as a member nothing reached the bridge.
        assert_eq!(bridge.heard().len(), 1, "{path}");
    }

    let listed = request(
        Method::GET,
        &format!("{GAMES}?after=7&wait_ms=5"),
        Some(OPERATOR),
        None,
    );
    assert_eq!(status(&app, listed).await, StatusCode::OK);
    // It is no game of that name.
    let folders = format!("{GAMES}/folders?path=/srv");
    let listed = request(Method::GET, &folders, Some(OPERATOR), None);
    assert_eq!(status(&app, listed).await, StatusCode::OK);
    let acted = request(Method::POST, ACT, Some(OPERATOR), Some(play));
    assert_eq!(status(&app, acted).await, StatusCode::OK);
    let odd = request(
        Method::POST,
        ACT,
        Some(OPERATOR),
        Some(json!({"action": "format_disk"})),
    );
    assert_eq!(status(&app, odd).await, StatusCode::BAD_REQUEST);
    assert_eq!(
        bridge.heard()[1..],
        [
            "operator watches None 7 5ms",
            "folders of /srv",
            "operator Play \"g-1\""
        ]
    );

    // A drawing may hold a script: it is handed over as a file.
    let path = format!("{GAMES}/g-1/file?path=art/hero.svg");
    let response = app
        .clone()
        .oneshot(request(Method::GET, &path, Some(OPERATOR), None))
        .await
        .expect("response");
    assert_eq!(
        response.headers()[header::CONTENT_DISPOSITION],
        "attachment"
    );
}

#[tokio::test]
async fn a_game_links_from_this_computer_with_the_key_of_its_launch() {
    let bridge = Arc::new(Bridge::default());
    let app = app(Arc::clone(&bridge));
    let hello = json!({"key": KEY, "up": []}).to_string();
    let mut picture = format!("{}\n", json!({"key": KEY, "w": 2, "h": 1})).into_bytes();
    picture.extend([0xff, 0xd8, 0, 0]);

    // Another computer is refused, whatever key it has.
    for (path, body) in [(LINK, hello.clone().into_bytes()), (FRAME, picture.clone())] {
        let far = from_a_game(path, [192, 168, 1, 20], body);
        assert_eq!(status(&app, far).await, StatusCode::FORBIDDEN, "{path}");
        // Nor is one a proxy on this computer speaks for.
        let mut proxied = from_a_game(path, [127, 0, 0, 1], hello.clone());
        let other = HeaderValue::from_static("192.168.1.20");
        proxied.headers_mut().insert("x-forwarded-for", other);
        assert_eq!(status(&app, proxied).await, StatusCode::FORBIDDEN);
        let through = identity_listener_router(app.clone());
        let tailnet = from_a_game(path, [127, 0, 0, 1], hello.clone());
        assert_eq!(status(&through, tailnet).await, StatusCode::FORBIDDEN);
    }
    let here = |path, body: Vec<u8>| from_a_game(path, [127, 0, 0, 1], body);
    // The key of an ended launch is gone for good, and what is no message is told apart from it.
    let old = json!({"key": "of-yesterday", "up": []}).to_string();
    assert_eq!(
        status(&app, here(LINK, old.into_bytes())).await,
        StatusCode::GONE
    );
    for (path, body) in [(LINK, b"{".to_vec()), (FRAME, vec![0xff, 0xd8])] {
        assert_eq!(
            status(&app, here(path, body)).await,
            StatusCode::BAD_REQUEST,
            "{path}"
        );
    }
    assert_eq!(bridge.heard().len(), 1, "only the mount itself was heard");

    // The page of a game is another origin, and reads what its key opened.
    let response = app
        .clone()
        .oneshot(here(LINK, hello.into_bytes()))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).expect("json"),
        json!({"down": []})
    );
    assert_eq!(
        status(&app, here(FRAME, picture)).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        bridge.heard()[1..],
        ["the game speaks", "a picture of 4 bytes"]
    );
}
