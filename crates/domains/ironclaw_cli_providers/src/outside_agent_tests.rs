use std::sync::Mutex;

use ironclaw_host_api::ids::{TenantId, UserId};
use ironclaw_product_contracts::environment_access::DeviceId;
use ironclaw_product_contracts::peer::{EnvironmentResources, OutsideSessionId};

use super::*;
use crate::bridge::DEFAULT_APPROVAL_TIMEOUT;

/// The peer-link path, recording who called what.
#[derive(Default)]
struct Fenced(Mutex<Vec<(PeerCaller, String)>>);

#[async_trait]
impl PeerToolHandler for Fenced {
    async fn call_peer_tool(&self, caller: PeerCaller, tool: &str, _input: Value) -> Value {
        self.0.lock().unwrap().push((caller, tool.to_string()));
        json!({"ok": true, "fenced": true})
    }
    async fn resources(&self) -> EnvironmentResources {
        EnvironmentResources::default()
    }
    fn tool_catalog(&self) -> Vec<PeerToolSpec> {
        vec![PeerToolSpec {
            name: "t3_delegate".into(),
            description: "d".into(),
            input_schema: json!({"type": "object", "properties": {"task": {}}}),
        }]
    }
}

/// One reading tool (runs without asking), one writing tool (asks), one
/// the person disabled (refused).
#[derive(Default)]
struct Tools(Mutex<Vec<(String, String, String)>>);

#[async_trait]
impl BridgeToolProvider for Tools {
    fn tools(&self) -> Vec<Value> {
        ["memory_read", "memory_write", "disabled_tool"]
            .iter()
            .map(|name| json!({"name": name, "description": "d", "inputSchema": {}}))
            .collect()
    }
    fn handles(&self, name: &str) -> bool {
        self.tools().iter().any(|tool| tool["name"] == name)
    }
    async fn call_approval(&self, _grant: &SessionGrant, name: &str) -> BridgeCallApproval {
        match name {
            "memory_read" => BridgeCallApproval::Allow,
            "disabled_tool" => BridgeCallApproval::Refuse("Turned off in Settings.".into()),
            _ => BridgeCallApproval::Ask,
        }
    }
    async fn call(&self, _thread: &ThreadRecord, _name: &str, _arguments: &Value) -> Value {
        unreachable!("outside calls carry the session's run")
    }
    async fn call_in_run(
        &self,
        thread: &ThreadRecord,
        run_id: &str,
        name: &str,
        _arguments: &Value,
    ) -> Value {
        self.0.lock().unwrap().push((
            thread.thread_id.as_str().to_string(),
            run_id.to_string(),
            name.to_string(),
        ));
        json!({"content": [{"type": "text", "text": "ok"}], "isError": false})
    }
}

struct Rig {
    host: OutsideAgentHost,
    engine: Arc<Engine>,
    fenced: Arc<Fenced>,
    tools: Arc<Tools>,
    _dir: tempfile::TempDir,
}

async fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("o.db"))
            .build()
            .await
            .unwrap(),
    );
    let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
    let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
    let bridge = CliBridge::new(DEFAULT_APPROVAL_TIMEOUT);
    let tools = Arc::new(Tools::default());
    bridge.add_tool_provider(tools.clone());
    let fenced = Arc::new(Fenced::default());
    let scope = ThreadScope {
        tenant_id: TenantId::new("t").unwrap(),
        user_id: UserId::new("operator").unwrap(),
        agent_id: None,
        project_id: None,
    };
    Rig {
        host: OutsideAgentHost::new(Arc::clone(&engine), bridge, fenced.clone(), scope),
        engine,
        fenced,
        tools,
        _dir: dir,
    }
}

fn caller(access: PeerLinkAccess, session: Option<OutsideSessionId>) -> OutsideAgentCaller {
    OutsideAgentCaller {
        device_id: DeviceId::new("0123456789abcdef0123456789abcdef").unwrap(),
        label: "terminal".into(),
        access,
        session,
    }
}

fn names(tools: &[PeerToolSpec]) -> Vec<&str> {
    tools.iter().map(|tool| tool.name.as_str()).collect()
}

#[tokio::test]
async fn full_access_lists_every_tool_with_environment_and_read_only_lists_only_reads() {
    let rig = rig().await;
    let full = rig.host.tools(&caller(PeerLinkAccess::Full, None)).await;
    let listed = names(&full);
    for name in [
        "t3_delegate",
        "t3_environment_link",
        "t3_request_secret",
        "memory_read",
        "memory_write",
        "disabled_tool",
    ] {
        assert!(listed.contains(&name), "{name} missing from {listed:?}");
    }
    let delegate = full.iter().find(|t| t.name == "t3_delegate").unwrap();
    assert!(
        delegate.input_schema["properties"]
            .get("environment")
            .is_some(),
        "Full access keeps environment"
    );
    assert_eq!(listed.len(), listed.iter().collect::<HashSet<_>>().len());

    for access in [PeerLinkAccess::ReadOnly, PeerLinkAccess::Operate] {
        let fenced = rig.host.tools(&caller(access, None)).await;
        assert_eq!(
            names(&fenced),
            vec!["t3_delegate", "memory_read"],
            "{access}"
        );
    }
    // Listing makes no thread.
    assert!(
        rig.engine
            .store()
            .thread(&OutsideAgentHost::thread_id(&caller(PeerLinkAccess::Full, None)).unwrap())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn full_access_runs_as_its_session_thread_and_keeps_environment() {
    let rig = rig().await;
    let session = OutsideSessionId::mint();
    let full = caller(PeerLinkAccess::Full, Some(session.clone()));
    let answer = rig
        .host
        .call(
            &full,
            "t3_delegate",
            json!({"task": "look around", "environment": "vps"}),
        )
        .await
        .unwrap();
    // Forwarded, not stripped: this machine has no links to forward over.
    assert_eq!(
        answer["structuredContent"]["error"], "peer_links_unavailable",
        "{answer}"
    );
    assert!(
        rig.fenced.0.lock().unwrap().is_empty(),
        "Full is not fenced"
    );
    let thread = rig
        .engine
        .store()
        .thread(
            &ThreadId::new(format!(
                "outside-agent-0123456789abcdef0123456789abcdef-{session}"
            ))
            .unwrap(),
        )
        .await
        .unwrap()
        .expect("the session's thread was made");
    assert_eq!(thread.title.as_deref(), Some("Outside agent · terminal"));
    assert_eq!(thread.scope.user_id.as_str(), "operator");
}

#[tokio::test]
async fn fenced_access_goes_through_the_peer_path() {
    let rig = rig().await;
    for access in [PeerLinkAccess::ReadOnly, PeerLinkAccess::Operate] {
        let answer = rig
            .host
            .call(&caller(access, None), "t3_delegate", json!({"task": "x"}))
            .await
            .unwrap();
        assert_eq!(answer["structuredContent"]["fenced"], true);
        // Tools the fenced catalog leaves out are unknown, never run here.
        assert!(
            rig.host
                .call(&caller(access, None), "t3_environment_link", json!({}))
                .await
                .is_none()
        );
    }
    let calls = rig.fenced.0.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0.access, PeerLinkAccess::ReadOnly);
    assert_eq!(calls[1].0.access, PeerLinkAccess::Operate);
    assert!(calls.iter().all(|(c, _)| c.caller_key == "outside-agent"));
}

#[tokio::test]
async fn bridge_tools_follow_their_approval_and_never_auto_approve() {
    let rig = rig().await;
    let session = OutsideSessionId::mint();
    let full = caller(PeerLinkAccess::Full, Some(session.clone()));
    let read = rig
        .host
        .call(&full, "memory_read", json!({"path": "a"}))
        .await
        .unwrap();
    assert_eq!(read["isError"], false);
    let ask = rig
        .host
        .call(&full, "memory_write", json!({}))
        .await
        .unwrap();
    assert_eq!(ask["structuredContent"]["error"], "approval_required");
    assert_eq!(ask["isError"], true);
    let refused = rig
        .host
        .call(&full, "disabled_tool", json!({}))
        .await
        .unwrap();
    assert_eq!(
        refused["structuredContent"]["message"],
        "Turned off in Settings."
    );
    // A read-only device: reads run, writes are refused by access.
    let reader = caller(PeerLinkAccess::ReadOnly, None);
    let write = rig
        .host
        .call(&reader, "memory_write", json!({}))
        .await
        .unwrap();
    assert_eq!(write["structuredContent"]["error"], "access_refused");
    assert_eq!(
        rig.host
            .call(&reader, "memory_read", json!({}))
            .await
            .unwrap()["isError"],
        false
    );
    // Only the two reads reached the provider, each as its session.
    let calls = rig.tools.0.lock().unwrap().clone();
    assert_eq!(
        calls,
        vec![
            (
                format!("outside-agent-0123456789abcdef0123456789abcdef-{session}"),
                format!("outside-{session}"),
                "memory_read".to_string()
            ),
            (
                "outside-agent-0123456789abcdef0123456789abcdef".to_string(),
                "outside".to_string(),
                "memory_read".to_string()
            ),
        ]
    );
    assert!(rig.host.call(&full, "nope", json!({})).await.is_none());
}
