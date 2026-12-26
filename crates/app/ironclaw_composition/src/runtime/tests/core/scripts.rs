//! Scripts through a whole runtime: the engine's tool, the real Blood
//! compiler, a shell command, and a note in the person's inbox. Without a
//! compiler on this computer there is nothing to run, and the test says so.

use ironclaw_orchestrator::engine::CallContext;
use ironclaw_orchestrator::model::ThreadScope as OrchestratorScope;
use serde_json::json;

use super::*;

#[tokio::test]
async fn an_agent_runs_a_script_and_sets_one_up_that_tells_the_person() {
    let root = tempfile::tempdir().expect("tempdir");
    let workspace = tempfile::tempdir().expect("workspace");
    std::fs::write(workspace.path().join("greeting.txt"), "hello from disk\n").expect("a file");
    let home_dir = root.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home");
    let home =
        RebornHome::resolve_from_env_parts(Some(home_dir.as_os_str().to_os_string()), None, None)
            .expect("valid home");
    let input = RebornRuntimeInput::from_build_input(
        crate::deployment::local_filesystem_build_input(
            "script-owner",
            root.path().join("standalone"),
        )
        .with_local_runtime_workspace_root(workspace.path().to_path_buf())
        .with_runtime_policy(standalone_runtime_policy()),
    )
    .with_boot_config(RebornBootConfig::new(home, RebornProfile::Standalone))
    .with_identity(RebornRuntimeIdentity {
        tenant_id: "script-tenant".to_string(),
        agent_id: "script-agent".to_string(),
        source_binding_id: "script-source".to_string(),
        reply_target_binding_id: "script-reply".to_string(),
    })
    .with_model_gateway_override(Arc::new(RecordingGateway {
        reply: "ok".to_string(),
        requests: Arc::new(StdMutex::new(Vec::new())),
    }));
    let runtime = build_reborn_runtime(input).await.expect("runtime builds");
    let _surface = runtime.product_surface(None).expect("product surface");
    let engine = Arc::clone(runtime.orchestrator.as_ref().expect("an orchestrator"));

    let scope = OrchestratorScope {
        tenant_id: TenantId::new("script-tenant").expect("tenant"),
        user_id: UserId::new("script-owner").expect("user"),
        agent_id: Some(AgentId::new("script-agent").expect("agent")),
        project_id: None,
    };
    let thread = ThreadId::new("script-thread").expect("thread");
    let record = engine
        .ensure_thread(&thread, &scope, None)
        .await
        .expect("a thread");
    let ctx = CallContext::as_thread(&record, None);

    let ran = engine
        .call_tool(
            "zlo_script",
            &ctx,
            &json!({"code": "zlo.out(zlo.sh_ok(\"cat greeting.txt\")?)"}),
        )
        .await;
    if ran["error"] == "scripts_unavailable" {
        eprintln!("skipped: {ran}");
        runtime.shutdown().await.expect("runtime shutdown");
        return;
    }
    assert_eq!(
        (&ran["ok"], &ran["output"]),
        (&json!(true), &json!("hello from disk")),
        "{ran}"
    );
    assert_eq!(ran["uses"], json!(["sh"]), "{ran}");

    let made = engine
        .call_tool(
            "t3_schedule",
            &ctx,
            &json!({"action": "create", "title": "Greeting", "schedule": {"type": "manual"},
                    "script": "let n = zlo.kv_get(\"n\")?.as_int() + 1\nzlo.kv_set(\"n\", n)?\nzlo.notify(\"Greeting\", \"run $n\")?\nzlo.out(n)"}),
        )
        .await;
    assert_eq!(made["schedule"]["kind"], "script", "{made}");
    assert_eq!(made["schedule"]["uses"], json!(["notify"]), "{made}");
    let id = made["schedule"]["id"].clone();
    let started = engine
        .call_tool("t3_schedule", &ctx, &json!({"action": "run_now", "id": id}))
        .await;
    assert_eq!(started["ok"], true, "{started}");
    let last = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let list = engine.schedule_list_for(&scope).await.expect("schedules");
            let last = list["schedules"][0]["lastRun"].clone();
            if last["status"] != "running" {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the run ends");
    assert_eq!(
        (&last["status"], &last["output"]),
        (&json!("completed"), &json!(1)),
        "{last}"
    );
    runtime.shutdown().await.expect("runtime shutdown");
}
