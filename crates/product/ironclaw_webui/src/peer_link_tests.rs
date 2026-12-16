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
use ironclaw_host_api::ids::SecretHandle;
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
    (service, recorder, revokes, records)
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
