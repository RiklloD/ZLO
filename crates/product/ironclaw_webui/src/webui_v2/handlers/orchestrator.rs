//! Orchestrator routes: delegated tasks of a thread, task status and
//! cancel, the thread's durable queue, runs, lineage, fork and merge-back.
//! Each handler forwards to one `ironclaw_product_contracts::orchestration`
//! descriptor; the product surface checks that the caller owns the thread.

use axum::Json;
use axum::extract::{Extension, Path, State};
use ironclaw_product_contracts::cli_updates::{
    CLI_UPDATE_CANCEL_COMMAND, CLI_UPDATE_START_COMMAND, CLI_UPDATES_CHECK_COMMAND,
    CLI_UPDATES_VIEW, CliUpdateRequest,
};
use ironclaw_product_contracts::descriptors::ProductView;
use ironclaw_product_contracts::orchestration::*;
use ironclaw_product_contracts::surface::ProductSurfaceCaller;
use ironclaw_product_contracts::thread_move::{
    THREAD_MOVE_DONE_COMMAND, THREAD_MOVE_EXPORT_COMMAND, THREAD_MOVE_IMPORT_COMMAND,
    ThreadMoveDoneRequest, ThreadMoveExportRequest, ThreadMoveImportRequest,
};
use serde::Deserialize;
use serde_json::Value;

use super::{invoke_product_command, query_product_view};
use crate::webui_v2::error::WebUiV2HttpError;
use crate::webui_v2::router::WebUiV2State;

async fn thread_view(
    state: &WebUiV2State,
    caller: ProductSurfaceCaller,
    view: ProductView<OrchestratorThreadRequest, Value>,
    thread_id: String,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let params = serde_json::json!({ "thread_id": thread_id });
    Ok(Json(
        query_product_view(state.services(), caller, view.descriptor(), params, None).await?,
    ))
}

/// `GET /api/webchat/v2/threads/{thread_id}/tasks`
pub async fn orchestrator_thread_tasks(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    thread_view(&state, caller, ORCHESTRATOR_THREAD_TASKS_VIEW, thread_id).await
}

/// `GET /api/webchat/v2/threads/{thread_id}/queue`
pub async fn orchestrator_thread_queue(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    thread_view(&state, caller, ORCHESTRATOR_THREAD_QUEUE_VIEW, thread_id).await
}

/// `GET /api/webchat/v2/threads/{thread_id}/telemetry`
pub async fn orchestrator_thread_telemetry(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let params = serde_json::json!({ "thread_id": thread_id });
    let descriptor = ORCHESTRATOR_THREAD_TELEMETRY_VIEW.descriptor();
    Ok(Json(
        query_product_view(state.services(), caller, descriptor, params, None).await?,
    ))
}

/// `GET /api/webchat/v2/threads/{thread_id}/context`
pub async fn orchestrator_thread_context(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let params = serde_json::json!({ "thread_id": thread_id });
    let descriptor = ORCHESTRATOR_THREAD_CONTEXT_VIEW.descriptor();
    Ok(Json(
        query_product_view(state.services(), caller, descriptor, params, None).await?,
    ))
}

/// `GET /api/webchat/v2/threads/{thread_id}/route`
pub async fn orchestrator_thread_route(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    thread_view(&state, caller, ORCHESTRATOR_THREAD_ROUTE_VIEW, thread_id).await
}

/// `GET /api/webchat/v2/providers`
pub async fn orchestrator_providers(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let descriptor = ORCHESTRATOR_PROVIDERS_VIEW.descriptor();
    Ok(Json(
        query_product_view(
            state.services(),
            caller,
            descriptor,
            serde_json::json!({}),
            None,
        )
        .await?,
    ))
}

/// `POST /api/webchat/v2/providers/rescan` — registers coding-agent CLIs
/// installed since the backend started; answers the providers view.
pub async fn orchestrator_providers_rescan(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Extension(capabilities): Extension<super::WebUiV2Capabilities>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    // Host-wide (probes host CLIs, registers runtimes for every caller):
    // the operator gate already stops other callers; checked here too.
    super::require_operator_webui_config(capabilities)?;
    Ok(Json(
        invoke_product_command(
            state.services(),
            caller,
            ORCHESTRATOR_PROVIDERS_RESCAN_COMMAND,
            serde_json::json!({}),
        )
        .await?,
    ))
}

/// `GET /api/webchat/v2/cli-updates` — this machine's coding-agent CLIs:
/// versions, newest releases, how each was installed, the running update.
pub async fn cli_updates_status(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Extension(capabilities): Extension<super::WebUiV2Capabilities>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    // Host-wide (the machine's own programs): operator only, checked here
    // as well as by the route gate.
    super::require_operator_webui_config(capabilities)?;
    let descriptor = CLI_UPDATES_VIEW.descriptor();
    Ok(Json(
        query_product_view(
            state.services(),
            caller,
            descriptor,
            serde_json::json!({}),
            None,
        )
        .await?,
    ))
}

/// `POST /api/webchat/v2/cli-updates/check` — look the newest releases up
/// again; answers the status.
pub async fn cli_updates_check(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Extension(capabilities): Extension<super::WebUiV2Capabilities>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    super::require_operator_webui_config(capabilities)?;
    Ok(Json(
        invoke_product_command(
            state.services(),
            caller,
            CLI_UPDATES_CHECK_COMMAND,
            serde_json::json!({}),
        )
        .await?,
    ))
}

/// `POST /api/webchat/v2/cli-updates/start` — `{agent}`: start updating
/// that CLI on this machine; answers the status at once.
pub async fn cli_update_start(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Extension(capabilities): Extension<super::WebUiV2Capabilities>,
    Json(body): Json<CliUpdateRequest>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    super::require_operator_webui_config(capabilities)?;
    Ok(Json(
        invoke_product_command(state.services(), caller, CLI_UPDATE_START_COMMAND, body).await?,
    ))
}

/// `POST /api/webchat/v2/cli-updates/cancel` — `{agent}`: call off an
/// update whose updater has not started.
pub async fn cli_update_cancel(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Extension(capabilities): Extension<super::WebUiV2Capabilities>,
    Json(body): Json<CliUpdateRequest>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    super::require_operator_webui_config(capabilities)?;
    Ok(Json(
        invoke_product_command(state.services(), caller, CLI_UPDATE_CANCEL_COMMAND, body).await?,
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorRouteBody {
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub picker: Option<Value>,
    #[serde(default)]
    pub idle_compact: Option<bool>,
    #[serde(default)]
    pub own_worktrees: Option<bool>,
}

/// `POST /api/webchat/v2/threads/{thread_id}/route`
pub async fn orchestrator_thread_route_set(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
    Json(body): Json<OrchestratorRouteBody>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let request = OrchestratorRouteRequest {
        thread_id,
        provider: body.provider,
        model: body.model,
        effort: body.effort,
        picker: body.picker,
        idle_compact: body.idle_compact,
        own_worktrees: body.own_worktrees,
    };
    Ok(Json(
        invoke_product_command(
            state.services(),
            caller,
            ORCHESTRATOR_ROUTE_COMMAND,
            request,
        )
        .await?,
    ))
}

/// `GET /api/webchat/v2/threads/{thread_id}/lineage`
pub async fn orchestrator_thread_lineage(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    thread_view(&state, caller, ORCHESTRATOR_THREAD_LINEAGE_VIEW, thread_id).await
}

/// `GET /api/webchat/v2/threads/{thread_id}/runs`
pub async fn orchestrator_thread_runs(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    thread_view(&state, caller, ORCHESTRATOR_THREAD_RUNS_VIEW, thread_id).await
}

/// `GET /api/webchat/v2/tasks/{task_id}`
pub async fn orchestrator_task(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(task_id): Path<String>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let params = serde_json::json!({ "task_id": task_id });
    Ok(Json(
        query_product_view(
            state.services(),
            caller,
            ORCHESTRATOR_TASK_VIEW.descriptor(),
            params,
            None,
        )
        .await?,
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorCancelBody {
    #[serde(default)]
    pub reason: Option<String>,
}

/// `POST /api/webchat/v2/tasks/{task_id}/cancel` — stops the child and
/// everything it delegated.
pub async fn orchestrator_task_cancel(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(task_id): Path<String>,
    Json(body): Json<OrchestratorCancelBody>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let request = OrchestratorTaskCancelRequest {
        task_id,
        reason: body.reason,
    };
    Ok(Json(
        invoke_product_command(
            state.services(),
            caller,
            ORCHESTRATOR_TASK_CANCEL_COMMAND,
            request,
        )
        .await?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorQueueBody {
    pub action: String,
    #[serde(default)]
    pub item_id: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub before_id: Option<String>,
    #[serde(default)]
    pub attachments: Vec<ironclaw_product_contracts::inbound_requests::ProductInboundAttachment>,
    /// Folders granted for the message's file @-mentions (`add`/`edit`).
    #[serde(default)]
    pub mention_roots: Vec<String>,
}

/// `POST /api/webchat/v2/threads/{thread_id}/queue` — `action` is one of
/// add, edit, remove, reorder, clear, hold, release, promote, send_now.
pub async fn orchestrator_queue_mutate(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
    Json(body): Json<OrchestratorQueueBody>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let request = OrchestratorQueueMutationRequest {
        thread_id,
        action: body.action,
        item_id: body.item_id,
        text: body.text,
        before_id: body.before_id,
        attachments: body.attachments,
        mention_roots: body.mention_roots,
    };
    Ok(Json(
        invoke_product_command(
            state.services(),
            caller,
            ORCHESTRATOR_QUEUE_MUTATE_COMMAND,
            request,
        )
        .await?,
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorForkBody {
    #[serde(default)]
    pub run: Option<u32>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// Seed the fork with a digest instead of branching the session.
    #[serde(default)]
    pub summary: bool,
    /// The thread's one side chat, made when there is none.
    #[serde(default)]
    pub side_chat: bool,
}

/// `POST /api/webchat/v2/threads/{thread_id}/fork`
pub async fn orchestrator_thread_fork(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
    Json(body): Json<OrchestratorForkBody>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let request = OrchestratorForkRequest {
        thread_id,
        run: body.run,
        title: body.title,
        provider: body.provider,
        model: body.model,
        summary: body.summary,
        side_chat: body.side_chat,
    };
    Ok(Json(
        invoke_product_command(state.services(), caller, ORCHESTRATOR_FORK_COMMAND, request)
            .await?,
    ))
}

/// `POST /api/webchat/v2/threads/{thread_id}/action` — a runtime-native
/// thread operation (Codex review, revert of the last turn, compaction).
/// The body is the typed [`ThreadAction`].
pub async fn orchestrator_thread_action(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
    Json(action): Json<ThreadAction>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let request = OrchestratorThreadActionRequest { thread_id, action };
    Ok(Json(
        invoke_product_command(
            state.services(),
            caller,
            ORCHESTRATOR_THREAD_ACTION_COMMAND,
            request,
        )
        .await?,
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorMergeBackBody {
    #[serde(default)]
    pub target_thread_id: Option<String>,
    #[serde(default)]
    pub run: Option<u32>,
}

/// `POST /api/webchat/v2/threads/{thread_id}/merge-back` — `thread_id` is
/// the fork; the target defaults to the thread it was forked from.
pub async fn orchestrator_thread_merge_back(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
    Json(body): Json<OrchestratorMergeBackBody>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let request = OrchestratorMergeBackRequest {
        thread_id,
        target_thread_id: body.target_thread_id,
        run: body.run,
    };
    Ok(Json(
        invoke_product_command(
            state.services(),
            caller,
            ORCHESTRATOR_MERGE_BACK_COMMAND,
            request,
        )
        .await?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorOffloadBody {
    pub environment: String,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub attachments: Vec<OrchestratorOffloadFile>,
}

/// `POST /api/webchat/v2/threads/{thread_id}/offload` — send the thread to
/// a linked environment as one task (its conversation and folder go along);
/// answers the task that follows it.
pub async fn orchestrator_thread_offload(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
    Json(body): Json<OrchestratorOffloadBody>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let request = OrchestratorOffloadRequest {
        thread_id,
        environment: body.environment,
        task: body.task,
        attachments: body.attachments,
    };
    Ok(Json(
        invoke_product_command(
            state.services(),
            caller,
            ORCHESTRATOR_OFFLOAD_COMMAND,
            request,
        )
        .await?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorWorktreeBody {
    pub action: String,
    #[serde(default)]
    pub source_dir: Option<String>,
    #[serde(default)]
    pub strategy: Option<String>,
    #[serde(default)]
    pub on_conflict: Option<String>,
}

/// `POST /api/webchat/v2/threads/{thread_id}/worktree` — the thread's git
/// worktree: `status`, `create` (start it in a new worktree), `merge`,
/// `remove`, `clean` (remove it only while it holds no work).
pub async fn orchestrator_thread_worktree(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
    Json(body): Json<OrchestratorWorktreeBody>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let request = OrchestratorWorktreeRequest {
        thread_id,
        action: body.action,
        source_dir: body.source_dir,
        strategy: body.strategy,
        on_conflict: body.on_conflict,
    };
    Ok(Json(
        invoke_product_command(
            state.services(),
            caller,
            ORCHESTRATOR_WORKTREE_COMMAND,
            request,
        )
        .await?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadMoveExportBody {
    #[serde(default)]
    pub part: u32,
}

/// `POST /api/webchat/v2/threads/{thread_id}/move/export` — one part of
/// the thread for another computer (header, rows, or one attachment).
pub async fn thread_move_export(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
    Json(body): Json<ThreadMoveExportBody>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let request = ThreadMoveExportRequest {
        thread_id,
        part: body.part,
        to_environment_id: None,
    };
    Ok(Json(
        invoke_product_command(
            state.services(),
            caller,
            THREAD_MOVE_EXPORT_COMMAND,
            request,
        )
        .await?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadMoveDoneBody {
    pub to_environment_id: String,
    pub to_label: String,
    pub to_thread_id: String,
}

/// `POST /api/webchat/v2/threads/{thread_id}/move/done` — the thread now
/// continues on another computer: marked moved and settled, rows kept.
pub async fn thread_move_done(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Path(thread_id): Path<String>,
    Json(body): Json<ThreadMoveDoneBody>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    let request = ThreadMoveDoneRequest {
        thread_id,
        to_environment_id: body.to_environment_id,
        to_label: body.to_label,
        to_thread_id: body.to_thread_id,
    };
    Ok(Json(
        invoke_product_command(state.services(), caller, THREAD_MOVE_DONE_COMMAND, request).await?,
    ))
}

/// `POST /api/webchat/v2/thread-arrivals` — one part of a thread arriving
/// from another of the caller's computers.
pub async fn thread_move_import(
    State(state): State<WebUiV2State>,
    Extension(caller): Extension<ProductSurfaceCaller>,
    Json(body): Json<ThreadMoveImportRequest>,
) -> Result<Json<Value>, WebUiV2HttpError> {
    Ok(Json(
        invoke_product_command(state.services(), caller, THREAD_MOVE_IMPORT_COMMAND, body).await?,
    ))
}
