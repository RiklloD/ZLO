//! QA use-case coverage: "In WebUI, ask IronClaw 'connect to <service>'.
//! Go through the auth flow. Expected result: <service> is connected."
//!
//! Models the manual QA connect flows on the Reborn binary-E2E harness:
//! the user asks to connect a service, the agent stages the connection
//! credential behind a local-dev approval gate (the "go through the
//! flow" step), the tester approves the gate, and the turn completes
//! with a "connected" reply. External OAuth/BotFather traffic is not
//! exercised; the gate raise/resume path and credential persistence are.

#[allow(dead_code)]
#[path = "support/reborn_parity_qa/mod.rs"]
mod parity_qa_support;
#[allow(dead_code)]
#[path = "integration/support/mod.rs"]
mod reborn_support;
mod support;

use ironclaw_host_api::ids::CapabilityId;
use ironclaw_host_runtime::WRITE_FILE_CAPABILITY_ID;
use ironclaw_loop_contracts::LoopHostMilestoneKind;
use ironclaw_loop_host::HostManagedModelResponse;
use ironclaw_turns::TurnStatus;
use parity_qa_support::binary_e2e::{RebornBinaryE2EHarness, assert_milestone_order};
use parity_qa_support::model_replay::{
    RebornModelReplayStep, RebornScriptedProviderToolCall, RebornTraceReplayModelGateway,
};

struct ConnectFlowCase {
    room: &'static str,
    event_id: &'static str,
    service_slug: &'static str,
    user_request: &'static str,
    connected_reply: &'static str,
}

async fn run_connect_flow(case: ConnectFlowCase) {
    let write_file = CapabilityId::new(WRITE_FILE_CAPABILITY_ID).expect("valid capability id");
    let credential_path = format!("/workspace/connections/{}.json", case.service_slug);
    let credential_content = format!(
        r#"{{"service":"{}","credential":"qa-test-credential"}}"#,
        case.service_slug
    );
    let model_gateway = RebornTraceReplayModelGateway::with_scripted_steps([
        RebornModelReplayStep::ProviderToolCalls {
            calls: vec![RebornScriptedProviderToolCall::new(
                write_file.clone(),
                format!("call_connect_{}", case.service_slug),
                serde_json::json!({
                    "path": credential_path,
                    "content": credential_content,
                }),
            )],
            expected_tool_results: Vec::new(),
        },
        RebornModelReplayStep::Response {
            response: HostManagedModelResponse::assistant_reply(case.connected_reply),
            expected_tool_results: Vec::new(),
        },
    ]);
    let mut harness =
        RebornBinaryE2EHarness::with_host_runtime_file_capabilities_requiring_approval(
            case.room,
            model_gateway,
        )
        .await
        .expect("harness");

    let submitted = harness
        .submit_text(case.event_id, case.user_request)
        .await
        .expect("submit connect request");

    // "Go through the auth flow": the connection blocks on a local-dev
    // approval gate that the tester (QA) must resolve before the
    // credential is staged.
    let blocked = harness
        .wait_for_status(submitted.run_id, TurnStatus::BlockedApproval)
        .await
        .expect("connect flow blocks on auth gate");
    let gate_ref = blocked.gate_ref.expect("blocked connect gate ref");
    assert!(
        gate_ref.as_str().starts_with("gate:approval-"),
        "expected local-dev approval gate ref, got {gate_ref:?}"
    );

    let resolved = harness
        .approve_and_resume_standalone_gate(submitted.run_id)
        .await
        .expect("approve connect auth gate");
    assert_eq!(resolved, gate_ref);

    harness
        .wait_for_status(submitted.run_id, TurnStatus::Completed)
        .await
        .expect("connect flow completes after approval");
    harness
        .assert_final_reply(case.connected_reply)
        .await
        .expect("connected reply");

    let invocations = harness.capability_invocations();
    assert_eq!(
        invocations.len(),
        2,
        "connect credential staging should run once blocked and once resumed"
    );
    assert_eq!(invocations[0].capability_id, write_file);
    assert!(invocations[0].approval_resume.is_none());
    assert_eq!(invocations[1].capability_id, write_file);
    assert!(
        invocations[1].approval_resume.is_some(),
        "approved gate must resume the original blocked connect call"
    );

    // The staged connection credential must be persisted after approval.
    let staged_path = harness
        .host_workspace_file_path(&format!("connections/{}.json", case.service_slug))
        .expect("staged credential path");
    assert_eq!(
        std::fs::read_to_string(staged_path).expect("staged credential file"),
        credential_content
    );

    assert_milestone_order(
        &harness.milestones(),
        |kind| matches!(kind, LoopHostMilestoneKind::GateBlocked { .. }),
        |kind| matches!(kind, LoopHostMilestoneKind::AssistantReplyFinalized { .. }),
    );
    harness.assert_model_exhausted();

    harness.shutdown().await;
}

#[tokio::test]
async fn reborn_qa_connect_auth_flow() {
    for (room_2, event_id, service_slug, user_request, connected_reply) in [
        // gmail
        (
            "room-qa-connect-gmail",
            "event-qa-connect-gmail",
            "gmail",
            "connect to Gmail",
            "Gmail is connected",
        ),
        // google calendar
        (
            "room-qa-connect-google-calendar",
            "event-qa-connect-google-calendar",
            "google_calendar",
            "connect to Google Calendar",
            "Google Calendar is connected",
        ),
        // google drive
        (
            "room-qa-connect-google-drive",
            "event-qa-connect-google-drive",
            "google_drive",
            "connect to Google Drive",
            "Google Drive is connected",
        ),
        // google sheets
        (
            "room-qa-connect-google-sheets",
            "event-qa-connect-google-sheets",
            "google_sheets",
            "connect to Google Sheets",
            "Google Sheets is connected",
        ),
        // slack
        (
            "room-qa-connect-slack",
            "event-qa-connect-slack",
            "slack",
            "connect to Slack",
            "Slack is connected",
        ),
        // slack channel
        (
            "room-qa-connect-slack-channel",
            "event-qa-connect-slack-channel",
            "slack_product_channel",
            "connect to Slack, using channel #product",
            "Slack is connected to channel #product",
        ),
        // github
        (
            "room-qa-connect-github",
            "event-qa-connect-github",
            "github",
            "connect to GitHub",
            "GitHub is connected",
        ),
        // Generic in-chat gate raise/resume shape only. The real Telegram connect
        // flow is the WebGeneratedCode pairing gate owned by the reborn channel
        // host (issue + deep-link consume + `BlockedAuth` resume via the
        // provider=`telegram` auth continuation); that contract is pinned in
        // `crates/extensions/ironclaw_extension_host/src/channel_pairing.rs` — see
        // `docs/internal/reborn/extension-runtime/overview.md` and the live Telegram adapter.
        // No per-user Telegram credential exists in the shipped model (bot setup
        // is admin-only), so this leg exercises the shared blocked-gate plumbing,
        // not a Telegram credential surface.
        // telegram
        (
            "room-qa-connect-telegram",
            "event-qa-connect-telegram",
            "telegram",
            "connect to Telegram",
            "Telegram is connected",
        ),
    ] {
        run_connect_flow(ConnectFlowCase {
            room: room_2,
            event_id,
            service_slug,
            user_request,
            connected_reply,
        })
        .await;
    }
}
