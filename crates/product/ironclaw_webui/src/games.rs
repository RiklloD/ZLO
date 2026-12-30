//! Games under development, over HTTP
//! (`docs/internal/reborn/contracts/game-bridge.md`).
//!
//! - The app's routes (`/api/webchat/v2/games…`): bearer-authenticated and
//!   operator-only, because an action may start a program of the game's
//!   folder. They wait for something new, so the app does not ask on a clock.
//! - The game's own two (`/api/game/link…`): public in the sense of having no
//!   bearer, but answered only to a peer on this computer with the key of a
//!   launch. A game in a browser is another origin: the answer says that its
//!   page may read it, and requests stay simple ones (`text/plain`), so that
//!   no preflight is needed. The key alone opens them, never a cookie.
//!
//! What a game is and does is [`GameBridge`]'s; this module owns HTTP.

use std::net::SocketAddr;
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, Extension, FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use ironclaw_host_api::action::NetworkMethod;
use ironclaw_host_api::ingress::BodyLimitPolicy;
use ironclaw_host_ingress::SplitRouteMount;
use ironclaw_product_contracts::games::{
    GAME_FILE_PATH, GAME_FRAME_PATH, GAME_LINK_FRAME_PATH, GAME_LINK_PATH, GAME_PATH,
    GAMES_ACT_PATH, GAMES_FOLDERS_PATH, GAMES_PATH, GameAction, GameBridge, GameCaller,
    GameLinkError, MAX_GAME_LINK_BYTES,
};
use ironclaw_product_contracts::surface::ProductSurfaceCaller;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::environment_access::{
    came_through_the_tailnet, descriptor, operator_policy, public_policy,
};
use crate::webui_v2::WebUiV2Capabilities;

const ACT_BODY: NonZeroU64 = NonZeroU64::new(512 * 1024).expect("512 KiB != 0"); // safety: const-evaluated, literal non-zero
const LINK_BODY: NonZeroU64 = NonZeroU64::new(MAX_GAME_LINK_BYTES).expect("8 MiB != 0"); // safety: const-evaluated, literal non-zero
/// Pictures are asked for as often as they are drawn, input as it is pressed.
const LIVE_MAX_REQUESTS: NonZeroU32 = NonZeroU32::new(12_000).expect("12000 != 0"); // safety: const-evaluated, literal non-zero
/// Twelve clients, each with thirty pictures and as many messages a second.
const LINK_MAX_REQUESTS: NonZeroU32 = NonZeroU32::new(60_000).expect("60000 != 0"); // safety: const-evaluated, literal non-zero
const WAITS: Duration = Duration::from_secs(20);

#[derive(Clone)]
struct GameRoutes {
    games: Arc<dyn GameBridge>,
}

/// Mounts the games of this computer. `port` is where this backend listens:
/// a launched game is told of it.
pub fn game_route_mount(games: Arc<dyn GameBridge>, port: u16) -> SplitRouteMount {
    games.reachable_at(format!("http://127.0.0.1:{port}"));
    let state = GameRoutes { games };
    let protected = Router::new()
        .route(GAMES_PATH, get(all))
        .route(GAMES_ACT_PATH, post(act))
        .route(GAMES_FOLDERS_PATH, get(folders))
        .route(GAME_PATH, get(one))
        .route(GAME_FRAME_PATH, get(frame))
        .route(GAME_FILE_PATH, get(file))
        .with_state(state.clone());
    let public = Router::new()
        .route(GAME_LINK_PATH, post(link))
        .route(GAME_LINK_FRAME_PATH, post(link_frame))
        .with_state(state);
    let look = || operator_policy(BodyLimitPolicy::NoBody, LIVE_MAX_REQUESTS);
    let linked = || {
        public_policy(
            BodyLimitPolicy::Limited {
                max_bytes: LINK_BODY,
            },
            LINK_MAX_REQUESTS,
        )
    };
    SplitRouteMount::new(
        protected,
        public,
        vec![
            descriptor("webui.games.list", NetworkMethod::Get, GAMES_PATH, look()),
            descriptor(
                "webui.games.act",
                NetworkMethod::Post,
                GAMES_ACT_PATH,
                operator_policy(
                    BodyLimitPolicy::Limited {
                        max_bytes: ACT_BODY,
                    },
                    LIVE_MAX_REQUESTS,
                ),
            ),
            descriptor(
                "webui.games.folders",
                NetworkMethod::Get,
                GAMES_FOLDERS_PATH,
                look(),
            ),
            descriptor("webui.games.one", NetworkMethod::Get, GAME_PATH, look()),
            descriptor(
                "webui.games.frame",
                NetworkMethod::Get,
                GAME_FRAME_PATH,
                look(),
            ),
            descriptor(
                "webui.games.file",
                NetworkMethod::Get,
                GAME_FILE_PATH,
                look(),
            ),
            descriptor(
                "webui.games.link",
                NetworkMethod::Post,
                GAME_LINK_PATH,
                linked(),
            ),
            descriptor(
                "webui.games.link_frame",
                NetworkMethod::Post,
                GAME_LINK_FRAME_PATH,
                linked(),
            ),
        ],
    )
}

fn refused(status: StatusCode, error: &'static str, message: &'static str) -> Response {
    (
        status,
        Json(json!({"ok": false, "error": error, "message": message})),
    )
        .into_response()
}

/// The person these routes answer to, or why not.
fn person(
    caller: &ProductSurfaceCaller,
    capabilities: Option<Extension<WebUiV2Capabilities>>,
) -> Result<GameCaller, Box<Response>> {
    if !capabilities.is_some_and(|Extension(caps)| caps.operator_webui_config) {
        return Err(Box::new(refused(
            StatusCode::FORBIDDEN,
            "operator_required",
            "Games run programs on this computer: only its operator may start them.",
        )));
    }
    Ok(GameCaller {
        user_id: caller.user_id.clone(),
        thread_id: None,
        folder: None,
    })
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct After {
    after: u64,
    /// `0` answers at once.
    wait_ms: Option<u64>,
    client: Option<String>,
    path: String,
}

impl After {
    fn wait(&self) -> Duration {
        self.wait_ms
            .map_or(WAITS, |ms| Duration::from_millis(ms).min(WAITS))
    }
}

async fn all(
    State(routes): State<GameRoutes>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    capabilities: Option<Extension<WebUiV2Capabilities>>,
    Query(query): Query<After>,
) -> Response {
    let person = match person(&caller, capabilities) {
        Ok(person) => person,
        Err(refusal) => return *refusal,
    };
    let wait = query.wait();
    Json(
        routes
            .games
            .watch(&person.user_id, None, query.after, wait)
            .await,
    )
    .into_response()
}

async fn one(
    State(routes): State<GameRoutes>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    capabilities: Option<Extension<WebUiV2Capabilities>>,
    Path(game): Path<String>,
    Query(query): Query<After>,
) -> Response {
    let person = match person(&caller, capabilities) {
        Ok(person) => person,
        Err(refusal) => return *refusal,
    };
    let wait = query.wait();
    let document = routes
        .games
        .watch(&person.user_id, Some(&game), query.after, wait)
        .await;
    Json(document).into_response()
}

async fn act(
    State(routes): State<GameRoutes>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    capabilities: Option<Extension<WebUiV2Capabilities>>,
    Json(input): Json<Value>,
) -> Response {
    let person = match person(&caller, capabilities) {
        Ok(person) => person,
        Err(refusal) => return *refusal,
    };
    let Some(action) = GameAction::named(&input) else {
        return refused(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "This engine does not know that action.",
        );
    };
    Json(routes.games.act(&person, action, input).await).into_response()
}

async fn folders(
    State(routes): State<GameRoutes>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    capabilities: Option<Extension<WebUiV2Capabilities>>,
    Query(query): Query<After>,
) -> Response {
    if let Err(refusal) = person(&caller, capabilities) {
        return *refusal;
    }
    Json(routes.games.folders(&query.path).await).into_response()
}

/// The newest picture as the app's other live views have theirs: JSON with
/// the bytes in base64, `null` while there is no newer one.
async fn frame(
    State(routes): State<GameRoutes>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    capabilities: Option<Extension<WebUiV2Capabilities>>,
    Path(game): Path<String>,
    Query(query): Query<After>,
) -> Response {
    let person = match person(&caller, capabilities) {
        Ok(person) => person,
        Err(refusal) => return *refusal,
    };
    let picture = routes
        .games
        .picture(
            &person.user_id,
            &game,
            query.client.as_deref(),
            query.after,
            query.wait(),
        )
        .await;
    let frame = picture.map(|p| {
        json!({
            "seq": p.seq, "width": p.width, "height": p.height, "mimeType": p.mime_type,
            "data": base64::engine::general_purpose::STANDARD.encode(p.bytes.as_slice()),
        })
    });
    Json(json!({"ok": true, "frame": frame})).into_response()
}

async fn file(
    State(routes): State<GameRoutes>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    capabilities: Option<Extension<WebUiV2Capabilities>>,
    Path(game): Path<String>,
    Query(query): Query<After>,
) -> Response {
    let person = match person(&caller, capabilities) {
        Ok(person) => person,
        Err(refusal) => return *refusal,
    };
    match routes.games.file(&person.user_id, &game, &query.path).await {
        Some((mime, bytes)) => (
            [
                (header::CONTENT_TYPE, mime),
                // A drawing in SVG may hold a script: it is shown, never opened.
                (header::CONTENT_DISPOSITION, "attachment".to_string()),
            ],
            bytes,
        )
            .into_response(),
        None => refused(
            StatusCode::NOT_FOUND,
            "not_found",
            "No such picture or sound in the game's folder.",
        ),
    }
}

/// The page of a game may read the answer: it holds only what that game's own
/// key opened.
fn for_the_page(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    response
}

/// A game on this computer, and on no other. A proxy that runs here has a peer
/// address of here as well: the tailnet's leaves its mark, any other names whom
/// it speaks for, and a game speaks for nobody.
struct FromHere;

impl<S: Send + Sync> FromRequestParts<S> for FromHere {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Response> {
        let near = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .is_some_and(|ConnectInfo(peer)| peer.ip().to_canonical().is_loopback());
        let for_another = came_through_the_tailnet(&parts.extensions)
            || ["forwarded", "x-forwarded-for", "x-real-ip"]
                .iter()
                .any(|name| parts.headers.contains_key(*name));
        if near && !for_another {
            Ok(Self)
        } else {
            Err(refused(
                StatusCode::FORBIDDEN,
                "not_here",
                "Games link from this computer only.",
            ))
        }
    }
}

fn link_refusal(error: GameLinkError) -> Response {
    let (status, code) = match error {
        // Gone for good: the plugin stops asking.
        GameLinkError::UnknownKey => (StatusCode::GONE, "unknown_key"),
        GameLinkError::Malformed => (StatusCode::BAD_REQUEST, "malformed"),
    };
    refused(status, code, "This launch is not linked.")
}

async fn link(State(routes): State<GameRoutes>, _: FromHere, body: Bytes) -> Response {
    let answer = match serde_json::from_slice::<Value>(&body) {
        Ok(message) => match routes.games.link(message).await {
            Ok(document) => Json(document).into_response(),
            Err(error) => link_refusal(error),
        },
        Err(error) => {
            tracing::debug!(%error, "a game sent something that is no JSON");
            link_refusal(GameLinkError::Malformed)
        }
    };
    for_the_page(answer)
}

async fn link_frame(State(routes): State<GameRoutes>, _: FromHere, body: Bytes) -> Response {
    // The header is one short line before the picture.
    let head = body.iter().take(1_024).position(|b| *b == b'\n');
    let header = head.and_then(|end| {
        let line = &body[..end]; // safety: bytes, and `end` is a place in them
        serde_json::from_slice::<Value>(line)
            .ok() // silent-ok: told to the game as malformed just below
            .map(|header| (header, end + 1))
    });
    let answer = match header {
        Some((header, from)) => match routes
            .games
            .link_picture(header, body[from..].to_vec())
            .await
        {
            Ok(()) => StatusCode::NO_CONTENT.into_response(),
            Err(error) => link_refusal(error),
        },
        None => link_refusal(GameLinkError::Malformed),
    };
    for_the_page(answer)
}
