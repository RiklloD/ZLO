//! Peer links and unattended runs, through the real transport on both
//! sides: the linking side's [`HttpPeerLinkService`] calling a loopback
//! receiver that serves the real descriptor shape and the real
//! [`peer_route_mount`].
//!
//! A peer that predates `PeerToolRequest::unattended` says nothing, and the
//! receiver counts that as unattended; a receiver whose descriptor does not
//! advertise `peer_unattended_mark` never gets an unattended run's call.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::Extension;
use axum::http::{Request, StatusCode, header};
use axum::routing::get;
use axum::{Json, Router};
use chrono::Utc;
use ironclaw_host_api::ids::{SecretHandle, TenantId, UserId};
use ironclaw_product_contracts::device_roles::DEVICE_ROLES_VIEW_ID;
use ironclaw_product_contracts::environment_access::{
    DeviceGrant, DeviceId, DeviceList, ENVIRONMENT_DESCRIPTOR_PATH, ENVIRONMENT_PROTOCOL_VERSION,
    EnvironmentAccessError, EnvironmentAccessService, EnvironmentDescriptor, EnvironmentIdentity,
    PairClient, PairedDevice, PairingCodeIssued, PairingCodeRequest, PeerLinkAccess,
};
use ironclaw_product_contracts::operator_secrets::{
    OperatorSecretValueStore, OperatorSecretValueStoreError,
};
use ironclaw_product_contracts::peer::{
    EnvironmentResources, PeerCaller, PeerLinkError, PeerLinkRecords, PeerLinkService,
    PeerLinkSummary, PeerToolHandler, PeerToolRequest, PeerToolSpec, peer_link_token_handle,
    peer_tool_path,
};
use ironclaw_product_contracts::surface::{
    ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceQueryPage, ProductSurfaceQueryRequest,
};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::device_scopes::CallerGrant;
use crate::peer_client::HttpPeerLinkService;
use crate::peer_routes::{PeerRouteConfig, peer_route_mount};

const ENV: &str = "0b7c1f6e-1a2b-4c3d-8e9f-001122334455";
const DEVICE: &str = "00112233445566778899aabbccddeeff";

/// The receiving engine: records who called what.
#[derive(Default)]
struct Recorder {
    calls: Mutex<Vec<(PeerCaller, String)>>,
}

impl Recorder {
    fn calls(&self) -> Vec<(PeerCaller, String)> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl PeerToolHandler for Recorder {
    async fn call_peer_tool(&self, caller: PeerCaller, tool: &str, input: Value) -> Value {
        self.calls.lock().unwrap().push((caller, tool.to_string()));
        match (tool, input["action"].as_str()) {
            // What a computer that keeps machines for its tasks answers.
            ("t3_task", Some("list")) => json!({
                "ok": true,
                "items": [
                    {"taskId": "t1", "kind": "task", "title": "Build it", "label": "Working",
                     "state": "working", "repo": "o/r", "machineLabel": "4 vCPU / 8 GB",
                     "costUSD": 0.12, "usdPerMinute": 0.016, "live": true},
                    {"taskId": "s1", "kind": "session", "label": "Asleep (disk kept 7 more days)",
                     "state": "asleep", "usdPerMinute": 0, "live": true, "somethingNew": 1},
                ],
                "spentUSD": 1.5,
            }),
            // Limits: echo what was set, as Verpin does
            ("t3_task", Some("limits")) => json!({
                "ok": true,
                "maxMachine": input.get("max_machine").cloned().unwrap_or(json!("large")),
                "capUSD": input.get("cap_usd").cloned().unwrap_or(json!(5.0)),
                "spentUSD": 1.25,
                "machines": ["standard", "large", "xlarge", "max"],
            }),
            ("t3_task", Some("end")) if input["task_id"] == "gone" => json!({
                "ok": false, "error": "not_found", "message": "No task gone.",
            }),
            _ => json!({"ok": true}),
        }
    }
    async fn resources(&self) -> EnvironmentResources {
        EnvironmentResources::default()
    }
    fn tool_catalog(&self) -> Vec<PeerToolSpec> {
        Vec::new()
    }
}

/// The receiver's peer routes, as the bearer middleware hands them a
/// peer-link grant.
fn receiver_routes(recorder: Arc<Recorder>) -> Router {
    receiver_routes_with(recorder, Arc::new(Revokes::default()))
}

/// The receiver's peer routes over `access` (which records revokes).
fn receiver_routes_with(recorder: Arc<Recorder>, access: Arc<Revokes>) -> Router {
    let grant = DeviceGrant {
        device_id: DeviceId::new(DEVICE).unwrap(),
        label: "laptop".into(),
        scopes: Vec::new(),
        peer_link: Some(PeerLinkAccess::Full),
        // The use the middleware just authenticated renewed the grant.
        expires_at: Some(Utc::now() + chrono::Duration::days(30)),
    };
    peer_route_mount(PeerRouteConfig {
        tools: Some(recorder),
        access: Some(access),
        ..PeerRouteConfig::default()
    })
    .protected
    .layer(Extension(CallerGrant(Some(grant))))
}

async fn post_tool(router: &Router, body: Value) -> StatusCode {
    let request = Request::post(peer_tool_path("t3_delegate"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    router.clone().oneshot(request).await.unwrap().status()
}

/// A call from a peer that predates the mark carries no `unattended` field:
/// what it starts here runs unattended. A stated mark is honoured both ways.
#[tokio::test]
async fn an_older_peers_unmarked_call_runs_unattended_here() {
    let recorder = Arc::new(Recorder::default());
    let routes = receiver_routes(Arc::clone(&recorder));
    let old = json!({
        "input": {"task": "x"},
        "mode_limit": "operate",
        "caller_key": "k",
        "origin_label": "old laptop",
    });
    assert_eq!(post_tool(&routes, old.clone()).await, StatusCode::OK);
    let mut attended = old.clone();
    attended["unattended"] = json!(false);
    assert_eq!(post_tool(&routes, attended).await, StatusCode::OK);
    let mut marked = old;
    marked["unattended"] = json!(true);
    assert_eq!(post_tool(&routes, marked).await, StatusCode::OK);

    let seen: Vec<bool> = recorder.calls().iter().map(|(c, _)| c.unattended).collect();
    assert_eq!(seen, vec![true, false, true]);
}

// ── the linking side ────────────────────────────────────────────────────

#[derive(Default)]
struct Records(Mutex<HashMap<String, PeerLinkSummary>>);

#[async_trait]
impl PeerLinkRecords for Records {
    async fn list(&self) -> Result<Vec<PeerLinkSummary>, PeerLinkError> {
        Ok(self.0.lock().unwrap().values().cloned().collect())
    }
    async fn get(&self, environment_id: &str) -> Result<Option<PeerLinkSummary>, PeerLinkError> {
        Ok(self.0.lock().unwrap().get(environment_id).cloned())
    }
    async fn put(&self, link: &PeerLinkSummary) -> Result<(), PeerLinkError> {
        self.0
            .lock()
            .unwrap()
            .insert(link.environment_id.clone(), link.clone());
        Ok(())
    }
    async fn remove(&self, environment_id: &str) -> Result<bool, PeerLinkError> {
        Ok(self.0.lock().unwrap().remove(environment_id).is_some())
    }
}

#[derive(Default)]
struct Tokens(Mutex<HashMap<String, String>>);

#[async_trait]
impl OperatorSecretValueStore for Tokens {
    async fn put(
        &self,
        handle: &SecretHandle,
        value: SecretString,
    ) -> Result<(), OperatorSecretValueStoreError> {
        self.0.lock().unwrap().insert(
            handle.as_str().to_string(),
            value.expose_secret().to_string(),
        );
        Ok(())
    }
    async fn contains(&self, handle: &SecretHandle) -> Result<bool, OperatorSecretValueStoreError> {
        Ok(self.0.lock().unwrap().contains_key(handle.as_str()))
    }
    async fn handles(&self) -> Result<Vec<SecretHandle>, OperatorSecretValueStoreError> {
        Ok(Vec::new())
    }
    async fn read(
        &self,
        handle: &SecretHandle,
    ) -> Result<Option<SecretString>, OperatorSecretValueStoreError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get(handle.as_str())
            .map(|v| SecretString::from(v.clone())))
    }
    async fn delete(&self, handle: &SecretHandle) -> Result<bool, OperatorSecretValueStoreError> {
        Ok(self.0.lock().unwrap().remove(handle.as_str()).is_some())
    }
}

/// The receiver's device grants: records which ones were revoked.
#[derive(Default)]
struct Revokes(Mutex<Vec<String>>);

#[async_trait]
impl EnvironmentAccessService for Revokes {
    async fn environment(&self) -> Result<EnvironmentIdentity, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn issue_pairing_code(
        &self,
        _: PairingCodeRequest,
    ) -> Result<PairingCodeIssued, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn redeem_pairing_code(
        &self,
        _: &str,
        _: PairClient,
    ) -> Result<PairedDevice, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn pair_tailnet_owner(
        &self,
        _: &str,
        _: PairClient,
    ) -> Result<PairedDevice, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn authenticate_device(
        &self,
        _: &str,
    ) -> Result<Option<DeviceGrant>, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn list_devices(
        &self,
        _: Option<&DeviceId>,
    ) -> Result<DeviceList, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn revoke_device(&self, device_id: &DeviceId) -> Result<(), EnvironmentAccessError> {
        self.0.lock().unwrap().push(device_id.as_str().to_string());
        Ok(())
    }
}

/// This side's own identity; nothing else is asked of it by a call.
struct NoAccess;

#[async_trait]
impl EnvironmentAccessService for NoAccess {
    async fn environment(&self) -> Result<EnvironmentIdentity, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn issue_pairing_code(
        &self,
        _: PairingCodeRequest,
    ) -> Result<PairingCodeIssued, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn redeem_pairing_code(
        &self,
        _: &str,
        _: PairClient,
    ) -> Result<PairedDevice, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn pair_tailnet_owner(
        &self,
        _: &str,
        _: PairClient,
    ) -> Result<PairedDevice, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn authenticate_device(
        &self,
        _: &str,
    ) -> Result<Option<DeviceGrant>, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn list_devices(
        &self,
        _: Option<&DeviceId>,
    ) -> Result<DeviceList, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn revoke_device(&self, _: &DeviceId) -> Result<(), EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
}

/// A receiver on loopback: its descriptor (reading the mark or not, as an
/// up-to-date or older build would say) and its real peer routes. Returns
/// the linking side's service, linked to it, and what the receiver ran.
async fn linked_to() -> (HttpPeerLinkService, Arc<Recorder>) {
    let (service, recorder, _, _) = linked_with(chrono::Duration::days(30)).await;
    (service, recorder)
}

/// [`linked_to`], with the link record here expiring after `left`; also
/// returns the receiver's revokes and this side's records.
async fn linked_with(
    left: chrono::Duration,
) -> (
    HttpPeerLinkService,
    Arc<Recorder>,
    Arc<Revokes>,
    Arc<Records>,
) {
    let recorder = Arc::new(Recorder::default());
    let revokes = Arc::new(Revokes::default());
    let descriptor = EnvironmentDescriptor {
        environment_id: ENV.into(),
        label: "vps".into(),
        server_version: "0.0.0-test".into(),
        protocol_version: ENVIRONMENT_PROTOCOL_VERSION,
        pairing: Vec::new(),
        tailnet_url: None,
        build_commit: None,
        self_update: false,
        addresses: Vec::new(),
        peer_links: true,
        device: ironclaw_product_contracts::peer::DeviceFacts {
            os: Some("linux".into()),
            arch: Some("x86_64".into()),
            hostname: Some("fedora".into()),
        },
    };
    let app = receiver_routes_with(Arc::clone(&recorder), Arc::clone(&revokes)).route(
        ENVIRONMENT_DESCRIPTOR_PATH,
        get(move || {
            let descriptor = descriptor.clone();
            async move { Json(descriptor) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let (service, records) = service_linked_at(base, left).await;
    (service, recorder, revokes, records)
}

/// The linking side's service holding a link (record and token) to the
/// receiver at `base`, expiring after `left`.
async fn service_linked_at(
    base: String,
    left: chrono::Duration,
) -> (HttpPeerLinkService, Arc<Records>) {
    let records = Arc::new(Records::default());
    let now = Utc::now();
    records
        .put(&PeerLinkSummary {
            environment_id: ENV.into(),
            label: "vps".into(),
            urls: vec![base],
            access: PeerLinkAccess::Full,
            linked_at: now,
            expires_at: now + left,
            preference: Default::default(),
            revoked: false,
            device: Default::default(),
        })
        .await
        .unwrap();
    let tokens = Arc::new(Tokens::default());
    tokens
        .put(
            &SecretHandle::new(peer_link_token_handle(ENV)).unwrap(),
            SecretString::from("icd_test_token".to_string()),
        )
        .await
        .unwrap();
    let service = HttpPeerLinkService::new(
        Arc::clone(&records) as Arc<dyn PeerLinkRecords>,
        tokens,
        Arc::new(NoAccess),
        "test",
    )
    .unwrap();
    (service, records)
}

/// The descriptor a receiver answering as [`ENV`] serves.
fn test_descriptor() -> EnvironmentDescriptor {
    EnvironmentDescriptor {
        environment_id: ENV.into(),
        label: "vps".into(),
        server_version: "0.0.0-test".into(),
        protocol_version: ENVIRONMENT_PROTOCOL_VERSION,
        pairing: Vec::new(),
        tailnet_url: None,
        build_commit: None,
        self_update: false,
        addresses: Vec::new(),
        peer_links: true,
        device: Default::default(),
    }
}

/// This computer's own surface, which only knows who does what.
struct Knows(Value);

#[async_trait]
impl ironclaw_product_contracts::surface::ProductSurfaceDouble for Knows {
    async fn query(
        &self,
        _: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        assert_eq!(request.view_id, DEVICE_ROLES_VIEW_ID);
        Ok(ProductSurfaceQueryPage {
            items: vec![self.0.clone()],
            next_cursor: None,
        })
    }
}

/// The computer Nova runs on stays linked until she runs on another one.
#[tokio::test]
async fn the_link_to_novas_computer_is_not_removed() {
    let elsewhere = "9f9f9f9f-0000-4000-8000-000000000000";
    for (coo, kept) in [(ENV, true), (elsewhere, false)] {
        let (service, _, _, records) = linked_with(chrono::Duration::days(30)).await;
        let knows = Knows(json!({"here": elsewhere, "coo": coo, "term": 2, "set_at": 1}));
        let caller = ProductSurfaceCaller::new(
            TenantId::new("t").unwrap(),
            UserId::new("u").unwrap(),
            None,
            None,
        );
        service.set_local(Arc::new(knows), caller);
        let answer = service.forget(ENV).await;
        assert_eq!(records.get(ENV).await.unwrap().is_some(), kept);
        match answer {
            Err(refused) => assert!(kept && refused.to_string().contains("Nova runs on vps")),
            Ok(removed) => assert!(removed && !kept),
        }
    }
}

/// Forgetting never leaves a per-environment lock behind — not even for an
/// environment that was never linked — and drops the forgotten environment's
/// verified addresses.
#[tokio::test]
async fn forgetting_leaves_no_lock_or_verified_address_behind() {
    let (service, _) = linked_to().await;
    service
        .call_tool(ENV, "t3_delegate", call(Some(false)))
        .await
        .unwrap();
    assert_eq!(service.registry_sizes().0, 1, "the address was verified");

    for n in 0..100 {
        assert!(!service.forget(&format!("never-linked-{n}")).await.unwrap());
    }
    let (verified, locks) = service.registry_sizes();
    assert_eq!(verified, 1, "another environment's forget keeps this one");
    assert!(locks <= 1, "released locks are dropped, {locks} left");

    assert!(service.forget(ENV).await.unwrap());
    let (verified, locks) = service.registry_sizes();
    assert_eq!(verified, 0, "a forgotten environment is verified afresh");
    assert!(locks <= 1, "released locks are dropped, {locks} left");
}

/// A peer whose answers are over their byte budgets is refused cleanly: the
/// oversized body is never buffered, and an oversized error body costs only
/// its message.
#[tokio::test]
async fn an_oversized_peer_answer_is_refused_not_buffered() {
    use ironclaw_product_contracts::peer::PEER_RESOURCES_PATH;
    let app = Router::new()
        .route(
            ENVIRONMENT_DESCRIPTOR_PATH,
            get(|| async { Json(test_descriptor()) }),
        )
        .route(
            PEER_RESOURCES_PATH,
            // One byte of JSON string more than the 16 MiB call budget.
            get(|| async { Json(Value::String("a".repeat(16 * 1024 * 1024))) }),
        )
        .route(
            &peer_tool_path("t3_delegate"),
            axum::routing::post(|| async {
                (
                    StatusCode::FORBIDDEN,
                    Json(json!({"message": "m".repeat(64 * 1024)})),
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let (service, _) = service_linked_at(base, chrono::Duration::days(30)).await;

    match service.resources(ENV).await {
        Err(PeerLinkError::Refused(message)) => {
            assert_eq!(message, "vps sent an unreadable answer");
        }
        other => panic!("an oversized answer must be refused, got {other:?}"),
    }
    match service
        .call_tool(ENV, "t3_delegate", call(Some(false)))
        .await
    {
        Err(PeerLinkError::Refused(message)) => {
            assert_eq!(message, "vps answered 403 Forbidden");
        }
        other => panic!("an oversized error body must not be read, got {other:?}"),
    }
}

/// A descriptor over its byte budget is not a ZLO backend: nothing is
/// called there.
#[tokio::test]
async fn an_oversized_descriptor_is_not_trusted() {
    let app = Router::new().route(
        ENVIRONMENT_DESCRIPTOR_PATH,
        get(|| async {
            let mut descriptor = test_descriptor();
            descriptor.label = "v".repeat(256 * 1024);
            Json(descriptor)
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let (service, _) = service_linked_at(base, chrono::Duration::days(30)).await;

    assert!(matches!(
        service.resources(ENV).await,
        Err(PeerLinkError::Unreachable(_))
    ));
    assert_eq!(service.registry_sizes().0, 0);
}

/// A link in use never lapses: the receiver's renewed expiry comes back
/// with the answer and renews the record here.
#[tokio::test]
async fn a_used_link_renews_its_record_here() {
    let (service, _, _, records) = linked_with(chrono::Duration::days(3)).await;
    service
        .call_tool(ENV, "t3_delegate", call(Some(false)))
        .await
        .unwrap();
    let link = records.get(ENV).await.unwrap().unwrap();
    assert!(
        link.expires_at > Utc::now() + chrono::Duration::days(29),
        "renewed to the receiver's expiry: {}",
        link.expires_at
    );
    assert!(!link.revoked);
}

/// An idle link near its expiry is pinged and renewed before it lapses;
/// one with time left is not touched.
#[tokio::test]
async fn an_idle_link_near_expiry_is_renewed_before_it_lapses() {
    let (service, _, _, records) = linked_with(chrono::Duration::days(3)).await;
    assert_eq!(service.renew_expiring().await, 1);
    let link = records.get(ENV).await.unwrap().unwrap();
    assert!(
        link.expires_at > Utc::now() + chrono::Duration::days(29),
        "renewed to the receiver's expiry: {}",
        link.expires_at
    );

    let (service, _, _, records) = linked_with(chrono::Duration::days(20)).await;
    assert_eq!(service.renew_expiring().await, 0);
    let link = records.get(ENV).await.unwrap().unwrap();
    assert!(link.expires_at < Utc::now() + chrono::Duration::days(21));
}

/// Forgetting a link asks the other side to revoke its grant there, then
/// drops the record and token here.
#[tokio::test]
async fn forgetting_a_link_revokes_its_grant_there() {
    let (service, _, revokes, records) = linked_with(chrono::Duration::days(30)).await;
    assert!(service.forget(ENV).await.unwrap());
    assert_eq!(*revokes.0.lock().unwrap(), vec![DEVICE.to_string()]);
    assert!(records.get(ENV).await.unwrap().is_none());
    assert!(matches!(
        service
            .call_tool(ENV, "t3_delegate", call(Some(false)))
            .await,
        Err(PeerLinkError::NotLinked(_))
    ));
}

fn call(unattended: Option<bool>) -> PeerToolRequest {
    PeerToolRequest {
        input: json!({"task": "look at Mail"}),
        mode_limit: PeerLinkAccess::Operate,
        caller_key: "k".into(),
        origin_label: "laptop".into(),
        unattended,
        devices: None,
    }
}

/// A receiver gets both attended and unattended calls, each marked as sent.
#[tokio::test]
async fn a_receiver_gets_attended_and_unattended_calls() {
    let (service, recorder) = linked_to().await;
    service
        .call_tool(ENV, "t3_delegate", call(Some(false)))
        .await
        .unwrap();
    service
        .call_tool(ENV, "t3_delegate", call(Some(true)))
        .await
        .unwrap();
    let seen: Vec<bool> = recorder.calls().iter().map(|(c, _)| c.unattended).collect();
    assert_eq!(seen, vec![false, true]);
}

/// The person at this machine sees what a linked computer runs for it (its
/// tasks, and the machines it keeps between them) and can end one.
#[tokio::test]
async fn a_linked_computers_tasks_are_listed_and_ended_from_here() {
    use ironclaw_product_contracts::peer::{PEER_LINK_TASKS_PATH, PeerLinkTaskList};
    let (service, recorder) = linked_to().await;
    let router = peer_route_mount(PeerRouteConfig {
        links: Some(Arc::new(service)),
        ..PeerRouteConfig::default()
    })
    .protected;
    let path = PEER_LINK_TASKS_PATH.replace("{environment_id}", ENV);

    let response = router
        .clone()
        .oneshot(Request::get(&path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let list: PeerLinkTaskList = serde_json::from_slice(&body).unwrap();
    assert_eq!(list.items.len(), 2);
    assert_eq!(list.items[0].title, "Build it");
    assert_eq!(
        list.items[0].machine_label.as_deref(),
        Some("4 vCPU / 8 GB")
    );
    assert_eq!(list.items[1].kind, "session");
    assert_eq!(list.items[1].usd_per_minute, Some(0.0));
    assert_eq!(list.spent_usd, Some(1.5));
    let (caller, tool) = recorder.calls().pop().unwrap();
    assert_eq!(tool, "t3_task");
    assert!(!caller.unattended, "the person asked, not a schedule");

    let end = |task: &str| {
        Request::post(&path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"task_id": task}).to_string()))
            .unwrap()
    };
    let ended = router.clone().oneshot(end("s1")).await.unwrap();
    assert_eq!(ended.status(), StatusCode::NO_CONTENT);
    // The other computer's refusal comes back in its own words.
    let refused = router.clone().oneshot(end("gone")).await.unwrap();
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    let body = axum::body::to_bytes(refused.into_body(), 64 * 1024)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains("No task gone."));

    let unknown = PEER_LINK_TASKS_PATH.replace("{environment_id}", "not-linked");
    let missing = router
        .oneshot(Request::get(&unknown).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

/// The person reads and sets what a linked computer lets this one's work use:
/// its largest machine and spend cap ("any" and 0 lift them).
#[tokio::test]
async fn a_linked_computers_limits_are_read_and_set_from_here() {
    use ironclaw_product_contracts::peer::{PEER_LINK_LIMITS_PATH, PeerLinkLimits};
    let (service, recorder) = linked_to().await;
    let router = peer_route_mount(PeerRouteConfig {
        links: Some(Arc::new(service)),
        ..PeerRouteConfig::default()
    })
    .protected;
    let path = PEER_LINK_LIMITS_PATH.replace("{environment_id}", ENV);
    let read = |response: axum::response::Response| async move {
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        serde_json::from_slice::<PeerLinkLimits>(&body).unwrap()
    };

    let limits = read(
        router
            .clone()
            .oneshot(Request::get(&path).body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(limits.max_machine.as_deref(), Some("large"));
    assert_eq!((limits.cap_usd, limits.spent_usd), (Some(5.0), Some(1.25)));
    assert_eq!(limits.machines.len(), 4);

    let set = |body: serde_json::Value| {
        Request::post(&path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let changed = read(
        router
            .clone()
            .oneshot(set(json!({"max_machine": "xlarge", "cap_usd": 20.0})))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(changed.max_machine.as_deref(), Some("xlarge"));
    assert_eq!(changed.cap_usd, Some(20.0));
    // "any" and 0 lift the limits (null on the wire)
    let lifted = read(
        router
            .clone()
            .oneshot(set(json!({"max_machine": "any", "cap_usd": 0})))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!((lifted.max_machine, lifted.cap_usd), (None, None));
    let (caller, tool) = recorder.calls().pop().unwrap();
    assert_eq!(tool, "t3_task");
    assert!(!caller.unattended);
    let bad = router
        .oneshot(set(
            json!({"max_machine": "large", "agent": "sets its own cap"}),
        ))
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
}

// ── linking: serialization, failed proof, bounded forget ────────────────

/// This side's identity, for `link`.
struct Here;

#[async_trait]
impl EnvironmentAccessService for Here {
    async fn environment(&self) -> Result<EnvironmentIdentity, EnvironmentAccessError> {
        Ok(EnvironmentIdentity {
            environment_id: ironclaw_product_contracts::environment_access::EnvironmentId::new(
                "11111111-2222-4333-8444-555555555555",
            )
            .unwrap(),
            label: "laptop".into(),
        })
    }
    async fn issue_pairing_code(
        &self,
        _: PairingCodeRequest,
    ) -> Result<PairingCodeIssued, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn redeem_pairing_code(
        &self,
        _: &str,
        _: PairClient,
    ) -> Result<PairedDevice, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn pair_tailnet_owner(
        &self,
        _: &str,
        _: PairClient,
    ) -> Result<PairedDevice, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn authenticate_device(
        &self,
        _: &str,
    ) -> Result<Option<DeviceGrant>, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn list_devices(
        &self,
        _: Option<&DeviceId>,
    ) -> Result<DeviceList, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn revoke_device(&self, _: &DeviceId) -> Result<(), EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
}

/// What a scripted receiver saw.
#[derive(Default)]
struct Seen {
    pairs_in_flight: Mutex<(u32, u32)>, // (now, most at once)
    pairs: Mutex<u32>,
    revoked_with: Mutex<Vec<String>>,
}

/// A receiver that pairs (slowly) and then refuses the new grant's proof
/// call with `403`, as a device code would be refused on peer routes.
async fn refusing_receiver(seen: Arc<Seen>) -> String {
    use axum::http::HeaderMap;
    use axum::routing::{delete, post};
    use ironclaw_product_contracts::environment_access::PAIR_PATH;
    use ironclaw_product_contracts::peer::{PEER_RESOURCES_PATH, PEER_SELF_PATH};
    let descriptor = EnvironmentDescriptor {
        environment_id: ENV.into(),
        label: "vps".into(),
        server_version: "0.0.0-test".into(),
        protocol_version: ENVIRONMENT_PROTOCOL_VERSION,
        pairing: Vec::new(),
        tailnet_url: None,
        build_commit: None,
        self_update: false,
        addresses: Vec::new(),
        peer_links: true,
        device: Default::default(),
    };
    let pair_seen = Arc::clone(&seen);
    let revoke_seen = Arc::clone(&seen);
    let app = Router::new()
        .route(
            ENVIRONMENT_DESCRIPTOR_PATH,
            get(move || {
                let descriptor = descriptor.clone();
                async move { Json(descriptor) }
            }),
        )
        .route(
            PAIR_PATH,
            post(move || {
                let seen = Arc::clone(&pair_seen);
                async move {
                    let n = {
                        let mut pairs = seen.pairs.lock().unwrap();
                        *pairs += 1;
                        *pairs
                    };
                    {
                        let mut f = seen.pairs_in_flight.lock().unwrap();
                        f.0 += 1;
                        f.1 = f.1.max(f.0);
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    seen.pairs_in_flight.lock().unwrap().0 -= 1;
                    Json(PairedDevice {
                        environment_id: ENV.into(),
                        device_id: DEVICE.into(),
                        token: format!("icd_attempt_{n}"),
                    })
                }
            }),
        )
        .route(
            PEER_RESOURCES_PATH,
            get(|| async {
                (
                    StatusCode::FORBIDDEN,
                    Json(json!({"message": "device code"})),
                )
            }),
        )
        .route(
            PEER_SELF_PATH,
            delete(move |headers: HeaderMap| {
                let seen = Arc::clone(&revoke_seen);
                async move {
                    let bearer = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .trim_start_matches("Bearer ")
                        .to_string();
                    seen.revoked_with.lock().unwrap().push(bearer);
                    StatusCode::NO_CONTENT
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    base
}

fn link_request(base: &str) -> ironclaw_product_contracts::peer::LinkEnvironmentRequest {
    ironclaw_product_contracts::peer::LinkEnvironmentRequest {
        url: base.to_string(),
        pairing_code: "ABCD-EFGH-JKMN".into(),
        access: PeerLinkAccess::Operate,
    }
}

/// A link whose new grant fails proof revokes only that attempt's grant
/// there (with its own token) and puts back the link it replaced here —
/// it never revokes with, or drops, the token of the link already in use.
/// Two links to one computer at once never interleave.
#[tokio::test]
async fn a_failed_link_attempt_undoes_only_itself_and_links_run_one_at_a_time() {
    let seen = Arc::new(Seen::default());
    let base = refusing_receiver(Arc::clone(&seen)).await;
    let records = Arc::new(Records::default());
    let now = Utc::now();
    let existing = PeerLinkSummary {
        environment_id: ENV.into(),
        label: "vps".into(),
        urls: vec![base.clone()],
        access: PeerLinkAccess::Full,
        linked_at: now,
        expires_at: now + chrono::Duration::days(30),
        preference: Default::default(),
        revoked: false,
        device: Default::default(),
    };
    records.put(&existing).await.unwrap();
    let tokens = Arc::new(Tokens::default());
    let handle = SecretHandle::new(peer_link_token_handle(ENV)).unwrap();
    tokens
        .put(&handle, SecretString::from("icd_winner".to_string()))
        .await
        .unwrap();
    let service = HttpPeerLinkService::new(
        Arc::clone(&records) as Arc<dyn PeerLinkRecords>,
        Arc::clone(&tokens) as Arc<dyn OperatorSecretValueStore>,
        Arc::new(Here),
        "test",
    )
    .unwrap();

    let (a, b) = tokio::join!(
        service.link(link_request(&base)),
        service.link(link_request(&base))
    );
    assert!(matches!(a, Err(PeerLinkError::Invalid(_))));
    assert!(matches!(b, Err(PeerLinkError::Invalid(_))));
    assert_eq!(*seen.pairs.lock().unwrap(), 2);
    assert_eq!(
        seen.pairs_in_flight.lock().unwrap().1,
        1,
        "the second attempt's pairing waited for the first"
    );
    let mut revoked = seen.revoked_with.lock().unwrap().clone();
    revoked.sort();
    assert_eq!(
        revoked,
        vec!["icd_attempt_1".to_string(), "icd_attempt_2".to_string()],
        "each attempt revoked only its own grant, never the link in use"
    );
    assert_eq!(records.get(ENV).await.unwrap(), Some(existing));
    assert_eq!(
        tokens
            .read(&handle)
            .await
            .unwrap()
            .map(|t| t.expose_secret().to_string()),
        Some("icd_winner".to_string()),
        "the link in use keeps its token"
    );
}

/// A call that finishes after its link was forgotten does not bring the
/// link back when it renews.
#[tokio::test]
async fn a_late_renewal_does_not_bring_back_a_forgotten_link() {
    let (service, _, _, records) = linked_with(chrono::Duration::days(3)).await;
    let link = records.get(ENV).await.unwrap().unwrap();
    records.remove(ENV).await.unwrap();
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        ironclaw_product_contracts::peer::PEER_LINK_EXPIRES_HEADER,
        (Utc::now() + chrono::Duration::days(30))
            .to_rfc3339()
            .parse()
            .unwrap(),
    );
    service.renewed(&link, &headers).await;
    assert!(records.get(ENV).await.unwrap().is_none());
}

/// Forgetting a link to a computer that never answers is bounded: the
/// revoke there is best effort and cannot stall the forget here.
#[tokio::test]
async fn forgetting_an_offline_link_is_bounded() {
    // Accepts connections and never answers.
    let mut bases = Vec::new();
    let mut held = Vec::new();
    for _ in 0..3 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        bases.push(format!("http://{}", listener.local_addr().unwrap()));
        held.push(tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                open.push(socket);
            }
        }));
    }
    let records = Arc::new(Records::default());
    let now = Utc::now();
    records
        .put(&PeerLinkSummary {
            environment_id: ENV.into(),
            label: "vps".into(),
            urls: bases,
            access: PeerLinkAccess::Full,
            linked_at: now,
            expires_at: now + chrono::Duration::days(30),
            preference: Default::default(),
            revoked: false,
            device: Default::default(),
        })
        .await
        .unwrap();
    let tokens = Arc::new(Tokens::default());
    tokens
        .put(
            &SecretHandle::new(peer_link_token_handle(ENV)).unwrap(),
            SecretString::from("icd_test_token".to_string()),
        )
        .await
        .unwrap();
    let service = HttpPeerLinkService::new(
        Arc::clone(&records) as Arc<dyn PeerLinkRecords>,
        tokens,
        Arc::new(NoAccess),
        "test",
    )
    .unwrap();
    let started = std::time::Instant::now();
    assert!(service.forget(ENV).await.unwrap());
    assert!(
        started.elapsed() < std::time::Duration::from_secs(7),
        "forget took {:?}",
        started.elapsed()
    );
    assert!(records.get(ENV).await.unwrap().is_none());
    for task in held {
        task.abort();
    }
}
