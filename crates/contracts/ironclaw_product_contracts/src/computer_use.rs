//! Computer use across the product boundary: the session view and control
//! descriptors behind the WebUI routes, and the [`ComputerUseSessions`] port.
//!
//! The port is declared here because its caller and its implementor sit on
//! opposite sides of a boundary product may not cross: `ironclaw_assistant`
//! (approval-gated tools, the Stop hook, the routes) calls it, and
//! `ironclaw_computer_use` (a `runtimes` crate over the MCP lane, which
//! product must not name) implements it. A session belongs to one (tenant,
//! user, thread), so a caller only ever reads or controls its own.

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_host_api::resource::ResourceScope;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::descriptors::{ProductSurfaceCommandDescriptor, ProductView};

/// Capability ids are `computer_use.<engine>.<tool>` (so an approval, a
/// per-tool permission or "always allow" belongs to one engine, and a call
/// approved for one engine never runs on another); model tool names are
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

/// A server tool as its `tools/list` defines it, and the engine offering it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComputerUseToolSpec {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    /// The engine id the host stamped on it when it loaded the engine (not
    /// part of the engine's own catalog).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    /// The installed build of that engine (a plugin generation), when the
    /// host knows it: a call bound to it is refused once another build of
    /// the same engine replaced it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    /// Whether a call only reads the screen or acts on it, as the host
    /// decided when it loaded the engine (from the catalog's MCP
    /// `annotations.readOnlyHint` and its own deny list). Never read from a
    /// catalog or a wire document: anything not decided by the host is
    /// [`ComputerUseToolEffect::Act`].
    #[serde(skip)]
    pub effect: ComputerUseToolEffect,
}

/// What a computer-use tool does to the desktop. A `Read` tool runs without
/// asking unless the person set it to ask each time (a Disabled one is
/// refused, and Stop, take over and an engine switch refuse it too); an
/// `Act` tool is approved, and refused on a read-only thread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ComputerUseToolEffect {
    /// Reads what is on screen (windows, the accessibility tree, a
    /// screenshot); changes nothing.
    Read,
    /// Clicks, types, launches, writes: anything else. The default, so a
    /// tool nobody classified asks first.
    #[default]
    Act,
}

impl ComputerUseToolSpec {
    /// A call of it only reads the screen.
    pub fn reads_only(&self) -> bool {
        self.effect == ComputerUseToolEffect::Read
    }

    /// The engine this tool was offered from, when the host stamped one:
    /// what a call of it is bound to.
    pub fn binding(&self) -> Option<ComputerUseEngineBinding> {
        Some(ComputerUseEngineBinding {
            engine: self.engine.clone()?,
        })
    }
}

/// The engine a call was offered and approved for. The lane refuses the
/// call on any other engine.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ComputerUseEngineBinding {
    pub engine: String,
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
    /// The tools of the engine attached now (empty when none is). Read
    /// fresh by every run and every CLI turn, so an engine installed,
    /// switched or removed takes effect without a restart.
    fn tools(&self) -> Arc<[ComputerUseToolSpec]>;
    /// One sentence for the system prompt (and the CLI bridge's MCP
    /// instructions) while an engine is attached: what computer use is for
    /// and which tool to start with. The engine's full guide reaches the
    /// agent with the first result of each session instead.
    fn pointer(&self) -> Option<String>;
    /// Run one already-approved tool call in the session of `scope`'s
    /// thread, on `engine` (the build the tool was offered and approved
    /// for; another engine or build attached now refuses it). Returns the
    /// model-visible document.
    async fn call_tool(
        &self,
        scope: ResourceScope,
        engine: Option<&ComputerUseEngineBinding>,
        tool: &str,
        input: Value,
    ) -> Value;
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
    /// The refusal a call of `tool` in `session` gets now whatever its
    /// approval says (an acting tool on a thread set to read-only), as the
    /// model-visible document [`Self::call_tool`] would answer; `None` when
    /// the call may go on to be approved. Asked before a person is asked, so
    /// nobody approves a call that cannot run; `call_tool` still refuses on
    /// its own authority.
    fn refusal_before_approval(&self, _session: &ComputerUseSession, _tool: &str) -> Option<Value> {
        None
    }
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

/// Output: `{"enabled", "session": {state, processRunning, readOnly, ...}, "frame":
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
    /// This thread may only read the screen: every acting tool is refused
    /// (`read_only`) until it is turned off. Kept across backend restarts.
    ReadOnlyOn,
    /// Let this thread act again.
    ReadOnlyOff,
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
/// ended, last_failure, human_has_control, stopping, read_only, watchable}]}`.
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
    /// On Linux: the desktop session the engine would see. Absent elsewhere
    /// (and from older backends, which never checked it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linux: Option<ComputerUseLinuxDesktop>,
}

impl ComputerUseReadiness {
    /// The engine is present and, on macOS, both permissions are granted;
    /// on Linux, there is a desktop session and any helper it needs is
    /// loaded.
    pub fn ready(&self) -> bool {
        let permitted = |state| {
            matches!(
                state,
                ComputerUsePermissionState::Granted | ComputerUsePermissionState::NotApplicable
            )
        };
        self.platform != ComputerUsePlatform::Unsupported
            && self.engine == ComputerUseEngineState::Present
            && permitted(self.accessibility)
            && permitted(self.screen_recording)
            && self
                .linux
                .as_ref()
                .is_none_or(ComputerUseLinuxDesktop::ready)
    }

    /// What the person can do about a Linux desktop that is not ready, in
    /// words for them; `None` when nothing on the desktop side is missing.
    pub fn linux_guidance(&self) -> Option<&'static str> {
        let linux = self.linux.as_ref()?;
        if linux.display_server == ComputerUseDisplayServer::None {
            return Some(
                "no desktop session: start ZLO from a logged-in desktop (Wayland or X11) so the engine can see windows",
            );
        }
        match linux.wayland_helper {
            ComputerUseWaylandHelper::Missing => Some(
                "install the GNOME Wayland helper (install the Computer Use plugin again), then log out and back in",
            ),
            ComputerUseWaylandHelper::NotLoaded => Some(
                "the GNOME Wayland helper is installed but not loaded: log out and back in (or enable winrects@cua in Extensions)",
            ),
            ComputerUseWaylandHelper::Unsupported => Some(
                "this GNOME Shell (50 or newer) cannot run the Wayland helper: winrects@cua refuses GNOME 50+ for session safety, so logging out and back in will not enable it — switch to the Open Computer Use engine in Settings → Plugins, or wait for the helper to support GNOME 50+",
            ),
            ComputerUseWaylandHelper::NotNeeded | ComputerUseWaylandHelper::Active => None,
        }
    }
}

/// A Linux desktop session as computer use sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerUseLinuxDesktop {
    pub display_server: ComputerUseDisplayServer,
    /// The desktop is GNOME (`XDG_CURRENT_DESKTOP`).
    pub gnome: bool,
    /// GNOME Shell on Wayland hides window geometry from other programs;
    /// the engine reads it through a Shell extension it ships.
    pub wayland_helper: ComputerUseWaylandHelper,
}

impl ComputerUseLinuxDesktop {
    pub fn ready(&self) -> bool {
        self.display_server != ComputerUseDisplayServer::None
            && matches!(
                self.wayland_helper,
                ComputerUseWaylandHelper::NotNeeded | ComputerUseWaylandHelper::Active
            )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerUseDisplayServer {
    Wayland,
    X11,
    /// No display in the backend's environment: a headless or SSH session.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerUseWaylandHelper {
    /// Not GNOME on Wayland, or the engine ships no helper.
    NotNeeded,
    /// Installed and loaded by GNOME Shell (or loaded state unknowable).
    Active,
    /// Installed, but GNOME Shell has not loaded it: log out and back in.
    NotLoaded,
    Missing,
    /// GNOME Shell 50 or newer, which the helper refuses to run on for
    /// session safety: no install or login makes it load.
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerUsePlatform {
    Macos,
    Linux,
    Windows,
    /// No computer-use engine exists for this operating system.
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
    /// Shipped inside the app bundle or named by `COMPUTER_USE_ENGINE_DIR`:
    /// not installed, switched or removed from here.
    BuiltIn,
    /// A Computer Use plugin's engine is installed and attached.
    Installed,
    /// Neither: Install downloads an engine's pinned release.
    NotInstalled,
    /// No computer-use engine exists for this operating system.
    Unsupported,
}

/// One engine ZLO offers as a Computer Use plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerUseEngineOffer {
    /// The engine id (`open-computer-use`, `cua-driver`).
    pub engine: String,
    pub name: String,
    pub summary: String,
    /// The release an install downloads (its git tag).
    pub release: String,
    /// The git repository the release comes from.
    pub source: String,
    /// It ships a package for this backend's operating system and CPU.
    pub available: bool,
    /// It is the engine installed on this backend.
    pub installed: bool,
    /// The version running, when it is the attached engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The attached engine came from an older release than the one offered
    /// (shipped with ZLO, or published since in `source`): Install again to
    /// update.
    #[serde(default)]
    pub update_available: bool,
}

/// The Computer Use plugins on the backend's machine. `active` is whether an
/// engine is attached now; installing, switching and removing take effect at
/// once, so `restart_needed` is always false (kept for older clients).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerUsePluginStatus {
    pub state: ComputerUsePluginState,
    pub active: bool,
    #[serde(default)]
    pub restart_needed: bool,
    /// `COMPUTER_USE_ENABLED=false`: installing changes nothing until it is
    /// unset.
    pub turned_off: bool,
    /// The install or removal running now in the background.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy: Option<ComputerUsePluginAction>,
    /// The engine that install is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy_engine: Option<String>,
    /// Why the last install or removal failed, for the person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// The release of the attached engine (else the default engine's).
    pub release: String,
    /// The git repository that release comes from.
    pub source: String,
    /// The attached engine's id and name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_name: Option<String>,
    /// Every engine on offer, in the order to list them.
    #[serde(default)]
    pub engines: Vec<ComputerUseEngineOffer>,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerUsePluginCommandRequest {
    pub action: ComputerUsePluginAction,
    /// The engine to install (switching to it); the default engine when
    /// omitted. Ignored by Remove.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
}

pub const COMPUTER_USE_PLUGIN_COMMAND_ID: &str = "computer_use.plugin";
/// Output: [`ComputerUsePluginStatus`] after the action.
pub const COMPUTER_USE_PLUGIN_COMMAND: ProductSurfaceCommandDescriptor<
    ComputerUsePluginCommandRequest,
    Value,
> = ProductSurfaceCommandDescriptor::new(COMPUTER_USE_PLUGIN_COMMAND_ID);

/// Installs, switches and removes the Computer Use plugins' engines on the
/// backend's machine. Implemented by `ironclaw_computer_use`, called by
/// `ironclaw_assistant`'s computer-use surface. `install`/`remove` start the
/// work in the background and answer at once (`busy`); an error is a refusal
/// to start, a sentence the person can read.
#[async_trait]
pub trait ComputerUsePluginHost: Send + Sync {
    fn status(&self) -> ComputerUsePluginStatus;
    /// Install `engine` (the default one when `None`), replacing the
    /// engine installed now.
    async fn install(&self, engine: Option<&str>) -> Result<ComputerUsePluginStatus, String>;
    async fn remove(&self) -> Result<ComputerUsePluginStatus, String>;
    /// Look for newer engine releases than the ones on offer (in the
    /// engines' own repositories), so the next [`Self::status`] lists them
    /// and an installed engine shows `update_available`. Bounded and cached
    /// by the host; never a failure (without an answer the releases known
    /// already stay on offer).
    async fn check_for_updates(&self) {}
}
