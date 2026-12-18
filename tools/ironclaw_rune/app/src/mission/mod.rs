//! Mission control: every profile, its open projects and their tasks on one
//! map (`Page::Mission`). Design: `~/.zlo-mission-control/ARCHITECTURE.md`.
//!
//! | File | Job |
//! |---|---|
//! | `model.rs` | the store: the last map, diffs by id, local changes, escalation |
//! | `layout.rs` | pure placement: seats, slots, fans, ceilings |
//! | `camera.rs` | live offset and scale, fly-to, the four levels |
//! | `far.rs` | a profile as one painted shape |
//! | `near.rs`, `card.rs` | the focused profile as real elements with connectors; a node's card |
//! | `motion.rs` | springs and the two capped loops |
//! | `titlebar.rs`, `index.rs` | the titlebar's pills, the accessible tree |
//! | `bar.rs` | the one composer (Nova's bar) and everything stacked above it |
//! | `queue.rs` | what needs the person: the decision cards and their rules |
//! | `sheet.rs` | the overlay that hosts a thread's chat as a brief |
//! | `ledger.rs` | settled history, and the Parked / more drawers |
//! | `live.rs` | the gateway: reads, the hint stream, every change, peers |
//! | `input.rs` | the one-shot deadlines (`poll`) and the keys |
//!
//! The map arrives through [`set_map`] and stream hints through
//! [`apply_hint`], both fed by `live`. The view reads the store, the layout
//! and the level only: panning and zooming write `Live` values and never
//! rebuild it.

pub mod bar;
pub mod camera;
mod card;
pub mod far;
pub mod fixtures;
mod index;
mod input;
pub mod layout;
#[cfg(test)]
mod layout_tests;
pub mod ledger;
pub mod live;
pub mod model;
pub mod motion;
mod near;
pub mod queue;
#[cfg(test)]
mod runtime_tests;
pub mod sheet;
mod titlebar;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use rune::{Cx, El, Phase, TextStyle, Tx, col, el, row, text};
use rune_kit::Kit;
use zlo_client::mission::{AttentionItem, MissionHintEvent, MissionMap};

use crate::state::{Page, State};
use camera::{Camera, FOCUS_MAX_K, HALF, Insets, Level, OVERVIEW_MAX_K, WORLD, level_for};
use layout::{LayoutPrefs, Placed, RING_R};
use model::{NodeId, Store};

pub use input::{on_key, poll};
pub use titlebar::{crumbs, titlebar_actions};

/// Below this width the index hides and the map takes the whole page.
pub const INDEX_MIN_W: f32 = 860.;
const INDEX_W: f32 = 216.;
/// The amber dot's screen size.
const ATTENTION_D: f32 = 12.;
/// A drag shorter than this is a click.
const CLICK_SLOP: f32 = 4.;
/// Past this many profiles the section strip shows.
pub const SECTION_STRIP_FROM: usize = 12;
const STRIP_ROOM: f32 = 40.;
/// Half the room a stepped-back neighbour's name needs to show whole.
const NEIGHBOUR_NAME_HALF: f32 = 56.;
/// Clear map between the stage's edge and a side panel's.
const STAGE_GUTTER: f32 = 4.;
/// How long a toast stays.
const TOAST_TIME: Duration = Duration::from_secs(8);

/// A line above the bar: what just settled (with the way back), or what a
/// gateway refused.
#[derive(Clone, Debug, PartialEq)]
pub struct Toast {
    pub text: String,
    pub undo: bool,
    /// `None` in a fixture scene: it stays.
    pub until: Option<Instant>,
}

#[derive(Default)]
pub struct MissionState {
    pub store: Store,
    pub placed: Placed,
    pub camera: Camera,
    pub motion: motion::Motion,
    pub paints: far::Paints,
    /// The profile that fills the stage (L2 and L3).
    pub focus: Option<String>,
    /// The open project or task (L3).
    pub selected: Option<NodeId>,
    pub hover: Option<NodeId>,
    pub hover_profile: Option<String>,
    /// The index's keyboard cursor.
    pub cursor: Option<NodeId>,
    /// The attention item `Space` last went to: the one `Enter` answers.
    pub walked: Option<String>,
    pub bar: bar::BarState,
    pub queue: queue::QueueState,
    /// The open sheet (L3, or Nova's from anywhere).
    pub sheet: Option<sheet::Sheet>,
    pub ledger: Option<ledger::Ledger>,
    /// The open "Parked" or "+ n more" drawer.
    pub drawer: Option<NodeId>,
    pub toast: Option<Toast>,
    /// The section the map is narrowed to (the strip past 12 profiles).
    pub section: Option<String>,
    /// Threads put back from the ledger with "Keep": kept once they land.
    pub keep_on_return: HashSet<String>,
    pub live: live::Live,
    /// Settled work found for the command menu's search.
    pub found: Found,
    /// A fixed clock for fixture scenes, so renders never change.
    pub clock_ms: Option<i64>,
    /// A map has been taken (the first one lands without entrances).
    loaded: bool,
    /// A project on its way into its core, and when it leaves the map.
    settling: Option<(String, Instant)>,
    /// The wake already asked for, so a poll does not ask again.
    wake: Option<Instant>,
    /// The minute the working times were last drawn for.
    minute: i64,
}

/// Settled projects matching the command menu's search, across profiles.
#[derive(Default)]
pub struct Found {
    pub query: String,
    pub rows: Vec<zlo_client::mission::MissionLedgerRow>,
    asked: u64,
}

impl MissionState {
    pub fn now_ms(&self) -> i64 {
        self.clock_ms
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis())
    }
}

/// Whether anything may move by itself: the window is in front, the battery
/// saver is off and motion is not reduced.
pub(super) fn lively(s: &State) -> bool {
    crate::workspace::window_active(s)
        && !crate::design::look::saving(s)
        && !crate::design::look::motion_reduced()
}

fn index_shown(s: &State) -> bool {
    s.mission.camera.viewport[0] >= INDEX_MIN_W
}

/// The width the index takes from the page's left (none when it is hidden).
pub(super) fn index_room(s: &State) -> f32 {
    if index_shown(s) { INDEX_W } else { 0. }
}

/// The room a side panel takes from the map's right: none when there is no
/// panel, or when it covers the map in a narrow window.
fn panel_room(s: &State) -> f32 {
    if sheet::covers(s) { 0. } else { sheet::room(s) }
}

/// What the panels leave of the viewport.
fn insets(s: &State) -> Insets {
    let panel = panel_room(s);
    Insets {
        left: match (index_shown(s), panel > 0.) {
            (true, true) => INDEX_W + 8.,
            (true, false) => INDEX_W + 16.,
            (false, _) => 28.,
        },
        top: if strip_shown(s) {
            28. + STRIP_ROOM
        } else {
            28.
        },
        // The focused profile is centred in what a sheet leaves free; the
        // stage is narrow beside one, so the margin is too.
        right: if panel > 0. {
            panel + STAGE_GUTTER + 8.
        } else {
            28.
        },
        // Everything stacked at the bottom, as tall as it is now.
        bottom: bar::room(s, panel),
    }
}

/// The room a profile's name and status line take under its ring, in
/// screen points: they keep their size however far out the camera is.
const NAME_ROOM: f32 = 42.;

/// The stage's left and right edges in page points: where the map shows
/// between the index and an open side panel.
pub(super) fn stage_edges(s: &State) -> [f32; 2] {
    let panel = panel_room(s);
    let right = if panel > 0. { panel + STAGE_GUTTER } else { 0. };
    [index_room(s), s.mission.camera.viewport[0] - right]
}
/// The least a focused profile is scaled to so its names fit beside a sheet.
const FOCUS_MIN_K: f32 = 1.0;

/// The scale and scaled rectangle that show the focused profile `pp` with
/// every name inside what `insets` leave: `frame` at `k`, zoomed out and
/// re-centred sideways just as far as the names need.
fn focus_fit(s: &State, pp: &layout::PlacedProfile, insets: Insets) -> (f32, [f32; 4]) {
    let camera = &s.mission.camera;
    let frame = profile_frame(pp.center);
    let k0 = camera.fit_k(frame, insets, FOCUS_MAX_K);
    let framed = |k: f32| frame.map(|v| v * k);
    let Some(profile) = s.mission.store.map.profiles.get(pp.index) else {
        return (k0, framed(k0));
    };
    let [free_w, _] = camera.free(insets);
    let wide = |k: f32| {
        let e = near::extent(s, pp, profile, k);
        (e[0], e[2])
    };
    let fits = |k: f32| {
        let (x0, x1) = wide(k);
        x1 - x0 <= free_w
    };
    let mut k = k0;
    if !fits(k) {
        // Names keep their size, so the room they need does not shrink with
        // the scale: search for the closest scale they fit at.
        let (mut lo, mut hi) = (FOCUS_MIN_K.min(k0), k0);
        for _ in 0..14 {
            let mid = (lo + hi) / 2.;
            if fits(mid) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        k = lo;
    }
    let (x0, x1) = wide(k);
    let f = framed(k);
    // Centred on the ring while the names fit that way; else on the names.
    let half = (f[2] - f[0]) / 2.;
    let mid = (f[0] + f[2]) / 2.;
    let reach = (mid - x0).max(x1 - mid);
    let x = if 2. * reach <= free_w.max(2. * half) {
        [mid - reach.max(half), mid + reach.max(half)]
    } else {
        [x0, x1]
    };
    (k, [x[0], f[1], x[1], f[3]])
}

fn strip_shown(s: &State) -> bool {
    s.mission.store.map.profiles.len() > SECTION_STRIP_FROM && s.mission.placed.sections.len() > 1
}

/// Whether a profile is in view under the section filter.
fn in_section(s: &State, index: usize) -> bool {
    match &s.mission.section {
        None => true,
        Some(section) => s
            .mission
            .store
            .map
            .profiles
            .get(index)
            .is_some_and(|p| p.section.as_ref() == Some(section)),
    }
}

/// Narrow the map to one section, or show them all.
pub fn show_section(s: &mut State, section: Option<String>) {
    s.mission.section = section;
    close_panels(s);
    s.mission.focus = None;
    refit(s, false);
}

/// Lay the map out again and store any seat or slot that was just taken.
fn relayout(s: &mut State) {
    let placed = layout::layout(
        &s.mission.store.map,
        &LayoutPrefs {
            seats: &s.prefs.mission_seats,
            slots: &s.prefs.mission_slots,
            now_ms: s.mission.now_ms(),
        },
    );
    let mut seats = s.prefs.mission_seats.clone();
    seats.extend(placed.seats.iter().map(|(k, v)| (k.clone(), *v)));
    // A slot is kept while its project is on the map in any form.
    let mut slots = placed.slots.clone();
    for (id, slot) in &s.prefs.mission_slots {
        if s.mission.store.project(id).is_some() {
            slots.entry(id.clone()).or_insert(*slot);
        }
    }
    if seats != s.prefs.mission_seats || slots != s.prefs.mission_slots {
        if s.fixture {
            s.prefs.mission_seats = seats;
            s.prefs.mission_slots = slots;
        } else {
            s.update_prefs(|p| {
                p.mission_seats = seats;
                p.mission_slots = slots;
            });
        }
    }
    s.mission.placed = placed;
}

fn all_nodes(placed: &Placed) -> Vec<NodeId> {
    let mut ids = Vec::new();
    for pp in &placed.profiles {
        ids.push(NodeId::Profile(pp.profile_id.clone()));
        for pj in &pp.projects {
            ids.push(NodeId::Project(pj.project_id.clone()));
            ids.extend(pj.tasks.iter().map(|t| NodeId::Task(t.thread_id.clone())));
        }
    }
    ids
}

/// Take a map from the backend (or a fixture). Structure lands with this
/// commit; what entered or moved springs on its `Live` values.
pub fn set_map(s: &mut State, map: MissionMap, tx: &mut Tx) {
    let old_map = s.mission.store.map.clone();
    let old_placed = std::mem::take(&mut s.mission.placed);
    if !s.mission.store.replace(map) {
        s.mission.placed = old_placed;
        return;
    }
    relayout(s);
    // What came back from the ledger with "Keep" is kept as it lands.
    let returned: Vec<String> = s
        .mission
        .keep_on_return
        .iter()
        .filter(|id| s.mission.store.project(id).is_some())
        .cloned()
        .collect();
    for id in returned {
        s.mission.keep_on_return.remove(&id);
        // Its pin was sent with the reopen; this draws it before the
        // gateway's next map says so.
        if s.mission.store.project(&id).is_some_and(|p| !p.keep) {
            s.mission.store.toggle_keep(&id);
        }
    }
    let m = &mut s.mission;
    if m.loaded {
        let changes = model::diff((&old_map, &old_placed), (&m.store.map, &m.placed));
        if m.motion
            .apply(&changes, crate::design::look::motion_reduced())
        {
            tx.wake_after(Duration::ZERO);
        }
    }
    m.motion.ensure(all_nodes(&m.placed));
    m.loaded = true;
    // What was focused or open may be gone.
    if m.focus
        .as_ref()
        .is_some_and(|id| !m.placed.profiles.iter().any(|p| &p.profile_id == id))
    {
        m.focus = None;
        m.selected = None;
    }
    if let Some(id) = &m.selected
        && !all_nodes(&m.placed).contains(id)
    {
        m.selected = None;
    }
    // Answered elsewhere: nothing stays walked to or suggested for it.
    let open: HashSet<&str> = m
        .store
        .map
        .attention
        .iter()
        .map(|a| a.source_ref.as_str())
        .collect();
    if m.walked.as_deref().is_some_and(|r| !open.contains(r)) {
        m.walked = None;
    }
    if m.queue
        .surfaced
        .as_deref()
        .is_some_and(|r| !open.contains(r))
    {
        m.queue.surfaced = None;
    }
    m.queue.suggested.retain(|r, _| open.contains(r.as_str()));
    if !s.mission.camera.touched {
        refit(s, true);
    }
}

/// Change the store by hand (a project just asked for) and let what
/// entered or moved spring, as a new map would.
fn restructure(s: &mut State, tx: &mut Tx, change: impl FnOnce(&mut Store)) {
    let old_map = s.mission.store.map.clone();
    let old_placed = s.mission.placed.clone();
    change(&mut s.mission.store);
    relayout(s);
    let m = &mut s.mission;
    let changes = model::diff((&old_map, &old_placed), (&m.store.map, &m.placed));
    if m.motion
        .apply(&changes, crate::design::look::motion_reduced())
    {
        tx.wake_after(Duration::ZERO);
    }
    m.motion.ensure(all_nodes(&m.placed));
}

/// A project was just asked of `profile_id`: a planning node stands in its
/// place until the gateway lists the real one.
pub fn began(s: &mut State, profile_id: &str, words: &str, tx: &mut Tx) {
    let now = s.mission.now_ms();
    let title: String = words
        .lines()
        .next()
        .unwrap_or(words)
        .chars()
        .take(80)
        .collect();
    let profile_id = profile_id.to_string();
    restructure(s, tx, |store| {
        store.add_planning(&profile_id, &title, now);
    });
}

/// Say one line above the bar (a gateway's refusal).
pub fn notice(s: &mut State, text: String, tx: &mut Tx) {
    tx.animated();
    s.mission.toast = Some(Toast {
        text,
        undo: false,
        until: (!s.fixture).then(|| Instant::now() + TOAST_TIME),
    });
    tx.wake_after(TOAST_TIME);
}

/// The report dot of `thread_id` travels its link once.
pub(super) fn pulse_for(s: &mut State, thread_id: &str) {
    let id = NodeId::Task(thread_id.to_string());
    let delta = s.mission.placed.profiles.iter().find_map(|pp| {
        pp.projects.iter().find_map(|pj| {
            pj.tasks
                .iter()
                .find(|t| t.thread_id == thread_id)
                .map(|t| [pj.pos[0] - t.pos[0], pj.pos[1] - t.pos[1]])
        })
    });
    if let Some(delta) = delta {
        s.mission.motion.pulse(&id, delta, !lively(s));
    }
}

/// Take a stream hint. Returns whether the map must be fetched again.
pub fn apply_hint(s: &mut State, hint: &MissionHintEvent) -> bool {
    let refetch = s.mission.store.apply_hint(hint);
    if let Some(verb) = &hint.live_verb {
        // The report travels from the task to its project.
        let thread_id = verb.thread_id.clone();
        pulse_for(s, &thread_id);
    }
    refetch
}

/// The world rectangle a focused profile is framed by.
fn profile_frame(center: [f32; 2]) -> [f32; 4] {
    // Names run sideways out of the ring; above it only a task's name, and
    // below it the profile's own.
    [
        center[0] - RING_R - 70.,
        center[1] - RING_R - 30.,
        center[0] + RING_R + 70.,
        center[1] + RING_R + 50.,
    ]
}

/// Frame what the state says is in view: the focused profile, else all.
pub(super) fn refit(s: &mut State, instant: bool) {
    let instant = instant || crate::design::look::motion_reduced();
    let insets = insets(s);
    // Under the section filter the overview frames that section alone.
    let shown: Vec<[f32; 2]> = s
        .mission
        .placed
        .profiles
        .iter()
        .filter(|pp| in_section(s, pp.index))
        .map(|pp| pp.center)
        .collect();
    let focused = s.mission.focus.as_ref().and_then(|id| {
        s.mission
            .placed
            .profiles
            .iter()
            .find(|p| &p.profile_id == id)
            .map(|pp| focus_fit(s, pp, insets))
    });
    let m = &mut s.mission;
    match focused {
        Some((k, rect)) => {
            m.camera.fly_scaled(k, rect, insets, instant);
            m.camera.level = if m.sheet.as_ref().is_some_and(|x| !x.nova) {
                Level::L3
            } else {
                Level::L2
            };
        }
        None => {
            let b = if m.section.is_some() && !shown.is_empty() {
                shown
                    .iter()
                    .fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, c| {
                        [
                            b[0].min(c[0] - RING_R),
                            b[1].min(c[1] - RING_R),
                            b[2].max(c[0] + RING_R),
                            b[3].max(c[1] + RING_R),
                        ]
                    })
            } else {
                m.placed.bounds
            };
            // The lowest row's names hang under its rings at screen size.
            // The top row's rings need less air than a focused profile.
            let insets = Insets {
                top: insets.top - 10.,
                bottom: insets.bottom + NAME_ROOM,
                ..insets
            };
            let frame = [b[0] - 14., b[1] - 14., b[2] + 14., b[3] + 8.];
            m.camera.fly_to(frame, insets, OVERVIEW_MAX_K, instant);
            m.camera.level = level_for(Level::L1, m.camera.k()).min(Level::L1);
        }
    }
    m.camera.touched = false;
}

/// What is stacked above the bar changed height: frame the map again in
/// what is left, unless the person has moved the camera themselves.
pub(super) fn reframe(s: &mut State) {
    if !s.mission.camera.touched {
        refit(s, false);
    }
}

/// The page's size changed (or became known).
fn resized(s: &mut State, size: [f32; 2]) {
    if s.mission.camera.viewport == size {
        return;
    }
    s.mission.camera.viewport = size;
    if !s.mission.camera.touched {
        refit(s, true);
    }
}

/// Show mission control.
pub fn open(s: &mut State) {
    s.page = Page::Mission;
    relayout(s);
    refit(s, true);
}

/// The View menu's "Mission Control": there and back to the classic view.
pub fn toggle(s: &mut State) {
    if s.page == Page::Mission {
        classic(s);
    } else {
        open(s);
    }
}

/// Back to the classic sidebar and chat.
pub fn classic(s: &mut State) {
    s.page = if s.chat.is_some() {
        Page::Chat
    } else {
        Page::Draft
    };
    if s.page == Page::Draft && s.workspace.draft.is_none() {
        s.page = Page::Chat;
    }
}

/// Fly to a profile: it fills the stage and its nodes become real.
pub fn focus_profile(s: &mut State, profile_id: &str, _tx: &mut Tx) {
    if !s
        .mission
        .placed
        .profiles
        .iter()
        .any(|p| p.profile_id == profile_id)
    {
        return;
    }
    s.mission.focus = Some(profile_id.to_string());
    s.mission.selected = None;
    s.mission.sheet = None;
    s.mission.drawer = None;
    s.mission.hover = None;
    s.mission.bar.picked = None;
    // Another profile's ledger does not follow the camera.
    if s.mission
        .ledger
        .as_ref()
        .is_some_and(|l| l.profile_id != profile_id)
    {
        s.mission.ledger = None;
    }
    s.mission.cursor = Some(NodeId::Profile(profile_id.to_string()));
    refit(s, false);
}

/// Close the sheet, the ledger and any drawer. Nothing about a run changes.
pub fn close_panels(s: &mut State) {
    s.mission.sheet = None;
    s.mission.ledger = None;
    s.mission.drawer = None;
    s.mission.selected = None;
}

/// Back to all profiles.
pub fn overview(s: &mut State) {
    close_panels(s);
    s.mission.focus = None;
    s.mission.hover = None;
    refit(s, false);
}

/// One level out: a drawer, the ledger or the sheet closes, then the
/// profile lets go. `false` when there was nothing to back out of.
pub fn back(s: &mut State) -> bool {
    if s.mission.drawer.take().is_some() {
        return true;
    }
    if s.mission.ledger.take().is_some() || sheet::close(s) {
        refit(s, false);
        return true;
    }
    if s.mission.selected.take().is_some() {
        s.mission.camera.level = Level::L2;
        return true;
    }
    if s.mission.focus.is_some() || s.mission.camera.touched {
        overview(s);
        return true;
    }
    false
}

/// The thread a node stands for.
fn thread_of(s: &State, id: &NodeId) -> Option<String> {
    match id {
        NodeId::Task(thread_id) => Some(thread_id.clone()),
        NodeId::Project(project_id) => s
            .mission
            .store
            .project(project_id)
            .map(|p| p.lead_thread_id.clone()),
        _ => None,
    }
}

/// Press a project or task: its sheet opens over the map (L3), the camera
/// moves its profile into the room the sheet leaves, and the project counts
/// as read. Reading is per project: nothing else in the profile is marked.
pub fn open_node(s: &mut State, id: &NodeId, tx: &mut Tx) {
    let Some(thread) = thread_of(s, id) else {
        return;
    };
    // A project just asked for has no thread yet.
    if thread.starts_with("starting:") {
        return;
    }
    let Some((profile_id, project_id)) = s
        .mission
        .store
        .locate(&thread)
        .map(|(profile, project)| (profile.profile_id.clone(), project.project_id.clone()))
    else {
        return;
    };
    let (title, runs_on) = match s.mission.store.task(&thread) {
        Some(task) => (task.title.clone(), task.runs_on.clone()),
        None => s
            .mission
            .store
            .project(&project_id)
            .map(|p| (p.title.clone(), p.runs_on.clone()))
            .unwrap_or_default(),
    };
    s.mission.focus = Some(profile_id);
    s.mission.selected = Some(id.clone());
    s.mission.cursor = Some(id.clone());
    s.mission.hover = None;
    sheet::open(s, &thread, title, runs_on.is_some(), tx);
    refit(s, false);
    // Opening a project (or one of its tasks) is what reads it.
    mark_read(s, &project_id);
    let now = s.mission.now_ms();
    let seen: Vec<String> = s
        .mission
        .store
        .unseen()
        .filter(|a| a.thread_id == thread || a.root_thread_id == thread)
        .map(|a| a.source_ref.clone())
        .collect();
    for source_ref in seen {
        see(s, &source_ref, now);
    }
}

/// Open a project by id, on the map or inside a "Parked" / "+ n more" node.
pub fn open_project(s: &mut State, project_id: &str, tx: &mut Tx) {
    open_node(s, &NodeId::Project(project_id.to_string()), tx);
}

/// Mark an attention item seen, here and on its gateway.
fn see(s: &mut State, source_ref: &str, now: i64) {
    if let Some(request) = s.mission.store.mark_seen(source_ref, now) {
        live::send(s, live::Request::MarkAttention(request));
    }
}

/// Leave the map for a thread's full chat.
pub fn open_thread(s: &mut State, thread_id: &str) {
    crate::workspace::open_thread(s, thread_id.to_string());
    if s.page == Page::Mission {
        s.page = Page::Chat;
    }
}

/// The person read one project (its sheet, or "Mark read"). Never a whole
/// profile at once.
pub fn mark_read(s: &mut State, project_id: &str) {
    let now = s.mission.now_ms();
    if let Some(request) = s.mission.store.mark_read(project_id, now) {
        live::send(s, live::Request::MarkRead(request));
    }
}

/// "Keep" a project on the map, or let it go: here at once, and pinned on
/// its gateway so it holds across restarts and every other surface.
pub fn toggle_keep(s: &mut State, project_id: &str) {
    let Some(keep) = s.mission.store.toggle_keep(project_id) else {
        return;
    };
    if let Some(thread_id) = s
        .mission
        .store
        .project(project_id)
        .map(|p| p.lead_thread_id.clone())
    {
        live::send(s, live::Request::Keep { thread_id, keep });
    }
}

/// Settle a read project: it springs into its core, then leaves the map.
pub fn settle(s: &mut State, project_id: &str, tx: &mut Tx) {
    if !s.mission.store.can_settle(project_id) {
        return;
    }
    // One at a time: a settle already on its way lands first.
    finish_settle(s);
    if crate::design::look::motion_reduced() {
        s.mission.settling = Some((project_id.to_string(), Instant::now()));
        finish_settle(s);
        return;
    }
    let delta = s.mission.placed.profiles.iter().find_map(|pp| {
        pp.projects
            .iter()
            .find(|pj| pj.project_id == project_id)
            .map(|pj| [pp.center[0] - pj.pos[0], pp.center[1] - pj.pos[1]])
    });
    if let Some(delta) = delta {
        let id = NodeId::Project(project_id.to_string());
        s.mission.motion.settle(&id, delta);
    }
    s.mission.settling = Some((project_id.to_string(), Instant::now() + motion::SETTLE_TIME));
    tx.wake_after(motion::SETTLE_TIME);
    s.mission.drawer = None;
}

/// Take the settling project off the map, tell its gateway, and say so
/// above the bar with the way back.
pub(super) fn finish_settle(s: &mut State) -> bool {
    let Some((project_id, _)) = s.mission.settling.take() else {
        return false;
    };
    settle_now(s, &project_id).is_some()
}

/// Settle without the flight (the timer, "Settle all read"). Returns the
/// settled project's title.
fn settle_now(s: &mut State, project_id: &str) -> Option<String> {
    let title = s.mission.store.project(project_id)?.title.clone();
    let thread = s
        .mission
        .store
        .project(project_id)
        .map(|p| p.lead_thread_id.clone());
    let now = s.mission.now_ms();
    let request = s.mission.store.settle(project_id, now)?;
    let undo = s.mission.store.last_settled() == Some(title.as_str());
    live::send(s, live::Request::Settle(request));
    // Its sheet goes with it.
    if s.mission.selected == Some(NodeId::Project(project_id.to_string()))
        || s.mission.sheet.as_ref().is_some_and(|x| x.thread == thread)
    {
        sheet::close(s);
        if s.mission.focus.is_some() {
            refit(s, false);
        }
    }
    s.mission.drawer = None;
    s.prefs.mission_slots.remove(project_id);
    relayout(s);
    let m = &mut s.mission;
    m.motion.ensure(all_nodes(&m.placed));
    m.toast = Some(Toast {
        text: format!("Settled '{title}'"),
        undo,
        until: (!s.fixture).then(|| Instant::now() + TOAST_TIME),
    });
    Some(title)
}

/// "Settle all read": every finished, read project of a profile at once.
pub fn settle_all_read(s: &mut State, profile_id: &str, tx: &mut Tx) {
    tx.animated();
    finish_settle(s);
    let ids = s.mission.store.settleable(profile_id);
    let count = ids.iter().filter(|id| settle_now(s, id).is_some()).count();
    if count > 1
        && let Some(toast) = s.mission.toast.as_mut()
    {
        toast.text = format!("Settled {count} read projects");
    }
    tx.wake_after(TOAST_TIME);
}

/// The timer's settle: a read, finished project whose hours are up.
pub(super) fn settle_due(s: &mut State, project_id: &str) -> bool {
    finish_settle(s);
    settle_now(s, project_id).is_some()
}

/// Put the last settled project back (`mod+z`, the toast's Undo).
pub fn undo_settle(s: &mut State, tx: &mut Tx) -> bool {
    let Some(request) = s.mission.store.undo_settle() else {
        return false;
    };
    tx.animated();
    live::send(s, live::Request::Settle(request));
    s.mission.toast = None;
    restructure(s, tx, |_| {});
    true
}

/// The quick composer's send while the map shows: the same bar, the same
/// address (the focused profile, else Nova).
pub fn quick_send(s: &mut State, text: String) {
    let mut tx = Tx::default();
    s.mission.bar.input.replace_text(text);
    bar::submit(s, &mut tx);
}

/// What the command menu lists from the map: every project on it, then the
/// settled work its search found. `(thread id, title, hint)`.
pub fn command_entries(s: &State) -> Vec<(String, String, String)> {
    let map = &s.mission.store.map;
    let mut out: Vec<(String, String, String)> = map
        .profiles
        .iter()
        .flat_map(|profile| {
            profile
                .projects
                .iter()
                .chain(&profile.parked_projects)
                .filter(|p| !p.project_id.starts_with("starting:"))
                .map(|project| {
                    (
                        project.lead_thread_id.clone(),
                        project.title.clone(),
                        format!("Project · {}", profile.display_name),
                    )
                })
        })
        .collect();
    let name = |id: &str| {
        map.profiles
            .iter()
            .find(|p| p.profile_id == id)
            .map_or_else(|| id.to_string(), |p| p.display_name.clone())
    };
    out.extend(s.mission.found.rows.iter().map(|row| {
        (
            row.thread_id.clone(),
            row.title.clone(),
            format!("Settled · {}", name(&row.profile_id)),
        )
    }));
    out
}

/// The command menu's search changed: look the words up in every profile's
/// ledger (one gateway job, a few rows per profile).
pub fn command_search(s: &mut State, query: &str) {
    let query = query.trim().to_string();
    let found = &mut s.mission.found;
    if found.query == query {
        return;
    }
    found.query = query.clone();
    found.asked += 1;
    if query.chars().count() < 2 {
        found.rows.clear();
        return;
    }
    let asked = found.asked;
    let profiles: Vec<String> = s
        .mission
        .store
        .map
        .profiles
        .iter()
        .take(24)
        .map(|p| p.profile_id.clone())
        .collect();
    crate::jobs::run(
        s,
        "mission",
        move |c| async move {
            let mut rows = Vec::new();
            for profile_id in profiles {
                let request = zlo_client::mission::MissionLedgerRequest {
                    profile_id,
                    query: Some(query.clone()),
                    cursor: None,
                    limit: Some(4),
                };
                match c.mission_ledger(&request).await {
                    Ok(page) => rows.extend(page.rows),
                    Err(e) => tracing::debug!(error = %e, "ledger search failed"),
                }
            }
            Ok(rows)
        },
        move |s, result, _| {
            let found = &mut s.mission.found;
            if found.asked == asked
                && let Ok(rows) = result
            {
                found.rows = rows;
            }
        },
    );
}

/// Open a project or settled thread picked in the command menu: on the map
/// when it is there, else its sheet alone.
pub fn open_from_command(s: &mut State, thread_id: &str, tx: &mut Tx) {
    if s.page != Page::Mission {
        open(s);
    }
    if let Some(project_id) = s
        .mission
        .store
        .locate(thread_id)
        .map(|(_, project)| project.project_id.clone())
    {
        open_project(s, &project_id, tx);
        return;
    }
    let title = s
        .mission
        .found
        .rows
        .iter()
        .find(|r| r.thread_id == thread_id)
        .map(|r| r.title.clone())
        .unwrap_or_default();
    close_panels(s);
    sheet::open(s, thread_id, title, false, tx);
    refit(s, false);
}

/// `Space`: go to the next thing that needs the person, oldest first, round
/// and round. Its profile fills the stage and its node opens.
pub fn next_attention(s: &mut State, tx: &mut Tx) -> bool {
    // One stop per stack: three approvals of the same tool in one project
    // are one thing to look at.
    let items = &s.mission.store.map.attention;
    let stacks = model::stacks(items);
    if stacks.is_empty() {
        return false;
    }
    let after = s
        .mission
        .walked
        .as_ref()
        .and_then(|last| {
            stacks
                .iter()
                .position(|stack| stack.items.iter().any(|i| &items[*i].source_ref == last))
        })
        .map_or(0, |i| (i + 1) % stacks.len());
    let Some(item) = stacks[after].items.first().map(|i| items[*i].clone()) else {
        return false;
    };
    go_to_attention(s, &item, tx);
    true
}

/// Open the node an attention item sits on. It becomes the decision `Enter`
/// answers (where the rules allow a default at all).
pub(super) fn go_to_attention(s: &mut State, item: &AttentionItem, tx: &mut Tx) {
    tx.animated();
    let id = if s.mission.store.task(&item.thread_id).is_some() {
        NodeId::Task(item.thread_id.clone())
    } else {
        NodeId::Project(item.root_thread_id.clone())
    };
    if thread_of(s, &id).is_some() && s.mission.store.locate(&item.root_thread_id).is_some() {
        open_node(s, &id, tx);
    } else {
        focus_profile(s, &item.profile_id, tx);
    }
    s.mission.walked = Some(item.source_ref.clone());
    let now = s.mission.now_ms();
    see(s, &item.source_ref, now);
}

/// Where an attention item's dot sits: on its task, else on its project,
/// its profile's "+ n more" or the core.
fn attention_pos(placed: &Placed, item: &AttentionItem) -> Option<[f32; 2]> {
    let pp = placed
        .profiles
        .iter()
        .find(|p| p.profile_id == item.profile_id)?;
    let project = pp
        .projects
        .iter()
        .find(|pj| pj.project_id == item.root_thread_id);
    let task = project.and_then(|pj| {
        pj.tasks
            .iter()
            .find(|t| t.thread_id == item.thread_id)
            .map(|t| t.pos)
    });
    task.or(project.map(|pj| pj.pos)).or(Some(pp.center))
}

/// The amber dots: real elements at every level, one per node that needs
/// the person, pinging while any of its items is unseen.
fn attention_dots(s: &State) -> Vec<El> {
    let p = &s.palette;
    let live = lively(s);
    let mut placed: Vec<[f32; 2]> = Vec::new();
    let mut dots = Vec::new();
    for item in &s.mission.store.map.attention {
        let Some(pos) = attention_pos(&s.mission.placed, item) else {
            continue;
        };
        if placed.contains(&pos) {
            continue;
        }
        placed.push(pos);
        let unseen = s
            .mission
            .store
            .unseen()
            .any(|a| attention_pos(&s.mission.placed, a) == Some(pos));
        let key = format!("mc-attn-{}", item.source_ref);
        let source = item.source_ref.clone();
        let d = ATTENTION_D;
        let mut dot = el()
            .key(key.clone())
            .pin(
                Some(HALF + pos[0] - d / 2.),
                Some(HALF + pos[1] - d / 2.),
                None,
                None,
            )
            .size(d, d)
            .screen_box(true);
        if let Some(ping) = motion::ping(&key, d, p.warning, unseen && live) {
            dot = dot.child(ping.pin(Some(0.), Some(0.), None, None));
        }
        dots.push(
            dot.child(
                el().key(format!("{key}-dot"))
                    .pin(Some(0.), Some(0.), None, None)
                    .size(d, d)
                    .radius(d / 2.)
                    .fill(p.warning)
                    .press_scale(crate::design::motion::press())
                    .role("button")
                    .label(format!("Needs you: {}", item.question))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        let item = s
                            .mission
                            .store
                            .map
                            .attention
                            .iter()
                            .find(|a| a.source_ref == source)
                            .cloned();
                        if let Some(item) = item {
                            go_to_attention(s, &item, tx);
                        }
                    }),
            ),
        );
    }
    dots
}

/// The wheel: a pinch-like zoom with `mod` held, else a pan. Lands on the
/// camera's live values; only a level change commits.
fn zoomed(s: &mut State, x: f32, y: f32, factor: f32, tx: &mut Tx) {
    let level = s.mission.camera.zoom_about(x, y, factor);
    let level = match level {
        // A node stays open while the scale stays in the profile range.
        Level::L2 if s.mission.sheet.as_ref().is_some_and(|x| !x.nova) => Level::L3,
        level => level,
    };
    if level == s.mission.camera.level {
        tx.live_only();
        return;
    }
    s.mission.camera.level = level;
    if level >= Level::L2 {
        // Zoomed in by hand: the profile under the pointer is the near one.
        let at = s.mission.camera.world_at(x, y);
        let nearest = s
            .mission
            .placed
            .profiles
            .iter()
            .min_by(|a, b| {
                let d = |c: [f32; 2]| (c[0] - at[0]).powi(2) + (c[1] - at[1]).powi(2);
                d(a.center).total_cmp(&d(b.center))
            })
            .map(|p| p.profile_id.clone());
        s.mission.focus = nearest;
    } else {
        s.mission.focus = None;
        s.mission.selected = None;
        s.mission.sheet = None;
        s.mission.drawer = None;
    }
}

pub fn view(s: &State, _cx: &mut Cx<State>, k: &Kit, _layer: &mut Vec<El>) -> El {
    let p = &s.palette;
    let m = &s.mission;
    let level = m.camera.level;
    let near_level = level >= Level::L2;
    let mut children: Vec<El> = Vec::new();
    if m.placed.sections.len() > 1 {
        for section in &m.placed.sections {
            let Some(name) = &section.name else { continue };
            children.push(
                col()
                    .key(format!("mc-section-{name}"))
                    .pin(
                        Some(HALF + section.center[0] - 150.),
                        Some(HALF + section.top - 60.),
                        None,
                        None,
                    )
                    .w(300.)
                    .h(40.)
                    .origin(0.5, 1.)
                    .justify_end()
                    .items_center()
                    .screen_box(true)
                    .inert()
                    .child(
                        text(name.to_uppercase())
                            .font(TextStyle::new(11., 600.))
                            .color(p.text_faint),
                    ),
            );
        }
    }
    let mut near: Vec<El> = Vec::new();
    for pp in &m.placed.profiles {
        let Some(profile) = m.store.map.profiles.get(pp.index) else {
            continue;
        };
        if !in_section(s, pp.index) {
            continue;
        }
        let focused = m.focus.as_deref() == Some(pp.profile_id.as_str());
        let dim = near_level && m.focus.is_some() && !focused;
        let look = far::Look {
            level,
            dim,
            near: near_level && focused,
            // A stepped-back neighbour whose name the index or a sheet
            // would cut in half goes without it.
            unnamed: dim && !m.camera.touched && {
                let x = m.camera.screen_of(pp.center)[0];
                let [left, right] = stage_edges(s);
                x - NEIGHBOUR_NAME_HALF < left || x + NEIGHBOUR_NAME_HALF > right
            },
        };
        children.extend(far::profile(s, pp, profile, look));
        if look.near {
            near = near::profile(s, pp, profile);
        }
    }
    // The focused profile's elements over every painted profile, the amber
    // dots over everything.
    children.extend(near);
    children.extend(attention_dots(s));
    children.extend(ledger::drawer(s));

    let world = m.camera.bind(
        el().key("mc-world")
            .pin(Some(0.), Some(0.), None, None)
            .size(WORLD, WORLD)
            .origin(0., 0.)
            .children(children),
    );
    // The map draws only where nothing lies over it: right of the index,
    // left of an open sheet or ledger. The camera's points stay the page's.
    let [vw, vh] = m.camera.viewport;
    let panel = panel_room(s);
    let [clip_l, stage_r] = stage_edges(s);
    let clip_r = vw - stage_r;
    let stage = el()
        .key("mc-stage")
        .pin(Some(clip_l), Some(0.), Some(clip_r), Some(0.))
        .clip_rounded(0.)
        .child(
            el().key("mc-stage-page")
                .pin(Some(-clip_l), Some(0.), None, None)
                .size(vw.max(1.), vh.max(1.))
                .child(world),
        );
    let viewport = el()
        .key("mc-viewport")
        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
        .clip_rounded(0.)
        .on_wheel(|s: &mut State, e: rune::WheelEvent, tx: &mut Tx| {
            if e.mods.cmd || e.mods.ctrl {
                zoomed(s, e.x, e.y, (e.dy * 0.004).exp(), tx);
            } else {
                s.mission.camera.pan_by(e.dx, e.dy);
                tx.live_only();
            }
            true
        })
        .on_magnify(|s: &mut State, e: rune::MagnifyEvent, tx: &mut Tx| {
            zoomed(s, e.x, e.y, 1. + e.delta, tx);
            true
        })
        .on_drag(
            |s: &mut State, d: &mut rune::Drag, tx: &mut Tx| match d.phase {
                Phase::Down => {
                    s.mission.camera.drag(true, 0., 0.);
                    tx.live_only();
                }
                Phase::Move => {
                    if d.dx.abs().max(d.dy.abs()) > CLICK_SLOP {
                        s.mission.camera.drag(false, d.dx, d.dy);
                    }
                    tx.live_only();
                }
                Phase::Up => {
                    s.mission.camera.end_drag();
                    // A press on empty map backs out one level.
                    if d.dx.abs().max(d.dy.abs()) <= CLICK_SLOP {
                        back(s);
                    } else {
                        tx.live_only();
                    }
                }
            },
        )
        .child(stage);
    let mut page = el()
        .key("mission")
        .w_full()
        .h_full()
        .fill(p.bg)
        .on_layout(|s: &mut State, rect: [f32; 4]| resized(s, [rect[2], rect[3]]))
        .child(viewport);
    if index_shown(s) {
        page = page.child(index::view(s, INDEX_W));
    }
    if strip_shown(s) {
        page = page.child(section_strip(s));
    }
    // A side panel over the map: the sheet, else the ledger.
    if let Some(side) = sheet::view(s, k).or_else(|| ledger::view(s)) {
        page = page.child(side);
    }
    // The bar stays, whatever is open, centred in what the panel leaves.
    page.child(bar::dock(s, panel))
}

/// `All · Home · Study · Work`: narrows a crowded map to one section.
fn section_strip(s: &State) -> El {
    let p = &s.palette;
    let m = &s.mission;
    let mut names: Vec<Option<String>> = vec![None];
    names.extend(
        m.placed
            .sections
            .iter()
            .filter_map(|x| x.name.clone())
            .map(Some),
    );
    let chips = names.into_iter().map(|name| {
        let on = m.section == name;
        let label = name.clone().unwrap_or_else(|| "All".into());
        let count = match &name {
            None => m.store.map.profiles.len(),
            Some(n) => m
                .store
                .map
                .profiles
                .iter()
                .filter(|x| x.section.as_ref() == Some(n))
                .count(),
        };
        row()
            .key(format!("mc-section-chip-{label}"))
            .h(26.)
            .px(11.)
            .gap(6.)
            .center_y()
            .radius(13.)
            .fill(if on {
                p.surface_raised
            } else {
                rune::Color::TRANSPARENT
            })
            .hover_fill(p.hover)
            .press_scale(crate::design::motion::press())
            .role("button")
            .label(format!("Show {label}: {count} profiles"))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.animated();
                show_section(s, name.clone());
            })
            .child(
                text(label)
                    .font(TextStyle::new(12.5, if on { 600. } else { 500. }))
                    .color(if on { p.text } else { p.text_muted }),
            )
            .child(
                text(count.to_string())
                    .font(TextStyle::new(11.5, 400.))
                    .color(p.text_faint),
            )
    });
    let left = if index_shown(s) { INDEX_W } else { 0. };
    row()
        .key("mc-sections")
        .pin(Some(left), Some(10.), Some(0.), None)
        .h(30.)
        .center()
        .child(
            row()
                .gap(2.)
                .padding(2.)
                .radius(15.)
                .fill(p.surface_overlay)
                .border(1., p.border)
                .role("group")
                .label("Sections")
                .children(chips),
        )
}
