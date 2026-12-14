//! "Continue on another computer": a thread carried from one backend to
//! another by the client (the desktop app is the carrier), over the
//! production product surfaces of two in-process runtimes that share no
//! storage. The source pages its thread out, the target takes each part,
//! the source is marked moved; the first message on the target is given
//! the conversation so far.

use crate::reborn_support;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ironclaw_assistant::{SUBMIT_TURN_COMMAND, TIMELINE_VIEW};
use ironclaw_composition::{
    RebornRuntime, RebornRuntimeIdentity, RebornRuntimeInput, build_reborn_runtime,
    standalone_runtime_policy,
};
use ironclaw_host_api::ids::{ActivityId, AgentId, TenantId, ThreadId, UserId};
use ironclaw_host_api::turn::{TurnRunId, TurnScope, TurnStatus};
use ironclaw_llm::testing::provider_chain_over;
use ironclaw_llm::{LlmProvider, SessionConfig, create_session_manager};
use ironclaw_loop_host::{HostManagedModelGateway, LlmModelProfilePolicy, LlmProviderModelGateway};
use ironclaw_product_contracts::inbound_requests::ProductSubmitTurnRequest;
use ironclaw_product_contracts::inbox::{INBOX_VIEW, InboxListResponse, InboxState};
use ironclaw_product_contracts::product_wire::RebornSubmitTurnResponse;
use ironclaw_product_contracts::profiles::{
    PROFILE_CREATE_COMMAND, PROFILE_THREAD_CREATE_COMMAND, ProfileThreadCreateRequest,
    ProfileThreadCreateResponse, ProfileWriteRequest,
};
use ironclaw_product_contracts::surface::{
    BoundProductSurface, ProductSurfaceCaller, ProductSurfaceQueryRequest,
};
use ironclaw_product_contracts::thread_move::{
    THREAD_MOVE_DONE_COMMAND, THREAD_MOVE_EXPORT_COMMAND, THREAD_MOVE_IMPORT_COMMAND,
    ThreadMoveDoneRequest, ThreadMoveExportPage, ThreadMoveExportRequest, ThreadMoveImportRequest,
    ThreadMoveImportResponse,
};
use ironclaw_turns::{GetRunStateRequest, TurnCoordinator};
use reborn_support::reply::RebornScriptedReply;
use reborn_support::scripted_provider::{SCRIPTED_MODEL_NAME, scripted_trace_llm};
use serde_json::{Value, json};
use support::trace_llm::TraceLlm;
use tempfile::{TempDir, tempdir};

type HarnessResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const ASKED: &str = "plan-the-garden-fence-7c1";
const ANSWERED: &str = "use-cedar-posts-9e4";

/// One backend: its own storage and its own scripted model.
struct Computer {
    _root: TempDir,
    _session: TempDir,
    llm: Arc<TraceLlm>,
    runtime: Box<RebornRuntime>,
}

fn ids() -> HarnessResult<(TenantId, AgentId, UserId)> {
    Ok((
        TenantId::new("move-itest-tenant")?,
        AgentId::new("move-itest-agent")?,
        UserId::new("move-itest-user")?,
    ))
}

impl Computer {
    async fn start(script: impl IntoIterator<Item = RebornScriptedReply>) -> HarnessResult<Self> {
        let (tenant, agent, user) = ids()?;
        let session = tempdir()?;
        let llm: Arc<TraceLlm> = Arc::new(scripted_trace_llm(script));
        let raw: Arc<dyn LlmProvider> = llm.clone();
        let sessions = create_session_manager(SessionConfig {
            session_path: session.path().join("move.session.json"),
            ..SessionConfig::default()
        })
        .await;
        let provider = provider_chain_over(
            raw,
            &ironclaw_llm::testing::nearai_test_config(SCRIPTED_MODEL_NAME),
            sessions,
        )
        .await?;
        let profile = ironclaw_loop_contracts::ModelProfileId::new("interactive_model")
            .map_err(|reason| format!("invalid model profile id: {reason}"))?;
        let gateway: Arc<dyn HostManagedModelGateway> = Arc::new(LlmProviderModelGateway::new(
            provider,
            LlmModelProfilePolicy::new().allow_model_profile(profile, None),
        ));
        let root = tempdir()?;
        let build = ironclaw_composition::local_filesystem_build_input(
            user.as_str(),
            root.path().join("local-dev"),
        )
        .with_local_runtime_identity(tenant.clone(), agent.clone())
        .with_runtime_policy(standalone_runtime_policy()?);
        let input = RebornRuntimeInput::from_build_input(build)
            .with_identity(RebornRuntimeIdentity {
                tenant_id: tenant.as_str().to_string(),
                agent_id: agent.as_str().to_string(),
                source_binding_id: "move-itest-source".to_string(),
                reply_target_binding_id: "move-itest-reply".to_string(),
            })
            .with_model_gateway_override(gateway);
        let runtime = Box::new(build_reborn_runtime(input).await?);
        Ok(Self {
            _root: root,
            _session: session,
            llm,
            runtime,
        })
    }

    fn surface(&self) -> HarnessResult<BoundProductSurface> {
        let (tenant, agent, user) = ids()?;
        Ok(BoundProductSurface::new(
            self.runtime.product_surface(None)?,
            ProductSurfaceCaller::new(tenant, user, Some(agent), None),
        ))
    }

    /// Send `text` in `thread` and wait for the turn to complete.
    async fn chat(&self, thread: &str, text: &str) -> HarnessResult<()> {
        let response = SUBMIT_TURN_COMMAND
            .invoke_on(
                &self.surface()?,
                ProductSubmitTurnRequest {
                    client_action_id: Some(uuid::Uuid::new_v4().to_string()),
                    thread_id: Some(thread.to_string()),
                    content: Some(text.to_string()),
                    ..ProductSubmitTurnRequest::default()
                },
                ActivityId::new(),
            )
            .await?;
        let RebornSubmitTurnResponse::Submitted {
            thread_id, run_id, ..
        } = response
        else {
            return Err(format!("turn was not submitted: {response:?}").into());
        };
        self.wait_completed(thread_id, run_id).await
    }

    async fn wait_completed(&self, thread: ThreadId, run_id: TurnRunId) -> HarnessResult<()> {
        let (tenant, agent, user) = ids()?;
        let scope = TurnScope::new_with_owner(tenant, Some(agent), None, thread, Some(user));
        let coordinator = self.runtime.product_turn_coordinator_for_test();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let state = coordinator
                .get_run_state(GetRunStateRequest {
                    scope: scope.clone(),
                    run_id,
                })
                .await?;
            if state.status == TurnStatus::Completed {
                return Ok(());
            }
            if state.status.is_terminal() || std::time::Instant::now() > deadline {
                return Err(format!("run ended {:?}: {:?}", state.status, state.failure).into());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The thread's timeline rows' text, every page.
    async fn transcript(&self, thread: &str) -> HarnessResult<Vec<String>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = self
                .surface()?
                .query(ProductSurfaceQueryRequest {
                    view_id: TIMELINE_VIEW.id.to_string(),
                    input: json!({"thread_id": thread, "limit": 2, "cursor": cursor}),
                    cursor: cursor.clone(),
                    limit: None,
                })
                .await?;
            let item = page.items.into_iter().next().unwrap_or(Value::Null);
            for m in item["messages"].as_array().into_iter().flatten() {
                out.push(m["content"].as_str().unwrap_or_default().to_string());
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => return Ok(out),
            }
        }
    }

    async fn inbox(&self) -> HarnessResult<InboxListResponse> {
        let value = INBOX_VIEW
            .query_on(&self.surface()?, json!({}), None)
            .await?;
        Ok(serde_json::from_value(value)?)
    }

    /// Whether the model was ever sent `needle` on this computer.
    fn model_saw(&self, needle: &str) -> bool {
        self.llm
            .captured_requests()
            .iter()
            .flatten()
            .any(|m| m.content.contains(needle))
    }
}

/// The app's carrier: every part from `source` into `target`.
async fn carry(
    source: &Computer,
    target: &Computer,
    thread: &str,
) -> HarnessResult<ThreadMoveImportResponse> {
    let mut part = 0;
    let mut answer: Option<ThreadMoveImportResponse> = None;
    loop {
        let page: ThreadMoveExportPage = serde_json::from_value(
            THREAD_MOVE_EXPORT_COMMAND
                .invoke_on(
                    &source.surface()?,
                    ThreadMoveExportRequest {
                        thread_id: thread.to_string(),
                        part,
                    },
                    ActivityId::new(),
                )
                .await?,
        )?;
        let reply: ThreadMoveImportResponse = serde_json::from_value(
            THREAD_MOVE_IMPORT_COMMAND
                .invoke_on(
                    &target.surface()?,
                    ThreadMoveImportRequest {
                        from_environment_id: "env-studio".to_string(),
                        from_label: "Studio".to_string(),
                        header: page.header,
                        first_row: page.first_row,
                        rows: page.rows,
                        file: page.file,
                        done: page.next_part.is_none(),
                    },
                    ActivityId::new(),
                )
                .await?,
        )?;
        let already = reply.already_here;
        answer.get_or_insert(reply);
        match page.next_part {
            Some(next) if !already => part = next,
            _ => return answer.ok_or_else(|| "no part was carried".into()),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thread_continues_on_another_computer_with_its_conversation() -> HarnessResult<()> {
    let studio = Computer::start([RebornScriptedReply::text(ANSWERED)]).await?;
    let laptop = Computer::start([RebornScriptedReply::text("cedar it is")]).await?;
    let only_on_studio = tempdir()?.path().join("garden-repo");
    let studio_surface = studio.surface()?;
    PROFILE_CREATE_COMMAND
        .invoke_on(
            &studio_surface,
            serde_json::from_value::<ProfileWriteRequest>(json!({
                "profile_id": "garden",
                "display_name": "Garden",
                "working_folder": only_on_studio.display().to_string(),
            }))?,
            ActivityId::new(),
        )
        .await?;
    let created: ProfileThreadCreateResponse = serde_json::from_value(
        PROFILE_THREAD_CREATE_COMMAND
            .invoke_on(
                &studio_surface,
                ProfileThreadCreateRequest {
                    profile_id: "garden".to_string(),
                    client_action_id: Some(uuid::Uuid::new_v4().to_string()),
                },
                ActivityId::new(),
            )
            .await?,
    )?;
    let source = created.thread_id;
    studio.chat(&source, ASKED).await?;

    let arrived = carry(&studio, &laptop, &source).await?;
    let again = carry(&studio, &laptop, &source).await?;
    THREAD_MOVE_DONE_COMMAND
        .invoke_on(
            &studio_surface,
            ThreadMoveDoneRequest {
                thread_id: source.clone(),
                to_environment_id: "env-laptop".to_string(),
                to_label: "Laptop".to_string(),
                to_thread_id: arrived.thread_id.clone(),
            },
            ActivityId::new(),
        )
        .await?;
    let carried = laptop.transcript(&arrived.thread_id).await?;
    laptop
        .chat(&arrived.thread_id, "which posts again?")
        .await?;
    let laptop_inbox = laptop.inbox().await?;
    let studio_inbox = studio.inbox().await?;
    let studio_rows = studio.transcript(&source).await?;
    let laptop_saw_history = laptop.model_saw(ASKED) && laptop.model_saw(ANSWERED);
    let laptop_saw_message = laptop.model_saw("which posts again?");
    studio.runtime.shutdown().await?;
    laptop.runtime.shutdown().await?;

    // The transcript is on the laptop, with where it came from and what
    // did not come along.
    assert!(carried.iter().any(|t| t.contains(ASKED)), "{carried:?}");
    assert!(carried.iter().any(|t| t.contains(ANSWERED)), "{carried:?}");
    assert!(
        carried.iter().any(|t| t == "Continued here from Studio."),
        "{carried:?}"
    );
    assert!(
        arrived
            .notes
            .iter()
            .any(|n| n.contains("profile \"Garden\" is not on this computer")),
        "missing-profile fallback is said: {:?}",
        arrived.notes
    );
    assert!(
        arrived
            .notes
            .iter()
            .any(|n| n.contains("garden-repo") && n.contains("not on this computer")),
        "missing-folder fallback is said: {:?}",
        arrived.notes
    );
    // A second send finds the first copy.
    assert!(again.already_here);
    assert_eq!(again.thread_id, arrived.thread_id);
    let copies = &laptop_inbox.rows;
    assert_eq!(copies.len(), 1, "one thread arrived: {copies:?}");
    assert_eq!(copies[0].thread_id, arrived.thread_id);
    assert_eq!(copies[0].profile_id, "default");
    // The first turn on the laptop was given the conversation so far.
    assert!(
        laptop_saw_history,
        "the first turn on the laptop carries the conversation"
    );
    assert!(laptop_saw_message);
    // The studio keeps every row and shows the thread moved and settled.
    assert!(
        studio_rows.iter().any(|t| t.contains(ANSWERED)),
        "{studio_rows:?}"
    );
    let row = studio_inbox
        .rows
        .iter()
        .find(|r| r.thread_id == source)
        .ok_or("the moved thread is still listed on the studio")?;
    let moved = row.moved_to.as_ref().ok_or("marked moved")?;
    assert_eq!(
        (moved.label.as_str(), moved.thread_id.as_str()),
        ("Laptop", arrived.thread_id.as_str())
    );
    assert_eq!(row.state, InboxState::Settled);
    Ok(())
}
