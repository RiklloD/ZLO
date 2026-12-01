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
    async fn call_peer_tool(&self, caller: PeerCaller, tool: &str, _input: Value) -> Value {
        self.calls.lock().unwrap().push((caller, tool.to_string()));
        json!({"ok": true})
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
    let grant = DeviceGrant {
        device_id: DeviceId::new(DEVICE).unwrap(),
        label: "laptop".into(),
        scopes: Vec::new(),
        peer_link: Some(PeerLinkAccess::Full),
    };
    peer_route_mount(PeerRouteConfig {
        tools: Some(recorder),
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
async fn linked_to(reads_mark: bool) -> (HttpPeerLinkService, Arc<Recorder>) {
    let recorder = Arc::new(Recorder::default());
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
        peer_unattended_mark: reads_mark,
    };
    let app = receiver_routes(Arc::clone(&recorder)).route(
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
            expires_at: now + chrono::Duration::days(30),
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
    let service = HttpPeerLinkService::new(records, tokens, Arc::new(NoAccess), "test").unwrap();
    (service, recorder)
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

/// An older receiver would run an automation's call as a person's: an
/// unattended run's call (or one that does not say) is refused before it
/// leaves, with a reason the model can relay. A person's call still goes.
#[tokio::test]
async fn an_unattended_run_never_calls_a_receiver_that_cannot_read_the_mark() {
    let (service, recorder) = linked_to(false).await;

    for unattended in [Some(true), None] {
        let refused = service
            .call_tool(ENV, "t3_delegate", call(unattended))
            .await
            .unwrap_err();
        let PeerLinkError::Refused(message) = refused else {
            panic!("expected a refusal, got {refused:?}");
        };
        assert!(message.contains("older version"), "{message}");
        assert!(message.contains("Update ZLO on vps"), "{message}");
    }
    assert!(recorder.calls().is_empty(), "nothing reached the receiver");

    // `t3_task` (status, list, cancel) starts nothing: an automation's task
    // launched before an update can still be followed and cancelled.
    service
        .call_tool(ENV, "t3_task", call(Some(true)))
        .await
        .unwrap();
    assert_eq!(recorder.calls().len(), 1, "t3_task reached the receiver");

    service
        .call_tool(ENV, "t3_delegate", call(Some(false)))
        .await
        .unwrap();
    let calls = recorder.calls();
    assert_eq!(calls.len(), 2);
    assert!(!calls[1].0.unattended, "a person's call stays attended");
}

/// An up-to-date receiver gets both kinds of call, each marked as sent.
#[tokio::test]
async fn an_up_to_date_receiver_gets_attended_and_unattended_calls() {
    let (service, recorder) = linked_to(true).await;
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
