//! Live tuning (`rune-knobs`): the app's motion constants as knobs, and the
//! panel that moves them while the app runs. ⌃⌥⌘K (Ctrl+Alt+Shift+K on
//! Linux) opens it, floating over the window; a group's header outlines the
//! part of the window it tunes, and Copy gives `name = value` lines to paste
//! back into the defaults here.
//!
//! Views read a knob through [`get`] (or the helpers in `design::motion`
//! built on it), which reads this view run's values from a thread-local
//! mirror [`sync`] fills, so the hundreds of call sites that used to name a
//! constant need no `&State`. Values that differ from the defaults are saved
//! in the preferences (`Prefs::tuning`), and a change bumps the palette
//! revision so memoized rows build again with it.

use std::cell::RefCell;
use std::collections::BTreeMap;

use rune::{El, KeyEvent, Tx};
use rune_knobs::{Group, Knob, Knobs, Style};

use crate::state::State;

// ---- Press and hover ----------------------------------------------------

pub const PRESS: Knob = Knob::new("Press scale", 0.90, 1.0, 0.97)
    .step(0.005)
    .about("How far a button shrinks while it is held (1 turns it off)");
pub const PRESS_CARD: Knob = Knob::new("Card press scale", 0.95, 1.0, 0.985)
    .step(0.005)
    .about("The same for rows and cards, which read as pressed at less travel");
pub const HOVER: Knob = Knob::new("Hover fade", 0.0, 0.4, 0.11)
    .step(0.01)
    .about("Seconds a hover wash takes to fade in and out");

// ---- Selection ----------------------------------------------------------

pub const SLIDE: Knob = Knob::new("Selection slide", 0.05, 0.6, 0.22)
    .step(0.01)
    .about("Seconds a toggled fill or sliding selection takes");
pub const PILL: Knob = Knob::new("Selection pill", 0.05, 0.6, 0.22)
    .step(0.01)
    .about("Seconds the selection pill takes between tabs or rows");
pub const PILL_BOUNCE: Knob = Knob::new("Selection pill bounce", 0.0, 0.5, 0.0)
    .step(0.02)
    .about("How much the pill overshoots as it lands");
pub const TAB_SLIDE: Knob = Knob::new("Segment knob", 0.05, 0.5, 0.14)
    .step(0.01)
    .about("Seconds a segmented control's knob takes to glide");
pub const ROW_RESORT: Knob = Knob::new("Row resort", 0.05, 0.8, 0.26)
    .step(0.01)
    .about("Seconds a resorted row takes to settle in its new place");
pub const ROLL: Knob = Knob::new("Rolling figure", 0.05, 0.8, 0.3)
    .step(0.01)
    .about("Seconds a count takes to roll to its new value");

// ---- Panels -------------------------------------------------------------

pub const DOCK: Knob = Knob::new("Composer dock", 0.1, 0.9, 0.34)
    .step(0.01)
    .about("Seconds the composer takes to fly to its dock on the first message");
pub const DOCK_BOUNCE: Knob = Knob::new("Composer dock bounce", 0.0, 0.5, 0.0)
    .step(0.02)
    .about("How much the composer overshoots as it docks");
pub const REVEAL: Knob = Knob::new("Sidebar slide", 0.08, 0.8, 0.24)
    .step(0.01)
    .about("Seconds the sidebar and the side panes take to open and close");
pub const REVEAL_BOUNCE: Knob = Knob::new("Sidebar slide bounce", 0.0, 0.5, 0.0)
    .step(0.02)
    .about("How much a pane overshoots as it opens");

// ---- Popovers -----------------------------------------------------------

pub const POP: Knob = Knob::new("Popover pop", 0.05, 0.6, 0.22)
    .step(0.01)
    .about("Seconds a menu, popover or card takes to pop in");
pub const POP_BOUNCE: Knob = Knob::new("Popover bounce", 0.0, 0.5, 0.06)
    .step(0.02)
    .about("How much a popover overshoots as it lands");
pub const POP_SCALE: Knob = Knob::new("Popover grow from", 0.7, 1.0, 0.97)
    .step(0.01)
    .about("The size a popover grows from (1 only fades)");
pub const BANNER: Knob = Knob::new("Banner reveal", 0.05, 0.8, 0.24)
    .step(0.01)
    .about("Seconds a banner, notice or error line takes to wipe open");

// ---- Surfaces -----------------------------------------------------------

pub const FROST_FILL: Knob = Knob::new("Frosted fill", 0.5, 1.0, 0.82)
    .step(0.01)
    .about("How solid a frosted menu's fill is (1 hides what is under it)");
pub const FROST_BLUR: Knob = Knob::new("Frosted blur", 0.0, 48.0, 22.0)
    .step(1.0)
    .about("How far a frosted menu blurs what is under it, in points");

/// The panel's groups. `region` is the key of the element a group tunes;
/// the window's root for the ones that reach everywhere.
pub const GROUPS: &[Group] = &[
    Group::new("Press and hover", "workspace", &[PRESS, PRESS_CARD, HOVER]).under("Motion"),
    Group::new(
        "Selection",
        "workspace",
        &[SLIDE, PILL, PILL_BOUNCE, TAB_SLIDE, ROW_RESORT, ROLL],
    )
    .under("Motion"),
    Group::new(
        "Panels",
        "workspace",
        &[DOCK, DOCK_BOUNCE, REVEAL, REVEAL_BOUNCE],
    )
    .under("Motion"),
    Group::new(
        "Popovers",
        "workspace",
        &[POP, POP_BOUNCE, POP_SCALE, BANNER],
    )
    .under("Motion"),
    Group::new("Frosted menus", "workspace", &[FROST_FILL, FROST_BLUR]),
];

thread_local! {
    /// This view run's changed values, as [`sync`] copied them.
    static LIVE: RefCell<BTreeMap<String, f32>> = const { RefCell::new(BTreeMap::new()) };
}

/// A knob's value in this view run: what the panel set, or its default.
pub fn get(k: &Knob) -> f32 {
    LIVE.with(|live| {
        let live = live.borrow();
        if live.is_empty() {
            return k.default;
        }
        live.get(k.name)
            .map_or(k.default, |v| v.clamp(k.min, k.max))
    })
}

/// Copy the state's knob values for this view run. Call it at the top of
/// every view run, before anything reads a knob.
pub fn sync(knobs: &Knobs) {
    LIVE.with(|live| {
        let mut live = live.borrow_mut();
        if *live != knobs.values {
            live.clone_from(&knobs.values);
        }
    });
}

/// The knobs as the preferences saved them.
pub fn restore(tuning: &BTreeMap<String, f32>) -> Knobs {
    let mut knobs = Knobs::default();
    knobs.values.clone_from(tuning);
    knobs.kept.clone_from(tuning);
    knobs
}

/// Save a value the panel changed and build memoized rows again with it.
/// True when something changed.
pub fn poll(s: &mut State) -> bool {
    if s.knobs.values == s.prefs.tuning {
        return false;
    }
    let values = s.knobs.values.clone();
    // Also bumps the palette revision, which every memoized view keys on.
    s.update_prefs(|p| p.tuning = values);
    true
}

/// The panel's shortcut and its keys while it is open.
pub fn key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    rune_knobs::key_groups(&mut s.knobs, GROUPS, ev, tx)
}

/// Open or close the panel (the command menu's "Tune motion").
pub fn toggle(s: &mut State, tx: &mut Tx) {
    s.knobs.toggle();
    tx.motion(s.knobs.slide());
}

/// The panel over the window; nothing while it is closed.
pub fn layer(s: &State) -> El {
    let style = if s.palette.light {
        Style::light()
    } else {
        Style::dark()
    };
    rune_knobs::layer(&s.knobs, GROUPS, style, |s: &mut State| &mut s.knobs)
}
