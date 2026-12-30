# ironclaw_webui guardrails

The **WebUI host stack** for Reborn WebChat v2 — the single `products`-layer
crate, above `ironclaw_composition`, that turns composition's product/API
surface into a running HTTP server a browser can talk to. It owns four
subsystems that used to live apart (see `README.md` for the fold-in map):

1. **WebChat v2 route surface + SPA** (`src/webui_v2/`, from the former
   `ironclaw_webui_v2` crate) — the axum handlers over `ProductSurface`, the
   `webui_v2_routes()` descriptor table, the `WebUiV2HttpError` redacted wire
   shape, SSE streaming, and the Vite SPA bundle.
2. **Gateway assembly + middleware** (`src/webui_serve.rs`, `src/webui_*.rs`,
   from `ironclaw_composition::webui`) — `webui_v2_app(bundle, config)`
   composes the full `Router` and layers the fixed middleware stack; owns the
   `WebuiAuthenticator` / `WebuiAuthentication` host-auth vocabulary and the
   OpenAI-compat mounts (unconditional — this crate's only feature is `test-support`).
3. **Serve loop + host authentication** (`src/lib.rs`, `src/auth/`,
   `src/session.rs`, `src/oidc.rs`) — `serve_webui_v2` binds the listener and
   runs `axum::serve`; the `Env`/`Session`/`Oidc` authenticators, the
   signed-token session store, and the `/auth/*` OAuth login surface that mints
   sessions.
4. **Product-auth HTTP route serving** (`src/product_auth/`) — host-owned
   routes that parse/bound OAuth/manual-token/account/cleanup HTTP input and
   call `ironclaw_auth::RebornProductAuthServices`. Auth contracts and durable
   services stay in `ironclaw_auth`; composition wires the service bundle into
   this gateway.

Composition deliberately stops at the
`reborn_product_api_crates_do_not_bind_http_ingress` boundary — it returns a
fully composed `Router` but must never bind a socket. This crate is the
host-owned counterpart that binds the `TcpListener` and drives the serve loop.

The "Native host surface" rules of `docs/internal/reborn/how-to-port-channel-to-reborn.md`
apply: host auth stays host-owned in this crate, and behavior is reached through
`ironclaw_product_contracts::surface::ProductSurface`. The crate *does* carry a
direct `ironclaw_assistant` dependency (see `Cargo.toml`), but as of the WS5
transport inversion it is limited to **the frozen operation inventory** — the
`*_VIEW` / `*_COMMAND` / `*_CAPABILITY` descriptor constants a handler names to
call the surface, which PROPOSAL §6.1.3 keeps in product — plus **nine** wire
DTOs whose fields name a crate `ironclaw_product_contracts` may not depend on.
(Corrected 2026-08-02: this read "eleven". The WS5 `attachments widened` slice in
the same PR moved `ProductAttachmentCapabilities`/`product_attachment_capabilities`
into `ironclaw_attachments`, taking the residue baseline **102 → 100**;
subsequent command inventory additions, including automation run-now, raised
it to **104**. The
authority is `WEBUI_PRODUCT_SYMBOL_BASELINE` in
`reborn_transport_product_boundary.rs`, not this prose.) Every
other DTO, request body, and descriptor *type* now comes from
`ironclaw_product_contracts`. Never behavior.

That residue is exact, enumerated with per-entry reasons, and shrink-only in
`ironclaw_architecture_tests` (`tests/reborn_transport_product_boundary.rs`, alongside
`tests/reborn_dependency_boundaries.rs`). **Adding an import from
`ironclaw_assistant` will fail that test** — put the type in
`ironclaw_product_contracts` instead. Moving the inventory constants there to
shrink the residue also fails it, deliberately: that is an unresolved §6.1.3 /
§6.9.4 owner decision, not a cleanup.

## Surface

### Route surface + gateway assembly

| Symbol | Role |
|---|---|
| `webui_v2_router(state)` / `webui_v2_router_with_options(state, opts)` | Build the WebChat v2 `axum::Router` from a `WebUiV2State`. |
| `webui_v2_routes() -> Vec<IngressRouteDescriptor>` | The route descriptor table (id, method, pattern, auth, rate/body limit, streaming). Locked by `tests/webui_v2_descriptors_contract.rs`. |
| `WebUiV2State` | Handler state: the `ProductSurface` facade + `SseCapacity` + route options. |
| `WebUiV2HttpError` / `WebUiV2HttpErrorBody` | The only path handlers return HTTP errors through — keeps the redacted-error vocabulary intact. |
| `webui_v2_app(product_surface, config) -> WebuiV2App` | Compose a host-supplied `ProductSurface` + `WebuiServeConfig` into the full middleware-wrapped `Router` (also `webui_v2_app_with_lifecycle`). |
| `WebuiServeConfig` | Host-owned serve config (tenant, authenticator, default agent/project, public/protected mounts, Google OAuth). |
| `WebuiAuthenticator` trait / `WebuiAuthentication` | Host-auth vocabulary the bearer middleware resolves each token through. |

Run and full-thread regression artifact exports are QA-only. Host composition
mounts their routes and exposes their browser affordances only when
`IRONCLAW_REBORN_REGRESSION_ARTIFACT_EXPORT=true`; the default is disabled.

Admin cross-user thread scraping is a separate surface with its own
kill switch: `IRONCLAW_REBORN_ADMIN_THREAD_SCRAPE=true` mounts the three
`/admin/users/{user_id}/thread-scrape/*` routes and reveals the admin panel.
It is deliberately NOT implied by the QA-only regression-export flag — a
caller-owned QA export toggle must never silently mount tenant-wide admin
transcript access. Both gates are off by default and feed the session
`features.*` fields so the browser never advertises an unmounted route.

Middleware modules (`src/webui_*.rs`) layer in a fixed order —
**per-route body limit → bearer auth → rate limit → handler** —
turning the `webui_v2_routes()` descriptors into tower layers.

### Serve loop + host authentication

| Symbol | Role |
|---|---|
| `serve_webui_v2(opts)` | Bind a `TcpListener` + run `axum::serve` with graceful shutdown (`bind_webui_v2` then `serve_bound_webui_v2`) |
| `bind_webui_v2(addr)` | Bind only; returns a `BoundWebuiListener` whose `local_addr()` is the real port, and whose backlog holds connections until served |
| `serve_bound_webui_v2(bound, router, shutdown)` | Run `axum::serve` on an already-bound listener with graceful shutdown |
| `RebornWebuiServeOptions` | Owner-supplied input (addr, router, shutdown receiver) |
| `EnvBearerAuthenticator` | Single-token `WebuiAuthenticator` for the standalone CLI; accepted tokens map to operator WebUI capabilities |
| `SignedTokenSessionStore` | HMAC-signed bearer mint/lookup with a bounded process-local logout denylist |
| `SessionAuthenticator` | `WebuiAuthenticator` that resolves bearer tokens through `SignedTokenSessionStore` and then, for every session but the operator's, asks the `SessionAccountDirectory` port whether the user still exists and is active. See "Sessions end with their user" |
| `OidcAuthenticator` | OIDC bearer-token verifier (JWKS + standard claims); accepted tokens map to non-operator WebUI capabilities |
| `webui_v2_auth_router(config) -> PublicRouteMount` | OAuth login router + route descriptors. The descriptors travel with the router so composition can fold them into the descriptor-driven per-route rate-limit / body-limit middleware — same machinery the v2 facade and product-auth callback already use, no side door. |
| `product_auth_route_mount(state) -> ProductAuthRouteMount` | Product-auth route router + descriptors for OAuth start/callback/status, manual-token setup/submit, account selection/recovery/refresh, and lifecycle cleanup. |
| `channel_pairing_route_mount(registry) -> ProtectedRouteMount` | Bearer-authed generic pairing routes for `WebGeneratedCode` channels (`/api/webchat/v2/extensions/{extension_id}/pairing/{mint,status,unpair}`). Moved here from `ironclaw_extension_host` (PROPOSAL §6.8.2 shed list, §6.9.4). **The pairing *service core* stays in `ironclaw_extension_host`** — this module is transport over it and holds no pairing semantics, which is why this crate names `ironclaw_extension_host` at all. Its three patterns are a separate mount and are **not** rows of the frozen `webui_v2/descriptors.rs` table. Composition hands out the *registry*, not the mount (it only dev-depends on this crate); the binary builds the mount. |
| `environment_access_route_mount(config) -> SplitRouteMount` | Remote-environment routes (below), over the `ironclaw_product_contracts::environment_access::EnvironmentAccessService` port. Records, hashing, expiry and the single-use CAS live in `ironclaw_identity::environment_access`; this module owns HTTP, the operator check and the tailnet owner decision. |
| `DeviceTokenAuthenticator` | `WebuiAuthenticator` for `icd_<device_id>_<secret>` device tokens; every other bearer falls through to the wrapped authenticator (master token / session chain). A live device token is the operator (`WebuiAuthentication::operator(..).with_device_grant(grant)`); the bearer middleware inserts `AuthenticatedDevice` so `GET /api/auth/devices` can mark `current`. A store outage fails closed (401). |
| `identity_listener_router(router)` / `serve_bound_identity_listener(bound, router, shutdown)` | The `tailscale serve` target: the same router plus a layer that reads `Tailscale-User-Login` into a request extension and removes every `Tailscale-*` header. Only requests that came through it can reach `POST /api/auth/pair/tailnet`. |
| `main_listener_router(router)` | The normal listener: removes every `Tailscale-*` header before routing, so the identity header is never read there. |
| `self_update_route_mount(service) -> ProtectedRouteMount` / `SelfUpdateService` / `SelfUpdateError` | The operator self-update routes ("update all machines", below) over the `SelfUpdateService` port this crate declares and the `ironclaw` binary implements (it alone knows how its host is installed). No method takes request input. |
| `triage_route_mount(service) -> ProtectedRouteMount` / `TriageService` / `TriageError` | The operator "Triage an issue" route (below) over the `TriageService` port this crate declares and the `ironclaw` binary implements (session writer, source clone of its own build). |
| `PublicRouteMount` | `{ router, descriptors }` pair handed to `WebuiServeConfig::with_public_route_mount` |
| `OAuthProvider` trait (in `auth/provider.rs`) | Extension point for per-provider URL / code-exchange logic. Deliberately lives in its own module so each provider does not depend on the others. `GoogleProvider` and `GitHubProvider` ship today. |
| `GoogleProvider` (in `auth/google.rs`) | Google OIDC provider (scopes `openid email profile`, PKCE S256, optional `hd` hosted-domain restriction). Built from `GoogleOAuthConfig`. |
| `GitHubProvider` (in `auth/github.rs`) | GitHub OAuth App provider (scopes `read:user user:email`, no PKCE, verified-email preference). Built from `GitHubOAuthConfig`. |
| `OAuthRouterConfig` | Tenant + `SignedTokenSessionStore` + `UserDirectory` + provider list + base URL |
| `UserDirectory` trait | Host-supplied mapping from `(provider, OAuthUserProfile)` to `UserId` |
| `EmailUserDirectory` | Standalone default impl (verified email → `UserId`); gated on `test-support` |

## Remote environments (`src/environment_access.rs`)

Wire contract v1 of `docs/internal/plans/2026-11-08-zlo-remote-environments.md`;
the DTOs and paths are `ironclaw_product_contracts::environment_access`.
Error bodies are `{"error": "<code>", "message": "<text>"}`.

| Route | Auth | Rate limit | Result |
|---|---|---|---|
| `GET /.well-known/ironclaw/environment` | public | 60/min per peer | `EnvironmentDescriptor`: id, label, server version, protocol 1, pairing methods, tailnet URL, build commit, self-update flag. Nothing else. |
| `POST /api/auth/pair` | public | 10/min per peer | `{code, client}` → `PairedDevice`. Unknown, expired, used and malformed codes are one `400 invalid_code`. |
| `POST /api/auth/pair/tailnet` | public, identity listener only | 10/min per peer | Owner login → `PairedDevice` (`paired_by: tailnet_identity`); else `403 not_owner`; one-click off → `403 tailnet_pairing_disabled`; main listener → `404`. |
| `POST /api/auth/pairing-codes` | bearer, operator | 30/min per caller | `{code, expires_at}`; 12 Crockford characters as `XXXX-XXXX-XXXX`, five minutes, single use. |
| `GET /api/auth/devices` | bearer, operator | 120/min per caller | `DeviceList`, revoked rows included, `current` marks the caller's device. |
| `DELETE /api/auth/devices/{device_id}` | bearer, operator | 30/min per caller | `204`, idempotent; unknown id → `404 not_found`. |
| `PUT /api/auth/environment/label` | bearer, operator | 30/min per caller | `{label}` → `{environment_id, label}`: renames this installation (trimmed, 128 characters kept); later starts keep the name. Blank → `400 invalid_label`. |

Invariants:

- Codes and tokens are stored as SHA-256 only; a token is checked by
  device id then constant-time hash compare. Revocation is a durable
  `revoked_at`, so a revoked token is `401` after a restart too.
- Tailscale identity headers are trusted only through
  `identity_listener_router`; the handler reads the extension it inserts,
  never the raw header, and `main_listener_router` strips the headers.
- How `[remote]` stands is asked on every request (`EnvironmentAccessRouteConfig::remote`): once
  `zlo remote disable` wrote it, the descriptor names no tailnet URL and no private address, and
  one-click pairing is refused, without a restart. An address is named only while this backend
  listens on the identity port it leads to.
- Both listeners bind loopback. `ironclaw serve` binds the identity
  listener on `127.0.0.1:[remote].identity_port` only while `[remote]
  enabled = true`; `reject_non_loopback_privileged_local_runtime` is
  unchanged.
- These routes are a separate split mount, not rows of the frozen
  `webui_v2/descriptors.rs` table.

Tests: `tests/integration/environment_access.rs`
(`cargo test -p ironclaw_integration_tests --test reborn_integration_suite_platform environment_access::`)
drives the composed `webui_v2_app` over the real identity store; the store's
own contract is `ironclaw_identity`'s `environment_access::tests`.

The descriptor also carries `build_commit` (the commit the backend was built
from, when the build knew it) and `self_update` (`[update]` is set up); both
are `serde(default)` so older backends still parse. It also carries
`addresses` (the private listener's `http://<tailnet ip>:<port>`, hints a
client may learn as routes) and `peer_links` (this backend answers linked
environments).

### Device scopes (`src/device_scopes.rs`)

A device grant carries `scopes` (`orchestration:read|operate`,
`terminal:operate`, `filesystem:read|write`, `settings:manage`,
`access:manage`, `environment:manage`); a code minted without a scope list
grants all of them, and records from before scopes keep all of them. The
bearer middleware checks every device-token request against
`required_scope(method, path)` — a path-family classification, so a new
route inherits `orchestration:read` for reads and `orchestration:operate`
for other mutations — and answers `403 {"error": "scope_required",
"scope"}`. The master token and sessions keep full access. `POST
/api/auth/pairing-codes` takes an optional `PairingCodeRequest` body
(`{scopes?, peer_link?}`); a device cannot mint a code for a scope it lacks,
and a peer link cannot mint links. A peer-link grant (`peer_link:
read_only|operate|full`) has no ordinary scope below `full` and expires 30
days after its last use: each authenticated use slides it forward (written at
most once a day). A device that pairs again naming the same
`client.environment_id` supersedes (revokes) that computer's older live grant
of the same kind (app device or peer link).

## Several machines (`src/peer_routes.rs`, `src/peer_client.rs`, `src/outside_mcp.rs`)

DTOs, paths and ports are `ironclaw_product_contracts::peer`; behaviour is
`ironclaw_orchestrator::{peer, agent_requests}`. All bearer-authenticated.

| Route | Who | Result |
|---|---|---|
| `POST /api/peer/v1/tools/{tool}` | a peer-link grant only | Runs one `t3_*` tool here through `PeerToolHandler` with access `min(link access, body.mode_limit)`; the orchestrator fences it (below full access: only threads the link started, no schedules, no further hops). An optional `body.unattended` (default `false`; older peers omit it, older receivers ignore it) says the calling run was unattended there: what the call starts here runs unattended too (`PeerCaller::unattended`). |
| `GET /api/peer/v1/resources` | peer link, or `orchestration:read` | `EnvironmentResources` (CPU, load, memory, running turns). |
| `DELETE /api/peer/v1/link` | a peer-link grant only | The linking machine forgot this link: its own grant here is revoked (`204`). |
| `GET/POST /api/peer-links`, `DELETE /api/peer-links/{id}`, `POST /api/peer-links/{id}/preference` | `access:manage`, never a peer link | This machine's links out: list, link with a peer-link code from the other machine (`LinkEnvironmentRequest`), forget, balance preference. |
| `GET /api/agent-requests`, `POST /api/agent-requests/{id}` | `orchestration:read` / `:operate`; link answers also `access:manage`; never a peer link | Secret and machine-link requests agents wait for (`t3_request_secret`, `t3_environment_link`), answerable from any paired device. A secret answer never comes back. |
| `POST /api/mcp` | any device with `orchestration:read` (scopes set the access), or the operator token (Full) | MCP (JSON-RPC over HTTP) for outside agents: `initialize` (mints `Mcp-Session-Id`; an id the route could not have minted answers 404), `tools/list`, `tools/call` over the `OutsideAgentTools` port (`ironclaw_cli_providers::outside_agent`). Below Full the orchestrator tools take the same fenced `PeerToolHandler` path and only bridge tools that run without asking are offered; at Full every orchestrator tool keeps `environment` and every bridge tool is offered, run as the session's own thread. A bridge call that would ask the owner is never run (`approval_required`). |

`HttpPeerLinkService` (the linking side) keeps each link's token in the
operator secret store (`peer_link_token_handle`), sends it only over https or
to loopback — never plain http to 100.64/10, which other CGNAT VPNs share —
and only to an address whose descriptor reports the linked environment's id.
A `401` marks the link revoked. Peer-route answers to a link carry its
renewed expiry (`x-zlo-peer-link-expires-at`), which renews the record here;
forgetting a link first calls `DELETE /api/peer/v1/link` there (best effort).
Linking names this machine's environment id, so the other side supersedes
an older link from here.

`serve_private_listener` serves the same router on `[remote] private_port`
(every IPv4 interface) and answers only loopback, RFC 1918 and tailnet peers;
it is opt-in and still fully authenticated.

## Self-update (`src/self_update.rs`)

"Update all machines" of the remote-environments plan; DTOs and paths are
`ironclaw_product_contracts::self_update`. The routes are bearer,
operator-only (`403 operator_required` otherwise), and `BodyLimitPolicy::NoBody`:
a body is refused (`413`) before the handler. Only the typed method selector and
expected commit are accepted as update parameters. The repository, branch and
build steps come only from the host's `[update]` config.

| Route | Rate limit | Result |
|---|---|---|
| `GET /api/operator/update` | 120/min per caller | `UpdateStatus`: method, running build (version, commit), what the last check found (`available`, `null` when nothing is newer), and the last job (`idle`/`running`/`succeeded`/`failed`, which `job` it was — `update`/`download`/`install` — times, message, log tail), plus `staged` (the downloaded build waiting to be installed, `null` when none). Read from disk, so it survives the backend restarting itself. |
| `POST /api/operator/update/check` | 10/min per caller | Fetch and answer the refreshed status; `409 not_configured` (message says how to enable it); `502 check_failed` with the reason (wrong branch, fetch failed). A build with commits the source lacks is no failure: `available` is absent and `local_changes` counts them. |
| `POST /api/operator/update/disable` | 5/min per caller | Turn self-update off (no body) and answer the status. Already off: a no-op. The checkout stays recorded in `[update]`, so enable turns the same one back on; a job already running finishes. |
| `POST /api/operator/update/enable` | 5/min per caller | Turn self-update on (optional `?method=release` for prebuilt GitHub Releases with background auto-download, or `?method=source` / omitted for the source checkout this backend was built from; no body) and answer the status. Already on with no `method`: a no-op. `409 no_checkout` when source mode has no usable checkout; `400 invalid_method` for unknown `method`. |
| `POST /api/operator/update` | 5/min per caller | `202` + status with `last_run.state = running`: the job runs detached. `409 update_running` while a job holds the lock; `409 not_configured`. |
| `POST /api/operator/update/download` | 5/min per caller | `202` + status: a detached download job fetches and builds the fetched commit (in its own tree; the checkout's edits and commits are neither built nor in the way) into the backend's staging folder; nothing running is touched. `409 update_running`; `409 not_configured`. |
| `POST /api/operator/update/install` | 5/min per caller | `202` + status: a detached install job swaps the downloaded build in and restarts (no fetch, no build). `409 nothing_staged` when nothing is downloaded; `409 update_running`; `409 not_configured`. Optional `?expect=<full commit hash>`: the staged commit the person confirmed — another one answers `409 staged_changed` (checked again by the job under the lock), a malformed value `400 invalid_expect`. |

Prebuilt status can include `release_state` (`unchecked`, `ready`, `building`, `fallback` or `failed`) and `check_error`. Older clients can ignore both. Only a ready release can auto-download. A requested download can build from a verified matching main checkout without changing the preference. An integrity failure is terminal. Checks and staging records belong to their configured origin and running build. Unbound legacy stages require a fresh download.

Tests: `tests/self_update_routes.rs` (operator-only, `202` then `409`, a
finished job read back, `not_configured`, a body refused); the port's real
implementation (git, lock, detached job, records) is tested in the binary
(`crates/app/ironclaw_cli/src/commands/update/`).

## Triage (`src/triage.rs`)

"Triage an issue" (`docs/using/triage.mdx`); DTOs and path are
`ironclaw_product_contracts::triage`. Bearer, operator-only (`403
operator_required` otherwise), body bounded to 4 KiB by the descriptor before
the handler.

| Route | Rate limit | Result |
|---|---|---|
| `POST /api/operator/triage` | 10/min per caller | Body `PrepareTriageRequest` (the client's label, app version and OS; each field cut to one line of at most 80 characters here, empty dropped). The port writes a new private session folder `<ZLO_HOME>/triage/<time>-<random>/{context.md,triage-playbook.md}` (0700, files 0600 created exclusively; the client fields land there as labelled untrusted data), starts fetching the source of the backend's own build in the background (isolated git, coordinated across processes by a lock), and the route answers `PrepareTriageResponse`: the composer text linking the prompt file as a file mention, and the backend's version. `400 invalid_request` for a malformed body; `503 triage_unavailable` when the session files could not be written. |

Tests: `tests/triage_routes.rs` (operator-only, the bounded client reaching
the port, the prompt read back, `400`, `413`, `503`); the port's real
implementation (session files, source ref, clone) is tested in the binary
(`crates/app/ironclaw_cli/src/triage/`).

## Operator observability (`src/operator_observability.rs`)

Readiness and the metrics scrape. Neither takes a body (`BodyLimitPolicy::NoBody`,
refused with `413` before the handler); both are descriptor-backed, so the
body-limit and rate-limit middleware run before the handler. Neither is a row
of the frozen `webui_v2/descriptors.rs` table.

| Route | Auth | Rate limit | Result |
|---|---|---|---|
| `GET /api/health` | public, platform-probe bypass | none | Liveness only: always `200 {"status":"healthy"}`. Unchanged. |
| `GET /api/ready` | public | 120/min per peer | `200` when the readiness snapshot's `overall` is `ready`, else `503`. Body `{"status":"ready"\|"not_ready","overall":<RebornOperatorStatusState>,"checks":[{"id","status","severity"}]}`. |
| `GET /api/operator/metrics` | bearer, operator (`403 operator_required` otherwise) | 60/min per caller | Prometheus text (`text/plain; version=0.0.4`) from the `OperatorMetricsService` port. |

Invariants:

- `/api/ready` is mounted by `webui_v2_app` on every host, from
  `WebuiServeConfig::with_readiness` (the binary passes
  `RebornReadiness::operator_status()`). With no snapshot it answers `503`
  with `overall: "not_configured"`, never a guess.
- The readiness body carries only the stable vocabulary: the roll-up and each
  check's id, state and severity. Check summaries and remediation are dropped
  (they are operator prose and may name hosts or paths). A check id outside
  `[a-z0-9_]{1,64}` is replaced with `unrecognized_check`.
- Anything but `ready` is `503`: readiness means production-ready, while
  `/api/health` stays the liveness answer. A dev-only profile rolls up to
  `blocked` (its `readiness_composition_profile` check is blocking); preview
  storage or a missing worker rolls up to at least `degraded`. Development
  profiles therefore always answer `503`.
- The snapshot is **boot-time configuration readiness**: composition computes
  `RebornReadiness` once while assembling the runtime and never re-evaluates
  it (the `OperatorStatusService` port serves the same snapshot), so the route
  returns the same answer for the life of the process. It is not a liveness
  or dependency check: a database, provider, or worker failing after boot
  does not turn it `503`.
- The scrape route renders an in-process registry; it reads no store and
  takes no request input. The labels it can carry are bounded by the
  implementor (`ironclaw_operator::metrics`).

Tests: `tests/operator_observability_routes.rs` drives the composed
`webui_v2_app` (status mapping, redaction, the per-peer limit and body refusal,
`/api/health` unchanged, the scrape's 401/403/200); the module's unit tests pin
the body projection. The turn-to-scrape path is
`tests/integration/operator_metrics.rs` at the repo root.

## `handlers.rs` module-charter map

`src/webui_v2/handlers.rs` is **4,890 lines** and carries a live
`// arch-exempt: large_file` waiver naming plan #5985 (the WebUI route split).
This map is **not** that split and does not discharge that waiver — PROPOSAL
§6.4.15 calls this shape "module-charter work, **not a split**", and §6.9.1
asks for a "module-charter map … the audited ≥11 sub-owners". It says which
concern a change belongs to *while the file is still one file*, so the eventual
split has a decided seam list instead of an argument.

**This table is enforced.** `tests/handlers_module_charter.rs` asserts every
top-level item in `handlers.rs` and its `handlers/` submodules appears in
exactly one row, that every name in a row still exists, and that no name is
claimed twice — so a new handler fails until it is given an owner and a deleted
one fails until its entry goes.

**Owners are conceptual, not positional.** A concern may hold more than one
region of the file (`threads` holds two, split by `admin-users`), because
making the regions contiguous would mean moving code, which is the split this
row explicitly is not. When the split does land, each row below is one
candidate module.

| Sub-owner | Owns | Never contains | Items |
|---|---|---|---|
| `session` | The session-bootstrap response and the feature flags it carries | A durable read — bootstrap must stay cheap and non-blocking | `GLOBAL_AUTO_APPROVE_FEATURE_TIMEOUT`, `WebUiV2SessionResponse`, `WebUiV2Features`, `get_session`, `global_auto_approve_enabled` |
| `threads` | Thread lifecycle, message send, and timeline/thread reads | Run control (that is `runs`) or transport (that is `streaming`) | `create_thread`, `delete_thread`, `session_channel_message`, `get_timeline`, `TimelineQuery`, `list_threads`, `ListThreadsQuery` |
| `notifications` | Durable notification-inbox listing and lifecycle mutations, including route-edge query/path parsing | External-channel preferences, enrollment, or delivery — those are `outbound` | `list_notifications`, `ListNotificationsQuery`, `NotificationPath`, `mark_notification_read`, `mark_all_notifications_read`, `archive_notification` |
| `admin-users` | Admin user CRUD, role/status, and per-user secrets; parsing `{user_id}`/`{handle}` into domain types at the edge | Authorization logic — the service enforces admin authorization and last-admin protection | `parse_admin_user_id`, `parse_admin_secret_handle`, `read_admin_user_secret`, `admin_list_users`, `admin_create_user`, `admin_get_user`, `admin_update_user`, `admin_delete_user`, `admin_set_user_status`, `admin_set_user_role`, `admin_list_user_secrets`, `admin_put_user_secret`, `admin_delete_user_secret` |
| `workspace-fs` | Project-file and mount-catalog reads, and the workspace path-scoping rules that keep a served path inside its projection | Attachment download (that is `attachments`) | `PROJECT_FS_ROOT`, `ProjectFsQuery`, `list_project_files`, `stat_project_file`, `read_project_file`, `project_fs_download_response`, `FsBrowseQuery`, `list_fs_mounts`, `browse_fs_dir`, `stat_fs_path`, `read_fs_file`, `workspace_scoped_projection_required`, `workspace_projection_for`, `workspace_served_path`, `strip_workspace_prefix`, `project_fs_list_path`, `require_project_fs_path`, `index_project_files` |
| `projects` | Project CRUD and project membership | Project *files* — those are `workspace-fs` | `ListProjectsQuery`, `list_projects`, `create_project`, `get_project`, `update_project`, `delete_project`, `list_project_members`, `add_project_member`, `update_project_member`, `remove_project_member`, `read_project_member` |
| `attachments` | Thread-bound uploads, attachment downloads and filename sanitizing | A filesystem path rule — that is `workspace-fs` | `MAX_DOWNLOAD_FILENAME_BYTES`, `sanitized_download_filename`, `get_attachment`, `attachment_chunk` |
| `streaming` | The live transport and everything that shapes a frame: SSE poll/keepalive tuning, capacity and concurrency rejection, cursor tokens, and the envelope→event mapping | A product decision — a stream carries what the surface already produced | `SSE_POLL_INTERVAL`, `SSE_IDLE_POLL_MAX_INTERVAL`, `SSE_KEEPALIVE_INTERVAL`, `LAST_EVENT_ID_HEADER`, `sse_poll_interval_for_idle_polls`, `stream_events`, `sse_capacity_rejected`, `sse_concurrency_exhausted`, `StreamEventsQuery`, `stream_connection_id`, `SseErrorPayload`, `webchat_sse_event_from_envelope`, `sse_event_of`, `sse_error_event`, `sse_keep_alive_event`, `build_sse_stream`, `parse_cursor_token`, `cursor_token` |
| `runs` | Run control: cancel, retry, and gate resolution | Anything that reads a run — that is `threads` or `streaming` | `cancel_run`, `CancelRunPath`, `resolve_gate`, `ResolveGatePath`, `retry_run`, `RetryRunPath` |
| `commands` | The product command surface: listing and executing | A command *constant* — those are `ironclaw_assistant`'s frozen inventory | `list_commands`, `ExecuteCommandBody`, `execute_command` |
| `automations` | Automation listing and lifecycle (run/pause/resume/rename/delete) and the person's screen-reads switch | Trigger evaluation — that is the triggers domain | `list_automations`, `run_automation`, `pause_automation`, `resume_automation`, `rename_automation`, `delete_automation`, `automation_screen_reads`, `AutomationScreenReadsBody`, `ListAutomationsQuery` |
| `suggestions` | Suggestion snapshot reads and generation/start/dismiss actions | Suggestion orchestration and durable state — those belong behind `ProductSurface` | `SUGGESTIONS_MAX_RETRY_AFTER_SECONDS`, `list_suggestions`, `generate_suggestions`, `start_suggestion`, `dismiss_suggestion` |
| `traces` | Trace credits, account traces, the account login link, and hold authorization | Trace *content* — that is `ironclaw_trace_commons` | `trace_credits`, `trace_account_traces`, `trace_account_login_link`, `authorize_trace_hold` |
| `outbound` | Outbound notification channels, delivery targets, the generic host-owned delivery-registration surface, and its capability-failure→HTTP classification | Delivery itself — the host owns the coordinator; channel-specific enrollment parsing belongs in the channel package | `get_notification_channels`, `set_notification_channels`, `CapabilityFailureHttpClass`, `capability_failure_http_class`, `capability_failure_bad_request`, `capability_forbidden`, `capability_unavailable`, `capability_resolution_succeeded`, `parse_thread_id_for_response`, `list_outbound_delivery_targets`, `notification_setup_status`, `notification_setup_enable`, `notification_setup_disable` |
| `skills` | Skill discovery, install/update/remove, content reads, auto-activation, and listing management (usage view, pins) | Skill *selection* — that is `ironclaw_skills` | `list_skills`, `search_skills`, `install_skill`, `get_skill_content`, `update_skill`, `remove_skill`, `set_skill_auto_activate`, `set_auto_activate_learned`, `get_skill_listing`, `set_skill_listing_pin`, `skill_mutation_succeeded`, `SkillPath`, `SearchSkillsBody`, `InstallSkillBody`, `UpdateSkillBody`, `SetSkillAutoActivateBody`, `SetSkillListingPinBody` |
| `extensions` | Extension listing, registry browse, install/import/remove, hosted-MCP registration, the setup handshake, and the lifecycle response projections | Admin *configuration* of an installed extension — that is `admin-config` | `list_extensions`, `list_extension_registry`, `install_extension`, `register_hosted_mcp_extension`, `import_extension`, `ironhub_deliver_install`, `remove_extension`, `grant_extension_consent`, `extension_lifecycle_mutation_succeeded`, `extension_install_succeeded`, `membership_is_visible`, `membership_landed_pending_setup`, `ensure_extension_inventory_readback`, `extension_action_completed`, `get_extension_setup`, `setup_extension`, `extension_lifecycle_activity_id`, `ExtensionPackagePath`, `InstallExtensionBody`, `RegisterHostedMcpBody`, `RegisterHostedMcpResponse`, `bounded_hosted_mcp_name`, `RemoveExtensionBody`, `GrantExtensionConsentBody`, `extension_package_ref_for_request` |
| `admin-config` | Per-extension admin configuration: read, replace, idempotency, and its failure projections | Extension lifecycle — that is `extensions` | `ADMIN_CONFIGURATION_IDEMPOTENCY_KEY_MAX_BYTES`, `require_operator_webui_config`, `ExtensionAdminConfigurationPath`, `ExtensionAdminConfigurationValue`, `ReplaceExtensionAdminConfigurationBody`, `ReplaceExtensionAdminConfigurationInput`, `list_extension_admin_configuration`, `replace_extension_admin_configuration`, `query_extension_admin_configuration`, `select_extension_admin_configuration_group`, `admin_configuration_activity_id`, `admin_configuration_conflict`, `admin_configuration_done_failure`, `admin_configuration_blocked` |
| `dispatch` | The shared `ProductSurface` call shapes every other owner goes through: invoke/query/page helpers, the generic activity-id derivation, and idempotency/client-action-id validation | A route-specific decision — those belong to the owner that made them | `CLIENT_ACTION_ID_MAX_BYTES`, `product_surface_input`, `invoke_product_capability`, `invoke_product_capability_with_activity_id`, `invoke_product_command`, `product_capability_activity_id`, `product_surface_activity_id`, `query_product_view`, `query_product_page`, `decode_product_outbound_events`, `validate_idempotency_key`, `parse_client_action_id` |
| `operator` | The operator console: first-run setup, tool settings, operator config keys, diagnostics, status, logs, and service lifecycle | LLM provider administration — that is `llm-admin` | `SETTINGS_TOOLS_AUTO_APPROVE_KEY`, `SETTINGS_TOOL_CONFIG_PREFIX`, `SETTINGS_TOOL_CAPABILITY_ID_MAX_BYTES`, `get_operator_setup`, `query_operator_setup_response`, `run_operator_setup`, `list_settings_tools`, `SettingsToolsAutoApproveRequest`, `set_settings_tools_auto_approve`, `SettingsToolPermissionPath`, `SettingsToolPermissionRequest`, `set_settings_tool_permission`, `validate_settings_tool_capability_id`, `validate_settings_tool_config_response`, `list_operator_config`, `OperatorConfigKeyPath`, `OPERATOR_CONFIG_KEY_MAX_BYTES`, `OPERATOR_CONFIG_RESERVED_VALIDATE_KEY`, `validate_operator_config_key`, `operator_config_key_error`, `query_operator_config_key_response`, `get_operator_config_key`, `set_operator_config_key`, `reject_reserved_operator_config_key`, `validate_operator_config`, `ConfigSyncManifestQuery`, `config_sync_manifest`, `config_sync_export`, `config_sync_apply`, `handlers/devices.rs::device_roles`, `handlers/devices.rs::offer_device_roles`, `get_operator_diagnostics`, `get_operator_status`, `query_operator_logs`, `query_logs`, `run_operator_service_lifecycle` |
| `llm-admin` | LLM provider administration, tenant user-model policy/catalog, caller-scoped model preference, and the provider login flows: config snapshot, upsert/delete, active-model selection, connection test, model listing, NEAR AI and Codex login | Anything that *calls* a model | `LlmProviderPath`, `get_user_model_catalog`, `query_user_model_catalog`, `set_user_model_policy`, `get_user_model_preference`, `query_user_model_preference`, `set_user_model_preference`, `get_llm_config`, `query_llm_config_snapshot`, `upsert_llm_provider`, `delete_llm_provider`, `set_active_llm`, `test_llm_connection`, `list_llm_models`, `start_nearai_login`, `complete_nearai_wallet_login`, `start_codex_login` |
| `run-artifact` | Run and thread artifact reads — already its own file, the one seam plan #5985 has taken so far | Anything not artifact-shaped | `handlers/run_artifact.rs::RunArtifactPath`, `handlers/run_artifact.rs::ThreadArtifactPath`, `handlers/run_artifact.rs::AdminThreadScrapeListQuery`, `handlers/run_artifact.rs::AdminThreadScrapeThreadPath`, `handlers/run_artifact.rs::AdminThreadScrapeRunPath`, `handlers/run_artifact.rs::query_single`, `handlers/run_artifact.rs::get_run_artifact`, `handlers/run_artifact.rs::get_thread_artifact`, `handlers/run_artifact.rs::admin_list_thread_scrape_threads`, `handlers/run_artifact.rs::admin_get_thread_scrape_artifact`, `handlers/run_artifact.rs::admin_get_thread_scrape_run_artifact` |
| `orchestrator` | Orchestrator reads and mutations: a thread's delegated tasks, task status/cancel, the durable thread queue, runs, per-turn telemetry, the context-window breakdown, the provider/model route, this host's coding-agent CLI updates (operator only), lineage, fork, merge-back, the thread's git worktree, sending the thread to a linked environment, and continuing it on another of the owner's computers (export, arrival, moved mark) — its own file, each handler one `ironclaw_product_contracts::orchestration` descriptor | Turn submission or run control (that is `runs`) | `handlers/orchestrator.rs::thread_view`, `handlers/orchestrator.rs::orchestrator_thread_tasks`, `handlers/orchestrator.rs::orchestrator_thread_queue`, `handlers/orchestrator.rs::orchestrator_thread_lineage`, `handlers/orchestrator.rs::orchestrator_thread_runs`, `handlers/orchestrator.rs::orchestrator_thread_telemetry`, `handlers/orchestrator.rs::orchestrator_thread_context`, `handlers/orchestrator.rs::orchestrator_thread_route`, `handlers/orchestrator.rs::orchestrator_providers`, `handlers/orchestrator.rs::orchestrator_providers_rescan`, `handlers/orchestrator.rs::cli_updates_status`, `handlers/orchestrator.rs::cli_updates_check`, `handlers/orchestrator.rs::cli_update_start`, `handlers/orchestrator.rs::cli_update_cancel`, `handlers/orchestrator.rs::OrchestratorRouteBody`, `handlers/orchestrator.rs::orchestrator_thread_route_set`, `handlers/orchestrator.rs::orchestrator_task`, `handlers/orchestrator.rs::OrchestratorCancelBody`, `handlers/orchestrator.rs::orchestrator_task_cancel`, `handlers/orchestrator.rs::OrchestratorQueueBody`, `handlers/orchestrator.rs::orchestrator_queue_mutate`, `handlers/orchestrator.rs::OrchestratorForkBody`, `handlers/orchestrator.rs::orchestrator_thread_fork`, `handlers/orchestrator.rs::OrchestratorMergeBackBody`, `handlers/orchestrator.rs::orchestrator_thread_merge_back`, `handlers/orchestrator.rs::OrchestratorOffloadBody`, `handlers/orchestrator.rs::orchestrator_thread_offload`, `handlers/orchestrator.rs::ThreadMoveExportBody`, `handlers/orchestrator.rs::thread_move_export`, `handlers/orchestrator.rs::ThreadMoveDoneBody`, `handlers/orchestrator.rs::thread_move_done`, `handlers/orchestrator.rs::thread_move_import`, `handlers/orchestrator.rs::OrchestratorWorktreeBody`, `handlers/orchestrator.rs::orchestrator_thread_worktree`, `handlers/orchestrator.rs::orchestrator_thread_action` |
| `profiles` | Stage 3 profiles: list/read/create/update/archive the caller's profiles, read a profile folder's logo, create a thread on one, and the one-time Hermes import — its own file, each handler one `ironclaw_product_contracts::profiles` descriptor | Thread lifecycle without a profile (that is `threads`) | `handlers/profiles.rs::profiles_list`, `handlers/profiles.rs::profile_get`, `handlers/profiles.rs::profile_icon`, `handlers/profiles.rs::profile_create`, `handlers/profiles.rs::profile_create_fresh`, `handlers/profiles.rs::profile_update`, `handlers/profiles.rs::profile_delete`, `handlers/profiles.rs::ProfileThreadBody`, `handlers/profiles.rs::profile_thread_create`, `handlers/profiles.rs::profiles_import_hermes`, `handlers/profiles.rs::profiles_cloud`, `handlers/profiles.rs::ProfileCloudBody`, `handlers/profiles.rs::profile_cloud_set` |
| `schedules` | Schedules (`t3_schedule` rows, agent- or desktop-made): list, preview, create/update/delete/run, and a webhook's signing-secret rotation and explicit reveal, and a script schedule's runs — its own file, each handler one `ironclaw_product_contracts::orchestration` descriptor | Trigger automations (that is `automations`) | `handlers/schedules.rs::ScheduleBody`, `handlers/schedules.rs::mutate`, `handlers/schedules.rs::schedules_list`, `handlers/schedules.rs::schedule_preview`, `handlers/schedules.rs::schedule_create`, `handlers/schedules.rs::schedule_update`, `handlers/schedules.rs::schedule_delete`, `handlers/schedules.rs::schedule_run`, `handlers/schedules.rs::schedule_rotate_secret`, `handlers/schedules.rs::schedule_secret`, `handlers/schedules.rs::ScheduleRunsQuery`, `handlers/schedules.rs::schedule_runs` |
| `usage` | Subscription usage windows and the coding CLIs' token history for the Usage page (CLI-login 5-hour/weekly windows, coding-plan quotas, per-day token totals) — its own file, two `ironclaw_product_contracts::usage` descriptors | Per-thread context/TPS telemetry (that is the thread telemetry route) | `handlers/usage.rs::usage_report`, `handlers/usage.rs::UsageHistoryQuery`, `handlers/usage.rs::usage_history` |
| `memory` | The Memory page — the caller's local memory documents (tree, read, search, conflict-aware save, archive) and their Supermemory account (binding status, captured documents, search, delete a document, forget a memory), and the local knowledge wiki (status, scaffold) — plus the read-only hook inventory; its own file, each handler one `ironclaw_product_contracts::memory_page` / `hooks_catalog` descriptor | Chat-history search (that is the thread search route) and any automatic memory writing | `handlers/memory.rs::view`, `handlers/memory.rs::memory_tree`, `handlers/memory.rs::MemoryPathQuery`, `handlers/memory.rs::memory_document`, `handlers/memory.rs::MemorySearchQuery`, `handlers/memory.rs::memory_search`, `handlers/memory.rs::memory_write`, `handlers/memory.rs::memory_archive`, `handlers/memory.rs::SupermemoryQuery`, `handlers/memory.rs::supermemory_status`, `handlers/memory.rs::supermemory_documents`, `handlers/memory.rs::supermemory_search`, `handlers/memory.rs::supermemory_delete_document`, `handlers/memory.rs::supermemory_forget`, `handlers/memory.rs::memory_wiki_status`, `handlers/memory.rs::memory_wiki_init`, `handlers/memory.rs::hooks_catalog` |
| `keys` | Settings → Keys — the deployment's service API keys (list with stored/importable status, set after a verification call, import a copy another local agent tool holds, remove); operator-only, its own file, each handler one `ironclaw_product_contracts::service_keys` descriptor; no response carries a key | Model-provider keys (that is `llm-admin`) and plugin credentials (that is `extensions`) | `handlers/keys.rs::body`, `handlers/keys.rs::service_keys_list`, `handlers/keys.rs::service_key_set`, `handlers/keys.rs::service_key_import`, `handlers/keys.rs::service_key_remove` |
| `plugin_ui` | Plugin UI slots — list the caller's slots and render one (optionally after a UI event); its own file, each handler one `ironclaw_product_contracts::plugin_ui` view, plus the two route-only request bodies | Tree validation, slot resolution, and the render bound (all behind the surface in `ironclaw_assistant::plugin_ui`) and any extension lifecycle | `handlers/plugin_ui.rs::PluginUiRenderBody`, `handlers/plugin_ui.rs::PluginUiEventBody`, `handlers/plugin_ui.rs::render`, `handlers/plugin_ui.rs::plugin_ui_slots`, `handlers/plugin_ui.rs::plugin_ui_render`, `handlers/plugin_ui.rs::plugin_ui_event` |
| `extension-settings` | Package-declared user settings of an active extension: list them with the caller's values, set one value (validated against the manifest declaration; a misfit answers the validation error body plus a plain `reason`); its own file, each handler one `ironclaw_product_contracts::extension_settings` descriptor | Credentials or secrets of any kind (that is the extension setup/credential surface) and operator `[admin_configuration]` | `handlers/extension_settings.rs::ExtensionSettingsPath`, `handlers/extension_settings.rs::ExtensionSettingPath`, `handlers/extension_settings.rs::extension_settings_list`, `handlers/extension_settings.rs::extension_setting_set` |
| `computer-use` | A thread's computer-use session (state + latest screenshot frame), its Stop / take over / hand back, and the live view (every session of the caller, one window's picture), and the engine plugin's state and install / switch / remove — its own file, one `ironclaw_product_contracts::computer_use` descriptor each | Running a computer-use action (that is an approval-gated capability, never a route) | `handlers/computer_use.rs::ComputerUseSessionQuery`, `handlers/computer_use.rs::computer_use_session`, `handlers/computer_use.rs::ComputerUseControlBody`, `handlers/computer_use.rs::computer_use_control`, `handlers/computer_use.rs::ComputerUseStateQuery`, `handlers/computer_use.rs::computer_use_state`, `handlers/computer_use.rs::ComputerUseFrameQuery`, `handlers/computer_use.rs::computer_use_frame`, `handlers/computer_use.rs::computer_use_readiness`, `handlers/computer_use.rs::computer_use_plugin`, `handlers/computer_use.rs::computer_use_plugin_action` |
| `thread-repo` | A thread's repository and console on the backend's machine for a remote client: git status/diff/log/commit reads, stage/unstage/discard/checkpoint/undo changes, and one console command at a time with its output after a cursor — its own file, one `ironclaw_product_contracts::thread_repo` descriptor each, operator-only | Choosing the folder (the thread's own, resolved behind `ProductSurface`) or running git/a process (that is the orchestrator behind `ProductSurface`) | `handlers/thread_repo.rs::ThreadGitParams`, `handlers/thread_repo.rs::thread_git`, `handlers/thread_repo.rs::thread_git_change`, `handlers/thread_repo.rs::ThreadConsoleParams`, `handlers/thread_repo.rs::thread_console`, `handlers/thread_repo.rs::thread_console_control` |
| `inbox` | The v2 inbox and goals: the caller's joined inbox list (strong `ETag` over its exact bytes, `304` on a matching `If-None-Match`; gzipped like every v2 JSON answer when the client asks; a mark answers with the list under the same `ETag`), the caller-scoped inbox invalidation SSE stream (`GET /api/webchat/v2/inbox/events`, `{"kind":"inbox_changed"}`, 25 s keep-alive comment, 250 ms coalescing in `ironclaw_assistant::inbox_hints`), one lifecycle mark (pin/snooze/settle/visit, or `mark_side_chat` with `side_chat_of` / `unmark_side_chat`: the row then carries `side_chat_of` and clients keep it out of the inbox list) on a thread, a thread's goal read/write, and the background-task models, terminal session import — its own file, each handler one `ironclaw_product_contracts::inbox` descriptor | The plain thread list (that is `threads`) | `handlers/inbox.rs::INBOX_SSE_KEEPALIVE_INTERVAL`, `handlers/inbox.rs::inbox_list`, `handlers/inbox.rs::json_with_etag`, `handlers/inbox.rs::inbox_events`, `handlers/inbox.rs::build_inbox_sse_stream`, `handlers/inbox.rs::InboxMutateBody`, `handlers/inbox.rs::inbox_mutate`, `handlers/inbox.rs::thread_goal`, `handlers/inbox.rs::ThreadGoalBody`, `handlers/inbox.rs::thread_goal_set`, `handlers/inbox.rs::task_models_get`, `handlers/inbox.rs::task_models_set`, `handlers/inbox.rs::session_import_status`, `handlers/inbox.rs::session_import_projects`, `handlers/inbox.rs::session_import_run` |
| `history` | History search across the caller's past chats: discover/scroll/read/browse inferred from the query parameters — its own file, one `ironclaw_product_contracts::history` descriptor | Thread listing (that is `threads`) or a thread's timeline | `handlers/history.rs::history_search` |
| `mission` | Mission Control gateway endpoints for the native desktop app (`mission.map` with the inbox list's `ETag`/`304`, `mission.attention`, `mission.ledger`, `mission.events` SSE, attention marks, per-project read/settle/undo, guarded project start, days and words kept for the person, Nova persistent thread, UI present directives) — its own file, each handler one `ironclaw_product_contracts::mission` descriptor | Classic inbox (`inbox`) and individual thread timelines (`threads`) | `handlers/mission.rs::MISSION_SSE_KEEPALIVE_INTERVAL`, `handlers/mission.rs::MISSION_HINT_EVENT_NAME`, `handlers/mission.rs::mission_map`, `handlers/mission.rs::mission_attention`, `handlers/mission.rs::mission_ledger`, `handlers/mission.rs::mission_events`, `handlers/mission.rs::build_mission_sse_stream`, `handlers/mission.rs::mission_nova_model`, `handlers/mission.rs::mission_nova_model_set`, `handlers/mission.rs::mission_attention_mark`, `handlers/mission.rs::mission_project_read`, `handlers/mission.rs::mission_project_settle`, `handlers/mission.rs::mission_start`, `handlers/mission.rs::mission_keep`, `handlers/mission.rs::mission_nova_thread`, `handlers/mission.rs::mission_present`, `handlers/mission.rs::app_settings_answer` |

Four placement calls worth stating, because each is an item whose *name*
suggests one owner and whose *use* is another:

- **`*_activity_id` helpers split two ways.** `product_capability_activity_id`
  and `product_surface_activity_id` are `dispatch` (they are the generic
  identity every owner reaches). `extension_lifecycle_activity_id` and
  `admin_configuration_activity_id` are charged to the concern whose request
  shape they read, because each one knows that concern's fields.
- **A request is an action of its own unless the client names it.** A product
  capability that completed answers the same activity id with its first
  result and does nothing again. The id is therefore fresh for every request,
  and only one that carries the client's own name for the action
  (`client_action_id`, `idempotency_key`) keeps it across retries. Never
  derive it from the input alone: the second "switch it off" would be told
  "done" and change nothing.
- **`capability_failure_http_class` is `outbound`, not `dispatch`**, even though
  the name reads generic: it is the classification the outbound-preferences
  routes introduced and its callers are all in that owner. If a second concern
  starts calling it, it moves to `dispatch` — which is the trigger, stated in
  advance rather than argued later.
- **`get_attachment` is `attachments`, not `workspace-fs`.** Both serve bytes,
  but attachment identity is a thread-scoped ref, not a mount path, and the
  path-scoping rules in `workspace-fs` do not apply to it. Keeping them apart
  is what stops a future path-scoping fix from being assumed to cover
  attachment downloads.

## Thread attachment uploads

The session advertises `attachment_chunk_bytes` separately from the inline
attachment budgets. Desktop and WebChat clients can POST a raw part to
`/api/webchat/v2/threads/{thread_id}/uploads/{upload_id}/{offset}/{total}`
with `X-ZLO-SHA256` containing its lowercase hex digest. The authenticated
transfer policy and extractor bound each body to 4 MiB. The handler delegates
to `attachment.chunk` through the caller's product surface.

The orchestrator checks caller and thread ownership, the upload UUID, the
byte range, the digest and the saved bytes. The response field `next` is
the next verified offset. The final part seals the upload before its
`zlo-upload:<uuid>:<total>` handle can be used as an attachment path in a
message or queue mutation for that thread. Existing inline limits still
apply to inline data. Old clients keep their existing message format.

The browser retains a File in the draft for files over 1 MiB, files outside
the inline format registry, and selections that exceed the inline byte
budget. After the destination thread exists, it uploads one part at a time.
It checks that the session is unchanged before each request. On HTTP origins
without SubtleCrypto it loads a SHA-256 implementation on demand.

## WebChat v2 route surface (folded from `ironclaw_webui_v2`)

Handlers consume only `ironclaw_product_contracts::surface::ProductSurface`. The bearer
middleware (in this crate's `webui_v2_app`) constructs the
`ProductSurfaceCaller`, carries the matched token's `WebUiV2Capabilities`,
and injects both as axum `Extension`s before the handler runs; handlers fail
closed (`500`) if that layer is missing (locked by
`missing_caller_extension_returns_500`).

| Route ID | Method | Pattern | Streaming | Effect path |
|---|---|---|---|---|
| `webui.v2.get_session` | GET | `/api/webchat/v2/session` | — | `ProjectionOnly` |
| `webui.v2.create_thread` | POST | `/api/webchat/v2/threads` | — | `ProductSurface` |
| `webui.v2.list_threads` | GET | `/api/webchat/v2/threads` (`?limit&cursor`) | — | `ProjectionOnly` |
| `webui.v2.list_notifications` | GET | `/api/webchat/v2/notifications` (`?limit&cursor`) | — | `ProductSurface` |
| `webui.v2.mark_notification_read` | POST | `/api/webchat/v2/notifications/{notification_id}/read` | — | `ProductSurface` |
| `webui.v2.mark_all_notifications_read` | POST | `/api/webchat/v2/notifications/read-all` | — | `ProductSurface` |
| `webui.v2.archive_notification` | POST | `/api/webchat/v2/notifications/{notification_id}/archive` | — | `ProductSurface` |
| `webui.v2.delete_thread` | DELETE | `/api/webchat/v2/threads/{thread_id}` | — | `ProductSurface` |
| `webui.v2.session_channel_message` | POST | `/api/webchat/v2/channels/{extension_id}/messages` | — | `TurnCoordinator` |
| `webui.v2.get_timeline` | GET | `/api/webchat/v2/threads/{thread_id}/timeline` (`?limit&cursor`) | — | `ProjectionOnly` |
| `webui.v2.get_run_artifact` | GET | `/api/webchat/v2/threads/{thread_id}/runs/{run_id}/artifact` | — | `ProjectionOnly` |
| `webui.v2.get_thread_artifact` | GET | `/api/webchat/v2/threads/{thread_id}/artifact` | — | `ProjectionOnly` |
| `webui.v2.logs` | GET | `/api/webchat/v2/logs` | — | `ProjectionOnly` |
| `webui.v2.stream_events` | GET | `/api/webchat/v2/threads/{thread_id}/events` | **SSE** | `ProjectionOnly` |
| `webui.v2.cancel_run` / `retry_run` / `resolve_gate` | POST | `…/runs/{run_id}/…` | — | `TurnCoordinator` |
| `webui.v2.list/run/pause/resume/rename/delete_automation` | GET/POST/DELETE | `/api/webchat/v2/automations…` | — | `ProductSurface` |
| `webui.v2.automation_screen_reads` | POST | `/api/webchat/v2/automations/{automation_id}/screen-reads` | — | `ProductSurface` |
| `webui.v2.suggestions.list/generate/start/dismiss` | GET/POST/DELETE | `/api/webchat/v2/suggestions…` | — | `ProductSurface` |
| `webui.v2.list/install/import/remove/get_setup/setup_extension/register_hosted_mcp` | GET/POST | `/api/webchat/v2/extensions…` | — | `ProjectionOnly` / `ProductSurface` |
| `webui.v2.ironhub_deliver_install` | POST | `/api/webchat/v2/ironhub/install` | — | `ProductSurface` |
| `webui.v2.*_llm_*` | GET/POST | `/api/webchat/v2/llm/…` | — | `ProjectionOnly` / `ProductSurface` |
| `webui.v2.settings.list_tools` / `set_tools_auto_approve` / `set_tool_permission` | GET/POST | `/api/webchat/v2/settings/tools…` | — | `ProjectionOnly` / `ProductSurface` |
| `webui.v2.operator.device_roles`, `webui.v2.operator.device_roles_offer` | GET/POST | `/api/webchat/v2/operator/devices/roles` | 16 KiB | `ProjectionOnly` / `ProductSurface`. Which computer Nova runs on and which one the person works from (`ironclaw_product_contracts::device_roles`). Both answer the `MapDevices` this computer holds; a POST body is a `DeviceRoles`, `409` with the held record when a newer choice went before it. Offering the record already held is a `200` |
| `webui.v2.operator.*` (setup, config, config/{key}, validate, diagnostics, status, logs, service) | GET/POST | `/api/webchat/v2/operator/…` | — | `ProjectionOnly` / `ProductSurface` |
| `webui.v2.operator.inspector_*` | GET | `/api/webchat/v2/operator/inspector/threads/{thread_id}/runs/{run_id}[/prompt\|/tools/{activity_id}\|/events]` | `events`: SSE; others — | `ProjectionOnly` |
| `webui.v2.admin.*` (users CRUD, status, role, secrets) | GET/POST/PATCH/PUT/DELETE | `/api/webchat/v2/admin/users…` | — | `ProductSurface` |
| `webui.v2.trace_*` (credit, account, account-login-link, holds/authorize) | GET/POST | `/api/webchat/v2/traces/…` | — | `ProductSurface` |
| `webui.v2.notification_setup_status` | GET | `/api/webchat/v2/channels/{extension_id}/notifications` | — | `ProductSurface` |
| `webui.v2.notification_setup_enable` / `notification_setup_disable` | POST | `/api/webchat/v2/channels/{extension_id}/notifications/{enable,disable}` | — | `ProductSurface` |
| `webui.v2.orchestrator.thread_tasks` | GET | `/api/webchat/v2/threads/{thread_id}/tasks` | — | `ProductSurface` |
| `webui.v2.orchestrator.task` | GET | `/api/webchat/v2/tasks/{task_id}` | — | `ProductSurface` |
| `webui.v2.orchestrator.task_cancel` | POST | `/api/webchat/v2/tasks/{task_id}/cancel` | — | `ProductSurface` |
| `webui.v2.orchestrator.thread_queue` / `queue_mutate` | GET/POST | `/api/webchat/v2/threads/{thread_id}/queue` | — | `ProductSurface` |
| `webui.v2.orchestrator.thread_runs` | GET | `/api/webchat/v2/threads/{thread_id}/runs` | — | `ProductSurface` |
| `webui.v2.orchestrator.thread_telemetry` | GET | `/api/webchat/v2/threads/{thread_id}/telemetry` | — | `ProductSurface` |
| `webui.v2.orchestrator.thread_context` | GET | `/api/webchat/v2/threads/{thread_id}/context` | — | `ProductSurface` |
| `webui.v2.orchestrator.thread_lineage` | GET | `/api/webchat/v2/threads/{thread_id}/lineage` | — | `ProductSurface` |
| `webui.v2.orchestrator.thread_fork` | POST | `/api/webchat/v2/threads/{thread_id}/fork` | — | `ProductSurface` |
| `webui.v2.orchestrator.thread_merge_back` | POST | `/api/webchat/v2/threads/{thread_id}/merge-back` | — | `ProductSurface` |
| `webui.v2.orchestrator.thread_worktree` | POST | `/api/webchat/v2/threads/{thread_id}/worktree` | — | `ProductSurface` |
| `webui.v2.orchestrator.thread_offload` | POST | `/api/webchat/v2/threads/{thread_id}/offload` | — | `ProductSurface` |
| `webui.v2.orchestrator.thread_move_export` | POST | `/api/webchat/v2/threads/{thread_id}/move/export` | — | `ProductSurface` |
| `webui.v2.orchestrator.thread_move_done` | POST | `/api/webchat/v2/threads/{thread_id}/move/done` | — | `ProductSurface` |
| `webui.v2.orchestrator.thread_move_import` | POST | `/api/webchat/v2/thread-arrivals` | — | `ProductSurface` |
| `webui.v2.orchestrator.thread_git` | GET | `/api/webchat/v2/threads/{thread_id}/git` | `?view=status\|diff\|log\|commit&scope=working\|staged\|unstaged\|turn&path=&limit=&sha=` | `ProductSurface` (operator only: 403 otherwise) — the thread's own repository on the backend; patches ≤ 2 MiB, ≤ 2 000 status entries, ≤ 500 commits; git with hooks/fsmonitor/network off |
| `webui.v2.orchestrator.thread_git_change` | POST | `/api/webchat/v2/threads/{thread_id}/git` | body `{action: stage\|unstage (paths ≤ 500), discard (path), checkpoint, undo_turn, keep_turn}` (≤ 256 KiB) | `ProductSurface` (operator only) — repository-relative paths only; answers `{status, note?}`, the status read back after the change |
| `webui.v2.orchestrator.thread_console` | GET | `/api/webchat/v2/threads/{thread_id}/console` | `?after=` | `ProductSurface` (operator only) — `{available, folder?, running, command?, exit_code?, lines, next, dropped}`; `available: false` unless the deployment gives the agent a host shell (local host process backend) |
| `webui.v2.orchestrator.thread_console_control` | POST | `/api/webchat/v2/threads/{thread_id}/console` | body `{action: start (command ≤ 8 KiB), cancel, clear}` | `ProductSurface` (operator only) — one command per thread in its folder through the host process port (scrubbed env); cancel/timeout/shutdown kill its process tree; `console_unavailable` where there is no host shell |
| `webui.v2.orchestrator.thread_action` | POST | `/api/webchat/v2/threads/{thread_id}/action` | — | `ProductSurface` |
| `webui.v2.profiles.list` / `create` | GET/POST | `/api/webchat/v2/profiles` | — | `ProductSurface` |
| `webui.v2.profiles.get` / `update` / `delete` | GET/POST/DELETE | `/api/webchat/v2/profiles/{profile_id}` | — | `ProductSurface` |
| `webui.v2.profiles.thread_create` | POST | `/api/webchat/v2/profiles/{profile_id}/threads` | — | `ProductSurface` |
| `webui.v2.profiles.import_hermes` | POST | `/api/webchat/v2/profiles/import/hermes` | — | `ProductSurface` |
| `webui.v2.profiles.create_fresh` | POST | `/api/webchat/v2/profiles/create/fresh` | body as `create` | `ProductSurface` — create only under an id no profile has had (an archived one answers `profile_exists` instead of coming back); two segments so an older gateway answers 404 rather than updating a profile |
| `webui.v2.profiles.icon` | GET | `/api/webchat/v2/profiles/{profile_id}/icon` | — | `ProductSurface` — the logo in the profile's folder (`ProfileIcon`: MIME, base64 bytes, revision), found as t3code finds a project favicon and kept inside the folder; `no_profile_icon` when there is none. An older gateway answers 404 and the app draws the profile's letters |
| `webui.v2.profiles.cloud` | GET | `/api/webchat/v2/profiles/cloud/status` | — | `ProductSurface` (operator only: 403 otherwise) — for every active profile its provider's cloud, whether the person allowed it, what stands in the way, what allowing it means and where it would run (`ProfileCloudListResponse`); an older gateway answers 404 |
| `webui.v2.profiles.cloud_set` | POST | `/api/webchat/v2/profiles/{profile_id}/cloud` | body `{allow, cloud?, folder?, destination?}` | `ProductSurface` (operator only) — the person's own answer, kept on this computer and in no profile setting; allowing names the cloud and folder they were shown (`cloud_changed` when either changed, `cloud_not_allowed` with the reason) and answers the profile's `ProfileCloud` |
| `webui.v2.schedules.list` / `create` | GET/POST | `/api/webchat/v2/schedules` | — | `ProductSurface` |
| `webui.v2.schedules.preview` | POST | `/api/webchat/v2/schedules/preview` | — | `ProductSurface` |
| `webui.v2.schedules.update` / `delete` | POST/DELETE | `/api/webchat/v2/schedules/{schedule_id}` | — | `ProductSurface` |
| `webui.v2.schedules.run` | POST | `/api/webchat/v2/schedules/{schedule_id}/run` | — | `ProductSurface` |
| `webui.v2.schedules.rotate_secret` | POST | `/api/webchat/v2/schedules/{schedule_id}/rotate-secret` | — | `ProductSurface` |
| `webui.v2.schedules.secret` | GET | `/api/webchat/v2/schedules/{schedule_id}/secret` | — | `ProductSurface` (answer carries the webhook secret; explicit reveal only) |
| `webui.v2.schedules.runs` | GET | `/api/webchat/v2/schedules/{schedule_id}/runs` | — | `ProductSurface` (`limit`: default 50, at most 200) |
| `webui.v2.usage.report` | GET | `/api/webchat/v2/usage` | — | `ProductSurface` |
| `webui.v2.usage.history` | GET | `/api/webchat/v2/usage/history` | `?days=` (1-90, default 30) | `ProductSurface` |
| `webui.v2.memory.tree` / `write` | GET/POST | `/api/webchat/v2/memory/documents` | POST body `{path, content, expected_content_hash?}` (≤ 1 MiB) | `ProductSurface` |
| `webui.v2.memory.document` | GET | `/api/webchat/v2/memory/documents/content` | `?path=` | `ProductSurface` |
| `webui.v2.memory.archive` | POST | `/api/webchat/v2/memory/documents/archive` | body `{path, expected_content_hash}` | `ProductSurface` |
| `webui.v2.memory.search` | GET | `/api/webchat/v2/memory/search` | `?q=&limit=` | `ProductSurface` |
| `webui.v2.memory.supermemory.status` | GET | `/api/webchat/v2/memory/supermemory` | `?profile_id=` | `ProductSurface` |
| `webui.v2.memory.supermemory.documents` | GET | `/api/webchat/v2/memory/supermemory/documents` | `?profile_id=&container=&page=&limit=` | `ProductSurface` |
| `webui.v2.memory.supermemory.search` | GET | `/api/webchat/v2/memory/supermemory/search` | `?q=&profile_id=&container=&limit=` | `ProductSurface` |
| `webui.v2.memory.supermemory.delete_document` | POST | `/api/webchat/v2/memory/supermemory/documents/delete` | body `{profile_id?, id}` | `ProductSurface` |
| `webui.v2.memory.supermemory.forget` | POST | `/api/webchat/v2/memory/supermemory/memories/forget` | body `{profile_id?, container, id}` | `ProductSurface` |
| `webui.v2.memory.wiki.status` | GET | `/api/webchat/v2/memory/wiki` | — | `ProductSurface` (`memory.wiki.status`) — `{available, initialized, pages}` for the caller's `wiki/` |
| `webui.v2.memory.wiki.init` | POST | `/api/webchat/v2/memory/wiki/init` | body `{}` | `ProductSurface` (`memory.wiki.init`) — scaffolds `wiki/SCHEMA.md`, `index.md`, `log.md` with atomic creates (never overwrites); answers `{created, kept, status}` read back |
| `webui.v2.service_keys.list` / `set` | GET/POST | `/api/webchat/v2/keys` | POST body `{id, value}` (≤ 16 KiB) | `ProductSurface` (`service_keys.*`), operator-only — list `{keys: [{id, label, purpose, docs_url?, stored, import_from?}]}`; set verifies with the service before storing (a rejected key is a `value` validation error and is not stored), reads back, answers `{id, stored, check: verified\|unverified\|not_checked}` |
| `webui.v2.service_keys.import` | POST | `/api/webchat/v2/keys/import` | body `{id}` | `ProductSurface`, operator-only — stores the copy `import_from` names, verified the same way; `404` when none is found |
| `webui.v2.service_keys.remove` | POST | `/api/webchat/v2/keys/remove` | body `{id}` | `ProductSurface`, operator-only — answers `{id, stored}` read back |
| `webui.v2.hooks.catalog` | GET | `/api/webchat/v2/hooks` | — | `ProductSurface` |
| `webui.v2.plugin_ui.slots` | GET | `/api/webchat/v2/plugin-ui/slots` | — | `ProductSurface` (`plugin_ui.slots`) — `{slots: [{extension_id, slot_id, slot, title, icon}]}`: the `[[ui.slots]]` of extensions that are active and visible to the caller (installation owner) |
| `webui.v2.plugin_ui.render` | POST | `/api/webchat/v2/plugin-ui/render` | body `{extension_id, slot_id, context: {thread_id}}` (≤ 32 KiB; read rate budget) | `ProductSurface` (`plugin_ui.render`) — invokes the slot's side-effect-free render tool with `product` origin through the capability path (≤ 5 s, nothing persisted) and answers `{tree}` (a validated `reborn.plugin_ui.v1` node) or `{error: "<plain reason>"}`; an unlisted slot is `404` |
| `webui.v2.plugin_ui.event` | POST | `/api/webchat/v2/plugin-ui/event` | body `{extension_id, slot_id, context, action, payload}` (payload ≤ 16 KiB) | `ProductSurface` (`plugin_ui.render` with an event) — re-renders the slot after a node's `action`; same `{tree}` / `{error}` answer |
| `webui.v2.extensions.settings.list` | GET | `/api/webchat/v2/extensions/{extension_id}/settings` | — | `ProductSurface` |
| `webui.v2.extensions.settings.set` | PUT | `/api/webchat/v2/extensions/{extension_id}/settings/{setting_id}` | body `{value}`; a misfit answers the validation body plus `reason` | `ProductSurface` |
| `webui.v2.computer_use.session` | GET | `/api/webchat/v2/threads/{thread_id}/computer-use` | — | `ProductSurface` |
| `webui.v2.computer_use.control` | POST | `/api/webchat/v2/threads/{thread_id}/computer-use` | — | `ProductSurface` |
| `webui.v2.computer_use.state` | GET | `/api/webchat/v2/computer-use` | `?viewer=` | `ProductSurface` |
| `webui.v2.computer_use.frame` | GET | `/api/webchat/v2/threads/{thread_id}/computer-use/frame` | `?window_id=&width=&fps=&after_seq=` | `ProductSurface` |
| `webui.v2.computer_use.readiness` | GET | `/api/webchat/v2/computer-use/readiness` | — | `ProductSurface` (operator only: 403 otherwise) — this host's engine and macOS Accessibility / Screen Recording preflight for the process that drives it, never prompted; `{platform, engine, accessibility, screen_recording, ready}` |
| `webui.v2.index_project_files` | GET | `/api/webchat/v2/threads/{thread_id}/files/index` | — | `ProductSurface` (`project_fs_index`) — the thread workspace's files and folders relative to `/workspace` (hidden and build folders skipped; ≤5,000 entries, ≤600 folders, ≤12 levels, ≤3 s; `complete` false when cut), built from the thread's own `project_fs_list` listings so ownership, confinement and the sensitive-name filter are that view's. A mention of `/workspace/<path>` resolves on the backend under the caller's workspace folder (`orchestration::mentions`) |
| `webui.v2.inbox.list` | GET | `/api/webchat/v2/inbox` | — | `ProductSurface` |
| `webui.v2.inbox.mutate` | POST | `/api/webchat/v2/inbox/{thread_id}` | — | `ProductSurface` |
| `webui.v2.mission.map` | GET | `/api/webchat/v2/mission/map` | — | `ProductSurface` |
| `webui.v2.mission.attention` | GET | `/api/webchat/v2/mission/attention` | — | `ProductSurface` |
| `webui.v2.mission.ledger` | GET | `/api/webchat/v2/mission/ledger` | `?profile_id=&query=&cursor=&limit=` | `ProductSurface` |
| `webui.v2.mission.events` | GET | `/api/webchat/v2/mission/events` | `?connection_id=&connection_generation=` | `ProjectionOnly` (SSE) |
| `webui.v2.mission.attention_mark` | POST | `/api/webchat/v2/mission/attention/mark` | — | `ProductSurface` |
| `webui.v2.mission.project_read` | POST | `/api/webchat/v2/mission/projects/read` | — | `ProductSurface` |
| `webui.v2.mission.project_settle` | POST | `/api/webchat/v2/mission/projects/settle` | — | `ProductSurface` |
| `webui.v2.mission.start` | POST | `/api/webchat/v2/mission/start` | — | `ProductSurface` |
| `webui.v2.mission.nova_model` | GET | `/api/webchat/v2/mission/nova/model` | — | `ProductSurface` |
| `webui.v2.mission.nova_model_set` | POST | `/api/webchat/v2/mission/nova/model` | — | `ProductSurface` |
| `webui.v2.mission.nova_thread` | POST | `/api/webchat/v2/mission/nova/thread` | — | `ProductSurface` |
| `webui.v2.mission.present` | POST | `/api/webchat/v2/mission/present` | — | `ProductSurface` |
| `webui.v2.app.settings_answer` | POST | `/api/webchat/v2/app/settings/answer` | — | `ProductSurface` |
| `webui.v2.session_import.status` | GET | `/api/webchat/v2/session-imports` | — | `ProductSurface` |
| `webui.v2.session_import.run` | POST | `/api/webchat/v2/session-imports` | — | `ProductSurface` |
| `webui.v2.history.search` | GET | `/api/webchat/v2/history/search` | `?query=&thread_id=&around_message_id=&around_sequence=&limit=&window=&from_sequence=` | `ProductSurface` |
| `webui.v2.task_models.get` | GET | `/api/webchat/v2/llm/task-models` | — | `ProductSurface` |
| `webui.v2.task_models.set` | POST | `/api/webchat/v2/llm/task-models` | — | `ProductSurface` |
| `webui.v2.goals.get` / `set` | GET/POST | `/api/webchat/v2/threads/{thread_id}/goal` | — | `ProductSurface` |

### Orchestrator routes

These routes read and steer the thread orchestrator (`ironclaw_orchestrator`).
Each handler forwards one `ironclaw_product_contracts::orchestration`
descriptor; `ironclaw_assistant::orchestration::OrchestratedProductSurface`
answers it and checks that the authenticated caller (tenant + user) owns the
thread, or the task's parent thread. Not owned or unknown → `404`. Bodies are
JSON objects with `deny_unknown_fields`; responses are the engine's camelCase
documents. A correctable failure (`invalid_request`, `too_many_tasks`,
`no_active_run`, `not_queued`, …) is `200` with
`{"ok": false, "error": <code>, "message": <text>}` so clients can show it.

| Route | Body | Response |
|---|---|---|
| `GET /threads/{thread_id}/tasks` | — | `{threadId, tasks: [TaskView]}` |
| `GET /tasks/{task_id}` | — | `TaskView`; reading a finished result acknowledges its automatic delivery |
| `POST /tasks/{task_id}/cancel` | `{reason?}` | `TaskView` with `cancelRequested: true`; the child and everything it delegated stop |
| `GET /threads/{thread_id}/queue` | — | `{threadId, held, holdReason, items: [{id, text, position, status, createdAt, updatedAt, createdBy}]}` |
| `GET /threads/{thread_id}/telemetry` | — | `{threadId, runtimeId, provider, model, contextUsed, contextMax, contextPct, tps, cacheHitRate, updatedAt}`: the latest turn of any runtime; measurements `null` until reported, `updatedAt` unix ms |
| `POST /threads/{thread_id}/queue` | `{action: add\|edit\|remove\|reorder\|clear\|hold\|release, item_id?, text?, before_id?}` | the queue document (`ok: true`; `queuedId` on add) |
| `GET /threads/{thread_id}/runs` | — | `{threadId, runs: [{ordinal, status, user, reply, toolCalls, runId}], turns: [{runId, status, startedAt, endedAt, usage, error}]}` |
| `GET /threads/{thread_id}/lineage` | — | `{threadId, forkedFrom, forks, mergesIn, mergesOut}` (transfer records) |
| `GET /threads/{thread_id}/route` | — | `{threadId, runtime, provider, model, effort, fresh, providers: [{provider, name, runtime, authenticated, models, efforts, modelEfforts, worktrees}], picker: {hiddenProviders, hiddenModels, favorites}}`: the thread's route, every provider it can switch to (IronClaw's loop lists each configured provider with a stored key as its own provider, run per thread through the model router), and the user's model-picker preferences. `efforts` are the levels of the provider's default model; `modelEfforts` (`{model: [effort]}`, omitted when empty) gives each listed model's own levels, an empty list meaning that model has none. `worktrees` says whether a thread on that provider can run in its own git worktree (`POST /threads/{id}/worktree` `create` refuses one that cannot with `worktree_unavailable`). Without an operator model policy, IronClaw's own row lists the active provider's models (the ChatGPT plan's, for one) |
| `GET /providers` | — | `{providers, picker, idleCompact, ownWorktrees}`, the same lists as `GET /threads/{thread_id}/route` without a thread: for screens that pick a provider/model outside a chat (profile defaults, a fresh install with no thread) |
| `POST /threads/{thread_id}/route` | `{provider?, model?, effort?}`, or `{own_worktrees}` alone (engine-wide: `thread_id` is not looked at; answers `{ok, ownWorktrees}`) (`model: "default"` clears the pick; `effort` is one of the provider's `efforts`, `"default"` clears it, and alone it changes nothing else; a switch keeps only the effort it carries) | `{ok, threadId, moved, forkThreadId, provider, model, effort, handoffBytes?, resumed?}`: `moved` is `in_place` (same runtime; IronClaw's loop then sends the pick with every message), `rebound` (no user turn yet, the thread moves runtime) or `switched` (history on another runtime: the thread stays itself and opens a new segment; its next user turn carries a byte-capped context handoff of what the target has not seen, and a runtime that ran this thread before resumes its own session, `resumed: true`); `forkThreadId` stays `null`. A thread with segments serves its timeline across them, with a `system` row `Switched to <model> · <provider>` at each switch; `thread_busy` while a turn runs. With `{picker}` instead, replaces the user's model-picker preferences (`{hiddenProviders: [id], hiddenModels: [{provider, model}], favorites: [{provider, model}]}`, at most 512 entries) and answers `{ok, picker}`. With `{idle_compact: bool}` instead, turns idle compaction of Claude CLI threads on or off (engine-wide, off by default) and answers `{ok, idleCompact}` |
| `POST /threads/{thread_id}/fork` | `{run?, title?, provider?, model?}` | `{ok, forkThreadId, title, strategy, sourcePoint, provider, model, transferId}`; a `portable_context` fork starts no turn: its handoff rides on the first message sent in the fork (`sourcePoint.messages` is the source history cut, for clients that show the source above the fork) |
| `POST /threads/{thread_id}/merge-back` | `{target_thread_id?, run?}` (`thread_id` is the fork) | `{ok, transferId, targetThreadId, delivery, deltaMessages, handoffBytes, note}`; starts no turn: `delivery` is `next_message`, the delta rides on the next message sent in the target (`sourcePoint`/`basePoint` on the lineage row bound the fork messages it carries) |
| `POST /threads/{thread_id}/action` | `{action: "review", target: {type: uncommitted_changes\|base_branch\|commit\|custom, branch?, sha?, title?, instructions?}, repo}` or `{action: "compact"}`; `repo` is the absolute path of the repository the client shows | `{status: "started", run_id}` (a review runs as a turn and streams like one; its findings are the reply), `{status: "done", note}`, `{status: "busy"}` while a turn or another action holds the session, or `{status: "refused", refusal: {reason: "workspace_mismatch", runtime_root}}` when the session works in another repository; a runtime without the action answers `{ok: false, error: "unsupported", message}`. Codex threads only today: review is `review/start`, compact is `thread/compact/start`. Reverting a turn in Codex's own session is a follow-up (it needs a crash-safe pairing with the client's file restore); the client's Undo restores files only |

`TaskView` = `{taskId, title, role, status, workState, runtime, provider,
model, parentThreadId, childThreadId, profile, depth, createdAt, startedAt,
finishedAt, durationSeconds, progress, usage, summary, error, delivery,
limitResetAt, cancelRequested, pendingChildren, parentRunId}`. `parentRunId`
is the parent's run that launched the task (absent on tasks from before it was
recorded), so a client draws the subagent in that turn; a live task's
`progress` carries `latestOutput`, the child's newest words as one plain
line (at most 180 characters). Status is one of
`starting, running, waiting, waiting_children, completed, failed, cancelled,
interrupted`. A fork on IronClaw's agent loop is a new thread that receives a
portable context handoff as its first turn; merge-back arrives in the target
as a context turn once it is idle. All times are unix milliseconds.

Existing routes changed behaviour, not shape: `POST
/channels/{extension_id}/messages` lifts the thread's Stop hold and
supersedes pending automatic resumes; `POST
/threads/{thread_id}/runs/{run_id}/cancel` (Stop) also holds the thread's
queue and cancels every delegated task beneath it; `POST /threads` registers
the new thread with the orchestrator.

`GET /api/webchat/v2/suggestions` is read-only and returns the persisted
generation status (`empty`, `generating`, `ready`, or `failed`).
`POST /api/webchat/v2/suggestions/generate` requires a bounded
`client_action_id`, returns `202 Accepted` with `Retry-After` while generation
is in progress, and returns `200 OK` for terminal snapshots.

The exact per-route set (methods, query params, auth, rate/body limits) is the
descriptor table in `src/webui_v2/descriptors.rs`; the count/shape is locked by
`tests/webui_v2_descriptors_contract.rs`. Add a route → add a handler **and** a
`webui_v2_routes()` entry, or that test fails.

`webui.v2.get_run_artifact` exports one exact caller-owned run as the versioned
`ironclaw.run_artifact.v1` evidence schema. The facade authorizes the thread
from authenticated tenant/user scope before selecting records by `turn_run_id`,
reconstructs provider tool-call metadata through the model-context read path,
and applies deterministic trace redaction before serialization. Its logs are a
bounded process-local diagnostic sidecar: `logs.complete` is always false and
availability/truncation are explicit. Deployment-wide logs are not exposed
through this caller route.

`webui.v2.get_thread_artifact` applies the same caller ownership and redaction
rules to every replayable message in the thread and queries logs at thread
scope. Its `ironclaw.thread_artifact.v1` messages retain `run_id`, allowing the
fixture importer to reconstruct multiple turns without mixing threads. Export
is all-or-nothing and returns `413` when the thread exceeds 10,000 persisted
messages, 64 MiB of stored message data, or 80 MiB after redaction and log
assembly. These temporary byte ceilings unblock large tool-heavy trajectories
while a streaming export path is developed. The endpoint is limited to six
requests per caller per minute.

**Operator-gating.** LLM provider/configuration routes (including provider
credentials and model-policy mutation), operator setup/config/service-control,
and extension zip-import routes are operator-wide: `webui_v2_app` mounts them
only when the authenticator advertises an operator config surface, and each
handler still rejects with `403` when the injected `WebUiV2Capabilities` lacks
`operator_webui_config`. The safe LLM catalog and model-preference routes are
normal authenticated-caller routes scoped to the caller's tenant and user;
they expose neither provider metadata nor policy mutation. Multi-user
session/OIDC authenticators return non-operator capabilities.
`webui.v2.admin.*` user management is
admin/operator-gated server-side in `ProductSurface` (`AdminUserService`,
last-admin protection); `create_user` returns the one-time API bearer exactly
once in `api_token`. `webui.v2.settings.tools` is a normal authenticated-caller
route (tenant/user-scoped tool-approval settings), not an operator route.

### Streaming model (SSE)

- `stream_events` (SSE) renders each
  `ProductOutboundEnvelope` into the redacted `WebChatV2EventFrame` schema
  (never raw adapter routing/delivery metadata) with the projection cursor as
  the SSE `id`; the browser resumes via `Last-Event-ID` (preferred over
  `?after_cursor=`).
- A client may ask for a growing text as the words it grew by:
  `?text=added` on the thread stream (`src/webui_v2/added_text.rs`; any other
  value, and none, is the whole text, frame for frame as without the
  parameter). Each connection is sent a `text` or `thinking` item whole first;
  after that a `projection_update` that only makes the last sent item of its
  kind longer becomes `event: text_added`,
  `{"type":"text_added","id","at","add"}`: `add` belongs at byte `at` (UTF-8)
  of text `id`, which is where the text the client holds ends. It carries no
  cursor and no SSE `id`, so the resume point stays at the last whole frame. A
  text whose start, flags or run changed, and one in a frame with other items,
  is sent whole and is then the one that grows. A client for which `at` does
  not fit must not show the words: it opens a new connection.
- Of one live text that several waiting events tell, a subscriber that is
  behind is sent only the newest (`ProjectionStreamSubscription::next`).
- Streams draw from **one** `SseCapacity` budget keyed by `(tenant, user)`
  (default 3 concurrent; override via `WebUiV2State::with_sse_concurrency_limit`).
  Exhaustion returns `429` with `retryable: true`.
- The SPA consumes SSE through `event-source-plus`, which owns event framing,
  `Last-Event-ID`, fetch, and cancellation over `fetch`/`ReadableStream`.
  IronClaw owns one reconnect coordinator across transport failures, stream
  endings, activity stalls, visibility recovery, and network recovery. It uses
  jittered 1/2/4/8/16/30-second backoff and honors `Retry-After`. A valid
  application frame starts the stability interval, and backoff resets only if
  that stream remains open for the full 15 seconds; HTTP headers and the
  immediate admission keep-alive alone do not reset it. The
  bearer is sent in the `Authorization` header rather than
  the request URL. A bounded, random `connection_id` remains stable for one
  browser tab across SPA mounts and document reloads, while
  `connection_generation` increments for every package-managed request. Fresh
  top-level navigations use a new identity even when a duplicated tab copied
  `sessionStorage`. A same-caller, same-id
  stream supersedes its prior generation without consuming another slot; a
  delayed older generation receives `204` and cannot cancel the current stream.
  This prevents proxy-reordered closes/opens during thread navigation or reload
  from stranding the replacement stream behind the cap; distinct tabs still
  consume distinct slots.
- A successful facade subscription emits an application-level `keep_alive`
  frame immediately after admission and every 15 seconds while the projection
  is idle. Browser connection state and its activity watchdog use those frames
  as liveness proof; Axum's comment-only transport keep-alive still protects
  proxies, but SSE parser packages do not expose comments to application code.
- Subscription-capable product surfaces keep one projection subscription alive
  for the entire SSE connection. Do not rebuild a one-event subscription after
  each frame: model/tool milestones emitted between teardown and resubscribe
  are not guaranteed to remain in the compacted live state. The product bridge
  revalidates thread visibility on an independent bounded cadence so storage
  I/O never gates individual text frames; drain/poll remains only for
  compatibility surfaces without subscriptions.
- Live assistant text is cumulative within one model call and keyed by both
  turn run and model call (`text:{run}:{call}`). A later model call therefore
  starts a new assistant item instead of replacing an earlier utterance from
  the same run. A call the loop went on past (a capability invocation, a
  gate, or another call followed it) was narration, not the answer: the
  projection republishes its item once under the same id with
  `narration: true`, ahead of the capability card that proved it. The SPA
  gives that item its own `narration` role and renders it inside the run's
  collapsible activity, like reasoning and tool cards, never as a bubble;
  every `assistant` predicate excludes it by construction. The trailing
  unflagged call is the streaming bubble; the durable final reply converges
  into it by identity and collapses earlier unflagged calls, while narration
  stays with the run's activity. The live and durable rails are independent,
  so a flagged republish may arrive after the final reply and still joins
  the activity; a late unflagged call for a finalized run is ignored. If the
  run fails before a final reply, the SPA removes the still-streaming
  unfinished call and shows the typed, actionable run failure instead, while
  preserving earlier completed items; a late projection frame cannot restore
  the unfinished draft. These items remain live-projection/session state
  rather than durable transcript records.
- Active assistant phases render accumulated Markdown through Streamdown's
  incomplete-Markdown-aware streaming mode. The product projection boundary
  publishes cumulative text at most once per 16 ms browser-paint interval,
  keeping only the latest replaceable snapshot inside that interval. Do not
  raise the projection subscription buffer or restore the old 75 ms window:
  the former only postpones lag under provider microbursts, while the latter
  makes ordinary text visibly chunky. Completed phases continue through the
  existing marked + DOMPurify renderer and code-block enhancement path.
- The packaged SSE client retains `Last-Event-ID` only within one mounted Chat
  route, including retries and visibility recovery. A route/thread remount
  starts at the projection origin so the server returns durable state plus the
  compacted current live state; it does not persist process-local live cursors
  across SPA navigation.
- Every stream is closed after a max lifetime (5 min) and every
  subscription/drain await is `timeout`-bounded, so a back-pressuring client or
  a stalled facade cannot pin a slot past the budget. Slots are RAII
  (`SseSlot`), released on disconnect / expiry / error. Regression locked by
  `stream_events_releases_slot_when_facade_drain_stalls_past_max_lifetime`.
- `capability_activity` / `capability_display_preview` frames carry only
  bounded, secret-redacted input/output *summaries* (host paths rejected, URLs
  stripped, byte-bounded) — never raw args/results. Full output stays behind the
  scoped `result_ref` fetch path. See `.claude/rules/events.md`.
- A `gate` projection item may carry an optional, bounded `reason` (why the
  agent wants the action: the engine's explicit justification, else what the
  model said before the call); old payloads without it still decode.

### SPA bundle

The Vite/TypeScript frontend under `frontend/` is compiled by `build.rs` into
Cargo's `OUT_DIR` and served from `src/webui_v2/static_assets/`.
`Dockerfile.reborn` installs `frontend/` deps before the `cargo build` so the
release image bundles compiled assets; `frontend/README.md` covers the JS
toolchain.

The Inference tab keeps provider credentials and provider management
operator-only. An operator also configures the active provider's tenant model
allowlist and workspace default there before caller-scoped model selectors are
enabled. Ordinary users receive only the safe catalog and their own preference
selector; they never receive provider metadata or policy mutation controls.

## Why the OAuth login router lives here

The crate already owns `WebuiAuthenticator` impls, `SignedTokenSessionStore`,
and the session lifecycle types. The OAuth callback's job is exactly that
— turn a provider profile into a signed session `create_session` call
— so the login mint path belongs in the same host-owned crate, not
behind the product/API seam in `ironclaw_composition`.

SSO sessions are user identity only. They must not inherit operator
WebUI configuration privileges from the deployment. When the CLI
composes SSO plus the env bearer token, the env token remains the
separate operator credential and session/OIDC bearers remain
non-operator.

Composition merges the `PublicRouteMount` supplied by
`webui_v2_auth_router` through
`WebuiServeConfig::with_public_route_mount`. The router merges
outside bearer auth (the user has no session yet); the
descriptors fold into the same per-route policy stack the rest of
the WebChat v2 surface already rides on. That keeps the
product/API boundary intact: composition never sees provider
secrets, never speaks to Google, never parses a signed session token.

## WebChat v2 OAuth login surface (#4116)

Routes mounted by `webui_v2_auth_router`:

- `GET  /auth/providers` — list configured provider names.
- `GET  /auth/login/{provider}` — redirect non-canonical hosts to
  the configured `base_url`, then mint a pending flow (CSRF state +
  PKCE verifier + sanitized `redirect_after`) and redirect the
  browser to the provider's authorization URL.
- `GET  /auth/callback/{provider}` — single-use state lookup,
  cross-provider replay guard, code exchange via the matching
  `OAuthProvider`, user resolution via `UserDirectory`, session
  mint via `SignedTokenSessionStore`, and redirect to
  `{redirect_after}?login_ticket=<ticket>` (default `/`). The
  ticket is short-lived and single-use; the SPA redeems it over
  same-origin JSON so the bearer never appears in a redirect
  `Location` header.
- `POST /auth/session/exchange` — consume the one-time login ticket
  and return `{ token }`.
- `POST /auth/logout` — bearer-protected; calls
  `SignedTokenSessionStore::revoke` and returns `204` with or without
  a bearer, so the SPA's local clear stays unconditional.

### Sessions end with their user

Session bearers and admin-minted API tokens are the same stateless signed
token, so deleting or suspending a user can only end them by looking the user
up. `SessionAuthenticator` does that on every request, on every route behind
the bearer middleware (WebChat v2, the SSE `?token=` shim, the
OpenAI-compatible API, and protected mounts), with no cache:

- missing, suspended, or another tenant's user: `401`. A reactivated user's
  unexpired tokens work again.
- directory unreadable: `503` with `Retry-After`, never `401`, because the SPA
  signs out on a `401`. `WebuiAuthenticator::try_authenticate` carries that
  difference, so an authenticator that wraps another must forward it.
- the operator token, paired device tokens and operator sessions (`zlo`'s login
  link) have no user record and are not looked up.

A stream that is already open is not cut: it ends at its max lifetime (5 min for
WebChat v2 events) and the reconnect is refused. A run already started finishes.

### Provider trait

`OAuthProvider` is the seam new providers plug into:

```rust
#[async_trait]
pub trait OAuthProvider: Send + Sync + 'static {
    fn name(&self) -> &OAuthProviderName;
    fn authorization_url(&self, callback_url: &str, state: &str, code_challenge: &str) -> String;
    async fn exchange_code(&self, code: &str, callback_url: &str, code_verifier: &str)
        -> Result<OAuthUserProfile, OAuthError>;
}
```

- `GoogleProvider` ships today (OIDC scopes `openid email profile`,
  PKCE S256, optional `hd=` Workspace hint + server-side `hd`
  claim check, audience+issuer validation; signature verification
  is disabled because the `id_token` arrived over TLS directly
  from Google).
- `GitHubProvider` ships today. It uses GitHub's
  OAuth App flow with scopes `read:user user:email`, ignores the
  PKCE challenge the router computes (GitHub does not support PKCE —
  CSRF is the `state` param only), and after the token exchange
  reads `/user` + `/user/emails`, preferring the primary verified
  email, then any verified email, then the unverified profile email
  flagged `email_verified = false` so the `UserDirectory` fails
  closed. Built from `GitHubOAuthConfig` (client id + secret); no
  hosted-domain analogue.
- NEAR wallet login does NOT fit OAuth code flow and will get its
  own pair of endpoints (`/auth/near/challenge` +
  `/auth/near/verify`) plus its own sub-module under `auth/near/`.
  The signed session store + `UserDirectory` + composition seam stay the
  same.

### Security invariants

- **Pending-flow store** is process-local, bounded (1024 entries +
  5-min TTL), and single-use on `take`. A replayed callback cannot
  re-use a state token; cross-provider replay (state minted for
  Google arriving on the GitHub callback) fails closed.
- **Canonical login host** is the configured `base_url`. Login
  requests received on any other `Host` redirect to that base URL
  before a pending-flow entry is created, so preview/custom domains
  cannot mint state that the registered provider callback host will
  never see.
- **Session exchange tickets** are process-local, bounded (1024
  entries + 60-sec TTL), and single-use on `take`. The OAuth
  callback puts only the ticket in the redirect `Location`; the SPA
  redeems it via `POST /auth/session/exchange` to receive the real
  bearer over a same-origin JSON response.
- **CSRF state** is 32 random bytes (hex). **PKCE verifier** is 32
  random bytes (base64url-no-pad → 43 chars). S256 challenge is
  `base64url_no_pad(sha256(verifier))`.
- **Redirect target** (`?redirect_after=`) is sanitized: must start
  with `/`, must not start with `//` or `/\`, must contain only
  RFC-3986 path chars; the percent-decoded form must also pass so
  smuggled sequences like `%2f%2f` (→ `//`) are rejected.
- **Hosted-domain restriction** is enforced server-side from the
  ID token's `hd` claim, not from the `hd=` URL hint.
- **Error mapping**: every failure path redirects to
  `/?login_error=<code>` where `<code>` is an opaque enum
  (`invalid_state`, `provider_mismatch`, `denied`,
  `unauthorized`, `exchange_failed`, `server_error`,
  `invalid_request`). Provider error bodies, JWT decode messages,
  and signed-session errors are logged via `tracing` and never
  echoed back to the client.
- **Session transport** is one-time login ticket in the callback
  redirect (`?login_ticket=<ticket>`) followed by same-origin
  exchange for the bearer — see
  `ironclaw_composition/CONTRACT.md` → "Session transport
  decision" for the rationale.

### What the SSO router deliberately does NOT do

- No cookie writes (the SPA stores the exchanged bearer in
  `sessionStorage`).
- No DB schema. `UserDirectory` is host-supplied; the crate ships
  only the standalone `EmailUserDirectory`.
- No retry / refresh-token handling. The callback is one-shot:
  exchange code, mint session, done. Token refresh is the host's
  job if it wants it.
- No v1 `/auth/*` reuse. The crate has zero `src/`-tier dependency
  by contract; that constraint is what lets WebChat v2 declare a
  hard non-goal on v1 routes (issue #3886).

## Test layout

**Route surface + gateway assembly** (folded from `ironclaw_webui_v2` +
composition):

- `tests/webui_v2_descriptors_contract.rs` — locks the descriptor table
  (count / methods / patterns / auth / rate limits / SSE).
- `tests/webui_v2_handlers_contract.rs` — drives a real axum router from
  `webui_v2_router` against a stub `ProductSurface` (test-through-the-caller).
- `tests/webui_v2_schema_contract.rs`,
  `tests/webui_v2_operator_route_predicate_contract.rs`: wire schema + operator
  gating.
- `tests/headers_errors_contract.rs`, `tests/network_limits_contract.rs`,
  `tests/auth_route_contract.rs` — middleware stack (security headers, body/rate
  limits, bearer auth) over the composed `webui_v2_app`.
- `tests/serve_loop.rs` — listener bind + graceful shutdown.

**Host authentication:**

- `src/auth/` module tests, plus the `mod tests` blocks in `src/oidc.rs` and `src/session.rs` (those two are files, not directories)
  (provider URL building, PKCE math, ID-token decode, pending
  store, redirect sanitization, session lookup).
- `tests/google_oauth_routes.rs` — caller-level tests on
  `webui_v2_auth_router` covering provider discovery, login
  redirect, callback success, state replay, open-redirect bypass,
  provider error, hd denial, ticket exchange, logout revocation.
- `tests/github_oauth_routes.rs` — caller-level tests driving the
  REAL `GitHubProvider` against a local mock GitHub token/user/emails
  server: discovery, login redirect (state + scope, no PKCE),
  callback success minting a session for the primary verified email,
  an all-unverified login minting a provider-sub (`github:<id>`)
  session rather than an email identity, ticket exchange, and
  exchange-failure redirects.
- `tests/session_round_trip.rs` — end-to-end test composing
  `webui_v2_app` with `SessionAuthenticator` + the OAuth router;
  drives an OAuth callback, exchanges the resulting ticket, uses the bearer on
  `POST /api/webchat/v2/threads`, then revokes and verifies the
  bearer is rejected. This locks the contract called out in
  #4116's acceptance criteria ("session use on a protected
  WebChat v2 route").
- `tests/oidc_e2e.rs` — pre-existing JWKS-signed ID-token e2e
  for the OIDC authenticator path.

## Validation

```bash
cargo test -p ironclaw_webui --all-features
cargo clippy -p ironclaw_webui --all-features --all-targets -- -D warnings
# Production shape: default features, no dev-dependencies. `test-support`
# gates public items, so the #7119 unused-import class only shows here
# (mirrors the merge-queue `--lib --bins` lane).
cargo clippy -p ironclaw_webui -- -D warnings
```
