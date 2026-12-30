//! Convenience constructor for an axum [`Router`] wired to the
//! WebChat v2 handlers.
//!
//! Host composition is free to ignore this and mount each handler directly
//! against its own router; the descriptors in [`crate::webui_v2::descriptors`] are
//! the canonical contract. This module exists so handler-level tests can
//! drive the full route table without re-stating the path/method table.

use std::sync::Arc;

use axum::Router;
use axum::routing::{delete, get, post, put};
use ironclaw_product_contracts::surface::{
    BoundProductSurface, ProductSurface, ProductSurfaceCaller,
};
use serde::Serialize;
use tower_http::compression::CompressionLayer;

use crate::webui_v2::descriptors::WEBUI_V2_PATTERN_INDEX_PROJECT_FILES;
use crate::webui_v2::descriptors::{
    WEBUI_V2_PATTERN_ADMIN_THREAD_SCRAPE_ARTIFACT,
    WEBUI_V2_PATTERN_ADMIN_THREAD_SCRAPE_RUN_ARTIFACT,
    WEBUI_V2_PATTERN_ADMIN_THREAD_SCRAPE_THREADS, WEBUI_V2_PATTERN_ADMIN_USER,
    WEBUI_V2_PATTERN_ADMIN_USER_ROLE, WEBUI_V2_PATTERN_ADMIN_USER_SECRET,
    WEBUI_V2_PATTERN_ADMIN_USER_SECRETS, WEBUI_V2_PATTERN_ADMIN_USER_STATUS,
    WEBUI_V2_PATTERN_ADMIN_USERS, WEBUI_V2_PATTERN_ARCHIVE_NOTIFICATION,
    WEBUI_V2_PATTERN_AUTOMATION_DETAIL, WEBUI_V2_PATTERN_AUTOMATION_SCREEN_READS,
    WEBUI_V2_PATTERN_BROWSE_FS_DIR, WEBUI_V2_PATTERN_CANCEL_RUN,
    WEBUI_V2_PATTERN_CLI_UPDATE_CANCEL, WEBUI_V2_PATTERN_CLI_UPDATE_START,
    WEBUI_V2_PATTERN_CLI_UPDATES_CHECK, WEBUI_V2_PATTERN_CLI_UPDATES_STATUS,
    WEBUI_V2_PATTERN_COMPLETE_NEARAI_WALLET_LOGIN, WEBUI_V2_PATTERN_CREATE_THREAD,
    WEBUI_V2_PATTERN_DELETE_LLM_PROVIDER, WEBUI_V2_PATTERN_DELETE_THREAD,
    WEBUI_V2_PATTERN_EXECUTE_COMMAND, WEBUI_V2_PATTERN_GET_ATTACHMENT,
    WEBUI_V2_PATTERN_GET_LLM_CONFIG, WEBUI_V2_PATTERN_GET_RUN_ARTIFACT,
    WEBUI_V2_PATTERN_GET_SESSION, WEBUI_V2_PATTERN_GET_THREAD_ARTIFACT,
    WEBUI_V2_PATTERN_GET_TIMELINE, WEBUI_V2_PATTERN_GRANT_EXTENSION_CONSENT,
    WEBUI_V2_PATTERN_IMPORT_EXTENSION, WEBUI_V2_PATTERN_INSPECTOR_PROMPT,
    WEBUI_V2_PATTERN_INSPECTOR_SNAPSHOT, WEBUI_V2_PATTERN_INSPECTOR_TOOL,
    WEBUI_V2_PATTERN_INSPECTOR_UPDATES, WEBUI_V2_PATTERN_INSTALL_EXTENSION,
    WEBUI_V2_PATTERN_INSTALL_SKILL, WEBUI_V2_PATTERN_IRONHUB_DELIVER_INSTALL,
    WEBUI_V2_PATTERN_LIST_AUTOMATIONS, WEBUI_V2_PATTERN_LIST_COMMANDS,
    WEBUI_V2_PATTERN_LIST_EXTENSION_REGISTRY, WEBUI_V2_PATTERN_LIST_EXTENSIONS,
    WEBUI_V2_PATTERN_LIST_FS_MOUNTS, WEBUI_V2_PATTERN_LIST_LLM_MODELS,
    WEBUI_V2_PATTERN_LIST_NOTIFICATIONS, WEBUI_V2_PATTERN_LIST_PROJECT_FILES,
    WEBUI_V2_PATTERN_LIST_PROJECTS, WEBUI_V2_PATTERN_LIST_SKILLS, WEBUI_V2_PATTERN_LOGS,
    WEBUI_V2_PATTERN_MARK_ALL_NOTIFICATIONS_READ, WEBUI_V2_PATTERN_MARK_NOTIFICATION_READ,
    WEBUI_V2_PATTERN_NOTIFICATION_CHANNELS, WEBUI_V2_PATTERN_NOTIFICATION_SETUP_DISABLE,
    WEBUI_V2_PATTERN_NOTIFICATION_SETUP_ENABLE, WEBUI_V2_PATTERN_NOTIFICATION_SETUP_STATUS,
    WEBUI_V2_PATTERN_OPERATOR_CONFIG, WEBUI_V2_PATTERN_OPERATOR_CONFIG_KEY,
    WEBUI_V2_PATTERN_OPERATOR_CONFIG_SYNC_APPLY, WEBUI_V2_PATTERN_OPERATOR_CONFIG_SYNC_EXPORT,
    WEBUI_V2_PATTERN_OPERATOR_CONFIG_SYNC_MANIFEST, WEBUI_V2_PATTERN_OPERATOR_CONFIG_VALIDATE,
    WEBUI_V2_PATTERN_OPERATOR_DEVICE_ROLES, WEBUI_V2_PATTERN_OPERATOR_DIAGNOSTICS,
    WEBUI_V2_PATTERN_OPERATOR_EXTENSION_CONFIGURATION,
    WEBUI_V2_PATTERN_OPERATOR_EXTENSION_CONFIGURATION_GROUP, WEBUI_V2_PATTERN_OPERATOR_LOGS,
    WEBUI_V2_PATTERN_OPERATOR_SERVICE_LIFECYCLE, WEBUI_V2_PATTERN_OPERATOR_SETUP,
    WEBUI_V2_PATTERN_OPERATOR_STATUS, WEBUI_V2_PATTERN_ORCHESTRATOR_PROVIDERS,
    WEBUI_V2_PATTERN_ORCHESTRATOR_PROVIDERS_RESCAN, WEBUI_V2_PATTERN_ORCHESTRATOR_TASK,
    WEBUI_V2_PATTERN_ORCHESTRATOR_TASK_CANCEL, WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_ACTION,
    WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_CONTEXT, WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_FORK,
    WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_LINEAGE, WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_MERGE_BACK,
    WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_OFFLOAD, WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_QUEUE,
    WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_ROUTE, WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_RUNS,
    WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_TASKS, WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_TELEMETRY,
    WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_WORKTREE, WEBUI_V2_PATTERN_OUTBOUND_DELIVERY_TARGETS,
    WEBUI_V2_PATTERN_PAUSE_AUTOMATION, WEBUI_V2_PATTERN_PROFILE,
    WEBUI_V2_PATTERN_PROFILE_CLOUD_SET, WEBUI_V2_PATTERN_PROFILE_ICON,
    WEBUI_V2_PATTERN_PROFILE_THREADS, WEBUI_V2_PATTERN_PROFILES, WEBUI_V2_PATTERN_PROFILES_CLOUD,
    WEBUI_V2_PATTERN_PROFILES_CREATE_FRESH, WEBUI_V2_PATTERN_PROFILES_IMPORT_HERMES,
    WEBUI_V2_PATTERN_PROJECT_DETAIL, WEBUI_V2_PATTERN_PROJECT_MEMBER_DETAIL,
    WEBUI_V2_PATTERN_PROJECT_MEMBERS, WEBUI_V2_PATTERN_READ_FS_FILE,
    WEBUI_V2_PATTERN_READ_PROJECT_FILE, WEBUI_V2_PATTERN_REGISTER_HOSTED_MCP_EXTENSION,
    WEBUI_V2_PATTERN_REMOVE_EXTENSION, WEBUI_V2_PATTERN_RESOLVE_GATE,
    WEBUI_V2_PATTERN_RESUME_AUTOMATION, WEBUI_V2_PATTERN_RETRY_RUN,
    WEBUI_V2_PATTERN_RUN_AUTOMATION, WEBUI_V2_PATTERN_SCHEDULE, WEBUI_V2_PATTERN_SCHEDULE_PREVIEW,
    WEBUI_V2_PATTERN_SCHEDULE_ROTATE_SECRET, WEBUI_V2_PATTERN_SCHEDULE_RUN,
    WEBUI_V2_PATTERN_SCHEDULE_RUNS, WEBUI_V2_PATTERN_SCHEDULE_SECRET, WEBUI_V2_PATTERN_SCHEDULES,
    WEBUI_V2_PATTERN_SEARCH_SKILLS, WEBUI_V2_PATTERN_SESSION_CHANNEL_MESSAGE,
    WEBUI_V2_PATTERN_SET_ACTIVE_LLM, WEBUI_V2_PATTERN_SET_AUTO_ACTIVATE_LEARNED,
    WEBUI_V2_PATTERN_SET_SKILL_AUTO_ACTIVATE, WEBUI_V2_PATTERN_SETTINGS_TOOL_PERMISSION,
    WEBUI_V2_PATTERN_SETTINGS_TOOLS, WEBUI_V2_PATTERN_SETUP_EXTENSION,
    WEBUI_V2_PATTERN_SKILL_DETAIL, WEBUI_V2_PATTERN_SKILL_LISTING,
    WEBUI_V2_PATTERN_SKILL_LISTING_PIN, WEBUI_V2_PATTERN_START_CODEX_LOGIN,
    WEBUI_V2_PATTERN_START_NEARAI_LOGIN, WEBUI_V2_PATTERN_STAT_FS_PATH,
    WEBUI_V2_PATTERN_STAT_PROJECT_FILE, WEBUI_V2_PATTERN_STREAM_EVENTS,
    WEBUI_V2_PATTERN_SUGGESTION_DETAIL, WEBUI_V2_PATTERN_SUGGESTION_START,
    WEBUI_V2_PATTERN_SUGGESTIONS_GENERATE, WEBUI_V2_PATTERN_SUGGESTIONS_LIST,
    WEBUI_V2_PATTERN_TEST_LLM_CONNECTION, WEBUI_V2_PATTERN_THREAD_CONSOLE,
    WEBUI_V2_PATTERN_THREAD_GIT, WEBUI_V2_PATTERN_THREAD_MOVE_DONE,
    WEBUI_V2_PATTERN_THREAD_MOVE_EXPORT, WEBUI_V2_PATTERN_THREAD_MOVE_IMPORT,
    WEBUI_V2_PATTERN_TRACE_ACCOUNT_LOGIN_LINK, WEBUI_V2_PATTERN_TRACE_ACCOUNT_TRACES,
    WEBUI_V2_PATTERN_TRACE_CREDITS, WEBUI_V2_PATTERN_TRACE_HOLD_AUTHORIZE,
    WEBUI_V2_PATTERN_USAGE_HISTORY, WEBUI_V2_PATTERN_USAGE_REPORT,
    WEBUI_V2_PATTERN_USER_MODEL_CATALOG, WEBUI_V2_PATTERN_USER_MODEL_POLICY,
    WEBUI_V2_PATTERN_USER_MODEL_PREFERENCE,
};
use crate::webui_v2::descriptors::{
    WEBUI_V2_PATTERN_APP_SETTINGS_ANSWER, WEBUI_V2_PATTERN_HISTORY_SEARCH, WEBUI_V2_PATTERN_INBOX,
    WEBUI_V2_PATTERN_INBOX_EVENTS, WEBUI_V2_PATTERN_INBOX_THREAD,
    WEBUI_V2_PATTERN_MISSION_ATTENTION, WEBUI_V2_PATTERN_MISSION_ATTENTION_MARK,
    WEBUI_V2_PATTERN_MISSION_EVENTS, WEBUI_V2_PATTERN_MISSION_KEEP,
    WEBUI_V2_PATTERN_MISSION_LEDGER, WEBUI_V2_PATTERN_MISSION_MAP,
    WEBUI_V2_PATTERN_MISSION_NOVA_MODEL, WEBUI_V2_PATTERN_MISSION_NOVA_THREAD,
    WEBUI_V2_PATTERN_MISSION_PRESENT, WEBUI_V2_PATTERN_MISSION_PROJECT_READ,
    WEBUI_V2_PATTERN_MISSION_PROJECT_SETTLE, WEBUI_V2_PATTERN_MISSION_START,
    WEBUI_V2_PATTERN_TASK_MODELS, WEBUI_V2_PATTERN_THREAD_GOAL,
};
use crate::webui_v2::descriptors::{
    WEBUI_V2_PATTERN_COMPUTER_USE, WEBUI_V2_PATTERN_COMPUTER_USE_FRAME,
    WEBUI_V2_PATTERN_COMPUTER_USE_PLUGIN, WEBUI_V2_PATTERN_COMPUTER_USE_READINESS,
    WEBUI_V2_PATTERN_COMPUTER_USE_STATE,
};
use crate::webui_v2::descriptors::{
    WEBUI_V2_PATTERN_EXTENSION_SETTING, WEBUI_V2_PATTERN_EXTENSION_SETTINGS,
};
use crate::webui_v2::descriptors::{
    WEBUI_V2_PATTERN_HOOKS, WEBUI_V2_PATTERN_MEMORY_ARCHIVE, WEBUI_V2_PATTERN_MEMORY_DOCUMENT,
    WEBUI_V2_PATTERN_MEMORY_DOCUMENTS, WEBUI_V2_PATTERN_MEMORY_SEARCH,
    WEBUI_V2_PATTERN_MEMORY_WIKI, WEBUI_V2_PATTERN_MEMORY_WIKI_INIT,
    WEBUI_V2_PATTERN_SERVICE_KEY_IMPORT, WEBUI_V2_PATTERN_SERVICE_KEY_REMOVE,
    WEBUI_V2_PATTERN_SERVICE_KEYS, WEBUI_V2_PATTERN_SUPERMEMORY,
    WEBUI_V2_PATTERN_SUPERMEMORY_DELETE_DOCUMENT, WEBUI_V2_PATTERN_SUPERMEMORY_DOCUMENTS,
    WEBUI_V2_PATTERN_SUPERMEMORY_FORGET, WEBUI_V2_PATTERN_SUPERMEMORY_SEARCH,
};
use crate::webui_v2::descriptors::{
    WEBUI_V2_PATTERN_PLUGIN_UI_EVENT, WEBUI_V2_PATTERN_PLUGIN_UI_RENDER,
    WEBUI_V2_PATTERN_PLUGIN_UI_SLOTS,
};
use crate::webui_v2::descriptors::{
    WEBUI_V2_PATTERN_SESSION_IMPORT, WEBUI_V2_PATTERN_SESSION_IMPORT_PROJECTS,
};
use crate::webui_v2::handlers;
use crate::webui_v2::sse_capacity::SseCapacity;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebUiV2RouteOptions {
    /// Mounts the operator command plane and the LLM configuration routes,
    /// which share one trusted-operator gate.
    pub mount_operator_routes: bool,
}

impl WebUiV2RouteOptions {
    pub const fn all() -> Self {
        Self {
            mount_operator_routes: true,
        }
    }

    pub const fn without_operator_routes() -> Self {
        Self {
            mount_operator_routes: false,
        }
    }
}

/// Shared state injected into every WebChat v2 handler.
///
/// Handlers receive a single service so they can never reach into the
/// dispatcher, run-state, or any runtime lane directly. The state also
/// owns the [`SseCapacity`] gate that bounds concurrent SSE streams per
/// `(tenant, user)`; cloning the state shares the same gate so all
/// handler invocations enforce one cap process-wide.
#[derive(Clone)]
pub struct WebUiV2State {
    services: Arc<dyn ProductSurface>,
    sse_capacity: Arc<SseCapacity>,
    inbox_sse_capacity: Arc<SseCapacity>,
    reborn_projects_enabled: bool,
    workspace_requires_scoped_projection: bool,
    regression_artifact_export_enabled: bool,
    admin_thread_scrape_enabled: bool,
    session_channel_extension_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct WebUiV2Capabilities {
    pub operator_webui_config: bool,
}

impl WebUiV2State {
    pub fn new(
        services: Arc<dyn ProductSurface>,
        max_concurrent_streams_per_caller: usize,
    ) -> Self {
        Self {
            services,
            sse_capacity: Arc::new(SseCapacity::new(max_concurrent_streams_per_caller)),
            inbox_sse_capacity: Arc::new(SseCapacity::new(max_concurrent_streams_per_caller)),
            reborn_projects_enabled: false,
            workspace_requires_scoped_projection: false,
            regression_artifact_export_enabled: false,
            admin_thread_scrape_enabled: false,
            session_channel_extension_id: None,
        }
    }

    /// The deployment's authenticated-session channel, advertised to the SPA
    /// on `GET /session` so it can address the generic session-inbound route
    /// without carrying a channel name of its own.
    pub fn with_session_channel_extension_id(mut self, extension_id: Option<String>) -> Self {
        self.session_channel_extension_id = extension_id;
        self
    }

    pub fn session_channel_extension_id(&self) -> Option<&str> {
        self.session_channel_extension_id.as_deref()
    }

    /// Deployment gate for the Reborn Projects WebUI surface (the sidebar
    /// entry and the `/projects` route). Off by default while the surface
    /// is still being finished; host composition reads the
    /// `IRONCLAW_REBORN_PROJECTS` env flag and feeds it here, and the
    /// browser learns it from `GET /session`'s `features.reborn_projects`.
    pub fn with_reborn_projects_enabled(mut self, enabled: bool) -> Self {
        self.reborn_projects_enabled = enabled;
        self
    }

    pub fn reborn_projects_enabled(&self) -> bool {
        self.reborn_projects_enabled
    }

    /// Deployment gate for WebUI workspace fallback behavior. Hosted
    /// deployments set this so the browser fails closed instead of showing a
    /// raw shared workspace root when a caller-specific workspace subtree has
    /// not been created yet. Local development leaves it off so `/workspace`
    /// remains browseable without tenant-shaped storage.
    pub fn with_workspace_requires_scoped_projection(mut self, enabled: bool) -> Self {
        self.workspace_requires_scoped_projection = enabled;
        self
    }

    pub fn workspace_requires_scoped_projection(&self) -> bool {
        self.workspace_requires_scoped_projection
    }

    /// Deployment gate for QA-only run and full-thread artifact exports.
    /// Off by default so production users cannot access regression capture
    /// tooling unless an operator explicitly opts the deployment in.
    pub fn with_regression_artifact_export_enabled(mut self, enabled: bool) -> Self {
        self.regression_artifact_export_enabled = enabled;
        self
    }

    pub fn regression_artifact_export_enabled(&self) -> bool {
        self.regression_artifact_export_enabled
    }

    /// Deployment gate for the admin thread-scraping surface (cross-user
    /// transcript artifact collection for debugging/optimization). Off by
    /// default. Deliberately independent of
    /// [`with_regression_artifact_export_enabled`]: that QA-only caller-owned
    /// flag must never silently mount tenant-wide admin transcript access.
    /// Host composition reads `IRONCLAW_REBORN_ADMIN_THREAD_SCRAPE` and feeds
    /// it here; the browser learns it from `GET /session`'s
    /// `features.admin_thread_scrape`.
    pub fn with_admin_thread_scrape_enabled(mut self, enabled: bool) -> Self {
        self.admin_thread_scrape_enabled = enabled;
        self
    }

    pub fn admin_thread_scrape_enabled(&self) -> bool {
        self.admin_thread_scrape_enabled
    }

    pub fn services(&self) -> &Arc<dyn ProductSurface> {
        &self.services
    }

    pub fn bind_services(&self, caller: ProductSurfaceCaller) -> BoundProductSurface {
        BoundProductSurface::new(Arc::clone(&self.services), caller)
    }

    pub(crate) fn sse_capacity(&self) -> &Arc<SseCapacity> {
        &self.sse_capacity
    }

    pub(crate) fn inbox_sse_capacity(&self) -> &Arc<SseCapacity> {
        &self.inbox_sse_capacity
    }
}

/// Build a [`Router`] mounting the WebChat v2 routes against the supplied
/// service. Path patterns match
/// [`crate::webui_v2::descriptors::webui_v2_routes`] exactly; host composition is
/// expected to apply its own auth / CORS / body-limit middleware in front
/// of this router.
pub fn webui_v2_router(state: WebUiV2State) -> Router {
    webui_v2_router_with_options(state, WebUiV2RouteOptions::all())
}

pub fn webui_v2_router_with_options(state: WebUiV2State, options: WebUiV2RouteOptions) -> Router {
    let regression_artifact_export_enabled = state.regression_artifact_export_enabled();
    let admin_thread_scrape_enabled = state.admin_thread_scrape_enabled();
    let mut router = Router::new()
        // GET and POST share the `/api/webchat/v2/threads` path
        // (`WEBUI_V2_PATTERN_CREATE_THREAD == WEBUI_V2_PATTERN_LIST_THREADS`);
        // mount both verbs in one `.route()` so axum's matcher
        // dispatches by method.
        .route(
            WEBUI_V2_PATTERN_CREATE_THREAD,
            post(handlers::create_thread).get(handlers::list_threads),
        )
        .route(
            WEBUI_V2_PATTERN_LIST_NOTIFICATIONS,
            get(handlers::list_notifications),
        )
        .route(
            WEBUI_V2_PATTERN_MARK_NOTIFICATION_READ,
            post(handlers::mark_notification_read),
        )
        .route(
            WEBUI_V2_PATTERN_MARK_ALL_NOTIFICATIONS_READ,
            post(handlers::mark_all_notifications_read),
        )
        .route(
            WEBUI_V2_PATTERN_ARCHIVE_NOTIFICATION,
            post(handlers::archive_notification),
        )
        .route(
            WEBUI_V2_PATTERN_DELETE_THREAD,
            delete(handlers::delete_thread),
        )
        // Admin user-management. Authorization (operator token or admin/owner
        // role) and last-admin protection are enforced in the service, so these
        // are mounted unconditionally — a non-admin caller gets 403.
        .route(
            WEBUI_V2_PATTERN_ADMIN_USERS,
            get(handlers::admin_list_users).post(handlers::admin_create_user),
        )
        .route(
            WEBUI_V2_PATTERN_ADMIN_USER,
            get(handlers::admin_get_user)
                .patch(handlers::admin_update_user)
                .delete(handlers::admin_delete_user),
        )
        .route(
            WEBUI_V2_PATTERN_ADMIN_USER_STATUS,
            post(handlers::admin_set_user_status),
        )
        .route(
            WEBUI_V2_PATTERN_ADMIN_USER_ROLE,
            post(handlers::admin_set_user_role),
        )
        .route(
            WEBUI_V2_PATTERN_ADMIN_USER_SECRETS,
            get(handlers::admin_list_user_secrets),
        )
        .route(
            WEBUI_V2_PATTERN_ADMIN_USER_SECRET,
            put(handlers::admin_put_user_secret).delete(handlers::admin_delete_user_secret),
        )
        .route(WEBUI_V2_PATTERN_GET_SESSION, get(handlers::get_session))
        .route(
            crate::webui_v2::descriptors::WEBUI_V2_PATTERN_ATTACHMENT_CHUNK,
            post(handlers::attachment_chunk).layer(axum::extract::DefaultBodyLimit::max(
                ironclaw_attachments::transfer::ATTACHMENT_CHUNK_BYTES,
            )),
        )
        .route(
            WEBUI_V2_PATTERN_SESSION_CHANNEL_MESSAGE,
            post(handlers::session_channel_message),
        )
        .route(
            WEBUI_V2_PATTERN_USER_MODEL_CATALOG,
            get(handlers::get_user_model_catalog),
        )
        .route(
            WEBUI_V2_PATTERN_USER_MODEL_PREFERENCE,
            get(handlers::get_user_model_preference).put(handlers::set_user_model_preference),
        )
        .route(WEBUI_V2_PATTERN_GET_TIMELINE, get(handlers::get_timeline))
        .route(WEBUI_V2_PATTERN_LOGS, get(handlers::query_logs))
        .route(
            WEBUI_V2_PATTERN_LIST_PROJECT_FILES,
            get(handlers::list_project_files),
        )
        .route(
            WEBUI_V2_PATTERN_STAT_PROJECT_FILE,
            get(handlers::stat_project_file),
        )
        .route(
            WEBUI_V2_PATTERN_INDEX_PROJECT_FILES,
            get(handlers::index_project_files),
        )
        .route(
            WEBUI_V2_PATTERN_READ_PROJECT_FILE,
            get(handlers::read_project_file),
        )
        // GET (list) and POST (create) share `/api/webchat/v2/projects`.
        .route(
            WEBUI_V2_PATTERN_LIST_PROJECTS,
            get(handlers::list_projects).post(handlers::create_project),
        )
        // GET (read), POST (update), DELETE share `/projects/{project_id}`.
        .route(
            WEBUI_V2_PATTERN_PROJECT_DETAIL,
            get(handlers::get_project)
                .post(handlers::update_project)
                .delete(handlers::delete_project),
        )
        // GET (list) and POST (add) share `/projects/{project_id}/members`.
        .route(
            WEBUI_V2_PATTERN_PROJECT_MEMBERS,
            get(handlers::list_project_members).post(handlers::add_project_member),
        )
        // POST (update role) and DELETE (revoke) share the member detail path.
        .route(
            WEBUI_V2_PATTERN_PROJECT_MEMBER_DETAIL,
            post(handlers::update_project_member).delete(handlers::remove_project_member),
        )
        .route(
            WEBUI_V2_PATTERN_LIST_FS_MOUNTS,
            get(handlers::list_fs_mounts),
        )
        .route(WEBUI_V2_PATTERN_BROWSE_FS_DIR, get(handlers::browse_fs_dir))
        .route(WEBUI_V2_PATTERN_STAT_FS_PATH, get(handlers::stat_fs_path))
        .route(WEBUI_V2_PATTERN_READ_FS_FILE, get(handlers::read_fs_file))
        .route(
            WEBUI_V2_PATTERN_GET_ATTACHMENT,
            get(handlers::get_attachment),
        )
        .route(WEBUI_V2_PATTERN_STREAM_EVENTS, get(handlers::stream_events))
        .route(WEBUI_V2_PATTERN_CANCEL_RUN, post(handlers::cancel_run))
        .route(WEBUI_V2_PATTERN_RESOLVE_GATE, post(handlers::resolve_gate))
        .route(WEBUI_V2_PATTERN_RETRY_RUN, post(handlers::retry_run))
        .route(WEBUI_V2_PATTERN_LIST_COMMANDS, get(handlers::list_commands))
        .route(
            WEBUI_V2_PATTERN_EXECUTE_COMMAND,
            post(handlers::execute_command),
        )
        .route(
            WEBUI_V2_PATTERN_LIST_AUTOMATIONS,
            get(handlers::list_automations),
        )
        .route(
            WEBUI_V2_PATTERN_PAUSE_AUTOMATION,
            post(handlers::pause_automation),
        )
        .route(
            WEBUI_V2_PATTERN_RUN_AUTOMATION,
            post(handlers::run_automation),
        )
        .route(
            WEBUI_V2_PATTERN_RESUME_AUTOMATION,
            post(handlers::resume_automation),
        )
        .route(
            WEBUI_V2_PATTERN_AUTOMATION_DETAIL,
            post(handlers::rename_automation).delete(handlers::delete_automation),
        )
        .route(
            WEBUI_V2_PATTERN_AUTOMATION_SCREEN_READS,
            post(handlers::automation_screen_reads),
        )
        .route(
            WEBUI_V2_PATTERN_SUGGESTIONS_LIST,
            get(handlers::list_suggestions),
        )
        .route(
            WEBUI_V2_PATTERN_SUGGESTIONS_GENERATE,
            post(handlers::generate_suggestions),
        )
        .route(
            WEBUI_V2_PATTERN_SUGGESTION_START,
            post(handlers::start_suggestion),
        )
        .route(
            WEBUI_V2_PATTERN_SUGGESTION_DETAIL,
            delete(handlers::dismiss_suggestion),
        )
        .route(WEBUI_V2_PATTERN_TRACE_CREDITS, get(handlers::trace_credits))
        .route(
            WEBUI_V2_PATTERN_TRACE_ACCOUNT_TRACES,
            get(handlers::trace_account_traces),
        )
        .route(
            WEBUI_V2_PATTERN_TRACE_HOLD_AUTHORIZE,
            post(handlers::authorize_trace_hold),
        )
        .route(
            WEBUI_V2_PATTERN_TRACE_ACCOUNT_LOGIN_LINK,
            post(handlers::trace_account_login_link),
        )
        .route(
            WEBUI_V2_PATTERN_OUTBOUND_DELIVERY_TARGETS,
            get(handlers::list_outbound_delivery_targets),
        )
        .route(
            WEBUI_V2_PATTERN_NOTIFICATION_CHANNELS,
            get(handlers::get_notification_channels).post(handlers::set_notification_channels),
        )
        .route(WEBUI_V2_PATTERN_USAGE_REPORT, get(handlers::usage_report))
        .route(WEBUI_V2_PATTERN_USAGE_HISTORY, get(handlers::usage_history))
        .route(
            WEBUI_V2_PATTERN_MEMORY_DOCUMENTS,
            get(handlers::memory_tree).post(handlers::memory_write),
        )
        .route(
            WEBUI_V2_PATTERN_MEMORY_DOCUMENT,
            get(handlers::memory_document),
        )
        .route(
            WEBUI_V2_PATTERN_MEMORY_ARCHIVE,
            post(handlers::memory_archive),
        )
        .route(WEBUI_V2_PATTERN_MEMORY_SEARCH, get(handlers::memory_search))
        .route(
            WEBUI_V2_PATTERN_SUPERMEMORY,
            get(handlers::supermemory_status),
        )
        .route(
            WEBUI_V2_PATTERN_SUPERMEMORY_DOCUMENTS,
            get(handlers::supermemory_documents),
        )
        .route(
            WEBUI_V2_PATTERN_SUPERMEMORY_SEARCH,
            get(handlers::supermemory_search),
        )
        .route(
            WEBUI_V2_PATTERN_SUPERMEMORY_DELETE_DOCUMENT,
            post(handlers::supermemory_delete_document),
        )
        .route(
            WEBUI_V2_PATTERN_SUPERMEMORY_FORGET,
            post(handlers::supermemory_forget),
        )
        .route(
            WEBUI_V2_PATTERN_MEMORY_WIKI,
            get(handlers::memory_wiki_status),
        )
        .route(
            WEBUI_V2_PATTERN_MEMORY_WIKI_INIT,
            post(handlers::memory_wiki_init),
        )
        .route(WEBUI_V2_PATTERN_HOOKS, get(handlers::hooks_catalog))
        .route(
            WEBUI_V2_PATTERN_PLUGIN_UI_SLOTS,
            get(handlers::plugin_ui_slots),
        )
        .route(
            WEBUI_V2_PATTERN_PLUGIN_UI_RENDER,
            post(handlers::plugin_ui_render),
        )
        .route(
            WEBUI_V2_PATTERN_PLUGIN_UI_EVENT,
            post(handlers::plugin_ui_event),
        )
        .route(
            WEBUI_V2_PATTERN_EXTENSION_SETTINGS,
            get(handlers::extension_settings_list),
        )
        .route(
            WEBUI_V2_PATTERN_EXTENSION_SETTING,
            put(handlers::extension_setting_set),
        )
        .route(WEBUI_V2_PATTERN_INBOX, get(handlers::inbox_list))
        .route(WEBUI_V2_PATTERN_INBOX_EVENTS, get(handlers::inbox_events))
        .route(WEBUI_V2_PATTERN_MISSION_MAP, get(handlers::mission_map))
        .route(
            WEBUI_V2_PATTERN_MISSION_ATTENTION,
            get(handlers::mission_attention),
        )
        .route(
            WEBUI_V2_PATTERN_MISSION_LEDGER,
            get(handlers::mission_ledger),
        )
        .route(
            WEBUI_V2_PATTERN_MISSION_EVENTS,
            get(handlers::mission_events),
        )
        .route(
            WEBUI_V2_PATTERN_MISSION_ATTENTION_MARK,
            post(handlers::mission_attention_mark),
        )
        .route(
            WEBUI_V2_PATTERN_MISSION_PROJECT_READ,
            post(handlers::mission_project_read),
        )
        .route(
            WEBUI_V2_PATTERN_MISSION_PROJECT_SETTLE,
            post(handlers::mission_project_settle),
        )
        .route(WEBUI_V2_PATTERN_MISSION_KEEP, post(handlers::mission_keep))
        .route(
            WEBUI_V2_PATTERN_MISSION_START,
            post(handlers::mission_start),
        )
        .route(
            WEBUI_V2_PATTERN_MISSION_NOVA_MODEL,
            get(handlers::mission_nova_model).post(handlers::mission_nova_model_set),
        )
        .route(
            WEBUI_V2_PATTERN_MISSION_NOVA_THREAD,
            post(handlers::mission_nova_thread),
        )
        .route(
            WEBUI_V2_PATTERN_MISSION_PRESENT,
            post(handlers::mission_present),
        )
        .route(
            WEBUI_V2_PATTERN_APP_SETTINGS_ANSWER,
            post(handlers::app_settings_answer),
        )
        .route(
            WEBUI_V2_PATTERN_HISTORY_SEARCH,
            get(handlers::history_search),
        )
        .route(WEBUI_V2_PATTERN_INBOX_THREAD, post(handlers::inbox_mutate))
        .route(
            WEBUI_V2_PATTERN_SESSION_IMPORT,
            get(handlers::session_import_status).post(handlers::session_import_run),
        )
        .route(
            WEBUI_V2_PATTERN_SESSION_IMPORT_PROJECTS,
            get(handlers::session_import_projects),
        )
        .route(
            WEBUI_V2_PATTERN_TASK_MODELS,
            get(handlers::task_models_get).post(handlers::task_models_set),
        )
        .route(
            WEBUI_V2_PATTERN_THREAD_GOAL,
            get(handlers::thread_goal).post(handlers::thread_goal_set),
        )
        .route(
            WEBUI_V2_PATTERN_COMPUTER_USE,
            get(handlers::computer_use_session).post(handlers::computer_use_control),
        )
        .route(
            WEBUI_V2_PATTERN_COMPUTER_USE_STATE,
            get(handlers::computer_use_state),
        )
        .route(
            WEBUI_V2_PATTERN_COMPUTER_USE_FRAME,
            get(handlers::computer_use_frame),
        )
        .route(
            WEBUI_V2_PATTERN_COMPUTER_USE_READINESS,
            get(handlers::computer_use_readiness),
        )
        .route(
            WEBUI_V2_PATTERN_COMPUTER_USE_PLUGIN,
            get(handlers::computer_use_plugin).post(handlers::computer_use_plugin_action),
        )
        .route(
            WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_TASKS,
            get(handlers::orchestrator_thread_tasks),
        )
        .route(
            WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_QUEUE,
            get(handlers::orchestrator_thread_queue).post(handlers::orchestrator_queue_mutate),
        )
        .route(
            WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_LINEAGE,
            get(handlers::orchestrator_thread_lineage),
        )
        .route(
            WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_RUNS,
            get(handlers::orchestrator_thread_runs),
        )
        .route(
            WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_TELEMETRY,
            get(handlers::orchestrator_thread_telemetry),
        )
        .route(
            WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_CONTEXT,
            get(handlers::orchestrator_thread_context),
        )
        .route(
            WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_ROUTE,
            get(handlers::orchestrator_thread_route).post(handlers::orchestrator_thread_route_set),
        )
        .route(
            WEBUI_V2_PATTERN_ORCHESTRATOR_PROVIDERS,
            get(handlers::orchestrator_providers),
        )
        .route(
            WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_FORK,
            post(handlers::orchestrator_thread_fork),
        )
        .route(
            WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_MERGE_BACK,
            post(handlers::orchestrator_thread_merge_back),
        )
        .route(
            WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_WORKTREE,
            post(handlers::orchestrator_thread_worktree),
        )
        .route(
            WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_OFFLOAD,
            post(handlers::orchestrator_thread_offload),
        )
        .route(
            WEBUI_V2_PATTERN_THREAD_MOVE_EXPORT,
            post(handlers::thread_move_export),
        )
        .route(
            WEBUI_V2_PATTERN_THREAD_MOVE_DONE,
            post(handlers::thread_move_done),
        )
        .route(
            WEBUI_V2_PATTERN_THREAD_MOVE_IMPORT,
            post(handlers::thread_move_import),
        )
        .route(
            WEBUI_V2_PATTERN_THREAD_GIT,
            get(handlers::thread_git).post(handlers::thread_git_change),
        )
        .route(
            WEBUI_V2_PATTERN_THREAD_CONSOLE,
            get(handlers::thread_console).post(handlers::thread_console_control),
        )
        .route(
            WEBUI_V2_PATTERN_ORCHESTRATOR_THREAD_ACTION,
            post(handlers::orchestrator_thread_action),
        )
        .route(
            WEBUI_V2_PATTERN_ORCHESTRATOR_TASK,
            get(handlers::orchestrator_task),
        )
        .route(
            WEBUI_V2_PATTERN_ORCHESTRATOR_TASK_CANCEL,
            post(handlers::orchestrator_task_cancel),
        )
        .route(
            WEBUI_V2_PATTERN_SCHEDULES,
            get(handlers::schedules_list).post(handlers::schedule_create),
        )
        .route(
            WEBUI_V2_PATTERN_SCHEDULE_PREVIEW,
            post(handlers::schedule_preview),
        )
        .route(
            WEBUI_V2_PATTERN_SCHEDULE,
            post(handlers::schedule_update).delete(handlers::schedule_delete),
        )
        .route(WEBUI_V2_PATTERN_SCHEDULE_RUN, post(handlers::schedule_run))
        .route(
            WEBUI_V2_PATTERN_SCHEDULE_ROTATE_SECRET,
            post(handlers::schedule_rotate_secret),
        )
        .route(
            WEBUI_V2_PATTERN_SCHEDULE_SECRET,
            get(handlers::schedule_secret),
        )
        .route(WEBUI_V2_PATTERN_SCHEDULE_RUNS, get(handlers::schedule_runs))
        .route(
            WEBUI_V2_PATTERN_PROFILES,
            get(handlers::profiles_list).post(handlers::profile_create),
        )
        .route(
            WEBUI_V2_PATTERN_PROFILE,
            get(handlers::profile_get)
                .post(handlers::profile_update)
                .delete(handlers::profile_delete),
        )
        .route(
            WEBUI_V2_PATTERN_PROFILE_THREADS,
            post(handlers::profile_thread_create),
        )
        .route(
            WEBUI_V2_PATTERN_PROFILES_IMPORT_HERMES,
            post(handlers::profiles_import_hermes),
        )
        .route(
            WEBUI_V2_PATTERN_PROFILES_CREATE_FRESH,
            post(handlers::profile_create_fresh),
        )
        .route(WEBUI_V2_PATTERN_PROFILE_ICON, get(handlers::profile_icon))
        .route(
            WEBUI_V2_PATTERN_NOTIFICATION_SETUP_STATUS,
            get(handlers::notification_setup_status),
        )
        .route(
            WEBUI_V2_PATTERN_NOTIFICATION_SETUP_ENABLE,
            post(handlers::notification_setup_enable),
        )
        .route(
            WEBUI_V2_PATTERN_NOTIFICATION_SETUP_DISABLE,
            post(handlers::notification_setup_disable),
        )
        .route(
            WEBUI_V2_PATTERN_LIST_EXTENSIONS,
            get(handlers::list_extensions),
        )
        .route(WEBUI_V2_PATTERN_LIST_SKILLS, get(handlers::list_skills))
        .route(
            WEBUI_V2_PATTERN_SEARCH_SKILLS,
            post(handlers::search_skills),
        )
        .route(
            WEBUI_V2_PATTERN_INSTALL_SKILL,
            post(handlers::install_skill),
        )
        .route(
            WEBUI_V2_PATTERN_SKILL_DETAIL,
            get(handlers::get_skill_content)
                .put(handlers::update_skill)
                .delete(handlers::remove_skill),
        )
        .route(
            WEBUI_V2_PATTERN_SET_SKILL_AUTO_ACTIVATE,
            post(handlers::set_skill_auto_activate),
        )
        .route(
            WEBUI_V2_PATTERN_SET_AUTO_ACTIVATE_LEARNED,
            post(handlers::set_auto_activate_learned),
        )
        .route(
            WEBUI_V2_PATTERN_SKILL_LISTING,
            get(handlers::get_skill_listing),
        )
        .route(
            WEBUI_V2_PATTERN_SKILL_LISTING_PIN,
            put(handlers::set_skill_listing_pin),
        )
        .route(
            WEBUI_V2_PATTERN_SETTINGS_TOOLS,
            get(handlers::list_settings_tools).post(handlers::set_settings_tools_auto_approve),
        )
        .route(
            WEBUI_V2_PATTERN_SETTINGS_TOOL_PERMISSION,
            post(handlers::set_settings_tool_permission),
        )
        .route(
            WEBUI_V2_PATTERN_LIST_EXTENSION_REGISTRY,
            get(handlers::list_extension_registry),
        )
        .route(
            WEBUI_V2_PATTERN_INSTALL_EXTENSION,
            post(handlers::install_extension),
        )
        .route(
            WEBUI_V2_PATTERN_IRONHUB_DELIVER_INSTALL,
            post(handlers::ironhub_deliver_install),
        )
        .route(
            WEBUI_V2_PATTERN_REGISTER_HOSTED_MCP_EXTENSION,
            post(handlers::register_hosted_mcp_extension),
        )
        .route(
            WEBUI_V2_PATTERN_REMOVE_EXTENSION,
            post(handlers::remove_extension),
        )
        .route(
            WEBUI_V2_PATTERN_GRANT_EXTENSION_CONSENT,
            post(handlers::grant_extension_consent),
        )
        .route(
            WEBUI_V2_PATTERN_SETUP_EXTENSION,
            get(handlers::get_extension_setup).post(handlers::setup_extension),
        );
    if regression_artifact_export_enabled {
        router = router
            .route(
                WEBUI_V2_PATTERN_GET_RUN_ARTIFACT,
                get(handlers::get_run_artifact),
            )
            .route(
                WEBUI_V2_PATTERN_GET_THREAD_ARTIFACT,
                get(handlers::get_thread_artifact),
            );
    }
    if admin_thread_scrape_enabled {
        router = router
            .route(
                WEBUI_V2_PATTERN_ADMIN_THREAD_SCRAPE_THREADS,
                get(handlers::admin_list_thread_scrape_threads),
            )
            .route(
                WEBUI_V2_PATTERN_ADMIN_THREAD_SCRAPE_ARTIFACT,
                get(handlers::admin_get_thread_scrape_artifact),
            )
            .route(
                WEBUI_V2_PATTERN_ADMIN_THREAD_SCRAPE_RUN_ARTIFACT,
                get(handlers::admin_get_thread_scrape_run_artifact),
            );
    }
    if options.mount_operator_routes {
        router = router
            // `WEBUI_V2_PATTERN_GET_LLM_CONFIG == WEBUI_V2_PATTERN_UPSERT_LLM_PROVIDER`
            // (`/llm/providers`); mount GET + POST in one `.route()`.
            .route(
                WEBUI_V2_PATTERN_GET_LLM_CONFIG,
                get(handlers::get_llm_config).post(handlers::upsert_llm_provider),
            )
            .route(
                WEBUI_V2_PATTERN_DELETE_LLM_PROVIDER,
                post(handlers::delete_llm_provider),
            )
            .route(
                WEBUI_V2_PATTERN_SET_ACTIVE_LLM,
                post(handlers::set_active_llm),
            )
            .route(
                WEBUI_V2_PATTERN_USER_MODEL_POLICY,
                put(handlers::set_user_model_policy),
            )
            .route(
                WEBUI_V2_PATTERN_TEST_LLM_CONNECTION,
                post(handlers::test_llm_connection),
            )
            .route(
                WEBUI_V2_PATTERN_LIST_LLM_MODELS,
                post(handlers::list_llm_models),
            )
            .route(
                WEBUI_V2_PATTERN_START_NEARAI_LOGIN,
                post(handlers::start_nearai_login),
            )
            .route(
                WEBUI_V2_PATTERN_COMPLETE_NEARAI_WALLET_LOGIN,
                post(handlers::complete_nearai_wallet_login),
            )
            .route(
                WEBUI_V2_PATTERN_START_CODEX_LOGIN,
                post(handlers::start_codex_login),
            )
            // Host-wide CLI discovery: operator surface only.
            .route(
                WEBUI_V2_PATTERN_ORCHESTRATOR_PROVIDERS_RESCAN,
                post(handlers::orchestrator_providers_rescan),
            )
            // Which profiles this host may send to a cloud: operator
            // surface only.
            .route(
                WEBUI_V2_PATTERN_PROFILES_CLOUD,
                get(handlers::profiles_cloud),
            )
            .route(
                WEBUI_V2_PATTERN_PROFILE_CLOUD_SET,
                post(handlers::profile_cloud_set),
            )
            // This host's coding-agent CLIs: operator surface only.
            .route(
                WEBUI_V2_PATTERN_CLI_UPDATES_STATUS,
                get(handlers::cli_updates_status),
            )
            .route(
                WEBUI_V2_PATTERN_CLI_UPDATES_CHECK,
                post(handlers::cli_updates_check),
            )
            .route(
                WEBUI_V2_PATTERN_CLI_UPDATE_START,
                post(handlers::cli_update_start),
            )
            .route(
                WEBUI_V2_PATTERN_CLI_UPDATE_CANCEL,
                post(handlers::cli_update_cancel),
            );
    }
    if options.mount_operator_routes {
        router = router
            // Admin-only zip upload (#5499): operator-classified, so it is
            // stripped alongside the operator command plane instead of staying
            // mounted (handler-gated only) in deployments without an operator
            // surface.
            .route(
                WEBUI_V2_PATTERN_IMPORT_EXTENSION,
                post(handlers::import_extension),
            )
            .route(
                WEBUI_V2_PATTERN_OPERATOR_SETUP,
                get(handlers::get_operator_setup).post(handlers::run_operator_setup),
            )
            .route(
                WEBUI_V2_PATTERN_OPERATOR_CONFIG,
                get(handlers::list_operator_config),
            )
            // Settings → Keys: deployment-wide service API keys.
            .route(
                WEBUI_V2_PATTERN_SERVICE_KEYS,
                get(handlers::service_keys_list).post(handlers::service_key_set),
            )
            .route(
                WEBUI_V2_PATTERN_SERVICE_KEY_IMPORT,
                post(handlers::service_key_import),
            )
            .route(
                WEBUI_V2_PATTERN_SERVICE_KEY_REMOVE,
                post(handlers::service_key_remove),
            )
            .route(
                WEBUI_V2_PATTERN_OPERATOR_CONFIG_VALIDATE,
                get(handlers::reject_reserved_operator_config_key)
                    .post(handlers::validate_operator_config),
            )
            .route(
                WEBUI_V2_PATTERN_OPERATOR_DEVICE_ROLES,
                get(handlers::device_roles).post(handlers::offer_device_roles),
            )
            .route(
                WEBUI_V2_PATTERN_OPERATOR_CONFIG_SYNC_MANIFEST,
                get(handlers::config_sync_manifest).layer(CompressionLayer::new().gzip(true)),
            )
            .route(
                WEBUI_V2_PATTERN_OPERATOR_CONFIG_SYNC_EXPORT,
                post(handlers::config_sync_export).layer(CompressionLayer::new().gzip(true)),
            )
            .route(
                WEBUI_V2_PATTERN_OPERATOR_CONFIG_SYNC_APPLY,
                post(handlers::config_sync_apply),
            )
            .route(
                WEBUI_V2_PATTERN_OPERATOR_CONFIG_KEY,
                get(handlers::get_operator_config_key).post(handlers::set_operator_config_key),
            )
            .route(
                WEBUI_V2_PATTERN_OPERATOR_DIAGNOSTICS,
                get(handlers::get_operator_diagnostics),
            )
            .route(
                WEBUI_V2_PATTERN_OPERATOR_STATUS,
                get(handlers::get_operator_status),
            )
            .route(
                WEBUI_V2_PATTERN_OPERATOR_LOGS,
                get(handlers::query_operator_logs),
            )
            .route(
                WEBUI_V2_PATTERN_INSPECTOR_SNAPSHOT,
                get(crate::webui_v2::inspector::get_inspector_snapshot),
            )
            .route(
                WEBUI_V2_PATTERN_INSPECTOR_PROMPT,
                get(crate::webui_v2::inspector::get_inspector_prompt),
            )
            .route(
                WEBUI_V2_PATTERN_INSPECTOR_TOOL,
                get(crate::webui_v2::inspector::get_inspector_tool),
            )
            .route(
                WEBUI_V2_PATTERN_INSPECTOR_UPDATES,
                get(crate::webui_v2::inspector::stream_inspector_updates),
            )
            .route(
                WEBUI_V2_PATTERN_OPERATOR_SERVICE_LIFECYCLE,
                post(handlers::run_operator_service_lifecycle),
            )
            .route(
                WEBUI_V2_PATTERN_OPERATOR_EXTENSION_CONFIGURATION,
                get(handlers::list_extension_admin_configuration),
            )
            .route(
                WEBUI_V2_PATTERN_OPERATOR_EXTENSION_CONFIGURATION_GROUP,
                put(handlers::replace_extension_admin_configuration),
            );
    }
    // JSON answers (the inbox alone is hundreds of KB) are gzipped for any
    // client that asks; tower-http's default predicate leaves SSE streams,
    // tiny bodies, and already-encoded responses untouched.
    router
        .with_state(state)
        .layer(CompressionLayer::new().gzip(true))
}
