//! The live view (the Hermes plugin's `live.py`): what each session is
//! doing, which windows it used, where its cursor is, the human's take-over
//! lease, and the agent's latest screenshot per window. Recording costs a few
//! map writes per action; pictures are made only while a viewer asks
//! (`capture.rs`), never inside an action.
//!
//! Take over is per desktop, as in Hermes: a person holding the desktop of a
//! (tenant, user) pauses every session of that user, and each hold bumps an
//! epoch so a picture captured across a takeover can be dropped.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ironclaw_host_api::ids::{TenantId, UserId};
use ironclaw_product_contracts::computer_use::ComputerUseSession;
use serde::Serialize;
use serde_json::{Value, json};

/// Forget a session this long after its last action.
const SESSION_TTL: Duration = Duration::from_secs(1800);
/// A session's windows can be watched this long after its last action...
const VIEW_TTL: Duration = Duration::from_secs(180);
/// ...and this long after the session ended.
const ENDED_GRACE: Duration = Duration::from_secs(5);
/// A viewer that has not polled for this long is gone.
const VIEWER_TTL: Duration = Duration::from_secs(10);
/// A takeover whose viewer is gone this long is released.
const TAKEOVER_TTL: Duration = Duration::from_secs(30);
/// Windows remembered per session (the viewer shows the newest few).
const MAX_APPS: usize = 6;
const MAX_VIEWERS: usize = 64;
/// Total RAM budget across all cached window screenshots in `Live`.
/// Keeps active open cards populated while bounding idle/multi-window memory.
const MAX_SNAPSHOT_CACHE_BYTES: usize = 32 * 1024 * 1024;

/// Calls that never change or show a window: no activity in the viewer.
pub(crate) const QUIET: &[&str] = &["list_apps"];
/// Keyboard input has no pointer: the viewer shows a badge on the window.
const TYPING: &[&str] = &["type_text", "press_key", "set_value"];

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0) // silent-ok: a clock before 1970 only skews a display timestamp
}

pub(crate) type Desk = (TenantId, UserId);

/// Window ids from here up are no real window: one per session of an engine
/// that does not name its windows, shown from that engine's own screenshots.
pub(crate) const AGENT_VIEW_BASE: u32 = 0xF000_0000;

/// The agent-view window of engine session `session_id`.
pub(crate) fn agent_view_window(session_id: u64) -> u32 {
    let low = u32::try_from(session_id % u64::from(u32::MAX - AGENT_VIEW_BASE)).unwrap_or(0); // silent-ok: the remainder is below 0x0FFF_FFFF
    AGENT_VIEW_BASE + low
}

pub(crate) fn desk(key: &ComputerUseSession) -> Desk {
    (key.tenant_id.clone(), key.user_id.clone())
}

#[derive(Debug, Clone, Serialize)]
struct AppWindow {
    pid: i64,
    window_id: u32,
    app: String,
    title: String,
    last_used: i64,
}

#[derive(Debug, Clone, Serialize)]
struct Pointer {
    kind: &'static str,
    x: f64,
    y: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    to_x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    to_y: Option<f64>,
    pid: i64,
    window_id: u32,
    seq: u64,
    at: i64,
}

#[derive(Debug, Clone, Serialize)]
struct Typing {
    text: String,
    at: i64,
    window_id: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
struct Failure {
    label: String,
    status: &'static str,
    code: Option<String>,
    at: i64,
}

#[derive(Debug, Clone)]
struct ViewSession {
    /// The engine session writing this entry (a rising number): an older
    /// session's late write is ignored, a newer session starts it afresh.
    owner: u64,
    /// The owner session ended: nothing it writes later lands here.
    closed: bool,
    apps: Vec<AppWindow>,
    inflight: u32,
    label: String,
    action: String,
    status: Option<&'static str>,
    ok: Option<bool>,
    code: Option<String>,
    pointer: Option<Pointer>,
    typing: Option<Typing>,
    last_activity: i64,
    last_seen: Instant,
    ended_at: Option<(i64, Instant)>,
    last_failure: Option<Failure>,
    /// The window the latest call acted on (never served).
    target: Option<(i64, u32, String)>,
}

/// The view entry of `key` that session `owner` may write: made if missing,
/// started afresh for a newer session (nothing of the old engine's windows
/// carries over), `None` for an older session's late write (an aborted call
/// of an engine that was replaced or removed).
fn owned<'a>(
    sessions: &'a mut HashMap<ComputerUseSession, ViewSession>,
    key: &ComputerUseSession,
    owner: u64,
) -> Option<&'a mut ViewSession> {
    let entry = sessions
        .entry(key.clone())
        .or_insert_with(|| ViewSession::new(owner));
    if entry.owner > owner || (entry.owner == owner && entry.closed) {
        return None;
    }
    if entry.owner < owner {
        *entry = ViewSession::new(owner);
    }
    Some(entry)
}

impl ViewSession {
    fn new(owner: u64) -> Self {
        Self {
            owner,
            closed: false,
            apps: Vec::new(),
            inflight: 0,
            label: String::new(),
            action: String::new(),
            status: None,
            ok: None,
            code: None,
            pointer: None,
            typing: None,
            last_activity: now_ms(),
            last_seen: Instant::now(),
            ended_at: None,
            last_failure: None,
            target: None,
        }
    }

    /// The closed entry of a session that ended before it showed anything.
    fn placeholder(owner: u64) -> Self {
        let mut session = Self::new(owner);
        session.closed = true;
        session.ended_at = Some((now_ms(), Instant::now()));
        session
    }

    /// Nothing to show: it ended before it did anything.
    fn blank(&self) -> bool {
        self.closed && self.apps.is_empty() && self.action.is_empty()
    }

    fn touch(&mut self) {
        self.last_activity = now_ms();
        self.last_seen = Instant::now();
    }

    fn watchable(&self) -> bool {
        match self.ended_at {
            Some((_, at)) => at.elapsed() < ENDED_GRACE,
            None => self.last_seen.elapsed() < VIEW_TTL,
        }
    }

    fn touch_app(
        &mut self,
        titles: &HashMap<(i64, u32), Geometry>,
        pid: i64,
        window: u32,
        app: &str,
    ) {
        let previous = self.apps.iter().position(|a| a.window_id == window);
        let previous = previous.map(|index| self.apps.remove(index));
        let title = titles
            .get(&(pid, window))
            .map(|geometry| geometry.title.clone())
            .filter(|title| !title.is_empty())
            .or_else(|| previous.as_ref().map(|a| a.title.clone()))
            .unwrap_or_default();
        let app = if app.is_empty() {
            previous.map(|a| a.app).unwrap_or_default()
        } else {
            app.to_string()
        };
        self.apps.insert(
            0,
            AppWindow {
                pid,
                window_id: window,
                app,
                title,
                last_used: now_ms(),
            },
        );
        self.apps.truncate(MAX_APPS);
    }
}

#[derive(Debug, Clone, Default)]
struct Geometry {
    size: Option<(u32, u32)>,
    /// x, y, width, height in screen points, origin top-left.
    bounds: Option<(f64, f64, f64, f64)>,
    title: String,
}

/// How the latest picture of a window was made.
#[derive(Debug, Clone, Default)]
pub(crate) struct Health {
    pub method: Option<&'static str>,
    pub error: Option<String>,
    pub at: Option<Instant>,
    /// macOS window capture is retried only after this.
    pub failed_until: Option<Instant>,
}

#[derive(Debug, Clone, Default)]
struct Lease {
    /// The viewer holding the desktop, `None` when the agent has it.
    holder: Option<String>,
    epoch: u64,
    since: i64,
}

/// The window a session's latest call acted on, from its state header and
/// the on-screen window list.
pub(crate) struct WindowTarget<'a> {
    pub pid: i64,
    pub window_id: u32,
    pub app: &'a str,
    pub title: &'a str,
    pub bounds: Option<(f64, f64, f64, f64)>,
    pub size: Option<(u32, u32)>,
}

/// A window a session used and may still be watched.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct WatchedWindow {
    pub session: ComputerUseSession,
    /// The engine session that used the window: a later session of the
    /// thread on the same window is another stream.
    pub owner: u64,
    pub pid: i64,
    pub window_id: u32,
}

/// A screenshot's bytes, the session (owner) that took it, and when.
type Snapshot = (Arc<Vec<u8>>, u64, Instant);

#[derive(Default)]
struct State {
    sessions: HashMap<ComputerUseSession, ViewSession>,
    geometry: HashMap<(i64, u32), Geometry>,
    /// The agent's latest screenshot of a window, per session that took it
    /// (never shown to another session's viewer).
    snapshots: HashMap<(ComputerUseSession, u32), Snapshot>,
    health: HashMap<u32, Health>,
    viewers: HashMap<String, Instant>,
    leases: HashMap<Desk, Lease>,
    /// viewer id → the desk it holds.
    takeovers: HashMap<String, Desk>,
}

pub(crate) struct Live {
    enabled: bool,
    state: Mutex<State>,
}

fn clamp(value: f64) -> f64 {
    (value.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0
}

impl Live {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            state: Mutex::new(State::default()),
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // ── window geometry ──

    pub(crate) fn set_target(
        &self,
        key: &ComputerUseSession,
        owner: u64,
        target: WindowTarget<'_>,
    ) {
        let mut state = self.state();
        let State {
            sessions, geometry, ..
        } = &mut *state;
        // A retired session's late write changes nothing, not even the
        // window's geometry.
        let Some(session) = owned(sessions, key, owner) else {
            return;
        };
        let window = geometry.entry((target.pid, target.window_id)).or_default();
        if target.size.is_some() {
            window.size = target.size;
        }
        if target.bounds.is_some_and(|(_, _, w, h)| w > 0.0 && h > 0.0) {
            window.bounds = target.bounds;
        }
        if !target.title.is_empty() {
            window.title = target.title.to_string();
        }
        session.target = Some((target.pid, target.window_id, target.app.to_string()));
        session.touch_app(geometry, target.pid, target.window_id, target.app);
    }

    pub(crate) fn window_bounds(&self, pid: i64, window_id: u32) -> Option<(f64, f64, f64, f64)> {
        self.state()
            .geometry
            .get(&(pid, window_id))
            .and_then(|geometry| geometry.bounds)
    }

    /// The screenshot (PNG or JPEG) from the agent's latest state of this
    /// window: the viewer's fallback picture. Kept only while session
    /// `owner` still writes `key`'s entry (a retired session's late result
    /// lands nowhere).
    pub(crate) fn remember_snapshot(
        &self,
        key: &ComputerUseSession,
        owner: u64,
        window_id: u32,
        picture: Vec<u8>,
    ) {
        self.remember_snapshot_with_budget(
            key,
            owner,
            window_id,
            picture,
            MAX_SNAPSHOT_CACHE_BYTES,
        );
    }

    fn remember_snapshot_with_budget(
        &self,
        key: &ComputerUseSession,
        owner: u64,
        window_id: u32,
        picture: Vec<u8>,
        max_bytes: usize,
    ) {
        if !self.enabled || picture.is_empty() {
            return;
        }
        let mut state = self.state();
        let current = state
            .sessions
            .get(key)
            .is_some_and(|session| session.owner == owner && !session.closed);
        if !current {
            return;
        }
        let inserted_key = (key.clone(), window_id);
        state.snapshots.insert(
            inserted_key.clone(),
            (Arc::new(picture), owner, Instant::now()),
        );
        // Evict the oldest snapshots until total cached screenshot bytes fit
        // within `max_bytes`, preferring other windows of the SAME session
        // first so one busy session cannot blank another session's open card,
        // and keeping the newly recorded snapshot intact.
        let mut total_bytes: usize = state
            .snapshots
            .values()
            .map(|(bytes, _, _)| bytes.len())
            .sum();
        while total_bytes > max_bytes && state.snapshots.len() > 1 {
            let oldest_same_session = state
                .snapshots
                .iter()
                .filter(|(k, _)| k.0 == inserted_key.0 && *k != &inserted_key)
                .min_by_key(|(_, (_, _, at))| *at)
                .map(|(k, _)| k.clone());
            let oldest_key = oldest_same_session.or_else(|| {
                state
                    .snapshots
                    .iter()
                    .filter(|(k, _)| *k != &inserted_key)
                    .min_by_key(|(_, (_, _, at))| *at)
                    .map(|(k, _)| k.clone())
            });
            let Some(victim) = oldest_key else {
                break;
            };
            if let Some((removed, _, _)) = state.snapshots.remove(&victim) {
                total_bytes = total_bytes.saturating_sub(removed.len());
            }
        }
    }

    pub(crate) fn snapshot_picture(
        &self,
        key: &ComputerUseSession,
        window_id: u32,
    ) -> Option<Arc<Vec<u8>>> {
        // Only the current session's own picture: one an earlier session of
        // the thread took of the same window is never shown for it.
        let state = self.state();
        let owner = state.sessions.get(key)?.owner;
        state
            .snapshots
            .get(&(key.clone(), window_id))
            .filter(|(_, taken_by, _)| *taken_by == owner)
            .map(|(picture, _, _)| Arc::clone(picture))
    }

    pub(crate) fn health(&self, window_id: u32) -> Health {
        self.state()
            .health
            .get(&window_id)
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn set_health(&self, window_id: u32, update: impl FnOnce(&mut Health)) {
        update(self.state().health.entry(window_id).or_default());
    }

    // ── activity and pointer ──

    pub(crate) fn activity_start(
        &self,
        key: &ComputerUseSession,
        owner: u64,
        action: &str,
        label: &str,
    ) {
        if !self.enabled {
            return;
        }
        let mut state = self.state();
        let State {
            sessions, geometry, ..
        } = &mut *state;
        let Some(session) = owned(sessions, key, owner) else {
            return;
        };
        session.inflight += 1;
        session.label = label.to_string();
        session.action = action.to_string();
        session.status = None;
        session.ok = None;
        session.code = None;
        session.ended_at = None;
        session.touch();
        let target = session.target.clone();
        if TYPING.contains(&action) {
            session.typing = Some(Typing {
                text: label.to_string(),
                at: now_ms(),
                window_id: target.as_ref().map(|(_, window, _)| *window),
            });
        }
        if let Some((pid, window, app)) = target {
            session.touch_app(geometry, pid, window, &app);
        }
    }

    /// `(status, ok, code)`: how the call ended, for the viewer.
    pub(crate) fn activity_end(
        &self,
        key: &ComputerUseSession,
        owner: u64,
        action: &str,
        label: &str,
        (status, ok, code): (&'static str, bool, Option<&str>),
    ) {
        if !self.enabled {
            return;
        }
        let mut state = self.state();
        let State {
            sessions, geometry, ..
        } = &mut *state;
        let Some(session) = owned(sessions, key, owner) else {
            return;
        };
        session.inflight = session.inflight.saturating_sub(1);
        session.label = label.to_string();
        session.action = action.to_string();
        session.status = Some(status);
        session.ok = Some(ok);
        session.code = code.map(str::to_string);
        session.ended_at = None;
        session.touch();
        if !ok {
            session.last_failure = Some(Failure {
                label: label.to_string(),
                status,
                code: code.map(str::to_string),
                at: now_ms(),
            });
        }
        if let Some((pid, window, app)) = session.target.clone() {
            session.touch_app(geometry, pid, window, &app);
        }
    }

    /// Where input is about to land, as fractions of the window (0..1,
    /// origin top-left), in window `(pid, window_id)`.
    pub(crate) fn pointer(
        &self,
        key: &ComputerUseSession,
        owner: u64,
        kind: &'static str,
        (at, to): ((f64, f64), Option<(f64, f64)>),
        (pid, window_id): (i64, u32),
    ) {
        if !self.enabled {
            return;
        }
        let mut state = self.state();
        let State {
            sessions, geometry, ..
        } = &mut *state;
        let Some(session) = owned(sessions, key, owner) else {
            return;
        };
        let seq = session.pointer.as_ref().map_or(0, |p| p.seq) + 1;
        session.pointer = Some(Pointer {
            kind,
            x: clamp(at.0),
            y: clamp(at.1),
            to_x: to.map(|to| clamp(to.0)),
            to_y: to.map(|to| clamp(to.1)),
            pid,
            window_id,
            seq,
            at: now_ms(),
        });
        session.touch();
        let app = session
            .apps
            .iter()
            .find(|a| a.window_id == window_id)
            .map(|a| a.app.clone())
            .unwrap_or_default();
        session.touch_app(geometry, pid, window_id, &app);
    }

    /// Session `owner` of `key` ended, for good: recorded under the view's
    /// lock even when it never wrote here yet, so a write of it still in
    /// flight lands nowhere. A newer session's entry is left be.
    pub(crate) fn ended(&self, key: &ComputerUseSession, owner: u64) {
        let mut state = self.state();
        let session = state
            .sessions
            .entry(key.clone())
            .or_insert_with(|| ViewSession::placeholder(owner));
        if session.owner > owner {
            return;
        }
        if session.owner < owner {
            *session = ViewSession::placeholder(owner);
        }
        session.closed = true;
        session.ended_at.get_or_insert((now_ms(), Instant::now()));
        session.inflight = 0;
    }

    // ── viewers and take over ──

    pub(crate) fn seen_viewer(&self, viewer: &str) {
        let mut state = self.state();
        if state.viewers.len() >= MAX_VIEWERS && !state.viewers.contains_key(viewer) {
            state.viewers.retain(|_, at| at.elapsed() < VIEWER_TTL);
        }
        state
            .viewers
            .insert(viewer.chars().take(64).collect(), Instant::now());
    }

    /// (a person holds the desktop, lease epoch).
    pub(crate) fn lease(&self, desk: &Desk) -> (bool, u64) {
        self.state()
            .leases
            .get(desk)
            .map_or((false, 0), |lease| (lease.holder.is_some(), lease.epoch))
    }

    pub(crate) fn take_over(&self, desk: &Desk, viewer: &str) {
        let mut state = self.state();
        let lease = state.leases.entry(desk.clone()).or_default();
        if lease.holder.is_none() {
            lease.epoch += 1;
            lease.since = now_ms();
        }
        lease.holder = Some(viewer.to_string());
        state.takeovers.insert(viewer.to_string(), desk.clone());
        state.viewers.insert(viewer.to_string(), Instant::now());
    }

    /// Release the desk's lease (whoever took it: hand back comes from the
    /// person, on any of their threads).
    pub(crate) fn hand_back(&self, desk: &Desk) {
        let mut state = self.state();
        if let Some(lease) = state.leases.get_mut(desk)
            && lease.holder.take().is_some()
        {
            lease.epoch += 1;
        }
        state.takeovers.retain(|_, held| held != desk);
    }

    /// A take over whose own viewer stopped polling (window closed, app
    /// quit) must not keep the agent paused.
    pub(crate) fn release_abandoned_takeovers(&self) {
        let mut state = self.state();
        let gone: Vec<(String, Desk)> = state
            .takeovers
            .iter()
            .filter(|(viewer, _)| {
                state
                    .viewers
                    .get(*viewer)
                    .is_none_or(|at| at.elapsed() > TAKEOVER_TTL)
            })
            .map(|(viewer, desk)| (viewer.clone(), desk.clone()))
            .collect();
        for (viewer, desk) in gone {
            state.takeovers.remove(&viewer);
            if let Some(lease) = state.leases.get_mut(&desk)
                && lease.holder.as_deref() == Some(viewer.as_str())
            {
                lease.holder = None;
                lease.epoch += 1;
            }
        }
    }

    // ── what the viewer reads ──

    /// The window, if `key`'s session used it and may still be watched.
    pub(crate) fn watched(
        &self,
        key: &ComputerUseSession,
        window_id: u32,
    ) -> Option<WatchedWindow> {
        if !self.enabled {
            return None;
        }
        let state = self.state();
        // An ended session stays listed for a moment, but nothing of its
        // windows is captured once it ended: pixels drawn after a Stop or
        // a removal are never its to show.
        let session = state
            .sessions
            .get(key)
            .filter(|s| s.watchable() && !s.closed)?;
        let app = session.apps.iter().find(|a| a.window_id == window_id)?;
        Some(WatchedWindow {
            session: key.clone(),
            owner: session.owner,
            pid: app.pid,
            window_id,
        })
    }

    /// Every session of `desk`, newest first, for the viewer.
    /// `stopping(key)` reports the session layer's Stop hold, `read_only(key)`
    /// the person's read-only setting for the thread.
    pub(crate) fn snapshot(
        &self,
        desk: &Desk,
        viewer: Option<&str>,
        stopping: impl Fn(&ComputerUseSession) -> bool,
        read_only: impl Fn(&ComputerUseSession) -> bool,
    ) -> Value {
        if let Some(viewer) = viewer {
            self.seen_viewer(viewer);
        }
        let mut state = self.state();
        state
            .sessions
            .retain(|_, session| session.last_seen.elapsed() < SESSION_TTL);
        let State {
            sessions,
            snapshots,
            ..
        } = &mut *state;
        snapshots.retain(|(key, _), _| sessions.contains_key(key));
        let held = state
            .leases
            .get(desk)
            .is_some_and(|lease| lease.holder.is_some());
        let mut sessions: Vec<(i64, Value)> = state
            .sessions
            .iter()
            .filter(|(key, session)| {
                key.tenant_id == desk.0 && key.user_id == desk.1 && !session.blank()
            })
            .map(|(key, session)| {
                let apps: Vec<Value> = session
                    .apps
                    .iter()
                    .map(|app| {
                        let mut item = json!(app);
                        if let Some((width, height)) = state
                            .geometry
                            .get(&(app.pid, app.window_id))
                            .and_then(|geometry| geometry.size)
                        {
                            item["width"] = json!(width);
                            item["height"] = json!(height);
                        }
                        let health = state.health.get(&app.window_id).cloned().unwrap_or_default();
                        item["capture"] = json!({
                            "method": health.method,
                            "error": health.error,
                            "frame_age": health.at.map(|at| (at.elapsed().as_secs_f64() * 10.0).round() / 10.0),
                        });
                        item
                    })
                    .collect();
                let item = json!({
                    "session_id": key.thread_id.as_str(),
                    "thread_id": key.thread_id.as_str(),
                    "apps": apps,
                    "inflight": session.inflight,
                    "label": session.label,
                    "action": session.action,
                    "status": session.status,
                    "ok": session.ok,
                    "code": session.code,
                    "pointer": session.pointer,
                    "typing": session.typing,
                    "last_activity": session.last_activity,
                    "ended": session.ended_at.is_some(),
                    "ended_at": session.ended_at.map(|(at, _)| at),
                    "last_failure": session.last_failure,
                    "human_has_control": held,
                    "stopping": stopping(key),
                    "read_only": read_only(key),
                    "watchable": self.enabled && session.watchable(),
                });
                (session.last_activity, item)
            })
            .collect();
        drop(state);
        sessions.sort_by_key(|item| std::cmp::Reverse(item.0));
        json!({
            "now": now_ms(),
            "enabled": self.enabled,
            "human_has_control": held,
            "sessions": sessions.into_iter().map(|(_, item)| item).collect::<Vec<_>>(),
        })
    }
}

/// One line for the viewer. `element` is the element's line from the latest
/// state ("button Save").
pub(crate) fn describe(action: &str, args: &Value, element: Option<&str>) -> String {
    let text_arg = |name: &str| match args.get(name) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    let target = match element {
        Some(element) => format!("\u{201c}{element}\u{201d}"),
        None => match args.get("element_index") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(index)) if index.is_empty() => String::new(),
            Some(_) => format!("#{}", text_arg("element_index")),
        },
    };
    let text = text_arg("text");
    let short = if text.chars().count() > 40 {
        format!("{}\u{2026}", text.chars().take(40).collect::<String>())
    } else {
        text
    };
    let app = text_arg("app");
    let button = text_arg("mouse_button");
    let clicks = args
        .get("click_count")
        .and_then(|count| count.as_u64().or_else(|| count.as_str()?.parse().ok()))
        .unwrap_or(1);
    let verb = match (button.as_str(), clicks) {
        ("right", _) => "Right-clicking",
        ("middle", _) => "Middle-clicking",
        (_, 2) => "Double-clicking",
        (_, 3) => "Triple-clicking",
        _ => "Clicking",
    };
    let joined = |head: &str, tail: &str| format!("{head} {tail}").trim().to_string();
    match action {
        "list_apps" => "Listing apps".to_string(),
        "get_app_state" => format!(
            "Looking at {}",
            if app.is_empty() { "the app" } else { &app }
        ),
        "click" if !target.is_empty() => joined(verb, &target),
        "click" => joined(verb, &format!("in {app}")),
        "perform_secondary_action" => {
            let name = text_arg("action");
            joined(if name.is_empty() { "Action" } else { &name }, &target)
        }
        "scroll" => {
            let direction = text_arg("direction");
            joined(
                &format!(
                    "Scrolling {}",
                    if direction.is_empty() {
                        "down"
                    } else {
                        &direction
                    }
                ),
                &target,
            )
        }
        "drag" => "Dragging".to_string(),
        "type_text" => format!("Typing \u{201c}{short}\u{201d}"),
        "press_key" => format!("Pressing {}", text_arg("key")),
        "set_value" => format!(
            "Setting {target} to \u{201c}{}\u{201d}",
            text_arg("value").chars().take(40).collect::<String>()
        )
        .replace("  ", " "),
        other => {
            let words = other.replace('_', " ");
            let mut chars = words.chars();
            chars.next().map_or(String::new(), |first| {
                first.to_uppercase().collect::<String>() + chars.as_str()
            })
        }
    }
}

#[cfg(test)]
mod snapshot_budget_tests {
    use ironclaw_host_api::ids::ThreadId;

    use super::*;

    fn test_session(thread: &str) -> ComputerUseSession {
        ComputerUseSession {
            tenant_id: TenantId::new("tenant-a").unwrap(),
            user_id: UserId::new("user-a").unwrap(),
            thread_id: ThreadId::new(thread).unwrap(),
        }
    }

    #[test]
    fn snapshot_cache_evicts_oldest_entries_beyond_byte_budget() {
        let live = Live::new(true);
        let session = test_session("thread-1");
        live.activity_start(&session, 1, "click", "Click");

        // Budget holds two 100-byte snapshots.
        live.remember_snapshot_with_budget(&session, 1, 10, vec![1u8; 100], 200);
        std::thread::sleep(Duration::from_millis(2));
        live.remember_snapshot_with_budget(&session, 1, 20, vec![2u8; 100], 200);
        assert!(live.snapshot_picture(&session, 10).is_some());
        assert!(live.snapshot_picture(&session, 20).is_some());

        // Adding a third 100-byte snapshot evicts the oldest (window 10) while
        // keeping windows 20 and 30 intact.
        std::thread::sleep(Duration::from_millis(2));
        live.remember_snapshot_with_budget(&session, 1, 30, vec![3u8; 100], 200);
        assert!(live.snapshot_picture(&session, 10).is_none());
        assert!(live.snapshot_picture(&session, 20).is_some());
        assert!(live.snapshot_picture(&session, 30).is_some());
    }

    #[test]
    fn snapshot_cache_never_evicts_newly_inserted_oversized_frame() {
        let live = Live::new(true);
        let session = test_session("thread-2");
        live.activity_start(&session, 1, "click", "Click");

        live.remember_snapshot_with_budget(&session, 1, 10, vec![1u8; 50], 100);
        live.remember_snapshot_with_budget(&session, 1, 20, vec![2u8; 250], 100);
        assert!(live.snapshot_picture(&session, 10).is_none());
        assert_eq!(
            live.snapshot_picture(&session, 20).map(|b| b.len()),
            Some(250)
        );
    }

    #[test]
    fn snapshot_cache_evicts_same_session_before_other_sessions() {
        let live = Live::new(true);
        let session_a = test_session("thread-a");
        let session_b = test_session("thread-b");
        live.activity_start(&session_a, 1, "click", "Click");
        live.activity_start(&session_b, 1, "click", "Click");

        // Session B takes the oldest snapshot overall.
        live.remember_snapshot_with_budget(&session_b, 1, 1, vec![1u8; 100], 200);
        std::thread::sleep(Duration::from_millis(2));
        // Session A takes window 10, then window 20 (exceeding 200 bytes).
        live.remember_snapshot_with_budget(&session_a, 1, 10, vec![2u8; 100], 200);
        std::thread::sleep(Duration::from_millis(2));
        live.remember_snapshot_with_budget(&session_a, 1, 20, vec![3u8; 100], 200);

        // Session A's older window 10 is evicted instead of blanking Session B's card.
        assert!(live.snapshot_picture(&session_b, 1).is_some());
        assert!(live.snapshot_picture(&session_a, 10).is_none());
        assert!(live.snapshot_picture(&session_a, 20).is_some());
    }
}
