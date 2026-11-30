//! The session layer the Hermes plugin added over the bare server: one
//! process per thread (element indices live in it), Stop, take over / hand
//! back, idle reaping, the latest frame, and around every call what the live
//! view needs (activity, pointer, the target window, the agent's screenshot)
//! plus the trace line. Calls on one session are serialised; Stop aborts the
//! call in flight and kills its process.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use ironclaw_host_api::ids::{TenantId, ThreadId};
use ironclaw_product_contracts::computer_use::{
    COMPUTER_USE_RESULT_FRAME, ComputerUseEngineBinding, ComputerUseSession, ComputerUseToolSpec,
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::capture::{Capture, Refusal};
use crate::config::{ComputerUseConfig, EngineSource};
use crate::cursor::CursorFile;
use crate::cursor::{CursorWatch, pointer_before, pointer_kind};
use crate::engine::{Engine, EnginePlatform};
use crate::error::ComputerUseError;
use crate::frame::{Frame, split_content};
use crate::leftovers::Leftovers;
use crate::live::{Desk, Live, QUIET, WindowTarget, describe, desk, now_ms};
use crate::private_dir::{CURSOR_DIR, PrivateDir, PrivateDirRemover, current_uid};
use crate::stdio::StdioServer;
use crate::target::TargetState;
use crate::windows::find_window;

/// Why a call did not run, or did not finish. Model-visible codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalCode {
    /// Stop was pressed before the call.
    Cancelled,
    /// Stop was pressed while the call ran; its effect is unknown.
    #[serde(rename = "cancelled")]
    CancelledInFlight,
    /// The user took over the desktop.
    HumanHasControl,
    Timeout,
    Unavailable,
    UnknownTool,
    /// Too many live sessions.
    Busy,
    /// No engine is installed (or computer use is turned off).
    NotInstalled,
    /// The engine was switched since this thread last used computer use.
    EngineChanged,
    /// The engine was switched while this action ran.
    #[serde(rename = "engine_changed")]
    EngineChangedInFlight,
}

impl RefusalCode {
    fn message(self) -> &'static str {
        match self {
            Self::Cancelled => {
                "The user pressed Stop in the computer-use viewer. Stop driving the desktop and tell them where you got to."
            }
            Self::CancelledInFlight => {
                "Stopped: the turn was interrupted or the user pressed Stop while this action was running. Whether it took effect is unknown; read the app's state again to check."
            }
            Self::HumanHasControl => {
                "The user has taken over the desktop. Wait until they hand it back; do not retry now."
            }
            Self::Timeout => {
                "The computer-use engine did not answer in time; the outcome is unknown. Read the app's state again before retrying."
            }
            Self::Unavailable => "Computer Use is unavailable right now.",
            Self::UnknownTool => {
                "That computer-use tool does not exist. The engine may have been switched: use the computer_use tools you are offered now, starting with a fresh read of the app's state."
            }
            Self::Busy => "Too many computer-use sessions are open; try again later.",
            Self::NotInstalled => {
                "Computer use is not set up on this computer. Tell the user they can install it in Settings → Plugins → Computer Use."
            }
            Self::EngineChanged => {
                "The computer-use engine was switched, so nothing from before carries over (element references, window ids). This action did not run. Read the app's state again with the computer_use tools you are offered now."
            }
            Self::EngineChangedInFlight => {
                "The computer-use engine was switched while this action ran: whether it took effect is unknown. Read the app's state again with the computer_use tools you are offered now before doing anything else."
            }
        }
    }

    /// The viewer's status for a call that ended this way.
    fn viewer_status(self) -> &'static str {
        match self {
            Self::CancelledInFlight | Self::Timeout | Self::EngineChangedInFlight => "unknown",
            Self::Cancelled | Self::HumanHasControl | Self::Busy | Self::EngineChanged => "refused",
            Self::Unavailable | Self::UnknownTool | Self::NotInstalled => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComputerUseOutcome {
    /// The server answered. `is_error` is the tool's own failure flag.
    Completed {
        text: String,
        is_error: bool,
        frame_seq: Option<u64>,
    },
    Refused(RefusalCode),
}

impl ComputerUseOutcome {
    /// The model-visible document. A failed action says so in the server's
    /// own words; screenshots stay host-side unless the caller attaches them.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Completed {
                text,
                is_error: false,
                frame_seq,
            } => match frame_seq {
                // The host strips the frame number before the model sees it.
                Some(seq) => json!({"ok": true, "result": text, COMPUTER_USE_RESULT_FRAME: seq}),
                None => json!({"ok": true, "result": text}),
            },
            Self::Completed {
                text,
                is_error: true,
                ..
            } => {
                let text = if text.is_empty() {
                    "The action failed."
                } else {
                    text
                };
                json!({"ok": false, "code": "action_failed", "error": text})
            }
            Self::Refused(code) => json!({"ok": false, "code": code, "error": code.message()}),
        }
    }

    fn code(&self) -> Option<&'static str> {
        match self {
            Self::Completed { .. } => None,
            Self::Refused(RefusalCode::Cancelled | RefusalCode::CancelledInFlight) => {
                Some("cancelled")
            }
            Self::Refused(RefusalCode::HumanHasControl) => Some("human_has_control"),
            Self::Refused(RefusalCode::Timeout) => Some("timeout"),
            Self::Refused(RefusalCode::Unavailable) => Some("unavailable"),
            Self::Refused(RefusalCode::UnknownTool) => Some("unknown_tool"),
            Self::Refused(RefusalCode::Busy) => Some("busy"),
            Self::Refused(RefusalCode::NotInstalled) => Some("not_installed"),
            Self::Refused(RefusalCode::EngineChanged | RefusalCode::EngineChangedInFlight) => {
                Some("engine_changed")
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    None,
    Idle,
    Running,
    TakenOver,
    Stopped,
}

/// What the session route shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStatus {
    pub state: SessionState,
    pub process_running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_activity_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
}

impl SessionStatus {
    fn none(taken_over: bool) -> Self {
        Self {
            state: if taken_over {
                SessionState::TakenOver
            } else {
                SessionState::None
            },
            process_running: false,
            current_tool: None,
            last_tool: None,
            last_activity_ms: None,
            frame_seq: None,
            app: None,
            window: None,
        }
    }
}

#[derive(Default)]
struct Flags {
    last_used: Option<Instant>,
    last_activity_ms: Option<i64>,
    current_tool: Option<String>,
    last_tool: Option<String>,
    process_running: bool,
    target: TargetState,
    frame: Option<Arc<Frame>>,
    next_frame_seq: u64,
    /// The newest frames and the tool result each one belongs to, for the
    /// model (it keeps the last [`MODEL_FRAMES`] screenshots in context).
    recent: std::collections::VecDeque<(Arc<Frame>, Option<String>)>,
    /// The last `get_app_state` text, to tell the model a re-read changed
    /// nothing instead of handing it the same tree again.
    last_state: Option<String>,
    /// The engine's guide went out with an earlier result of this session.
    guided: bool,
}

/// Said instead of a `get_app_state` tree identical to the previous one.
const STATE_UNCHANGED: &str = "(no accessibility tree changes since your last get_app_state: that tree and its element indexes are still current. Do not read the state again; act on it with click, type_text, press_key or scroll, or answer from what you already have.)";

/// Screenshots a model keeps in context, newest first (Hermes keeps 3).
pub(crate) const MODEL_FRAMES: usize = 3;

/// What a Stop holds: one person's session of a thread (their Stop button),
/// or the whole thread (its run was stopped).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum StopKey {
    Session(ComputerUseSession),
    Thread(TenantId, ThreadId),
}

impl StopKey {
    /// The two Stops that hold `key`.
    fn holding(key: &ComputerUseSession) -> [StopKey; 2] {
        [
            StopKey::Session(key.clone()),
            StopKey::Thread(key.tenant_id.clone(), key.thread_id.clone()),
        ]
    }
}

/// Session ids rise, so the live view can tell a newer session from an
/// older one's late write.
static NEXT_SESSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// How long the turn-ended notification may take to write; a stuck engine
/// is ended instead.
const TURN_ENDED_TIMEOUT: Duration = Duration::from_secs(2);

/// Screenshot numbers, rising across every session of the process.
static NEXT_FRAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

struct Session {
    /// This session's id (its live-view entry belongs to it).
    id: u64,
    /// Held for the whole call: calls on one thread run one at a time.
    server: tokio::sync::Mutex<Option<StdioServer>>,
    flags: Mutex<Flags>,
    /// Bumped by Stop; a call in flight watches it.
    stop: watch::Sender<u64>,
    /// Out of the map for good (its engine was replaced or removed): no call
    /// may start or reach its process again. Set before `stop` is bumped.
    retired: std::sync::atomic::AtomicBool,
    /// The native cursor's observation file for this session's process;
    /// `None` when there is no private cursor directory.
    cursor_file: Option<CursorFile>,
    /// The engine this session's process runs. A session never changes
    /// engines: switching retires it and the next call starts a fresh one.
    /// Declared last, so its lease outlives the process (`server` drops
    /// first and kills it).
    engine: Arc<Engine>,
}

impl Session {
    fn new(engine: Arc<Engine>, cursor_file: Option<CursorFile>) -> Self {
        Self {
            engine,
            id: NEXT_SESSION.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
            retired: std::sync::atomic::AtomicBool::new(false),
            server: tokio::sync::Mutex::new(None),
            flags: Mutex::new(Flags::default()),
            stop: watch::Sender::new(0),
            cursor_file,
        }
    }

    fn flags(&self) -> MutexGuard<'_, Flags> {
        self.flags.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn retired(&self) -> bool {
        self.retired.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn status(&self, stopped: bool, taken_over: bool) -> SessionStatus {
        let flags = self.flags();
        let state = if stopped {
            SessionState::Stopped
        } else if taken_over {
            SessionState::TakenOver
        } else if flags.current_tool.is_some() {
            SessionState::Running
        } else {
            SessionState::Idle
        };
        let non_empty = |text: &str| (!text.is_empty()).then(|| text.to_string());
        SessionStatus {
            state,
            process_running: flags.process_running,
            current_tool: flags.current_tool.clone(),
            last_tool: flags.last_tool.clone(),
            last_activity_ms: flags.last_activity_ms,
            frame_seq: flags.frame.as_ref().map(|frame| frame.seq),
            app: non_empty(&flags.target.bundle),
            window: non_empty(&flags.target.title),
        }
    }

    fn idle_for(&self, config: &ComputerUseConfig) -> bool {
        let flags = self.flags();
        flags.current_tool.is_none()
            && flags
                .last_used
                .is_none_or(|at| at.elapsed() >= config.idle_reap)
    }

    /// This session's own variables, as the engine's package names them:
    /// its cursor positions land in its own file, and it skips screenshots
    /// a model that cannot see them would never read.
    fn server_env(&self, images: bool) -> Vec<(String, String)> {
        let names = &self.engine.session_env;
        let mut env = Vec::new();
        if let (Some(name), Some(cursor_file)) = (&names.cursor_observation_file, &self.cursor_file)
        {
            env.push((name.clone(), cursor_file.path().display().to_string()));
        }
        if let Some(name) = &names.action_screenshots {
            env.push((name.clone(), if images { "1" } else { "0" }.to_string()));
        }
        env
    }

    /// The engine's guide, once per session, ahead of its first result.
    fn with_guide(&self, text: String) -> String {
        let mut flags = self.flags();
        if flags.guided {
            return text;
        }
        flags.guided = true;
        format!(
            "[Computer use guide for {} — read once, it applies to every computer_use tool]\n{}\n[End of guide]\n\n{text}",
            self.engine.name(),
            self.engine.guidance()
        )
    }
}

/// Clears `current_tool` however the call ends (including a dropped future).
struct RunningMark<'a>(&'a Session);

impl Drop for RunningMark<'_> {
    fn drop(&mut self) {
        let mut flags = self.0.flags();
        flags.last_tool = flags.current_tool.take();
        flags.last_used = Some(Instant::now());
    }
}

/// Cut `text` to at most `limit` bytes on a char boundary.
fn bounded(mut text: String, limit: usize) -> String {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit.saturating_sub(32);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str("\n[output truncated]");
    text
}

fn safe_file_name(key: &ComputerUseSession) -> String {
    let raw = format!("{}_{}_{}", key.tenant_id, key.user_id, key.thread_id);
    let safe: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let tail: String = safe
        .chars()
        .rev()
        .take(80)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("cursor-{tail}.json")
}

/// What the host knows about its engine.
struct Attachment {
    source: AttachmentSource,
    /// The engine attached now, if any.
    engine: Option<Arc<Engine>>,
    /// The plugin generation `current` named when the attachment was last
    /// decided (whether it loaded or not), so an unchanged `current` costs
    /// one small file read and a broken package is not reloaded every call.
    seen: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttachmentSource {
    TurnedOff,
    BuiltIn,
    Plugin,
}

/// Every computer-use session of this host, and the engine they run. The
/// engine can be attached, switched and detached while the backend runs
/// (the Computer Use plugin does it); sessions of an engine that was
/// replaced end on their next call.
pub struct ComputerUse {
    config: ComputerUseConfig,
    platform: Option<EnginePlatform>,
    attachment: RwLock<Attachment>,
    sessions: Mutex<HashMap<ComputerUseSession, Arc<Session>>>,
    /// Threads whose session was retired by an engine switch: their next
    /// call is refused once with `EngineChanged`.
    switched: Mutex<std::collections::HashSet<ComputerUseSession>>,
    /// When Stop was pressed, per thread: the hold belongs to the thread,
    /// not to an engine's session, so a switch never cuts it short. Written
    /// under the sessions lock, with admission and retirement.
    stops: Mutex<HashMap<StopKey, Instant>>,
    pub(crate) live: Arc<Live>,
    capture: Arc<Capture>,
    /// The validated, descriptor-held cursor directory, if any.
    cursor_dir: Option<Arc<PrivateDir>>,
    /// Cursor files whose delete failed, retried by sweeps (fd-relative).
    cursor_leftovers: Arc<Leftovers>,
}

impl ComputerUse {
    /// From the environment: the host settings, and the engine bundled into
    /// the app, named by `COMPUTER_USE_ENGINE_DIR`, or installed by the
    /// Computer Use plugin under `config.zlo_home`. Malformed settings fail;
    /// no engine just leaves computer use waiting for an install.
    pub fn from_env(config: ComputerUseConfig) -> Result<Self, ComputerUseError> {
        let platform = EnginePlatform::current();
        let source = crate::config::engine_source(
            |name| std::env::var(name).ok(),
            crate::config::bundled_engine_dir(),
            config.zlo_home.as_deref(),
            platform,
        )?;
        Ok(Self::from_source(config, platform, source))
    }

    /// This backend's computer use: host settings from the environment, the
    /// private folders and the plugin's engines under `zlo_home` (the
    /// host-resolved ZLO data folder, never derived here), and the engine
    /// bundled, named or installed. Built whether or not an engine exists, so
    /// one can be installed while the backend runs. `desktop` says the
    /// deployment is one person's own machine: a backend serving several
    /// people never attaches or installs an engine (it would drive the
    /// host's desktop as the backend's OS user, for all of them).
    pub fn for_host(
        zlo_home: Option<std::path::PathBuf>,
        desktop: bool,
    ) -> Result<Self, ComputerUseError> {
        let mut config = ComputerUseConfig::from_env()?;
        config.zlo_home = zlo_home;
        if !desktop {
            return Ok(Self::from_source(
                config,
                EnginePlatform::current(),
                EngineSource::TurnedOff,
            ));
        }
        Self::from_env(config)
    }

    /// No engine yet; the plugin can attach one under `config.zlo_home`.
    pub fn new(config: ComputerUseConfig) -> Self {
        Self::from_source(config, EnginePlatform::current(), EngineSource::Plugin)
    }

    /// `engine` attached for good, as a bundled engine is.
    pub fn from_engine(config: ComputerUseConfig, engine: Engine) -> Self {
        Self::from_source(
            config,
            EnginePlatform::current(),
            EngineSource::BuiltIn(Box::new(engine)),
        )
    }

    fn from_source(
        config: ComputerUseConfig,
        platform: Option<EnginePlatform>,
        source: EngineSource,
    ) -> Self {
        let live = Arc::new(Live::new(config.live_preview));
        let capture = Arc::new(Capture::new(config.zlo_home.as_deref()));
        let cursor_dir = config.zlo_home.as_deref().and_then(|zlo_home| {
            PrivateDir::open(zlo_home, &CURSOR_DIR, current_uid())
                .map(Arc::new)
                .map_err(|error| {
                    tracing::debug!(%error, "computer-use cursor directory refused; cursor following off");
                })
                .ok() // silent-ok: cursor following is optional; the refusal is traced above
        });
        let cursor_leftovers = Arc::new(match &cursor_dir {
            Some(dir) => {
                Leftovers::with_default_backoff(Arc::new(PrivateDirRemover(Arc::clone(dir))))
            }
            None => Leftovers::new(),
        });
        let attachment = match source {
            EngineSource::TurnedOff => Attachment {
                source: AttachmentSource::TurnedOff,
                engine: None,
                seen: None,
            },
            EngineSource::BuiltIn(engine) => Attachment {
                source: AttachmentSource::BuiltIn,
                engine: Some(Arc::new(*engine)),
                seen: None,
            },
            EngineSource::Plugin => {
                let (engine, seen) = match (config.zlo_home.as_deref(), platform) {
                    (Some(home), Some(platform)) => {
                        let seen = crate::plugin::current_generation(home);
                        let engine = seen.as_deref().and_then(|generation| {
                            crate::plugin::open_generation(home, generation, platform)
                        });
                        (engine.map(Arc::new), seen)
                    }
                    _ => (None, None),
                };
                Attachment {
                    source: AttachmentSource::Plugin,
                    engine,
                    seen,
                }
            }
        };
        Self {
            config,
            platform,
            attachment: RwLock::new(attachment),
            sessions: Mutex::new(HashMap::new()),
            switched: Mutex::new(std::collections::HashSet::new()),
            stops: Mutex::new(HashMap::new()),
            live,
            capture,
            cursor_dir,
            cursor_leftovers,
        }
    }

    pub fn config(&self) -> &ComputerUseConfig {
        &self.config
    }

    /// The platform engines are chosen for; `None` where none exists.
    pub fn platform(&self) -> Option<EnginePlatform> {
        self.platform
    }

    fn attachment(&self) -> std::sync::RwLockReadGuard<'_, Attachment> {
        self.attachment
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The engine attached now.
    pub fn attached(&self) -> Option<Arc<Engine>> {
        self.attachment().engine.clone()
    }

    /// Bundled or named by `COMPUTER_USE_ENGINE_DIR`: the plugin leaves it be.
    pub fn built_in(&self) -> bool {
        self.attachment().source == AttachmentSource::BuiltIn
    }

    /// `COMPUTER_USE_ENABLED=false`.
    pub fn turned_off(&self) -> bool {
        self.attachment().source == AttachmentSource::TurnedOff
    }

    /// The system-prompt sentence while an engine is attached (following
    /// an install, switch or removal by another backend on this ZLO home).
    pub fn pointer(&self) -> Option<String> {
        self.refresh_from_disk();
        self.attached().map(|engine| engine.pointer().to_string())
    }

    /// The attached engine's tools; empty when none is. Read by every run,
    /// so it follows `current` like [`Self::pointer`].
    pub fn tools(&self) -> Arc<[ComputerUseToolSpec]> {
        self.refresh_from_disk();
        self.attached().map_or_else(
            || Arc::from(Vec::new()),
            |engine| Arc::clone(engine.tools()),
        )
    }

    /// Follow the plugin's `current`: attach the generation it names (the
    /// plugin installed or switched it, here or in another backend sharing
    /// this ZLO home), or none once it is cleared. The one place a plugin
    /// engine is published: the generation is loaded and leased outside the
    /// lock, then published only if `current` still names it, so a slow
    /// reader can never bring back an engine that was switched or removed
    /// meanwhile. Sessions of the engine replaced are retired at once.
    /// Cheap when nothing changed: one small file read.
    pub(crate) fn refresh_from_disk(&self) {
        let (Some(home), Some(platform)) = (self.config.zlo_home.as_deref(), self.platform) else {
            return;
        };
        let seen = {
            let attachment = self.attachment();
            if attachment.source != AttachmentSource::Plugin {
                return;
            }
            attachment.seen.clone()
        };
        let current = crate::plugin::current_generation(home);
        if current == seen {
            return;
        }
        let loaded = current
            .as_deref()
            .and_then(|generation| crate::plugin::open_generation(home, generation, platform));
        {
            let mut attachment = self
                .attachment
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            if attachment.seen == current || crate::plugin::current_generation(home) != current {
                // Another reader decided it, or `current` moved on: the next
                // refresh follows it.
                return;
            }
            attachment.seen = current;
            attachment.engine = loaded.map(Arc::new);
        };
        self.retire_other_engines();
    }

    /// Retire every session not on the engine attached now (read under the
    /// sessions lock, so a slower refresh can never retire a newer engine's
    /// sessions): out of the map and marked, so no call may reach its process
    /// again; then its call in flight is aborted, its process dies (now, or
    /// as the aborted call lets go of it), and its thread's next call is told
    /// the engine changed.
    fn retire_other_engines(&self) {
        let (stale, attached) = {
            let mut sessions = self.sessions();
            let attached = self.attached();
            let keys: Vec<ComputerUseSession> = sessions
                .iter()
                .filter(|(_, session)| {
                    attached
                        .as_ref()
                        .is_none_or(|engine| !Arc::ptr_eq(engine, &session.engine))
                })
                .map(|(key, _)| key.clone())
                .collect();
            let stale: Vec<(ComputerUseSession, Arc<Session>)> = keys
                .into_iter()
                .filter_map(|key| sessions.remove(&key).map(|session| (key, session)))
                .collect();
            for (_, session) in &stale {
                session
                    .retired
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            (stale, attached)
        };
        if stale.is_empty() {
            return;
        }
        if attached.is_some() {
            self.switched()
                .extend(stale.iter().map(|(key, _)| key.clone()));
        }
        for (key, session) in stale {
            self.retire(&key, &session);
        }
    }

    /// The rest of retiring `session` (already out of the map and marked),
    /// with no state lock held.
    fn retire(&self, key: &ComputerUseSession, session: &Session) {
        session
            .retired
            .store(true, std::sync::atomic::Ordering::SeqCst);
        session.stop.send_modify(|epoch| *epoch += 1);
        self.live.ended(key, session.id);
        // Idle: its process goes now. Busy: the call in flight is aborted by
        // `stop` and drops the process as it unwinds.
        if let Ok(mut slot) = session.server.try_lock() {
            drop(slot.take());
        }
        if let Some(cursor_file) = &session.cursor_file {
            self.cursor_leftovers.remove_soon(&cursor_file.path());
        }
    }

    fn stops(&self) -> MutexGuard<'_, HashMap<StopKey, Instant>> {
        self.stops.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A Stop holds `key` (its own, or its whole thread's) and was made
    /// less than the hold time ago.
    fn stopped(&self, key: &ComputerUseSession) -> bool {
        let mut stops = self.stops();
        let hold = self.config.stop_hold;
        stops.retain(|_, at| at.elapsed() < hold);
        StopKey::holding(key)
            .iter()
            .any(|stop| stops.contains_key(stop))
    }

    /// Record a Stop before any session is looked up, so one made between
    /// two engines' sessions is held too.
    fn record_stop(&self, stop: StopKey) {
        self.stops().insert(stop, Instant::now());
    }

    fn switched(&self) -> MutexGuard<'_, std::collections::HashSet<ComputerUseSession>> {
        self.switched.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sessions(&self) -> MutexGuard<'_, HashMap<ComputerUseSession, Arc<Session>>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn existing(&self, key: &ComputerUseSession) -> Option<Arc<Session>> {
        self.sessions().get(key).cloned()
    }

    fn taken_over(&self, key: &ComputerUseSession) -> bool {
        self.live.lease(&desk(key)).0
    }

    /// The session for `key` on `engine`, created if there is room, while
    /// `engine` is still the one attached (checked under the sessions lock,
    /// so a switch either retires the session made here or refuses it). A
    /// session of another engine found for `key` (a switch not yet followed
    /// by its retire) is retired here, and the call refused. Idle sessions
    /// are reaped first; their processes die when the last handle drops.
    fn session(
        &self,
        key: &ComputerUseSession,
        engine: &Arc<Engine>,
    ) -> Result<Arc<Session>, RefusalCode> {
        let mut ended: Vec<(ComputerUseSession, Arc<Session>)> = Vec::new();
        let result = self.admit(key, engine, &mut ended);
        // Viewer and file cleanup with no sessions lock held: the live view
        // takes its own lock, and reads sessions under it.
        for (old_key, session) in ended {
            if session.retired.load(std::sync::atomic::Ordering::SeqCst) {
                self.retire(&old_key, &session);
            } else {
                self.live.ended(&old_key, session.id);
                if let Some(cursor_file) = &session.cursor_file {
                    self.cursor_leftovers.remove_soon(&cursor_file.path());
                }
            }
        }
        result
    }

    fn admit(
        &self,
        key: &ComputerUseSession,
        engine: &Arc<Engine>,
        ended: &mut Vec<(ComputerUseSession, Arc<Session>)>,
    ) -> Result<Arc<Session>, RefusalCode> {
        let mut sessions = self.sessions();
        if !self
            .attached()
            .is_some_and(|attached| Arc::ptr_eq(&attached, engine))
        {
            return Err(RefusalCode::EngineChanged);
        }
        if let Some(session) = sessions.get(key) {
            if Arc::ptr_eq(&session.engine, engine) {
                return Ok(Arc::clone(session));
            }
            if let Some(stale) = sessions.remove(key) {
                stale
                    .retired
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                ended.push((key.clone(), stale));
            }
            return Err(RefusalCode::EngineChanged);
        }
        // Retry any cursor file an earlier delete left behind.
        self.cursor_leftovers.sweep();
        let idle: Vec<ComputerUseSession> = sessions
            .iter()
            .filter(|(_, session)| session.idle_for(&self.config))
            .map(|(key, _)| key.clone())
            .collect();
        for idle_key in idle {
            if let Some(session) = sessions.remove(&idle_key) {
                ended.push((idle_key, session));
            }
        }
        if sessions.len() >= self.config.max_sessions {
            return Err(RefusalCode::Busy);
        }
        let cursor_file = self
            .cursor_dir
            .as_ref()
            .map(|dir| CursorFile::new(Arc::clone(dir), safe_file_name(key)));
        let session = Arc::new(Session::new(Arc::clone(engine), cursor_file));
        sessions.insert(key.clone(), Arc::clone(&session));
        Ok(session)
    }

    /// Run one tool for a model that does not take images. See
    /// [`Self::call_with_images`].
    pub async fn call(
        &self,
        key: &ComputerUseSession,
        tool: &str,
        arguments: Value,
        max_text_bytes: usize,
    ) -> ComputerUseOutcome {
        self.call_with_images(key, None, tool, arguments, max_text_bytes, false)
            .await
    }

    /// Run one tool. Never fails: refusals and server failures come back as
    /// a model-visible outcome. `max_text_bytes` bounds the returned text;
    /// `images` says whether the model sees screenshots (it decides whether
    /// the server captures one per action).
    pub async fn call_with_images(
        &self,
        key: &ComputerUseSession,
        engine: Option<&ComputerUseEngineBinding>,
        tool: &str,
        arguments: Value,
        max_text_bytes: usize,
        images: bool,
    ) -> ComputerUseOutcome {
        let started = Instant::now();
        let outcome = self
            .run_call(key, engine, tool, arguments, max_text_bytes, images)
            .await;
        if let Some(path) = &self.config.trace_path {
            let ok = matches!(
                outcome,
                ComputerUseOutcome::Completed {
                    is_error: false,
                    ..
                }
            );
            crate::trace::record(
                path,
                key.thread_id.as_str(),
                tool,
                ok,
                started.elapsed(),
                outcome.code(),
            )
            .await;
        }
        outcome
    }

    async fn run_call(
        &self,
        key: &ComputerUseSession,
        expected: Option<&ComputerUseEngineBinding>,
        tool: &str,
        mut arguments: Value,
        max_text_bytes: usize,
        images: bool,
    ) -> ComputerUseOutcome {
        if let Some(object) = arguments.as_object_mut() {
            object.retain(|_, value| !value.is_null());
        }
        self.refresh_from_disk();
        let Some(engine) = self.attached() else {
            return ComputerUseOutcome::Refused(RefusalCode::NotInstalled);
        };
        // Approved (or offered) for another engine, or another build of it:
        // never run it on this one.
        if expected.is_some_and(|expected| !engine.answers_to(expected)) {
            return ComputerUseOutcome::Refused(RefusalCode::EngineChanged);
        }
        let Some(spec) = engine.tool(tool) else {
            return ComputerUseOutcome::Refused(RefusalCode::UnknownTool);
        };
        crate::args::coerce(&spec.input_schema, &mut arguments);
        // Planned against the engine this thread used before the switch (an
        // approval granted then, element indexes it read): never run it on
        // the new one.
        if self.switched().remove(key) {
            return ComputerUseOutcome::Refused(RefusalCode::EngineChanged);
        }
        let session = match self.session(key, &engine) {
            Ok(session) => session,
            Err(code) => return ComputerUseOutcome::Refused(code),
        };
        let ocu = engine.speaks_open_computer_use();
        // Subscribe before checking, so a Stop between the two is still seen.
        let mut stop = session.stop.subscribe();
        if let Some(code) = self.refusal(key, &session, tool) {
            return ComputerUseOutcome::Refused(code);
        }
        self.live.release_abandoned_takeovers();
        let mut slot = session.server.lock().await;
        // Retired while this call waited (its engine was replaced): never
        // start or reach that engine again.
        if session.retired.load(std::sync::atomic::Ordering::SeqCst) {
            return ComputerUseOutcome::Refused(RefusalCode::EngineChanged);
        }
        if let Some(code) = self.refusal(key, &session, tool) {
            return ComputerUseOutcome::Refused(code);
        }
        let target = session.flags().target.clone();
        let watching = self.live.enabled() && !(ocu && QUIET.contains(&tool));
        let label = describe(tool, &arguments, target.element_for(&arguments));
        let mut watch = None;
        if watching {
            self.live.activity_start(key, session.id, tool, &label);
            pointer_before(&self.live, key, session.id, &target, tool, &arguments);
            let by_element = arguments
                .get("element_index")
                .is_some_and(|index| !matches!(index, Value::String(text) if text.is_empty()));
            if ocu
                && by_element
                && let Some(kind) = pointer_kind(tool, &arguments)
                && let Some(cursor_file) = session.cursor_file.clone()
            {
                watch = CursorWatch::start(
                    Arc::clone(&self.live),
                    key.clone(),
                    session.id,
                    &target,
                    kind,
                    cursor_file,
                )
                .await;
            }
        }
        session.flags().current_tool = Some(tool.to_string());
        let running = RunningMark(&session);
        let reused = slot.take();
        let arguments = if ocu {
            self.prepare_args(spec, arguments, images)
        } else {
            arguments
        };
        let params = json!({"name": tool, "arguments": arguments});
        let env = session.server_env(images);
        let result = tokio::select! {
            biased;
            _ = stop.changed() => Err(ComputerUseError::Exited),
            result = self.run(&engine, reused, params, &env) => result,
        };
        let stopped = self.stopped(key);
        let retired = session.retired();
        let (server, result) = match result {
            Ok((server, result)) => (Some(server), result),
            Err(error) => {
                tracing::debug!(%error, "computer-use call ended without a reply");
                (None, Err(error))
            }
        };
        session.flags().process_running = server.is_some();
        *slot = server;
        drop(slot);
        // A Stop (or retirement) that came after the reply won the race
        // found this call holding the process and could not end it. Seen
        // now, after the process went back: anything later finds it free.
        let stop_unseen = stop.has_changed().unwrap_or(true); // silent-ok: the session's sender only goes with the session
        if stop_unseen {
            if let Some(server) = session.server.lock().await.take() {
                server.shutdown().await;
            }
            session.flags().process_running = false;
        }
        drop(running);
        let outcome = match result {
            Ok(result) => {
                let outcome = self.absorb(key, &session, tool, &result, max_text_bytes);
                match outcome {
                    ComputerUseOutcome::Completed {
                        text,
                        is_error,
                        frame_seq,
                    } => ComputerUseOutcome::Completed {
                        text: session.with_guide(text),
                        is_error,
                        frame_seq,
                    },
                    refused => refused,
                }
            }
            Err(_) if retired => ComputerUseOutcome::Refused(RefusalCode::EngineChangedInFlight),
            Err(_) if stopped => ComputerUseOutcome::Refused(RefusalCode::CancelledInFlight),
            Err(ComputerUseError::Timeout) => ComputerUseOutcome::Refused(RefusalCode::Timeout),
            Err(ComputerUseError::Server { message }) => ComputerUseOutcome::Completed {
                text: message,
                is_error: true,
                frame_seq: None,
            },
            Err(_) => ComputerUseOutcome::Refused(RefusalCode::Unavailable),
        };
        if let Some(watch) = watch {
            watch.finish().await;
        }
        // A retired session's viewer entry is over: an aborted call must not
        // reopen it, nor touch the entry of the session replacing it.
        if watching && !session.retired() {
            let (status, ok) = match &outcome {
                ComputerUseOutcome::Completed { is_error, .. } => {
                    if *is_error {
                        ("failed", false)
                    } else {
                        ("ok", true)
                    }
                }
                ComputerUseOutcome::Refused(code) => (code.viewer_status(), false),
            };
            self.live
                .activity_end(key, session.id, tool, &label, (status, ok, outcome.code()));
        }
        outcome
    }

    fn refusal(
        &self,
        key: &ComputerUseSession,
        session: &Session,
        tool: &str,
    ) -> Option<RefusalCode> {
        let quiet = session.engine.speaks_open_computer_use() && QUIET.contains(&tool);
        if !quiet && self.stopped(key) {
            return Some(RefusalCode::Cancelled);
        }
        self.taken_over(key).then_some(RefusalCode::HumanHasControl)
    }

    /// A model that cannot see images gets no `get_app_state` screenshot
    /// unless it asks: capture and encoding are the slowest part of a state
    /// read. Only when the engine's own schema takes `include_screenshot`, and
    /// kept while the live view is on, which uses it as its fallback picture.
    fn prepare_args(
        &self,
        spec: &ComputerUseToolSpec,
        mut arguments: Value,
        images: bool,
    ) -> Value {
        let takes_switch = spec
            .input_schema
            .pointer("/properties/include_screenshot")
            .is_some();
        if spec.name == "get_app_state"
            && takes_switch
            && !images
            && !self.live.enabled()
            && let Some(object) = arguments.as_object_mut()
        {
            object
                .entry("include_screenshot")
                .or_insert(Value::Bool(false));
        }
        arguments
    }

    /// Start (or reuse) the process and send one `tools/call`. A server
    /// error leaves the process usable; anything else drops (kills) it.
    async fn run(
        &self,
        engine: &Engine,
        reused: Option<StdioServer>,
        params: Value,
        env: &[(String, String)],
    ) -> Result<(StdioServer, Result<Value, ComputerUseError>), ComputerUseError> {
        let mut server = match reused {
            Some(mut server) => match server.alive() {
                true => server,
                false => StdioServer::start(engine, &self.config, env).await?,
            },
            None => StdioServer::start(engine, &self.config, env).await?,
        };
        match server
            .request("tools/call", params, self.config.call_timeout)
            .await
        {
            Ok(result) => Ok((server, Ok(result))),
            Err(error @ ComputerUseError::Server { .. }) => Ok((server, Err(error))),
            Err(error) => Err(error),
        }
    }

    fn absorb(
        &self,
        key: &ComputerUseSession,
        session: &Session,
        tool: &str,
        result: &Value,
        max_text_bytes: usize,
    ) -> ComputerUseOutcome {
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (text, image) = split_content(result);
        // The screenshot's bytes, for the viewer's fallback picture (PNG or
        // JPEG, the two formats an engine package may send).
        let picture = image
            .as_ref()
            .filter(|(mime, _)| mime == "image/png" || mime == "image/jpeg")
            .and_then(|(mime, data)| {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .ok()?; // silent-ok: an unreadable screenshot only loses the viewer's fallback picture
                Some((mime == "image/png", bytes))
            });
        let png = picture
            .as_ref()
            .filter(|(is_png, _)| *is_png)
            .map(|(_, bytes)| bytes.clone());
        let ocu = session.engine.speaks_open_computer_use();
        let mut flags = session.flags();
        flags.last_activity_ms = Some(now_ms());
        if ocu
            && !session.retired()
            && tool != "list_apps"
            && flags.target.absorb(&text, png.as_deref())
        {
            let target = flags.target.clone();
            drop(flags);
            self.learn_window(key, session, &target, png);
            flags = session.flags();
        } else if !ocu
            && !session.retired()
            && let Some((_, picture)) = picture
        {
            // An engine that does not name its windows: its screenshots are
            // the session's one window in the viewer.
            drop(flags);
            let window_id = crate::live::agent_view_window(session.id);
            self.live.set_target(
                key,
                session.id,
                WindowTarget {
                    pid: 0,
                    window_id,
                    app: session.engine.name(),
                    title: "",
                    bounds: None,
                    size: None,
                },
            );
            self.live
                .remember_snapshot(key, session.id, window_id, picture);
            flags = session.flags();
        }
        let mut frame_seq = None;
        if let Some((mime_type, data)) = image
            && data.len() <= self.config.max_frame_bytes
        {
            // Numbers unique across sessions: a late result of a session
            // that was replaced can never name the new session's frame.
            let seq = NEXT_FRAME.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            flags.next_frame_seq = seq;
            let non_empty = |text: &str| (!text.is_empty()).then(|| text.to_string());
            let frame = Arc::new(Frame {
                seq,
                captured_at_ms: now_ms(),
                mime_type,
                data,
                tool: tool.to_string(),
                app: non_empty(&flags.target.bundle),
                window: non_empty(&flags.target.title),
            });
            if flags.recent.len() == MODEL_FRAMES {
                flags.recent.pop_front();
            }
            flags.recent.push_back((Arc::clone(&frame), None));
            flags.frame = Some(frame);
            frame_seq = Some(seq);
        }
        let text = if text.is_empty() && !is_error {
            "OK".to_string()
        } else if !ocu {
            text
        } else if tool == "get_app_state" && !is_error {
            match flags.last_state.replace(text.clone()) {
                Some(previous) if previous == text => STATE_UNCHANGED.to_string(),
                _ => text,
            }
        } else {
            // Any action may change the window: the next read is fresh.
            if tool != "list_apps" {
                flags.last_state = None;
            }
            text
        };
        ComputerUseOutcome::Completed {
            text: bounded(text, max_text_bytes),
            is_error,
            frame_seq,
        }
    }

    /// Which on-screen window the state belongs to; tell the viewer.
    fn learn_window(
        &self,
        key: &ComputerUseSession,
        session: &Session,
        target: &TargetState,
        png: Option<Vec<u8>>,
    ) {
        let Some(pid) = target.pid else {
            return;
        };
        let Some(window) = find_window(pid, Some(target.title.as_str())) else {
            return;
        };
        session.flags().target.window_id = Some(window.window_id);
        let title = if target.title.is_empty() {
            window.title.as_str()
        } else {
            target.title.as_str()
        };
        self.live.set_target(
            key,
            session.id,
            WindowTarget {
                pid,
                window_id: window.window_id,
                app: &target.app,
                title,
                bounds: window.bounds,
                size: target.shot_size,
            },
        );
        if let Some(png) = png {
            self.live
                .remember_snapshot(key, session.id, window.window_id, png);
        }
    }

    /// Stop: abort the call in flight, kill the process, refuse new actions
    /// for the hold time (the thread's, whatever engine runs it). Take over is
    /// cleared; the user ended the session.
    pub async fn stop(&self, key: &ComputerUseSession) -> SessionStatus {
        self.live.hand_back(&desk(key));
        let session = {
            let sessions = self.sessions();
            // The caller's own session only: one person's Stop never holds
            // another user's session of the thread.
            self.record_stop(StopKey::Session(key.clone()));
            sessions.get(key).cloned()
        };
        match session {
            Some(session) => self.stop_session(key, &session).await,
            None => self.status(key),
        }
    }

    /// The thread's Stop fired: end its session, whoever's run it was.
    pub async fn stop_thread(&self, tenant_id: &TenantId, thread_id: &ThreadId) {
        let stopped: Vec<(ComputerUseSession, Arc<Session>)> = {
            let sessions = self.sessions();
            // The thread's own Stop (its run journal, or a cancel its owner
            // had accepted): the whole thread holds.
            self.record_stop(StopKey::Thread(tenant_id.clone(), thread_id.clone()));
            sessions
                .iter()
                .filter(|(key, _)| &key.tenant_id == tenant_id && &key.thread_id == thread_id)
                .map(|(key, session)| (key.clone(), Arc::clone(session)))
                .collect()
        };
        for (key, session) in stopped {
            self.stop_session(&key, &session).await;
        }
    }

    fn matching(
        &self,
        tenant_id: &TenantId,
        thread_id: &ThreadId,
    ) -> Vec<(ComputerUseSession, Arc<Session>)> {
        self.sessions()
            .iter()
            .filter(|(key, _)| &key.tenant_id == tenant_id && &key.thread_id == thread_id)
            .map(|(key, session)| (key.clone(), Arc::clone(session)))
            .collect()
    }

    /// The process side of Stop (the hold is already recorded).
    async fn stop_session(&self, key: &ComputerUseSession, session: &Session) -> SessionStatus {
        session.stop.send_modify(|epoch| *epoch += 1);
        // A call in flight owns the process and kills it itself.
        if let Ok(mut slot) = session.server.try_lock()
            && let Some(server) = slot.take()
        {
            server.shutdown().await;
            session.flags().process_running = false;
        }
        session.status(self.stopped(key), self.taken_over(key))
    }

    /// A turn on the thread ended: Open Computer Use's
    /// `notifications/turn-ended` (the engine puts its cursor away). Skipped
    /// while a call is running, and for engines that do not speak it.
    pub async fn turn_ended(&self, tenant_id: &TenantId, thread_id: &ThreadId) {
        for (_, session) in self.matching(tenant_id, thread_id) {
            if !session.engine.speaks_open_computer_use() {
                continue;
            }
            // Subscribed before taking the process: a Stop made while this
            // holds it (and so could not end it) is seen below.
            let stop = session.stop.subscribe();
            if let Ok(mut slot) = session.server.try_lock()
                && let Some(server) = slot.as_mut()
                && server.alive()
            {
                let sent = tokio::time::timeout(
                    TURN_ENDED_TIMEOUT,
                    server.notify("notifications/turn-ended"),
                )
                .await;
                let failed = !matches!(sent, Ok(Ok(())));
                if failed {
                    tracing::debug!(?sent, "computer-use turn-ended notification failed");
                }
                let stop_unseen = stop.has_changed().unwrap_or(true); // silent-ok: the session's sender only goes with the session
                if failed || stop_unseen {
                    if let Some(server) = slot.take() {
                        server.shutdown().await;
                    }
                    session.flags().process_running = false;
                }
            }
        }
    }

    /// The user takes the desktop: every session of theirs is refused until
    /// hand back. `viewer` names the viewer holding it (released if that
    /// viewer stops polling).
    pub fn take_over_as(&self, key: &ComputerUseSession, viewer: &str) -> SessionStatus {
        self.live.take_over(&desk(key), viewer);
        self.status(key)
    }

    /// [`Self::take_over_as`] from a caller that names no viewer. `None`
    /// is kept for the port's busy answer; a take over always fits.
    pub fn take_over(&self, key: &ComputerUseSession) -> Option<SessionStatus> {
        Some(self.take_over_as(key, "route"))
    }

    pub fn hand_back(&self, key: &ComputerUseSession) -> SessionStatus {
        self.live.hand_back(&desk(key));
        self.status(key)
    }

    pub fn status(&self, key: &ComputerUseSession) -> SessionStatus {
        let taken_over = self.taken_over(key);
        let stopped = self.stopped(key);
        match self.existing(key) {
            Some(session) => session.status(stopped, taken_over),
            None if stopped => SessionStatus {
                state: SessionState::Stopped,
                ..SessionStatus::none(taken_over)
            },
            None => SessionStatus::none(taken_over),
        }
    }

    /// Tie frame `seq` to the tool result that reported it.
    pub fn bind_result_frame(&self, key: &ComputerUseSession, seq: u64, result_ref: &str) {
        let Some(session) = self.existing(key) else {
            return;
        };
        let mut flags = session.flags();
        if let Some(entry) = flags.recent.iter_mut().find(|(frame, _)| frame.seq == seq) {
            entry.1 = Some(result_ref.to_string());
        }
    }

    /// The screenshot of tool result `result_ref`, while it is among the
    /// session's newest [`MODEL_FRAMES`].
    pub fn result_frame(&self, key: &ComputerUseSession, result_ref: &str) -> Option<Arc<Frame>> {
        let session = self.existing(key)?;
        let flags = session.flags();
        flags
            .recent
            .iter()
            .find(|(_, bound)| bound.as_deref() == Some(result_ref))
            .map(|(frame, _)| Arc::clone(frame))
    }

    /// The latest frame, if it is newer than `after_seq`.
    pub fn latest_frame(
        &self,
        key: &ComputerUseSession,
        after_seq: Option<u64>,
    ) -> Option<Arc<Frame>> {
        let session = self.existing(key)?;
        let frame = session.flags().frame.clone()?;
        (after_seq.is_none_or(|after| frame.seq > after)).then_some(frame)
    }

    /// The live view of every session of `desk`'s user. `viewer` marks a
    /// polling viewer alive (it keeps its take over).
    pub(crate) fn viewer_state(&self, desk: &Desk, viewer: Option<&str>) -> Value {
        // Read the sessions before the live view takes its own lock, so the
        // two locks are never held in opposite orders.
        let stopped: std::collections::HashSet<StopKey> = {
            let mut stops = self.stops();
            let hold = self.config.stop_hold;
            stops.retain(|_, at| at.elapsed() < hold);
            stops.keys().cloned().collect()
        };
        let mut state = self.live.snapshot(desk, viewer, |key| {
            StopKey::holding(key)
                .iter()
                .any(|stop| stopped.contains(stop))
        });
        // No engine attached (a fresh install, or after removal): nothing
        // to watch, whatever the preview setting says.
        if self.attached().is_none() {
            state["enabled"] = Value::Bool(false);
        }
        state
    }

    /// The newest picture of one window `key`'s session used, after
    /// `after_seq` (waits up to a second for one).
    pub(crate) async fn window_frame(
        &self,
        key: &ComputerUseSession,
        window_id: u32,
        width: u32,
        fps: f64,
        after_seq: Option<u64>,
    ) -> Value {
        let Some(window) = self.live.watched(key, window_id) else {
            return json!({"ok": false, "code": Refusal::Ended.as_str()});
        };
        let width = width.clamp(160, 1600);
        match self
            .capture
            .frame(&self.live, window, width, fps, after_seq)
            .await
        {
            Ok(Some(shot)) => json!({"ok": true, "frame": shot.to_json()}),
            Ok(None) => json!({"ok": true, "frame": null}),
            Err(refusal) => {
                let detail = self.live.health(window_id).error;
                json!({"ok": false, "code": refusal.as_str(), "detail": detail})
            }
        }
    }

    /// Kill every process (host shutdown).
    pub async fn shutdown(&self) {
        let all: Vec<(ComputerUseSession, Arc<Session>)> = self.sessions().drain().collect();
        for (key, session) in all {
            session
                .retired
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.live.ended(&key, session.id);
            session.stop.send_modify(|epoch| *epoch += 1);
            if let Some(server) = session.server.lock().await.take() {
                server.shutdown().await;
            }
        }
    }
}
