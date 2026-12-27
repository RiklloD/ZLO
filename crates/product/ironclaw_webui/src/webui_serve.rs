//! HTTP gateway composition for the Reborn WebChat v2 native surface.
//!
//! The `ironclaw_webui_v2` crate ships handlers that dispatch through
//! `ProductSurface` but is deliberately unaware of bearer tokens,
//! OIDC, CORS, body limits, and static security headers. This module is
//! WebUI ingress' home for that work: it exposes [`webui_v2_app`], the
//! fully-composed axum [`Router`] (auth + rate limit + CORS + body
//! limit + security headers + v2 route surface). Tests drive it
//! through `tower::ServiceExt::oneshot`; the standalone
//! `ironclaw-reborn serve` subcommand consumes the same `Router` and owns
//! the listener lifecycle on the host side.
//!
//! ### Why this module stops at Router assembly
//!
//! The product/API boundary enforced by
//! `reborn_product_api_crates_do_not_bind_http_ingress` means lower product
//! crates may expose `Router` / `IngressRouteDescriptor`, but not bind
//! listeners. `ironclaw_webui` is the host ingress crate: this module assembles
//! the router, while `lib.rs` owns the optional serve-loop helper.
//!
//! The composition is intentionally Reborn-owned and does **not** share
//! middleware with the v1 gateway under `/src/channels/web/`. Path A in
//! `docs/internal/reborn/how-to-port-channel-to-reborn.md` requires native
//! surfaces to keep host auth host-owned and route/body/CORS security
//! in gateway-owned code; the Reborn binary owns this stack itself.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::webui_v2::{
    DEFAULT_SSE_MAX_CONCURRENT_PER_CALLER, StaticRouterConfig, StaticRouterConfigError,
    WebUiV2Capabilities, WebUiV2RouteOptions, WebUiV2State,
    is_webui_v2_operator_webui_config_route_id, static_router_with_config,
    webui_v2_router_with_options,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderName, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use ironclaw_host_api::ids::{AgentId, ProjectId, TenantId, UserId};
use ironclaw_host_api::ingress::IngressRouteDescriptor;
use ironclaw_host_ingress::{
    ProtectedRouteMount, PublicRouteDrains, PublicRouteMount, SplitRouteMount,
};
use ironclaw_product_contracts::environment_access::DeviceId;
use ironclaw_product_contracts::product_wire::RebornOperatorStatusResponse;
use ironclaw_product_contracts::surface::ProductSurface;
use parking_lot::RwLock;
use rand::RngExt as _;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::cors::{AllowHeaders, CorsLayer};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::webui_body_limit::{build_body_limit_state, enforce_body_limit};
use crate::webui_operator_auth::{
    OperatorWebuiConfigRouteState, build_operator_webui_config_route_state,
};
use crate::webui_rate_limit::{build_rate_limit_state, enforce_rate_limit};
use ironclaw_host_api::product_adapter::auth::{
    HostProtocolAuthenticator, mark_bearer_token_verified_for_tenant,
};
use ironclaw_product_contracts::surface::ProductSurfaceCaller;
use serde::Serialize;

/// TTL for a minted SSE ticket. Short enough that a leaked URL is useless
/// after 30 seconds; long enough for the browser to connect.
const SSE_TICKET_TTL: Duration = Duration::from_secs(30);

/// Maximum number of live SSE tickets held in memory. When the cap is
/// reached, expired tickets are swept first; if still full, the oldest
/// ticket is evicted.
const MAX_SSE_TICKETS: usize = 4096;

/// A minted SSE ticket bound to an authenticated user.
#[derive(Debug, Clone)]
struct SseTicket {
    user_id: UserId,
    capabilities: WebUiV2Capabilities,
    device_id: Option<DeviceId>,
    device_grant: Option<ironclaw_product_contracts::environment_access::DeviceGrant>,
    expires_at: SystemTime,
}

/// Bounded in-memory store for short-lived, single-use SSE tickets.
///
/// Tickets are minted by an authenticated `POST /api/webchat/v2/sse-ticket`
/// call and consumed exactly once by the SSE stream endpoint via `?ticket=`.
/// This keeps the long-lived bearer token out of browser URLs and logs.
#[derive(Clone)]
pub struct SseTicketStore {
    tickets: Arc<RwLock<HashMap<String, SseTicket>>>,
}

impl Default for SseTicketStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SseTicketStore {
    pub fn new() -> Self {
        Self {
            tickets: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Mint a new single-use ticket for the authenticated caller.
    pub fn mint(&self, auth: &WebuiAuthentication) -> String {
        let mut bytes = [0u8; 32];
        rand::rng().fill(&mut bytes);
        let ticket = hex::encode(bytes);
        let expires_at = SystemTime::now() + SSE_TICKET_TTL;
        let entry = SseTicket {
            user_id: auth.user_id.clone(),
            capabilities: auth.capabilities,
            device_id: auth.device_id.clone(),
            device_grant: auth.device_grant.clone(),
            expires_at,
        };
        let mut guard = self.tickets.write();
        let now = SystemTime::now();
        // Sweep expired entries before enforcing the cap.
        if guard.len() >= MAX_SSE_TICKETS {
            guard.retain(|_, t| t.expires_at > now);
            // Still at cap with all-live entries: evict the one expiring soonest.
            if guard.len() >= MAX_SSE_TICKETS
                && let Some(oldest) = guard
                    .iter()
                    .min_by_key(|(_, t)| t.expires_at)
                    .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest);
            }
        }
        guard.insert(ticket.clone(), entry);
        ticket
    }

    /// Consume a ticket exactly once. Returns the bound authentication on
    /// success; `None` for unknown, expired, or already-used tickets.
    pub fn consume(&self, ticket: &str) -> Option<WebuiAuthentication> {
        let mut guard = self.tickets.write();
        let now = SystemTime::now();
        // Single-use: always remove on lookup attempt.
        let entry = guard.remove(ticket)?;
        if entry.expires_at <= now {
            return None;
        }
        let mut auth = WebuiAuthentication::new(entry.user_id, entry.capabilities);
        if let Some(device_id) = entry.device_id {
            auth = auth.with_device(device_id);
        }
        if let Some(grant) = entry.device_grant {
            auth = auth.with_device_grant(grant);
        }
        Some(auth)
    }
}

/// Default per-request body limit (14 MiB) — sized to cover ~10 MiB of
/// decoded attachments plus base64/JSON overhead. Mirrors the existing
/// gateway-owned limit used by host-owned surfaces today.
pub(crate) const DEFAULT_WEBUI_MAX_BODY_BYTES: usize = 14 * 1024 * 1024;

/// Default Content-Security-Policy applied to WebChat v2 responses.
/// `default-src 'self'`, `object-src 'none'`, `frame-ancestors 'none'`
/// — locked down because the v2 surface is API-only and never serves
/// untrusted HTML. The CLI can override per-deployment if it ever
/// fronts an HTML SPA on the same listener.
pub(crate) const DEFAULT_WEBUI_CSP: &str =
    "default-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'self'";

const REBORN_HEALTH_PATH: &str = "/api/health";

/// Authentication contract the Reborn binary supplies. The composition
/// layer is intentionally agnostic about WHERE bearer tokens come from
/// — env vars, the host's `SecretStorePort`, OIDC JWTs verified by the
/// caller — so the same `webui_v2_app` works for the CLI binary and
/// for any future ingress fronting the same routes.
///
/// Implementations return `Some(UserId)` on success and `None` to
/// reject. Concrete failure reasons stay inside the implementation
/// (the gateway emits a generic 401), per the
/// `docs/internal/reborn/how-to-port-channel-to-reborn.md` Path A guidance that
/// auth evidence is host-owned and never leaks to clients.
#[async_trait::async_trait]
pub trait WebuiAuthenticator: Send + Sync + 'static {
    /// Authenticate a bearer and return the caller identity plus capabilities
    /// that apply to this exact token.
    async fn authenticate(&self, token: &str) -> Option<WebuiAuthentication>;

    /// [`Self::authenticate`], but telling a rejected bearer apart from one
    /// that could not be checked because a store was unreachable. The gateway
    /// calls this one: a rejection is a 401, which signs the browser out, an
    /// outage a retryable 503. An authenticator that wraps another must
    /// forward this method too, or the outage reads as a rejection.
    async fn try_authenticate(
        &self,
        token: &str,
    ) -> Result<Option<WebuiAuthentication>, WebuiAuthUnavailable> {
        Ok(self.authenticate(token).await)
    }

    /// Whether bearer tokens accepted by this authenticator represent a
    /// single trusted operator. Operator-wide WebUI config routes mutate
    /// shared host configuration such as provider catalogs, secrets, active
    /// models), so host composition only mounts them
    /// for authenticators that explicitly opt in.
    fn mounts_operator_webui_config_routes(&self) -> bool {
        #[allow(deprecated)]
        self.allows_operator_webui_config()
    }

    #[deprecated(
        since = "0.1.0",
        note = "Use `mounts_operator_webui_config_routes`; this asks about route availability, not per-token capability."
    )]
    fn allows_operator_webui_config(&self) -> bool {
        #[allow(deprecated)]
        self.allows_operator_llm_config()
    }

    #[deprecated(
        since = "0.1.0",
        note = "Use `mounts_operator_webui_config_routes`; this asks about route availability, not per-token capability."
    )]
    fn allows_operator_llm_config(&self) -> bool {
        false
    }
}

/// A bearer could not be checked. Carries no cause: the authenticator that
/// returns it has logged one, and nothing about it may reach the client.
#[derive(Debug, thiserror::Error)]
#[error("authentication is temporarily unavailable")]
pub struct WebuiAuthUnavailable;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebuiAuthentication {
    pub user_id: UserId,
    pub capabilities: WebUiV2Capabilities,
    /// The paired device whose `icd_` token authenticated the request, kept
    /// for audit and for `GET /api/auth/devices`' `current` flag. `None` for
    /// every other bearer kind.
    pub device_id: Option<DeviceId>,
    /// What that device may do (scopes, peer-link access). `None` for every
    /// other bearer kind, which keeps full access.
    pub device_grant: Option<ironclaw_product_contracts::environment_access::DeviceGrant>,
}

impl WebuiAuthentication {
    pub fn new(user_id: UserId, capabilities: WebUiV2Capabilities) -> Self {
        Self {
            user_id,
            capabilities,
            device_id: None,
            device_grant: None,
        }
    }

    /// Record the paired device and what it may do.
    pub fn with_device_grant(
        mut self,
        grant: ironclaw_product_contracts::environment_access::DeviceGrant,
    ) -> Self {
        self.device_id = Some(grant.device_id.clone());
        self.device_grant = Some(grant);
        self
    }

    pub fn user(user_id: UserId) -> Self {
        Self::new(user_id, WebUiV2Capabilities::default())
    }

    pub fn operator(user_id: UserId) -> Self {
        Self::new(
            user_id,
            WebUiV2Capabilities {
                operator_webui_config: true,
            },
        )
    }
}

/// Deployment gate for the Reborn Projects WebUI surface. Read once here
/// (host-owned config — per the composition crate guardrails, env reads
/// live in composition and feed builders, not in route handlers) and
/// delivered to the browser via the `/session` `features.reborn_projects`
/// field. Hidden by default while the surface is still being finished.
fn reborn_projects_enabled() -> bool {
    std::env::var("IRONCLAW_REBORN_PROJECTS")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false)
}

/// Deployment gate for QA-only scrubbed regression artifact exports.
/// Read once at composition and default off so production users never receive
/// the browser affordance or mounted HTTP routes without an operator opt-in.
fn regression_artifact_export_enabled() -> bool {
    std::env::var("IRONCLAW_REBORN_REGRESSION_ARTIFACT_EXPORT")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false)
}

/// Read once at composition and default off. Independent of the QA-only
/// regression-export gate: admin cross-user thread scraping is a different
/// privilege class and must not ride that caller-owned flag (a deployment
/// enabling QA self-export would otherwise silently mount tenant-wide admin
/// transcript access).
fn admin_thread_scrape_enabled() -> bool {
    std::env::var("IRONCLAW_REBORN_ADMIN_THREAD_SCRAPE")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false)
}

/// Host-installation composition the Reborn HTTP gateway needs in addition to
/// the product surface it serves over.
///
/// Fields are `pub(crate)` so the public surface is the typed builder
/// methods only. This routes every host through `new` /
/// `parse_allowed_origins` / `with_*`, which fail-closed on invalid
/// input (empty token, malformed origin, bad CSP). The fail-closed
/// defaults — empty allow-origin list, locked-down CSP, 14 MiB outer
/// body cap — apply unless an explicit builder override changes them.
///
/// Read access is intentionally not re-exposed: host binaries should
/// keep their own config sources of truth (`[webui]` TOML, env vars)
/// and feed builders, not round-trip through this struct.
#[derive(Clone)]
pub struct WebuiServeConfig {
    /// Host installation tenant id. Stamped onto every
    /// [`ProductSurfaceCaller`]; the browser body cannot influence
    /// it. Matches the trusted host config rule documented in
    /// `crates/product/ironclaw_assistant/AGENTS.md`.
    pub(crate) tenant_id: TenantId,
    /// Bearer-token verifier supplied by host composition.
    pub(crate) authenticator: Arc<dyn WebuiAuthenticator>,
    /// Outer per-request body cap applied as defense in depth for
    /// paths that don't match any v2 descriptor (e.g. axum's 404
    /// fallback). v2 routes are additionally enforced against the
    /// per-route [`BodyLimitPolicy`](ironclaw_host_api::ingress::BodyLimitPolicy)
    /// declared in `crate::webui_v2::webui_v2_routes()`; that
    /// descriptor cap is always strictly tighter than this global
    /// fallback. Defaults to [`DEFAULT_WEBUI_MAX_BODY_BYTES`].
    pub(crate) max_body_bytes: usize,
    /// CORS allow-origin list. Empty means "no cross-origin requests
    /// accepted at all" — explicitly fail-closed; pre-flight checks
    /// against an empty list never echo the attacker-supplied origin.
    pub(crate) allowed_origins: Vec<HeaderValue>,
    /// Content-Security-Policy header value. Defaults to
    /// [`DEFAULT_WEBUI_CSP`] if `None`.
    pub(crate) csp_header: Option<HeaderValue>,
    /// The extension id of the deployment's authenticated-session channel —
    /// the value the SPA plugs into the generic session-inbound route
    /// (`/api/webchat/v2/channels/{extension_id}/messages`). Server-derived
    /// from the deployment channel registry; the frontend never carries a
    /// channel name of its own.
    pub(crate) session_channel_extension_id: Option<String>,
    /// Whether `/fs/*` workspace list/stat/read handlers must confine reads to
    /// the caller's own subtree (`tenants/{tenant}/users/{user}`) instead of
    /// the shared `/projects/workspace` root, and the `/session` feature flag
    /// advertises the same mode to the browser. Hosted profiles enable this so
    /// one user cannot list another user's workspace artifacts; local/operator
    /// profiles keep it off so single-user workspaces stay visible. The flag
    /// controls filesystem-handler path selection, not only UI display.
    pub(crate) workspace_requires_scoped_projection: bool,
    /// Trusted default agent id stamped onto every
    /// [`ProductSurfaceCaller`]. The browser body cannot influence
    /// this — it comes from host installation config / runtime
    /// identity. Required because the downstream `ProductSurface`
    /// facade builds `ThreadScope` from `caller.agent_id` for every
    /// v2 mutation and read, and a `None` agent_id collapses to a
    /// `400 InvalidRequest` before the handler reaches the workflow.
    pub(crate) default_agent_id: Option<AgentId>,
    /// Trusted default project id stamped onto every
    /// [`ProductSurfaceCaller`]. Optional at the type level
    /// because the v2 facade allows projectless scopes for some
    /// flows; supply it when the host installation has a single
    /// canonical project.
    pub(crate) default_project_id: Option<ProjectId>,
    /// Host-supplied public (unauthenticated) route mounts merged
    /// into the composed app outside the bearer auth layer. Used
    /// by `ironclaw_webui::webui_v2_auth_router`
    /// to mount the WebChat v2 OAuth login surface and by protocol
    /// webhooks such as a channel vendor's events API. Both the `Router` and the
    /// `Vec<IngressRouteDescriptor>` are required so the descriptor-driven
    /// per-route rate-limit and body-limit middlewares apply to these routes
    /// just like they do to the v2 facade and the product-auth callback —
    /// no side door. Defaults to an empty list.
    pub(crate) public_mounts: Vec<PublicRouteMount>,
    /// Host-supplied protected route mounts merged into the composed app
    /// inside the bearer auth layer. These receive the same authenticated
    /// caller extensions and descriptor-driven policy enforcement as WebUI v2.
    pub(crate) protected_mounts: Vec<ProtectedRouteMount>,
    /// Host-supplied split route mounts merged as protected + public route
    /// fragments with one shared descriptor inventory. Product-auth is the
    /// current production user.
    pub(crate) split_mounts: Vec<SplitRouteMount>,
    /// The host's composed readiness snapshot, served (redacted to its stable
    /// vocabulary) on the public `/api/ready` probe. `None` makes the probe
    /// answer `503 not_configured` rather than guessing.
    pub(crate) readiness: Option<RebornOperatorStatusResponse>,
}

pub struct WebuiV2App {
    router: Router,
    public_route_drains: PublicRouteDrains,
}

impl WebuiV2App {
    pub fn into_parts(self) -> (Router, PublicRouteDrains) {
        (self.router, self.public_route_drains)
    }
}

impl WebuiServeConfig {
    /// Build a config with the body limit / CSP defaults applied and
    /// the supplied tenant, authenticator, and origin list.
    pub fn new(
        tenant_id: TenantId,
        authenticator: Arc<dyn WebuiAuthenticator>,
        allowed_origins: Vec<HeaderValue>,
    ) -> Self {
        Self {
            tenant_id,
            authenticator,
            max_body_bytes: DEFAULT_WEBUI_MAX_BODY_BYTES,
            allowed_origins,
            csp_header: None,
            // Composition supplies the exactly-one manifest-declared
            // authenticated-session channel. No implicit product identity is
            // invented when the deployment declares none or several.
            session_channel_extension_id: None,
            workspace_requires_scoped_projection: false,
            default_agent_id: None,
            default_project_id: None,
            public_mounts: Vec::new(),
            protected_mounts: Vec::new(),
            split_mounts: Vec::new(),
            readiness: None,
        }
    }

    /// Supply the composed readiness snapshot the public `/api/ready` probe
    /// reports: `200` when its roll-up is `ready`, `503` otherwise.
    pub fn with_readiness(mut self, readiness: RebornOperatorStatusResponse) -> Self {
        self.readiness = Some(readiness);
        self
    }

    /// Attach a host-supplied public sub-router PLUS its route
    /// descriptors. The router is merged into the composed app
    /// outside the bearer auth layer; the descriptors fold into
    /// the same per-route rate-limit / body-limit middlewares the
    /// v2 facade and the product-auth callback already use, so
    /// the public surface rides on the canonical policy stack —
    /// no descriptor-less side door. Multiple public mounts are
    /// allowed so OAuth/login routes and protocol webhooks can coexist
    /// on the same Reborn listener.
    ///
    /// Today this is the seam
    /// `ironclaw_webui::webui_v2_auth_router` plugs
    /// into; future host-owned public surfaces can reuse the same
    /// hook by returning a [`PublicRouteMount`].
    ///
    /// **Do NOT pass a v1 gateway router through this hook.** v1's
    /// `/auth/*` handlers in `src/channels/web/handlers/auth.rs`
    /// share path names with the v2-native router from
    /// `webui_v2_auth_router` (`/auth/providers`,
    /// `/auth/login/{p}`, `/auth/callback/{p}`, `/auth/logout`) by
    /// design — they implement the same protocol on two
    /// independent listeners. Merging the v1 router here would
    /// conflict with the v2-native router and, more importantly,
    /// would route v1 traffic into the v2 host-owned signed session store
    /// it never had access to. The v2 listener is exclusively for
    /// `webui_v2_auth_router` (and any future host-native public
    /// surface that follows the same boundary rules).
    pub fn with_public_route_mount(mut self, mount: PublicRouteMount) -> Self {
        self.public_mounts.push(mount);
        self
    }

    /// Attach a host-supplied protected sub-router PLUS its route
    /// descriptors. The router is merged into the same bearer-auth layer
    /// as WebUI v2, so it receives host-stamped caller extensions and
    /// descriptor-driven rate/body-limit enforcement.
    pub fn with_protected_route_mount(mut self, mount: ProtectedRouteMount) -> Self {
        self.protected_mounts.push(mount);
        self
    }

    /// Attach a host-supplied split route mount. The protected half is merged
    /// inside bearer auth, the public half outside bearer auth, and the shared
    /// descriptors feed the same gateway policy derivation as every other mount.
    pub fn with_split_route_mount(mut self, mount: SplitRouteMount) -> Self {
        self.split_mounts.push(mount);
        self
    }

    /// Require the WebUI workspace browser to show only caller-scoped
    /// workspace projections. Local development should leave this disabled so
    /// raw single-user `/workspace` roots remain visible.
    pub fn with_workspace_requires_scoped_projection(mut self, enabled: bool) -> Self {
        self.workspace_requires_scoped_projection = enabled;
        self
    }

    /// Set the trusted host-installation default `AgentId`. Stamped
    /// onto every authenticated caller; required for the v2 facade to
    /// build `ThreadScope` on mutations and reads.
    pub fn with_default_agent_id(mut self, agent_id: AgentId) -> Self {
        self.default_agent_id = Some(agent_id);
        self
    }

    /// Set the trusted host-installation default `ProjectId`. Optional
    /// — supply when the host installation has a canonical project.
    pub fn with_default_project_id(mut self, project_id: ProjectId) -> Self {
        self.default_project_id = Some(project_id);
        self
    }

    /// Parse a list of allow-origin strings (typically read from
    /// operator config TOML) into the typed `HeaderValue` vector.
    /// Lets host binaries construct [`WebuiServeConfig`] without
    /// pulling axum / http as a direct workspace dependency.
    /// Advertise the deployment's authenticated-session channel to the SPA
    /// (surfaced on `GET /session`). `None` disables session sends in the
    /// browser — fail closed rather than guessing a channel.
    pub fn with_session_channel_extension_id(mut self, extension_id: String) -> Self {
        self.session_channel_extension_id = Some(extension_id);
        self
    }

    pub fn parse_allowed_origins(
        origins: &[String],
    ) -> Result<Vec<HeaderValue>, WebuiServeConfigError> {
        origins
            .iter()
            .map(|raw| {
                HeaderValue::from_str(raw).map_err(|err| {
                    WebuiServeConfigError::InvalidAllowedOrigin {
                        origin: raw.clone(),
                        reason: err.to_string(),
                    }
                })
            })
            .collect()
    }

    /// Override [`Self::max_body_bytes`] in a builder-style.
    pub fn with_max_body_bytes(mut self, bytes: usize) -> Self {
        self.max_body_bytes = bytes;
        self
    }

    /// Override [`Self::csp_header`] in a builder-style. The supplied
    /// string is parsed into a `HeaderValue`; invalid values surface
    /// as [`WebuiServeConfigError::InvalidCspHeader`].
    pub fn with_csp_header_str(mut self, csp: &str) -> Result<Self, WebuiServeConfigError> {
        let value =
            HeaderValue::from_str(csp).map_err(|err| WebuiServeConfigError::InvalidCspHeader {
                reason: err.to_string(),
            })?;
        self.csp_header = Some(value);
        Ok(self)
    }
}

/// Errors surfaced by [`WebuiServeConfig`]'s string-based helpers.
#[derive(Debug, thiserror::Error)]
pub enum WebuiServeConfigError {
    #[error("CORS allow-origin entry `{origin}` is not a valid HTTP header value: {reason}")]
    InvalidAllowedOrigin { origin: String, reason: String },
    #[error("CSP header is not a valid HTTP header value: {reason}")]
    InvalidCspHeader { reason: String },
}

/// Errors raised while composing the WebChat v2 gateway `Router`.
///
/// No I/O variant: this crate sits in the Reborn product/API boundary
/// and never binds a listener or drives the axum serve loop. Host
/// composition owns the I/O lifecycle and surfaces its own errors
/// there.
#[derive(Debug, thiserror::Error)]
pub enum WebuiServeError {
    #[error("invalid CSP header value: {0}")]
    InvalidCspHeader(String),
    #[error("rate-limit composition failed: {0}")]
    RateLimit(#[from] crate::webui_rate_limit::RateLimitConfigError),
    #[error(
        "route descriptor `{route_id}` must begin with a literal root namespace: `{route_pattern}`"
    )]
    NonLiteralRootNamespace {
        route_id: String,
        route_pattern: String,
    },
    #[error(
        "route descriptor `{route_id}` has noncanonical root namespace `{root_namespace}`: `{route_pattern}`"
    )]
    NonCanonicalRootNamespace {
        route_id: String,
        route_pattern: String,
        root_namespace: String,
    },
    #[error(
        "route descriptor `{route_id}` conflicts with static WebUI root namespace `{root_namespace}`: `{route_pattern}`"
    )]
    StaticRootNamespaceConflict {
        route_id: String,
        route_pattern: String,
        root_namespace: String,
    },
}

fn static_router_config_from_descriptors(
    descriptors: &[IngressRouteDescriptor],
) -> Result<StaticRouterConfig, WebuiServeError> {
    let mut config = StaticRouterConfig::default();
    for descriptor in descriptors {
        let route_pattern = descriptor.route_pattern().as_str();
        let root_namespace = route_pattern
            .strip_prefix('/')
            .and_then(|path| path.split('/').next())
            .filter(|segment| !segment.is_empty())
            .ok_or_else(|| WebuiServeError::NonLiteralRootNamespace {
                route_id: descriptor.route_id().as_str().to_string(),
                route_pattern: route_pattern.to_string(),
            })?;
        config = match config.try_with_additional_reserved_root_namespaces([root_namespace]) {
            Ok(config) => config,
            Err(StaticRouterConfigError::NonCanonicalRootNamespace { namespace }) => {
                return Err(WebuiServeError::NonCanonicalRootNamespace {
                    route_id: descriptor.route_id().as_str().to_string(),
                    route_pattern: route_pattern.to_string(),
                    root_namespace: namespace,
                });
            }
            Err(StaticRouterConfigError::StaticRootNamespaceConflict { namespace }) => {
                return Err(WebuiServeError::StaticRootNamespaceConflict {
                    route_id: descriptor.route_id().as_str().to_string(),
                    route_pattern: route_pattern.to_string(),
                    root_namespace: namespace,
                });
            }
        };
    }

    Ok(config)
}

/// Build the fully-composed Reborn WebChat v2 axum app:
///
/// - panic catch (outer)
/// - static security headers (`X-Content-Type-Options`, `X-Frame-Options`, CSP)
/// - CORS allow-origin list
/// - outer global request body limit (defense in depth for unmatched paths)
/// - per-route body limit, resolved from the
///   WebUI v2 descriptors plus product-auth descriptors when mounted
///   (16 KiB for create_thread/product-auth start, 1 MiB for
///   send_message, 4 KiB for cancel_run / resolve_gate, NoBody for
///   timeline / SSE / product-auth callback)
/// - bearer auth (+ `?token=` on the v2 SSE path) → injects
///   [`ProductSurfaceCaller`]
/// - per-route rate limit, resolved from the
///   WebUI v2 descriptors plus product-auth descriptors when mounted
///   (authenticated WebUI routes are per caller; the public OAuth
///   callback is per peer IP)
/// - WebChat v2 route set from `crate::webui_v2::webui_v2_router`
///
/// The returned [`Router`] is the seam between route/middleware assembly and
/// listener lifecycle: tests drive it via `tower::ServiceExt::oneshot`, while
/// host callers pass it to axum's serve loop from a host-owned listener.
pub fn webui_v2_app(
    product_surface: Arc<dyn ProductSurface>,
    config: WebuiServeConfig,
) -> Result<Router, WebuiServeError> {
    Ok(webui_v2_app_with_lifecycle(product_surface, config)?
        .into_parts()
        .0)
}

pub fn webui_v2_app_with_lifecycle(
    product_surface: Arc<dyn ProductSurface>,
    config: WebuiServeConfig,
) -> Result<WebuiV2App, WebuiServeError> {
    let csp_value = config.csp_header.clone().map(Ok).unwrap_or_else(|| {
        HeaderValue::from_str(DEFAULT_WEBUI_CSP)
            .map_err(|err| WebuiServeError::InvalidCspHeader(err.to_string()))
    })?;

    let cors = CorsLayer::new()
        .allow_origin(config.allowed_origins.clone())
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        .allow_headers(AllowHeaders::list([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
        ]))
        .allow_credentials(true);

    let mount_operator_routes = config.authenticator.mounts_operator_webui_config_routes();
    let mut public_mounts = config.public_mounts;
    // The readiness probe is always mounted, on the descriptor-driven public
    // stack (per-peer rate limit, no body) — unlike `/api/health`, it reads
    // state, so it does not get the platform-probe bypass.
    public_mounts.push(crate::operator_observability::readiness_route_mount(
        config.readiness,
    ));
    let protected_mounts = config.protected_mounts;
    let split_mounts = config.split_mounts;
    let public_route_drains = PublicRouteDrains::new(
        public_mounts
            .iter()
            .filter_map(|mount| mount.drain.clone())
            .collect(),
    );
    let regression_artifact_export_enabled = regression_artifact_export_enabled();
    let admin_thread_scrape_enabled = admin_thread_scrape_enabled();
    let mut descriptors = crate::webui_v2::webui_v2_routes_with_artifact_flags(
        regression_artifact_export_enabled,
        admin_thread_scrape_enabled,
    );
    let mut operator_descriptors: Vec<IngressRouteDescriptor> = descriptors
        .iter()
        .filter(|descriptor| {
            is_webui_v2_operator_webui_config_route_id(descriptor.route_id().as_str())
        })
        .cloned()
        .collect();
    if !mount_operator_routes {
        descriptors.retain(|descriptor| {
            !is_webui_v2_operator_webui_config_route_id(descriptor.route_id().as_str())
        });
        operator_descriptors.clear();
    }
    for mount in &public_mounts {
        descriptors.extend(mount.descriptors.iter().cloned());
    }
    for mount in &protected_mounts {
        descriptors.extend(mount.descriptors.iter().cloned());
    }
    for mount in &split_mounts {
        descriptors.extend(mount.descriptors.iter().cloned());
    }
    let static_router_config = static_router_config_from_descriptors(&descriptors)?;
    let rate_limit_state = build_rate_limit_state(&descriptors)?;
    let body_limit_state = build_body_limit_state(&descriptors);
    let operator_routes = build_operator_webui_config_route_state(&operator_descriptors);
    let auth_state = AuthLayerState {
        tenant_id: config.tenant_id.clone(),
        default_agent_id: config.default_agent_id.clone(),
        default_project_id: config.default_project_id.clone(),
        authenticator: config.authenticator.clone(),
        operator_routes,
        sse_tickets: SseTicketStore::new(),
    };

    // Inner: the v2 route surface, retagged to `Router<()>` so it can
    // merge into the outer stateless router. `webui_v2_router` has
    // already baked its own `WebUiV2State` into every handler.
    let route_options = if mount_operator_routes {
        WebUiV2RouteOptions::all()
    } else {
        WebUiV2RouteOptions::without_operator_routes()
    };
    let v2_state = WebUiV2State::new(product_surface, DEFAULT_SSE_MAX_CONCURRENT_PER_CALLER)
        .with_reborn_projects_enabled(reborn_projects_enabled())
        .with_session_channel_extension_id(config.session_channel_extension_id.clone())
        .with_workspace_requires_scoped_projection(config.workspace_requires_scoped_projection)
        .with_regression_artifact_export_enabled(regression_artifact_export_enabled)
        .with_admin_thread_scrape_enabled(admin_thread_scrape_enabled);
    let v2_inner: Router<()> = webui_v2_router_with_options(v2_state, route_options).with_state(());

    let mut protected_inner = Router::new()
        .merge(v2_inner)
        // POST /api/webchat/v2/sse-ticket — authenticated minting of a
        // short-lived, single-use ticket for the SSE stream endpoint.
        // The auth middleware runs first (via route_layer below) and
        // inserts the authenticated caller + ticket store as extensions.
        .route("/api/webchat/v2/sse-ticket", post(sse_ticket_handler));
    for mount in protected_mounts {
        protected_inner = protected_inner.merge(mount.router);
    }
    let mut public_inner: Option<Router> = None;
    for mount in public_mounts {
        public_inner = Some(match public_inner {
            Some(existing) => existing.merge(mount.router),
            None => mount.router,
        });
    }
    for mount in split_mounts {
        protected_inner = protected_inner.merge(mount.protected);
        public_inner = Some(match public_inner {
            Some(existing) => existing.merge(mount.public),
            None => mount.public,
        });
    }

    // Layer order matters. `route_layer` stacks inside-out from the
    // bottom of the chain up — the LAST `.route_layer(...)` call is
    // the outermost layer and runs FIRST on inbound. That gives:
    //   per-route body limit → auth → rate-limit → handler
    //
    // Body limit runs first so an oversized payload short-circuits
    // before bearer validation. Auth runs before rate-limit so the limiter has a
    // real caller key and an unauthenticated request never burns a
    // rate-limit slot.
    let protected = protected_inner
        .route_layer(middleware::from_fn_with_state(
            rate_limit_state.clone(),
            enforce_rate_limit,
        ))
        .route_layer(middleware::from_fn_with_state(
            auth_state,
            authenticate_request,
        ))
        .route_layer(middleware::from_fn_with_state(
            body_limit_state.clone(),
            enforce_body_limit,
        ));

    let mut app = Router::new().merge(protected);
    if let Some(public_inner) = public_inner {
        let public = public_inner
            .route_layer(middleware::from_fn_with_state(
                rate_limit_state,
                enforce_rate_limit,
            ))
            .route_layer(middleware::from_fn_with_state(
                body_limit_state,
                enforce_body_limit,
            ));
        app = app.merge(public);
    }
    let app = app
        // arch-exempt: rate-limit-bypass, platform-probe-only.
        // This route exists solely for container orchestrator healthchecks.
        // It performs no state read/write, exposes no tenant data, and must
        // remain reachable even when the descriptor-driven public route stack
        // is unavailable or misconfigured.
        .route(REBORN_HEALTH_PATH, get(reborn_health_handler))
        // SPA static assets served from the embedded
        // `ironclaw_webui_v2` bundle. Routed AFTER the
        // route_layer stack above so the SPA does not require bearer
        // auth or burn rate-limit slots — anonymous fetches of
        // HTML/JS/CSS/images are expected. Outer security headers,
        // CORS, panic boundary, and the global body-limit
        // (`.layer(...)` calls below) still apply, defense in depth.
        //
        // The static `webui_v2` module owns the complete browser surface: root
        // SPA routes, assets, the isolated wallet popup, and compatibility
        // redirects from the former `/v2` mount. We merge that surface as a unit
        // so this layer never re-implements route policy.
        .merge(static_router_with_config(static_router_config))
        // Outer global cap: applies to unmatched paths (e.g. 404 fallback)
        // as defense in depth. v2 routes are tighter via the per-route
        // body-limit middleware above. Disable Axum's implicit 2 MiB extractor
        // cap so `Json<T>` cannot silently override the descriptor-owned
        // 14 MiB send-message contract after that middleware accepts and
        // rebuilds an inline-attachment request body.
        .layer(RequestBodyLimitLayer::new(config.max_body_bytes))
        .layer(DefaultBodyLimit::disable())
        .layer(CatchPanicLayer::custom(panic_handler))
        .layer(cors)
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("DENY"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            HeaderName::from_static("content-security-policy"),
            csp_value,
        ))
        // Defense in depth for the SSE `?token=` shim: browsers honor
        // Referrer-Policy when deciding whether to attach the
        // referring URL to subsequent navigation requests, third-party
        // resource loads, or downstream-link clicks. `no-referrer`
        // stops the gateway URL (which may contain `?token=…`) from
        // bleeding into any cross-origin destination's logs. Does not
        // protect against server-side access-log capture — operators
        // still need to scrub URL query strings before retention.
        .layer(SetResponseHeaderLayer::if_not_present(
            HeaderName::from_static("referrer-policy"),
            HeaderValue::from_static("no-referrer"),
        ));

    Ok(WebuiV2App {
        router: app,
        public_route_drains,
    })
}

#[derive(Serialize)]
struct RebornHealthResponse {
    status: &'static str,
    channel: &'static str,
}

async fn reborn_health_handler() -> Json<RebornHealthResponse> {
    Json(RebornHealthResponse {
        status: "healthy",
        channel: "reborn",
    })
}

// ─── auth middleware ──────────────────────────────────────────────────

#[derive(Clone)]
struct AuthLayerState {
    tenant_id: TenantId,
    default_agent_id: Option<AgentId>,
    default_project_id: Option<ProjectId>,
    authenticator: Arc<dyn WebuiAuthenticator>,
    operator_routes: OperatorWebuiConfigRouteState,
    sse_tickets: SseTicketStore,
}

/// This crate is the host transport that performs bearer/session authentication
/// — trust stage T1 — so it holds the one production `HostProtocolAuthenticator`
/// implementation in the workspace, and `reborn_sealed_evidence_mint_ratchet`
/// keeps it that way.
///
/// The impl sits on `AuthLayerState`, which is **private to this module**, so
/// the grant source is not even nameable outside the crate: the only place a
/// `HostAuthenticationGrant` can come from is a few lines below, immediately
/// after `authenticator.try_authenticate(&token)` returned a caller. Before WS1.5 the
/// same mint was reached through `ironclaw_assistant`'s re-export behind a
/// `host-auth-mint` cargo feature that cargo's feature unification made
/// vacuous — see `ironclaw_host_api::product_adapter::auth`.
impl HostProtocolAuthenticator for AuthLayerState {}

/// Resolve authentication for any v2 route:
/// - `Authorization: Bearer <token>` header (preferred, all routes)
/// - `?ticket=<opaque>` query parameter (ONLY on SSE routes, single-use,
///   short-lived — minted via `POST /api/webchat/v2/sse-ticket`)
/// - `?token=<bearer>` query parameter (ONLY on SSE routes, legacy
///   fallback for backward compatibility)
///
/// On success, insert a [`ProductSurfaceCaller`]
/// extension built from the host-installation tenant + the
/// authenticated user. On failure, return 401 before the v2 handler
/// runs, or a retryable 503 when the bearer could not be checked.
async fn authenticate_request(
    State(state): State<AuthLayerState>,
    request: Request,
    next: Next,
) -> Response {
    // First, check for a single-use SSE ticket on SSE routes.
    if is_v2_sse_event_request(&request)
        && let Some(ticket) = query_ticket(&request)
        && let Some(auth) = state.sse_tickets.consume(&ticket)
    {
        return authenticate_and_continue(state, request, next, auth).await;
    }
    // If the ticket was invalid/expired/used, fall through to bearer.

    let token = match extract_bearer_token(&request) {
        Some(token) => token,
        None => return unauthorized(),
    };

    let auth = match state.authenticator.try_authenticate(&token).await {
        Ok(Some(auth)) => auth,
        Ok(None) => return unauthorized(),
        Err(WebuiAuthUnavailable) => return authentication_unavailable(),
    };

    authenticate_and_continue(state, request, next, auth).await
}

/// Shared continuation after authentication succeeds: operator checks,
/// device scope checks, and extension stamping.
async fn authenticate_and_continue(
    state: AuthLayerState,
    mut request: Request,
    next: Next,
    auth: WebuiAuthentication,
) -> Response {
    if state
        .operator_routes
        .requires_operator_webui_config(&request)
        && !auth.capabilities.operator_webui_config
    {
        return forbidden();
    }
    // A paired device acts only within its scopes. Peer routes check the
    // link's access themselves (`crate::peer_routes`).
    if let Some(grant) = auth.device_grant.as_ref()
        && let Some(scope) =
            crate::device_scopes::required_scope(request.method(), request.uri().path())
        && !grant.allows(scope)
    {
        return crate::device_scopes::scope_forbidden(scope);
    }

    // Stamp the trusted agent/project from host installation config
    // onto every authenticated caller. The downstream facade builds
    // `ThreadScope` from `caller.agent_id` and 400s if it's missing,
    // so a binary that fails to thread agent_id through here would
    // authenticate users only to reject every v2 mutation/read. The
    // browser body cannot influence either of these identifiers — by
    // contract `WebuiServeConfig` is host-owned.
    let openai_user_id = auth.user_id.clone();
    let caller = ProductSurfaceCaller::new(
        state.tenant_id.clone(),
        auth.user_id,
        state.default_agent_id.clone(),
        state.default_project_id.clone(),
    )
    .with_operator_config(auth.capabilities.operator_webui_config);
    request.extensions_mut().insert(caller);
    request.extensions_mut().insert(auth.capabilities);
    if let Some(device_id) = auth.device_id.clone() {
        request
            .extensions_mut()
            .insert(crate::environment_access::AuthenticatedDevice(device_id));
    }
    request
        .extensions_mut()
        .insert(crate::device_scopes::CallerGrant(auth.device_grant.clone()));
    // Make the SSE ticket store available to the sse-ticket handler
    // via request extensions.
    request.extensions_mut().insert(state.sse_tickets.clone());
    {
        let scope = ironclaw_openai_compat::OpenAiCompatActorScope::new(
            state.tenant_id.clone(),
            openai_user_id.clone(),
            state.default_agent_id.clone(),
            state.default_project_id.clone(),
        );
        // The grant is minted from `state` — the middleware value that just ran
        // `authenticate()` — so the evidence cannot be produced by any code path
        // that did not authenticate the request.
        let auth_evidence = mark_bearer_token_verified_for_tenant(
            state.host_authentication_grant(),
            openai_user_id.as_str(),
            state.tenant_id.clone(),
        );
        let caller = match ironclaw_openai_compat::OpenAiCompatAuthenticatedCaller::new(
            scope,
            auth_evidence,
        ) {
            Ok(caller) => caller,
            Err(_) => return unauthorized(),
        };
        request.extensions_mut().insert(caller);
    }
    next.run(request).await
}

#[derive(Serialize)]
struct SseTicketResponse {
    ticket: String,
    expires_in_secs: u64,
}

/// `POST /api/webchat/v2/sse-ticket` — mint a short-lived, single-use
/// ticket for the SSE stream endpoint. Requires a valid bearer token
/// (set by the auth middleware); the ticket is bound to the
/// authenticated user and can be used exactly once via `?ticket=` on
/// the SSE route.
async fn sse_ticket_handler(request: Request) -> Response {
    // The auth middleware inserts these extensions before the handler
    // runs. If any are missing, the request was not authenticated.
    let tickets = request.extensions().get::<SseTicketStore>().cloned();
    let caller = request.extensions().get::<ProductSurfaceCaller>();
    let capabilities = request.extensions().get::<WebUiV2Capabilities>();
    let device = request
        .extensions()
        .get::<crate::environment_access::AuthenticatedDevice>();
    let grant = request
        .extensions()
        .get::<crate::device_scopes::CallerGrant>();

    let (Some(tickets), Some(caller), Some(capabilities)) = (tickets, caller, capabilities) else {
        return unauthorized();
    };

    let mut auth = WebuiAuthentication::new(caller.user_id.clone(), *capabilities);
    if let Some(device) = device {
        auth = auth.with_device(device.0.clone());
    }
    if let Some(grant) = grant
        && let Some(g) = &grant.0
    {
        auth = auth.with_device_grant(g.clone());
    }

    let ticket = tickets.mint(&auth);
    Json(SseTicketResponse {
        ticket,
        expires_in_secs: SSE_TICKET_TTL.as_secs(),
    })
    .into_response()
}

fn unauthorized() -> Response {
    (StatusCode::UNAUTHORIZED, "Invalid or missing auth token").into_response()
}

fn authentication_unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::RETRY_AFTER, "1")],
        "Authentication is temporarily unavailable",
    )
        .into_response()
}

fn forbidden() -> Response {
    (
        StatusCode::FORBIDDEN,
        "Operator WebUI configuration privileges required",
    )
        .into_response()
}

fn extract_bearer_token(request: &Request) -> Option<String> {
    if let Some(value) = request.headers().get(header::AUTHORIZATION)
        && let Ok(text) = value.to_str()
        // `text.get(..7)` returns `None` when 7 is past the end OR
        // lands inside a multi-byte UTF-8 sequence; both cases mean
        // the value cannot be `Bearer <token>`. A direct byte slice
        // would panic on a value whose first 7 bytes split a multi-byte
        // character, which is forbidden for user-supplied data.
        && let Some(prefix) = text.get(..7)
        && prefix.eq_ignore_ascii_case("Bearer ")
    {
        // Safe: `prefix.eq_ignore_ascii_case("Bearer ")` matched, so
        // the first 7 bytes are pure ASCII and byte 7 is a char
        // boundary.
        return Some(text[7..].to_string());
    }
    // `?token=` legacy shim — only honored on the v2 SSE stream endpoint
    // because `EventSource` cannot set request headers. Mutations and
    // timeline reads stay bearer-only so a query-token leak in a
    // referer chain cannot authenticate a state change.
    //
    // **Operational warning:** the token-as-URL-parameter pattern is
    // a documented industry trade-off (SSE has no header-supplying
    // client primitive). The token value appears in the URL and will
    // therefore land in any HTTP access log, intermediate proxy log,
    // or analytics pipeline that sees the request line. Composition
    // emits `Referrer-Policy: no-referrer` on every response as
    // defense in depth, but operators MUST still scrub
    // `?token=<value>` from any log destination that retains URLs.
    // The acceptance check is narrowed to GET on the exact
    // `…/threads/{id}/events` path by `is_v2_sse_event_request` so
    // the leak surface is one route, not the whole gateway.
    //
    // New clients should use `?ticket=` (minted via
    // `POST /api/webchat/v2/sse-ticket`) instead, which is
    // single-use and short-lived.
    if is_v2_sse_event_request(request) {
        return query_token(request);
    }
    None
}

/// Extract a `?ticket=` query parameter from the request. Only valid
/// on SSE routes; the ticket is single-use and short-lived.
fn query_ticket(request: &Request) -> Option<String> {
    let query = request.uri().query()?;
    url_query_value(query, "ticket")
}

/// Returns `true` if the request is `GET /api/webchat/v2/threads/{id}/events`
/// or `GET /api/webchat/v2/inbox/events`.
/// For thread events, the thread id must be a single non-empty path segment.
pub(crate) fn is_v2_sse_event_request(request: &Request) -> bool {
    if request.method() != Method::GET {
        return false;
    }
    let path = request.uri().path();
    if path == "/api/webchat/v2/inbox/events" || path == "/api/webchat/v2/mission/events" {
        return true;
    }
    let Some(rest) = path.strip_prefix("/api/webchat/v2/threads/") else {
        return false;
    };
    let Some(thread_id) = rest.strip_suffix("/events") else {
        return false;
    };
    !thread_id.is_empty() && !thread_id.contains('/')
}

fn query_token(request: &Request) -> Option<String> {
    let query = request.uri().query()?;
    url_query_value(query, "token")
}

fn url_query_value(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        let mut parts = pair.splitn(2, '=');
        let candidate_key = parts.next()?;
        if candidate_key != key {
            continue;
        }
        let raw_value = parts.next().unwrap_or("");
        // Decode minimally: `+` → space, `%XX` → byte. Tokens are
        // almost always opaque ASCII so we accept the value as-is and
        // only handle the percent-decoded form when present. Empty or
        // whitespace-only values count as absent so a stray `?token=`
        // does not override a missing bearer header.
        let decoded = percent_decode(raw_value);
        let trimmed = decoded.trim();
        if trimmed.is_empty() {
            return None;
        }
        return Some(trimmed.to_string());
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = hex_value(bytes[i + 1]);
                let lo = hex_value(bytes[i + 2]);
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn panic_handler(
    panic_info: Box<dyn std::any::Any + Send + 'static>,
) -> axum::http::Response<axum::body::Body> {
    let detail = if let Some(s) = panic_info.downcast_ref::<String>() {
        s.clone()
    } else if let Some(s) = panic_info.downcast_ref::<&str>() {
        (*s).to_string()
    } else {
        "unknown panic".to_string()
    };
    let safe_detail = if detail.len() > 200 {
        let end = detail.floor_char_boundary(200);
        format!("{}…", &detail[..end]) // safety: end was clamped to a UTF-8 character boundary.
    } else {
        detail
    };
    tracing::error!(
        target: "ironclaw::reborn::webui_serve",
        "Handler panicked: {safe_detail}"
    );
    axum::http::Response::builder()
        .status(StatusCode::INTERNAL_SERVER_ERROR)
        .header(axum::http::header::CONTENT_TYPE, "text/plain")
        .body(axum::body::Body::from("Internal Server Error"))
        .unwrap_or_else(|_| {
            axum::http::Response::new(axum::body::Body::from("Internal Server Error"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Method;

    fn fake_request(method: Method, path_and_query: &str) -> Request {
        Request::builder()
            .method(method)
            .uri(path_and_query)
            .body(Body::empty())
            .expect("request")
    }

    #[test]
    fn v2_sse_event_request_recognized() {
        let req = fake_request(Method::GET, "/api/webchat/v2/threads/abc/events");
        assert!(is_v2_sse_event_request(&req));
    }

    #[test]
    fn v2_sse_event_request_requires_get() {
        let req = fake_request(Method::POST, "/api/webchat/v2/threads/abc/events");
        assert!(!is_v2_sse_event_request(&req));
    }

    #[test]
    fn v2_sse_event_request_requires_single_thread_segment() {
        assert!(!is_v2_sse_event_request(&fake_request(
            Method::GET,
            "/api/webchat/v2/threads//events"
        )));
        assert!(!is_v2_sse_event_request(&fake_request(
            Method::GET,
            "/api/webchat/v2/threads/abc/events/extra"
        )));
    }

    #[test]
    fn v2_sse_event_request_rejects_other_v2_routes() {
        assert!(!is_v2_sse_event_request(&fake_request(
            Method::GET,
            "/api/webchat/v2/threads/abc/timeline"
        )));
        assert!(!is_v2_sse_event_request(&fake_request(
            Method::POST,
            "/api/webchat/v2/threads"
        )));
    }

    #[test]
    fn query_token_extracts_token_param() {
        let req = fake_request(
            Method::GET,
            "/api/webchat/v2/threads/abc/events?token=abc123",
        );
        assert_eq!(query_token(&req).as_deref(), Some("abc123"));
    }

    #[test]
    fn query_token_decodes_percent_escapes() {
        let req = fake_request(
            Method::GET,
            "/api/webchat/v2/threads/abc/events?token=a%2Bb%3Dc",
        );
        assert_eq!(query_token(&req).as_deref(), Some("a+b=c"));
    }

    #[test]
    fn query_token_treats_empty_as_absent() {
        let req = fake_request(Method::GET, "/api/webchat/v2/threads/abc/events?token=");
        assert!(query_token(&req).is_none());
        let req2 = fake_request(
            Method::GET,
            "/api/webchat/v2/threads/abc/events?token=%20%20",
        );
        assert!(query_token(&req2).is_none());
    }

    #[test]
    fn bearer_header_extraction_is_case_insensitive_on_prefix() {
        let mut req = fake_request(Method::POST, "/api/webchat/v2/threads");
        req.headers_mut().insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("bEaReR mytoken"),
        );
        assert_eq!(extract_bearer_token(&req).as_deref(), Some("mytoken"));
    }

    #[test]
    fn extract_bearer_token_rejects_query_token_on_non_sse_paths() {
        // `?token=` is an EventSource-only escape hatch on the SSE
        // route. Mutations and reads MUST stay bearer-only — a future
        // regression that widens query-token acceptance to other
        // routes would silently downgrade auth on every state change
        // (no bearer header means an attacker only needs the URL).
        // This test pins extract_bearer_token's behavior on every
        // non-SSE shape we care about.
        for (method, path_and_query) in [
            (Method::POST, "/api/webchat/v2/threads?token=stealme"),
            (
                Method::POST,
                "/api/webchat/v2/threads/abc/messages?token=stealme",
            ),
            (
                Method::GET,
                "/api/webchat/v2/threads/abc/timeline?token=stealme",
            ),
            (
                Method::POST,
                "/api/webchat/v2/threads/abc/runs/r/cancel?token=stealme",
            ),
            (
                Method::POST,
                "/api/webchat/v2/threads/abc/runs/r/gates/g/resolve?token=stealme",
            ),
            // Even on the SSE path, the wrong METHOD must reject.
            (
                Method::POST,
                "/api/webchat/v2/threads/abc/events?token=stealme",
            ),
            // List threads shares the same path as create_thread but
            // is read-only; query-token still rejected because no
            // bearer header is present.
            (Method::GET, "/api/webchat/v2/threads?token=stealme"),
        ] {
            let req = fake_request(method.clone(), path_and_query);
            assert!(
                extract_bearer_token(&req).is_none(),
                "extract_bearer_token must NOT accept ?token= on {method} {path_and_query}",
            );
        }
    }

    #[test]
    fn extract_bearer_token_accepts_query_token_only_on_sse_get() {
        // Companion to the rejection test: the one place `?token=` is
        // honored — GET on the SSE events route — must still work.
        let req = fake_request(Method::GET, "/api/webchat/v2/threads/abc/events?token=ok");
        assert_eq!(extract_bearer_token(&req).as_deref(), Some("ok"));
    }
}
