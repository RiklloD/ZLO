//! Mission control: every profile, its open projects and their tasks on one
//! map (`Page::Mission`). Design: `~/.zlo-mission-control/ARCHITECTURE.md`.
//!
//! | File | Job |
//! |---|---|
//! | `model.rs` | the store: the last map, diffs by id, local changes, escalation |
//! | `layout.rs` | pure placement: seats, slots, fans, ceilings |
//! | `camera.rs` | live offset and scale, fly-to, the four levels |
//! | `far.rs` | a profile as one painted shape |
//! | `labels.rs` | where the focused profile's names go so none lies on another |
//! | `near.rs`, `card.rs` | the focused profile as real elements with connectors; a node's card |
//! | `motion.rs` | springs and the two capped loops |
//! | `titlebar.rs`, `index.rs` | the titlebar's few quiet words, the accessible tree |
//! | `nova.rs` | Nova's deck: the optic, the readouts, the spotlight, the sightline |
//! | `bar.rs` | what the person says to the map and to whom (the deck's command line) |
//! | `queue.rs` | what needs the person: the spotlight, the sheet's card, their rules |
//! | `stage.rs` | the world layer, the amber dots, drag / wheel / pinch |
//! | `sheet.rs` | the overlay that hosts a thread's chat as a brief |
//! | `settling.rs` | a project leaving the map: the flight, the toast, undo |
//! | `command.rs` | what the command menu lists and finds on the map |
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
mod command;
pub mod demo;
pub mod dense;
#[cfg(test)]
mod dense_tests;
pub mod far;
pub mod fixtures;
mod index;
mod input;
#[cfg(test)]
mod interaction_tests;
mod labels;
pub mod layout;
#[cfg(test)]
mod layout_tests;
pub mod ledger;
pub mod live;
pub mod model;
pub mod motion;
mod near;
pub mod nova;
#[cfg(test)]
mod nova_tests;
mod optics;
#[cfg(test)]
mod panels_tests;
pub mod queue;
mod quiet;
#[cfg(test)]
mod runtime_tests;
mod settling;
pub mod shapes;
#[cfg(test)]
mod shapes_tests;
pub mod sheet;
mod stage;
mod titlebar;
#[cfg(test)]
mod travel_tests;
mod words;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use rune::Tx;
use zlo_client::mission::{MissionHintEvent, MissionMap};

use crate::state::{Page, State};
use camera::{Camera, FOCUS_MAX_K, Insets, Level, OVERVIEW_MAX_K, level_for};
use layout::{LayoutPrefs, Placed, RING_R};
use model::{NodeId, Store};

pub use command::{command_entries, command_search, open_from_command};
pub use input::{on_key, on_key_capture, poll};
use settling::{finish_settle, settle_due};
pub use settling::{settle, settle_all_read, undo_settle};
use stage::go_to_attention;
pub use stage::{next_attention, view};
pub use titlebar::{crumbs, titlebar_actions};

/// Below this width the index hides and the map takes the whole page.
pub const INDEX_MIN_W: f32 = 860.;
const INDEX_W: f32 = 244.;
/// The least width of map the index and a side panel leave between them.
const STAGE_MIN_W: f32 = 480.;
/// Below this height of page Nova keeps to one line: the note would leave
/// the map a strip.
pub(super) const DECK_MIN_H: f32 = 590.;
/// The amber dot's screen size, and the box round it that takes a press.
const ATTENTION_D: f32 = 12.;
const ATTENTION_HIT: f32 = 24.;
/// A drag shorter than this is a click.
const CLICK_SLOP: f32 = 4.;
/// Past this many profiles the section strip shows.
pub const SECTION_STRIP_FROM: usize = 12;
// The filter, a screen-sized caption and air on either side of it.
const STRIP_ROOM: f32 = 60.;
/// The room a section's heading takes over its rings at the overview.
const SECTION_HEAD_ROOM: f32 = 18. + stage::SECTION_GAP;
/// Half the room a stepped-back neighbour's name needs to show whole.
const NEIGHBOUR_NAME_HALF: f32 = 56.;
/// Clear map between the stage's edge and a side panel's.
const STAGE_GUTTER: f32 = 4.;
/// How long a toast stays.
const TOAST_TIME: Duration = Duration::from_secs(8);

/// A line in Nova's deck: what just settled (with the way back), or what a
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
    /// A fixture that breathes all the same (`mission-live`): the scene a
    /// walkthrough records the map's motion from.
    pub demo_motion: bool,
    /// A map has been taken (the first one lands without entrances).
    loaded: bool,
    /// A project on its way into its core, and when it leaves the map.
    pub(super) settling: Option<(String, Instant)>,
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
    pub(super) asked: u64,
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

/// Whether the map may breathe: [`lively`], and the map is the real one (a
/// fixture scene is a still, unless it asks to move).
pub(super) fn ambient(s: &State) -> bool {
    lively(s) && (!s.fixture || s.mission.demo_motion)
}

fn index_shown(s: &State) -> bool {
    let w = s.mission.camera.viewport[0];
    // Beside an open sheet or ledger the index gives way where the two
    // would leave the map less than `STAGE_MIN_W` between them.
    w >= INDEX_MIN_W && (sheet::room(s) == 0. || w - INDEX_W - sheet::room(s) >= STAGE_MIN_W)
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
        // Nova's deck, as tall as it is now, and the strip under it.
        top: nova::room(s, panel) + if strip_shown(s) { STRIP_ROOM } else { 0. },
        // The focused profile is centred in what a sheet leaves free; the
        // stage is narrow beside one, so the margin is too.
        right: if panel > 0. {
            panel + STAGE_GUTTER + 8.
        } else {
            28.
        },
        // The legend has the stage's last line while a profile fills it.
        bottom: if legend_shown(s) { 46. } else { 22. },
    }
}

/// Whether the legend of task states shows: under a focused profile, where
/// the window has a line to spare and no panel is open beside the map.
pub(super) fn legend_shown(s: &State) -> bool {
    let [w, h] = s.mission.camera.viewport;
    s.mission.focus.is_some() && panel_room(s) == 0. && w >= 900. && h >= DECK_MIN_H
}

/// The room a profile's name and status line take under its ring, in
/// screen points: they keep their size however far out the camera is.
const NAME_ROOM: f32 = 42.;
/// How far a profile's name reaches past its ring to either side at the
/// overview, in screen points.
const NAME_SIDE: f32 = 48.;

/// The stage's left and right edges in page points: where the map shows
/// between the index and an open side panel.
pub(super) fn stage_edges(s: &State) -> [f32; 2] {
    let panel = panel_room(s);
    let right = if panel > 0. { panel + STAGE_GUTTER } else { 0. };
    [index_room(s), s.mission.camera.viewport[0] - right]
}
/// The least a focused profile is scaled to so its names fit beside a sheet.
const FOCUS_MIN_K: f32 = 1.0;
/// How far the names may push a focused profile back from the scale its
/// ring fills the stage at. Past it the ring stays and the names give way:
/// a long one ends at the stage's edge, a crowded one is left to the
/// pointer ([`quiet`]).
const FOCUS_GIVE: f32 = 0.62;

/// The scale and scaled rectangle that show the focused profile `pp` with
/// every name inside what `insets` leave: `frame` at `k`, zoomed out and
/// re-centred sideways just as far as the names need.
fn focus_fit(s: &State, pp: &layout::PlacedProfile, insets: Insets) -> (f32, [f32; 4]) {
    let camera = &s.mission.camera;
    let [free_w, free_h] = camera.free(insets);
    // The ring fills what the stage leaves once the names have their room.
    // That room is in screen points, as names are: a small profile (one of
    // many) comes as close as a large one.
    let (c, r) = (pp.center, pp.radius);
    let across = (2. * r).max(1.);
    let k0 = ((free_w - FRAME_AIR[0] - FRAME_AIR[2]) / across)
        .min((free_h - FRAME_AIR[1] - FRAME_AIR[3]) / across)
        .clamp(camera::MIN_K, FOCUS_MAX_K);
    let framed = |k: f32| {
        [
            (c[0] - r) * k - FRAME_AIR[0],
            (c[1] - r) * k - FRAME_AIR[1],
            (c[0] + r) * k + FRAME_AIR[2],
            (c[1] + r) * k + FRAME_AIR[3],
        ]
    };
    let Some(profile) = s.mission.store.map.profiles.get(pp.index) else {
        return (k0, framed(k0));
    };
    let fits = |k: f32, settle: bool| {
        let e = labels::extent(s, pp, profile, k, settle);
        let f = framed(k);
        e[2] - e[0] <= free_w && e[3].max(f[3]) - e[1].min(f[1]) <= free_h
    };
    // A crowded ring may already have been scaled down for the overview.
    // In focus, keep its task fan at the same minimum pitch as a full
    // ring. Long names can trim at the edge, but seals cannot overlap.
    let minimum = if labels::crowded(pp) {
        FOCUS_MIN_K * layout::RING_R / r
    } else {
        FOCUS_MIN_K
    };
    let floor = minimum.min(k0).max(k0 * FOCUS_GIVE);
    let mut k = k0;
    if !fits(k, false) {
        // Names keep their size, so the room they need does not shrink with
        // the scale: search for the closest scale they fit at.
        let (mut lo, mut hi) = (floor, k0);
        // Each step lays out every name: eight are close enough.
        for _ in 0..8 {
            let mid = (lo + hi) / 2.;
            // The search takes the cheap look at where names go.
            if fits(mid, false) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        k = lo;
    }
    let mut e = labels::extent(s, pp, profile, k, true);
    // Names that stepped aside may need a little more room: one step down.
    let f = framed(k);
    if e[2] - e[0] > free_w || e[3].max(f[3]) - e[1].min(f[1]) > free_h {
        k = (k * 0.92).max(floor);
        e = labels::extent(s, pp, profile, k, true);
    }
    let (x0, x1) = (e[0], e[2]);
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
    // Tall enough for the names under the dial (the profile's own last).
    (k, [x[0], f[1].min(e[1]), x[1], f[3].max(e[3])])
}

fn strip_shown(s: &State) -> bool {
    // It narrows the overview: with one profile filling the stage there is
    // nothing for it to narrow.
    s.mission.focus.is_none()
        && s.mission.store.map.profiles.len() > SECTION_STRIP_FROM
        && s.mission.placed.sections.len() > 1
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

/// Whether a profile is on the map as it is narrowed now.
pub(super) fn in_view(s: &State, profile_id: &str) -> bool {
    s.mission
        .placed
        .profiles
        .iter()
        .find(|pp| pp.profile_id == profile_id)
        .is_some_and(|pp| in_section(s, pp.index))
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
            dials: &s.prefs.mission_dials,
            sizes: &s.prefs.mission_sizes,
            now_ms: s.mission.now_ms(),
        },
    );
    let mut seats = s.prefs.mission_seats.clone();
    seats.extend(placed.seats.iter().map(|(k, v)| (k.clone(), *v)));
    let mut dials = s.prefs.mission_dials.clone();
    dials.extend(placed.dials.iter().map(|(k, v)| (k.clone(), *v)));
    let mut sizes = s.prefs.mission_sizes.clone();
    sizes.extend(placed.sizes.iter().map(|(k, v)| (k.clone(), *v)));
    // A slot is kept while its project is on the map in any form.
    let mut slots = placed.slots.clone();
    for (id, slot) in &s.prefs.mission_slots {
        if s.mission.store.project(id).is_some() {
            slots.entry(id.clone()).or_insert(*slot);
        }
    }
    if seats != s.prefs.mission_seats
        || slots != s.prefs.mission_slots
        || dials != s.prefs.mission_dials
        || sizes != s.prefs.mission_sizes
    {
        if s.fixture {
            s.prefs.mission_seats = seats;
            s.prefs.mission_slots = slots;
            s.prefs.mission_dials = dials;
            s.prefs.mission_sizes = sizes;
        } else {
            s.update_prefs(|p| {
                p.mission_seats = seats;
                p.mission_slots = slots;
                p.mission_dials = dials;
                p.mission_sizes = sizes;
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
    let before = near::project_ids(s, &profile_id);
    restructure(s, tx, |store| {
        store.add_planning(&profile_id, &title, now);
    });
    near::arrive(s, &profile_id, &before);
}

/// Say one line in Nova's deck (a gateway's refusal).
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
        nova::arrive(s);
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

/// The room a focused profile keeps round its ring, in screen points
/// (left, top, right, bottom). Names run sideways out of the ring; above it
/// only a task's name, and below it the profile's own.
const FRAME_AIR: [f32; 4] = [120., 50., 120., 86.];

/// Frame what the state says is in view: the focused profile, else all.
pub(super) fn refit(s: &mut State, instant: bool) {
    let instant = instant || crate::design::look::motion_reduced();
    let (near_was, k_was) = near::near_before(s);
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
    // Nova's keep-clear zone at the overview: as wide as Nova says, as
    // deep as its room and the strip under it.
    let zone = match nova::keep_clear(s, panel_room(s)) {
        Some([x, _, w, _]) => [x, 0., x + w, insets.top],
        None => {
            let [l, r] = stage_edges(s);
            let mid = (l + r) / 2.;
            let half = layout::NOVA_ZONE[0] / 2.;
            [mid - half, 0., mid + half, insets.top]
        }
    };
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
            let frame = [b[0] - 14., b[1] - 14., b[2] + 14., b[3] + 8.];
            // A name is wider than its ring: the outermost keep that much
            // from the index and the window's edge.
            let insets = Insets {
                left: insets.left + NAME_SIDE,
                right: insets.right + NAME_SIDE,
                ..insets
            };
            // Rings beside Nova may rise into the top corners; none goes
            // under it.
            let rings: Vec<([f32; 2], f32)> = m
                .placed
                .profiles
                .iter()
                .filter(|pp| shown.contains(&pp.center))
                .map(|pp| (pp.center, pp.radius))
                .collect();
            let top = layout::overview_top(
                &rings,
                frame,
                &layout::OverviewFit {
                    viewport: m.camera.viewport,
                    left: insets.left,
                    right: insets.right,
                    bottom: insets.bottom + NAME_ROOM,
                    top_min: 16.,
                    zone,
                    name_room: NAME_ROOM,
                    // A section's heading stands over its rings.
                    head_room: if m.placed.sections.len() > 1 {
                        SECTION_HEAD_ROOM
                    } else {
                        0.
                    },
                    min_k: camera::MIN_K,
                    max_k: OVERVIEW_MAX_K,
                },
            );
            let insets = Insets {
                top,
                bottom: insets.bottom + NAME_ROOM,
                ..insets
            };
            m.camera.fly_to(frame, insets, OVERVIEW_MAX_K, instant);
            m.camera.level = level_for(Level::L1, m.camera.k()).min(Level::L1);
        }
    }
    m.camera.touched = false;
    near::journey(s, near_was, k_was, instant);
}

/// Nova's deck changed height: frame the map again in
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
    // Work on a linked computer opens there: the app moves to that computer
    // and opens the thread on it, as a click in its sidebar would. Asking
    // this computer's gateway for it is a 404: the thread is not here.
    let env = match s.mission.store.task(thread_id) {
        Some(task) => task.runs_on.clone(),
        None => s
            .mission
            .store
            .locate(thread_id)
            .and_then(|(_, project)| project.runs_on.clone()),
    };
    if let Some(env) = env {
        let opened = crate::remote::peers::open_linked_thread(
            s,
            &env.environment_id,
            &env.label,
            thread_id.to_string(),
        );
        if let Err(why) = opened {
            let mut tx = Tx::default();
            notice(s, why, &mut tx);
        }
        return;
    }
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

/// The quick composer's send while the map shows: the same bar, the same
/// address (the focused profile, else Nova).
pub fn quick_send(s: &mut State, text: String) {
    let mut tx = Tx::default();
    s.mission.bar.input.replace_text(text);
    bar::submit(s, &mut tx);
}
