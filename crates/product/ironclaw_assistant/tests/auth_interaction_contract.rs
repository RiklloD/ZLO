// arch-exempt: large_file, cross-surface auth interaction contract suite, plan #5905

#![deny(clippy::let_underscore_must_use)]
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{Duration, Utc};
use ironclaw_assistant::{
    AuthGateRecord, AuthInteractionChallengeView, AuthInteractionDecision,
    AuthInteractionReadModel, AuthInteractionRejectionKind, AuthInteractionScope,
    AuthInteractionService, DefaultAuthInteractionService, ListPendingAuthInteractionsRequest,
    ProductSurfaceFailure, ResolveAuthInteractionRequest, ResolveAuthInteractionResponse,
};
use ironclaw_auth::{
    AuthChallenge, AuthContinuationRef, AuthFlowId, AuthFlowKind, AuthFlowManager, AuthFlowRecord,
    AuthFlowStatus, AuthGateRef, AuthProductError, AuthProductScope, AuthSurface,
    CredentialAccountId, CredentialAccountLabel, CredentialAccountProjection,
    CredentialAccountStatus, CredentialAccountUpdateBinding, CredentialOwnership,
    CredentialSelectionInput, ManualTokenCompletionInput, NewAuthFlow, OAuthAuthorizationUrl,
    OAuthCallbackClaimRequest, OAuthCallbackFailureInput, OAuthCallbackInput, Timestamp,
    TurnRunRef,
};
use ironclaw_filesystem::{InMemoryBackend, ScopedFilesystem};
use ironclaw_host_api::turn::{
    AcceptedMessageRef, EventCursor, IdempotencyKey, RunProfileId, RunProfileVersion, TurnActor,
    TurnGateRef, TurnId, TurnRunId, TurnScope, TurnStatus,
};
use ironclaw_host_api::{
    ids::{AgentId, ExtensionId, InvocationId, ProjectId, TenantId, ThreadId, UserId},
    mount::{MountGrant, MountPermissions, MountView},
    path::{MountAlias, VirtualPath},
    resource::ResourceScope,
};
use ironclaw_notifications::{
    LifecycleRef, ListNotificationsRequest, NotificationAction, NotificationId,
    NotificationInboxStore, NotificationInboxStorePort, NotificationInitialState, NotificationKind,
    NotificationRecipient, NotificationSeverity, NotificationSource, PublishNotificationRequest,
};
use ironclaw_turns::{
    CancelRunRequest, CancelRunResponse, GateResumeDisposition, GetRunStateRequest,
    ResumeTurnPrecondition, ResumeTurnRequest, ResumeTurnResponse, SubmitTurnRequest,
    SubmitTurnResponse, TurnCoordinator, TurnError, TurnRunState,
};

#[derive(Default)]
struct FakeAuthReadModel {
    gates: Mutex<Vec<AuthGateRecord>>,
}

impl FakeAuthReadModel {
    fn with_gates(gates: Vec<AuthGateRecord>) -> Self {
        Self {
            gates: Mutex::new(gates),
        }
    }
}

#[async_trait]
impl AuthInteractionReadModel for FakeAuthReadModel {
    async fn auth_gates(
        &self,
        _scope: &AuthInteractionScope,
    ) -> Result<Vec<AuthGateRecord>, ProductSurfaceFailure> {
        Ok(self.gates.lock().expect("lock").clone())
    }

    async fn auth_gate(
        &self,
        _scope: &AuthInteractionScope,
        run_id_hint: Option<TurnRunId>,
        gate_ref: &TurnGateRef,
    ) -> Result<Option<AuthGateRecord>, ProductSurfaceFailure> {
        Ok(self
            .gates
            .lock()
            .expect("lock")
            .iter()
            .find(|gate| {
                gate.gate_ref() == gate_ref
                    && run_id_hint.is_none_or(|run_id| gate.run_id() == run_id)
            })
            .cloned())
    }
}

struct RecordingFlowManager {
    flow: Mutex<Option<AuthFlowRecord>>,
    cancellations: Mutex<Vec<AuthFlowId>>,
}

impl RecordingFlowManager {
    fn new(flow: AuthFlowRecord) -> Self {
        Self {
            flow: Mutex::new(Some(flow)),
            cancellations: Mutex::new(Vec::new()),
        }
    }

    fn cancellations(&self) -> Vec<AuthFlowId> {
        self.cancellations.lock().expect("lock").clone()
    }
}

#[async_trait]
impl AuthFlowManager for RecordingFlowManager {
    async fn create_flow(&self, _request: NewAuthFlow) -> Result<AuthFlowRecord, AuthProductError> {
        Err(AuthProductError::BackendUnavailable)
    }

    async fn get_flow(
        &self,
        scope: &AuthProductScope,
        flow_id: AuthFlowId,
    ) -> Result<Option<AuthFlowRecord>, AuthProductError> {
        let flow = self.flow.lock().expect("lock").clone();
        let Some(flow) = flow else {
            return Ok(None);
        };
        if flow.id != flow_id {
            return Ok(None);
        }
        if &flow.scope != scope {
            return Err(AuthProductError::CrossScopeDenied);
        }
        Ok(Some(flow))
    }

    async fn claim_oauth_callback(
        &self,
        _scope: &AuthProductScope,
        _request: OAuthCallbackClaimRequest,
    ) -> Result<AuthFlowRecord, AuthProductError> {
        Err(AuthProductError::BackendUnavailable)
    }

    async fn complete_oauth_callback(
        &self,
        _scope: &AuthProductScope,
        _input: OAuthCallbackInput,
    ) -> Result<AuthFlowRecord, AuthProductError> {
        Err(AuthProductError::BackendUnavailable)
    }

    async fn complete_credential_selection(
        &self,
        scope: &AuthProductScope,
        input: CredentialSelectionInput,
    ) -> Result<AuthFlowRecord, AuthProductError> {
        let mut flow = self.flow.lock().expect("lock");
        let Some(record) = flow.as_mut() else {
            return Err(AuthProductError::UnknownOrExpiredFlow);
        };
        if record.id != input.flow_id {
            return Err(AuthProductError::UnknownOrExpiredFlow);
        }
        if &record.scope != scope {
            return Err(AuthProductError::CrossScopeDenied);
        }
        let Some(AuthChallenge::AccountSelectionRequired { accounts, .. }) = &record.challenge
        else {
            return Err(AuthProductError::AccountSelectionRequired);
        };
        if !accounts
            .iter()
            .any(|account| account.id == input.credential_account_id)
        {
            return Err(AuthProductError::CredentialMissing);
        }
        record.status = AuthFlowStatus::Completed;
        record.credential_account_id = Some(input.credential_account_id);
        record.updated_at = Utc::now();
        Ok(record.clone())
    }

    async fn complete_manual_token(
        &self,
        _scope: &AuthProductScope,
        _input: ManualTokenCompletionInput,
    ) -> Result<AuthFlowRecord, AuthProductError> {
        Err(AuthProductError::BackendUnavailable)
    }

    async fn cancel_manual_token(
        &self,
        _scope: &AuthProductScope,
        _interaction_id: ironclaw_auth::AuthInteractionId,
    ) -> Result<Option<AuthFlowRecord>, AuthProductError> {
        Err(AuthProductError::BackendUnavailable)
    }

    async fn fail_oauth_callback(
        &self,
        _scope: &AuthProductScope,
        _input: OAuthCallbackFailureInput,
    ) -> Result<AuthFlowRecord, AuthProductError> {
        Err(AuthProductError::BackendUnavailable)
    }

    async fn cancel_flow(
        &self,
        scope: &AuthProductScope,
        flow_id: AuthFlowId,
    ) -> Result<AuthFlowRecord, AuthProductError> {
        let mut flow = self.flow.lock().expect("lock");
        let Some(record) = flow.as_mut() else {
            return Err(AuthProductError::UnknownOrExpiredFlow);
        };
        if record.id != flow_id {
            return Err(AuthProductError::UnknownOrExpiredFlow);
        }
        if &record.scope != scope {
            return Err(AuthProductError::CrossScopeDenied);
        }
        record.status = AuthFlowStatus::Canceled;
        record.updated_at = Utc::now();
        self.cancellations.lock().expect("lock").push(flow_id);
        Ok(record.clone())
    }

    async fn mark_continuation_dispatched(
        &self,
        scope: &AuthProductScope,
        flow_id: AuthFlowId,
        emitted_at: Timestamp,
    ) -> Result<AuthFlowRecord, AuthProductError> {
        let mut flow = self.flow.lock().expect("lock");
        let Some(record) = flow.as_mut() else {
            return Err(AuthProductError::UnknownOrExpiredFlow);
        };
        if record.id != flow_id {
            return Err(AuthProductError::UnknownOrExpiredFlow);
        }
        if &record.scope != scope {
            return Err(AuthProductError::CrossScopeDenied);
        }
        if record.continuation_emitted_at.is_some() {
            return Ok(record.clone());
        }
        record.continuation_emitted_at = Some(emitted_at);
        record.updated_at = emitted_at;
        Ok(record.clone())
    }

    async fn fail_completed_continuation(
        &self,
        _scope: &AuthProductScope,
        _flow_id: AuthFlowId,
        _error: ironclaw_auth::AuthErrorCode,
    ) -> Result<AuthFlowRecord, AuthProductError> {
        unreachable!("auth interaction contract tests do not fail completed continuations")
    }
}

struct RecordingTurnCoordinator {
    actor: TurnActor,
    status: Mutex<TurnStatus>,
    gate_ref: Mutex<Option<TurnGateRef>>,
    resumes: Mutex<Vec<ResumeTurnRequest>>,
    cancellations: Mutex<Vec<CancelRunRequest>>,
    get_run_state_error: Mutex<Option<TurnError>>,
    resume_error: Mutex<Option<TurnError>>,
    /// Idempotency cache: maps (run_id, idempotency_key) → cached ResumeTurnResponse.
    /// A second resume_turn call with the same key returns the cached response
    /// before any precondition or status check, mirroring real TurnCoordinator behaviour.
    resume_cache: Mutex<HashMap<(TurnRunId, IdempotencyKey), ResumeTurnResponse>>,
}

impl RecordingTurnCoordinator {
    fn blocked_auth(actor: TurnActor, gate_ref: TurnGateRef) -> Self {
        Self {
            actor,
            status: Mutex::new(TurnStatus::BlockedAuth),
            gate_ref: Mutex::new(Some(gate_ref)),
            resumes: Mutex::new(Vec::new()),
            cancellations: Mutex::new(Vec::new()),
            get_run_state_error: Mutex::new(None),
            resume_error: Mutex::new(None),
            resume_cache: Mutex::new(HashMap::new()),
        }
    }

    fn resumes(&self) -> Vec<ResumeTurnRequest> {
        self.resumes.lock().expect("lock").clone()
    }

    fn cancellations(&self) -> Vec<CancelRunRequest> {
        self.cancellations.lock().expect("lock").clone()
    }

    fn set_status(&self, status: TurnStatus) {
        *self.status.lock().expect("lock") = status;
    }

    fn set_get_run_state_error(&self, error: TurnError) {
        *self.get_run_state_error.lock().expect("lock") = Some(error);
    }

    fn set_resume_error(&self, error: TurnError) {
        *self.resume_error.lock().expect("lock") = Some(error);
    }

    /// Pre-seed the idempotency cache so that a replay call with `key` returns
    /// `response` without needing a real first-Deny call in the same test.
    fn seed_resume_cache(
        &self,
        run_id: TurnRunId,
        key: IdempotencyKey,
        response: ResumeTurnResponse,
    ) {
        self.resume_cache
            .lock()
            .expect("lock")
            .insert((run_id, key), response);
    }
}

#[async_trait]
impl TurnCoordinator for RecordingTurnCoordinator {
    async fn prepare_turn(&self, _scope: TurnScope) -> Result<TurnRunId, TurnError> {
        Ok(TurnRunId::new())
    }

    async fn submit_turn(
        &self,
        _request: SubmitTurnRequest,
    ) -> Result<SubmitTurnResponse, TurnError> {
        panic!("auth interactions must not submit a turn")
    }

    async fn resume_turn(
        &self,
        request: ResumeTurnRequest,
    ) -> Result<ResumeTurnResponse, TurnError> {
        let run_id = request.run_id;
        let cache_key = (run_id, request.idempotency_key.clone());
        self.resumes.lock().expect("lock").push(request);
        // Idempotency: return cached response for a repeated key before any
        // other check, matching real TurnCoordinator behaviour.
        if let Some(cached) = self
            .resume_cache
            .lock()
            .expect("lock")
            .get(&cache_key)
            .cloned()
        {
            return Ok(cached);
        }
        // Explicit error injection fires for fresh (uncached) keys.
        if let Some(error) = self.resume_error.lock().expect("lock").clone() {
            return Err(error);
        }
        let response = ResumeTurnResponse {
            run_id,
            status: TurnStatus::Queued,
            event_cursor: EventCursor(41),
        };
        self.resume_cache
            .lock()
            .expect("lock")
            .insert(cache_key, response.clone());
        Ok(response)
    }

    async fn retry_turn(
        &self,
        _request: ironclaw_turns::RetryTurnRequest,
    ) -> Result<ironclaw_turns::RetryTurnResponse, TurnError> {
        panic!("auth interactions must not retry a turn")
    }

    async fn cancel_run(&self, request: CancelRunRequest) -> Result<CancelRunResponse, TurnError> {
        let run_id = request.run_id;
        self.cancellations.lock().expect("lock").push(request);
        Ok(CancelRunResponse {
            run_id,
            status: TurnStatus::Cancelled,
            event_cursor: EventCursor(43),
            already_terminal: false,
            actor: None,
        })
    }

    async fn get_run_state(&self, request: GetRunStateRequest) -> Result<TurnRunState, TurnError> {
        if let Some(error) = self.get_run_state_error.lock().expect("lock").clone() {
            return Err(error);
        }
        Ok(TurnRunState {
            scope: request.scope,
            actor: Some(self.actor.clone()),
            turn_id: TurnId::new(),
            run_id: request.run_id,
            status: *self.status.lock().expect("lock"),
            accepted_message_ref: AcceptedMessageRef::new("msg:auth").expect("valid"),
            resolved_run_profile_id: RunProfileId::default_profile(),
            resolved_run_profile_version: RunProfileVersion::new(1),
            output_contract: ironclaw_host_api::output::OutputContract::AssistantMessage,
            allow_steering: true,
            resolved_model_route: None,
            model_usage: None,
            execution_outcome: None,
            received_at: Utc::now(),
            checkpoint_id: None,
            gate_ref: self.gate_ref.lock().expect("lock").clone(),
            blocked_activity_id: None,
            credential_requirements: Vec::new(),
            failure: None,
            event_cursor: EventCursor(47),
            product_context: None,
            resume_disposition: None,
        })
    }
}

#[tokio::test]
async fn list_pending_auth_redacts_setup_message_and_filters_scope() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-setup");
    let flow = auth_flow(
        AuthFlowStatus::AwaitingUser,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        AuthChallenge::SetupRequired {
            provider: provider(),
            message: "RAW_PROMPT_SENTINEL_3094 /tmp/private-auth-path sk-live".to_string(),
        },
    );
    let other = auth_flow(
        AuthFlowStatus::AwaitingUser,
        &turn_scope("bob", "thread-b"),
        &TurnActor::new(UserId::new("bob").unwrap()),
        TurnRunId::new(),
        &make_gate_ref("gate:auth-other"),
        None,
        setup_challenge(),
    );
    let failed = auth_flow(
        AuthFlowStatus::Failed,
        &scope,
        &actor,
        TurnRunId::new(),
        &make_gate_ref("gate:auth-failed"),
        None,
        setup_challenge(),
    );
    let service = service(
        flow.clone(),
        vec![flow, other, failed],
        actor.clone(),
        gate_ref,
    );

    let response = service
        .list_pending(ListPendingAuthInteractionsRequest { scope, actor })
        .await
        .expect("list pending auth");

    assert_eq!(response.auth_interactions.len(), 1);
    let serialized = serde_json::to_string(&response).expect("serialize");
    assert!(!serialized.contains("RAW_PROMPT_SENTINEL_3094"));
    assert!(!serialized.contains("/tmp/private-auth-path"));
    assert!(!serialized.contains("sk-live"));
    assert!(!serialized.contains("gate:auth-failed"));
}

#[tokio::test]
async fn list_pending_auth_projects_challenges_to_minimal_safe_views() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let oauth_gate = make_gate_ref("gate:auth-oauth");
    let manual_gate = make_gate_ref("gate:auth-manual");
    let account_gate = make_gate_ref("gate:auth-account");
    let now = Utc::now();
    let account_id = CredentialAccountId::new();
    let flows = vec![
        auth_flow(
            AuthFlowStatus::AwaitingUser,
            &scope,
            &actor,
            TurnRunId::new(),
            &oauth_gate,
            None,
            AuthChallenge::OAuthUrl {
                authorization_url: OAuthAuthorizationUrl::new(
                    "https://auth.example.test/authorize?state=secret-state&code_challenge=pkce"
                        .to_string(),
                )
                .expect("oauth url"),
                expires_at: now + Duration::minutes(5),
            },
        ),
        auth_flow(
            AuthFlowStatus::AwaitingUser,
            &scope,
            &actor,
            TurnRunId::new(),
            &manual_gate,
            None,
            AuthChallenge::ManualTokenRequired {
                interaction_id: ironclaw_auth::AuthInteractionId::new(),
                provider: provider(),
                label: CredentialAccountLabel::new("private user token label").expect("label"),
                expires_at: now + Duration::minutes(5),
            },
        ),
        auth_flow(
            AuthFlowStatus::AwaitingUser,
            &scope,
            &actor,
            TurnRunId::new(),
            &account_gate,
            None,
            AuthChallenge::AccountSelectionRequired {
                provider: provider(),
                accounts: vec![CredentialAccountProjection {
                    id: account_id,
                    provider: provider(),
                    label: CredentialAccountLabel::new("alice@example.test").expect("label"),
                    status: CredentialAccountStatus::Configured,
                    ownership: CredentialOwnership::UserReusable,
                    owner_extension: Some(ExtensionId::new("private.extension").unwrap()),
                    granted_extensions: vec![ExtensionId::new("granted.extension").unwrap()],
                    scopes: Vec::new(),
                    secret_handle_count: 2,
                }],
            },
        ),
    ];
    let service = service(
        flows[0].clone(),
        flows.clone(),
        actor.clone(),
        oauth_gate.clone(),
    );

    let response = service
        .list_pending(ListPendingAuthInteractionsRequest { scope, actor })
        .await
        .expect("list pending auth");

    assert_eq!(response.auth_interactions.len(), 3);
    assert!(response.auth_interactions.iter().any(|pending| matches!(
        pending.challenge,
        Some(AuthInteractionChallengeView::OAuthRedirectRequired { .. })
    )));
    let account_view = response
        .auth_interactions
        .iter()
        .find_map(|pending| match &pending.challenge {
            Some(AuthInteractionChallengeView::AccountSelectionRequired { accounts, .. }) => {
                Some(accounts)
            }
            _ => None,
        })
        .expect("account choices");
    assert_eq!(account_view.len(), 1);
    assert_eq!(account_view[0].credential_ref, account_id.to_string());
    assert_eq!(account_view[0].status, CredentialAccountStatus::Configured);
    let serialized = serde_json::to_string(&response).expect("serialize");
    assert!(!serialized.contains("secret-state"));
    assert!(!serialized.contains("code_challenge"));
    assert!(!serialized.contains("private user token label"));
    assert!(!serialized.contains("alice@example.test"));
    assert!(!serialized.contains("private.extension"));
    assert!(!serialized.contains("granted.extension"));
    assert!(!serialized.contains("secret_handle_count"));
}

/// A2a · The pending-auth projection must honor `expires_at` (RFC 6819
/// §5.1.5.3). A non-terminal flow whose TTL has already passed — but which no
/// background sweep has transitioned to `Expired` yet — must not read as a live
/// authenticating interaction. Only the still-live flow is listed.
#[tokio::test]
async fn list_pending_auth_omits_flow_past_its_expiry() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let live_gate = make_gate_ref("gate:auth-live");
    let expired_gate = make_gate_ref("gate:auth-expired");
    let now = Utc::now();

    let live = auth_flow(
        AuthFlowStatus::AwaitingUser,
        &scope,
        &actor,
        TurnRunId::new(),
        &live_gate,
        None,
        setup_challenge(),
    );
    // Abandoned popup: still `AwaitingUser` in storage, but past its deadline
    // and never swept. The projection must treat it as not-live.
    let mut expired = auth_flow(
        AuthFlowStatus::AwaitingUser,
        &scope,
        &actor,
        TurnRunId::new(),
        &expired_gate,
        None,
        setup_challenge(),
    );
    expired.expires_at = now - Duration::minutes(1);

    let service = service(
        live.clone(),
        vec![live, expired],
        actor.clone(),
        live_gate.clone(),
    );

    let response = service
        .list_pending(ListPendingAuthInteractionsRequest { scope, actor })
        .await
        .expect("list pending auth");

    assert_eq!(response.auth_interactions.len(), 1);
    assert_eq!(
        response.auth_interactions[0].auth_request_ref.as_str(),
        live_gate.as_str()
    );
}

#[tokio::test]
async fn credential_provided_resumes_completed_auth_gate() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-manual");
    let account_id = CredentialAccountId::new();
    let flow = auth_flow(
        AuthFlowStatus::Completed,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        Some(account_id),
        setup_challenge(),
    );
    let (service, flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());
    let inbox = notification_inbox();
    inbox
        .publish(PublishNotificationRequest {
            id: auth_notification_id(run_id, &gate_ref),
            recipient: NotificationRecipient {
                tenant_id: scope.tenant_id.clone(),
                user_id: actor.user_id.clone(),
            },
            kind: NotificationKind::AuthenticationRequired,
            severity: NotificationSeverity::Warning,
            source: NotificationSource {
                thread_id: Some(scope.thread_id.clone()),
                turn_run_id: Some(run_id),
                lifecycle_ref: Some(
                    LifecycleRef::new(gate_ref.as_str()).expect("auth lifecycle reference"),
                ),
                credential_providers: Vec::new(),
            },
            action: NotificationAction::OpenThread {
                thread_id: scope.thread_id.clone(),
            },
            initial_state: NotificationInitialState::Open,
            occurred_at: Utc::now(),
        })
        .await
        .expect("seed auth notification");
    let service =
        service.with_notification_inbox(Arc::clone(&inbox) as Arc<dyn NotificationInboxStorePort>);

    let response = service
        .resolve(ResolveAuthInteractionRequest {
            scope: scope.clone(),
            actor: actor.clone(),
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::CredentialProvided {
                credential_ref: account_id,
            },
            idempotency_key: IdempotencyKey::new("auth-action-1").unwrap(),
        })
        .await
        .expect("resolve auth");

    assert!(matches!(
        response,
        ResolveAuthInteractionResponse::Resumed(_)
    ));
    assert!(flow_manager.cancellations().is_empty());
    let resumes = coordinator.resumes();
    assert_eq!(resumes.len(), 1);
    assert_eq!(
        resumes[0].precondition,
        ResumeTurnPrecondition::BlockedAuthGate
    );
    let page = inbox
        .list(ListNotificationsRequest {
            recipient: NotificationRecipient {
                tenant_id: scope.tenant_id,
                user_id: actor.user_id,
            },
            limit: 10,
            cursor: None,
            include_archived: false,
        })
        .await
        .expect("list auth notification");
    assert_eq!(page.notifications.len(), 1);
    assert!(
        page.notifications[0].resolved_at.is_some(),
        "verified credential recovery retires the actionable Inbox record"
    );
}

#[tokio::test]
async fn credential_selection_completes_pending_auth_gate_before_resume() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-account-selection");
    let account_id = CredentialAccountId::new();
    let flow = auth_flow(
        AuthFlowStatus::AwaitingUser,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        AuthChallenge::AccountSelectionRequired {
            provider: provider(),
            accounts: vec![CredentialAccountProjection {
                id: account_id,
                provider: provider(),
                label: CredentialAccountLabel::new("alice@example.test").expect("label"),
                status: CredentialAccountStatus::Configured,
                ownership: CredentialOwnership::UserReusable,
                owner_extension: None,
                granted_extensions: vec![],
                scopes: Vec::new(),
                secret_handle_count: 1,
            }],
        },
    );
    let (service, flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());

    let response = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::CredentialProvided {
                credential_ref: account_id,
            },
            idempotency_key: IdempotencyKey::new("auth-action-selection").unwrap(),
        })
        .await
        .expect("credential selection resumes auth");

    assert!(matches!(
        response,
        ResolveAuthInteractionResponse::Resumed(_)
    ));
    assert!(flow_manager.cancellations().is_empty());
    let resumes = coordinator.resumes();
    assert_eq!(resumes.len(), 1);
    assert_eq!(
        resumes[0].precondition,
        ResumeTurnPrecondition::BlockedAuthGate
    );
}

#[tokio::test]
async fn callback_completed_resumes_completed_auth_gate() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-callback");
    let flow = auth_flow(
        AuthFlowStatus::Completed,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        setup_challenge(),
    );
    let callback_ref = flow.id;
    let (service, flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());

    let response = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::CallbackCompleted { callback_ref },
            idempotency_key: IdempotencyKey::new("auth-action-callback").unwrap(),
        })
        .await
        .expect("resolve callback auth");

    assert!(matches!(
        response,
        ResolveAuthInteractionResponse::Resumed(_)
    ));
    assert!(flow_manager.cancellations().is_empty());
    assert_eq!(coordinator.resumes().len(), 1);
}

#[tokio::test]
async fn callback_completed_rejects_mismatched_callback_ref() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-callback-mismatch");
    let flow = auth_flow(
        AuthFlowStatus::Completed,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        setup_challenge(),
    );
    let (service, _flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());

    let error = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::CallbackCompleted {
                callback_ref: AuthFlowId::new(),
            },
            idempotency_key: IdempotencyKey::new("auth-action-callback-wrong").unwrap(),
        })
        .await
        .expect_err("wrong callback ref must be rejected");

    assert!(matches!(
        error,
        ProductSurfaceFailure::AuthInteractionRejected {
            kind: AuthInteractionRejectionKind::InvalidCallbackRef
        }
    ));
    assert!(coordinator.resumes().is_empty());
}

#[tokio::test]
async fn credential_provided_rejects_completed_flow_without_account_id() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-missing-account");
    let flow = auth_flow(
        AuthFlowStatus::Completed,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        setup_challenge(),
    );
    let (service, _flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());

    let error = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::CredentialProvided {
                credential_ref: CredentialAccountId::new(),
            },
            idempotency_key: IdempotencyKey::new("auth-action-missing-account").unwrap(),
        })
        .await
        .expect_err("missing account id must be stale");

    assert!(matches!(
        error,
        ProductSurfaceFailure::AuthInteractionRejected {
            kind: AuthInteractionRejectionKind::StaleAuth
        }
    ));
    assert!(coordinator.resumes().is_empty());
}

#[tokio::test]
async fn deny_on_completed_flow_rejects_with_stale_auth() {
    // Race: OAuth flow completed just as the user clicked Deny.
    // `cancel_auth_flow_if_active` returns Err(StaleAuth) for Completed flows,
    // so `resume_denied_auth` short-circuits before touching the coordinator.
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-deny-completed");
    let flow = auth_flow(
        AuthFlowStatus::Completed,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        setup_challenge(),
    );
    let (service, _flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());

    let error = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::Deny,
            idempotency_key: IdempotencyKey::new("auth-action-deny-completed").unwrap(),
        })
        .await
        .expect_err("deny on completed flow must be stale");

    assert!(
        matches!(
            error,
            ProductSurfaceFailure::AuthInteractionRejected {
                kind: AuthInteractionRejectionKind::StaleAuth
            }
        ),
        "expected StaleAuth, got: {error:?}"
    );
    assert!(coordinator.resumes().is_empty());
    assert!(coordinator.cancellations().is_empty());
}

#[tokio::test]
async fn denied_auth_on_parked_gate_cancels_flow_and_resumes_with_denial_disposition() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-deny");
    let flow = auth_flow(
        AuthFlowStatus::AwaitingUser,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        setup_challenge(),
    );
    let (service, flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());
    let inbox = notification_inbox();
    inbox
        .publish(PublishNotificationRequest {
            id: auth_notification_id(run_id, &gate_ref),
            recipient: NotificationRecipient {
                tenant_id: scope.tenant_id.clone(),
                user_id: actor.user_id.clone(),
            },
            kind: NotificationKind::AuthenticationRequired,
            severity: NotificationSeverity::Warning,
            source: NotificationSource {
                thread_id: Some(scope.thread_id.clone()),
                turn_run_id: Some(run_id),
                lifecycle_ref: Some(
                    LifecycleRef::new(gate_ref.as_str()).expect("auth lifecycle reference"),
                ),
                credential_providers: Vec::new(),
            },
            action: NotificationAction::OpenThread {
                thread_id: scope.thread_id.clone(),
            },
            initial_state: NotificationInitialState::Open,
            occurred_at: Utc::now(),
        })
        .await
        .expect("seed denied auth notification");
    let service =
        service.with_notification_inbox(Arc::clone(&inbox) as Arc<dyn NotificationInboxStorePort>);

    let response = service
        .resolve(ResolveAuthInteractionRequest {
            scope: scope.clone(),
            actor: actor.clone(),
            run_id_hint: Some(run_id),
            gate_ref: gate_ref.clone(),
            decision: AuthInteractionDecision::Deny,
            idempotency_key: IdempotencyKey::new("auth-action-deny").unwrap(),
        })
        .await
        .expect("deny auth on parked gate");

    // Parked deny must resume (not cancel) so the model can surface the denial.
    assert!(matches!(
        response,
        ResolveAuthInteractionResponse::Resumed(_)
    ));
    // The OAuth flow must be cancelled.
    assert_eq!(flow_manager.cancellations().len(), 1);
    // The run must be resumed, NOT cancelled.
    let resumes = coordinator.resumes();
    assert_eq!(resumes.len(), 1);
    assert_eq!(
        resumes[0].precondition,
        ResumeTurnPrecondition::BlockedAuthGate
    );
    assert!(matches!(
        resumes[0].resume_disposition,
        Some(GateResumeDisposition::Denied { feedback: None })
    ));
    assert!(coordinator.cancellations().is_empty());
    let notifications = inbox
        .list(ListNotificationsRequest {
            recipient: NotificationRecipient {
                tenant_id: scope.tenant_id,
                user_id: actor.user_id,
            },
            limit: 10,
            cursor: None,
            include_archived: true,
        })
        .await
        .expect("list denied auth notification");
    assert_eq!(notifications.notifications.len(), 1);
    assert!(
        notifications.notifications[0].resolved_at.is_none(),
        "denial does not prove credential recovery, so the auth action remains available"
    );
}

#[tokio::test]
async fn idempotent_auth_deny_replay_returns_same_resumed_response_as_first_deny() {
    // First Deny (ParkedOnGate + AwaitingUser) produces Resumed(R).
    // A second resolve() with the SAME idempotency key (NotParkedOnGate + Canceled)
    // must return the SAME Resumed(R) via resume_turn idempotency caching — even
    // though the run is no longer parked.
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-idem-deny-replay");
    let flow = auth_flow(
        AuthFlowStatus::AwaitingUser,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        setup_challenge(),
    );
    let (service, flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());

    // ── First call: Deny on a parked gate ─────────────────────────────────────
    let first_response = service
        .resolve(ResolveAuthInteractionRequest {
            scope: scope.clone(),
            actor: actor.clone(),
            run_id_hint: Some(run_id),
            gate_ref: gate_ref.clone(),
            decision: AuthInteractionDecision::Deny,
            idempotency_key: IdempotencyKey::new("idem-auth-deny").unwrap(),
        })
        .await
        .expect("first deny");

    let first_resumed = match &first_response {
        ResolveAuthInteractionResponse::Resumed(r) => r.clone(),
        other => panic!("expected Resumed, got {other:?}"),
    };
    assert_eq!(flow_manager.cancellations().len(), 1);
    assert_eq!(coordinator.resumes().len(), 1);

    // Simulate transition: run moved out of BlockedAuth, flow is now Canceled.
    coordinator.set_status(TurnStatus::Queued);

    // ── Second call: replay with SAME idempotency key ─────────────────────────
    // Use a separate fixture with the gate pre-set to Canceled flow status.
    let canceled_flow = auth_flow(
        AuthFlowStatus::Canceled,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        setup_challenge(),
    );
    let (service2, _flow_manager2, coordinator2) = service_parts(
        canceled_flow.clone(),
        vec![canceled_flow],
        actor.clone(),
        gate_ref.clone(),
    );
    coordinator2.set_status(TurnStatus::Queued);
    // Seed the cache with the first Deny's response.
    coordinator2.seed_resume_cache(
        run_id,
        IdempotencyKey::new("idem-auth-deny").unwrap(),
        ResumeTurnResponse {
            run_id,
            status: TurnStatus::Queued,
            event_cursor: EventCursor(41),
        },
    );

    let second_response = service2
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::Deny,
            idempotency_key: IdempotencyKey::new("idem-auth-deny").unwrap(),
        })
        .await
        .expect("idempotent auth replay must succeed");

    let second_resumed = match &second_response {
        ResolveAuthInteractionResponse::Resumed(r) => r.clone(),
        other => panic!("expected Resumed, got {other:?}"),
    };
    // Must return the SAME full response as the first (same cached result).
    assert_eq!(first_resumed, second_resumed);
    // Replay went through resume_turn (cache hit), not cancel_run.
    assert_eq!(coordinator2.resumes().len(), 1);
    assert_eq!(coordinator2.cancellations().len(), 0);
}

#[tokio::test]
async fn denied_auth_without_flow_record_resumes_parked_auth_run() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-deny-no-flow");
    let flow = auth_flow(
        AuthFlowStatus::AwaitingUser,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        setup_challenge(),
    );
    let (service, flow_manager, coordinator) =
        service_parts(flow, Vec::new(), actor.clone(), gate_ref.clone());

    let response = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::Deny,
            idempotency_key: IdempotencyKey::new("auth-action-deny-no-flow").unwrap(),
        })
        .await
        .expect("deny parked auth without flow record");

    assert!(matches!(
        response,
        ResolveAuthInteractionResponse::Resumed(_)
    ));
    assert!(
        flow_manager.cancellations().is_empty(),
        "no auth flow record should mean there is no flow to cancel"
    );
    assert_eq!(coordinator.cancellations().len(), 0);
    let resumes = coordinator.resumes();
    assert_eq!(resumes.len(), 1);
    assert_eq!(
        resumes[0].precondition,
        ResumeTurnPrecondition::BlockedAuthGate
    );
    assert!(matches!(
        resumes[0].resume_disposition,
        Some(GateResumeDisposition::Denied { feedback: None })
    ));
}

#[tokio::test]
async fn denied_auth_without_flow_record_requires_current_parked_auth_gate() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-deny-no-flow-stale");
    let flow = auth_flow(
        AuthFlowStatus::AwaitingUser,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        setup_challenge(),
    );
    let (service, _flow_manager, coordinator) =
        service_parts(flow, Vec::new(), actor.clone(), gate_ref.clone());
    coordinator.set_status(TurnStatus::Queued);

    let error = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::Deny,
            idempotency_key: IdempotencyKey::new("auth-action-deny-no-flow-stale").unwrap(),
        })
        .await
        .expect_err("missing auth flow must not cancel a non-parked run");

    assert!(matches!(
        error,
        ProductSurfaceFailure::AuthInteractionRejected {
            kind: AuthInteractionRejectionKind::MissingAuth
        }
    ));
    assert!(coordinator.cancellations().is_empty());
    assert!(coordinator.resumes().is_empty());
}

#[tokio::test]
async fn duplicate_completed_auth_resolution_replays_through_turn_coordinator() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-replay-completed");
    let account_id = CredentialAccountId::new();
    let flow = auth_flow(
        AuthFlowStatus::Completed,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        Some(account_id),
        setup_challenge(),
    );
    let (service, _flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());
    coordinator.set_status(TurnStatus::Queued);

    let response = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::CredentialProvided {
                credential_ref: account_id,
            },
            idempotency_key: IdempotencyKey::new("auth-action-replay-completed").unwrap(),
        })
        .await
        .expect("duplicate completed auth resolution replays");

    assert!(matches!(
        response,
        ResolveAuthInteractionResponse::Resumed(_)
    ));
    assert_eq!(coordinator.resumes().len(), 1);
    assert_eq!(coordinator.cancellations().len(), 0);
}

#[tokio::test]
async fn duplicate_denied_auth_on_already_resumed_run_is_idempotent() {
    // Scenario: first Deny already resolved the gate (flow=Canceled) and
    // resumed the run (now Queued/Running).  A duplicate Deny (double-click,
    // lost response, client retry) must NOT cancel the live resumed run.
    // Expected: Resumed replay reflecting cached response, zero cancel_run calls.
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-replay-denied");
    let flow = auth_flow(
        AuthFlowStatus::Canceled,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        setup_challenge(),
    );
    // turn_gate_state will return NotParkedOnGate because the run is no
    // longer BlockedAuth — the first Deny already resumed it.
    let (service, _flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());
    coordinator.set_status(TurnStatus::Queued);
    // Pre-seed the idempotency cache with the response the first Deny produced.
    // This models resume_turn returning the cached result for a repeated key
    // without re-running the precondition check.
    coordinator.seed_resume_cache(
        run_id,
        IdempotencyKey::new("auth-action-replay-denied").unwrap(),
        ResumeTurnResponse {
            run_id,
            status: TurnStatus::Queued,
            event_cursor: EventCursor(41),
        },
    );

    let response = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::Deny,
            idempotency_key: IdempotencyKey::new("auth-action-replay-denied").unwrap(),
        })
        .await
        .expect("duplicate denied auth resolution must be idempotent");

    // Must replay the denial outcome, not cancel the live run.
    assert!(
        matches!(response, ResolveAuthInteractionResponse::Resumed(_)),
        "expected Resumed idempotent replay, got: {response:?}"
    );
    // The critical invariant: no new cancel_run call must have been issued.
    assert_eq!(
        coordinator.cancellations().len(),
        0,
        "duplicate Deny must not cancel the already-resumed run"
    );
    // The cache hit still counts as a resume_turn call — it returns the cached
    // result instead of executing the precondition.
    assert_eq!(
        coordinator.resumes().len(),
        1,
        "replay_denied_auth calls resume_turn once (cache hit)"
    );
}

#[tokio::test]
async fn deny_on_canceled_flow_without_deny_marker_returns_stale_auth() {
    // Scenario: NotParkedOnGate + Deny, flow=Canceled, run is non-terminal,
    // but NO idempotency cache entry — the flow was canceled by some other
    // path (not by our deny).  resume_turn fails precondition → StaleAuth.
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-cancel-other-path");
    let flow = auth_flow(
        AuthFlowStatus::Canceled,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        setup_challenge(),
    );
    // The run is non-terminal (Queued) and there is no cached response for this
    // idempotency key — the flow was canceled by a path other than our Deny.
    let (service, _flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());
    coordinator.set_status(TurnStatus::Queued);
    // Inject the error the real coordinator returns when the precondition fails
    // (run is no longer BlockedAuth — it was resumed by some other path).
    coordinator.set_resume_error(TurnError::InvalidRequest {
        reason: "precondition BlockedAuthGate failed: run is Queued".to_string(),
    });

    let error = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::Deny,
            idempotency_key: IdempotencyKey::new("auth-action-cancel-other-path").unwrap(),
        })
        .await
        .expect_err("deny on other-path-canceled flow must be stale, not Resumed");

    assert!(
        matches!(
            error,
            ProductSurfaceFailure::AuthInteractionRejected {
                kind: AuthInteractionRejectionKind::StaleAuth
            }
        ),
        "expected StaleAuth (no idempotency cache entry), got: {error:?}"
    );
    // Must not issue a cancel_run — the run was not parked by us.
    assert_eq!(
        coordinator.cancellations().len(),
        0,
        "must not call cancel_run when the flow was canceled by another path"
    );
    // resume_turn IS called once (records the call, then returns the injected error).
    assert_eq!(
        coordinator.resumes().len(),
        1,
        "replay_denied_auth calls resume_turn once before precondition rejects"
    );
}

#[tokio::test]
async fn duplicate_denied_auth_on_cancelled_run_with_same_key_returns_resumed() {
    // Scenario: flow=Canceled (first Deny already resolved the gate) but the
    // run ended up Cancelled before our Deny could resume it.  A duplicate
    // Deny with the SAME idempotency key as the first must return the cached
    // Resumed response — no new cancel_run call.
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-replay-denied-terminal");
    let flow = auth_flow(
        AuthFlowStatus::Canceled,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        setup_challenge(),
    );
    let (service, _flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());
    // Run is already in terminal Cancelled state.
    coordinator.set_status(TurnStatus::Cancelled);
    // Seed the cache: the first Deny produced this Resumed response before the
    // run was cancelled.
    coordinator.seed_resume_cache(
        run_id,
        IdempotencyKey::new("auth-action-replay-denied-terminal").unwrap(),
        ResumeTurnResponse {
            run_id,
            status: TurnStatus::Queued,
            event_cursor: EventCursor(41),
        },
    );

    let response = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::Deny,
            idempotency_key: IdempotencyKey::new("auth-action-replay-denied-terminal").unwrap(),
        })
        .await
        .expect("duplicate denied auth with same key must return cached Resumed");

    // The cached response from the first Deny is returned — Resumed, not Canceled.
    assert!(
        matches!(response, ResolveAuthInteractionResponse::Resumed(_)),
        "expected Resumed (cache hit), got: {response:?}"
    );
    assert_eq!(
        coordinator.cancellations().len(),
        0,
        "duplicate Deny must not call cancel_run"
    );
    assert_eq!(
        coordinator.resumes().len(),
        1,
        "replay_denied_auth calls resume_turn once (cache hit)"
    );
}

#[tokio::test]
async fn deny_on_cancelled_run_with_fresh_key_returns_stale_auth() {
    // Scenario: flow=Canceled + run=Cancelled, but using a fresh idempotency
    // key (not the same as the first Deny).  No cache entry → resume_turn
    // fails precondition → StaleAuth.
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-replay-cancelled-fresh-key");
    let flow = auth_flow(
        AuthFlowStatus::Canceled,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        setup_challenge(),
    );
    let (service, _flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());
    coordinator.set_status(TurnStatus::Cancelled);
    // Inject the error the real coordinator returns for a fresh key on a
    // terminal run (precondition BlockedAuthGate fails).
    coordinator.set_resume_error(TurnError::InvalidRequest {
        reason: "precondition BlockedAuthGate failed: run is Cancelled".to_string(),
    });

    let error = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::Deny,
            idempotency_key: IdempotencyKey::new("auth-action-cancelled-fresh-key").unwrap(),
        })
        .await
        .expect_err("fresh key on Cancelled run must return StaleAuth");

    assert!(
        matches!(
            error,
            ProductSurfaceFailure::AuthInteractionRejected {
                kind: AuthInteractionRejectionKind::StaleAuth
            }
        ),
        "expected StaleAuth (fresh key, no cache), got: {error:?}"
    );
    assert_eq!(coordinator.cancellations().len(), 0);
    assert_eq!(
        coordinator.resumes().len(),
        1,
        "replay_denied_auth calls resume_turn once (precondition fails)"
    );
}

#[tokio::test]
async fn credential_resolution_requires_completed_flow() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-stale");
    let account_id = CredentialAccountId::new();
    let flow = auth_flow(
        AuthFlowStatus::AwaitingUser,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        Some(account_id),
        setup_challenge(),
    );
    let (service, _flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());

    let error = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::CredentialProvided {
                credential_ref: account_id,
            },
            idempotency_key: IdempotencyKey::new("auth-action-stale").unwrap(),
        })
        .await
        .expect_err("pending auth must not resume");

    assert!(matches!(
        error,
        ProductSurfaceFailure::AuthInteractionRejected {
            kind: AuthInteractionRejectionKind::StaleAuth
        }
    ));
    assert!(coordinator.resumes().is_empty());
}

#[tokio::test]
async fn cross_scope_auth_gate_is_denied_before_resume() {
    let owner = TurnActor::new(UserId::new("alice").unwrap());
    let owner_scope = turn_scope("alice", "thread-a");
    let caller = TurnActor::new(UserId::new("bob").unwrap());
    let caller_scope = turn_scope("bob", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-cross-scope");
    let account_id = CredentialAccountId::new();
    let flow = auth_flow(
        AuthFlowStatus::Completed,
        &owner_scope,
        &owner,
        run_id,
        &gate_ref,
        Some(account_id),
        setup_challenge(),
    );
    let (service, _flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], caller.clone(), gate_ref.clone());

    let error = service
        .resolve(ResolveAuthInteractionRequest {
            scope: caller_scope,
            actor: caller,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::CredentialProvided {
                credential_ref: account_id,
            },
            idempotency_key: IdempotencyKey::new("auth-action-cross-scope").unwrap(),
        })
        .await
        .expect_err("cross-scope auth must be denied");

    assert!(matches!(
        error,
        ProductSurfaceFailure::AuthInteractionRejected {
            kind: AuthInteractionRejectionKind::CrossScopeDenied
        }
    ));
    assert!(coordinator.resumes().is_empty());
}

#[tokio::test]
async fn auth_resolution_rejects_run_state_actor_mismatch() {
    let caller = TurnActor::new(UserId::new("alice").unwrap());
    let state_actor = TurnActor::new(UserId::new("bob").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-actor-mismatch");
    let account_id = CredentialAccountId::new();
    let flow = auth_flow(
        AuthFlowStatus::Completed,
        &scope,
        &caller,
        run_id,
        &gate_ref,
        Some(account_id),
        setup_challenge(),
    );
    let (service, _flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], state_actor, gate_ref.clone());

    let error = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor: caller,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::CredentialProvided {
                credential_ref: account_id,
            },
            idempotency_key: IdempotencyKey::new("auth-action-actor-mismatch").unwrap(),
        })
        .await
        .expect_err("run-state actor mismatch must be denied");

    assert!(matches!(
        error,
        ProductSurfaceFailure::AuthInteractionRejected {
            kind: AuthInteractionRejectionKind::CrossScopeDenied
        }
    ));
    assert!(coordinator.resumes().is_empty());
    assert!(coordinator.cancellations().is_empty());
}

/// WebUI-path parity test (deliverable 3).
///
/// After a capability round-trips through approval and then hits an auth gate,
/// the `AuthInteractionService` must resume with `BlockedAuthGate` — not
/// `BlockedApproval`. Using the wrong precondition would bypass the
/// executor-level guard and could allow a second re-dispatch loop.
///
/// Harness limitation: `auth_interaction_contract.rs` and
/// `approval_interaction_contract.rs` are separate Rust test binaries and
/// cannot share fakes. This test therefore cannot drive the full
/// approval → auth two-service flow in a single binary. The cross-service
/// loop is validated at the executor tier in
/// `ironclaw_agent_loop::executor::tests::auth_resume_identity::
///  auth_resume_after_approval_carries_resume_token_and_approval_request_id`.
///
/// The strongest assertion available at THIS tier: verify that
/// `AuthInteractionService` always emits `BlockedAuthGate` — regardless of
/// what the run's prior approval state was — and calls the coordinator
/// exactly once with that precondition.
#[tokio::test]
async fn auth_resume_after_approval_uses_blocked_auth_gate_precondition() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-approval-auth");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-after-approval");
    let account_id = CredentialAccountId::new();

    // Simulate the state AFTER approval resolved: the run is now BlockedAuth.
    // `service_parts` wires `RecordingTurnCoordinator::blocked_auth`, which
    // returns `TurnStatus::BlockedAuth` from `get_run_state`.
    let flow = auth_flow(
        AuthFlowStatus::Completed,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        Some(account_id),
        setup_challenge(),
    );
    let (service, flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());

    let response = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::CredentialProvided {
                credential_ref: account_id,
            },
            idempotency_key: IdempotencyKey::new("auth-after-approval-1").unwrap(),
        })
        .await
        .expect("auth resolve after approval");

    // Auth resolution must succeed and resume the run.
    assert!(matches!(
        response,
        ResolveAuthInteractionResponse::Resumed(_)
    ));

    // Coordinator must be called exactly ONCE with BlockedAuthGate.
    // Any other precondition (e.g. BlockedApproval) would bypass the
    // executor guard that breaks the re-approval loop.
    let resumes = coordinator.resumes();
    assert_eq!(resumes.len(), 1, "resume must be called exactly once");
    assert_eq!(
        resumes[0].precondition,
        ResumeTurnPrecondition::BlockedAuthGate,
        "auth resume must use BlockedAuthGate, not BlockedApproval"
    );

    // Auth resolution must not cancel the run.
    assert!(
        coordinator.cancellations().is_empty(),
        "auth resume must not cancel the run"
    );

    // Auth resolution must not touch the flow's cancel path.
    assert!(
        flow_manager.cancellations().is_empty(),
        "auth resume must not cancel the auth flow"
    );
}

#[tokio::test]
async fn denied_auth_on_parked_gate_propagates_get_run_state_error_without_resuming() {
    // Scenario: first Deny already canceled the flow (flow=Canceled, run no
    // longer parked), but when we fetch the run state to replay the outcome
    // the TurnCoordinator returns an error (e.g. backend unavailable).
    // The service must propagate the error and must NOT call resume_turn.
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-deny-get-state-error");
    let flow = auth_flow(
        AuthFlowStatus::Canceled,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        setup_challenge(),
    );
    // Run is NotParkedOnGate (not BlockedAuth) so the replay arm is entered.
    let (service, _flow_manager, coordinator) =
        service_parts(flow.clone(), vec![flow], actor.clone(), gate_ref.clone());
    // Inject a get_run_state error so the coordinator fails when the service
    // tries to fetch current run state for the idempotent replay.
    coordinator.set_get_run_state_error(TurnError::ScopeNotFound);
    // The run status and disposition do not matter — the error fires first.
    coordinator.set_status(TurnStatus::Queued);

    let result = service
        .resolve(ResolveAuthInteractionRequest {
            scope,
            actor,
            run_id_hint: Some(run_id),
            gate_ref,
            decision: AuthInteractionDecision::Deny,
            idempotency_key: IdempotencyKey::new("auth-action-deny-get-state-error").unwrap(),
        })
        .await;

    // Must propagate as an Err — not a spurious Resumed.
    assert!(
        result.is_err(),
        "get_run_state error must propagate as Err, got: {result:?}"
    );
    assert!(
        !matches!(result, Ok(ResolveAuthInteractionResponse::Resumed(_))),
        "get_run_state error must not produce a spurious Resumed"
    );
    // resume_turn must NOT have been called — no live resume should happen.
    assert_eq!(
        coordinator.resumes().len(),
        0,
        "resume_turn must not be called when get_run_state fails"
    );
}

#[test]
fn auth_gate_record_new_rejects_invalid_continuation_run_and_gate() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-a");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-record");
    let valid = auth_flow(
        AuthFlowStatus::AwaitingUser,
        &scope,
        &actor,
        run_id,
        &gate_ref,
        None,
        setup_challenge(),
    );

    let mut wrong_continuation = valid.clone();
    wrong_continuation.continuation = AuthContinuationRef::SetupOnly;
    let error = AuthGateRecord::new(run_id, gate_ref.clone(), wrong_continuation)
        .expect_err("non turn-gate continuation rejected");
    assert!(matches!(
        error,
        ProductSurfaceFailure::AuthInteractionRejected {
            kind: AuthInteractionRejectionKind::UnsupportedResult
        }
    ));

    let error = AuthGateRecord::new(TurnRunId::new(), gate_ref.clone(), valid.clone())
        .expect_err("mismatched run rejected");
    assert!(matches!(
        error,
        ProductSurfaceFailure::AuthInteractionRejected {
            kind: AuthInteractionRejectionKind::StaleAuth
        }
    ));

    let error = AuthGateRecord::new(run_id, make_gate_ref("gate:auth-wrong"), valid)
        .expect_err("mismatched gate rejected");
    assert!(matches!(
        error,
        ProductSurfaceFailure::AuthInteractionRejected {
            kind: AuthInteractionRejectionKind::InvalidGateRef
        }
    ));
}

fn service(
    flow: AuthFlowRecord,
    gates: Vec<AuthFlowRecord>,
    actor: TurnActor,
    gate_ref: TurnGateRef,
) -> DefaultAuthInteractionService {
    service_parts(flow, gates, actor, gate_ref).0
}

fn notification_inbox() -> Arc<NotificationInboxStore<InMemoryBackend>> {
    let mounts = MountView::new(vec![MountGrant::new(
        MountAlias::new("/notifications").expect("notification mount alias"),
        VirtualPath::new("/engine/test/auth-interaction-notifications")
            .expect("notification mount target"),
        MountPermissions::read_write_list_delete(),
    )])
    .expect("notification mount view");
    Arc::new(NotificationInboxStore::new(
        Arc::new(ScopedFilesystem::with_fixed_view(
            Arc::new(InMemoryBackend::new()),
            mounts,
        )),
        ironclaw_notifications::NOTIFICATION_INBOX_MAX_RECORDS,
    ))
}

fn auth_notification_id(run_id: TurnRunId, gate_ref: &TurnGateRef) -> NotificationId {
    let lifecycle_key =
        uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, gate_ref.as_str().as_bytes());
    NotificationId::new(format!("run:{run_id}:authentication:{lifecycle_key}"))
        .expect("auth notification id")
}

fn service_parts(
    flow: AuthFlowRecord,
    gates: Vec<AuthFlowRecord>,
    actor: TurnActor,
    gate_ref: TurnGateRef,
) -> (
    DefaultAuthInteractionService,
    Arc<RecordingFlowManager>,
    Arc<RecordingTurnCoordinator>,
) {
    let read_model = Arc::new(FakeAuthReadModel::with_gates(
        gates
            .into_iter()
            .map(|flow| {
                let AuthContinuationRef::TurnGateResume { turn_run_ref, .. } = &flow.continuation
                else {
                    panic!("test flow must be turn-gate resume");
                };
                let run_id = uuid::Uuid::parse_str(turn_run_ref.as_str())
                    .map(TurnRunId::from_uuid)
                    .expect("run ref");
                let AuthContinuationRef::TurnGateResume { gate_ref, .. } = &flow.continuation
                else {
                    panic!("test flow must be turn-gate resume");
                };
                AuthGateRecord::new(run_id, TurnGateRef::new(gate_ref.as_str()).unwrap(), flow)
                    .expect("auth gate")
            })
            .collect(),
    ));
    let flow_manager = Arc::new(RecordingFlowManager::new(flow));
    let coordinator = Arc::new(RecordingTurnCoordinator::blocked_auth(actor, gate_ref));
    (
        DefaultAuthInteractionService::new(read_model, flow_manager.clone(), coordinator.clone()),
        flow_manager,
        coordinator,
    )
}

fn auth_flow(
    status: AuthFlowStatus,
    scope: &TurnScope,
    actor: &TurnActor,
    run_id: TurnRunId,
    gate_ref: &TurnGateRef,
    credential_account_id: Option<CredentialAccountId>,
    challenge: AuthChallenge,
) -> AuthFlowRecord {
    let now = Utc::now();
    AuthFlowRecord {
        requested_scopes: Vec::new(),
        id: AuthFlowId::new(),
        scope: auth_scope(scope, actor),
        kind: AuthFlowKind::IntegrationCredential,
        status,
        provider: provider(),
        challenge: Some(challenge),
        continuation: AuthContinuationRef::TurnGateResume {
            turn_run_ref: TurnRunRef::new(run_id.to_string()).unwrap(),
            gate_ref: AuthGateRef::new(gate_ref.as_str()).unwrap(),
        },
        credential_account_id,
        update_binding: Option::<CredentialAccountUpdateBinding>::None,
        opaque_state_hash: None,
        pkce_verifier_hash: None,
        authorization_code_hash: None,
        error: None,
        created_at: now,
        updated_at: now,
        expires_at: now + Duration::minutes(10),
        continuation_emitted_at: None,
        // Single-shot OAuth fixture: no multi-step device-link state.
        step_state: None,
        // Generic auth-interaction contract fixture, not extension-owned.
        requester_extension: None,
    }
}

fn auth_scope(scope: &TurnScope, actor: &TurnActor) -> AuthProductScope {
    let resource = ResourceScope {
        tenant_id: scope.tenant_id.clone(),
        user_id: actor.user_id.clone(),
        agent_id: scope.agent_id.clone(),
        project_id: scope.project_id.clone(),
        mission_id: None,
        thread_id: Some(scope.thread_id.clone()),
        invocation_id: InvocationId::new(),
    };
    AuthProductScope::new(resource, AuthSurface::Web)
}

fn turn_scope(user: &str, thread: &str) -> TurnScope {
    TurnScope::new(
        TenantId::new("tenant-1").unwrap(),
        Some(AgentId::new("agent-1").unwrap()),
        Some(ProjectId::new("project-1").unwrap()),
        ThreadId::new(format!("{thread}-{user}")).unwrap(),
    )
}

fn make_gate_ref(value: &str) -> TurnGateRef {
    TurnGateRef::new(value).unwrap()
}

fn provider() -> ironclaw_auth::AuthProviderId {
    ironclaw_auth::AuthProviderId::new("gmail").unwrap()
}

fn setup_challenge() -> AuthChallenge {
    AuthChallenge::SetupRequired {
        provider: provider(),
        message: "Authenticate to continue".to_string(),
    }
}

// ---------------------------------------------------------------------------
// A message sent to a run parked on a sign-in denies the gate (steering)
// while the prompt renderer may be creating the gate's OAuth flow. Whichever
// lands second, no live sign-in link may outlive the denied gate.
// ---------------------------------------------------------------------------

/// The production read model's gate lookup over a real flow store: the
/// gate's live flow for `(run, gate)` (terminal flows excluded, as in
/// `ProcessGateAuthInteractionReadModel`).
struct FlowSourceAuthReadModel {
    flows: Arc<ironclaw_auth::InMemoryAuthProductServices>,
    reads: std::sync::atomic::AtomicUsize,
    re_park_before_sweep: Mutex<Option<ReParkBeforeSweep>>,
}

impl FlowSourceAuthReadModel {
    fn new(flows: Arc<ironclaw_auth::InMemoryAuthProductServices>) -> Self {
        Self {
            flows,
            reads: std::sync::atomic::AtomicUsize::new(0),
            re_park_before_sweep: Mutex::new(None),
        }
    }
}

/// After the deny's resume returned and before its sweep reads the gate
/// (the second gate read of the resolve), the woken run calls the same
/// capability again and re-parks on the SAME gate ref, and that new
/// suspension's prompt creates a fresh flow.
struct ReParkBeforeSweep {
    coordinator: Arc<ParkedRunCoordinator>,
    flow: NewAuthFlow,
    created: Arc<Mutex<Option<AuthFlowRecord>>>,
}

#[async_trait]
impl AuthInteractionReadModel for FlowSourceAuthReadModel {
    async fn auth_gates(
        &self,
        _scope: &AuthInteractionScope,
    ) -> Result<Vec<AuthGateRecord>, ProductSurfaceFailure> {
        panic!("the race tests resolve a gate; they never list")
    }

    async fn auth_gate(
        &self,
        scope: &AuthInteractionScope,
        run_id_hint: Option<TurnRunId>,
        gate_ref: &TurnGateRef,
    ) -> Result<Option<AuthGateRecord>, ProductSurfaceFailure> {
        use ironclaw_auth::AuthFlowRecordSource as _;
        let run_id = run_id_hint.expect("the steer names its run");
        let read = self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let re_park = if read == 1 {
            self.re_park_before_sweep.lock().expect("lock").take()
        } else {
            None
        };
        if let Some(re_park) = re_park {
            re_park
                .coordinator
                .parked
                .set_status(TurnStatus::BlockedAuth);
            // The new suspension happens strictly after the deny's resume.
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            let created = self
                .flows
                .create_flow(re_park.flow)
                .await
                .expect("the new suspension's prompt creates its flow");
            *re_park.created.lock().expect("lock") = Some(created);
        }
        let flow = self
            .flows
            .flow_for_turn_gate(gate_query(scope, run_id, gate_ref, false))
            .await
            .expect("flow lookup");
        Ok(flow.map(|flow| AuthGateRecord::new(run_id, gate_ref.clone(), flow).expect("gate")))
    }
}

fn gate_query(
    scope: &AuthInteractionScope,
    run_id: TurnRunId,
    gate_ref: &TurnGateRef,
    include_terminal: bool,
) -> ironclaw_auth::TurnGateAuthFlowQuery {
    ironclaw_auth::TurnGateAuthFlowQuery {
        owner: ironclaw_auth::AuthFlowOwnerScope {
            tenant_id: scope.tenant_id.clone(),
            user_id: scope.user_id.clone(),
            agent_id: scope.agent_id.clone(),
            project_id: scope.project_id.clone(),
            thread_id: scope.thread_id.clone(),
        },
        turn_run_ref: TurnRunRef::new(run_id.to_string()).unwrap(),
        gate_ref: AuthGateRef::new(gate_ref.as_str()).unwrap(),
        include_terminal,
    }
}

/// What the OAuth gate driver persists for a blocked turn: a live
/// `OAuthUrl` flow continuing the exact `(run, gate)`.
fn sign_in_flow(
    scope: &TurnScope,
    actor: &TurnActor,
    run_id: TurnRunId,
    gate_ref: &TurnGateRef,
) -> NewAuthFlow {
    NewAuthFlow {
        id: None,
        scope: auth_scope(scope, actor),
        kind: AuthFlowKind::IntegrationCredential,
        provider: provider(),
        requester_extension: None,
        requested_scopes: Vec::new(),
        challenge: AuthChallenge::OAuthUrl {
            authorization_url: OAuthAuthorizationUrl::new(
                "https://accounts.example.test/o/oauth2/auth?state=race",
            )
            .unwrap(),
            expires_at: Utc::now() + Duration::minutes(10),
        },
        continuation: AuthContinuationRef::TurnGateResume {
            turn_run_ref: TurnRunRef::new(run_id.to_string()).unwrap(),
            gate_ref: AuthGateRef::new(gate_ref.as_str()).unwrap(),
        },
        update_binding: None,
        opaque_state_hash: None,
        pkce_verifier_hash: None,
        expires_at: Utc::now() + Duration::minutes(10),
    }
}

async fn gate_flow_status(
    flows: &ironclaw_auth::InMemoryAuthProductServices,
    scope: &TurnScope,
    actor: &TurnActor,
    run_id: TurnRunId,
    gate_ref: &TurnGateRef,
) -> AuthFlowStatus {
    use ironclaw_auth::AuthFlowRecordSource as _;
    flows
        .flow_for_turn_gate(gate_query(
            &AuthInteractionScope::from_turn(scope, actor),
            run_id,
            gate_ref,
            true,
        ))
        .await
        .expect("flow lookup")
        .expect("the gate's flow exists")
        .status
}

/// The run parked on an auth gate; resuming it moves it on. Between the
/// deny's flow lookup and its resume taking effect, the prompt renderer
/// lands a live sign-in flow for the gate (`flow_lands_during_resume`).
struct ParkedRunCoordinator {
    parked: RecordingTurnCoordinator,
    flows: Arc<ironclaw_auth::InMemoryAuthProductServices>,
    flow_lands_during_resume: Mutex<Option<NewAuthFlow>>,
}

#[async_trait]
impl TurnCoordinator for ParkedRunCoordinator {
    async fn prepare_turn(&self, scope: TurnScope) -> Result<TurnRunId, TurnError> {
        self.parked.prepare_turn(scope).await
    }

    async fn submit_turn(
        &self,
        request: SubmitTurnRequest,
    ) -> Result<SubmitTurnResponse, TurnError> {
        self.parked.submit_turn(request).await
    }

    async fn resume_turn(
        &self,
        request: ResumeTurnRequest,
    ) -> Result<ResumeTurnResponse, TurnError> {
        let landing = self.flow_lands_during_resume.lock().expect("lock").take();
        if let Some(flow) = landing {
            self.flows
                .create_flow(flow)
                .await
                .expect("prompt creates its flow");
            // The resume completes strictly after the flow landed.
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let response = self.parked.resume_turn(request).await?;
        self.parked.set_status(TurnStatus::Running);
        Ok(response)
    }

    async fn retry_turn(
        &self,
        request: ironclaw_turns::RetryTurnRequest,
    ) -> Result<ironclaw_turns::RetryTurnResponse, TurnError> {
        self.parked.retry_turn(request).await
    }

    async fn cancel_run(&self, request: CancelRunRequest) -> Result<CancelRunResponse, TurnError> {
        self.parked.cancel_run(request).await
    }

    async fn get_run_state(&self, request: GetRunStateRequest) -> Result<TurnRunState, TurnError> {
        self.parked.get_run_state(request).await
    }
}

/// Ordering 1: the steer's deny finds no flow (the vendor never produced
/// one yet), and the prompt's flow lands before the deny's resume returns.
/// The deny must not leave that late flow live — its link would sign in to
/// a gate that is already dismissed.
#[tokio::test]
async fn deny_without_flow_cancels_a_sign_in_flow_that_lands_during_the_deny() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-race-deny");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-race-deny");
    let flows = Arc::new(ironclaw_auth::InMemoryAuthProductServices::new());
    let coordinator = Arc::new(ParkedRunCoordinator {
        parked: RecordingTurnCoordinator::blocked_auth(actor.clone(), gate_ref.clone()),
        flows: Arc::clone(&flows),
        flow_lands_during_resume: Mutex::new(Some(sign_in_flow(&scope, &actor, run_id, &gate_ref))),
    });
    let service = DefaultAuthInteractionService::new(
        Arc::new(FlowSourceAuthReadModel::new(Arc::clone(&flows))),
        flows.clone() as Arc<dyn AuthFlowManager>,
        coordinator.clone() as Arc<dyn TurnCoordinator>,
    );

    let response = service
        .resolve(ResolveAuthInteractionRequest {
            scope: scope.clone(),
            actor: actor.clone(),
            run_id_hint: Some(run_id),
            gate_ref: gate_ref.clone(),
            decision: AuthInteractionDecision::Deny,
            idempotency_key: IdempotencyKey::new("steer-deny-auth:race-1").unwrap(),
        })
        .await
        .expect("the gate is denied");

    assert!(matches!(
        response,
        ResolveAuthInteractionResponse::Resumed(_)
    ));
    let resumes = coordinator.parked.resumes();
    assert_eq!(resumes.len(), 1, "the parked run resumed once, as denied");
    assert!(matches!(
        resumes[0].resume_disposition,
        Some(GateResumeDisposition::Denied { feedback: None })
    ));
    assert_eq!(
        gate_flow_status(&flows, &scope, &actor, run_id, &gate_ref).await,
        AuthFlowStatus::Canceled,
        "the sign-in flow that landed during the deny must not stay live"
    );
}

/// The same race on the deny path that DOES find a flow: the deny cancels
/// the gate's flow, and before its resume returns a prompt render (seeing
/// the run still parked) creates a replacement flow. That replacement must
/// not stay live once the gate is closed.
#[tokio::test]
async fn deny_with_a_flow_cancels_a_replacement_flow_that_lands_during_the_deny() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-race-deny-existing");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-race-deny-existing");
    let flows = Arc::new(ironclaw_auth::InMemoryAuthProductServices::new());
    let original = flows
        .create_flow(sign_in_flow(&scope, &actor, run_id, &gate_ref))
        .await
        .expect("the gate's sign-in flow");
    let coordinator = Arc::new(ParkedRunCoordinator {
        parked: RecordingTurnCoordinator::blocked_auth(actor.clone(), gate_ref.clone()),
        flows: Arc::clone(&flows),
        flow_lands_during_resume: Mutex::new(Some(sign_in_flow(&scope, &actor, run_id, &gate_ref))),
    });
    let service = DefaultAuthInteractionService::new(
        Arc::new(FlowSourceAuthReadModel::new(Arc::clone(&flows))),
        flows.clone() as Arc<dyn AuthFlowManager>,
        coordinator.clone() as Arc<dyn TurnCoordinator>,
    );

    let response = service
        .resolve(ResolveAuthInteractionRequest {
            scope: scope.clone(),
            actor: actor.clone(),
            run_id_hint: Some(run_id),
            gate_ref: gate_ref.clone(),
            decision: AuthInteractionDecision::Deny,
            idempotency_key: IdempotencyKey::new("steer-deny-auth:race-existing").unwrap(),
        })
        .await
        .expect("the gate is denied");

    assert!(matches!(
        response,
        ResolveAuthInteractionResponse::Resumed(_)
    ));
    let resumes = coordinator.parked.resumes();
    assert_eq!(resumes.len(), 1, "the parked run resumed once, as denied");
    assert!(matches!(
        resumes[0].resume_disposition,
        Some(GateResumeDisposition::Denied { feedback: None })
    ));
    let original_now = flows
        .get_flow(&original.scope, original.id)
        .await
        .expect("flow read")
        .expect("original flow");
    assert_eq!(original_now.status, AuthFlowStatus::Canceled);
    use ironclaw_auth::AuthFlowRecordSource as _;
    let live = flows
        .flow_for_turn_gate(gate_query(
            &AuthInteractionScope::from_turn(&scope, &actor),
            run_id,
            &gate_ref,
            false,
        ))
        .await
        .expect("flow lookup");
    assert!(
        live.is_none(),
        "the replacement flow that landed during the deny must not stay live, got {live:?}"
    );
}

/// The sweep is bound to the suspension being denied. After the deny's
/// resume, the run may call the same capability again and re-park on the
/// SAME gate ref; the flow that new suspension's prompt creates is valid
/// and must survive the original deny's sweep.
#[tokio::test]
async fn deny_sweep_leaves_the_flow_of_a_new_suspension_on_the_same_gate() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-race-re-park");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-race-re-park");
    let flows = Arc::new(ironclaw_auth::InMemoryAuthProductServices::new());
    let original = flows
        .create_flow(sign_in_flow(&scope, &actor, run_id, &gate_ref))
        .await
        .expect("the gate's sign-in flow");
    let coordinator = Arc::new(ParkedRunCoordinator {
        parked: RecordingTurnCoordinator::blocked_auth(actor.clone(), gate_ref.clone()),
        flows: Arc::clone(&flows),
        flow_lands_during_resume: Mutex::new(None),
    });
    let created = Arc::new(Mutex::new(None));
    let read_model = FlowSourceAuthReadModel::new(Arc::clone(&flows));
    *read_model.re_park_before_sweep.lock().expect("lock") = Some(ReParkBeforeSweep {
        coordinator: Arc::clone(&coordinator),
        flow: sign_in_flow(&scope, &actor, run_id, &gate_ref),
        created: Arc::clone(&created),
    });
    let service = DefaultAuthInteractionService::new(
        Arc::new(read_model),
        flows.clone() as Arc<dyn AuthFlowManager>,
        coordinator.clone() as Arc<dyn TurnCoordinator>,
    );

    service
        .resolve(ResolveAuthInteractionRequest {
            scope: scope.clone(),
            actor: actor.clone(),
            run_id_hint: Some(run_id),
            gate_ref: gate_ref.clone(),
            decision: AuthInteractionDecision::Deny,
            idempotency_key: IdempotencyKey::new("steer-deny-auth:race-re-park").unwrap(),
        })
        .await
        .expect("the gate is denied");

    let original_now = flows
        .get_flow(&original.scope, original.id)
        .await
        .expect("flow read")
        .expect("original flow");
    assert_eq!(
        original_now.status,
        AuthFlowStatus::Canceled,
        "the denied suspension's flow is cancelled"
    );
    let new_flow = created
        .lock()
        .expect("lock")
        .clone()
        .expect("the run re-parked and its prompt created a flow");
    let new_flow_now = flows
        .get_flow(&new_flow.scope, new_flow.id)
        .await
        .expect("flow read")
        .expect("new suspension's flow");
    assert_eq!(
        new_flow_now.status,
        AuthFlowStatus::AwaitingUser,
        "the new suspension's sign-in flow must survive the earlier deny's sweep"
    );
}

/// Ordering 2: the steer's deny resumed the run first; the prompt renderer
/// only now creates the gate's flow. The challenge must not be handed out
/// for a gate the run already left, and the stray flow is cancelled.
#[tokio::test]
async fn sign_in_challenge_for_a_gate_the_run_already_left_is_withheld_and_cancelled() {
    let actor = TurnActor::new(UserId::new("alice").unwrap());
    let scope = turn_scope("alice", "thread-race-prompt");
    let run_id = TurnRunId::new();
    let gate_ref = make_gate_ref("gate:auth-race-prompt");
    let flows = Arc::new(ironclaw_auth::InMemoryAuthProductServices::new());
    let coordinator = Arc::new(RecordingTurnCoordinator::blocked_auth(
        actor.clone(),
        gate_ref.clone(),
    ));
    let challenges = ironclaw_assistant::ParkedGateAuthChallenges::new(
        Arc::new(FlowCreatingChallenges {
            flows: Arc::clone(&flows),
            flow: sign_in_flow(&scope, &actor, run_id, &gate_ref),
        }),
        coordinator.clone() as Arc<dyn TurnCoordinator>,
        Some(Arc::new(
            ironclaw_auth::RebornProductAuthServices::from_shared(
                Arc::clone(&flows),
                Arc::new(NoContinuations),
            )
            .with_flow_record_source(flows.clone() as Arc<dyn ironclaw_auth::AuthFlowRecordSource>),
        )),
    );

    // Control: while the run waits on the gate, the link is handed out.
    use ironclaw_auth::product_prompt::AuthChallengeProvider as _;
    let live = challenges
        .challenge_for_gate(&scope, &actor.user_id, run_id, gate_ref.as_str(), &[])
        .await
        .expect("challenge");
    assert!(
        live.and_then(|view| view.authorization_url).is_some(),
        "a parked run's sign-in link is shown"
    );
    assert_eq!(
        gate_flow_status(&flows, &scope, &actor, run_id, &gate_ref).await,
        AuthFlowStatus::AwaitingUser
    );

    // The steer's deny resumed the run; a prompt render racing it now
    // materializes the flow for the gate the run left.
    flows
        .cancel_flow(
            &auth_scope_of(&flows, &scope, &actor, run_id, &gate_ref).await,
            flow_id_of(&flows, &scope, &actor, run_id, &gate_ref).await,
        )
        .await
        .expect("reset the control flow");
    coordinator.set_status(TurnStatus::Running);
    let stale = challenges
        .challenge_for_gate(&scope, &actor.user_id, run_id, gate_ref.as_str(), &[])
        .await
        .expect("challenge");
    assert!(
        stale.is_none(),
        "no sign-in link for a gate the run already left"
    );
    use ironclaw_auth::AuthFlowRecordSource as _;
    let live_flows = flows
        .flow_for_turn_gate(gate_query(
            &AuthInteractionScope::from_turn(&scope, &actor),
            run_id,
            &gate_ref,
            false,
        ))
        .await
        .expect("flow lookup");
    assert!(
        live_flows.is_none(),
        "the flow created for the dismissed gate is cancelled, got {live_flows:?}"
    );
}

async fn gate_flow(
    flows: &ironclaw_auth::InMemoryAuthProductServices,
    scope: &TurnScope,
    actor: &TurnActor,
    run_id: TurnRunId,
    gate_ref: &TurnGateRef,
) -> AuthFlowRecord {
    use ironclaw_auth::AuthFlowRecordSource as _;
    flows
        .flow_for_turn_gate(gate_query(
            &AuthInteractionScope::from_turn(scope, actor),
            run_id,
            gate_ref,
            false,
        ))
        .await
        .expect("flow lookup")
        .expect("a live flow for the gate")
}

async fn auth_scope_of(
    flows: &ironclaw_auth::InMemoryAuthProductServices,
    scope: &TurnScope,
    actor: &TurnActor,
    run_id: TurnRunId,
    gate_ref: &TurnGateRef,
) -> AuthProductScope {
    gate_flow(flows, scope, actor, run_id, gate_ref).await.scope
}

async fn flow_id_of(
    flows: &ironclaw_auth::InMemoryAuthProductServices,
    scope: &TurnScope,
    actor: &TurnActor,
    run_id: TurnRunId,
    gate_ref: &TurnGateRef,
) -> AuthFlowId {
    gate_flow(flows, scope, actor, run_id, gate_ref).await.id
}

/// The prompt renderer's challenge materialization: like the OAuth gate
/// driver, it persists a fresh live flow for the gate and returns its link.
struct FlowCreatingChallenges {
    flows: Arc<ironclaw_auth::InMemoryAuthProductServices>,
    flow: NewAuthFlow,
}

#[async_trait]
impl ironclaw_auth::product_prompt::AuthChallengeProvider for FlowCreatingChallenges {
    async fn challenge_for_gate(
        &self,
        _scope: &TurnScope,
        _owner_user_id: &UserId,
        _run_id: TurnRunId,
        _gate_ref: &str,
        _credential_requirements: &[ironclaw_host_api::decision::RuntimeCredentialAuthRequirement],
    ) -> Result<Option<ironclaw_auth::product_prompt::AuthChallengeView>, AuthProductError> {
        let flow = self.flows.create_flow(self.flow.clone()).await?;
        let Some(AuthChallenge::OAuthUrl {
            authorization_url,
            expires_at,
        }) = flow.challenge
        else {
            panic!("the sign-in flow carries an OAuth link");
        };
        Ok(Some(ironclaw_auth::product_prompt::AuthChallengeView {
            kind: ironclaw_extension_contracts::auth_prompt::AuthPromptChallengeKind::OAuthUrl,
            provider: flow.provider,
            account_label: None,
            authorization_url: Some(authorization_url),
            expires_at: Some(expires_at),
            pairing: None,
            device_link: None,
        }))
    }
}

struct NoContinuations;

#[async_trait]
impl ironclaw_auth::RebornAuthContinuationDispatcher for NoContinuations {
    async fn dispatch_auth_continuation(
        &self,
        _event: ironclaw_auth::AuthContinuationEvent,
    ) -> Result<(), AuthProductError> {
        Ok(())
    }

    async fn dispatch_canceled_auth_continuation(
        &self,
        _event: ironclaw_auth::AuthContinuationEvent,
    ) -> Result<(), AuthProductError> {
        Ok(())
    }
}
