//! Everything a running engine serves (channels, the WebUI, the
//! OpenAI-compatible routes) shares one product surface, so the work around a
//! finished turn is done, and paid for, once.
//!
//! Boots `build_reborn_runtime` the way `zlo serve` does, with a real boot
//! config whose chat model and task models are one local endpoint. The
//! endpoint records every request it gets: that is what a person pays for.
//!
//! Tier note: like `config_reload.rs`, this needs the composed runtime with a
//! boot config (the task models are read from its home folder), which
//! `RebornIntegrationHarness` does not wire.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use ironclaw_assistant::{CREATE_THREAD_COMMAND, SUBMIT_TURN_COMMAND};
use ironclaw_composition::{
    RebornRuntime, RebornRuntimeIdentity, RebornRuntimeInput, build_openai_compat_route_mount,
    build_reborn_runtime, local_filesystem_build_input, standalone_runtime_policy,
};
use ironclaw_config::{RebornBootConfig, RebornHome, RebornProfile};
use ironclaw_host_api::ids::{ActivityId, AgentId, TenantId, UserId};
use ironclaw_product_contracts::inbound_requests::{
    ProductCreateThreadRequest, ProductSubmitTurnRequest,
};
use ironclaw_product_contracts::mission::{MISSION_MAP_VIEW, MapProject, OutcomeSource};
use ironclaw_product_contracts::surface::{BoundProductSurface, ProductSurfaceCaller};
use serde_json::{Value, json};
use tempfile::TempDir;

const TENANT: &str = "one-surface-tenant";
const AGENT: &str = "one-surface-agent";
const OWNER: &str = "one-surface-owner";
const RESULT: &str = "The poster went to print.";

/// What each request to the model was for.
#[derive(Clone, Default)]
struct Asked(Arc<Mutex<Vec<&'static str>>>);

impl Asked {
    fn times(&self, purpose: &str) -> usize {
        let asked = self.0.lock().expect("lock");
        asked.iter().filter(|p| **p == purpose).count()
    }
}

async fn chat(State(asked): State<Asked>, Json(body): Json<Value>) -> Response {
    let system = body["messages"][0]["content"].to_string();
    let (purpose, answer) = if system.contains("You name conversations") {
        ("title", "Poster for the spring launch".to_string())
    } else if system.contains("You put the report of an agent") {
        ("outcome", format!("Result: {RESULT}"))
    } else {
        ("chat", "The poster is at the printer.".to_string())
    };
    asked.0.lock().expect("lock").push(purpose);
    if purpose != "chat" {
        // As long as a quick model takes: whoever else is about to ask the
        // same has asked by the time the first answer is kept.
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let usage = json!({"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2});
    if body["stream"] == json!(true) {
        let chunk = json!({"id": "c", "object": "chat.completion.chunk", "created": 1, "model": "m",
            "choices": [{"index": 0, "delta": {"role": "assistant", "content": answer},
                "finish_reason": "stop"}], "usage": usage});
        let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
        return ([("content-type", "text/event-stream")], sse).into_response();
    }
    Json(
        json!({"id": "c", "object": "chat.completion", "created": 1, "model": "m",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": answer},
            "finish_reason": "stop"}], "usage": usage}),
    )
    .into_response()
}

/// A runtime whose chats, titles and results all run on one local endpoint.
async fn boot() -> (TempDir, RebornRuntime, Asked) {
    let asked = Asked::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(chat))
        .with_state(asked.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind endpoint");
    let url = format!("http://{}/v1", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve endpoint") });

    let root = tempfile::tempdir().expect("tempdir");
    let home_dir = root.path().join("zlo-home");
    std::fs::create_dir_all(&home_dir).expect("home dir");
    let providers = json!([{"id": "local-llm", "protocol": "open_ai_completions",
        "default_base_url": url, "model_env": "ONE_SURFACE_TEST_MODEL", "default_model": "m",
        "description": "Local"}]);
    let choice = json!({"provider_id": "local-llm", "model": "small"});
    let home = RebornHome::resolve_from_env_parts(Some(home_dir.clone().into()), None, None)
        .expect("home");
    for (path, text) in [
        (home.providers_file_path(), providers.to_string()),
        (
            home_dir.join("task_models.json"),
            json!({"thread_titles": choice, "outcomes": choice}).to_string(),
        ),
        (
            home.config_file_path(),
            "[llm.default]\nprovider_id = \"local-llm\"\nmodel = \"m\"\n".to_string(),
        ),
    ] {
        std::fs::write(path, text).expect("write settings");
    }
    let input = RebornRuntimeInput::from_build_input(
        local_filesystem_build_input(OWNER, root.path().join("storage"))
            .with_runtime_policy(standalone_runtime_policy().expect("standalone policy")),
    )
    .with_boot_config(RebornBootConfig::new(home, RebornProfile::Standalone))
    .with_identity(RebornRuntimeIdentity {
        tenant_id: TENANT.to_string(),
        agent_id: AGENT.to_string(),
        source_binding_id: "one-surface-source".to_string(),
        reply_target_binding_id: "one-surface-reply".to_string(),
    });
    let runtime = build_reborn_runtime(input).await.expect("runtime builds");
    (root, runtime, asked)
}

fn surface(runtime: &RebornRuntime) -> BoundProductSurface {
    let caller = ProductSurfaceCaller::new(
        TenantId::new(TENANT).expect("tenant"),
        UserId::new(OWNER).expect("user"),
        Some(AgentId::new(AGENT).expect("agent")),
        None,
    );
    BoundProductSurface::new(runtime.product_surface().expect("product surface"), caller)
}

/// The project of `thread` on the map, once what came of it is told.
async fn told(runtime: &RebornRuntime, thread: &str) -> MapProject {
    let read = async {
        loop {
            let map = MISSION_MAP_VIEW
                .query_on(&surface(runtime), json!({}), None)
                .await
                .expect("the map");
            let mut projects = map.profiles.into_iter().flat_map(|p| p.projects);
            if let Some(project) =
                projects.find(|p| p.lead_thread_id == thread && p.outcome.is_some())
            {
                return project;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), read)
        .await
        .expect("what came of the turn is told")
}

#[tokio::test]
async fn a_finished_turn_asks_each_task_model_once_however_many_surfaces_serve() {
    let (_root, runtime, asked) = boot().await;
    // As `zlo serve` starts: the channel host asked for a surface while the
    // runtime was built, the WebUI and the OpenAI-compatible routes do now.
    let webui = runtime.product_surface().expect("product surface");
    let openai = build_openai_compat_route_mount(
        &runtime,
        TenantId::new(TENANT).expect("tenant"),
        AgentId::new(AGENT).expect("agent"),
        None,
    )
    .await
    .expect("OpenAI-compatible routes");

    let created = CREATE_THREAD_COMMAND
        .invoke_on(
            &surface(&runtime),
            ProductCreateThreadRequest {
                client_action_id: Some("create".to_string()),
                requested_thread_id: None,
                project_id: None,
            },
            ActivityId::new(),
        )
        .await
        .expect("thread");
    let thread = created.thread.thread_id.to_string();
    SUBMIT_TURN_COMMAND
        .invoke_on(
            &surface(&runtime),
            ProductSubmitTurnRequest {
                client_action_id: Some("send".to_string()),
                thread_id: Some(thread.clone()),
                content: Some("Where is the poster?".to_string()),
                ..ProductSubmitTurnRequest::default()
            },
            ActivityId::new(),
        )
        .await
        .expect("message sends");
    // Nobody but the runtime holds a surface while the turn is followed up.
    drop((webui, openai));

    let project = told(&runtime, &thread).await;
    assert_eq!(project.outcome.as_deref(), Some(RESULT));
    assert_eq!(project.outcome_source, Some(OutcomeSource::TaskModel));
    assert!(project.earlier.is_empty(), "{:?}", project.earlier);
    let times = ["chat", "title", "outcome"].map(|purpose| asked.times(purpose));
    assert_eq!(
        times,
        [1, 1, 1],
        "requests for the chat, its title, its result"
    );
    let one = runtime.product_surface().expect("product surface");
    let other = runtime.product_surface().expect("product surface");
    assert!(Arc::ptr_eq(&one, &other), "one surface for all");
    drop((one, other));
    runtime.shutdown().await.expect("shutdown");
}
