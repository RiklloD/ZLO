//! Client-tool denial through the production coordinator and PlannedDriver.

use crate::reborn_support;

use ironclaw_turns::{ExternalToolSpec, TurnStatus};
use reborn_support::group::RebornIntegrationGroup;
use reborn_support::reply::RebornScriptedReply;
use serde_json::json;

#[tokio::test]
async fn external_tool_gate_denied_resume_does_not_redispatch_parked_call() {
    deny_a_parked_call(ironclaw_loop_host::ToolDisclosureMode::Off).await;
}

/// With tool discovery on, as the app runs it, a call to a tool that is not in
/// plain view is routed under an id of its own: the gate named after it was no
/// gate ref, and the whole run ended there.
#[tokio::test]
async fn external_tool_call_parks_with_tool_discovery_on() {
    deny_a_parked_call(ironclaw_loop_host::ToolDisclosureMode::default()).await;
}

async fn deny_a_parked_call(disclosure: ironclaw_loop_host::ToolDisclosureMode) {
    let external_tool = ExternalToolSpec::new(
        "client_weather",
        "Look up weather in the caller",
        json!({
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"],
            "additionalProperties": false
        }),
    )
    .expect("valid external-tool spec");
    let group = RebornIntegrationGroup::builder()
        .with_external_tools_for_test(vec![external_tool])
        .with_tool_disclosure_mode(disclosure)
        .builtin_tools()
        .await
        .expect("external-tool group builds");
    let harness = group
        .thread("conv-external-tool-denied-resume")
        .script([
            RebornScriptedReply::tool_call("client_weather", json!({ "city": "Paris" })),
            RebornScriptedReply::tool_call("builtin.time", json!({})),
            RebornScriptedReply::text("the client tool was cancelled; the host tool still ran"),
        ])
        .build()
        .await
        .expect("thread builds");

    let run_id = harness
        .submit_turn_async("check the weather, then report the current time")
        .await
        .expect("turn accepted");

    let blocked = harness
        .wait_for_status(run_id, TurnStatus::BlockedExternalTool)
        .await
        .expect("client tool parks the real run");
    let gate_ref = blocked
        .gate_ref
        .expect("blocked external-tool run carries a gate ref");
    harness
        .deny_external_tool_gate(run_id, &gate_ref)
        .await
        .expect("external-tool gate denied through coordinator");
    harness
        .wait_for_status(run_id, TurnStatus::Completed)
        .await
        .expect("denied parked call is not re-dispatched into another external-tool block");

    harness
        .assert_capability_result_count("external_tool.client_weather", 0)
        .await
        .expect("denied client tool never fabricates an execution result");
    harness
        .assert_tool_error_summary_contains("external tool gate cancelled by client")
        .await
        .expect("denial is persisted as a model-visible tool outcome");
    harness
        .assert_model_request_contains("pending gate was denied or cancelled")
        .await
        .expect("the external-tool diagnostic is gate-neutral");
    harness
        .assert_tool_invocation_count("builtin.time", 1)
        .await
        .expect("an unrelated capability still dispatches after denial");
}

/// The native `ask_user` question through the production loop: the real
/// spec parks the run, the parked call reads back as the form the desktop
/// draws, the person's answer is submitted as the call's output (as gate
/// resolution does), and the resumed run hands the model that answer.
#[tokio::test]
async fn native_ask_user_answer_reaches_the_model_after_resume() {
    ask_and_answer(ironclaw_loop_host::ToolDisclosureMode::Off, false).await;
}

/// The same with tool discovery on, as the app runs it.
#[tokio::test]
async fn native_ask_user_answer_reaches_the_model_with_tool_discovery_on() {
    ask_and_answer(ironclaw_loop_host::ToolDisclosureMode::default(), false).await;
}

/// The app is updated while the question waits: the run and what it is
/// parked on are both read back, and the answer goes through.
#[tokio::test]
async fn a_native_question_is_answered_after_a_restart() {
    ask_and_answer(ironclaw_loop_host::ToolDisclosureMode::default(), true).await;
}

/// The catalog production composes, over `backend`.
fn durable_catalog(
    backend: &std::sync::Arc<ironclaw_filesystem::InMemoryBackend>,
) -> std::sync::Arc<dyn ironclaw_turns::ExternalToolCatalog> {
    use ironclaw_host_api::mount::{MountGrant, MountPermissions, MountView};
    use ironclaw_host_api::path::{MountAlias, VirtualPath};
    use std::sync::Arc;

    let mounts = MountView::new(vec![MountGrant::new(
        MountAlias::new("/turns").expect("alias"),
        VirtualPath::new("/turns").expect("path"),
        MountPermissions::read_write_list_delete(),
    )])
    .expect("mounts");
    let scope = ironclaw_turns::TurnScope::new(
        ironclaw_host_api::ids::TenantId::new("tenant").expect("tenant"),
        None,
        None,
        ironclaw_host_api::ids::ThreadId::new("owner").expect("thread"),
    )
    .to_resource_scope();
    Arc::new(ironclaw_turns::FilesystemExternalToolCatalog::new(
        Arc::new(ironclaw_filesystem::ScopedFilesystem::with_fixed_view(
            Arc::clone(backend),
            mounts,
        )),
        scope,
    ))
}

async fn ask_and_answer(disclosure: ironclaw_loop_host::ToolDisclosureMode, restart: bool) {
    use ironclaw_assistant::native_questions::{ask_user_spec, pending_question, tool_output};
    use ironclaw_host_api::agent_plan::{QuestionAnswer, QuestionValue};
    use reborn_support::builder::StorageMode;
    use std::sync::Arc;

    let backend = Arc::new(ironclaw_filesystem::InMemoryBackend::new());
    let mut group = RebornIntegrationGroup::builder()
        .storage(StorageMode::LibSql)
        .with_external_tools_for_test(vec![ask_user_spec().expect("valid ask_user spec")])
        .with_external_tool_catalog_for_test(durable_catalog(&backend))
        .with_tool_disclosure_mode(disclosure)
        .builtin_tools()
        .await
        .expect("ask_user group builds");
    let asks = RebornScriptedReply::tool_call(
        "ask_user",
        json!({"questions": [{
            "question": "Which database?",
            "options": [{"label": "Postgres"}, {"label": "SQLite"}]
        }]}),
    );
    let ends = || RebornScriptedReply::text("Going with SQLite.");
    let script = if restart {
        vec![asks]
    } else {
        vec![asks, ends()]
    };
    let mut harness = group
        .thread("conv-native-ask-user")
        .script(script)
        .build()
        .await
        .expect("thread builds");

    let run_id = harness
        .submit_turn_async("set up storage")
        .await
        .expect("turn accepted");
    let blocked = harness
        .wait_for_status(run_id, TurnStatus::BlockedExternalTool)
        .await
        .expect("ask_user parks the run");
    let gate_ref = blocked.gate_ref.expect("parked run carries a gate ref");
    if restart {
        drop(harness);
        group = group
            .restart_planned_runtime()
            .await
            .expect("the runtime restarts over its durable state");
        harness = group
            .thread("conv-native-ask-user")
            .script([ends()])
            .build()
            .await
            .expect("thread rebuilds");
    }

    // A catalog that has seen nothing of it, as after a restart.
    let catalog = durable_catalog(&backend);
    let (call_id, form) = pending_question(catalog.as_ref(), run_id)
        .await
        .expect("catalog read")
        .expect("the parked call is a question form");
    assert_eq!(form.fields[0].label, "Which database?");
    let mut answer = QuestionAnswer::default();
    answer
        .values
        .insert("q1".into(), QuestionValue::Choices(vec!["SQLite".into()]));
    form.check_answer(&answer).expect("the answer fits");
    catalog
        .submit_output_for_pending_call(run_id, call_id, tool_output(&form, Some(&answer)))
        .await
        .expect("answer submitted");
    harness
        .resume_external_tool_gate(run_id, &gate_ref)
        .await
        .expect("resumed");
    harness
        .wait_for_status(run_id, TurnStatus::Completed)
        .await
        .expect("the run completes with the answer");

    // The answer is the parked call's capability result (the harness's
    // writer stores it by reference; production's adds the inline preview).
    let result = harness
        .tool_result_output("external_tool.ask_user")
        .await
        .expect("the ask_user call completed with a result");
    assert_eq!(result["answered"], true);
    assert_eq!(result["answers"]["Which database?"], json!(["SQLite"]));
    assert!(
        result["summary"]
            .as_str()
            .is_some_and(|s| s.contains("Which database?: SQLite")),
        "{result}"
    );
    harness
        .assert_reply_contains("Going with SQLite.")
        .await
        .expect("the run finishes after the answer");
}
