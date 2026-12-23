//! The desk: Mission Control's left column. Five places, picked by a quiet
//! row of glyphs, and a foot that is always there. Docked it is the window's
//! own left column; peeking it is a pane of glass over the garden.
//!
//! | File | Job |
//! |---|---|
//! | `tabs.rs`, `foot.rs` | picking a place; update, bell, usage, settings |
//! | `parts.rs` | the few pieces every place is made of |
//! | `going.rs`, `activity.rs` | what is going on everywhere, how to be reached |
//! | `lately.rs` | what came of the last things done |
//! | `crew.rs`, `agents.rs` | who is at work on which computer, and stopping one |
//! | `browser.rs` | an address, the page itself, the links of recent work |
//! | `routines.rs`, `timetable.rs` | the calendar: days ahead, what is scheduled and how it went |
//! | `computers.rs` | each computer in one glance |
//! | `bell.rs`, `limits.rs` | what the foot opens in the column |
//!
//! It reads every connected computer, never only the one in use. What it
//! asks for is asked when a place comes into view ([`poll`]), and nothing is
//! asked while it is out of sight.

mod activity;
mod agents;
mod bell;
mod browser;
mod computers;
mod crew;
mod foot;
mod going;
mod lately;
mod limits;
pub(super) mod parts;
pub mod routines;
pub mod scenes;
mod tabs;
pub mod timetable;
#[cfg(test)]
mod wire_tests;

use std::future::Future;
use std::time::Instant;

use rune::{El, Icon, Tx, col, el, row};
use rune_kit::Kit;
use zlo_client::mission::MissionPlace;
use zlo_client::{Client, ClientError};

use super::model::NodeId;
use super::stage::BAND;
use super::{live, optics};
use crate::icons;
use crate::state::{Conn, Page, State};

/// How far a peeking pane stands off the window's edges.
const OFF: f32 = 8.;

/// What the column can be on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Activity,
    Agents,
    Browser,
    Routines,
    Computers,
}

impl Place {
    pub const ALL: [Place; 5] = [
        Self::Activity,
        Self::Agents,
        Self::Browser,
        Self::Routines,
        Self::Computers,
    ];

    /// The one Nova asks for.
    pub fn named(place: MissionPlace) -> Option<Self> {
        Some(match place {
            MissionPlace::Activity => Self::Activity,
            MissionPlace::Agents => Self::Agents,
            MissionPlace::Browser => Self::Browser,
            MissionPlace::Routines => Self::Routines,
            MissionPlace::Computers => Self::Computers,
            MissionPlace::Unknown => return None,
        })
    }

    /// What prefs keep, and the end of its button's key.
    pub fn id(self) -> &'static str {
        match self {
            Self::Activity => "activity",
            Self::Agents => "agents",
            Self::Browser => "browser",
            Self::Routines => "routines",
            Self::Computers => "computers",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Activity => "Activity",
            Self::Agents => "Agents",
            Self::Browser => "Browser",
            Self::Routines => "Calendar",
            Self::Computers => "Computers",
        }
    }

    fn glyph(self) -> &'static Icon {
        match self {
            Self::Activity => &icons::ACTIVITY,
            Self::Agents => &icons::BOT,
            Self::Browser => &icons::GLOBE,
            Self::Routines => &icons::CALENDAR,
            Self::Computers => &icons::MONITOR,
        }
    }

    /// Where the column was left.
    pub fn of(s: &State) -> Self {
        let kept = s.prefs.mission_place.as_str();
        let found = Self::ALL.into_iter().find(|p| p.id() == kept);
        found.unwrap_or(Self::Activity)
    }
}

/// What the foot opens in place of the place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Over {
    Bell,
    Usage,
}

/// What the column has in view: read when it changes.
type Seen = (Place, Option<Over>, String);

#[derive(Default)]
pub struct Desk {
    pub over: Option<Over>,
    browser: browser::Browser,
    routines: routines::Routines,
    lately: lately::Lately,
    stops: agents::Stops,
    /// The computer whose address and version are shown.
    opened: Option<String>,
    seen: Option<Seen>,
    /// When the place in view came into view: a native page waits for the
    /// column to stand still.
    since: Option<Instant>,
    /// The unread count the open bell was last read at.
    unread: usize,
    /// The computers whose routines are known: the one in use, and how many
    /// are linked and there.
    fleet: Option<(String, usize)>,
    /// What was asked of which computer, in order.
    #[cfg(test)]
    pub asked: Vec<(String, String)>,
}

/// The column is on screen, docked or peeking.
pub(super) fn appears(s: &State) -> bool {
    let pane = &s.workspace.sidebar;
    s.page == Page::Mission && (pane.is_open() || pane.is_peeking())
}

/// Whether `place` is what the column shows now.
fn on(s: &State, place: Place) -> bool {
    appears(s) && s.mission.desk.over.is_none() && Place::of(s) == place
}

/// The computers' load is on screen, so it is worth reading.
pub fn shows_computers(s: &State) -> bool {
    on(s, Place::Computers)
}

pub use browser::{native_settles_at, native_wanted, open_page};

/// Keep a choice. A scene's are its own, never the person's file.
pub(super) fn keep(s: &mut State, edit: impl FnOnce(&mut crate::design::prefs::Prefs)) {
    if s.fixture {
        edit(&mut s.prefs);
    } else {
        s.update_prefs(edit);
    }
}

/// Turn the column to `place`, docked or peeking as it is.
fn pick(s: &mut State, place: Place, tx: &mut Tx) {
    tx.animated();
    s.mission.desk.over = None;
    if Place::of(s) != place {
        keep(s, |p| p.mission_place = place.id().into());
    }
}

/// Bring the column out on `place`.
pub fn show(s: &mut State, place: Place, tx: &mut Tx) {
    pick(s, place, tx);
    if !s.workspace.sidebar.is_open() {
        crate::workspace::toggle_sidebar(s, tx);
    }
}

/// The right panel's old key: what is going on comes out, or the column
/// that shows it goes.
pub fn toggle_activity(s: &mut State, tx: &mut Tx) {
    if s.workspace.sidebar.is_open() && on(s, Place::Activity) {
        crate::workspace::toggle_sidebar(s, tx);
    } else {
        show(s, Place::Activity, tx);
    }
}

/// The foot's bell or usage: opened in the column, or put away again.
fn toggle_over(s: &mut State, over: Over, tx: &mut Tx) {
    tx.animated();
    let open = &mut s.mission.desk.over;
    *open = (*open != Some(over)).then_some(over);
}

/// `Esc`: what the foot opened goes first.
pub(super) fn back(s: &mut State) -> bool {
    appears(s) && s.mission.desk.over.take().is_some()
}

/// The column's address line has the keys.
pub(super) fn typing(s: &State) -> bool {
    s.mission.desk.browser.input.focused && on(s, Place::Browser)
}

/// Hand the keys back to the garden.
pub(super) fn rest(s: &mut State) -> bool {
    std::mem::take(&mut s.mission.desk.browser.input.focused)
}

/// The app moved to another computer: what was asked of the last one never
/// answers.
pub(super) fn computer_switched(s: &mut State) {
    s.mission.desk.routines.forget_asks();
    s.mission.desk.stops = Default::default();
    s.mission.desk.seen = None;
}

/// Read what a place shows when it comes into view, and follow the page.
pub(super) fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let changed = browser::poll(s, tx);
    if s.fixture {
        return changed;
    }
    let ready = matches!(s.conn, Conn::Ready);
    if ready && s.page == Page::Mission {
        // A quiet garden says what runs next, whatever the column shows.
        let there = crate::remote::peers::list(s)
            .into_iter()
            .filter(|p| p.conn == crate::remote::peers::PeerConn::Ready)
            .count();
        let fleet = Some((s.onboarding.computer.key(), there));
        if s.mission.desk.fleet != fleet {
            s.mission.desk.fleet = fleet;
            routines::load(s);
        }
    }
    let seen: Option<Seen> = (ready && appears(s)).then(|| {
        let key = s.onboarding.computer.key();
        (Place::of(s), s.mission.desk.over, key)
    });
    if seen != s.mission.desk.seen {
        s.mission.desk.since = seen.is_some().then(Instant::now);
        s.mission.desk.seen = seen;
        load(s);
    } else if on_bell(s) && s.mission.desk.unread != s.workspace.unread {
        s.mission.desk.unread = s.workspace.unread;
        crate::pages::notifications::refresh(s);
    }
    changed
}

fn on_bell(s: &State) -> bool {
    appears(s) && s.mission.desk.over == Some(Over::Bell)
}

fn load(s: &mut State) {
    let Some((place, over, _)) = s.mission.desk.seen.clone() else {
        return;
    };
    match (over, place) {
        (Some(Over::Bell), _) => {
            s.mission.desk.unread = s.workspace.unread;
            crate::pages::notifications::refresh(s);
        }
        (Some(Over::Usage), _) => crate::pages::usage::refresh(s, false),
        (None, Place::Activity) => lately::load(s),
        (None, Place::Agents) => {
            crate::workspace::refresh_inbox(s);
            crate::remote::peers::refresh(s);
        }
        (None, Place::Browser) => browser::load(s),
        (None, Place::Routines) => routines::load(s),
        (None, Place::Computers) => crate::chat::side::computer::load(s),
    }
}

/// A minute went by with the column in view: times are said anew, and a
/// routine that was due has run.
pub(super) fn minute(s: &mut State) {
    if on(s, Place::Routines) && routines::due(s) {
        routines::load(s);
    }
}

/// The map was read: what was due has begun, and has a next time; what was
/// put away is told as that.
pub(super) fn went_on(s: &mut State) {
    if s.fixture {
        return;
    }
    if routines::due(s) {
        routines::load(s);
    }
    if on(s, Place::Activity) && lately::old(s) {
        lately::load(s);
    }
}

/// What runs by itself next, and when, in the week to come.
pub(super) fn coming(s: &State) -> Option<(String, String)> {
    let (name, next) = routines::next(s)?;
    let when = timetable::on_the_clock(next, s.mission.now_ms())?;
    Some((name, when))
}

/// Ask one computer: the one in use on the app's own connection, another on
/// its peer's.
fn ask<F, Fut, T>(
    s: &State,
    key: &str,
    f: F,
    done: impl FnOnce(&mut State, Result<T, ClientError>, &mut Tx) + Send + 'static,
) where
    F: FnOnce(Client) -> Fut,
    Fut: Future<Output = Result<T, ClientError>> + Send + 'static,
    T: Send + 'static,
{
    if s.onboarding.computer.key() == key {
        crate::jobs::run(s, "mission desk", f, done);
    } else {
        crate::remote::peers::run(s, key, "mission desk", f, done);
    }
}

/// Go to a thread on the computer `key`: where it is in the garden, else its
/// sheet over it, whichever computer holds it. Only one on a computer the
/// garden does not hear takes the person there.
fn visit(s: &mut State, key: &str, thread: &str, title: &str, tx: &mut Tx) {
    tx.animated();
    let store = &s.mission.store;
    if store.task(thread).is_some() {
        return crate::mission::open_node(s, &NodeId::Task(thread.into()), tx);
    }
    if store.locate(thread).is_some() {
        return crate::mission::open_node(s, &NodeId::Project(thread.into()), tx);
    }
    let on = (s.onboarding.computer.key() != key).then(|| key.to_string());
    if live::answering(s).contains(&on) {
        live::remember(s, &on, vec![thread.to_string()]);
        crate::mission::sheet::open(s, thread, title.to_string(), tx);
    } else {
        crate::remote::peers::focus_thread(s, key, thread.to_string());
    }
}

/// How wide the column is.
fn width(s: &State) -> f32 {
    let w = s.workspace.sidebar.width();
    if s.workspace.sidebar.is_open() {
        w
    } else {
        w - OFF
    }
}

/// The column for the window's `SplitView`: docked when open, peeking over
/// the garden from the window's left edge when folded.
pub fn view(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let docked = s.workspace.sidebar.is_open();
    let (key, body) = match (s.mission.desk.over, Place::of(s)) {
        (Some(Over::Bell), _) => ("bell", bell::view(s)),
        (Some(Over::Usage), _) => ("usage", limits::view(s, k)),
        (None, place) => (
            place.id(),
            match place {
                Place::Activity => activity::view(s),
                Place::Agents => agents::view(s),
                Place::Browser => browser::view(s),
                Place::Routines => routines::view(s),
                Place::Computers => computers::view(s),
            },
        ),
    };
    let surface = el().key("mc-desk-surface").inert();
    let surface = if docked {
        surface
            .pin(Some(0.), Some(-BAND), Some(0.), Some(0.))
            .fill(p.surface)
            .border_sides([0., 1., 0., 0.], p.border)
    } else {
        optics::glass(surface, p)
            .pin(Some(OFF), Some(OFF - BAND), Some(0.), Some(OFF))
            .radius(optics::PANEL_RADIUS)
    };
    let body = col()
        .key(format!("mc-desk-in-{key}"))
        .w_full()
        .grow(1.)
        .min_h(0.)
        .child(body)
        .transition(parts::arrive());
    let column = col()
        .w_full()
        .h_full()
        .min_h(0.)
        .pl(if docked { 0. } else { OFF })
        .pb(if docked { 0. } else { OFF })
        .child(tabs::view(s))
        .child(body)
        .child(foot::view(s));
    el().key("mc-desk")
        .w_full()
        .h_full()
        .role("group")
        .label("Desk")
        .child(surface)
        .child(column)
        // Past the window's buttons, the bare band moves the window.
        .child(
            row()
                .pin(Some(0.), Some(-BAND), Some(0.), None)
                .h(BAND)
                .window_drag(),
        )
}
