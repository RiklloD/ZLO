//! Unit & surface tests for Mission Control read model, attention join,
//! per-project read/settle/ledger lifecycle, Nova security invariants, and
//! outcome generation.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use ironclaw_host_api::ids::{ActivityId, CapabilityId, TenantId, ThreadId, UserId};
use ironclaw_host_api::turn::TurnRunId;
use ironclaw_orchestrator::cli_approvals::CliApprovalRecord;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::inbox::AwaitingKind;
use ironclaw_orchestrator::model::{ProfileId, ThreadScope, now_ms};
use ironclaw_orchestrator::outcomes::OutcomeRecord;
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_product_contracts::inbound_requests::{
    ProductCreateThreadRequest, ProductSubmitTurnRequest,
};
use ironclaw_product_contracts::inbox::InboxAction;
use ironclaw_product_contracts::mission::*;
use ironclaw_product_contracts::profiles::{ApprovalMode, NOVA_PROFILE_ID, ProfileSettings};
use ironclaw_product_contracts::surface::{
    ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceInvokeResponse, ProductSurfaceQueryPage, ProductSurfaceQueryRequest,
    ProductSurfaceStreamRequest,
};
use ironclaw_turns::{ExternalToolCatalog, InMemoryExternalToolCatalog};
use serde_json::json;

use crate::mission_hints::MissionHintBus;
use crate::orchestration::{MissionGateSources, OrchestratedProductSurface};
use crate::product_surface_inbound::IntoProductInboundCommand;
use crate::reborn_services::{CREATE_THREAD_COMMAND_ID, SUBMIT_TURN_COMMAND_ID, TIMELINE_VIEW};
use ironclaw_product_contracts::surface::ProductSurface;

pub(super) struct FakeInner {
    next_id: AtomicU64,
    /// The thread each action made: one action makes one thread.
    made: std::sync::Mutex<std::collections::HashMap<String, String>>,
}

impl Default for FakeInner {
    fn default() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            made: std::sync::Mutex::default(),
        }
    }
}

#[async_trait]
impl ironclaw_product_contracts::surface::ProductSurfaceDouble for FakeInner {
    async fn invoke(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        // The real services normalize the body before anything else, so what
        // they would refuse (a missing `client_action_id`) is refused here.
        match request.operation_id.as_str() {
            CREATE_THREAD_COMMAND_ID => {
                let body: ProductCreateThreadRequest =
                    serde_json::from_value(request.input).unwrap();
                let action = body.client_action_id.clone().unwrap_or_default();
                body.into_command(caller)?;
                let mut made = self.made.lock().unwrap();
                let id = made.entry(action).or_insert_with(|| {
                    let n = self.next_id.fetch_add(1, Ordering::SeqCst);
                    format!("created-{n}")
                });
                Ok(ProductSurfaceInvokeResponse {
                    output: json!({ "thread": { "thread_id": id } }),
                })
            }
            SUBMIT_TURN_COMMAND_ID => {
                let body: ProductSubmitTurnRequest = serde_json::from_value(request.input).unwrap();
                body.into_command(caller)?;
                Ok(ProductSurfaceInvokeResponse {
                    output: json!({ "accepted": true }),
                })
            }
            _ => Err(ProductSurfaceError::not_found()),
        }
    }

    async fn query(
        &self,
        _caller: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        if request.view_id == TIMELINE_VIEW.id {
            return Ok(ProductSurfaceQueryPage {
                items: vec![json!({
                    "messages": [
                        { "kind": "user", "content": "Cut boot latency" },
                        { "kind": "assistant", "content": "Trimmed startup by 640 ms by deferring unused index scans." }
                    ]
                })],
                next_cursor: None,
            });
        }
        Ok(ProductSurfaceQueryPage {
            items: vec![json!({})],
            next_cursor: None,
        })
    }
}

pub(super) fn caller() -> ProductSurfaceCaller {
    ProductSurfaceCaller::new(
        TenantId::new("t1").unwrap(),
        UserId::new("u1").unwrap(),
        None,
        None,
    )
}

pub(super) fn scope() -> ThreadScope {
    ThreadScope {
        tenant_id: TenantId::new("t1").unwrap(),
        user_id: UserId::new("u1").unwrap(),
        agent_id: None,
        project_id: None,
    }
}

pub(super) async fn setup() -> (
    tempfile::TempDir,
    Arc<libsql::Database>,
    Arc<Engine>,
    Arc<InMemoryExternalToolCatalog>,
    Arc<MissionHintBus>,
    OrchestratedProductSurface,
) {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(
        libsql::Builder::new_local(dir.path().join("mission.db"))
            .build()
            .await
            .unwrap(),
    );
    let rt = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(Arc::clone(&db)).unwrap());
    let engine = Engine::open_libsql(rt, "ironclaw").await.unwrap();
    let catalog = Arc::new(InMemoryExternalToolCatalog::new());
    let hints = Arc::new(MissionHintBus::new());
    let surface =
        OrchestratedProductSurface::new(Arc::new(FakeInner::default()), Arc::clone(&engine), None)
            .with_mission_hints(Arc::clone(&hints))
            .with_mission_gate_sources(MissionGateSources {
                approvals: None,
                auth: None,
                external_tools: Some(Arc::clone(&catalog) as Arc<dyn ExternalToolCatalog>),
                approval_requests: None,
            });
    (dir, db, engine, catalog, hints, surface)
}

pub(super) async fn query_map(surface: &OrchestratedProductSurface) -> MissionMap {
    let page = surface
        // safety: test read via ProductSurface::query
        .query(
            caller(),
            ProductSurfaceQueryRequest {
                view_id: MISSION_MAP_VIEW_ID.to_string(),
                input: json!({}),
                cursor: None,
                limit: None,
            },
        )
        .await
        .unwrap();
    serde_json::from_value(page.items.into_iter().next().unwrap()).unwrap()
}

pub(super) async fn invoke_cmd<Req: serde::Serialize, Resp: serde::de::DeserializeOwned>(
    surface: &OrchestratedProductSurface,
    op: &str,
    req: Req,
) -> Resp {
    let resp = surface
        .invoke(
            caller(),
            ProductSurfaceInvokeRequest {
                operation_id: CapabilityId::new(op).unwrap(),
                input: serde_json::to_value(req).unwrap(),
                activity_id: ActivityId::new(),
            },
        )
        .await
        .unwrap();
    serde_json::from_value(resp.output).unwrap()
}

/// A thread the person starts was "Untitled project" on the overview for as
/// long as its first turn ran: it goes by their first words until a reply
/// lets the title model name it, and later words leave that name alone.
#[tokio::test]
async fn a_thread_goes_by_its_first_words_while_it_works() {
    let (_dir, _db, engine, _catalog, _hints, surface) = setup().await;
    let thread = ThreadId::new("mine").unwrap();
    engine.ensure_thread(&thread, &scope(), None).await.unwrap();
    for words in ["Find the cheapest flat\nin Wiedikon", "and hurry up"] {
        let _: serde_json::Value = invoke_cmd(
            &surface,
            SUBMIT_TURN_COMMAND_ID,
            ProductSubmitTurnRequest {
                client_action_id: Some(words.len().to_string()),
                thread_id: Some(thread.to_string()),
                content: Some(words.into()),
                ..Default::default()
            },
        )
        .await;
    }
    let owner = ProfileOwner::from(&scope());
    let saved = engine.store().inbox_title(&owner, &thread).await.unwrap();
    let saved = saved.expect("a name");
    assert_eq!(saved.title, "Find the cheapest flat");
    assert_eq!(saved.replies, None, "the first reply still names it");

    // A side chat goes by its own first words, not by what it was handed.
    let side = ThreadId::new("side").unwrap();
    engine.ensure_thread(&side, &scope(), None).await.unwrap();
    let handed = "Context handoff (fork). Source thread: \"mine\" (mine).\n\n[user]\nFind\n\n\
                  [End of context handoff]\n\n---\n\nWhich one has a balcony?";
    super::inbox::name_from_first_words(&engine, &scope(), &side, handed)
        .await
        .unwrap();
    let saved = engine.store().inbox_title(&owner, &side).await.unwrap();
    assert_eq!(saved.expect("a name").title, "Which one has a balcony?");

    // An automation's thread goes by the automation, not by its marker.
    let run = ThreadId::new("run").unwrap();
    engine.ensure_thread(&run, &scope(), None).await.unwrap();
    let sent = "[Scheduled: Evening watering]\n\nCheck the beds.";
    super::inbox::name_from_first_words(&engine, &scope(), &run, sent)
        .await
        .unwrap();
    let saved = engine.store().inbox_title(&owner, &run).await.unwrap();
    assert_eq!(saved.expect("a name").title, "Evening watering");
}

/// One approval waiting on the thread it is asked for.
struct OnePending(crate::approval_interaction::PendingApprovalInteractionView);

#[async_trait::async_trait]
impl crate::approval_interaction::ApprovalInteractionService for OnePending {
    async fn list_pending(
        &self,
        request: crate::approval_interaction::ListPendingApprovalsRequest,
    ) -> Result<
        crate::approval_interaction::ListPendingApprovalsResponse,
        crate::ProductSurfaceFailure,
    > {
        assert_eq!(request.scope.thread_id, self.0.scope.thread_id);
        Ok(crate::approval_interaction::ListPendingApprovalsResponse {
            approvals: vec![self.0.clone()],
        })
    }

    async fn resolve(
        &self,
        _: crate::approval_interaction::ResolveApprovalInteractionRequest,
    ) -> Result<
        crate::approval_interaction::ResolveApprovalInteractionResponse,
        crate::ProductSurfaceFailure,
    > {
        unreachable!("the overview only reads")
    }
}

/// An approval of ZLO's own agent said "Approval required" on the overview,
/// with nothing about what would run: it says the command, as a CLI's does.
#[tokio::test]
async fn mission_attention_says_what_a_native_approval_lets_through() {
    use ironclaw_host_api::action::Action;
    use ironclaw_host_api::approval::ApprovalRequest;
    use ironclaw_host_api::ids::{ApprovalRequestId, CorrelationId, InvocationId};
    use ironclaw_host_api::resource::ResourceEstimate;
    use ironclaw_host_api::scope::Principal;

    let (_dir, _db, engine, _catalog, _hints, surface) = setup().await;
    let caller = caller();
    let thread = ThreadId::new("native-1").unwrap();
    engine.ensure_thread(&thread, &scope(), None).await.unwrap();
    let (run_id, id) = (TurnRunId::new(), ApprovalRequestId::new());
    let turn_scope = ironclaw_host_api::turn::TurnScope::new_with_owner(
        caller.tenant_id.clone(),
        caller.agent_id.clone(),
        caller.project_id.clone(),
        thread.clone(),
        Some(caller.user_id.clone()),
    );
    let actor = ironclaw_host_api::turn::TurnActor::new(caller.user_id.clone());
    let asked =
        crate::approval_interaction::ApprovalInteractionScope::from_turn(&turn_scope, &actor);
    let shell = CapabilityId::new("builtin.shell").unwrap();
    let requests = Arc::new(ironclaw_approvals::in_memory_backed_approval_request_store());
    let mut resource_scope = asked.to_resource_scope();
    resource_scope.invocation_id = InvocationId::new();
    ironclaw_approvals::ApprovalRequestStorePort::save_pending(
        requests.as_ref(),
        resource_scope,
        ApprovalRequest {
            id,
            correlation_id: CorrelationId::new(),
            requested_by: Principal::User(caller.user_id.clone()),
            action: Box::new(Action::Dispatch {
                capability: shell.clone(),
                estimated_resources: ResourceEstimate::default(),
            }),
            invocation_fingerprint: None,
            reason: "approval required for Dispatch of builtin.shell\n\nCommand:\nrm -rf ./old"
                .into(),
            reusable_scope: None,
        },
    )
    .await
    .unwrap();
    let pending = crate::approval_interaction::PendingApprovalInteractionView {
        scope: asked,
        run_id,
        gate_ref: crate::approval_interaction::approval_gate_ref(id).unwrap(),
        approval_request_id: id,
        summary: "Approval required".into(),
        action: crate::approval_interaction::ApprovalInteractionActionView::Dispatch {
            capability_id: shell,
        },
    };
    let surface = surface.with_mission_gate_sources(MissionGateSources {
        approvals: Some(Arc::new(OnePending(pending))),
        approval_requests: Some(requests),
        ..MissionGateSources::default()
    });
    engine
        .store()
        .set_awaiting(
            &thread,
            Some(&run_id.to_string()),
            AwaitingKind::Approval,
            now_ms(),
        )
        .await
        .unwrap();

    let map = query_map(&surface).await;
    let [item] = map.attention.as_slice() else {
        panic!("one approval waits: {:?}", map.attention);
    };
    assert_eq!(item.question, "Run rm -rf ./old");
    let ask = item.approval.as_ref().expect("what it asks");
    assert_eq!(ask.question, "Run this command?");
    assert_eq!(ask.exactly.as_deref(), Some("rm -rf ./old"));
}

/// A sign-in whose link has run out, for one run.
struct RunOut(TurnRunId);

#[async_trait::async_trait]
impl crate::AuthInteractionService for RunOut {
    async fn list_pending(
        &self,
        _: crate::ListPendingAuthInteractionsRequest,
    ) -> Result<crate::ListPendingAuthInteractionsResponse, crate::ProductSurfaceFailure> {
        Ok(crate::ListPendingAuthInteractionsResponse {
            auth_interactions: Vec::new(),
        })
    }

    async fn awaited_provider(
        &self,
        _: crate::ListPendingAuthInteractionsRequest,
        run_id: TurnRunId,
    ) -> Result<Option<ironclaw_auth::AuthProviderId>, crate::ProductSurfaceFailure> {
        let provider = ironclaw_auth::AuthProviderId::new("notion").unwrap();
        Ok((run_id == self.0).then_some(provider))
    }

    async fn resolve(
        &self,
        _: crate::ResolveAuthInteractionRequest,
    ) -> Result<crate::ResolveAuthInteractionResponse, crate::ProductSurfaceFailure> {
        unreachable!("the overview only reads")
    }
}

/// The link of a sign-in holds for ten minutes, the person comes back in the
/// morning: "It needs you to sign in" did not say to what.
#[tokio::test]
async fn a_sign_in_that_waited_overnight_still_says_to_what() {
    let (_dir, _db, engine, _catalog, _hints, surface) = setup().await;
    let run_id = TurnRunId::new();
    let surface = surface.with_mission_gate_sources(MissionGateSources {
        auth: Some(Arc::new(RunOut(run_id))),
        ..MissionGateSources::default()
    });
    let mut asked = Vec::new();
    for (name, run) in [("known", run_id), ("unknown", TurnRunId::new())] {
        let thread = ThreadId::new(name).unwrap();
        engine.ensure_thread(&thread, &scope(), None).await.unwrap();
        let store = engine.store();
        store
            .set_awaiting(&thread, Some(&run.to_string()), AwaitingKind::Auth, 1)
            .await
            .unwrap();
        let map = query_map(&surface).await;
        let item = map.attention.iter().find(|a| a.thread_id == name).unwrap();
        assert_eq!(item.choices[0].id, "open_sign_in");
        asked.push(item.question.clone());
    }
    assert_eq!(asked, ["Sign in to Notion", "It needs you to sign in"]);
}

#[tokio::test]
async fn mission_attention_joins_native_questions_and_cli_approvals_with_safety_rules() {
    let (_dir, _db, engine, catalog, _hints, surface) = setup().await;
    let store = engine.store();
    let owner = ProfileOwner::from(&scope());
    let now = now_ms();

    let pid = ProfileId::new("zlo").unwrap();
    store
        .create_profile(
            &owner,
            &pid,
            &ProfileSettings {
                display_name: "ZLO".into(),
                ..ProfileSettings::default()
            },
        )
        .await
        .unwrap();

    // Register a root project thread and attach a parked native `ask_user` with why + recommended.
    let root = ThreadId::new("proj-1").unwrap();
    engine.ensure_thread(&root, &scope(), None).await.unwrap();
    store.set_thread_profile(&root, &pid).await.unwrap();

    let run_id = TurnRunId::new();
    let spec = crate::native_questions::ask_user_spec().unwrap();
    catalog.register(run_id, vec![spec]).await.unwrap();
    catalog
        .record_pending_call(
            run_id,
            ironclaw_turns::PendingExternalCall::new(
                "call-q1",
                "ask_user",
                json!({
                    "questions": [{
                        "question": "Keep WAL synchronous=NORMAL?",
                        "why": "Cuts boot write stall by 120 ms.",
                        "recommended": "Keep NORMAL",
                        "options": [
                            { "label": "Keep NORMAL" },
                            { "label": "Use FULL" }
                        ]
                    }]
                }),
            ),
        )
        .await
        .unwrap();
    store
        .set_awaiting(
            &root,
            Some(&run_id.to_string()),
            AwaitingKind::Question,
            now,
        )
        .await
        .unwrap();

    // Also add an open CLI approval on the same project.
    store
        .cli_approval_opened(&CliApprovalRecord {
            gate_ref: "cli-ap-1".into(),
            thread_id: root.clone(),
            run_id: "r-cli".into(),
            tool_name: "Bash".into(),
            body: Some("git push origin main".into()),
            requested_at: now + 10,
            decision: None,
            reason: None,
            decided_at: None,
        })
        .await
        .unwrap();

    let map = query_map(&surface).await;
    assert_eq!(map.attention.len(), 2);

    let q = map
        .attention
        .iter()
        .find(|a| a.kind == AttentionKind::Question)
        .unwrap();
    assert_eq!(q.question, "Keep WAL synchronous=NORMAL?");
    assert_eq!(q.why.as_deref(), Some("Cuts boot write stall by 120 ms."));
    // One field, and `ask_user` takes other answers unless told not to: the
    // map says it can be answered in words from the overview.
    assert_eq!(q.question_field_id.as_deref(), Some("q1"));
    assert!(q.question_open);
    assert!(
        q.choices
            .iter()
            .any(|c| c.label == "Keep NORMAL" && c.recommended)
    );
    assert!(
        q.choices
            .iter()
            .any(|c| c.label == "Use FULL" && !c.recommended)
    );

    let ap = map
        .attention
        .iter()
        .find(|a| a.kind == AttentionKind::CliApproval)
        .unwrap();
    assert!(!ap.question_open, "an approval takes no other answer");
    // Approvals NEVER preselect any choice.
    assert!(ap.choices.iter().all(|c| !c.recommended));
    assert_eq!(ap.tool_name.as_deref(), Some("Bash"));
    assert_eq!(ap.question, "Run git push origin main");
    let ask = ap.approval.as_ref().expect("what it asks");
    assert_eq!(ask.question, "Run this command?");
    assert_eq!(ask.exactly.as_deref(), Some("git push origin main"));

    // Marking attention seen persists `seen_at`.
    let _: MissionAck = invoke_cmd(
        &surface,
        MISSION_MARK_ATTENTION_COMMAND_ID,
        MissionAttentionMarkRequest {
            kind: AttentionKind::Question,
            source_ref: "call-q1".into(),
            action: AttentionMarkAction::Seen,
        },
    )
    .await;
    let map2 = query_map(&surface).await;
    let q2 = map2
        .attention
        .iter()
        .find(|a| a.source_ref == "call-q1")
        .unwrap();
    assert!(q2.seen_at.is_some());

    // `mission.present` strips `nova_suggestion` on approvals, keeps it on questions.
    let sub = surface
        .stream_events(
            caller(),
            ProductSurfaceStreamRequest {
                stream_id: Some(MISSION_EVENTS_STREAM_ID.into()),
                after_cursor: None,
            },
        )
        .await
        .unwrap()
        .subscription
        .unwrap();

    let _: MissionAck = invoke_cmd(
        &surface,
        MISSION_PRESENT_COMMAND_ID,
        MissionPresentDirective {
            action: MissionPresentAction::SurfaceDecision,
            profile_id: Some("zlo".into()),
            thread_id: Some("proj-1".into()),
            attention_ref: Some("cli-ap-1".into()),
            nova_suggestion: Some("allow".into()),
            pending_start: None,
            message: None,
            place: None,
            file: None,
            settings: None,
        },
    )
    .await;

    let frame = tokio::time::timeout(std::time::Duration::from_secs(2), sub.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let event: MissionHintEvent = serde_json::from_value(frame.events[0].clone()).unwrap();
    assert_eq!(event.kind, MissionHintKind::Present);
    assert_eq!(event.present.unwrap().nova_suggestion, None);
}

#[tokio::test]
async fn a_nova_start_waits_for_the_persons_word_then_runs_at_the_profiles_access() {
    let (_dir, _db, engine, _catalog, _hints, surface) = setup().await;
    let store = engine.store();
    let owner = ProfileOwner::from(&scope());

    let pid = ProfileId::new("prod").unwrap();
    store
        .create_profile(
            &owner,
            &pid,
            &ProfileSettings {
                display_name: "Prod".into(),
                approval_mode: Some(ApprovalMode::FullAccess),
                ..ProfileSettings::default()
            },
        )
        .await
        .unwrap();

    // Unconfirmed Nova start must NOT launch and must request confirmation.
    let unconfirmed: MissionStartResponse = invoke_cmd(
        &surface,
        MISSION_START_COMMAND_ID,
        MissionStartRequest {
            work: MissionWork::Code,
            profile_id: "prod".into(),
            prompt: "Deploy hotfix".into(),
            goal: Some("Deploy hotfix".into()),
            origin: MissionOrigin::Nova,
            confirmed: false,
            effort: None,
            own_worktree: None,
            client_action_id: None,
            attachments: Vec::new(),
        },
    )
    .await;
    assert!(unconfirmed.needs_confirmation);
    assert!(unconfirmed.thread_id.is_none());

    // Confirmed, it runs like a project the person starts: at the profile's own mode.
    let confirmed: MissionStartResponse = invoke_cmd(
        &surface,
        MISSION_START_COMMAND_ID,
        MissionStartRequest {
            work: MissionWork::Code,
            profile_id: "prod".into(),
            prompt: "Deploy hotfix".into(),
            goal: Some("Deploy hotfix".into()),
            origin: MissionOrigin::Nova,
            confirmed: true,
            effort: None,
            own_worktree: None,
            client_action_id: None,
            attachments: Vec::new(),
        },
    )
    .await;
    assert!(!confirmed.needs_confirmation);
    let tid = ThreadId::new(confirmed.thread_id.unwrap()).unwrap();
    assert!(
        store.thread_full_access(&tid).await,
        "the person confirmed it: the profile's own access mode applies"
    );

    // Sent again because its answer got lost, a start is the same start; the
    // same words under another id are a project of their own.
    let start = |id: &str| MissionStartRequest {
        work: MissionWork::Code,
        profile_id: "prod".into(),
        prompt: "Deploy hotfix".into(),
        client_action_id: Some(id.into()),
        ..MissionStartRequest::default()
    };
    let mut made = Vec::new();
    for id in ["held-1", "held-1", "held-2"] {
        let started: MissionStartResponse =
            invoke_cmd(&surface, MISSION_START_COMMAND_ID, start(id)).await;
        made.push(started.thread_id.unwrap());
    }
    assert_eq!(made[0], made[1]);
    assert_ne!(made[0], made[2]);

    // Ensure Nova profile & persistent thread stay hidden from map profile seats.
    let nova: MissionNovaThreadResponse =
        invoke_cmd(&surface, MISSION_NOVA_THREAD_COMMAND_ID, json!({})).await;
    assert_eq!(nova.profile_id, NOVA_PROFILE_ID);
    let map = query_map(&surface).await;
    assert_eq!(map.nova_thread_id.as_deref(), Some(nova.thread_id.as_str()));
    assert!(!map.profiles.iter().any(|p| p.profile_id == NOVA_PROFILE_ID));
}

#[tokio::test]
async fn per_project_read_settle_undo_and_ledger_search() {
    let (_dir, _db, engine, _catalog, _hints, surface) = setup().await;
    let store = engine.store();
    let owner = ProfileOwner::from(&scope());
    let now = now_ms();

    let pid = ProfileId::new("zlo").unwrap();
    store
        .create_profile(
            &owner,
            &pid,
            &ProfileSettings {
                display_name: "ZLO".into(),
                ..ProfileSettings::default()
            },
        )
        .await
        .unwrap();

    for (id, text) in [
        ("p-a", "Cut startup latency by 640 ms."),
        ("p-b", "Fixed tailnet reconnection race."),
        ("p-c", "Measured latency, then went on elsewhere."),
    ] {
        let tid = ThreadId::new(id).unwrap();
        engine.ensure_thread(&tid, &scope(), None).await.unwrap();
        store.set_thread_profile(&tid, &pid).await.unwrap();
        store
            .record_outcome(&OutcomeRecord {
                thread_id: tid.clone(),
                run_id: "r1".into(),
                text: text.into(),
                source: OutcomeSource::TaskModel,
                created_at: now,
                made: None,
                changed: None,
                next: Vec::new(),
            })
            .await
            .unwrap();
        // Settle p-a directly for ledger check; p-c is settled here because
        // it goes on on another computer, whose history has it.
        if id == "p-c" {
            let to = ironclaw_product_contracts::inbox::InboxMovedTo {
                environment_id: "studio".into(),
                label: "Studio".into(),
                thread_id: "p-c".into(),
                moved_at: now,
            };
            store.mark_moved(&tid, &to).await.unwrap();
        }
        if id != "p-b" {
            store
                .inbox_mark(&owner, &tid, InboxAction::Settle, None, now + 5_000)
                .await
                .unwrap();
        }
    }

    // Mark p-b read: only p-b is visited.
    let _: MissionAck = invoke_cmd(
        &surface,
        MISSION_MARK_READ_COMMAND_ID,
        MissionMarkReadRequest {
            thread_id: "p-b".into(),
        },
    )
    .await;

    let map = query_map(&surface).await;
    let zlo = map.profiles.iter().find(|p| p.profile_id == "zlo").unwrap();
    assert_eq!(zlo.settled_count, 1);
    assert_eq!(zlo.recent_settled_notches.len(), 1);
    assert_eq!(zlo.projects.len(), 1);
    assert_eq!(zlo.projects[0].project_id, "p-b");
    assert_eq!(zlo.projects[0].state, MapProjectState::CompleteRead);

    // Search settled ledger for "latency".
    let page = surface
        // safety: test read via ProductSurface::query
        .query(
            caller(),
            ProductSurfaceQueryRequest {
                view_id: MISSION_LEDGER_VIEW_ID.to_string(),
                input: serde_json::to_value(MissionLedgerRequest {
                    profile_id: Some("zlo".into()),
                    query: Some("latency".into()),
                    cursor: None,
                    limit: Some(10),
                })
                .unwrap(),
                cursor: None,
                limit: None,
            },
        )
        .await
        .unwrap();
    let ledger: MissionLedgerPage = serde_json::from_value(page.items[0].clone()).unwrap();
    assert_eq!(ledger.total_count, 1);
    assert_eq!(ledger.rows[0].thread_id, "p-a");

    // Undo settle brings p-a back onto the map!
    let _: MissionAck = invoke_cmd(
        &surface,
        MISSION_SETTLE_COMMAND_ID,
        MissionSettleRequest {
            thread_ids: vec!["p-a".into()],
            settle: false,
        },
    )
    .await;
    let map_after = query_map(&surface).await;
    let zlo_after = map_after
        .profiles
        .iter()
        .find(|p| p.profile_id == "zlo")
        .unwrap();
    assert_eq!(zlo_after.settled_count, 0);
    assert_eq!(zlo_after.projects.len(), 2);
}

#[tokio::test]
async fn subagent_three_levels_down_bubbles_to_root_and_names_lineage() {
    let (_dir, db, engine, _catalog, _hints, surface) = setup().await;
    let store = engine.store();
    let owner = ProfileOwner::from(&scope());
    let now = now_ms();

    let pid = ProfileId::new("zlo").unwrap();
    store
        .create_profile(
            &owner,
            &pid,
            &ProfileSettings {
                display_name: "ZLO".into(),
                ..ProfileSettings::default()
            },
        )
        .await
        .unwrap();

    let root = ThreadId::new("proj-deep").unwrap();
    let task_tid = ThreadId::new("task-1").unwrap();
    let sub_tid = ThreadId::new("sub-2").unwrap();
    for tid in [&root, &task_tid, &sub_tid] {
        engine.ensure_thread(tid, &scope(), None).await.unwrap();
        store.set_thread_profile(tid, &pid).await.unwrap();
    }
    store
        .inbox_set_title(
            &owner,
            &root,
            &ironclaw_orchestrator::inbox::SavedTitle {
                title: "Perf overhaul".into(),
                replies: Some(1),
            },
            None,
            now,
        )
        .await
        .unwrap();

    // Insert depth-1 task and depth-2 subagent rows directly into `orch_tasks`.
    db.connect()
        .unwrap()
        // safety: single test-fixture INSERT statement
        .execute(
            "INSERT INTO orch_tasks (id, parent_thread, child_thread, root_thread, depth, title, role, runtime_id, prompt, status, created_at) \
             VALUES ('k1', 'proj-deep', 'task-1', 'proj-deep', 1, 'Profile SQLite', 'worker', 'ironclaw', 'p', 'running', ?1), \
                    ('k2', 'task-1', 'sub-2', 'proj-deep', 2, 'Inspect WAL lock', 'worker', 'ironclaw', 'p', 'running', ?1), \
                    ('k3', 'proj-deep', NULL, 'proj-deep', 1, 'Write summary', 'worker', 'ironclaw', 'p', 'waiting', ?1)",
            [libsql::Value::Integer(now)],
        )
        .await
        .unwrap();

    // Subagent at depth 2 opens a CLI approval gate.
    store
        .cli_approval_opened(&CliApprovalRecord {
            gate_ref: "sub-gate-1".into(),
            thread_id: sub_tid.clone(),
            run_id: "r-sub".into(),
            tool_name: "Bash".into(),
            body: Some("sqlite3 --version".into()),
            requested_at: now,
            decision: None,
            reason: None,
            decided_at: None,
        })
        .await
        .unwrap();

    let map = query_map(&surface).await;
    let item = map
        .attention
        .iter()
        .find(|a| a.source_ref == "sub-gate-1")
        .expect("subagent gate surfaced on overview");
    assert_eq!(item.root_thread_id, "proj-deep");
    assert_eq!(item.project_title, "Perf overhaul");
    assert_eq!(item.task_title.as_deref(), Some("Profile SQLite"));
    assert_eq!(item.subagent_title.as_deref(), Some("Inspect WAL lock"));
    assert!(item.blocks >= 1, "waiting sibling task counted in blocks");

    let zlo = map.profiles.iter().find(|p| p.profile_id == "zlo").unwrap();
    let proj = zlo
        .projects
        .iter()
        .find(|p| p.project_id == "proj-deep")
        .unwrap();
    assert_eq!(proj.live_subagents, 1);
    assert_eq!(proj.total_subagents, 1);
    let task = proj.tasks.iter().find(|t| t.thread_id == "task-1").unwrap();
    assert_eq!(task.live_subagents, 1);
}

#[tokio::test]
async fn private_to_nova_profile_blocks_read_answer_for_nova() {
    let (_dir, _db, engine, _catalog, _hints, surface) = setup().await;
    let store = engine.store();
    let owner = ProfileOwner::from(&scope());

    let pid = ProfileId::new("finance").unwrap();
    store
        .create_profile(
            &owner,
            &pid,
            &ProfileSettings {
                display_name: "Finance".into(),
                private_to_nova: true,
                ..ProfileSettings::default()
            },
        )
        .await
        .unwrap();

    let tid = ThreadId::new("fin-1").unwrap();
    engine.ensure_thread(&tid, &scope(), None).await.unwrap();
    store.set_thread_profile(&tid, &pid).await.unwrap();

    // Direct user read succeeds.
    let direct: MissionReadAnswerResponse = invoke_cmd(
        &surface,
        MISSION_READ_ANSWER_COMMAND_ID,
        json!({ "thread_id": "fin-1", "for_nova": false }),
    )
    .await;
    assert_eq!(direct.profile_id, "finance");
    assert!(direct.answer.is_some());

    // Nova read on a private profile is rejected.
    let nova_err = surface
        .invoke(
            caller(),
            ProductSurfaceInvokeRequest {
                operation_id: CapabilityId::new(MISSION_READ_ANSWER_COMMAND_ID).unwrap(),
                input: json!({ "thread_id": "fin-1", "for_nova": true }),
                activity_id: ActivityId::new(),
            },
        )
        .await;
    assert!(
        nova_err.is_err(),
        "private_to_nova must block Nova read_answer"
    );
}

/// Regression: "Missing field (client_action_id) (HTTP 400)" on the first
/// word to Nova, and on every project started from the map.
#[tokio::test]
async fn threads_and_turns_the_server_starts_itself_carry_an_action_id() {
    let (_dir, _db, engine, _catalog, _hints, surface) = setup().await;
    engine
        .store()
        .create_profile(
            &ProfileOwner::from(&scope()),
            &ProfileId::new("prod").unwrap(),
            &ProfileSettings {
                display_name: "Prod".into(),
                ..ProfileSettings::default()
            },
        )
        .await
        .unwrap();
    let start = serde_json::to_value(MissionStartRequest {
        work: MissionWork::Code,
        profile_id: "prod".into(),
        prompt: "Deploy hotfix".into(),
        goal: None,
        origin: MissionOrigin::Person,
        confirmed: true,
        effort: None,
        own_worktree: None,
        client_action_id: None,
        attachments: Vec::new(),
    })
    .unwrap();
    for (operation, input) in [
        (MISSION_NOVA_THREAD_COMMAND_ID, json!({})),
        (MISSION_START_COMMAND_ID, start),
    ] {
        let refused = surface
            .invoke(
                caller(),
                ProductSurfaceInvokeRequest {
                    operation_id: CapabilityId::new(operation).unwrap(),
                    input,
                    activity_id: ActivityId::new(),
                },
            )
            .await
            .err();
        assert_eq!(refused, None, "{operation} was refused");
    }
}

/// What a linked computer or an outside agent delegated here is the project;
/// the session thread it came through is none, however often one connects.
#[tokio::test]
async fn work_delegated_through_a_hidden_parent_is_its_own_project() {
    let (_dir, db, engine, _catalog, _hints, surface) = setup().await;
    let now = now_ms();
    let outside = "outside-agent-00000000000000000000000000000000-s1";
    for id in [
        outside,
        "peer-link-dev1",
        "peer-link-idle",
        "look",
        "deeper",
    ] {
        let id = ThreadId::new(id).unwrap();
        engine.ensure_thread(&id, &scope(), None).await.unwrap();
    }
    db.connect()
        .unwrap()
        // safety: single test-fixture INSERT statement
        .execute(
            "INSERT INTO orch_tasks (id, parent_thread, child_thread, root_thread, depth, title, role, runtime_id, prompt, status, created_at) \
             VALUES ('h1', 'peer-link-dev1', 'look', 'peer-link-dev1', 1, 'From laptop: look', 'worker', 'ironclaw', 'p', 'running', ?1), \
                    ('h2', 'look', 'deeper', 'peer-link-dev1', 2, 'Read the logs', 'worker', 'ironclaw', 'p', 'running', ?1)",
            [libsql::Value::Integer(now)],
        )
        .await
        .unwrap();

    let map = query_map(&surface).await;
    let projects: Vec<_> = map
        .profiles
        .iter()
        .flat_map(|p| p.projects.iter().chain(&p.parked_projects))
        .collect();
    let titles: Vec<&str> = projects.iter().map(|p| p.title.as_str()).collect();
    assert_eq!(titles, ["From laptop: look"]);
    let tasks: Vec<&str> = projects[0].tasks.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(tasks, ["Read the logs"]);
}
