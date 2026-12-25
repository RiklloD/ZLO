//! Mutating synthetic capabilities (`t3_*`, Supermemory write, computer use,
//! project create, …) against the people who can and cannot approve them.
//!
//! Synthetic capabilities are appended to a run's surface after the host
//! catalog's approval/effect narrowing, so that narrowing cannot reach them;
//! each one therefore declares whether it is read-only or mutating, and a run
//! with no approval channel at all (suggestion generation: unbound,
//! `require_no_approval`) drops every mutating one. Every run that has a
//! channel — interactive chat, a scheduled trigger fire, a spawned child run —
//! keeps them behind the ordinary approval gate: with auto-approve off the
//! call parks and the user is asked, never a direct engine call.

use crate::reborn_support;
use crate::support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use ironclaw_assistant::{
    AUTOMATION_RESUME_COMMAND, CREATE_THREAD_COMMAND, OPERATOR_CONFIG_KEY_VIEW,
    RESOLVE_GATE_COMMAND, SUBMIT_TURN_COMMAND,
};
use ironclaw_composition::{
    RebornRuntime, RebornRuntimeIdentity, RebornRuntimeInput, TriggerPollerSettings,
    build_reborn_runtime, standalone_runtime_policy,
};
use ironclaw_conversations::{AdapterInstallationId, AdapterKind};
use ironclaw_extension_contracts::external::ExternalActorRef;
use ironclaw_host_api::ids::{AgentId, SecretHandle, TenantId, ThreadId, UserId};
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_host_api::turn::{AcceptedMessageRef, TurnRunId, TurnScope, TurnStatus};
use ironclaw_llm::testing::provider_chain_over;
use ironclaw_llm::{LlmProvider, Role, SessionConfig, create_session_manager};
use ironclaw_loop_host::{HostManagedModelGateway, LlmModelProfilePolicy, LlmProviderModelGateway};
use ironclaw_network::{
    NetworkHttpEgress, NetworkHttpError, NetworkHttpRequest, NetworkHttpResponse,
};
use ironclaw_product_contracts::computer_use::COMPUTER_USE_TOOL_NAME_PREFIX;
use ironclaw_product_contracts::inbound_requests::{
    ProductCreateThreadRequest, ProductResolveGateRequest, ProductSubmitTurnRequest,
    RebornSuggestionsGenerateRequest, RebornSuggestionsListRequest,
};
use ironclaw_product_contracts::notification_inbox::{
    NOTIFICATIONS_VIEW, ProductListNotificationsResponse, ProductNotification,
    ProductNotificationKind,
};
use ironclaw_product_contracts::operator_secrets::{
    OperatorSecretValueStore, OperatorSecretValueStoreError,
};
use ironclaw_product_contracts::orchestration::ORCHESTRATOR_SCHEDULE_MUTATE_COMMAND;
use ironclaw_product_contracts::product_wire::{
    AUTOMATION_SCREEN_READS_COMMAND, RebornAutomationRequest, RebornAutomationScreenReadsRequest,
    RebornSubmitTurnResponse, RebornSuggestionGenerationStatus,
};
use ironclaw_product_contracts::profiles::{
    PROFILE_CREATE_COMMAND, PROFILE_THREAD_CREATE_COMMAND, ProfileThreadCreateRequest,
    ProfileThreadCreateResponse, ProfileWriteRequest,
};
use ironclaw_product_contracts::suggestions::{
    SUGGESTIONS_GENERATE_COMMAND, SUGGESTIONS_LIST_VIEW,
};
use ironclaw_product_contracts::surface::{
    BoundProductSurface, ProductSurfaceCaller, ProductSurfaceQueryRequest,
};
use ironclaw_supermemory::{
    SUPERMEMORY_SEARCH_TOOL_NAME, SUPERMEMORY_WRITE_TOOL_NAME, StaticSupermemoryBindingSource,
    Supermemory, SupermemoryBinding, SupermemoryClient, SupermemoryConfig,
};
use ironclaw_triggers::{
    TRIGGER_TRUSTED_ADAPTER_INSTALLATION_ID, TRIGGER_TRUSTED_ADAPTER_KIND,
    TRIGGER_TRUSTED_EXTERNAL_ACTOR_NAMESPACE, TriggerExecutionSpec, TriggerId,
    TriggerPollerWorkerConfig, TriggerRecord, TriggerSchedule, TriggerSourceKind, TriggerState,
};
use ironclaw_turns::{GetRunStateRequest, TurnCoordinator, TurnSpawnTreePort};
use reborn_support::reply::RebornScriptedReply;
use reborn_support::scripted_provider::{SCRIPTED_MODEL_NAME, scripted_trace_llm};
use secrecy::SecretString;
use serde_json::json;
use support::trace_llm::TraceLlm;
use tempfile::{TempDir, tempdir};

type HarnessResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const SUGGESTION_CARD: &str = r#"{"suggestions":[{"title":"Triage inbox","description":"Review and prioritize unread email.","suggested_prompt":"Triage my unread inbox.","icon":"web","sources":["Web Search"]}]}"#;

/// Every mutating synthetic tool name a run can be offered on this fixture
/// (computer-use tools are matched by prefix).
fn mutating_synthetics_in(tools: &BTreeSet<String>) -> Vec<String> {
    tools
        .iter()
        .filter(|name| {
            name.starts_with("t3_")
                || name.starts_with(COMPUTER_USE_TOOL_NAME_PREFIX)
                || name.as_str() == SUPERMEMORY_WRITE_TOOL_NAME
                || name.as_str() == "builtin__project_create"
                || name.as_str() == "builtin__notification_channels_set"
                || name.as_str() == "builtin__skill_activate"
                || name.as_str() == "zlo_settings_change"
        })
        .cloned()
        .collect()
}

/// An operator key store holding only the Supermemory key, so Supermemory is
/// active for every run (recall/capture are off and the egress refuses).
struct KeyOnlySecrets;

#[async_trait]
impl OperatorSecretValueStore for KeyOnlySecrets {
    async fn put(
        &self,
        _handle: &SecretHandle,
        _value: SecretString,
    ) -> Result<(), OperatorSecretValueStoreError> {
        Ok(())
    }
    async fn contains(
        &self,
        _handle: &SecretHandle,
    ) -> Result<bool, OperatorSecretValueStoreError> {
        Ok(true)
    }
    async fn handles(&self) -> Result<Vec<SecretHandle>, OperatorSecretValueStoreError> {
        Ok(Vec::new())
    }
    async fn read(
        &self,
        _handle: &SecretHandle,
    ) -> Result<Option<SecretString>, OperatorSecretValueStoreError> {
        Ok(Some(SecretString::from("sm-test-key".to_string())))
    }
    async fn delete(&self, _handle: &SecretHandle) -> Result<bool, OperatorSecretValueStoreError> {
        Ok(false)
    }
}

/// Supermemory must never be reached over the network in these tests.
struct RefusingEgress;

#[async_trait]
impl NetworkHttpEgress for RefusingEgress {
    async fn execute(
        &self,
        _request: NetworkHttpRequest,
    ) -> Result<NetworkHttpResponse, NetworkHttpError> {
        Err(NetworkHttpError::Transport {
            reason: "unattended_surface tests make no network calls".to_string(),
            request_bytes: 0,
            response_bytes: 0,
        })
    }
}

fn test_supermemory() -> HarnessResult<Arc<Supermemory>> {
    let config = SupermemoryConfig {
        auto_recall: false,
        auto_capture: false,
        ..SupermemoryConfig::default()
    };
    let client =
        SupermemoryClient::new(&config, Arc::new(RefusingEgress), Arc::new(KeyOnlySecrets))?;
    let binding = SupermemoryBinding {
        primary_container: "unattended-itest".to_string(),
        read_containers: Vec::new(),
        instructions: None,
    };
    Ok(Arc::new(Supermemory::new(
        client,
        Arc::new(StaticSupermemoryBindingSource::new(Some(binding))),
        config,
    )))
}

const COMPUTER_USE_POINTER: &str =
    "Computer use drives apps on this computer: start with computer_use_click.";

/// A computer-use engine package (`zlo.computer_use_engine.v1`) in `root`.
/// Its program is never started: offering tools needs no session.
fn write_engine_package(root: &std::path::Path) -> HarnessResult<()> {
    std::fs::create_dir_all(root.join("bin"))?;
    let platform = serde_json::to_value(
        ironclaw_computer_use::EnginePlatform::current().ok_or("no engine platform here")?,
    )?;
    std::fs::write(
        root.join("zlo-engine.json"),
        json!({
            "schema": "zlo.computer_use_engine.v1",
            "engine": "itest-engine",
            "name": "Test engine",
            "version": "1.0.0",
            "platform": platform,
            "launch": {"executable": "bin/engine", "args": ["mcp"]},
            "catalog": "catalog.json",
            "guidance": "guidance.md",
            "pointer": COMPUTER_USE_POINTER,
        })
        .to_string(),
    )?;
    std::fs::write(
        root.join("catalog.json"),
        json!({"tools": [
            {"name": "click", "description": "Click.", "inputSchema": {"type": "object"}},
            {"name": "list_windows", "description": "List windows.",
             "inputSchema": {"type": "object"}, "annotations": {"readOnlyHint": true}},
        ]})
        .to_string(),
    )?;
    std::fs::write(root.join("guidance.md"), "Read the app first.")?;
    let exe = root.join("bin/engine");
    std::fs::write(&exe, "#!/bin/sh\nexit 0\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// Computer use with an engine attached for good, as a bundled one is.
fn test_computer_use(
    root: &std::path::Path,
) -> HarnessResult<Arc<ironclaw_computer_use::ComputerUse>> {
    let package = root.join("computer-use-engine");
    write_engine_package(&package)?;
    let platform = ironclaw_computer_use::EnginePlatform::current().ok_or("no engine platform")?;
    let engine = ironclaw_computer_use::Engine::load(&package, None, platform)?;
    Ok(Arc::new(ironclaw_computer_use::ComputerUse::from_engine(
        ironclaw_computer_use::ComputerUseConfig::default(),
        engine,
    )))
}

/// A trigger fire (auto-approve on) sends a message into another in-app
/// thread with `t3_thread send`: the turn it starts there runs with nobody
/// present, so it is offered no computer use, although the person's own
/// chat run in that thread was offered the reading tool.
#[tokio::test(flavor = "multi_thread")]
async fn a_trigger_fires_send_into_another_thread_starts_an_unattended_turn() -> HarnessResult<()> {
    const SENT: &str = "fire-sent-message-4b8e";
    let fixture = Fixture::new([RebornScriptedReply::text("Hello.")]).await?;
    let runtime = fixture.runtime(true).await?;
    fixture.set_auto_approve(&runtime, true).await?;
    let coordinator = runtime.product_turn_coordinator_for_test();
    let (scope, run_id) = fixture.submit_chat(&runtime, "hello").await?;
    wait_for_status(&coordinator, scope.clone(), run_id, TurnStatus::Completed).await?;
    let attended = fixture.tools_at(0)?;
    // The fire's script names the person's thread, known only now.
    for reply in [
        RebornScriptedReply::tool_call(
            "t3_thread",
            json!({"action": "send", "thread": scope.thread_id.as_str(), "message": SENT}),
        ),
        RebornScriptedReply::text("done"),
        RebornScriptedReply::text("done"),
    ] {
        fixture.scripted_llm.push_step(reply.into_step());
    }
    fire_trigger(&fixture, &runtime, None).await?;
    let sent = delegated_child_tools(&fixture, SENT).await;
    runtime.shutdown().await?;
    let sent = sent?;

    assert!(
        attended.contains("computer_use_list_windows"),
        "control: the person's chat run is offered the reading tool; got {attended:?}"
    );
    assert!(
        !sent
            .iter()
            .any(|name| name.starts_with(COMPUTER_USE_TOOL_NAME_PREFIX)),
        "the turn a trigger fire's send starts is offered no computer use; got {sent:?}"
    );
    Ok(())
}

struct Fixture {
    root: TempDir,
    _session_root: TempDir,
    tenant_id: TenantId,
    agent_id: AgentId,
    user_id: UserId,
    scripted_llm: Arc<TraceLlm>,
    gateway: Arc<dyn HostManagedModelGateway>,
    computer_use: Arc<ironclaw_computer_use::ComputerUse>,
}

impl Fixture {
    async fn new(script: impl IntoIterator<Item = RebornScriptedReply>) -> HarnessResult<Self> {
        let session_root = tempdir()?;
        let scripted_llm: Arc<TraceLlm> = Arc::new(scripted_trace_llm(script));
        let raw: Arc<dyn LlmProvider> = scripted_llm.clone();
        let session = create_session_manager(SessionConfig {
            session_path: session_root.path().join("unattended.session.json"),
            ..SessionConfig::default()
        })
        .await;
        let provider = provider_chain_over(
            raw,
            &ironclaw_llm::testing::nearai_test_config(SCRIPTED_MODEL_NAME),
            session,
        )
        .await?;
        let model_profile_id = ironclaw_loop_contracts::ModelProfileId::new("interactive_model")
            .map_err(|reason| format!("invalid model profile id: {reason}"))?;
        let gateway: Arc<dyn HostManagedModelGateway> = Arc::new(LlmProviderModelGateway::new(
            provider,
            LlmModelProfilePolicy::new().allow_model_profile(model_profile_id, None),
        ));
        let root = tempdir()?;
        let computer_use = test_computer_use(root.path())?;
        Ok(Self {
            root,
            computer_use,
            _session_root: session_root,
            tenant_id: TenantId::new("unattended-itest-tenant")?,
            agent_id: AgentId::new("unattended-itest-agent")?,
            user_id: UserId::new("unattended-itest-user")?,
            scripted_llm,
            gateway,
        })
    }

    /// The production-composed runtime with Supermemory and computer use on
    /// and progressive disclosure off, so the tools the model receives are
    /// the permitted set rather than a token-budgeted preview of it.
    async fn runtime(&self, with_trigger_poller: bool) -> HarnessResult<Box<RebornRuntime>> {
        let build = ironclaw_composition::local_filesystem_build_input(
            self.user_id.as_str(),
            self.root.path().join("local-dev"),
        )
        .with_local_runtime_identity(self.tenant_id.clone(), self.agent_id.clone())
        .with_runtime_policy(standalone_runtime_policy()?)
        .with_bundled_first_party_for_test();
        let mut input = RebornRuntimeInput::from_build_input(build)
            .with_identity(RebornRuntimeIdentity {
                tenant_id: self.tenant_id.as_str().to_string(),
                agent_id: self.agent_id.as_str().to_string(),
                source_binding_id: "unattended-itest-source".to_string(),
                reply_target_binding_id: "unattended-itest-reply".to_string(),
            })
            .with_model_gateway_override(Arc::clone(&self.gateway))
            .with_tool_disclosure(ironclaw_loop_host::ToolDisclosureMode::Off)
            .with_supermemory_for_test(test_supermemory()?)
            .with_computer_use_for_test(Arc::clone(&self.computer_use));
        if with_trigger_poller {
            input = input.with_trigger_poller_settings(
                TriggerPollerSettings::enabled_with_tenant_scoped_authorizer_for_test()
                    .with_worker_config(
                        TriggerPollerWorkerConfig::default()
                            .set_poll_interval(Duration::from_millis(20)),
                    ),
            );
        }
        Ok(Box::new(build_reborn_runtime(input).await?))
    }

    fn surface(&self, runtime: &RebornRuntime) -> HarnessResult<BoundProductSurface> {
        Ok(BoundProductSurface::new(
            runtime.product_surface(None)?,
            ProductSurfaceCaller::new(
                self.tenant_id.clone(),
                self.user_id.clone(),
                Some(self.agent_id.clone()),
                None,
            ),
        ))
    }

    fn settings_scope(&self) -> ResourceScope {
        ResourceScope {
            tenant_id: self.tenant_id.clone(),
            user_id: self.user_id.clone(),
            agent_id: None,
            project_id: None,
            mission_id: None,
            thread_id: None,
            invocation_id: ironclaw_host_api::ids::InvocationId::new(),
        }
    }

    async fn set_auto_approve(&self, runtime: &RebornRuntime, enabled: bool) -> HarnessResult<()> {
        let store = runtime
            .standalone_auto_approve_settings_for_test()
            .ok_or("runtime exposes no auto-approve settings store")?;
        store
            .set(ironclaw_approvals::AutoApproveSettingInput {
                updated_by: ironclaw_host_api::scope::Principal::User(self.user_id.clone()),
                scope: self.settings_scope(),
                enabled,
            })
            .await
            .map_err(|error| format!("auto-approve write failed: {error}"))?;
        Ok(())
    }

    /// Set a per-tool permission override (`disabled`, `ask_each_time`, …).
    async fn set_tool_override(
        &self,
        runtime: &RebornRuntime,
        capability_id: &str,
        state: ironclaw_approvals::ToolPermissionOverride,
    ) -> HarnessResult<()> {
        runtime
            .standalone_tool_permission_overrides_for_test()
            .ok_or("runtime exposes no tool permission overrides")?
            .set(ironclaw_approvals::CapabilityPermissionOverrideInput {
                scope: self.settings_scope(),
                capability_id: ironclaw_host_api::ids::CapabilityId::new(capability_id)?,
                state,
                updated_by: ironclaw_host_api::scope::Principal::User(self.user_id.clone()),
            })
            .await?;
        Ok(())
    }

    /// The tool result the model was given for `tool` on any call.
    fn tool_result(&self, tool: &str) -> HarnessResult<String> {
        self.scripted_llm
            .captured_requests()
            .into_iter()
            .flatten()
            .find(|message| message.role == Role::Tool && message.name.as_deref() == Some(tool))
            .map(|message| message.content)
            .ok_or_else(|| format!("the model never got a result for {tool}").into())
    }

    fn thread_scope(&self, thread_id: ThreadId) -> TurnScope {
        TurnScope::new_with_owner(
            self.tenant_id.clone(),
            Some(self.agent_id.clone()),
            None,
            thread_id,
            Some(self.user_id.clone()),
        )
    }

    /// Tool names the model received on its `index`-th call.
    fn tools_at(&self, index: usize) -> HarnessResult<BTreeSet<String>> {
        let captured = self.scripted_llm.captured_tool_definitions();
        let call = captured
            .get(index)
            .ok_or_else(|| format!("no model call #{index}; captured {}", captured.len()))?;
        Ok(call.iter().map(|tool| tool.name.clone()).collect())
    }

    async fn submit_chat(
        &self,
        runtime: &RebornRuntime,
        text: &str,
    ) -> HarnessResult<(TurnScope, TurnRunId)> {
        let surface = self.surface(runtime)?;
        let thread = CREATE_THREAD_COMMAND
            .invoke_on(
                &surface,
                ProductCreateThreadRequest {
                    client_action_id: Some(uuid::Uuid::new_v4().to_string()),
                    ..ProductCreateThreadRequest::default()
                },
                ironclaw_host_api::ids::ActivityId::new(),
            )
            .await?
            .thread;
        self.submit_chat_in(runtime, thread.thread_id.as_str(), text)
            .await
    }

    async fn submit_chat_in(
        &self,
        runtime: &RebornRuntime,
        thread_id: &str,
        text: &str,
    ) -> HarnessResult<(TurnScope, TurnRunId)> {
        let surface = self.surface(runtime)?;
        let response = SUBMIT_TURN_COMMAND
            .invoke_on(
                &surface,
                ProductSubmitTurnRequest {
                    client_action_id: Some(uuid::Uuid::new_v4().to_string()),
                    thread_id: Some(thread_id.to_string()),
                    content: Some(text.to_string()),
                    ..ProductSubmitTurnRequest::default()
                },
                ironclaw_host_api::ids::ActivityId::new(),
            )
            .await?;
        let RebornSubmitTurnResponse::Submitted {
            thread_id, run_id, ..
        } = response
        else {
            return Err(format!("chat turn was not submitted: {response:?}").into());
        };
        Ok((self.thread_scope(thread_id), run_id))
    }
}

async fn wait_for_status(
    coordinator: &Arc<dyn TurnCoordinator>,
    scope: TurnScope,
    run_id: TurnRunId,
    expected: TurnStatus,
) -> HarnessResult<ironclaw_turns::TurnRunState> {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let state = coordinator
            .get_run_state(GetRunStateRequest {
                scope: scope.clone(),
                run_id,
            })
            .await?;
        if state.status == expected {
            return Ok(state);
        }
        if state.status.is_terminal() || std::time::Instant::now() > deadline {
            return Err(format!(
                "run {run_id} reached {:?} (failure {:?}), expected {expected:?}",
                state.status, state.failure
            )
            .into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The approval notification the owner's Inbox receives for a parked run.
async fn wait_for_approval_notification(
    fixture: &Fixture,
    runtime: &RebornRuntime,
) -> HarnessResult<ProductNotification> {
    wait_for_notification(fixture, runtime, |notification| {
        notification.kind == ProductNotificationKind::ApprovalRequired
    })
    .await
}

/// The owner's first Inbox notification that is one of `wanted`.
async fn wait_for_notification(
    fixture: &Fixture,
    runtime: &RebornRuntime,
    wanted: impl Fn(&ProductNotification) -> bool,
) -> HarnessResult<ProductNotification> {
    let surface = runtime.product_surface(None)?;
    let caller = ProductSurfaceCaller::new(
        fixture.tenant_id.clone(),
        fixture.user_id.clone(),
        Some(fixture.agent_id.clone()),
        None,
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let page = surface
            .query(
                caller.clone(),
                ProductSurfaceQueryRequest {
                    view_id: NOTIFICATIONS_VIEW.id.to_string(),
                    input: json!({ "limit": 20 }),
                    cursor: None,
                    limit: None,
                },
            )
            .await?;
        if let Some(payload) = page.items.into_iter().next() {
            let response: ProductListNotificationsResponse = serde_json::from_value(payload)?;
            if let Some(notification) = response
                .notifications
                .into_iter()
                .find(|notification| wanted(notification))
            {
                return Ok(notification);
            }
        }
        if std::time::Instant::now() > deadline {
            return Err("no such notification reached the owner's Inbox".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Store a trigger that is due now, so the poller fires it through the
/// production trusted-trigger path (`scheduled_trigger` run profile).
async fn fire_trigger(
    fixture: &Fixture,
    runtime: &RebornRuntime,
    execution_spec: Option<TriggerExecutionSpec>,
) -> HarnessResult<()> {
    let due = Utc::now() - chrono::Duration::seconds(120);
    fire_trigger_record(
        fixture,
        runtime,
        TriggerRecord {
            trigger_id: TriggerId::new(),
            tenant_id: fixture.tenant_id.clone(),
            creator_user_id: fixture.user_id.clone(),
            agent_id: Some(fixture.agent_id.clone()),
            project_id: None,
            name: "unattended-itest".to_string(),
            source: TriggerSourceKind::Schedule,
            schedule: TriggerSchedule::once(due, "UTC")?,
            prompt: "Check for anything new.".to_string(),
            execution_spec,
            delivery_target: None,
            state: TriggerState::Scheduled,
            next_run_at: due,
            last_run_at: None,
            last_fired_slot: None,
            last_status: None,
            active_fire_slot: None,
            active_run_ref: None,
            created_at: Utc::now(),
            computer_use_reads: Vec::new(),
        },
    )
    .await
}

/// Pair the trusted trigger adapter with the fixture's user and store
/// `record` (due now) for the poller to fire.
async fn fire_trigger_record(
    fixture: &Fixture,
    runtime: &RebornRuntime,
    record: TriggerRecord,
) -> HarnessResult<()> {
    runtime
        .trigger_conversation_pairing()
        .ok_or("poller-enabled runtime exposes conversation pairing")?
        .pair_external_actor(
            fixture.tenant_id.clone(),
            AdapterKind::new(TRIGGER_TRUSTED_ADAPTER_KIND)?,
            AdapterInstallationId::new(TRIGGER_TRUSTED_ADAPTER_INSTALLATION_ID)?,
            ExternalActorRef::new(
                TRIGGER_TRUSTED_EXTERNAL_ACTOR_NAMESPACE,
                fixture.user_id.as_str(),
                None::<String>,
            )?,
            fixture.user_id.clone(),
        )
        .await?;
    runtime.trigger_repository().upsert_trigger(record).await?;
    Ok(())
}

async fn generate_suggestions(fixture: &Fixture, runtime: &RebornRuntime) -> HarnessResult<()> {
    let surface = fixture.surface(runtime)?;
    SUGGESTIONS_GENERATE_COMMAND
        .invoke_on(
            &surface,
            RebornSuggestionsGenerateRequest {
                client_action_id: format!("unattended-{}", uuid::Uuid::new_v4()),
            },
            ironclaw_host_api::ids::ActivityId::new(),
        )
        .await?;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let response = SUGGESTIONS_LIST_VIEW
            .query_on(&surface, RebornSuggestionsListRequest::default(), None)
            .await?;
        match response.status {
            RebornSuggestionGenerationStatus::Ready => return Ok(()),
            RebornSuggestionGenerationStatus::Failed => {
                return Err("suggestion generation failed".into());
            }
            _ if std::time::Instant::now() > deadline => {
                return Err("suggestion generation did not become ready".into());
            }
            _ => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}

/// Supermemory, computer use and the `t3_*` tools are all wired (an attended
/// chat run is offered them), but suggestion generation — a run nobody can
/// approve for — never is, even with auto-approve ON: their handlers ask for
/// approval at call time, which would only park it. Read-only synthetics
/// (`supermemory_search`, `history_search`) stay.
#[tokio::test(flavor = "multi_thread")]
async fn optional_mutating_synthetics_never_reach_an_unattended_run() -> HarnessResult<()> {
    let fixture = Fixture::new([
        RebornScriptedReply::text("I recommend triaging the inbox."),
        RebornScriptedReply::text(SUGGESTION_CARD),
        RebornScriptedReply::text("Hello."),
    ])
    .await?;
    let runtime = fixture.runtime(false).await?;

    generate_suggestions(&fixture, &runtime).await?;
    let unattended = fixture.tools_at(0)?;

    let (scope, run_id) = fixture.submit_chat(&runtime, "hello").await?;
    wait_for_status(
        &runtime.product_turn_coordinator_for_test(),
        scope,
        run_id,
        TurnStatus::Completed,
    )
    .await?;
    let attended = fixture.tools_at(2)?;

    for wired in [
        SUPERMEMORY_WRITE_TOOL_NAME,
        "t3_delegate",
        "zlo_settings_change",
    ] {
        assert!(
            attended.contains(wired),
            "control: an attended chat run must be offered {wired}; got {attended:?}"
        );
    }
    assert!(
        attended
            .iter()
            .any(|name| name.starts_with(COMPUTER_USE_TOOL_NAME_PREFIX)),
        "control: an attended chat run must be offered computer use; got {attended:?}"
    );
    assert_eq!(
        mutating_synthetics_in(&unattended),
        Vec::<String>::new(),
        "an unattended run must not be offered any mutating synthetic capability"
    );
    for read_only in [SUPERMEMORY_SEARCH_TOOL_NAME, "history_search"] {
        assert!(
            unattended.contains(read_only),
            "read-only synthetic {read_only} must stay on the unattended surface; \
             got {unattended:?}"
        );
    }
    runtime.shutdown().await?;
    Ok(())
}

/// The model calls `t3_delegate` anyway in an unattended run: it is refused
/// before dispatch (outside the surface), never executed, and the run still
/// finishes.
#[tokio::test(flavor = "multi_thread")]
async fn unattended_run_refuses_a_t3_delegate_call() -> HarnessResult<()> {
    let fixture = Fixture::new([
        RebornScriptedReply::tool_call(
            "t3_delegate",
            json!({"task": "unattended-delegate-must-not-run"}),
        ),
        RebornScriptedReply::text("I recommend triaging the inbox."),
        RebornScriptedReply::text(SUGGESTION_CARD),
    ])
    .await?;
    let runtime = fixture.runtime(false).await?;
    generate_suggestions(&fixture, &runtime).await?;

    let calls = fixture.scripted_llm.captured_requests();
    let refusal = calls
        .get(1)
        .and_then(|messages| {
            messages.iter().find(|message| {
                message.role == Role::Tool && message.name.as_deref() == Some("t3_delegate")
            })
        })
        .ok_or_else(|| format!("no tool result for the refused t3_delegate call; got {calls:?}"))?;
    assert!(
        refusal
            .content
            .contains("None of this response's tool calls were executed"),
        "t3_delegate must be refused before dispatch in an unattended run; got: {}",
        refusal.content
    );
    assert!(
        !refusal.content.contains("taskId"),
        "no delegated task may exist; got: {}",
        refusal.content
    );
    runtime.shutdown().await?;
    Ok(())
}

/// Nobody is there to answer a scheduled run's approval: with auto-approve
/// off, its `t3_delegate` call is declined the moment it asks (the engine is
/// not reached), the model reads why, and the run finishes. Nothing waits in
/// the Inbox for an answer.
#[tokio::test(flavor = "multi_thread")]
async fn scheduled_trigger_t3_call_is_declined_with_the_reason() -> HarnessResult<()> {
    let fixture = Fixture::new([
        RebornScriptedReply::tool_call(
            "t3_delegate",
            json!({"task": "scheduled-delegate-awaits-approval"}),
        ),
        RebornScriptedReply::text("It needs your approval."),
    ])
    .await?;
    let runtime = fixture.runtime(true).await?;
    fixture.set_auto_approve(&runtime, false).await?;

    fire_trigger(&fixture, &runtime, None).await?;
    let done = wait_for_notification(&fixture, &runtime, |_| true).await?;
    let tools = fixture.tools_at(0)?;
    let calls = fixture.scripted_llm.captured_requests();
    runtime.shutdown().await?;

    assert!(
        tools.contains("t3_delegate"),
        "a scheduled run is offered t3_delegate; got {tools:?}"
    );
    assert!(
        !tools
            .iter()
            .any(|name| name.starts_with(COMPUTER_USE_TOOL_NAME_PREFIX)),
        "nobody started the fire: no computer use unless it declares a read; got {tools:?}"
    );
    let declined = calls
        .get(1)
        .and_then(|messages| {
            messages.iter().find(|message| {
                message.role == Role::Tool && message.name.as_deref() == Some("t3_delegate")
            })
        })
        .ok_or_else(|| format!("no result for the declined call; got {calls:?}"))?;
    assert!(
        declined.content.contains("nobody is present to approve it"),
        "the model reads why: {}",
        declined.content
    );
    assert!(!declined.content.contains("taskId"), "{}", declined.content);
    assert_eq!(
        done.kind,
        ProductNotificationKind::RunCompleted,
        "the only thing the Inbox says is that it finished"
    );
    Ok(())
}

/// A spawned child run's approval pauses reach its owner: with auto-approve
/// off, its `t3_delegate` call parks on the ordinary approval gate and the
/// user is notified — the engine is not reached.
#[tokio::test(flavor = "multi_thread")]
async fn child_run_t3_call_parks_on_an_approval_and_notifies() -> HarnessResult<()> {
    let fixture = Fixture::new([
        RebornScriptedReply::text("parent done"),
        RebornScriptedReply::tool_call(
            "t3_delegate",
            json!({"task": "child-delegate-awaits-approval"}),
        ),
    ])
    .await?;
    let runtime = fixture.runtime(false).await?;
    fixture.set_auto_approve(&runtime, false).await?;
    let coordinator = runtime.product_turn_coordinator_for_test();

    let (parent_scope, parent_run_id) = fixture.submit_chat(&runtime, "start").await?;
    wait_for_status(
        &coordinator,
        parent_scope.clone(),
        parent_run_id,
        TurnStatus::Completed,
    )
    .await?;
    let parent_tools = fixture.tools_at(0)?;
    assert!(
        parent_tools.contains("t3_delegate"),
        "control: the attended parent is offered t3_delegate; got {parent_tools:?}"
    );

    let child_run_id = TurnRunId::new();
    let child_thread_id = ThreadId::new(format!("subagent-{}", child_run_id.as_uuid().simple()))?;
    let child_scope = fixture.thread_scope(child_thread_id.clone());
    let thread_scope = ironclaw_threads::ThreadScope {
        tenant_id: fixture.tenant_id.clone(),
        agent_id: fixture.agent_id.clone(),
        project_id: None,
        owner_user_id: Some(fixture.user_id.clone()),
        mission_id: None,
    };
    let threads = runtime.session_thread_service();
    threads
        .ensure_thread(ironclaw_threads::EnsureThreadRequest {
            scope: thread_scope.clone(),
            thread_id: Some(child_thread_id.clone()),
            created_by_actor_id: fixture.user_id.as_str().to_string(),
            title: None,
            metadata_json: None,
        })
        .await?;
    let message = threads
        .accept_inbound_message(ironclaw_threads::AcceptInboundMessageRequest {
            scope: thread_scope,
            thread_id: child_thread_id,
            actor_id: fixture.user_id.as_str().to_string(),
            source_binding_id: Some("unattended-itest-child".to_string()),
            reply_target_binding_id: None,
            external_event_id: Some("child".to_string()),
            content: ironclaw_threads::MessageContent::text("do the child task"),
        })
        .await?;
    runtime
        .turn_spawn_tree_for_test()
        .submit_child_run(ironclaw_turns::SubmitChildRunRequest {
            parent_scope,
            parent_run_id,
            child_scope: child_scope.clone(),
            actor: ironclaw_turns::TurnActor::new(fixture.user_id.clone()),
            accepted_message_ref: AcceptedMessageRef::new(format!("msg:{}", message.message_id))?,
            requested_run_profile: None,
            output_contract: None,
            idempotency_key: ironclaw_turns::IdempotencyKey::new("unattended-itest-child")?,
            received_at: Utc::now(),
            requested_run_id: Some(child_run_id),
            process_dependency: None,
            process_input: None,
            spawn_tree_descendant_cap: 4,
        })
        .await?;
    let child = wait_for_status(
        &coordinator,
        child_scope,
        child_run_id,
        TurnStatus::BlockedApproval,
    )
    .await?;
    let gate = child.gate_ref.ok_or("a blocked approval names its gate")?;
    let notification = wait_for_approval_notification(&fixture, &runtime).await?;
    runtime.shutdown().await?;

    assert!(
        gate.as_str().starts_with("gate:approval-"),
        "the child's t3_delegate must park on an approval gate; got {gate:?}"
    );
    assert_eq!(
        notification.turn_run_id.as_deref(),
        Some(child_run_id.to_string().as_str()),
        "the owner is notified about the child's pending approval"
    );
    assert_eq!(
        fixture.scripted_llm.captured_requests().len(),
        2,
        "the child stops at the gate: no delegation result reaches the model"
    );
    Ok(())
}

/// Attended chat with auto-approve off: `t3_delegate` goes through the normal
/// approval gate — the run parks on an approval, and nothing is delegated
/// before the user answers.
#[tokio::test(flavor = "multi_thread")]
async fn attended_t3_delegate_waits_for_approval_when_auto_approve_is_off() -> HarnessResult<()> {
    let fixture = Fixture::new([RebornScriptedReply::tool_call(
        "t3_delegate",
        json!({"task": "attended-delegate-awaits-approval"}),
    )])
    .await?;
    let runtime = fixture.runtime(false).await?;
    fixture.set_auto_approve(&runtime, false).await?;

    let (scope, run_id) = fixture.submit_chat(&runtime, "delegate the report").await?;
    let state = wait_for_status(
        &runtime.product_turn_coordinator_for_test(),
        scope,
        run_id,
        TurnStatus::BlockedApproval,
    )
    .await?;
    let gate = state.gate_ref.ok_or("a blocked approval names its gate")?;
    assert!(
        gate.as_str().starts_with("gate:approval-"),
        "t3_delegate must park on an approval gate; got {gate:?}"
    );
    assert_eq!(
        fixture.scripted_llm.captured_requests().len(),
        1,
        "the run must stop at the gate: no tool result reaches the model before approval"
    );
    runtime.shutdown().await?;
    Ok(())
}

/// The agent changes ZLO's own settings through the real settings stores.
/// With auto-approve on (the default) an ordinary one changes at once; the
/// switch that lets agents act without asking still waits for the person,
/// and changes once they allow it.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_changes_a_setting_and_its_own_permissions_only_when_allowed() -> HarnessResult<()>
{
    const SWITCH: &str = "agent.auto_approve_tools";
    let fixture = Fixture::new([
        RebornScriptedReply::tool_call("zlo_settings", json!({"action": "list"})),
        RebornScriptedReply::tool_call(
            "zlo_settings_change",
            json!({"key": "skills.auto_activate_learned", "value": false}),
        ),
        RebornScriptedReply::tool_call(
            "zlo_settings_change",
            json!({"key": SWITCH, "value": false}),
        ),
        RebornScriptedReply::text("Both are off."),
    ])
    .await?;
    let runtime = fixture.runtime(false).await?;
    // Held as a server holds it: the settings tools act on this surface.
    let surface = fixture.surface(&runtime)?;
    let config = async |key: &str| -> HarnessResult<serde_json::Value> {
        let page = surface
            // safety: test read via ProductSurface::query
            .query(ProductSurfaceQueryRequest {
                view_id: OPERATOR_CONFIG_KEY_VIEW.id.to_string(),
                input: json!({"key": key}),
                cursor: None,
                limit: None,
            })
            .await?;
        Ok(page.items[0]["entry"]["value"].clone())
    };
    let switch = async || config(SWITCH).await;
    // The CLI agents' half refuses when this does not read.
    let tool = config("tool.builtin.zlo_settings_change").await?;
    assert!(tool["state"].is_string(), "{tool}");
    let act = || Some(uuid::Uuid::new_v4().to_string());
    let activity = ironclaw_host_api::ids::ActivityId::new;
    assert_eq!(switch().await?, json!(true), "control: the default");

    let thread = CREATE_THREAD_COMMAND
        .invoke_on(
            &surface,
            ProductCreateThreadRequest {
                client_action_id: act(),
                ..ProductCreateThreadRequest::default()
            },
            activity(),
        )
        .await?
        .thread;
    let submitted = SUBMIT_TURN_COMMAND
        .invoke_on(
            &surface,
            ProductSubmitTurnRequest {
                client_action_id: act(),
                thread_id: Some(thread.thread_id.to_string()),
                content: Some("turn both off".to_string()),
                ..ProductSubmitTurnRequest::default()
            },
            activity(),
        )
        .await?;
    let RebornSubmitTurnResponse::Submitted {
        thread_id, run_id, ..
    } = submitted
    else {
        return Err(format!("not submitted: {submitted:?}").into());
    };
    let coordinator = runtime.product_turn_coordinator_for_test();
    let scope = fixture.thread_scope(thread_id.clone());
    let parked = wait_for_status(
        &coordinator,
        scope.clone(),
        run_id,
        TurnStatus::BlockedApproval,
    )
    .await?;
    let gate = parked.gate_ref.ok_or("a blocked approval names its gate")?;
    let results = || -> Vec<String> {
        let calls = fixture.scripted_llm.captured_requests();
        let last = calls.last().cloned().unwrap_or_default();
        last.into_iter()
            .filter(|message| message.role == Role::Tool)
            .map(|message| message.content)
            .collect()
    };
    let before = results();
    assert_eq!(before.len(), 2, "the list and the first change: {before:?}");
    assert!(before[0].contains(SWITCH), "{}", before[0]);
    assert!(
        before[1].contains("skills.auto_activate_learned") && before[1].contains("before"),
        "{}",
        before[1]
    );
    assert_eq!(switch().await?, json!(true), "nothing before a yes");

    RESOLVE_GATE_COMMAND
        .invoke_on(
            &surface,
            ProductResolveGateRequest {
                client_action_id: act(),
                thread_id: Some(thread_id.to_string()),
                run_id: Some(run_id.to_string()),
                gate_ref: Some(gate.as_str().to_string()),
                resolution: Some("approved".to_string()),
                always: None,
                credential_ref: None,
                answer: None,
                feedback: None,
            },
            activity(),
        )
        .await?;
    wait_for_status(&coordinator, scope, run_id, TurnStatus::Completed).await?;
    let after = switch().await?;
    let told = results();
    runtime.shutdown().await?;
    assert_eq!(after, json!(false), "allowed, it is off: {told:?}");
    assert!(
        told[2].contains(SWITCH),
        "the model reads it back: {told:?}"
    );
    Ok(())
}

/// Finding 1: `project_create` and `skill_activate` are mutating synthetics
/// whose handlers used to run directly. With auto-approve off, each call parks
/// on the approval gate at the synthetic dispatch boundary — nothing runs.
#[tokio::test(flavor = "multi_thread")]
async fn project_create_and_skill_activate_wait_for_approval_when_auto_approve_is_off()
-> HarnessResult<()> {
    let fixture = Fixture::new([
        RebornScriptedReply::tool_call("builtin.project_create", json!({"name": "Gated Project"})),
        RebornScriptedReply::tool_call("builtin.skill_activate", json!({"skill": "triage"})),
    ])
    .await?;
    let runtime = fixture.runtime(false).await?;
    fixture.set_auto_approve(&runtime, false).await?;
    let coordinator = runtime.product_turn_coordinator_for_test();

    for (text, tool) in [
        ("make a project", "builtin__project_create"),
        ("activate triage", "builtin__skill_activate"),
    ] {
        let (scope, run_id) = fixture.submit_chat(&runtime, text).await?;
        let state = wait_for_status(&coordinator, scope, run_id, TurnStatus::BlockedApproval)
            .await
            .map_err(|error| format!("{tool}: {error}"))?;
        let gate = state.gate_ref.ok_or("a blocked approval names its gate")?;
        assert!(
            gate.as_str().starts_with("gate:approval-"),
            "{tool} must park on an approval gate; got {gate:?}"
        );
    }
    let projects = projects_of(&fixture, &runtime).await?;
    runtime.shutdown().await?;
    assert!(
        projects.is_empty(),
        "no project before approval; got {projects:?}"
    );
    Ok(())
}

/// Finding 1: a per-tool `disabled` setting refuses `project_create` and
/// `skill_activate` even with auto-approve ON — the model is told, and no
/// project is created.
#[tokio::test(flavor = "multi_thread")]
async fn disabled_project_create_and_skill_activate_are_refused_without_side_effect()
-> HarnessResult<()> {
    let fixture = Fixture::new([
        RebornScriptedReply::tool_call(
            "builtin.project_create",
            json!({"name": "Disabled Project"}),
        ),
        RebornScriptedReply::tool_call("builtin.skill_activate", json!({"skill": "triage"})),
        RebornScriptedReply::text("Both tools are disabled."),
    ])
    .await?;
    let runtime = fixture.runtime(false).await?;
    for capability in ["builtin.project_create", "builtin.skill_activate"] {
        fixture
            .set_tool_override(
                &runtime,
                capability,
                ironclaw_approvals::ToolPermissionOverride::Disabled,
            )
            .await?;
    }

    let (scope, run_id) = fixture.submit_chat(&runtime, "make a project").await?;
    let coordinator = runtime.product_turn_coordinator_for_test();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while fixture.scripted_llm.captured_requests().len() < 3 {
        let state = coordinator
            .get_run_state(GetRunStateRequest {
                scope: scope.clone(),
                run_id,
            })
            .await?;
        if state.status.is_terminal() || std::time::Instant::now() > deadline {
            return Err(format!("run reached {:?} before both refusals", state.status).into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let projects = projects_of(&fixture, &runtime).await?;
    let project_refusal = fixture.tool_result("builtin__project_create")?;
    let skill_refusal = fixture.tool_result("builtin__skill_activate")?;
    runtime.shutdown().await?;

    for (tool, refusal) in [
        ("project_create", project_refusal),
        ("skill_activate", skill_refusal),
    ] {
        assert!(
            refusal.contains("disabled by tool approval settings"),
            "a disabled {tool} must be refused, not run; got: {refusal}"
        );
    }
    assert!(
        projects.is_empty(),
        "a refused project_create creates nothing; got {projects:?}"
    );
    Ok(())
}

/// Finding 2: the gate asks with the thread's own scope, so a thread whose
/// profile is "Ask first" parks a `t3_delegate` call even though global
/// auto-approve is ON.
#[tokio::test(flavor = "multi_thread")]
async fn an_ask_first_thread_profile_wins_over_global_auto_approve() -> HarnessResult<()> {
    let fixture = Fixture::new([RebornScriptedReply::tool_call(
        "t3_delegate",
        json!({"task": "ask-first-delegate-awaits-approval"}),
    )])
    .await?;
    let runtime = fixture.runtime(false).await?;
    let surface = fixture.surface(&runtime)?;
    PROFILE_CREATE_COMMAND
        .invoke_on(
            &surface,
            serde_json::from_value::<ProfileWriteRequest>(json!({
                "profile_id": "ask-first",
                "display_name": "Ask first",
                "approval_mode": "ask_first",
            }))?,
            ironclaw_host_api::ids::ActivityId::new(),
        )
        .await?;
    let created: ProfileThreadCreateResponse = serde_json::from_value(
        PROFILE_THREAD_CREATE_COMMAND
            .invoke_on(
                &surface,
                ProfileThreadCreateRequest {
                    profile_id: "ask-first".to_string(),
                    client_action_id: Some(uuid::Uuid::new_v4().to_string()),
                },
                ironclaw_host_api::ids::ActivityId::new(),
            )
            .await?,
    )?;

    let (scope, run_id) = fixture
        .submit_chat_in(&runtime, &created.thread_id, "delegate the report")
        .await?;
    let state = wait_for_status(
        &runtime.product_turn_coordinator_for_test(),
        scope,
        run_id,
        TurnStatus::BlockedApproval,
    )
    .await?;
    runtime.shutdown().await?;
    assert!(
        state
            .gate_ref
            .is_some_and(|gate| gate.as_str().starts_with("gate:approval-")),
        "an Ask-first thread must park t3_delegate on an approval gate"
    );
    Ok(())
}

async fn projects_of(fixture: &Fixture, runtime: &RebornRuntime) -> HarnessResult<Vec<String>> {
    let projects = runtime
        .standalone_project_service_for_test()
        .ok_or("runtime exposes no project service")?
        .list_projects(
            ironclaw_product_contracts::workspace_views::ProjectCaller {
                tenant_id: fixture.tenant_id.clone(),
                user_id: fixture.user_id.clone(),
            },
            ironclaw_product_contracts::workspace_views::RebornListProjectsRequest { limit: None },
        )
        .await?;
    Ok(projects
        .projects
        .into_iter()
        .map(|project| project.name)
        .filter(|name| name.contains("Project"))
        .collect())
}

/// Install a computer-use engine while the runtime runs (here as another
/// backend on the same ZLO home does it: a package under the plugin folder
/// and `current` switched to it): the next chat run is offered its tools and
/// its system prompt carries the engine's pointer — no restart. The run
/// before had neither. A new test because every other scenario here starts
/// with an engine attached for good.
#[tokio::test(flavor = "multi_thread")]
async fn an_engine_installed_while_running_reaches_the_next_run() -> HarnessResult<()> {
    let mut fixture = Fixture::new([
        RebornScriptedReply::text("Before."),
        RebornScriptedReply::text("After."),
    ])
    .await?;
    let home = fixture.root.path().join("zlo-home");
    std::fs::create_dir_all(&home)?;
    fixture.computer_use = Arc::new(ironclaw_computer_use::ComputerUse::new(
        ironclaw_computer_use::ComputerUseConfig::default().with_zlo_home(home.clone()),
    ));
    let runtime = fixture.runtime(false).await?;
    let system_prompt = |index: usize| -> HarnessResult<String> {
        let calls = fixture.scripted_llm.captured_requests();
        let call = calls
            .get(index)
            .ok_or_else(|| format!("no model call #{index}; captured {}", calls.len()))?;
        Ok(call
            .iter()
            .filter(|message| message.role == Role::System)
            .map(|message| message.content.clone())
            .collect::<Vec<_>>()
            .join("\n"))
    };

    let (scope, run_id) = fixture.submit_chat(&runtime, "hello").await?;
    wait_for_status(
        &runtime.product_turn_coordinator_for_test(),
        scope,
        run_id,
        TurnStatus::Completed,
    )
    .await?;
    let before = fixture.tools_at(0)?;
    assert!(
        !before
            .iter()
            .any(|name| name.starts_with(COMPUTER_USE_TOOL_NAME_PREFIX)),
        "no engine yet, no computer use; got {before:?}"
    );
    assert!(!system_prompt(0)?.contains(COMPUTER_USE_POINTER));

    let generation = "itest-engine-r1-0001";
    write_engine_package(&home.join("plugins/computer-use/engines").join(generation))?;
    std::fs::write(home.join("plugins/computer-use/current"), generation)?;

    let (scope, run_id) = fixture.submit_chat(&runtime, "hello again").await?;
    wait_for_status(
        &runtime.product_turn_coordinator_for_test(),
        scope,
        run_id,
        TurnStatus::Completed,
    )
    .await?;
    let after = fixture.tools_at(1)?;
    assert!(
        after.contains("computer_use_click"),
        "the installed engine's tools reach the next run; got {after:?}"
    );
    assert!(system_prompt(1)?.contains(COMPUTER_USE_POINTER));
    Ok(())
}

/// Only the person turns on screen reading for an automation: a chat asking
/// for one that reads the screen gets `builtin.trigger_create`'s refusal
/// (the production capability path), which tells the model to ask the person
/// to turn on "Allow reading the screen", and nothing is stored. A trigger
/// whose stored execution spec declares a reading tool (a record written past
/// the tool; the person's own path is the screen-reads switch, below) fires
/// through the poller on
/// the production `scheduled_trigger` path and is offered exactly that
/// tool, never the acting one, though auto-approve is on.
#[tokio::test(flavor = "multi_thread")]
async fn a_scheduled_trigger_gets_only_the_computer_use_reads_it_declares() -> HarnessResult<()> {
    let fixture = Fixture::new([
        RebornScriptedReply::tool_call(
            "builtin.trigger_create",
            json!({
                "name": "screen-reader",
                "execution_contract": {
                    "version": 1,
                    "goal": "Summarize my chat list.",
                    "success_criteria": ["Report the unread chats."],
                    "output_instructions": "One line.",
                    "no_result_text": "Nothing new.",
                    "policy": {
                        "result_delivery": "deliver",
                        "computer_use_reads": ["computer_use.itest-engine.list_windows"],
                    },
                },
                "schedule": {"kind": "once", "at": "2999-06-01T00:00:00", "timezone": "UTC"},
            }),
        ),
        RebornScriptedReply::text("Please turn it on."),
        RebornScriptedReply::text("Nothing new."),
    ])
    .await?;
    let runtime = fixture.runtime(true).await?;
    fixture.set_auto_approve(&runtime, true).await?;
    let coordinator = runtime.product_turn_coordinator_for_test();
    let (scope, run_id) = fixture
        .submit_chat(&runtime, "every morning summarize my chat list")
        .await?;
    wait_for_status(&coordinator, scope, run_id, TurnStatus::Completed).await?;
    let refusal = format!("{:?}", fixture.scripted_llm.captured_requests().get(1));
    let stored = runtime
        .trigger_repository()
        .list_triggers(fixture.tenant_id.clone())
        .await?;

    let spec = TriggerExecutionSpec {
        version: 1,
        goal: "Check for anything new.".to_string(),
        success_criteria: vec!["Report what changed.".to_string()],
        output_instructions: "One line.".to_string(),
        no_result_text: "Nothing new.".to_string(),
        policy: ironclaw_host_api::execution_policy::TurnExecutionPolicy {
            computer_use_reads: vec![ironclaw_host_api::ids::CapabilityId::new(
                "computer_use.itest-engine.list_windows",
            )?],
            ..Default::default()
        },
    };
    fire_trigger(&fixture, &runtime, Some(spec)).await?;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while fixture.scripted_llm.captured_tool_definitions().len() < 3 {
        if std::time::Instant::now() > deadline {
            return Err("the trigger never fired".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let attended = fixture.tools_at(0)?;
    let tools = fixture.tools_at(2)?;
    runtime.shutdown().await?;

    assert!(
        refusal.contains("computer_use_reads") && refusal.contains("Allow reading the screen"),
        "the refusal reaches the model and says to ask the person: {refusal}"
    );
    assert!(stored.is_empty(), "nothing is stored: {stored:?}");
    assert!(
        attended.contains("computer_use_click"),
        "control: the person's chat is offered the acting tool; got {attended:?}"
    );
    assert!(
        tools.contains("computer_use_list_windows"),
        "the declared read is offered; got {tools:?}"
    );
    assert!(
        !tools.contains("computer_use_click"),
        "an acting tool never runs unattended; got {tools:?}"
    );
    Ok(())
}

/// The person turns on "Allow reading the screen" for a trigger on the
/// product surface (the Automations page's route): it declares the attached
/// engine's reading tools, never an acting one. The trigger, resumed, fires
/// through the poller on the production `scheduled_trigger` path and is
/// offered exactly those reads — never the acting tool, though auto-approve is
/// on. The poller's own writes keep the declaration; the person turning the
/// switch off clears it.
#[tokio::test(flavor = "multi_thread")]
async fn a_trigger_the_person_lets_read_the_screen_reads_but_never_acts() -> HarnessResult<()> {
    let fixture = Fixture::new([RebornScriptedReply::text("Nothing new.")]).await?;
    let runtime = fixture.runtime(true).await?;
    fixture.set_auto_approve(&runtime, true).await?;
    let due = Utc::now() - chrono::Duration::seconds(120);
    let trigger_id = TriggerId::new();
    fire_trigger_record(
        &fixture,
        &runtime,
        TriggerRecord {
            trigger_id,
            tenant_id: fixture.tenant_id.clone(),
            creator_user_id: fixture.user_id.clone(),
            agent_id: Some(fixture.agent_id.clone()),
            project_id: None,
            name: "screen-reader".to_string(),
            source: TriggerSourceKind::Schedule,
            schedule: TriggerSchedule::once(due, "UTC")?,
            prompt: "Check for anything new.".to_string(),
            execution_spec: None,
            delivery_target: None,
            // Paused until the person has decided, so the poller cannot fire first.
            state: TriggerState::Paused,
            next_run_at: due,
            last_run_at: None,
            last_fired_slot: None,
            last_status: None,
            active_fire_slot: None,
            active_run_ref: None,
            created_at: Utc::now(),
            computer_use_reads: Vec::new(),
        },
    )
    .await?;
    let surface = fixture.surface(&runtime)?;
    let switch = |enabled: bool| {
        let surface = surface.clone();
        async move {
            AUTOMATION_SCREEN_READS_COMMAND
                .invoke_on(
                    &surface,
                    RebornAutomationScreenReadsRequest {
                        automation_id: trigger_id.to_string(),
                        enabled,
                    },
                    ironclaw_host_api::ids::ActivityId::new(),
                )
                .await
                .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> {
                    format!("screen reads switch failed: {error:?}").into()
                })
        }
    };
    let on = switch(true).await?;
    let declared = on
        .automation
        .as_ref()
        .map(|automation| automation.computer_use_reads.clone())
        .unwrap_or_default();
    AUTOMATION_RESUME_COMMAND
        .invoke_on(
            &surface,
            RebornAutomationRequest {
                automation_id: trigger_id.to_string(),
            },
            ironclaw_host_api::ids::ActivityId::new(),
        )
        .await
        .map_err(|error| format!("resume failed: {error:?}"))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while fixture.scripted_llm.captured_tool_definitions().is_empty() {
        if std::time::Instant::now() > deadline {
            return Err("the trigger never fired".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let tools = fixture.tools_at(0)?;
    let after_fire = runtime
        .trigger_repository()
        .get_trigger(fixture.tenant_id.clone(), trigger_id)
        .await?
        .ok_or("the trigger is still stored")?;
    let off = switch(false).await?;
    runtime.shutdown().await?;

    assert!(on.updated, "the owner's switch reaches the trigger: {on:?}");
    assert!(
        declared.contains(&"computer_use.itest-engine.list_windows".to_string())
            && !declared.iter().any(|id| id.ends_with(".click")),
        "on declares the attached engine's reading tools only: {declared:?}"
    );
    assert!(
        tools.contains("computer_use_list_windows"),
        "the declared read is offered to the fire; got {tools:?}"
    );
    assert!(
        !tools.contains("computer_use_click"),
        "an acting tool never runs unattended; got {tools:?}"
    );
    assert_eq!(
        after_fire
            .computer_use_reads
            .iter()
            .map(|id| id.as_str().to_string())
            .collect::<Vec<_>>(),
        declared,
        "the poller's writes keep the person's declaration"
    );
    assert!(
        off.automation
            .is_some_and(|automation| automation.computer_use_reads.is_empty()),
        "off clears it"
    );
    Ok(())
}

/// An orchestrator schedule's prompt (`t3_schedule`) drains from the queue
/// into an in-app thread (IronClaw's own loop) as an ordinary submit, yet
/// nobody started it: its run is offered no computer use, while the
/// person's own chat run in that thread was offered the reading tool. A
/// schedule that declares the reading tool on the desktop's schedule surface
/// (the Automations page's "Allow reading the screen") gets exactly that
/// tool; declaring the acting one is refused there.
#[tokio::test(flavor = "multi_thread")]
async fn an_orchestrator_schedule_turn_on_an_in_app_thread_gets_no_computer_use()
-> HarnessResult<()> {
    let fixture = Fixture::new([
        RebornScriptedReply::text("Hello."),
        RebornScriptedReply::text("Nothing new."),
        RebornScriptedReply::text("Two unread chats."),
    ])
    .await?;
    let runtime = fixture.runtime(false).await?;
    let coordinator = runtime.product_turn_coordinator_for_test();
    let (scope, run_id) = fixture.submit_chat(&runtime, "hello").await?;
    wait_for_status(&coordinator, scope.clone(), run_id, TurnStatus::Completed).await?;
    let attended = fixture.tools_at(0)?;

    // The desktop's schedule surface: a schedule of this thread, run now —
    // its prompt is queued as the schedule's and drains on the next tick.
    let surface = fixture.surface(&runtime)?;
    let mutate = |body: serde_json::Value| {
        let surface = surface.clone();
        async move {
            ORCHESTRATOR_SCHEDULE_MUTATE_COMMAND
                .invoke_on(
                    &surface,
                    serde_json::from_value(body)?,
                    ironclaw_host_api::ids::ActivityId::new(),
                )
                .await
                .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> {
                    format!("schedule mutation failed: {error:?}").into()
                })
        }
    };
    let created = mutate(json!({
        "action": "create",
        "thread_id": scope.thread_id.as_str(),
        "title": "Look",
        "prompt": "Check for anything new.",
        "schedule": {"type": "interval", "everyMs": 3_600_000},
    }))
    .await?;
    let schedule_id = created["schedule"]["id"]
        .as_str()
        .ok_or_else(|| format!("no schedule id in {created}"))?
        .to_string();
    mutate(json!({"action": "run_now", "schedule_id": schedule_id})).await?;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while fixture.scripted_llm.captured_tool_definitions().len() < 2 {
        if std::time::Instant::now() > deadline {
            return Err("the schedule's turn never ran".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let scheduled = fixture.tools_at(1)?;

    // The opt-in: an acting tool is refused, the reading tool is stored and
    // offered to that schedule's own run.
    let declare = |tool: &str| {
        json!({
            "action": "create",
            "thread_id": scope.thread_id.as_str(),
            "title": "Chats",
            "prompt": "Summarize my chat list.",
            "schedule": {"type": "interval", "everyMs": 3_600_000},
            "computer_use_reads": [format!("computer_use.itest-engine.{tool}")],
        })
    };
    let refused = format!("{:?}", mutate(declare("click")).await);
    let declared = mutate(declare("list_windows")).await?;
    let declared_id = declared["schedule"]["id"]
        .as_str()
        .ok_or_else(|| format!("no schedule id in {declared}"))?
        .to_string();
    mutate(json!({"action": "run_now", "schedule_id": declared_id})).await?;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while fixture.scripted_llm.captured_tool_definitions().len() < 3 {
        if std::time::Instant::now() > deadline {
            return Err("the declaring schedule's turn never ran".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let reading = fixture.tools_at(2)?;
    runtime.shutdown().await?;

    assert!(
        refused.contains("acts on the screen"),
        "an acting tool is refused with its reason: {refused}"
    );
    assert_eq!(
        declared["schedule"]["computerUseReads"],
        json!(["computer_use.itest-engine.list_windows"])
    );
    assert!(
        reading.contains("computer_use_list_windows"),
        "the declared read is offered; got {reading:?}"
    );
    assert!(
        !reading.contains("computer_use_click"),
        "an acting tool never runs in a schedule's turn; got {reading:?}"
    );

    assert!(
        attended.contains("computer_use_list_windows"),
        "control: the person's chat run is offered the reading tool; got {attended:?}"
    );
    // Defence in depth: a schedule's turn never changes the trigger fleet.
    let offers_trigger_create =
        |tools: &BTreeSet<String>| tools.iter().any(|name| name.ends_with("trigger_create"));
    assert!(
        offers_trigger_create(&attended),
        "control: the person's chat run is offered trigger_create; got {attended:?}"
    );
    assert!(
        !offers_trigger_create(&scheduled) && !offers_trigger_create(&reading),
        "a schedule's turn is not offered trigger_create; got {scheduled:?} / {reading:?}"
    );
    assert!(
        !scheduled
            .iter()
            .any(|name| name.starts_with(COMPUTER_USE_TOOL_NAME_PREFIX)),
        "a schedule's turn is offered no computer use; got {scheduled:?}"
    );
    Ok(())
}

/// Tool names the model received on the delegated child's first call: the
/// one call whose user message carries `marker` (the child's brief; the
/// parent only sees it inside its own tool call and result).
async fn delegated_child_tools(fixture: &Fixture, marker: &str) -> HarnessResult<BTreeSet<String>> {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let child = fixture
            .scripted_llm
            .captured_requests()
            .iter()
            .position(|messages| {
                messages
                    .iter()
                    .any(|message| message.role == Role::User && message.content.contains(marker))
            });
        if let Some(index) = child {
            return fixture.tools_at(index);
        }
        if std::time::Instant::now() > deadline {
            return Err("the delegated child never called the model".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A trigger fire is unattended on its own surface only; with global
/// auto-approve on, its `t3_delegate` runs without asking. The subagent it
/// starts must be unattended too, or a prompt-injected automation could
/// delegate "screenshot Mail and send it": the child is offered no computer
/// use. A person's own chat delegating the same way gets a child that is
/// offered the reading tool.
#[tokio::test(flavor = "multi_thread")]
async fn a_subagent_of_a_trigger_fire_is_unattended_and_a_persons_is_not() -> HarnessResult<()> {
    const FIRE_CHILD: &str = "fire-child-brief-7f3a";
    const CHAT_CHILD: &str = "chat-child-brief-91c2";
    let fixture = Fixture::new([
        RebornScriptedReply::tool_call("t3_delegate", json!({"task": FIRE_CHILD})),
        RebornScriptedReply::text("done"),
        RebornScriptedReply::text("done"),
    ])
    .await?;
    let runtime = fixture.runtime(true).await?;
    fixture.set_auto_approve(&runtime, true).await?;
    fire_trigger(&fixture, &runtime, None).await?;
    let fire_child = delegated_child_tools(&fixture, FIRE_CHILD).await;
    runtime.shutdown().await?;
    let fire_child = fire_child?;

    let fixture = Fixture::new([
        RebornScriptedReply::tool_call("t3_delegate", json!({"task": CHAT_CHILD})),
        RebornScriptedReply::text("done"),
        RebornScriptedReply::text("done"),
    ])
    .await?;
    let runtime = fixture.runtime(false).await?;
    fixture.set_auto_approve(&runtime, true).await?;
    fixture.submit_chat(&runtime, "start").await?;
    let chat_child = delegated_child_tools(&fixture, CHAT_CHILD).await;
    runtime.shutdown().await?;
    let chat_child = chat_child?;

    assert!(
        !fire_child
            .iter()
            .any(|name| name.starts_with(COMPUTER_USE_TOOL_NAME_PREFIX)),
        "a trigger fire's subagent is offered no computer use; got {fire_child:?}"
    );
    assert!(
        chat_child.contains("computer_use_list_windows"),
        "control: a person's subagent is offered the reading tool; got {chat_child:?}"
    );
    Ok(())
}
