//! `zlo_environments` / `zlo_environments_forget` through the bridge's MCP
//! route with a real engine and recording peer links.

use std::sync::Mutex;
use std::time::Duration;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::environment_access::EnvironmentId;
use ironclaw_product_contracts::peer::{
    BalancePreference, LinkEnvironmentRequest, PeerLinkService, PeerToolRequest,
};

use super::super::cli_manager_bridge::tests::{Route, engine, thread};
use super::*;

const VPS: &str = "0b7c1f6e-1a2b-4c3d-8e9f-001122334455";
const DESKTOP: &str = "1c8d2a7f-2b3c-4d5e-9fa0-112233445566";

#[derive(Default)]
struct Links {
    forgotten: Mutex<Vec<String>>,
}

fn link(id: &str, label: &str) -> PeerLinkSummary {
    serde_json::from_value(json!({
        "environment_id": id,
        "label": label,
        "urls": [format!("http://{label}.tail:3000")],
        "access": "full",
        "linked_at": "2026-12-01T00:00:00Z",
        "expires_at": "2099-01-01T00:00:00Z",
        "revoked": label == "desktop",
    }))
    .unwrap()
}

#[async_trait]
impl PeerLinkService for Links {
    async fn local_environment(&self) -> Result<(EnvironmentId, String), PeerLinkError> {
        Ok((
            EnvironmentId::new("2d9e3b80-3c4d-4e5f-a0b1-223344556677").unwrap(),
            "laptop".into(),
        ))
    }
    async fn links(&self) -> Result<Vec<PeerLinkSummary>, PeerLinkError> {
        let forgotten = self.forgotten.lock().unwrap().clone();
        Ok([link(VPS, "vps"), link(DESKTOP, "desktop")]
            .into_iter()
            .filter(|l| !forgotten.contains(&l.environment_id))
            .collect())
    }
    async fn link(&self, _: LinkEnvironmentRequest) -> Result<PeerLinkSummary, PeerLinkError> {
        Err(PeerLinkError::Unavailable)
    }
    async fn forget(&self, environment_id: &str) -> Result<bool, PeerLinkError> {
        self.forgotten
            .lock()
            .unwrap()
            .push(environment_id.to_string());
        Ok(true)
    }
    async fn set_preference(
        &self,
        _: &str,
        _: BalancePreference,
    ) -> Result<PeerLinkSummary, PeerLinkError> {
        Err(PeerLinkError::Unavailable)
    }
    async fn call_tool(
        &self,
        _: &str,
        _: &str,
        _: PeerToolRequest,
    ) -> Result<Value, PeerLinkError> {
        Err(PeerLinkError::Unavailable)
    }
    async fn resources(&self, environment_id: &str) -> Result<EnvironmentResources, PeerLinkError> {
        if environment_id == VPS {
            Ok(EnvironmentResources {
                cpu_count: 8,
                load_1m: 2.0,
                memory_total_bytes: 100,
                memory_available_bytes: 50,
                active_turns: 1,
                ..EnvironmentResources::default()
            })
        } else {
            Err(PeerLinkError::Revoked("desktop".into()))
        }
    }
}

async fn route(links: Option<Arc<Links>>) -> (tempfile::TempDir, Route) {
    let (dir, engine) = engine().await;
    if let Some(links) = links {
        engine.set_peer_links(links);
    }
    let id = thread(&engine, "thread-a", "u").await;
    let bridge = CliBridge::new(Duration::from_secs(10));
    register_environments_bridge_tool(&bridge, &engine);
    (dir, Route::new(bridge, engine, &id))
}

#[tokio::test]
async fn list_answers_this_computer_and_every_link() {
    let (_dir, route) = route(Some(Arc::new(Links::default()))).await;
    let names = route.names().await;
    assert!(
        names.contains(&ENVIRONMENTS_TOOL_NAME.to_string()),
        "{names:?}"
    );
    assert!(
        names.contains(&ENVIRONMENTS_FORGET_TOOL_NAME.to_string()),
        "{names:?}"
    );

    let (error, view) = route
        .call(ENVIRONMENTS_TOOL_NAME, json!({"action": "list"}))
        .await;
    assert!(!error, "{view}");
    assert_eq!(view["available"], json!(true));
    assert_eq!(view["this"]["label"], json!("laptop"));
    assert!(view["this"]["resources"]["cpuCount"].is_number());
    let linked = view["linked"].as_array().unwrap();
    assert_eq!(linked.len(), 2);
    let vps = &linked[0];
    assert_eq!(vps["environmentId"], json!(VPS));
    assert_eq!(vps["label"], json!("vps"));
    assert_eq!(vps["access"], json!("full"));
    assert_eq!(vps["urls"], json!(["http://vps.tail:3000"]));
    assert_eq!(vps["revoked"], json!(false));
    assert!(vps["expiresAt"].is_string());
    assert_eq!(linked[1]["revoked"], json!(true));
}

#[tokio::test]
async fn resources_reads_a_linked_computer_by_label() {
    let (_dir, route) = route(Some(Arc::new(Links::default()))).await;
    let (error, view) = route
        .call(ENVIRONMENTS_TOOL_NAME, json!({"action": "resources"}))
        .await;
    assert!(!error, "{view}");
    assert!(view["this"]["memoryTotalBytes"].is_number());
    assert!(view.get("environment").is_none());

    let (error, view) = route
        .call(
            ENVIRONMENTS_TOOL_NAME,
            json!({"action": "resources", "environment": "VPS"}),
        )
        .await;
    assert!(!error, "{view}");
    assert_eq!(view["environment"]["environmentId"], json!(VPS));
    assert_eq!(view["environment"]["reachable"], json!(true));
    assert_eq!(view["environment"]["resources"]["cpuCount"], json!(8));
    assert_eq!(view["environment"]["resources"]["activeTurns"], json!(1));

    // A revoked link answers its state, not a tool failure.
    let (error, view) = route
        .call(
            ENVIRONMENTS_TOOL_NAME,
            json!({"action": "resources", "environment": "desktop"}),
        )
        .await;
    assert!(!error, "{view}");
    assert_eq!(view["environment"]["reachable"], json!(false));
    assert_eq!(
        view["environment"]["error"],
        json!(PeerLinkError::Revoked(String::new()).code())
    );

    let (error, view) = route
        .call(
            ENVIRONMENTS_TOOL_NAME,
            json!({"action": "resources", "environment": "nope"}),
        )
        .await;
    assert!(error);
    assert_eq!(view["error"], json!("not_linked"));
}

#[tokio::test]
async fn forget_removes_the_named_link_and_reads_back() {
    let links = Arc::new(Links::default());
    let (_dir, route) = route(Some(Arc::clone(&links))).await;
    let (error, out) = route
        .call(ENVIRONMENTS_FORGET_TOOL_NAME, json!({"environment": "vps"}))
        .await;
    assert!(!error, "{out}");
    assert_eq!(out["forgotten"], json!(true));
    assert_eq!(out["environmentId"], json!(VPS));
    assert_eq!(*links.forgotten.lock().unwrap(), vec![VPS.to_string()]);
    let (_, view) = route
        .call(ENVIRONMENTS_TOOL_NAME, json!({"action": "list"}))
        .await;
    let labels: Vec<&str> = view["linked"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["desktop"]);

    let (error, out) = route
        .call(ENVIRONMENTS_FORGET_TOOL_NAME, json!({"environment": "vps"}))
        .await;
    assert!(error);
    assert_eq!(out["error"], json!("not_linked"));
    assert_eq!(
        links.forgotten.lock().unwrap().len(),
        1,
        "nothing else forgotten"
    );
}

#[tokio::test]
async fn without_peer_links_reads_answer_and_forget_refuses() {
    let (_dir, route) = route(None).await;
    let (error, view) = route
        .call(ENVIRONMENTS_TOOL_NAME, json!({"action": "list"}))
        .await;
    assert!(!error, "{view}");
    assert_eq!(view["available"], json!(false));
    assert_eq!(view["linked"], json!([]));
    assert!(view["this"]["resources"]["cpuCount"].is_number());

    let (error, _) = route
        .call(ENVIRONMENTS_TOOL_NAME, json!({"action": "resources"}))
        .await;
    assert!(!error);
    let (error, view) = route
        .call(
            ENVIRONMENTS_TOOL_NAME,
            json!({"action": "resources", "environment": "vps"}),
        )
        .await;
    assert!(error);
    assert_eq!(view["error"], json!("peer_links_unavailable"));

    let (error, out) = route
        .call(ENVIRONMENTS_FORGET_TOOL_NAME, json!({"environment": "vps"}))
        .await;
    assert!(error);
    assert_eq!(out["error"], json!("peer_links_unavailable"));
}

#[tokio::test]
async fn bad_arguments_are_model_visible_errors() {
    let (_dir, route) = route(Some(Arc::new(Links::default()))).await;
    for (name, arguments) in [
        (
            ENVIRONMENTS_TOOL_NAME,
            json!({"action": "forget", "environment": "vps"}),
        ),
        (ENVIRONMENTS_TOOL_NAME, json!({})),
        (ENVIRONMENTS_FORGET_TOOL_NAME, json!({})),
        (
            ENVIRONMENTS_FORGET_TOOL_NAME,
            json!({"environment": "vps", "action": "forget"}),
        ),
    ] {
        let (error, out) = route.call(name, arguments.clone()).await;
        assert!(error, "{name} {arguments}");
        assert_eq!(
            out["error"],
            json!("invalid_arguments"),
            "{name} {arguments}: {out}"
        );
    }
}

#[tokio::test]
async fn reads_run_without_asking_and_forget_always_asks() {
    let (_dir, engine) = engine().await;
    let tools = EnvironmentsBridgeTools {
        engine: Arc::downgrade(&engine),
    };
    let grant = SessionGrant {
        thread_id: ThreadId::new("thread-a").unwrap(),
        run_id: "r".into(),
    };
    assert_eq!(
        tools.call_approval(&grant, ENVIRONMENTS_TOOL_NAME).await,
        BridgeCallApproval::Allow
    );
    assert_eq!(
        tools
            .call_approval(&grant, ENVIRONMENTS_FORGET_TOOL_NAME)
            .await,
        BridgeCallApproval::Ask
    );
}
