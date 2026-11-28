//! Computer use across the product boundary: the session view and control
//! descriptors behind the WebUI routes, and the [`ComputerUseSessions`] port.
//!
//! The port is declared here because its caller and its implementor sit on
//! opposite sides of a boundary product may not cross: `ironclaw_assistant`
//! (approval-gated tools, the Stop hook, the routes) calls it, and
//! `ironclaw_computer_use` (a `runtimes` crate over the MCP lane, which
//! product must not name) implements it. A session belongs to one (tenant,
//! user, thread), so a caller only ever reads or controls its own.

use async_trait::async_trait;
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_host_api::resource::ResourceScope;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::descriptors::{ProductSurfaceCommandDescriptor, ProductView};

/// Capability ids are `computer_use.<tool>`; model tool names
/// `computer_use_<tool>`.
pub const COMPUTER_USE_CAPABILITY_PREFIX: &str = "computer_use.";
pub const COMPUTER_USE_TOOL_NAME_PREFIX: &str = "computer_use_";
/// Key of a tool output's screenshot number, removed before the model reads
/// the output and handed to [`ComputerUseSessions::bind_result_frame`].
pub const COMPUTER_USE_RESULT_FRAME: &str = "frame";

/// One computer-use session's owner and thread.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ComputerUseSession {
    pub tenant_id: TenantId,
    pub user_id: UserId,
    pub thread_id: ThreadId,
}

impl ComputerUseSession {
    /// `None` for a scope without a thread: computer use is per thread.
    pub fn from_scope(scope: &ResourceScope) -> Option<Self> {
        Some(Self {
            tenant_id: scope.tenant_id.clone(),
            user_id: scope.user_id.clone(),
            thread_id: scope.thread_id.clone()?,
        })
    }
}

/// A server tool as its `tools/list` defines it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComputerUseToolSpec {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

/// A screenshot as the engine sent it: base64 bytes and their media type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputerUseImage {
    pub mime_type: String,
    pub data: String,
}

/// Implemented by `ironclaw_computer_use::ComputerUse`. Every method answers
/// with a document instead of failing: a refused or failed action is
/// model-visible, never a host error.
#[async_trait]
pub trait ComputerUseSessions: Send + Sync {
    fn tools(&self) -> &[ComputerUseToolSpec];
    /// Run one already-approved tool call in the session of `scope`'s
    /// thread. Returns the model-visible document.
    async fn call_tool(&self, scope: ResourceScope, tool: &str, input: Value) -> Value;
    /// The `computer_use.session` view item for `session`.
    fn session_view(&self, session: &ComputerUseSession, after_frame: Option<u64>) -> Value;
    /// The `computer_use.state` view item: the live view of every session
    /// of this (tenant, user), newest first. `viewer` marks a polling viewer
    /// alive, which keeps its take over.
    fn viewer_state(&self, tenant_id: &TenantId, user_id: &UserId, viewer: Option<&str>) -> Value;
    /// The `computer_use.frame` view item: the newest picture of a window
    /// `session` used (waits briefly for one newer than `after_seq`).
    async fn window_frame(
        &self,
        session: &ComputerUseSession,
        request: &ComputerUseFrameRequest,
    ) -> Value;
    /// The `computer_use.control` command output.
    async fn control(
        &self,
        session: &ComputerUseSession,
        action: ComputerUseControlAction,
        viewer: Option<&str>,
    ) -> Value;
    /// Tie screenshot `seq` of `session` to the tool result that reported it,
    /// so the model sees that picture with that result.
    fn bind_result_frame(&self, _session: &ComputerUseSession, _seq: u64, _result_ref: &str) {}
    /// The screenshot bound to `result_ref`, while the session still keeps
    /// it. For callers that hand the picture on themselves (the CLI bridge).
    fn result_image(
        &self,
        _session: &ComputerUseSession,
        _result_ref: &str,
    ) -> Option<ComputerUseImage> {
        None
    }
    /// The thread's Stop fired: end its sessions and kill their processes.
    async fn thread_stopped(&self, tenant_id: &TenantId, thread_id: &ThreadId);
    /// A turn on the thread ended normally.
    async fn turn_ended(&self, tenant_id: &TenantId, thread_id: &ThreadId);
}

/// `GET /api/webchat/v2/threads/{thread_id}/computer-use`. `after_frame`
/// skips the frame body when the caller already has that sequence number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerUseSessionRequest {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_frame: Option<u64>,
}

/// Output: `{"enabled", "session": {state, processRunning, ...}, "frame":
/// {seq, capturedAtMs, mimeType, data, tool, app?, window?} | null}`.
pub const COMPUTER_USE_SESSION_VIEW: ProductView<ComputerUseSessionRequest, Value> =
    ProductView::unpaginated("computer_use.session");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerUseControlAction {
    /// Abort the running action, end the session, refuse actions briefly.
    Stop,
    /// The user takes the desktop; the agent's actions are refused.
    TakeOver,
    /// Give the desktop back to the agent.
    HandBack,
}

/// `POST /api/webchat/v2/threads/{thread_id}/computer-use`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerUseControlRequest {
    pub thread_id: String,
    pub action: ComputerUseControlAction,
    /// The viewer taking over; its take over is released when it stops
    /// polling the state view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<String>,
}

/// `GET /api/webchat/v2/computer-use?viewer=<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerUseStateRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<String>,
}

/// Output: `{"now", "enabled", "human_has_control", "sessions": [{thread_id,
/// apps: [{pid, window_id, app, title, last_used, width?, height?, capture}],
/// inflight, label, action, status, ok, code, pointer, typing, last_activity,
/// ended, last_failure, human_has_control, stopping, watchable}]}`.
pub const COMPUTER_USE_STATE_VIEW: ProductView<ComputerUseStateRequest, Value> =
    ProductView::unpaginated("computer_use.state");

/// `GET /api/webchat/v2/threads/{thread_id}/computer-use/frame`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerUseFrameRequest {
    pub thread_id: String,
    pub window_id: u32,
    /// Pixel width of the picture (160..=1600, default 640).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Frames per second the viewer wants while it keeps asking (0.2..=10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    /// Answer only with a picture newer than this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_seq: Option<u64>,
}

/// Output: `{"ok": true, "frame": {seq, mimeType, data, width, height,
/// method, ageMs} | null}` or `{"ok": false, "code": "ended" |
/// "human_has_control" | "capture_failed", "detail"?}`.
pub const COMPUTER_USE_FRAME_VIEW: ProductView<ComputerUseFrameRequest, Value> =
    ProductView::unpaginated("computer_use.frame");

pub const COMPUTER_USE_CONTROL_COMMAND_ID: &str = "computer_use.control";
pub const COMPUTER_USE_CONTROL_COMMAND: ProductSurfaceCommandDescriptor<
    ComputerUseControlRequest,
    Value,
> = ProductSurfaceCommandDescriptor::new(COMPUTER_USE_CONTROL_COMMAND_ID);

/// Whether computer use can run on the backend's machine, as that machine
/// sees it: the engine, and the two macOS permissions it needs, granted to
/// the process that drives it. Read-only and operator-only; nothing is
/// prompted. A remote ZLO shows this instead of checking its own Mac.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerUseReadiness {
    pub platform: ComputerUsePlatform,
    pub engine: ComputerUseEngineState,
    pub accessibility: ComputerUsePermissionState,
    pub screen_recording: ComputerUsePermissionState,
}

impl ComputerUseReadiness {
    /// The engine is present and both permissions are granted.
    pub fn ready(&self) -> bool {
        self.platform == ComputerUsePlatform::Macos
            && self.engine == ComputerUseEngineState::Present
            && self.accessibility == ComputerUsePermissionState::Granted
            && self.screen_recording == ComputerUsePermissionState::Granted
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerUsePlatform {
    Macos,
    /// Computer use drives macOS apps only.
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerUseEngineState {
    /// Configured and its executable is on disk.
    Present,
    /// No engine bundled or configured.
    Missing,
    /// Turned off (`COMPUTER_USE_ENABLED=false`).
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerUsePermissionState {
    Granted,
    Missing,
    /// The host could not tell (not checked, or no way to check here).
    Unknown,
    /// Not a question on this platform.
    NotApplicable,
}

/// `GET /api/webchat/v2/computer-use/readiness` (operator only).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerUseReadinessRequest {}

/// Output: [`ComputerUseReadiness`] plus `"ready": bool`.
pub const COMPUTER_USE_READINESS_VIEW: ProductView<ComputerUseReadinessRequest, Value> =
    ProductView::unpaginated("computer_use.readiness");

/// Implemented by `ironclaw_computer_use` (the preflight the engine's own
/// checks use, never a prompt); read by `ironclaw_assistant`'s computer-use
/// surface. Wired whether or not computer use is on, so a missing engine is
/// reported rather than hidden.
pub trait ComputerUseReadinessProbe: Send + Sync {
    fn readiness(&self) -> ComputerUseReadiness;
}

/// Where the backend's computer-use engine comes from, as its disk shows now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerUsePluginState {
    /// Shipped inside the app bundle or named by `COMPUTER_USE_BINARY`: not
    /// installed or removed from here.
    BuiltIn,
    /// The Computer Use plugin's engine is in the ZLO data folder.
    Installed,
    /// Neither: Install downloads the pinned engine release.
    NotInstalled,
    /// Computer use drives macOS apps only.
    Unsupported,
}

/// The Computer Use plugin on the backend's machine. `active` is whether the
/// backend started with computer use on; the engine is wired at startup, so
/// an install or removal takes effect after a restart (`restart_needed`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerUsePluginStatus {
    pub state: ComputerUsePluginState,
    pub active: bool,
    pub restart_needed: bool,
    /// `COMPUTER_USE_ENABLED=false`: installing changes nothing until it is
    /// unset.
    pub turned_off: bool,
    /// The install or removal running now in the background.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy: Option<ComputerUsePluginAction>,
    /// Why the last install or removal failed, for the person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// The engine release an install downloads (its git tag).
    pub release: String,
    /// The git repository the engine release comes from.
    pub source: String,
}

/// `GET /api/webchat/v2/computer-use/plugin` (operator only).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerUsePluginRequest {}

/// Output: [`ComputerUsePluginStatus`].
pub const COMPUTER_USE_PLUGIN_VIEW: ProductView<ComputerUsePluginRequest, Value> =
    ProductView::unpaginated("computer_use.plugin");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerUsePluginAction {
    Install,
    Remove,
}

/// `POST /api/webchat/v2/computer-use/plugin` (operator only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerUsePluginCommandRequest {
    pub action: ComputerUsePluginAction,
}

pub const COMPUTER_USE_PLUGIN_COMMAND_ID: &str = "computer_use.plugin";
/// Output: [`ComputerUsePluginStatus`] after the action.
pub const COMPUTER_USE_PLUGIN_COMMAND: ProductSurfaceCommandDescriptor<
    ComputerUsePluginCommandRequest,
    Value,
> = ProductSurfaceCommandDescriptor::new(COMPUTER_USE_PLUGIN_COMMAND_ID);

/// Installs and removes the Computer Use plugin's engine on the backend's
/// machine. Implemented by `ironclaw_computer_use`, called by
/// `ironclaw_assistant`'s computer-use surface. `install`/`remove` start the
/// work in the background and answer at once (`busy`); an error is a refusal
/// to start, a sentence the person can read.
#[async_trait]
pub trait ComputerUsePluginHost: Send + Sync {
    fn status(&self) -> ComputerUsePluginStatus;
    async fn install(&self) -> Result<ComputerUsePluginStatus, String>;
    async fn remove(&self) -> Result<ComputerUsePluginStatus, String>;
}
