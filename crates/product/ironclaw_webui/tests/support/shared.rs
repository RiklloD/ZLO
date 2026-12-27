//! Fixtures several test files of this crate share.
#![allow(dead_code)] // each test binary uses its own subset

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, header};
use chrono::Duration as ChronoDuration;
use ironclaw_host_api::ids::{TenantId, UserId};
use ironclaw_webui::{
    EmailUserDirectory, OAuthProvider, OAuthRouterConfig, OAuthUserProfile,
    SignedTokenSessionStore, WebuiAuthentication, WebuiAuthenticator, signed_session_store,
    webui_v2_auth_router,
};
use secrecy::SecretString;
use serde_json::Value;
use std::net::SocketAddr;
use std::sync::Arc;

pub(crate) const MEMBER: &str = "member-token-0123456789";

pub(crate) const OPERATOR: &str = "operator-token-0123456789";

pub(crate) struct TwoBearers;

#[async_trait]
impl WebuiAuthenticator for TwoBearers {
    async fn authenticate(&self, token: &str) -> Option<WebuiAuthentication> {
        match token {
            OPERATOR => Some(WebuiAuthentication::operator(
                UserId::new("operator").expect("user"),
            )),
            MEMBER => Some(WebuiAuthentication::user(
                UserId::new("member").expect("user"),
            )),
            _ => None,
        }
    }

    fn mounts_operator_webui_config_routes(&self) -> bool {
        true
    }
}

pub(crate) fn alice_profile() -> OAuthUserProfile {
    OAuthUserProfile {
        provider_user_id: "google-sub-123".to_string(),
        email: Some("alice@example.com".to_string()),
        email_verified: true,
        verified_emails: vec!["alice@example.com".to_string()],
        display_name: Some("Alice".to_string()),
    }
}

pub(crate) fn build_router(
    providers: Vec<Arc<dyn OAuthProvider>>,
    session_store: Arc<SignedTokenSessionStore>,
) -> axum::Router {
    let config = OAuthRouterConfig::new(
        tenant(),
        session_store,
        Arc::new(EmailUserDirectory),
        providers,
        "https://gateway.example",
    )
    .with_session_lifetime(ChronoDuration::hours(1));
    webui_v2_auth_router(config).router
}

pub(crate) fn request(
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let mut request = builder.body(body).expect("request");
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 4000))));
    request
}

pub(crate) fn session_store() -> Arc<SignedTokenSessionStore> {
    signed_session_store(
        &SecretString::from("operator-secret".to_string()),
        &tenant(),
    )
}

pub(crate) fn state_from_location(location: &str) -> String {
    let query = location.split_once('?').expect("query").1;
    for pair in query.split('&') {
        if let Some(value) = pair.strip_prefix("state=") {
            return urlencoding::decode(value).expect("urldecode").into_owned();
        }
    }
    panic!("no state in {location}");
}

pub(crate) fn tenant() -> TenantId {
    TenantId::new("tenant-a").expect("tenant")
}

pub(crate) fn ticket_from_landing(landing: &str) -> String {
    let query = landing.split_once('?').expect("query").1;
    let query = query.split_once('#').map(|(q, _)| q).unwrap_or(query);
    for pair in query.split('&') {
        if let Some(value) = pair.strip_prefix("login_ticket=") {
            return urlencoding::decode(value).expect("decode").into_owned();
        }
    }
    panic!("no login_ticket in {landing}");
}

/// Helper: tag a request with `ConnectInfo` so the descriptor-
/// driven PerIp rate-limit middleware can resolve a peer address.
/// In production, host composition injects this through
/// `into_make_service_with_connect_info`; the `oneshot` harness
/// has to do it explicitly.
pub(crate) fn with_peer(mut req: Request<Body>) -> Request<Body> {
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1234))));
    req
}
