//! Backend-carried thread moves: the arrival route's link gate, the
//! one-call move route's gate, and a whole carry between two loopback
//! backends (each a fake product surface behind its real peer routes).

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
use ironclaw_product_contracts::environment_access::{
    DeviceGrant, DeviceId, DeviceList, DevicePairedBy, DeviceScope, DeviceSummary,
    ENVIRONMENT_DESCRIPTOR_PATH, ENVIRONMENT_PROTOCOL_VERSION, EnvironmentAccessError,
    EnvironmentAccessService, EnvironmentDescriptor, EnvironmentId, EnvironmentIdentity,
    PairClient, PairedDevice, PairingCodeIssued, PairingCodeRequest, PeerLinkAccess,
};
use ironclaw_product_contracts::operator_secrets::{
    OperatorSecretValueStore, OperatorSecretValueStoreError,
};
use ironclaw_product_contracts::peer::{
    PEER_THREAD_ARRIVALS_PATH, PeerLinkError, PeerLinkRecords, PeerLinkService, PeerLinkSummary,
    peer_link_token_handle,
};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceInvokeResponse, ProductSurfaceQueryPage, ProductSurfaceQueryRequest,
    ProductSurfaceStreamRequest, ProductSurfaceStreamResponse,
};
use ironclaw_product_contracts::thread_move::{
    THREAD_MOVE_DONE_COMMAND_ID, THREAD_MOVE_EXPORT_COMMAND_ID, THREAD_MOVE_IMPORT_COMMAND_ID,
    THREAD_MOVE_NOT_LANDED_PART,
};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::device_scopes::CallerGrant;
use crate::peer_client::HttpPeerLinkService;
use crate::peer_routes::{PeerRouteConfig, peer_route_mount};

/// The source computer ("mac") and the target ("fedora").
const SOURCE_ENV: &str = "2d9e3b80-3c4d-4e5f-a0b1-223344556677";
const TARGET_ENV: &str = "0b7c1f6e-1a2b-4c3d-8e9f-001122334455";
/// The source's peer-link device on the target.
const DEVICE: &str = "00112233445566778899aabbccddeeff";

fn owner() -> ProductSurfaceCaller {
    ProductSurfaceCaller::new(
        TenantId::new("tenant").unwrap(),
        UserId::new("owner").unwrap(),
        None,
        None,
    )
}

fn peer_grant(access: Option<PeerLinkAccess>, scopes: Vec<DeviceScope>) -> DeviceGrant {
    DeviceGrant {
        device_id: DeviceId::new(DEVICE).unwrap(),
        label: "mac".into(),
        scopes,
        peer_link: access,
        expires_at: Some(Utc::now() + chrono::Duration::days(30)),
    }
}

// ── a product surface that answers the thread-move commands ─────────────

/// Export answers from `pages` (by part); import answers one thread id,
/// failing the import numbered `fail_import` (0-based) and declining the one
/// numbered `refuse_import`. Records each call.
#[derive(Default)]
struct Surface {
    pages: Vec<Value>,
    fail_import: Option<usize>,
    refuse_import: Option<usize>,
    /// `done` fails (not retryable).
    fail_done: bool,
    calls: Mutex<Vec<(String, Value)>>,
}

impl Surface {
    fn exporting(pages: Vec<Value>) -> Arc<Self> {
        Arc::new(Self {
            pages,
            ..Self::default()
        })
    }

    fn calls(&self, operation: &str) -> Vec<Value> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(op, _)| op == operation)
            .map(|(_, input)| input.clone())
            .collect()
    }
}

#[async_trait]
impl ProductSurface for Surface {
    async fn invoke(
        &self,
        _caller: ProductSurfaceCaller,
        request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        let op = request.operation_id.as_str().to_string();
        let imports_before = self.calls(THREAD_MOVE_IMPORT_COMMAND_ID).len();
        self.calls
            .lock()
            .unwrap()
            .push((op.clone(), request.input.clone()));
        let output = match op.as_str() {
            THREAD_MOVE_EXPORT_COMMAND_ID => {
                let part = request.input["part"].as_u64().unwrap() as usize;
                if part == THREAD_MOVE_NOT_LANDED_PART as usize {
                    json!({"ok": true})
                } else {
                    self.pages[part].clone()
                }
            }
            THREAD_MOVE_IMPORT_COMMAND_ID => {
                if self.fail_import == Some(imports_before) {
                    return Err(ProductSurfaceError::unavailable(false));
                }
                if self.refuse_import == Some(imports_before) {
                    json!({"ok": false, "error": "move_gap", "message": "Send it again."})
                } else {
                    json!({"thread_id": "remote-1", "already_here": false, "notes": ["landed"]})
                }
            }
            THREAD_MOVE_DONE_COMMAND_ID if self.fail_done => {
                return Err(ProductSurfaceError::not_found());
            }
            THREAD_MOVE_DONE_COMMAND_ID => json!({"ok": true}),
            other => panic!("unexpected command {other}"),
        };
        Ok(ProductSurfaceInvokeResponse { output })
    }

    async fn query(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        Err(ProductSurfaceError::unavailable(false))
    }

    async fn stream_events(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        Err(ProductSurfaceError::unavailable(false))
    }
}

fn two_parts() -> Vec<Value> {
    vec![
        json!({
            "header": {"source_thread_id": "t1", "runtime_id": "ironclaw", "handoff": "h", "rows": 2},
            "first_row": 0, "rows": [{"kind": "user", "content": "hi"}], "next_part": 1
        }),
        json!({"first_row": 1, "rows": [{"kind": "assistant", "content": "hello"}]}),
    ]
}

// ── each computer's identity and device grants ──────────────────────────

/// `identity` is this computer; its one paired device (the source's link)
/// said it runs `paired`.
struct Access {
    identity: (&'static str, &'static str),
    paired: Option<&'static str>,
}

#[async_trait]
impl EnvironmentAccessService for Access {
    async fn environment(&self) -> Result<EnvironmentIdentity, EnvironmentAccessError> {
        Ok(EnvironmentIdentity {
            environment_id: EnvironmentId::new(self.identity.0).unwrap(),
            label: self.identity.1.into(),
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
        Ok(DeviceList {
            devices: vec![DeviceSummary {
                device_id: DEVICE.into(),
                label: "mac".into(),
                os: "zlo peer link (macos)".into(),
                app_version: "test".into(),
                paired_by: DevicePairedBy::OneTimeCode,
                created_at: Utc::now(),
                last_seen_at: None,
                revoked_at: None,
                current: false,
                scopes: Vec::new(),
                peer_link: Some(PeerLinkAccess::Operate),
                expires_at: None,
                environment_id: self.paired.map(str::to_string),
            }],
        })
    }
    async fn revoke_device(&self, _: &DeviceId) -> Result<(), EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
}

// ── the arrival route's gate ────────────────────────────────────────────

fn arrival_router(
    surface: Arc<Surface>,
    grant: Option<DeviceGrant>,
    paired: &'static str,
) -> Router {
    peer_route_mount(PeerRouteConfig {
        surface: Some(surface),
        access: Some(Arc::new(Access {
            identity: (TARGET_ENV, "fedora"),
            paired: Some(paired),
        })),
        ..PeerRouteConfig::default()
    })
    .protected
    .layer(Extension(CallerGrant(grant)))
    .layer(Extension(owner()))
}

fn arrival(from: &str) -> Value {
    json!({
        "from_environment_id": from, "from_label": "mac",
        "header": {"source_thread_id": "t1", "runtime_id": "ironclaw", "handoff": "h", "rows": 1},
        "rows": [{"kind": "user", "content": "hi"}], "done": true
    })
}

async fn post(router: &Router, path: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Only an operate or full link lands a thread, and only as the computer
/// it was paired from; nothing reaches the surface otherwise.
#[tokio::test]
async fn only_an_operating_link_lands_a_thread_and_only_as_itself() {
    let cases = [
        (
            None,
            SOURCE_ENV,
            StatusCode::FORBIDDEN,
            "peer_link_required",
        ),
        (
            Some(peer_grant(None, DeviceScope::all())),
            SOURCE_ENV,
            StatusCode::FORBIDDEN,
            "peer_link_required",
        ),
        (
            Some(peer_grant(Some(PeerLinkAccess::ReadOnly), Vec::new())),
            SOURCE_ENV,
            StatusCode::FORBIDDEN,
            "peer_refused",
        ),
        (
            Some(peer_grant(Some(PeerLinkAccess::Operate), Vec::new())),
            "9f9f9f9f-0000-4000-8000-000000000000",
            StatusCode::FORBIDDEN,
            "peer_refused",
        ),
    ];
    for (grant, from, status, code) in cases {
        let surface = Surface::exporting(Vec::new());
        let router = arrival_router(Arc::clone(&surface), grant, SOURCE_ENV);
        let (got, body) = post(&router, PEER_THREAD_ARRIVALS_PATH, arrival(from)).await;
        assert_eq!(
            (got, body["error"].as_str()),
            (status, Some(code)),
            "{body}"
        );
        assert!(surface.calls(THREAD_MOVE_IMPORT_COMMAND_ID).is_empty());
    }
    for access in [PeerLinkAccess::Operate, PeerLinkAccess::Full] {
        let surface = Surface::exporting(Vec::new());
        let router = arrival_router(
            Arc::clone(&surface),
            Some(peer_grant(Some(access), Vec::new())),
            SOURCE_ENV,
        );
        let (got, body) = post(&router, PEER_THREAD_ARRIVALS_PATH, arrival(SOURCE_ENV)).await;
        assert_eq!(got, StatusCode::OK, "{body}");
        assert_eq!(body["thread_id"], "remote-1");
        let imports = surface.calls(THREAD_MOVE_IMPORT_COMMAND_ID);
        assert_eq!(imports.len(), 1);
        assert_eq!(imports[0]["from_environment_id"], SOURCE_ENV);
    }
}

// ── the one-call move route ─────────────────────────────────────────────

/// A computer linked to a loopback target whose peer routes run over
/// `target` (or, `None`, a target too old to have the arrival route).
async fn linked_source(
    source: Arc<Surface>,
    target: Option<Arc<Surface>>,
) -> Arc<HttpPeerLinkService> {
    let descriptor = EnvironmentDescriptor {
        environment_id: TARGET_ENV.into(),
        label: "fedora".into(),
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
    let routes = match target {
        Some(target) => arrival_router(
            target,
            Some(peer_grant(Some(PeerLinkAccess::Operate), Vec::new())),
            SOURCE_ENV,
        ),
        None => Router::new(),
    };
    let app = routes.route(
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
    records
        .put(&PeerLinkSummary {
            environment_id: TARGET_ENV.into(),
            label: "fedora".into(),
            urls: vec![base],
            access: PeerLinkAccess::Operate,
            linked_at: Utc::now(),
            expires_at: Utc::now() + chrono::Duration::days(30),
            preference: Default::default(),
            revoked: false,
            device: Default::default(),
        })
        .await
        .unwrap();
    let tokens = Arc::new(Tokens::default());
    tokens
        .put(
            &SecretHandle::new(peer_link_token_handle(TARGET_ENV)).unwrap(),
            SecretString::from("icd_test_token".to_string()),
        )
        .await
        .unwrap();
    let service = HttpPeerLinkService::new(
        records,
        tokens,
        Arc::new(Access {
            identity: (SOURCE_ENV, "mac"),
            paired: None,
        }),
        "test",
    )
    .unwrap();
    service.set_local(source, owner());
    Arc::new(service)
}

fn move_router(links: Arc<HttpPeerLinkService>, grant: Option<DeviceGrant>) -> Router {
    peer_route_mount(PeerRouteConfig {
        links: Some(links),
        ..PeerRouteConfig::default()
    })
    .protected
    .layer(Extension(CallerGrant(grant)))
}

const MOVE_T1: &str = "/api/webchat/v2/threads/t1/move";

/// A peer link never drives this machine's own move route, and a device
/// paired without `orchestration:operate` is refused; nothing is exported.
#[tokio::test]
async fn the_move_route_refuses_peer_links_and_devices_without_operate() {
    let source = Surface::exporting(two_parts());
    let links = linked_source(Arc::clone(&source), None).await;
    let peer = move_router(
        Arc::clone(&links),
        Some(peer_grant(Some(PeerLinkAccess::Full), DeviceScope::all())),
    );
    let (status, body) = post(&peer, MOVE_T1, json!({"environment": "fedora"})).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::FORBIDDEN, Some("peer_refused"))
    );

    let reader = move_router(
        links,
        Some(peer_grant(None, vec![DeviceScope::OrchestrationRead])),
    );
    let (status, body) = post(&reader, MOVE_T1, json!({"environment": "fedora"})).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::FORBIDDEN, Some("scope_required"))
    );
    assert!(source.calls(THREAD_MOVE_EXPORT_COMMAND_ID).is_empty());
}

/// One call carries every part to the linked computer (header on each,
/// `done` on the last, sent as this computer) and marks the thread moved
/// here with where it went.
#[tokio::test]
async fn one_call_carries_every_part_and_marks_the_source_moved() {
    let source = Surface::exporting(two_parts());
    let target = Surface::exporting(Vec::new());
    let links = linked_source(Arc::clone(&source), Some(Arc::clone(&target))).await;
    let router = move_router(links, None);
    let (status, body) = post(&router, MOVE_T1, json!({"environment": "Fedora"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "moved", "{body}");
    assert_eq!(body["remote_thread_id"], "remote-1");
    assert_eq!(body["to_environment_id"], TARGET_ENV);
    assert_eq!(body["to_environment_label"], "fedora");
    assert_eq!(body["notes"], json!(["landed"]));

    let imports = target.calls(THREAD_MOVE_IMPORT_COMMAND_ID);
    assert_eq!(imports.len(), 2);
    for (i, import) in imports.iter().enumerate() {
        assert_eq!(import["from_environment_id"], SOURCE_ENV);
        assert_eq!(import["from_label"], "mac");
        assert_eq!(import["header"]["source_thread_id"], "t1");
        assert_eq!(import["first_row"], i as u64);
        assert_eq!(import["done"], i == 1);
    }
    let exports: Vec<u64> = source
        .calls(THREAD_MOVE_EXPORT_COMMAND_ID)
        .iter()
        .map(|e| e["part"].as_u64().unwrap())
        .collect();
    assert_eq!(exports, vec![0, 1], "no abort on success");
    assert_eq!(
        source.calls(THREAD_MOVE_DONE_COMMAND_ID),
        vec![json!({
            "thread_id": "t1", "to_environment_id": TARGET_ENV,
            "to_label": "fedora", "to_thread_id": "remote-1"
        })]
    );
}

/// A target that does not have the thread (it failed before the final part,
/// refused the final part, or is too old to take a thread) leaves the source
/// free again and never marked moved. A final part that ends in nobody knows
/// what releases nothing: the target may have committed before its reply was
/// lost.
#[tokio::test]
async fn a_send_that_stops_releases_the_source() {
    // Non-final part 0 fails on the target -> source is aborted cleanly.
    let source = Surface::exporting(two_parts());
    let target = Arc::new(Surface {
        fail_import: Some(0),
        ..Surface::default()
    });
    let links = linked_source(Arc::clone(&source), Some(target)).await;
    let failed = links.carry_thread("t1", "fedora").await;
    assert!(failed.is_err(), "{failed:?}");
    let parts: Vec<u64> = source
        .calls(THREAD_MOVE_EXPORT_COMMAND_ID)
        .iter()
        .map(|e| e["part"].as_u64().unwrap())
        .collect();
    assert_eq!(parts, vec![0, u64::from(THREAD_MOVE_NOT_LANDED_PART)]);
    assert!(source.calls(THREAD_MOVE_DONE_COMMAND_ID).is_empty());

    // Final part 1 refused by the target, in words -> not landed either.
    let source = Surface::exporting(two_parts());
    let target = Arc::new(Surface {
        refuse_import: Some(1),
        ..Surface::default()
    });
    let links = linked_source(Arc::clone(&source), Some(target)).await;
    let refused = links.carry_thread("t1", "fedora").await;
    assert!(refused.is_err(), "{refused:?}");
    let parts: Vec<u64> = source
        .calls(THREAD_MOVE_EXPORT_COMMAND_ID)
        .iter()
        .map(|e| e["part"].as_u64().unwrap())
        .collect();
    assert_eq!(parts, vec![0, 1, u64::from(THREAD_MOVE_NOT_LANDED_PART)]);
    assert!(source.calls(THREAD_MOVE_DONE_COMMAND_ID).is_empty());

    // Final part 1 fails on the target -> target may have committed: held.
    let source = Surface::exporting(two_parts());
    let target = Arc::new(Surface {
        fail_import: Some(1),
        ..Surface::default()
    });
    let links = linked_source(Arc::clone(&source), Some(target)).await;
    let failed = links.carry_thread("t1", "fedora").await;
    assert!(failed.is_err(), "{failed:?}");
    let parts: Vec<u64> = source
        .calls(THREAD_MOVE_EXPORT_COMMAND_ID)
        .iter()
        .map(|e| e["part"].as_u64().unwrap())
        .collect();
    assert_eq!(parts, vec![0, 1], "the target may hold it");
    assert!(source.calls(THREAD_MOVE_DONE_COMMAND_ID).is_empty());

    // A target without the arrival route says to update it and aborts cleanly.
    let source = Surface::exporting(two_parts());
    let links = linked_source(Arc::clone(&source), None).await;
    let old = links.carry_thread("t1", "fedora").await;
    match old {
        Err(PeerLinkError::Refused(message)) => assert!(message.contains("update"), "{message}"),
        other => panic!("expected a refusal naming the update: {other:?}"),
    }
    let parts: Vec<u64> = source
        .calls(THREAD_MOVE_EXPORT_COMMAND_ID)
        .iter()
        .map(|e| e["part"].as_u64().unwrap())
        .collect();
    assert_eq!(parts, vec![0, u64::from(THREAD_MOVE_NOT_LANDED_PART)]);
    assert!(source.calls(THREAD_MOVE_DONE_COMMAND_ID).is_empty());
}

/// The target holds the thread but `done` fails here: the answer says so
/// (never "moved"), and the source is NOT told the send stopped: its
/// journal keeps the thread fenced, as the target's copy is the live one.
#[tokio::test]
async fn a_landed_thread_whose_done_fails_is_never_released_on_the_source() {
    let source = Arc::new(Surface {
        pages: two_parts(),
        fail_done: true,
        ..Surface::default()
    });
    let target = Surface::exporting(Vec::new());
    let links = linked_source(Arc::clone(&source), Some(target)).await;
    let answer = links.carry_thread("t1", "fedora").await.unwrap();
    assert_eq!(answer["status"], "moved_unconfirmed", "{answer}");
    assert_eq!(answer["remote_thread_id"], "remote-1");
    let warning = answer["warning"].as_str().unwrap_or_default();
    assert!(warning.contains("move it again"), "{warning}");
    let parts: Vec<u64> = source
        .calls(THREAD_MOVE_EXPORT_COMMAND_ID)
        .iter()
        .map(|e| e["part"].as_u64().unwrap())
        .collect();
    assert_eq!(parts, vec![0, 1], "no abort once the target holds it");
    assert_eq!(source.calls(THREAD_MOVE_DONE_COMMAND_ID).len(), 1);
}

// ── link records and tokens on the source ───────────────────────────────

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
