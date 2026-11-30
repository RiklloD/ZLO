//! The public IronHub agent-link registration route: `POST
//! /api/ironhub/register`, signature-authenticated by the link service.
//!
//! Operator owns the route and its ingress policy; `ironclaw_host_ingress`
//! owns the mount carrier; composition only decides whether a link service
//! exists and hands it here (`RebornRuntime::ironhub_register_route_mount`).

use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use ironclaw_host_api::ingress::{
    AllowedEffectPath, AuditTraceClass, BodyLimitPolicy, CorsPolicy, IngressAuthPolicy,
    IngressAuthScheme, IngressPolicy, IngressPolicyParts, IngressRouteDescriptor,
    IngressScopeSource, ListenerClass, RateLimitPolicy, RateLimitScope, StreamingMode,
    WebSocketOriginPolicy,
};
use ironclaw_host_api::{action::NetworkMethod, error::HostApiError, host_port::HostPortId};
use ironclaw_host_ingress::PublicRouteMount;
use ironclaw_product_contracts::ironhub::{
    IronhubLinkError, IronhubLinkService, IronhubRegisterRequest,
};

pub const IRONHUB_REGISTER_PATH: &str = "/api/ironhub/register";
const IRONHUB_REGISTER_ROUTE_ID: &str = "ironhub.register";
const IRONHUB_REGISTER_MAX_BODY_BYTES: NonZeroU64 = match NonZeroU64::new(8 * 1024) {
    Some(value) => value,
    // Invariant: 8 KiB is a non-zero literal body limit.
    None => unreachable!(),
};
const IRONHUB_REGISTER_RATE_MAX: NonZeroU32 = match NonZeroU32::new(600) {
    Some(value) => value,
    // Invariant: 600 is a non-zero literal rate limit.
    None => unreachable!(),
};
const IRONHUB_REGISTER_RATE_WINDOW_SECONDS: NonZeroU32 = match NonZeroU32::new(60) {
    Some(value) => value,
    // Invariant: 60 is a non-zero literal rate-limit window.
    None => unreachable!(),
};

#[derive(Clone)]
pub struct IronhubRegisterRouteState {
    link: Arc<dyn IronhubLinkService>,
}

impl IronhubRegisterRouteState {
    pub fn new(link: Arc<dyn IronhubLinkService>) -> Self {
        Self { link }
    }
}

impl std::fmt::Debug for IronhubRegisterRouteState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("IronhubRegisterRouteState").finish()
    }
}

pub fn ironhub_register_route_mount(
    state: IronhubRegisterRouteState,
) -> Result<PublicRouteMount, HostApiError> {
    Ok(PublicRouteMount::new(
        Router::new()
            .route(IRONHUB_REGISTER_PATH, post(ironhub_register_handler))
            .with_state(state),
        vec![ironhub_register_route_descriptor()?],
    ))
}

fn ironhub_register_route_descriptor() -> Result<IngressRouteDescriptor, HostApiError> {
    IngressRouteDescriptor::new(
        IRONHUB_REGISTER_ROUTE_ID,
        NetworkMethod::Post,
        IRONHUB_REGISTER_PATH,
        ironhub_register_policy()?,
    )
}

fn ironhub_register_policy() -> Result<IngressPolicy, HostApiError> {
    IngressPolicy::new(IngressPolicyParts {
        listener_class: ListenerClass::PublicWebhook,
        auth: IngressAuthPolicy::Required {
            schemes: vec![IngressAuthScheme::WebhookSignature],
        },
        scope_source: IngressScopeSource::HostResolved,
        body_limit: BodyLimitPolicy::Limited {
            max_bytes: IRONHUB_REGISTER_MAX_BODY_BYTES,
        },
        rate_limit: RateLimitPolicy::Limited {
            scope: RateLimitScope::Global,
            max_requests: IRONHUB_REGISTER_RATE_MAX,
            window_seconds: IRONHUB_REGISTER_RATE_WINDOW_SECONDS,
        },
        cors: CorsPolicy::NotApplicable,
        websocket_origin: WebSocketOriginPolicy::NotApplicable,
        streaming: StreamingMode::None,
        audit: AuditTraceClass::PublicCallback,
        effect_path: AllowedEffectPath::HostPort {
            id: HostPortId::new("host.ironhub.agent_link")?,
        },
    })
}

async fn ironhub_register_handler(
    State(state): State<IronhubRegisterRouteState>,
    body: Bytes,
) -> Response {
    let request: IronhubRegisterRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    match state.link.register(request).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(error) => ironhub_link_status(error).into_response(),
    }
}

fn ironhub_link_status(error: IronhubLinkError) -> StatusCode {
    match error {
        IronhubLinkError::InvalidSignature
        | IronhubLinkError::StaleTimestamp
        | IronhubLinkError::Replay => StatusCode::FORBIDDEN,
        IronhubLinkError::InvalidInput { .. } => StatusCode::BAD_REQUEST,
        IronhubLinkError::Install { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        IronhubLinkError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StubLink {
        unavailable: bool,
    }

    #[async_trait::async_trait]
    impl IronhubLinkService for StubLink {
        async fn register(&self, _request: IronhubRegisterRequest) -> Result<(), IronhubLinkError> {
            if self.unavailable {
                Err(IronhubLinkError::Unavailable)
            } else {
                Ok(())
            }
        }

        async fn deliver_install(
            &self,
            _caller: ironclaw_product_contracts::surface::ProductSurfaceCaller,
            _request: ironclaw_product_contracts::ironhub::IronhubInstallDeliveryRequest,
        ) -> Result<
            ironclaw_product_contracts::ironhub::IronhubInstallDeliveryResult,
            IronhubLinkError,
        > {
            unreachable!("register route never delivers installs")
        }
    }

    fn state() -> IronhubRegisterRouteState {
        IronhubRegisterRouteState::new(Arc::new(StubLink { unavailable: false }))
    }

    #[tokio::test]
    async fn register_route_builds_strict_policy_and_handles_valid_and_invalid_json() {
        let state = state();
        assert_eq!(format!("{state:?}"), "IronhubRegisterRouteState");
        let mount = ironhub_register_route_mount(state.clone()).expect("route mount");
        assert_eq!(mount.descriptors.len(), 1);
        assert_eq!(
            mount.descriptors[0].route_pattern().as_str(),
            IRONHUB_REGISTER_PATH
        );

        let invalid =
            ironhub_register_handler(State(state.clone()), Bytes::from_static(b"{")).await;
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);

        let valid = serde_json::to_vec(&IronhubRegisterRequest {
            uid: "user".to_string(),
            aid: "agent".to_string(),
            ts: 1,
            nonce: "nonce".to_string(),
            sig: "signature".to_string(),
        })
        .expect("request JSON");
        let response = ironhub_register_handler(State(state), Bytes::from(valid)).await;
        assert_eq!(response.status(), StatusCode::OK);

        let unavailable = IronhubRegisterRouteState::new(Arc::new(StubLink { unavailable: true }));
        let valid = serde_json::to_vec(&IronhubRegisterRequest {
            uid: "user".to_string(),
            aid: "agent".to_string(),
            ts: 1,
            nonce: "nonce".to_string(),
            sig: "signature".to_string(),
        })
        .expect("request JSON");
        let response = ironhub_register_handler(State(unavailable), Bytes::from(valid)).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn link_errors_map_to_public_statuses_without_details() {
        for error in [
            IronhubLinkError::InvalidSignature,
            IronhubLinkError::StaleTimestamp,
            IronhubLinkError::Replay,
        ] {
            assert_eq!(ironhub_link_status(error), StatusCode::FORBIDDEN);
        }
        assert_eq!(
            ironhub_link_status(IronhubLinkError::InvalidInput {
                reason: "private".to_string(),
            }),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            ironhub_link_status(IronhubLinkError::Install {
                reason: "private".to_string(),
            }),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            ironhub_link_status(IronhubLinkError::Unavailable),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
}
