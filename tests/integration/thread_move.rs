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
use ironclaw_product_contracts::inbound_requests::{
    ProductInboundAttachment, ProductSubmitTurnRequest,
};
use ironclaw_product_contracts::inbox::{INBOX_VIEW, InboxListResponse, InboxState};
use ironclaw_product_contracts::orchestration::ORCHESTRATOR_SCHEDULE_MUTATE_COMMAND;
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
    THREAD_MOVE_NOT_LANDED_PART, ThreadMoveDoneRequest, ThreadMoveExportPage,
    ThreadMoveExportRequest, ThreadMoveImportRequest, ThreadMoveImportResponse,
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
    /// How the app names this computer to the others.
    environment: &'static str,
    label: &'static str,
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
            environment: "env-studio",
            label: "Studio",
            _root: root,
            _session: session,
            llm,
            runtime,
        })
    }

    /// [`Self::start`], named `label` (`env-<label>` to the app).
    async fn named(
        label: &'static str,
        environment: &'static str,
        script: impl IntoIterator<Item = RebornScriptedReply>,
    ) -> HarnessResult<Self> {
        let mut computer = Self::start(script).await?;
        computer.label = label;
        computer.environment = environment;
        Ok(computer)
    }

    fn surface(&self) -> HarnessResult<BoundProductSurface> {
        let (tenant, agent, user) = ids()?;
        Ok(BoundProductSurface::new(
            self.runtime.product_surface()?,
            ProductSurfaceCaller::new(tenant, user, Some(agent), None),
        ))
    }

    /// Send `text` in `thread` and wait for the turn to complete.
    async fn chat(&self, thread: &str, text: &str) -> HarnessResult<()> {
        self.chat_with(thread, text, Vec::new()).await
    }

    /// A new thread on the default profile.
    async fn new_thread(&self) -> HarnessResult<String> {
        let created: ProfileThreadCreateResponse = serde_json::from_value(
            PROFILE_THREAD_CREATE_COMMAND
                .invoke_on(
                    &self.surface()?,
                    ProfileThreadCreateRequest {
                        profile_id: "default".to_string(),
                        client_action_id: Some(uuid::Uuid::new_v4().to_string()),
                    },
                    ActivityId::new(),
                )
                .await?,
        )?;
        Ok(created.thread_id)
    }

    /// [`Self::chat`] with files uploaded the way the app uploads them.
    async fn chat_with(
        &self,
        thread: &str,
        text: &str,
        attachments: Vec<ProductInboundAttachment>,
    ) -> HarnessResult<()> {
        let response = SUBMIT_TURN_COMMAND
            .invoke_on(
                &self.surface()?,
                ProductSubmitTurnRequest {
                    client_action_id: Some(uuid::Uuid::new_v4().to_string()),
                    thread_id: Some(thread.to_string()),
                    content: Some(text.to_string()),
                    attachments,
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
        Ok(self
            .rows(thread)
            .await?
            .iter()
            .map(|m| m["content"].as_str().unwrap_or_default().to_string())
            .collect())
    }

    /// The thread's timeline rows, oldest first, every page.
    async fn rows(&self, thread: &str) -> HarnessResult<Vec<Value>> {
        let mut pages: Vec<Vec<Value>> = Vec::new();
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
            let mut rows: Vec<Value> = item["messages"].as_array().cloned().unwrap_or_default();
            rows.sort_by_key(|m| m["sequence"].as_u64().unwrap_or(0));
            pages.push(rows);
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => return Ok(pages.into_iter().rev().flatten().collect()),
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
    carry_parts(source, target, thread, false, &mut Vec::new()).await
}

/// The app's whole send: every part, then the source marked moved.
async fn send_thread(source: &Computer, target: &Computer, thread: &str) -> HarnessResult<String> {
    let arrived = carry(source, target, thread).await?.thread_id;
    THREAD_MOVE_DONE_COMMAND
        .invoke_on(
            &source.surface()?,
            ThreadMoveDoneRequest {
                thread_id: thread.to_string(),
                to_environment_id: target.environment.to_string(),
                to_label: target.label.to_string(),
                to_thread_id: arrived.clone(),
            },
            ActivityId::new(),
        )
        .await?;
    Ok(arrived)
}

/// [`carry`], keeping every page the source gave.
async fn carry_logged(
    source: &Computer,
    target: &Computer,
    thread: &str,
    pages: &mut Vec<ThreadMoveExportPage>,
) -> HarnessResult<ThreadMoveImportResponse> {
    carry_parts(source, target, thread, false, pages).await
}

/// One part, asked of `source`. Its turn is over before the engine has
/// written that down: the part is asked again until it has, as a person would.
async fn export(source: &Computer, thread: &str, part: u32) -> HarnessResult<Value> {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let sent = THREAD_MOVE_EXPORT_COMMAND
            .invoke_on(
                &source.surface()?,
                ThreadMoveExportRequest {
                    thread_id: thread.to_string(),
                    part,
                    to_environment_id: None,
                },
                ActivityId::new(),
            )
            .await?;
        if sent["error"] != "thread_running" || std::time::Instant::now() > deadline {
            return Ok(sent);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The carrier, cut short after the first part when `cut` (the app quit
/// or the target dropped away mid-send). The header comes on the first
/// part; the carrier sends it with every part.
async fn carry_parts(
    source: &Computer,
    target: &Computer,
    thread: &str,
    cut: bool,
    pages: &mut Vec<ThreadMoveExportPage>,
) -> HarnessResult<ThreadMoveImportResponse> {
    let mut part = 0;
    let mut header = None;
    let mut answer: Option<ThreadMoveImportResponse> = None;
    loop {
        let sent = export(source, thread, part).await?;
        let page: ThreadMoveExportPage = serde_json::from_value(sent.clone())?;
        pages.push(page.clone());
        if let Some(first) = page.header {
            header = Some(first);
        }
        let reply: ThreadMoveImportResponse = serde_json::from_value(
            THREAD_MOVE_IMPORT_COMMAND
                .invoke_on(
                    &target.surface()?,
                    ThreadMoveImportRequest {
                        from_environment_id: source.environment.to_string(),
                        from_label: source.label.to_string(),
                        header: header.clone().ok_or_else(|| format!("no header: {sent}"))?,
                        first_row: page.first_row,
                        rows: page.rows,
                        file: page.file,
                        done: !cut && page.next_part.is_none(),
                    },
                    ActivityId::new(),
                )
                .await?,
        )?;
        let already = reply.already_here;
        answer.get_or_insert(reply);
        match page.next_part {
            Some(next) if !already && !cut => part = next,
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
    // Sent on from the laptop, the thread is the conversation once: the
    // handoff its first message there carried is not in its rows or in the
    // next handoff a second time.
    let onward: ThreadMoveExportPage =
        serde_json::from_value(export(&laptop, &arrived.thread_id, 0).await?)?;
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
    let onward_handoff = onward.header.ok_or("part 0 has the header")?.handoff;
    // It goes by its first words, on its first line too.
    let (named, onward_handoff) = onward_handoff.split_once('\n').ok_or("a first line")?;
    assert!(named.contains(ASKED), "{named}");
    assert_eq!(onward_handoff.matches(ASKED).count(), 1, "{onward_handoff}");
    let onward_rows: Vec<&str> = onward
        .rows
        .iter()
        .filter_map(|r| r["content"].as_str())
        .collect();
    assert!(
        onward_rows
            .iter()
            .all(|t| !t.starts_with("Context handoff (")),
        "{onward_rows:?}"
    );
    assert!(
        onward_rows.contains(&"which posts again?"),
        "{onward_rows:?}"
    );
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

/// The files a thread was given travel with it: an upload IronClaw's own
/// loop keeps (a row's `attachments`) and a file a prompt names by path —
/// here under a folder whose name needs JSON escaping. On the target each
/// is a file there, named by its path there; no row keeps a reference the
/// target cannot open.
#[tokio::test(flavor = "multi_thread")]
async fn a_moved_thread_brings_its_files() -> HarnessResult<()> {
    use base64::Engine as _;
    let studio = Computer::start([
        RebornScriptedReply::text(ANSWERED),
        RebornScriptedReply::text("read it"),
    ])
    .await?;
    let laptop = Computer::start([]).await?;
    let source = studio.new_thread().await?;
    let uploaded = b"fence posts: cedar, 8ft".to_vec();
    studio
        .chat_with(
            &source,
            ASKED,
            vec![ProductInboundAttachment {
                mime_type: "text/plain".to_string(),
                filename: Some("fence.txt".to_string()),
                data_base64: base64::engine::general_purpose::STANDARD.encode(&uploaded),
                path: None,
            }],
        )
        .await?;
    let odd = tempdir()?;
    let folder = odd.path().join("we\"ird \\ dir");
    std::fs::create_dir_all(&folder)?;
    let named = folder.join("plan.md");
    std::fs::write(&named, b"# plan")?;
    let named = named.display().to_string();
    studio
        .chat(
            &source,
            &format!("and this [Attached file \"plan.md\" is saved at: {named}]"),
        )
        .await?;

    let mut pages = Vec::new();
    let arrived = carry_logged(&studio, &laptop, &source, &mut pages).await?;
    let rows = laptop.rows(&arrived.thread_id).await?;
    studio.runtime.shutdown().await?;
    laptop.runtime.shutdown().await?;

    // The header travels once, on the first part.
    assert!(
        pages.len() >= 3,
        "rows, then one part per file: {}",
        pages.len()
    );
    assert!(pages[0].header.is_some());
    assert!(pages[1..].iter().all(|p| p.header.is_none()));
    // Every file part names its whole file's SHA-256, which the laptop
    // checked before any row named the landed file.
    let files: Vec<_> = pages.iter().filter_map(|p| p.file.as_ref()).collect();
    assert!(!files.is_empty());
    assert!(
        files
            .iter()
            .all(|f| f.sha256.as_ref().is_some_and(|h| h.len() == 64)),
        "{files:?}"
    );
    let users: Vec<&Value> = rows.iter().filter(|r| r["kind"] == "user").collect();
    assert_eq!(users.len(), 2, "{rows:?}");
    for row in &users {
        assert!(
            row["attachments"].as_array().is_none_or(|a| a.is_empty()),
            "no upload reference the laptop cannot serve: {row}"
        );
    }
    let saved = |row: &Value| -> HarnessResult<String> {
        let text = row["content"].as_str().unwrap_or_default();
        let (_, rest) = text.split_once(" is saved at: ").ok_or("names a file")?;
        let (path, _) = rest.split_once(']').ok_or("reference closes")?;
        Ok(path.to_string())
    };
    let upload = saved(users[0])?;
    assert!(
        users[0]["content"]
            .as_str()
            .unwrap_or_default()
            .contains(ASKED)
    );
    assert_eq!(std::fs::read(&upload)?, uploaded, "{upload}");
    // Landed under its own name: the extension the chip and CLI engines
    // go by stays.
    assert!(upload.ends_with("-fence.txt"), "{upload}");
    let plan = saved(users[1])?;
    assert_ne!(plan, named, "the path is the laptop's own");
    assert_eq!(std::fs::read(&plan)?, b"# plan");
    assert!(plan.ends_with("-plan.md"), "{plan}");
    // Landed files go under the real home's attachments folder (the
    // surface reads `$HOME`): take this test's own away again.
    for landed in [&upload, &plan] {
        if let Some(folder) = std::path::Path::new(landed).parent()
            && folder.exists()
        {
            std::fs::remove_dir_all(folder)?;
        }
    }
    Ok(())
}

/// A send that stopped half way holds the thread on the source (a send to
/// it is refused with `thread_moving`) until the carrier says it stopped;
/// sent again after a new turn on the source, it ends exactly as a clean
/// first send of the thread as it is now: the same rows in the same order,
/// and the first message on the target is given the whole conversation,
/// the new turn included.
#[tokio::test(flavor = "multi_thread")]
async fn a_send_cut_short_and_sent_again_ends_as_a_clean_send() -> HarnessResult<()> {
    const LATER: &str = "and-a-gate-too-3f8";
    let studio = Computer::start([
        RebornScriptedReply::text(ANSWERED),
        RebornScriptedReply::text("a gate fits"),
    ])
    .await?;
    let laptop = Computer::start([RebornScriptedReply::text("ok")]).await?;
    let desk = Computer::start([]).await?;
    let source = studio.new_thread().await?;
    studio.chat(&source, ASKED).await?;
    carry_parts(&studio, &laptop, &source, true, &mut Vec::new()).await?;
    let held = SUBMIT_TURN_COMMAND
        .invoke_on(
            &studio.surface()?,
            ProductSubmitTurnRequest {
                client_action_id: Some(uuid::Uuid::new_v4().to_string()),
                thread_id: Some(source.clone()),
                content: Some(LATER.to_string()),
                ..ProductSubmitTurnRequest::default()
            },
            ActivityId::new(),
        )
        .await;
    THREAD_MOVE_EXPORT_COMMAND
        .invoke_on(
            &studio.surface()?,
            ThreadMoveExportRequest {
                thread_id: source.clone(),
                part: THREAD_MOVE_NOT_LANDED_PART,
                to_environment_id: None,
            },
            ActivityId::new(),
        )
        .await?;
    studio.chat(&source, LATER).await?;

    let retried = carry(&studio, &laptop, &source).await?;
    let clean = carry(&studio, &desk, &source).await?;
    let on_laptop = laptop.transcript(&retried.thread_id).await?;
    let on_desk = desk.transcript(&clean.thread_id).await?;
    laptop.chat(&retried.thread_id, "next?").await?;
    let saw_later = laptop.model_saw(LATER);
    let copies = laptop.inbox().await?.rows.len();
    for computer in [studio, laptop, desk] {
        computer.runtime.shutdown().await?;
    }

    match held {
        Err(error) => assert_eq!(error.field.as_deref(), Some("thread_moving"), "{error:?}"),
        Ok(answer) => panic!("a send to a thread on its way was taken: {answer:?}"),
    }
    assert!(!retried.already_here);
    assert_eq!(on_laptop, on_desk);
    assert!(on_laptop.iter().any(|t| t.contains(LATER)), "{on_laptop:?}");
    assert_eq!(
        on_laptop
            .iter()
            .filter(|t| *t == "Continued here from Studio.")
            .count(),
        1,
        "{on_laptop:?}"
    );
    assert!(saw_later, "the handoff is the conversation as it is now");
    assert_eq!(copies, 1, "one thread arrived");
    Ok(())
}

impl Computer {
    /// Agents' calls run without asking (as the owner's own setting does).
    async fn auto_approve(&self) -> HarnessResult<()> {
        let (tenant, _, user) = ids()?;
        self.runtime
            .standalone_auto_approve_settings_for_test()
            .ok_or("no auto-approve settings")?
            .set(ironclaw_approvals::AutoApproveSettingInput {
                updated_by: ironclaw_host_api::scope::Principal::User(user.clone()),
                scope: ironclaw_host_api::resource::ResourceScope {
                    tenant_id: tenant,
                    user_id: user,
                    agent_id: None,
                    project_id: None,
                    mission_id: None,
                    thread_id: None,
                    invocation_id: ironclaw_host_api::ids::InvocationId::new(),
                },
                enabled: true,
            })
            .await
            .map_err(|error| format!("auto-approve write failed: {error}"))?;
        Ok(())
    }

    async fn schedule(&self, body: Value) -> HarnessResult<Value> {
        Ok(ORCHESTRATOR_SCHEDULE_MUTATE_COMMAND
            .invoke_on(
                &self.surface()?,
                serde_json::from_value(body)?,
                ActivityId::new(),
            )
            .await?)
    }

    /// Part 0 of an export, as the answer document (a refusal included).
    async fn export_header(&self, thread: &str) -> HarnessResult<Value> {
        export(self, thread, 0).await
    }

    /// Where the inbox says `thread` continues, if it moved.
    async fn moved_to(&self, thread: &str) -> HarnessResult<Option<(String, String)>> {
        Ok(self
            .inbox()
            .await?
            .rows
            .into_iter()
            .find(|r| r.thread_id == thread)
            .ok_or_else(|| format!("{thread} is not in the inbox"))?
            .moved_to
            .map(|m| (m.environment_id, m.thread_id)))
    }
}

/// A moved thread is closed: the person's send, an agent's send or steer
/// and a second trip are refused with `thread_moved`, and a thread with a
/// schedule posting into it is not sent. Sent there and back (A→B→A), the
/// first copy's `moved_to` chain ends on the live copy back on A.
#[tokio::test(flavor = "multi_thread")]
async fn a_moved_thread_is_closed_and_leads_to_its_live_copy() -> HarnessResult<()> {
    const SENT: &str = "agent-sent-to-moved-5d2";
    let studio = Computer::start([RebornScriptedReply::text(ANSWERED)]).await?;
    let laptop = Computer::named("Laptop", "env-laptop", []).await?;
    let source = studio.new_thread().await?;
    studio.chat(&source, ASKED).await?;

    let created = studio
        .schedule(json!({
            "action": "create",
            "thread_id": source,
            "title": "Daily",
            "prompt": "Check the fence.",
            "schedule": {"type": "interval", "everyMs": 3_600_000},
        }))
        .await?;
    let schedule_id = created["schedule"]["id"]
        .as_str()
        .ok_or_else(|| format!("no schedule id in {created}"))?
        .to_string();
    let scheduled = studio.export_header(&source).await?;
    studio
        .schedule(json!({"action": "update", "schedule_id": schedule_id, "enabled": false}))
        .await?;
    let far = send_thread(&studio, &laptop, &source).await?;

    let typed = SUBMIT_TURN_COMMAND
        .invoke_on(
            &studio.surface()?,
            ProductSubmitTurnRequest {
                client_action_id: Some(uuid::Uuid::new_v4().to_string()),
                thread_id: Some(source.clone()),
                content: Some("still here?".to_string()),
                ..ProductSubmitTurnRequest::default()
            },
            ActivityId::new(),
        )
        .await;
    // A retry of one of its runs is a turn like any other.
    let retried = ironclaw_assistant::RETRY_RUN_COMMAND
        .invoke_on(
            &studio.surface()?,
            ironclaw_product_contracts::inbound_requests::ProductRetryRunRequest {
                client_action_id: Some(uuid::Uuid::new_v4().to_string()),
                thread_id: Some(source.clone()),
                run_id: Some("any-run".to_string()),
            },
            ActivityId::new(),
        )
        .await;
    let again = studio.export_header(&source).await?;

    // An agent in another thread here sends to it, then steers it.
    studio.auto_approve().await?;
    for reply in [
        RebornScriptedReply::tool_call(
            "t3_thread",
            json!({"action": "send", "thread": source, "message": SENT}),
        ),
        RebornScriptedReply::tool_call(
            "t3_thread",
            json!({"action": "send", "thread": source, "message": SENT, "mode": "steer"}),
        ),
        RebornScriptedReply::text("done"),
    ] {
        studio.llm.push_step(reply.into_step());
    }
    let other = studio.new_thread().await?;
    studio.chat(&other, "tell the fence thread").await?;
    let refusals = studio
        .llm
        .captured_requests()
        .iter()
        .flatten()
        .filter(|m| m.content.contains("thread_moved"))
        .count();
    let source_rows = studio.transcript(&source).await?;

    // There and back: the laptop's copy comes home as a new thread.
    let home = send_thread(&laptop, &studio, &far).await?;
    let computers = [&studio, &laptop];
    let (mut environment, mut thread) = ("env-studio".to_string(), source.clone());
    for _ in 0..8 {
        let here = computers
            .iter()
            .find(|c| c.environment == environment)
            .ok_or("an unknown computer")?;
        match here.moved_to(&thread).await? {
            Some(next) => (environment, thread) = next,
            None => break,
        }
    }
    for computer in [studio, laptop] {
        computer.runtime.shutdown().await?;
    }

    assert_eq!(scheduled["error"], "thread_scheduled", "{scheduled}");
    assert!(
        scheduled["message"]
            .as_str()
            .is_some_and(|m| m.contains("Switch it off or delete it first")),
        "{scheduled}"
    );
    match typed {
        Err(error) => assert_eq!(error.field.as_deref(), Some("thread_moved"), "{error:?}"),
        Ok(answer) => panic!("a send to a moved thread was taken: {answer:?}"),
    }
    match retried {
        Err(error) => assert_eq!(error.field.as_deref(), Some("thread_moved"), "{error:?}"),
        Ok(answer) => panic!("a retry on a moved thread was taken: {answer:?}"),
    }
    assert_eq!(again["error"], "thread_moved", "{again}");
    assert!(
        again["message"]
            .as_str()
            .is_some_and(|m| m.contains("continues on Laptop")),
        "{again}"
    );
    assert!(
        refusals >= 2,
        "the agent's send and steer were both refused"
    );
    assert!(
        source_rows.iter().all(|t| !t.contains(SENT)),
        "{source_rows:?}"
    );
    assert_ne!(home, source);
    assert_eq!(
        (environment.as_str(), thread.as_str()),
        ("env-studio", home.as_str()),
        "the first copy leads to the live copy back home"
    );
    Ok(())
}

#[tokio::test]
async fn remote_file_larger_than_inline_budget_reaches_only_its_thread() -> HarnessResult<()> {
    use base64::Engine as _;
    use ironclaw_attachments::transfer::{ATTACHMENT_CHUNK_COMMAND, AttachmentChunk};
    let target = Computer::start([RebornScriptedReply::text("read it")]).await?;
    let thread = target.new_thread().await?;
    let other = target.new_thread().await?;
    let upload_id = uuid::Uuid::new_v4().to_string();
    let surface = target.surface()?;
    let bytes = (0..(11 * 1024 * 1024 + 1))
        .map(|n| (n % 251) as u8)
        .collect::<Vec<_>>();
    use sha2::Digest as _;
    let chunk = |offset: usize, data: &[u8]| AttachmentChunk {
        sha256: hex::encode(sha2::Sha256::digest(data)),
        thread_id: thread.clone(),
        upload_id: upload_id.clone(),
        offset: offset as u64,
        total: bytes.len() as u64,
        data_base64: base64::engine::general_purpose::STANDARD.encode(data),
    };
    let send = |part| ATTACHMENT_CHUNK_COMMAND.invoke_on(&surface, part, ActivityId::new());
    let file = ProductInboundAttachment {
        filename: Some("sample.bin".into()),
        mime_type: "application/octet-stream".into(),
        path: Some(format!("zlo-upload:{upload_id}:{}", bytes.len())),
        ..Default::default()
    };
    let part = ironclaw_attachments::transfer::ATTACHMENT_CHUNK_BYTES;
    let (tenant, agent, _) = ids()?;
    let unrelated = BoundProductSurface::new(
        target.runtime.product_surface()?,
        ProductSurfaceCaller::new(tenant, UserId::new("unrelated")?, Some(agent), None),
    );
    assert!(
        ATTACHMENT_CHUNK_COMMAND
            .invoke_on(&unrelated, chunk(0, &bytes[..part]), ActivityId::new())
            .await
            .is_err()
    );
    let mut damaged = chunk(0, &bytes[..part]);
    damaged.sha256 = "a".repeat(64);
    assert!(send(damaged).await.is_err());
    assert!(send(chunk(part, &bytes[part..2 * part])).await.is_err());
    for (i, data) in bytes.chunks(part).enumerate() {
        let ack = send(chunk(i * part, data)).await?;
        assert_eq!(ack.next, (i * part + data.len()) as u64);
        if i == 0 {
            assert!(
                target
                    .chat_with(&thread, "incomplete", vec![file.clone()])
                    .await
                    .is_err()
            );
            assert_eq!(send(chunk(0, data)).await?.next, part as u64);
            assert!(send(chunk(0, &vec![0; part])).await.is_err());
        } else {
            assert_eq!(send(chunk(0, &bytes[..part])).await?.next, ack.next);
        }
    }
    assert!(
        target
            .chat_with(&other, "wrong thread", vec![file.clone()])
            .await
            .is_err()
    );
    assert!(
        target
            .chat_with(&thread, "too many", vec![file.clone(); 11])
            .await
            .is_err()
    );
    target
        .chat_with(&thread, "inspect {{attachment:0}}", vec![file.clone()])
        .await?;
    let transcript = target.transcript(&thread).await?;
    let (_, rest) = transcript[0]
        .split_once(" is saved at: ")
        .ok_or("file missing")?;
    let (path, _) = rest.split_once(']').ok_or("file reference incomplete")?;
    assert!(target.model_saw("sample.bin"));
    assert!(path.ends_with("-sample.bin"));
    assert_eq!(std::fs::read(path)?, bytes);
    use ironclaw_product_contracts::orchestration::{
        ORCHESTRATOR_QUEUE_MUTATE_COMMAND, OrchestratorQueueMutationRequest,
    };
    let queued = ORCHESTRATOR_QUEUE_MUTATE_COMMAND
        .invoke_on(
            &surface,
            OrchestratorQueueMutationRequest {
                thread_id: thread.clone(),
                action: "add".into(),
                text: Some("later {{attachment:0}}".into()),
                attachments: vec![file],
                item_id: None,
                before_id: None,
                mention_roots: vec![],
            },
            ActivityId::new(),
        )
        .await?;
    let json = queued.to_string();
    let (_, rest) = json
        .split_once(" is saved at: ")
        .ok_or("queued file missing")?;
    let (queued_path, _) = rest.split_once(']').ok_or("queued reference incomplete")?;
    assert_ne!(queued_path, path);
    assert_eq!(std::fs::read(queued_path)?, bytes);
    std::fs::remove_file(queued_path)?;
    // The profile uses the real home. Only remove this test's two links.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let landed = std::fs::metadata(path)?;
        let root = std::path::Path::new(path)
            .parent()
            .and_then(std::path::Path::parent)
            .ok_or("missing attachment directory")?;
        for entry in std::fs::read_dir(root.join(".incoming"))? {
            let entry = entry?;
            if let Ok(meta) = entry.metadata()
                && meta.ino() == landed.ino()
                && meta.dev() == landed.dev()
            {
                std::fs::remove_file(entry.path())?;
            }
        }
    }
    std::fs::remove_file(path)?;
    Ok(())
}
