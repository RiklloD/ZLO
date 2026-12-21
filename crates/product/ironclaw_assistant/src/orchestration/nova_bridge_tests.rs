//! Nova's tools through the bridge's MCP route, over the real product surface.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_cli_providers::bridge::CliBridge;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::model::{Author, RuntimeId, ThreadRecord};
use ironclaw_orchestrator::profiles::{ProfileOwner, parse_profile_slug};
use ironclaw_orchestrator::runtime::{
    CreateThread, CreatedThread, HistoryMessage, RuntimeCapabilities, RuntimeError, SteerHow,
    SteerOutcome, TurnAdmission, TurnInput, TurnRuntime,
};
use ironclaw_product_contracts::mission::{
    MISSION_NOVA_THREAD_COMMAND_ID, MissionNovaThreadResponse,
};
use ironclaw_product_contracts::profiles::ProfileSettings;
use ironclaw_product_contracts::surface::ProductSurface;
use serde_json::json;

use super::super::cli_manager_bridge::tests::Route;
use super::super::mission_tests::{invoke_cmd, scope, setup};
use super::register_host_bridge_tools;
use crate::orchestration::NovaSurfaceHandle;

/// Nova's thread and an ordinary one, each with its CLI session on the same
/// bridge, beside another provider's tools.
struct Rig {
    _dir: tempfile::TempDir,
    _surface: Arc<dyn ProductSurface>,
    /// Nova's thread.
    thread: ThreadId,
    nova: Route,
    other: Route,
}

async fn rig() -> Rig {
    let (dir, _db, engine, _catalog, _hints, surface) = setup().await;
    let nova: MissionNovaThreadResponse =
        invoke_cmd(&surface, MISSION_NOVA_THREAD_COMMAND_ID, json!({})).await;
    engine
        .store()
        .create_profile(
            &ProfileOwner::from(&scope()),
            &parse_profile_slug("prod").unwrap(),
            &ProfileSettings {
                display_name: "Prod".into(),
                ..ProfileSettings::default()
            },
        )
        .await
        .unwrap();
    let other = ThreadId::new("ordinary").unwrap();
    engine.ensure_thread(&other, &scope(), None).await.unwrap();
    let surface: Arc<dyn ProductSurface> = Arc::new(surface);
    let handle = Arc::new(NovaSurfaceHandle::new());
    handle.bind(&surface);
    let bridge = CliBridge::new(Duration::from_secs(10));
    register_host_bridge_tools(&bridge, &engine, &handle);
    // A second product surface over the same runtime registers again.
    register_host_bridge_tools(&bridge, &engine, &handle);
    let nova = ThreadId::new(nova.thread_id).unwrap();
    Rig {
        _dir: dir,
        _surface: surface,
        thread: nova.clone(),
        nova: Route::new(Arc::clone(&bridge), Arc::clone(&engine), &nova),
        other: Route::new(bridge, engine, &other),
    }
}

/// Starts every turn it is asked for, as the run the sessions are for.
struct Loop;

#[async_trait]
impl TurnRuntime for Loop {
    fn id(&self) -> RuntimeId {
        RuntimeId::new("ironclaw").unwrap()
    }
    fn runs_host_tools_only(&self) -> bool {
        true
    }
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities::default()
    }
    async fn create_thread(&self, _: CreateThread) -> Result<CreatedThread, RuntimeError> {
        Err(RuntimeError::Unsupported("threads"))
    }
    async fn start_turn(
        &self,
        _: &ThreadRecord,
        _: TurnInput,
    ) -> Result<TurnAdmission, RuntimeError> {
        Ok(TurnAdmission::Started {
            run_id: Some("r".into()),
        })
    }
    async fn steer(
        &self,
        _: &ThreadRecord,
        _: &str,
        _: SteerHow,
    ) -> Result<SteerOutcome, RuntimeError> {
        Err(RuntimeError::Unsupported("steer"))
    }
    async fn cancel(&self, _: &ThreadRecord, _: &str) -> Result<(), RuntimeError> {
        Ok(())
    }
    async fn history(
        &self,
        _: &ThreadRecord,
        _: usize,
    ) -> Result<Vec<HistoryMessage>, RuntimeError> {
        Ok(Vec::new())
    }
}

/// Nova's session has its four tools and no way to anything else on the
/// route: not the orchestrator's, not another provider's.
#[tokio::test]
async fn novas_session_has_its_four_tools_and_nothing_else() {
    let rig = rig().await;
    assert_eq!(
        rig.nova.names().await,
        [
            "mission_read",
            "mission_read_answer",
            "mission_start",
            "mission_present"
        ]
    );
    for name in ["t3_delegate", "zlo_environments", "no_such_tool"] {
        let answer = rig
            .nova
            .send(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {"name": name, "arguments": {"task": "x", "action": "list"}}}))
            .await;
        assert_eq!(answer["error"]["code"], json!(-32602), "{name}: {answer}");
    }
    let (failed, read) = rig.nova.call("mission_read", json!({"mode": "map"})).await;
    assert!(!failed, "{read}");
    assert!(
        read["map"]["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["profile_id"] == json!("prod")),
        "{read}"
    );
}

/// Every other thread keeps the route it had, and never reaches Nova's
/// tools, listed or not.
#[tokio::test]
async fn no_other_thread_reaches_novas_tools() {
    let rig = rig().await;
    let names = rig.other.names().await;
    assert!(names.iter().any(|n| n == "t3_delegate"), "{names:?}");
    assert!(
        !names.iter().any(|n| n.starts_with("mission_")),
        "{names:?}"
    );
    let (failed, refused) = rig.other.call("mission_read", json!({"mode": "map"})).await;
    assert!(failed, "{refused}");
    assert_eq!(refused["error"], json!("not_nova"));
}

/// What the person asks Nova for starts; the same call from a run nobody
/// started by hand only proposes it.
#[tokio::test]
async fn nova_starts_work_only_in_a_run_the_person_started() {
    let start = json!({"profile_id": "prod", "prompt": "Deploy hotfix"});
    for (author, asks_first) in [
        (Author::User, false),
        (Author::Schedule, true),
        (Author::Agent, true),
        (Author::System, true),
    ] {
        let rig = rig().await;
        let engine = &rig.nova.engine;
        engine.register_runtime(Arc::new(Loop));
        engine
            .store()
            .queue_add(&rig.thread, "Deploy the hotfix", author)
            .await
            .unwrap();
        engine.tick().await;
        let (failed, said) = rig.nova.call("mission_start", start.clone()).await;
        assert!(!failed, "{author:?}: {said}");
        let result = &said["result"];
        assert_eq!(
            result["needs_confirmation"],
            json!(asks_first),
            "{author:?}: {said}"
        );
        assert_eq!(
            result["thread_id"].is_null(),
            asks_first,
            "{author:?}: {said}"
        );
    }
}
