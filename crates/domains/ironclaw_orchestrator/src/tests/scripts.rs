//! Scripts as the engine runs them, over a runner that plays a program back:
//! what a run may reach, what is kept of it, and what a broken one does.

use std::time::Duration;

use ironclaw_host_api::script::{
    ScriptBuild, ScriptEnd, ScriptError, ScriptHost, ScriptOutcome, ScriptRequest, ScriptRunner,
};
use serde_json::Value;

use super::*;
use crate::profiles::ProfileOwner;

/// A program here is JSON after `//play `: the calls it makes, one after the
/// other. A refused call ends it, as a `?` would; the last answer is its own.
struct Playback;

#[async_trait]
impl ScriptRunner for Playback {
    async fn ready(&self) -> Result<(), ScriptError> {
        Ok(())
    }
    async fn check(&self, _source: &str, _build: ScriptBuild) -> Result<(), ScriptError> {
        Ok(())
    }
    async fn run(
        &self,
        request: ScriptRequest,
        host: Arc<dyn ScriptHost>,
    ) -> Result<ScriptOutcome, ScriptError> {
        let calls: Vec<(String, Value)> = request
            .source
            .lines()
            .find_map(|line| line.strip_prefix("//play "))
            .map(|played| serde_json::from_str(played).unwrap())
            .unwrap_or_default();
        let mut outcome = ScriptOutcome {
            end: ScriptEnd::Completed,
            output: None,
            log: vec![],
            calls: 0,
            compile_ms: 0,
            run_ms: 1,
        };
        for (op, args) in calls {
            outcome.calls += 1;
            match host.call(&op, args).await {
                // Only what was asked for is worth an answer.
                Ok(answer) if op == "kv.all" => outcome.output = Some(answer),
                Ok(_) => {}
                Err(error) => {
                    outcome.end = ScriptEnd::Failed {
                        code: error.code,
                        message: error.message,
                    };
                    break;
                }
            }
        }
        Ok(outcome)
    }
    fn guide(&self, _topic: Option<&str>) -> Result<&'static str, String> {
        Ok("the guide")
    }
}

fn play(calls: Value) -> String {
    format!("//play {calls}")
}

async fn scripted() -> Harness {
    let h = harness().await;
    h.engine.set_schedule_planner(Arc::new(FakePlanner));
    h.engine.set_script_runner(Arc::new(Playback));
    h.engine
        .ensure_thread(&tid("a"), &scope(), None)
        .await
        .unwrap();
    h
}

async fn automation(h: &Harness, script: &str, uses: Value) -> ScheduleId {
    let made = h
        .engine
        .call_tool(
            "t3_schedule",
            &ctx("a"),
            &json!({"action": "create", "title": "Watch", "script": script, "uses": uses,
                    "schedule": {"type": "manual"}}),
        )
        .await;
    assert_eq!(made["ok"], true, "{made}");
    assert_eq!(made["schedule"]["kind"], "script", "{made}");
    ScheduleId::new(made["schedule"]["id"].as_str().unwrap()).unwrap()
}

/// Start a run by hand and wait until it is over; the automation's runs then.
async fn run(h: &Harness, id: &ScheduleId) -> Vec<Value> {
    let started = h
        .engine
        .call_tool(
            "t3_schedule",
            &ctx("a"),
            &json!({"action": "run_now", "id": id.as_str()}),
        )
        .await;
    assert_eq!(started["ok"], true, "{started}");
    for _ in 0..200 {
        let runs = h.engine.schedule_runs(&scope(), id, 50).await.unwrap()["runs"]
            .as_array()
            .unwrap()
            .clone();
        // The claim goes last: only then can the next run start.
        if runs.iter().all(|r| r["status"] != "running") && crate::scripts::idle(&h.engine.scripts)
        {
            return runs;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the run never ended");
}

#[tokio::test]
async fn code_mode_reaches_what_it_declared_and_an_automation_keeps_its_own_state() {
    let h = scripted().await;
    let used = h
        .engine
        .call_tool(
            "zlo_script",
            &ctx("a"),
            &json!({"code": play(json!([
                ["kv.set", {"key": "n", "value": 1}],
                ["tool", {"name": "t3_schedule", "input": {"action": "list"}}],
                ["kv.all", {}],
            ])), "uses": ["tool:t3_schedule"]}),
        )
        .await;
    assert_eq!(
        (&used["ok"], &used["output"]),
        (&json!(true), &json!({"n": 1})),
        "{used}"
    );

    // Not in its text, not declared: refused, with the entry to add.
    let refused = h
        .engine
        .call_tool(
            "zlo_script",
            &ctx("a"),
            &json!({"code": play(json!([["tool", {"name": "t3_schedule", "input": {}}]]))}),
        )
        .await;
    assert_eq!(refused["error"], "not_declared", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("tool:t3_schedule"),
        "{refused}"
    );

    // An automation's state is its own, and lasts from run to run.
    let id = automation(
        &h,
        &play(json!([["kv.all", {}], ["kv.set", {"key": "seen", "value": true}]])),
        Value::Null,
    )
    .await;
    assert_eq!(run(&h, &id).await[0]["output"], json!({}));
    assert_eq!(run(&h, &id).await[0]["output"], json!({"seen": true}));
}

#[tokio::test]
async fn quiet_runs_share_one_row_and_wakes_reach_the_thread() {
    let h = scripted().await;
    let quiet = automation(&h, &play(json!([])), Value::Null).await;
    for _ in 0..3 {
        run(&h, &quiet).await;
    }
    let runs = run(&h, &quiet).await;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0]["quietCount"], 4);

    // Busy, so that the message is still in the queue to be looked at.
    h.engine
        .store()
        .set_turn_running(&tid("a"), Some("r0"), now_ms())
        .await
        .unwrap();
    let wakes = automation(
        &h,
        &play(json!([["wake", {"message": "The build is red."}]])),
        json!(["wake"]),
    )
    .await;
    assert_eq!(run(&h, &wakes).await[0]["woke"], true);
    let queue = h.engine.store().queue(&tid("a"), true).await.unwrap();
    assert!(
        queue
            .iter()
            .any(|item| item.text.contains("The build is red.")),
        "{queue:?}"
    );
}

#[tokio::test]
async fn the_third_failure_in_a_row_pauses_and_asks_the_agent_once() {
    let h = scripted().await;
    h.engine
        .store()
        .set_turn_running(&tid("a"), Some("r0"), now_ms())
        .await
        .unwrap();
    let id = automation(
        &h,
        &play(json!([["http", {"url": "https://example.com"}]])),
        Value::Null,
    )
    .await;
    let view = async || h.engine.schedule_list_for(&scope()).await.unwrap()["schedules"][0].clone();
    for _ in 0..2 {
        assert_eq!(run(&h, &id).await[0]["error"]["code"], "not_declared");
    }
    let before = view().await;
    assert_eq!(
        (&before["enabled"], &before["scriptFailures"]),
        (&json!(true), &json!(2)),
        "{before}"
    );
    run(&h, &id).await;
    assert_eq!(view().await["enabled"], false);
    run(&h, &id).await;
    let asked = h.engine.store().queue(&tid("a"), true).await.unwrap();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].text.contains("not_declared"), "{asked:?}");
}

/// Nova has no scripts of her own: she has a project set one up. The prompts
/// carry that, and what the others choose by.
#[tokio::test]
async fn nova_hands_a_watch_on_and_everyone_else_knows_the_tools() {
    let h = scripted().await;
    let nova = h
        .engine
        .store()
        .ensure_nova_profile(&ProfileOwner::from(&scope()))
        .await
        .unwrap();
    h.engine
        .store()
        .set_thread_profile(&tid("a"), &nova.profile_id)
        .await
        .unwrap();
    let hers = h
        .engine
        .call_tool("zlo_script", &ctx("a"), &json!({"action": "guide"}))
        .await;
    assert_eq!(hers["error"], "scripts_not_here", "{hers}");

    assert!(crate::profiles::NOVA_SYSTEM_PROMPT.contains("`t3_schedule` with a `script`"));
    for said in [
        "`zlo_script`",
        "`t3_schedule` with a `script`",
        "`zlo.wake`",
    ] {
        assert!(crate::tools::DELEGATION_PROMPT.contains(said), "{said}");
    }
}
