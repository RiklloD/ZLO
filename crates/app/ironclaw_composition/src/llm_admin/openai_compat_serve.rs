//! Reborn host composition for OpenAI-compatible API routes.
//!
//! What is left here after the WS6 OpenAI-compat eviction (2026-08-05) and the
//! Wave 4C run-projection eviction is the half that cannot leave: the **port
//! implementations** that reach runtime services. Every adapter below names
//! `ironclaw_turns` (on `ironclaw_openai_compat`'s armed `BoundaryRule`
//! forbidden list) or `ironclaw_assistant` behavior beyond the three frozen
//! command constants `reborn_transport_product_boundary.rs` lets the route
//! crate name — exactly the shape those gates exist to require: the owner
//! crate declares the port, the host implements it.
//!
//! The **assembly** lives in `ironclaw_openai_compat::mount`, and the
//! **Responses projection** (wait/retrieve over the run's transcript, status,
//! and parked client-tool calls) in `ironclaw_openai_compat::run_projection`,
//! which reads the runtime through [`OpenAiCompatRunReadPort`] implemented
//! here.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use ironclaw_assistant::{
    RebornTimelineRequest, TIMELINE_VIEW, UnboundTurnError, UnboundTurnService,
    UnboundTurnSubmission,
};
use ironclaw_filesystem::RootFilesystem;
use ironclaw_host_api::turn::{TurnRunId, TurnStatus};
use ironclaw_host_api::{
    ids::{AgentId, ProjectId, TenantId, ThreadId},
    path::VirtualPath,
};
use ironclaw_openai_compat::OpenAiCompatRefStore;
use ironclaw_openai_compat::{
    OpenAiChatCompletionProjection, OpenAiChatCompletionProjectionReader,
    OpenAiChatCompletionProjectionRequest, OpenAiCompatActorScope, OpenAiCompatErrorKind,
    OpenAiCompatExternalToolResume, OpenAiCompatExternalToolResumeRequest,
    OpenAiCompatExternalToolSpec, OpenAiCompatExternalToolStore, OpenAiCompatHttpError,
    OpenAiCompatRefStorePort, OpenAiCompatRouteMountPorts, OpenAiCompatRunReadPort,
    OpenAiCompatRunStateView, OpenAiCompatToolCall, OpenAiCompatTurnRunRef,
    OpenAiResponsesThreadProjectionReader, OpenAiUsage,
    openai_compat_external_tool_resume_idempotency_key, openai_compat_route_mount,
    openai_compat_run_turn_scope, product_surface_caller_from_openai_scope,
};
use ironclaw_product_contracts::inbound::ProductInboundAck;
use ironclaw_product_contracts::surface::{BoundProductSurface, ProductSurface};
use ironclaw_threads::{
    FinalizedAssistantMessageByRunRequest, LoadContextMessagesRequest, MessageKind, MessageStatus,
    SessionThreadError, SessionThreadService, ThreadHistoryRequest, ThreadMessageId,
    ThreadMessageRecord, ThreadScope,
};
use ironclaw_turns::{
    ExternalToolCatalog, ExternalToolCatalogError, ExternalToolSpec, GetRunStateRequest,
    ResumeTurnPrecondition, ResumeTurnRequest, TurnCoordinator, TurnError, TurnErrorCategory,
};

use crate::RebornBuildError;
use crate::RebornRuntime;
use ironclaw_host_ingress::ProtectedRouteMount;

#[cfg(test)]
mod tests;

const OPENAI_COMPAT_PROJECTION_POLL_INTERVAL: Duration = Duration::from_millis(100);
const OPENAI_COMPAT_EXTERNAL_TOOL_RESUME_POLL_INTERVAL: Duration = Duration::from_millis(50);
const OPENAI_COMPAT_EXTERNAL_TOOL_RESUME_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn build_openai_compat_route_mount(
    runtime: &RebornRuntime,
    tenant_id: TenantId,
    _default_agent_id: AgentId,
    _default_project_id: Option<ProjectId>,
) -> Result<ProtectedRouteMount, RebornBuildError> {
    let ref_filesystem: Arc<dyn RootFilesystem> = runtime.extension_filesystem.clone();
    let ref_store: Arc<dyn OpenAiCompatRefStorePort> = Arc::new(OpenAiCompatRefStore::with_root(
        ref_filesystem,
        openai_compat_ref_root(&tenant_id)?,
    ));
    let projection_stream = runtime.product_event_stream();
    let product_surface = runtime.product_surface(Some(projection_stream.clone()))?;
    // The prepared-context door shared by structured-output / tool-history
    // chat requests: same thread service and coordinator the runtime's own
    // turn path uses, scoped to the deployment's default agent/project axes
    // with the authenticated caller threaded through as the thread owner.
    let prepared_turn_gateway = Arc::new(OpenAiCompatPreparedTurnGateway {
        service: Arc::new(UnboundTurnService::new(
            runtime.product_thread_service(),
            runtime.product_turn_coordinator(),
            _default_agent_id.clone(),
            _default_project_id.clone(),
        )),
    });
    let chat_projection_reader = Arc::new(OpenAiChatCompletionThreadProjectionReader::new(
        product_surface.clone(),
        Arc::clone(&prepared_turn_gateway),
    ));
    // The external-tool catalog is the run-scoped seam shared with the loop
    // host: the host records parked calls + completes them from submitted
    // outputs; the Responses surface registers specs, submits outputs, and reads
    // parked calls back here.
    let external_tool_catalog = runtime.external_tool_catalog.clone();
    let responses_projection_reader = Arc::new(OpenAiResponsesThreadProjectionReader::new(
        Arc::new(OpenAiCompatRuntimeRunReads {
            thread_service: runtime.product_thread_service(),
            turn_coordinator: Some(runtime.product_turn_coordinator()),
            external_tool_catalog: external_tool_catalog.clone(),
        }),
        projection_stream.clone(),
    ));
    // Composition supplies the ports; the route crate owns the builder order,
    // the projection streamer, and the `/v1/models` catalog (WS6 eviction).
    Ok(openai_compat_route_mount(OpenAiCompatRouteMountPorts {
        product_surface,
        ref_store,
        chat_projection_reader,
        responses_projection_reader,
        external_tool_store: Arc::new(OpenAiCompatRuntimeExternalToolStore {
            catalog: external_tool_catalog,
        }),
        external_tool_resume: Arc::new(OpenAiCompatRuntimeExternalToolResume {
            coordinator: runtime.product_turn_coordinator(),
        }),
        llm_config: crate::product_surface::build_llm_config_service(runtime),
        prepared_turn_port: prepared_turn_gateway,
        // `POST /v1/embeddings`: wired only when `[embeddings]` configured a
        // provider; otherwise the route stays fail-closed (501).
        embeddings: runtime
            .embedding_provider()
            .map(crate::embeddings::openai_compat_embeddings_port),
    }))
}

struct OpenAiChatCompletionThreadProjectionReader {
    product_surface: Arc<dyn ProductSurface>,
    poll_interval: Duration,
    /// Prepared-lane resolver: unbound runs live on stamped-hidden threads the
    /// caller-scoped timeline projection never surfaces, so their outcome is
    /// read from run state + the unbound thread directly.
    prepared_lane: Arc<OpenAiCompatPreparedTurnGateway>,
}

impl OpenAiChatCompletionThreadProjectionReader {
    fn new(
        product_surface: Arc<dyn ProductSurface>,
        prepared_lane: Arc<OpenAiCompatPreparedTurnGateway>,
    ) -> Self {
        Self {
            product_surface,
            poll_interval: OPENAI_COMPAT_PROJECTION_POLL_INTERVAL,
            prepared_lane,
        }
    }
}

#[async_trait]
impl OpenAiChatCompletionProjectionReader for OpenAiChatCompletionThreadProjectionReader {
    async fn read_chat_completion_projection(
        &self,
        request: OpenAiChatCompletionProjectionRequest,
    ) -> Result<OpenAiChatCompletionProjection, OpenAiCompatHttpError> {
        let submitted_run_id = match &request.accepted_ack {
            ProductInboundAck::Accepted {
                submitted_run_id, ..
            } => submitted_run_id.to_string(),
            _ => return Err(OpenAiCompatHttpError::internal()),
        };
        if request.prepared {
            return self
                .prepared_lane
                .wait_for_unbound_completion(&request, self.poll_interval)
                .await;
        }
        loop {
            let surface = BoundProductSurface::new(
                Arc::clone(&self.product_surface),
                product_surface_caller_from_openai_scope(&request.actor_scope),
            );
            let timeline = TIMELINE_VIEW
                .query_on(
                    &surface,
                    RebornTimelineRequest::new(
                        request.projection_read.scope.thread_id.as_str().to_string(),
                    ),
                    None,
                )
                .await?;
            match timeline.messages.into_iter().find(|message| {
                message.turn_run_id.as_deref() == Some(submitted_run_id.as_str())
                    && message.kind == MessageKind::Assistant
                    && message.status == MessageStatus::Finalized
            }) {
                Some(message) => {
                    return Ok(OpenAiChatCompletionProjection::text(
                        message.content.unwrap_or_default(),
                    ));
                }
                None => tokio::time::sleep(self.poll_interval).await,
            }
        }
    }
}

/// Thin adapter over the assistant-owned prepared-turn service: composition
/// owns only the wire-DTO mapping and error translation; accept/submit and
/// terminal read-back behavior live in
/// `ironclaw_assistant::UnboundTurnService`.
struct OpenAiCompatPreparedTurnGateway {
    service: Arc<UnboundTurnService>,
}

impl OpenAiCompatPreparedTurnGateway {
    async fn wait_for_unbound_completion(
        &self,
        request: &OpenAiChatCompletionProjectionRequest,
        poll_interval: Duration,
    ) -> Result<OpenAiChatCompletionProjection, OpenAiCompatHttpError> {
        let ProductInboundAck::Accepted {
            submitted_run_id, ..
        } = &request.accepted_ack
        else {
            return Err(OpenAiCompatHttpError::internal());
        };
        let outcome = self
            .service
            .wait_for_completion(
                request.public_id.as_str(),
                &product_surface_caller_from_openai_scope(&request.actor_scope),
                *submitted_run_id,
                poll_interval,
            )
            .await
            .map_err(map_prepared_turn_error)?;
        let mut projection = OpenAiChatCompletionProjection::text(outcome.text);
        // Run evidence: report the model that actually ran and the
        // provider-reported usage (unbound-turns design §4.3).
        projection.effective_model = outcome.effective_model;
        projection.usage = outcome
            .model_usage
            .map(|usage| OpenAiUsage::from_model_usage(&usage));
        Ok(projection)
    }
}

fn map_prepared_turn_error(error: UnboundTurnError) -> OpenAiCompatHttpError {
    match error {
        UnboundTurnError::InvalidRequest { reason } => {
            OpenAiCompatHttpError::invalid_request(Some(reason))
        }
        UnboundTurnError::Unavailable => service_unavailable(),
        UnboundTurnError::RunFailed { category } => {
            OpenAiCompatHttpError::from_kind(502, false, OpenAiCompatErrorKind::Internal, category)
        }
        UnboundTurnError::RunCancelled => OpenAiCompatHttpError::from_kind(
            409,
            false,
            OpenAiCompatErrorKind::Conflict,
            Some("the run was cancelled".to_string()),
        ),
        UnboundTurnError::Internal { reason } => {
            // Operator diagnostics; the wire stays a bare 500.
            tracing::debug!(%reason, "unbound turn internal error");
            OpenAiCompatHttpError::internal()
        }
    }
}

#[async_trait]
impl ironclaw_openai_compat::OpenAiCompatPreparedTurnPort for OpenAiCompatPreparedTurnGateway {
    async fn accept_and_submit(
        &self,
        request: ironclaw_openai_compat::OpenAiCompatPreparedTurnRequest,
    ) -> Result<ProductInboundAck, OpenAiCompatHttpError> {
        let idempotency_key = format!("openai-chat:{}", request.public_id);
        self.service
            .accept_and_submit(UnboundTurnSubmission {
                caller: product_surface_caller_from_openai_scope(&request.scope),
                public_id: request.public_id,
                system_prompt: request.system_prompt,
                messages: request.messages,
                tools: Vec::new(),
                // The OpenAI-compatible chat lane keeps its normal surface:
                // it is a caller-driven API, not an unattended run.
                require_no_approval: false,
                output: request.output,
                // Unchanged behavior: OpenAI-compat keeps the profile's own ceilings.
                limits: Default::default(),
                requested_model: request.requested_model,
                idempotency_key,
            })
            .await
            .map_err(map_prepared_turn_error)
    }
}

/// [`OpenAiCompatRunReadPort`] over the runtime: transcript reads through the
/// thread service, run state through the turn coordinator, parked client-tool
/// calls through the shared external-tool catalog.
struct OpenAiCompatRuntimeRunReads {
    thread_service: Arc<dyn SessionThreadService>,
    // arch-exempt: optional_arc, production always wires the coordinator; tests drive the projection-event fallback without one, plan #openai-compat-run-reads
    turn_coordinator: Option<Arc<dyn TurnCoordinator>>,
    external_tool_catalog: Arc<dyn ExternalToolCatalog>,
}

#[async_trait]
impl OpenAiCompatRunReadPort for OpenAiCompatRuntimeRunReads {
    async fn run_completed(
        &self,
        scope: ThreadScope,
        thread_id: ThreadId,
        turn_run_id: String,
    ) -> Result<bool, SessionThreadError> {
        Ok(self
            .thread_service
            .finalized_assistant_message_by_run(FinalizedAssistantMessageByRunRequest {
                scope,
                thread_id,
                turn_run_id,
            })
            .await?
            .is_some())
    }

    async fn thread_history(
        &self,
        scope: ThreadScope,
        thread_id: ThreadId,
    ) -> Result<Vec<ThreadMessageRecord>, SessionThreadError> {
        Ok(self
            .thread_service
            .list_thread_history(ThreadHistoryRequest { scope, thread_id })
            .await?
            .messages)
    }

    async fn provider_calls(
        &self,
        scope: ThreadScope,
        thread_id: ThreadId,
        message_ids: Vec<ThreadMessageId>,
    ) -> Result<HashMap<ThreadMessageId, OpenAiCompatToolCall>, SessionThreadError> {
        let context = self
            .thread_service
            .load_context_messages(LoadContextMessagesRequest {
                scope,
                thread_id,
                message_ids,
            })
            .await?;
        Ok(context
            .messages
            .into_iter()
            .filter_map(|message| Some((message.message_id?, message.tool_result_provider_call?)))
            .map(|(message_id, call)| {
                (
                    message_id,
                    OpenAiCompatToolCall {
                        call_id: call.provider_call_id,
                        name: call.provider_tool_name.as_str().to_string(),
                        arguments: call.arguments,
                    },
                )
            })
            .collect())
    }

    async fn pending_external_calls(
        &self,
        turn_run_id: &str,
    ) -> Result<Vec<OpenAiCompatToolCall>, OpenAiCompatHttpError> {
        let run_id = parse_turn_run_id(turn_run_id)?;
        let pending = self
            .external_tool_catalog
            .pending_calls(run_id)
            .await
            .map_err(map_catalog_error)?;
        Ok(pending
            .into_iter()
            .map(|call| OpenAiCompatToolCall {
                call_id: call.call_id().to_string(),
                name: call.name().to_string(),
                arguments: call.arguments().clone(),
            })
            .collect())
    }

    fn tracks_run_state(&self) -> bool {
        self.turn_coordinator.is_some()
    }

    async fn run_state(
        &self,
        actor_scope: &OpenAiCompatActorScope,
        thread_id: ThreadId,
        turn_run_id: &str,
    ) -> Result<Option<OpenAiCompatRunStateView>, OpenAiCompatHttpError> {
        let Some(coordinator) = self.turn_coordinator.as_ref() else {
            return Ok(None);
        };
        let run_id = TurnRunId::parse(turn_run_id).map_err(|error| {
            tracing::debug!(%error, "unparseable response run id");
            OpenAiCompatHttpError::not_found(Some("response_id".to_string()))
        })?;
        match coordinator
            .get_run_state(GetRunStateRequest {
                scope: openai_compat_run_turn_scope(actor_scope, thread_id),
                run_id,
            })
            .await
        {
            Ok(state) => Ok(Some(OpenAiCompatRunStateView {
                blocked_external_tool: state.status == TurnStatus::BlockedExternalTool,
                model_usage: state.model_usage,
            })),
            Err(error) if error.category() == TurnErrorCategory::ScopeNotFound => Ok(None),
            Err(error) => Err(map_resume_turn_error(error)),
        }
    }
}

fn service_unavailable() -> OpenAiCompatHttpError {
    OpenAiCompatHttpError::from_kind(503, true, OpenAiCompatErrorKind::ServiceUnavailable, None)
}

fn parse_turn_run_id(raw: &str) -> Result<TurnRunId, OpenAiCompatHttpError> {
    TurnRunId::parse(raw).map_err(|error| {
        tracing::debug!(%error, "unparseable turn run ref");
        OpenAiCompatHttpError::internal()
    })
}

fn map_catalog_error(error: ExternalToolCatalogError) -> OpenAiCompatHttpError {
    match error {
        ExternalToolCatalogError::InvalidRegistration { .. } => {
            OpenAiCompatHttpError::invalid_request(Some("tools".to_string()))
        }
        ExternalToolCatalogError::CallNotPending => {
            OpenAiCompatHttpError::invalid_request(Some("input.call_id".to_string()))
        }
        ExternalToolCatalogError::OutputAlreadySubmitted => {
            OpenAiCompatHttpError::conflict(Some("input.call_id".to_string()))
        }
        ExternalToolCatalogError::Unavailable => service_unavailable(),
    }
}

fn map_resume_turn_error(error: TurnError) -> OpenAiCompatHttpError {
    match error.category() {
        TurnErrorCategory::ScopeNotFound => {
            OpenAiCompatHttpError::not_found(Some("previous_response_id".to_string()))
        }
        _ => service_unavailable(),
    }
}

/// [`OpenAiCompatExternalToolStore`] backed by the runtime's shared external-tool
/// catalog. Registers the run's client tool specs and stores client-submitted
/// outputs so the loop host can complete a parked call from the catalog.
struct OpenAiCompatRuntimeExternalToolStore {
    catalog: Arc<dyn ExternalToolCatalog>,
}

#[async_trait]
impl OpenAiCompatExternalToolStore for OpenAiCompatRuntimeExternalToolStore {
    async fn register_tools(
        &self,
        run_ref: OpenAiCompatTurnRunRef,
        specs: Vec<OpenAiCompatExternalToolSpec>,
    ) -> Result<(), OpenAiCompatHttpError> {
        let run_id = parse_turn_run_id(run_ref.as_str())?;
        let engine_specs = specs
            .into_iter()
            .map(|spec| {
                ExternalToolSpec::new(spec.name, spec.description, spec.parameters_schema)
                    .map_err(|_| OpenAiCompatHttpError::invalid_request(Some("tools".to_string())))
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.catalog
            .register(run_id, engine_specs)
            .await
            .map_err(map_catalog_error)
    }

    async fn submit_tool_output(
        &self,
        run_ref: OpenAiCompatTurnRunRef,
        call_id: String,
        output: serde_json::Value,
    ) -> Result<(), OpenAiCompatHttpError> {
        let run_id = parse_turn_run_id(run_ref.as_str())?;
        // `CallNotPending` / `OutputAlreadySubmitted` map the same as on any
        // other catalog call.
        self.catalog
            .submit_output_for_pending_call(run_id, call_id, output)
            .await
            .map_err(map_catalog_error)
    }
}

/// [`OpenAiCompatExternalToolResume`] backed by the turn coordinator. Reads the
/// parked run's current gate and binding refs, then resumes it under the
/// `BlockedExternalToolGate` precondition so the loop re-dispatches the parked
/// call and consumes the client output.
struct OpenAiCompatRuntimeExternalToolResume {
    coordinator: Arc<dyn TurnCoordinator>,
}

#[async_trait]
impl OpenAiCompatExternalToolResume for OpenAiCompatRuntimeExternalToolResume {
    async fn resume_external_tool_run(
        &self,
        request: OpenAiCompatExternalToolResumeRequest,
    ) -> Result<(), OpenAiCompatHttpError> {
        let OpenAiCompatExternalToolResumeRequest {
            actor_scope,
            run_ref,
            thread_id,
        } = request;
        let run_id = parse_turn_run_id(run_ref.as_str())?;
        let thread_id = ThreadId::new(thread_id).map_err(|_| OpenAiCompatHttpError::internal())?;
        let scope = openai_compat_run_turn_scope(&actor_scope, thread_id);
        let deadline =
            tokio::time::Instant::now() + OPENAI_COMPAT_EXTERNAL_TOOL_RESUME_WAIT_TIMEOUT;
        let state = loop {
            let state = match self
                .coordinator
                .get_run_state(GetRunStateRequest {
                    scope: scope.clone(),
                    run_id,
                })
                .await
            {
                Ok(state) => state,
                Err(error) => return Err(map_resume_turn_error(error)),
            };
            if state.status == TurnStatus::BlockedExternalTool
                || state.status.is_terminal()
                || tokio::time::Instant::now() >= deadline
            {
                break state;
            }
            tokio::time::sleep(OPENAI_COMPAT_EXTERNAL_TOOL_RESUME_POLL_INTERVAL).await;
        };
        // Only resume a run actually parked on an external-tool gate. Completed
        // runs are accepted as idempotent replay; every other state fails closed
        // so unrelated or still-running responses cannot silently accept output.
        if state.status != TurnStatus::BlockedExternalTool {
            if state.status == TurnStatus::Completed {
                return Ok(());
            }
            return Err(OpenAiCompatHttpError::conflict(Some(
                "previous_response_id".to_string(),
            )));
        }
        let Some(gate_ref) = state.gate_ref.clone() else {
            tracing::error!(
                turn_run_id = %run_id,
                "openai compat external-tool resume found blocked run without gate ref"
            );
            return Err(OpenAiCompatHttpError::internal());
        };
        let Some(actor) = state.actor.clone() else {
            tracing::error!(
                turn_run_id = %run_id,
                "openai compat external-tool resume found blocked run without actor"
            );
            return Err(OpenAiCompatHttpError::internal());
        };
        let idempotency_key = openai_compat_external_tool_resume_idempotency_key(&gate_ref)?;
        self.coordinator
            .resume_turn(ResumeTurnRequest {
                scope: state.scope.clone(),
                actor,
                run_id,
                gate_resolution_ref: gate_ref,
                idempotency_key,
                precondition: ResumeTurnPrecondition::BlockedExternalToolGate,
                resume_disposition: None,
            })
            .await
            .map(|_| ())
            .map_err(map_resume_turn_error)
    }
}

fn openai_compat_ref_root(tenant_id: &TenantId) -> Result<VirtualPath, RebornBuildError> {
    Ok(VirtualPath::new(format!(
        "/tenants/{}/shared/openai_compat/refs",
        tenant_id.as_str()
    ))?)
}
