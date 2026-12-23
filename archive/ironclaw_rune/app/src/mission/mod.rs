//! Mission control: every profile, its open projects and their tasks as one
//! lit garden (`Page::Mission`). Design: `~/.zlo-mission-control/ORRERY.md`.
//!
//! | File | Job |
//! |---|---|
//! | `model.rs` | the store: the last map, local changes, escalation |
//! | `sky.rs` | pure placement: which planet, moon and pebble stands where |
//! | `orrery/` | the 3D scene, its one camera and everything that moves |
//! | `stage.rs` | the page: the garden and the hands on it (scroll, drag, pinch) |
//! | `names.rs` | the names in the garden, and what a press on a body does |
//! | `nova.rs` | Nova's voice: which caption stands at the foot of the garden |
//! | `rest.rs`, `ask.rs`, `listen.rs`, `talk.rs` | the captions: at rest, asking, the writing line, the conversation |
//! | `round.rs`, `together.rs` | catching up: one way through everything that happened, many results of one profile as one stop |
//! | `phrase.rs` | setting Nova's words, and refusals in plain ones |
//! | `bar.rs` | what the person says, and to whom |
//! | `queue.rs` | what needs the person: decisions and their safety rules |
//! | `titlebar.rs`, `index.rs` | the titlebar's few quiet words, the keyboard's way round |
//! | `desk/` | the left column: activity, agents, browser, routines, computers |
//! | `pane.rs`, `optics.rs` | the glass on the right, the page's type and inks |
//! | `sheet.rs`, `ask.rs` | a thread's brief, and the question it holds |
//! | `ledger.rs` | settled history |
//! | `herald.rs` | system notifications: what came in, and answers on them |
//! | `keys.rs` | the sheet of keys (`?`) |
//! | `settling.rs` | a project leaving the garden: the toast, undo |
//! | `command.rs` | what the command menu lists and finds here |
//! | `live.rs` | the gateway: reads, the hint stream, every change, peers |
//! | `input.rs` | the deadlines (`poll`) and the keys |
//! | `words.rs` | how states, times and results are said |
//!
//! The map arrives through [`set_map`] and stream hints through
//! [`apply_hint`], both fed by `live`. The view reads the store and what is
//! open; the camera and the bodies write `Live` values and never rebuild it.

mod afar;
pub mod ahead;
mod ask;
mod asking;
pub mod bar;
mod changes;
pub mod chrome_scenes;
mod command;
pub mod demo;
pub mod dense;
pub mod desk;
mod drawer;
pub mod edit;
pub mod fixtures;
pub mod glaze;
pub mod held;
pub(crate) mod herald;
pub mod holding;
mod index;
mod input;
pub mod kept;
pub mod keys;
pub mod ledger;
mod listen;
pub mod live;
pub(crate) mod made;
pub mod model;
mod moves;
mod names;
pub mod nova;
pub mod nova_fixtures;
mod optics;
pub mod orrery;
mod pane;
mod phrase;
pub mod pictures;
pub mod queue;
pub mod reader;
mod rest;
mod round;
mod settling;
mod setup;
pub mod sheet;
pub mod sky;
mod stage;
mod tables;
pub mod talk;
#[cfg(test)]
mod tests;
mod titlebar;
mod together;
pub(crate) mod words;

#[cfg(test)]
mod chrome_tests;
#[cfg(test)]
mod nova_flow_tests;
#[cfg(test)]
mod sending_tests;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use rune::Tx;
use zlo_client::mission::{MissionHintEvent, MissionMap};

use crate::state::{Page, State};
use model::{NodeId, Store};
use orrery::Rig;
use sky::{Kept, Sky};

pub use command::{FILE, ago, command_entries, command_search, open_from_command};
pub use desk::{
    native_settles_at, native_wanted, shows_computers, toggle_activity, view as sidebar_view,
};
pub use input::{on_key, on_key_capture, poll};
pub use pane::toggle_history;
#[cfg(test)]
use settling::undo_settle;
use settling::{finish_settle, settle_due};
pub use settling::{settle, settle_all_read, undo};
use stage::go_to_attention;
pub use stage::{first_light, view};

/// Below this width a side panel covers the garden.
pub const NARROW_W: f32 = 860.;
/// Past this many profiles the titlebar offers the sections.
pub const SECTIONS_FROM: usize = 8;
/// How long a toast stays.
const TOAST_TIME: Duration = Duration::from_secs(8);

/// One passing line of Nova's: what just settled (with the way back), or what a
/// gateway refused.
#[derive(Clone, Debug, PartialEq)]
pub struct Toast {
    pub text: String,
    pub undo: bool,
    /// What was refused, to try again. Such a line stays until it is read.
    pub retry: Option<Box<live::Request>>,
    /// `None`: it stays (a refusal, or a fixture scene).
    pub until: Option<Instant>,
}

#[derive(Default)]
pub struct MissionState {
    pub store: Store,
    /// The sign-in just pressed: its page opens once its thread has the
    /// link.
    pub signing_in: Option<(String, Instant)>,
    /// The stopped thread another model is wanted for: its picker opens once
    /// the models are known ([`crate::chat::model_picker::ask`]).
    pub picking: Option<String>,
    /// The message that waited for its computer and is on its way now.
    pub held_going: Option<String>,
    /// The document being read, over whatever else the pane shows.
    pub reading: Option<reader::Reading>,
    /// The pictures agents made, read to be shown with their results.
    pub pictures: pictures::Pictures,
    /// Where everything belongs, and what is on its way there.
    pub sky: Sky,
    pub rig: Rig,
    /// The page's size, in points.
    pub size: [f32; 2],
    pub hand: stage::Hand,
    /// The planet the camera is at.
    pub focus: Option<String>,
    /// The open project or task.
    pub selected: Option<NodeId>,
    /// What the pointer is over, in the garden or in the sidebar.
    pub hover: Option<NodeId>,
    /// The index's keyboard cursor.
    pub cursor: Option<NodeId>,
    /// The attention item `Space` last went to: the one `Enter` answers.
    pub walked: Option<String>,
    pub bar: bar::BarState,
    pub queue: queue::QueueState,
    pub talk: talk::Talk,
    pub(crate) afar: afar::Afar,
    pub rest: rest::Rest,
    /// The person is catching up, and where they are in it.
    round: Option<round::Round>,
    /// The open sheet.
    pub sheet: Option<sheet::Sheet>,
    /// Where the pointer last was on the right panel, to tell a move of the
    /// person's from the panel changing under a resting one.
    pane_pointer: Option<(f32, f32)>,
    /// The thread this page last made the open chat ([`hosts_chat`]).
    hosted: Option<String>,
    /// What is being written in the sheet's field.
    pub reply: rune::TextEdit,
    pub ledger: Option<ledger::Ledger>,
    /// The left column.
    pub desk: desk::Desk,
    /// The open "Parked" or "+ n more" drawer.
    pub drawer: Option<NodeId>,
    /// The sheet of keys lies over the garden (`?`).
    pub keys: bool,
    pub toast: Option<Toast>,
    /// The dates taken off last, while they can be kept again.
    pub dropped: ahead::Dropped,
    /// The section the garden is narrowed to.
    pub section: Option<String>,
    /// Threads put back from the ledger with "Keep": kept once they land.
    pub keep_on_return: HashSet<String>,
    /// Projects brought back from the history in this window: a crowded
    /// planet shows them, however old.
    pub back: HashSet<String>,
    pub live: live::Live,
    /// What this computer says while the window is in the back.
    pub(crate) herald: herald::Herald,
    /// Settled work found for the command menu's search.
    pub found: Found,
    /// A fixed clock for fixture scenes, so renders never change.
    pub clock_ms: Option<i64>,
    /// A fixture that moves all the same (`mission-live`).
    pub demo_motion: bool,
    /// A map has been taken (the first one lands without entrances).
    loaded: bool,
    /// A project on its way into its planet, and when it leaves the map.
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
    /// The newest search something was taken from.
    taken: u64,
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

/// The room a side panel takes from the garden's right: none when there is
/// no panel, or when it covers the garden in a narrow window.
fn panel_room(s: &State) -> f32 {
    pane::room(s)
}

/// Whether the open chat is one this page opened: it shows it itself (in a
/// sheet, or as Nova's conversation) until the person goes to the chat page.
pub fn hosts_chat(s: &State) -> bool {
    s.page == Page::Mission
        && s.chat
            .as_ref()
            .is_some_and(|c| s.mission.hosted.as_ref() == Some(&c.thread_id))
}

/// The name of a profile.
pub(crate) fn profile_name(s: &State, profile_id: &str) -> Option<String> {
    let profiles = &s.mission.store.map.profiles;
    let found = profiles.iter().find(|p| p.profile_id == profile_id);
    found.map(|p| p.display_name.clone())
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

/// Narrow the garden to one section, or show it all.
pub fn show_section(s: &mut State, section: Option<String>) {
    s.mission.section = section;
    close_panels(s);
    s.mission.focus = None;
}

/// Place everything again and store any seat, slot or glaze just taken.
fn relayout(s: &mut State) {
    let sheet = s.mission.sheet.as_ref();
    let open = sheet
        .and_then(|x| s.mission.store.locate(x.thread.as_deref()?))
        .map(|(_, project)| project.project_id.clone());
    let sky = sky::place(
        &s.mission.store.map,
        &Kept {
            seats: &s.prefs.mission_seats,
            slots: &s.prefs.mission_slots,
            dials: &s.prefs.mission_dials,
            back: &s.mission.back,
            open: open.as_deref(),
        },
    );
    let mut seats = s.prefs.mission_seats.clone();
    seats.extend(sky.seats.iter().map(|(k, v)| (k.clone(), *v)));
    let mut dials = s.prefs.mission_dials.clone();
    dials.extend(sky.dials.iter().map(|(k, v)| (k.clone(), *v)));
    // A slot is kept while its project is on the map in any form.
    let mut slots = sky.slots.clone();
    for (id, slot) in &s.prefs.mission_slots {
        if s.mission.store.project(id).is_some() {
            slots.entry(id.clone()).or_insert(*slot);
        }
    }
    if seats != s.prefs.mission_seats
        || slots != s.prefs.mission_slots
        || dials != s.prefs.mission_dials
    {
        let store = move |p: &mut crate::design::prefs::Prefs| {
            p.mission_seats = seats;
            p.mission_slots = slots;
            p.mission_dials = dials;
        };
        if s.fixture {
            store(&mut s.prefs);
        } else {
            s.update_prefs(store);
        }
    }
    let m = &mut s.mission;
    let map = &m.store.map;
    m.rig.wear(&sky.planets, |p| {
        map.profiles.get(p.index).map_or((0., 0., 0), |x| {
            let (hue, much) = crate::workspace::profile_hue(&x.display_name);
            // The line under a name is set smaller than the name.
            let said: usize = words::under(p.tally, x)
                .iter()
                .map(|(w, _)| w.chars().count() + 3)
                .sum();
            (hue, much, said.saturating_sub(3) * 5 / 6)
        })
    });
    m.rig.tagged(all_nodes(&sky).into_iter());
    m.sky = sky;
}

fn all_nodes(sky: &Sky) -> Vec<NodeId> {
    let mut ids = Vec::new();
    for p in &sky.planets {
        ids.push(NodeId::Profile(p.profile_id.clone()));
        for m in &p.moons {
            ids.push(NodeId::Project(m.project_id.clone()));
            ids.extend(m.pebbles.iter().map(|t| NodeId::Task(t.thread_id.clone())));
        }
    }
    ids
}

/// What the open sheet is about, where the camera is at its planet.
fn open_on(m: &MissionState) -> Option<NodeId> {
    let thread = m.sheet.as_ref()?.thread.as_deref()?;
    let (profile, project) = m.store.locate(thread)?;
    (m.focus.as_ref() == Some(&profile.profile_id)).then(|| match m.store.task(thread) {
        Some(_) => NodeId::Task(thread.to_string()),
        None => NodeId::Project(project.project_id.clone()),
    })
}

/// Take a map from the backend (or a fixture). What entered, moved or left
/// travels there in the garden (`Rig::frame`); the first one just stands.
pub fn set_map(s: &mut State, map: MissionMap) {
    let asked = queue::spotlight(s);
    s.mission.store.replace(map);
    queue::arrived(s, asked);
    desk::went_on(s);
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
    if !std::mem::replace(&mut m.loaded, true) {
        m.rig.still();
    }
    // What was focused or open may be gone.
    if m.focus
        .as_ref()
        .is_some_and(|id| m.sky.planet(id).is_none())
    {
        m.focus = None;
        m.selected = None;
        m.drawer = None;
        sheet::close(s);
    }
    let m = &mut s.mission;
    let sky = &m.sky;
    m.hover.take_if(|id| !all_nodes(sky).contains(id));
    m.ledger.take_if(|l| {
        let whose = l.profile_id.as_ref();
        whose.is_some_and(|id| sky.planet(id).is_none())
    });
    if let Some(id) = &m.selected
        && !all_nodes(&m.sky).contains(id)
    {
        m.selected = None;
    }
    // Between two turns a project can be off the map for a moment: back on
    // it, the camera is with it again while its sheet is open.
    if m.selected.is_none()
        && let Some(id) = open_on(m)
        && all_nodes(&m.sky).contains(&id)
    {
        m.selected = Some(id);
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
    // Nor is an answer that did not get through still worth trying.
    m.toast.take_if(|t| {
        let again = t.retry.as_ref().and_then(|r| r.answers());
        again.is_some_and(|r| !open.contains(r))
    });
    let gone = m.queue.writing.clone();
    if let Some(gone) = gone.filter(|r| !open.contains(r.as_str()))
        && bar::let_go(s, &gone)
    {
        let words = "That was answered elsewhere. Your words are kept.";
        notice(s, words.into(), &mut Tx::default());
    }
    round::tidy(s, &mut Tx::default());
}

/// A project was just asked of `profile_id`: a planning moon stands in its
/// place until the gateway lists the real one.
pub fn began(s: &mut State, profile_id: &str, words: &str) {
    let now = s.mission.now_ms();
    let title: String = words
        .lines()
        .next()
        .unwrap_or(words)
        .chars()
        .take(80)
        .collect();
    s.mission.store.add_planning(profile_id, &title, now);
    relayout(s);
}

/// "3 days ago".
pub(crate) fn while_ago(at: i64, now: i64) -> String {
    words::while_ago(at, now)
}

/// Have Nova say one passing line: what is happening now.
pub(super) fn say(s: &mut State, text: String, tx: &mut Tx) {
    notice(s, text, tx);
}

/// Have Nova say what was refused, and offer to try it again.
pub(super) fn refused(s: &mut State, text: String, again: Option<live::Request>, tx: &mut Tx) {
    herald::undone(s, &text);
    notice(s, text, tx);
    if let (Some(again), Some(toast)) = (again, s.mission.toast.as_mut()) {
        toast.retry = Some(Box::new(again));
        toast.until = None;
    }
}

/// Have Nova say one line (a gateway's refusal).
pub fn notice(s: &mut State, text: String, tx: &mut Tx) {
    tx.animated();
    s.mission.toast = Some(Toast {
        text,
        undo: false,
        retry: None,
        until: (!s.fixture).then(|| Instant::now() + TOAST_TIME),
    });
    tx.wake_after(TOAST_TIME);
}

/// `thread_id` reported: a light goes from its planet to Nova.
pub(super) fn pulse_for(s: &mut State, thread_id: &str) {
    if !ambient(s) {
        return;
    }
    let from = s
        .mission
        .store
        .locate(thread_id)
        .map(|(profile, _)| profile.profile_id.clone());
    if let Some(profile_id) = from {
        s.mission.rig.report(&profile_id);
    }
}

/// Take a stream hint. Returns whether the map must be fetched again.
pub fn apply_hint(s: &mut State, hint: &MissionHintEvent) -> bool {
    let refetch = s.mission.store.apply_hint(hint);
    if let Some(verb) = &hint.live_verb {
        pulse_for(s, &verb.thread_id);
    }
    refetch
}

/// The page's size changed (or became known).
fn resized(s: &mut State, size: [f32; 2]) {
    if s.mission.size != size {
        s.mission.size = size;
        s.mission.rig.still();
    }
}

/// Show mission control.
pub fn open(s: &mut State) {
    s.page = Page::Mission;
    relayout(s);
    if s.fixture && !s.mission.demo_motion {
        s.mission.rig.still();
    } else {
        s.mission.rig.light_up();
    }
}

/// The app opens here: from the dark, Nova's lantern first.
pub fn open_at_launch(s: &mut State) {
    open(s);
    s.mission.rig.first_light();
}

/// The opening plays, with or without a gateway yet.
pub fn opening(s: &State) -> bool {
    s.page == Page::Mission && s.mission.rig.opening()
}

/// The View menu's "Mission Control": there and back to the classic view.
pub fn toggle(s: &mut State) {
    if s.page == Page::Mission {
        classic(s);
    } else {
        open(s);
    }
}

/// Back to the classic sidebar and chat. Nova's own thread, which this page
/// hosts, is no chat there. With nothing to go back to (the app started
/// here), the sidebar's first card is shown.
pub fn classic(s: &mut State) {
    sheet::leave_draft(s);
    if talk::chat(s).is_some() {
        s.chat = None;
    }
    if s.chat.is_some() {
        s.page = Page::Chat;
    } else if s.workspace.draft.is_some() {
        s.page = Page::Draft;
    } else {
        crate::workspace::open_first(s);
    }
}

/// The app leaves its computer: what was open here was a thread there.
pub fn computer_switched(s: &mut State) {
    sheet::close(s);
    talk::close(s);
    desk::computer_switched(s);
}

/// Back from a settings page that was opened from here: the garden is as it
/// was left.
pub fn back_from_settings(s: &mut State) {
    s.page = Page::Mission;
    relayout(s);
    s.mission.rig.still();
}

/// Stand the camera at a planet. One the section hides opens the garden
/// again: nobody is taken to where there is nothing to see.
fn stand_at(s: &mut State, profile_id: &str) {
    stage::hand_over(s);
    let hidden = s
        .mission
        .sky
        .planet(profile_id)
        .is_some_and(|p| !in_section(s, p.index));
    if hidden {
        s.mission.section = None;
    }
    s.mission.focus = Some(profile_id.to_string());
}

/// Go to a planet: the camera dives in and its moons come out.
pub fn focus_profile(s: &mut State, profile_id: &str) {
    if s.mission.sky.planet(profile_id).is_none() {
        return;
    }
    reader::close(s);
    sheet::close(s);
    round::dropped(s);
    stand_at(s, profile_id);
    s.mission.selected = None;
    s.mission.drawer = None;
    s.mission.hover = None;
    s.mission.rest.read = false;
    s.mission.bar.picked = None;
    // Another profile's ledger does not follow the camera.
    if s.mission.ledger.as_ref().is_some_and(|l| {
        let whose = l.profile_id.as_ref();
        whose.is_some_and(|id| id != profile_id)
    }) {
        s.mission.ledger = None;
    }
    s.mission.cursor = Some(NodeId::Profile(profile_id.to_string()));
}

/// Close the sheet, the ledger and any drawer. Nothing about a run changes.
pub fn close_panels(s: &mut State) {
    reader::close(s);
    sheet::close(s);
    s.mission.ledger = None;
    s.mission.drawer = None;
    s.mission.selected = None;
}

/// Back to all profiles.
pub fn overview(s: &mut State) {
    stage::hand_over(s);
    s.mission.round = None;
    close_panels(s);
    talk::close(s);
    let m = &mut s.mission;
    m.focus = None;
    m.hover = None;
    m.rest.read = false;
    m.talk.fold = None;
    m.rest.back = None;
}

/// One level out: a drawer, the ledger or the sheet closes, then the
/// profile lets go. `false` when there was nothing to back out of.
pub fn back(s: &mut State, tx: &mut Tx) -> bool {
    if nova::hush(s) {
        return true;
    }
    if reader::close(s) {
        round::resume(s, tx);
        return true;
    }
    if round::going(s) {
        // What was opened from it closes to it; then it ends.
        if s.mission.ledger.take().is_some() || sheet::close(s) {
            round::resume(s, tx);
            return true;
        }
        return round::end(s, tx);
    }
    if s.mission.drawer.take().is_some() {
        return true;
    }
    if sheet::close(s) || s.mission.ledger.take().is_some() || s.mission.selected.take().is_some() {
        stage::hand_over(s);
        return true;
    }
    if s.mission.focus.is_some() {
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

/// Press a project or task: the camera goes to its moon, its sheet opens
/// beside it, and the project counts as read. Reading is per project: nothing else in the profile is marked.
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
    let title = match s.mission.store.task(&thread) {
        Some(task) => task.title.clone(),
        None => s
            .mission
            .store
            .project(&project_id)
            .map(|p| p.title.clone())
            .unwrap_or_default(),
    };
    // Its sheet has a field of its own.
    bar::put_answer_away(s);
    stand_at(s, &profile_id);
    s.mission.selected = Some(id.clone());
    s.mission.cursor = Some(id.clone());
    s.mission.hover = None;
    s.mission.rest.read = false;
    sheet::open(s, &thread, title, tx);
    // Out of the fold of a crowded planet, for as long as it is open.
    if !all_nodes(&s.mission.sky).contains(id) {
        relayout(s);
    }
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
    let store = &s.mission.store;
    let env = match store.task(thread_id) {
        Some(task) => task.runs_on.clone(),
        None => store
            .locate(thread_id)
            .and_then(|(_, project)| project.runs_on.clone()),
    };
    // Settled work is on no map: where its history was read is where it is.
    let there = match env {
        Some(env) => Some((env.environment_id, env.label)),
        None => live::runs_on(s, thread_id).map(|key| {
            let label = live::label(s, &key).unwrap_or_default();
            (key, label)
        }),
    };
    if let Some((key, label)) = there {
        let opened =
            crate::remote::peers::open_linked_thread(s, &key, &label, thread_id.to_string());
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
/// address (the focused profile, else Nova). A draft in the bar stays there.
pub fn quick_send(s: &mut State, text: String) {
    let mut tx = Tx::default();
    let draft = s.mission.bar.input.text.clone();
    s.mission.bar.input.replace_text(text);
    bar::submit(s, &mut tx);
    s.mission.bar.input.replace_text(draft);
}
