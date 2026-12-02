//! The push-to-talk key: hold a lone modifier (Right Option by default).
//!
//! A modifier on its own is not something `RegisterEventHotKey` can watch,
//! and an event tap needs Input Monitoring. Like the SnapShot trigger
//! (`snapshot/hotkey.rs`), a small thread asks the window server for key
//! state, which needs no permission, and sleeps between looks until
//! something wakes it ([`Reach`]):
//!
//! - With Accessibility granted (computer use asks for it), modifier changes
//!   anywhere reach an `NSEvent` global flags-changed monitor: the thread
//!   sleeps with no timer until a modifier moves.
//! - Without it, a local monitor (no permission) does the same while ZLO is
//!   the active app. In the back the thread rests with no timer until ZLO
//!   comes to the front, unless the person opted into a 10 Hz key-state
//!   poll there (`VoicePrefs::hotkey_poll_in_background`).
//!
//! While the key is down it polls 30 times a second either way: the hold is
//! timed and typing during it is a key press no flags-changed event reports.
//! The detector is the same in every mode.
//!
//! Holding is what counts. A quick tap does nothing, the take starts after
//! [`HOLD`], and any other key or modifier pressed during the hold (Option+E
//! typing é) cancels it, so the key keeps its normal job.

use std::time::{Duration, Instant};

/// How long the key must be held alone before the mic opens.
pub(crate) const HOLD: Duration = Duration::from_millis(180);

/// The modifier keys Settings offers, as saved names and labels.
pub(crate) const KEYS: [(&str, &str); 4] = [
    ("right_alt", "R ⌥"),
    ("right_cmd", "R ⌘"),
    ("right_ctrl", "R ⌃"),
    ("fn", "fn"),
];

/// One look at the keyboard.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sample {
    pub key_down: bool,
    /// Any other modifier is down.
    pub other_modifiers: bool,
    /// The system's running count of key presses (any key).
    pub key_presses: u32,
    pub at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PttEvent {
    Start,
    Stop,
    /// Part of a chord after all: drop what was recorded.
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Up,
    /// Down alone since `since`, `presses` key presses seen then.
    Pending {
        since: Instant,
        presses: u32,
    },
    Active {
        presses: u32,
    },
    /// A chord: wait for release and do nothing.
    Chord,
}

pub(crate) struct Detector {
    state: State,
}

impl Default for Detector {
    fn default() -> Self {
        Self { state: State::Up }
    }
}

impl Detector {
    /// Whether the key is down (poll faster).
    pub fn held(&self) -> bool {
        self.state != State::Up
    }

    pub fn update(&mut self, s: Sample) -> Option<PttEvent> {
        let (next, event) = match self.state {
            State::Up if s.key_down && !s.other_modifiers => (
                State::Pending {
                    since: s.at,
                    presses: s.key_presses,
                },
                None,
            ),
            State::Up if s.key_down => (State::Chord, None),
            State::Up => (State::Up, None),
            State::Pending { .. } if !s.key_down => (State::Up, None),
            State::Pending { presses, .. } if s.other_modifiers || s.key_presses != presses => {
                (State::Chord, None)
            }
            State::Pending { since, presses } if s.at.duration_since(since) >= HOLD => {
                (State::Active { presses }, Some(PttEvent::Start))
            }
            pending @ State::Pending { .. } => (pending, None),
            State::Active { .. } if !s.key_down => (State::Up, Some(PttEvent::Stop)),
            State::Active { presses } if s.other_modifiers || s.key_presses != presses => {
                (State::Chord, Some(PttEvent::Cancel))
            }
            active @ State::Active { .. } => (active, None),
            State::Chord if !s.key_down => (State::Up, None),
            State::Chord => (State::Chord, None),
        };
        self.state = next;
        event
    }
}

#[cfg(target_os = "macos")]
pub(crate) use mac::{ModifierWatch, Watcher, set_background_poll, set_foreground};

/// How a key watcher thread waits between looks at the keyboard, given what
/// can wake it. `None`: sleep until a modifier change (or a focus change)
/// wakes it; no timer at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct Reach {
    /// A global flags-changed monitor is installed (Accessibility granted):
    /// modifier changes in any app wake the thread.
    pub global: bool,
    /// A local flags-changed monitor is installed (no permission needed):
    /// modifier changes wake the thread while ZLO is the active app.
    pub local: bool,
    /// ZLO is the active app.
    pub foreground: bool,
    /// The person asked for the shortcut to work in other apps without
    /// Accessibility: a key-state poll then runs while ZLO is in the back.
    pub poll_in_background: bool,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl Reach {
    /// How long to wait before the next look. `held`: the key is down (a
    /// hold is timed, and typing during it is a key press no flags-changed
    /// event reports), so the thread polls fast until release. `idle_poll`:
    /// the cadence when a poll is the only way to see a press.
    pub(crate) fn wait(
        &self,
        held: bool,
        held_poll: Duration,
        idle_poll: Duration,
    ) -> Option<Duration> {
        if held {
            return Some(held_poll);
        }
        if self.global || (self.foreground && self.local) {
            // Every change that matters wakes the thread.
            return None;
        }
        if self.foreground || self.poll_in_background {
            return Some(idle_poll);
        }
        // In the back without a global monitor and not opted in: rest until
        // ZLO comes to the front (or the opt-in turns on).
        None
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, Weak};
    use std::time::{Duration, Instant};

    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};

    use futures::channel::mpsc::{UnboundedReceiver, unbounded};

    use super::{Detector, PttEvent, Reach, Sample};

    const POLL_IDLE: Duration = Duration::from_millis(100);
    const POLL_HELD: Duration = Duration::from_millis(33);
    /// NSEventMaskFlagsChanged.
    const FLAGS_CHANGED: u64 = 1 << 12;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }

    /// ZLO is the active app (`set_foreground`, from window focus).
    static FOREGROUND: AtomicBool = AtomicBool::new(true);
    /// Push-to-talk polls in other apps without Accessibility (opt-in).
    static BACKGROUND_POLL: AtomicBool = AtomicBool::new(false);
    /// Every live watcher's signal, woken when either flag above changes.
    static SIGNALS: Mutex<Vec<Weak<Signal>>> = Mutex::new(Vec::new());

    fn wake_all() {
        if let Ok(mut signals) = SIGNALS.lock() {
            signals.retain(|w| w.strong_count() > 0);
            for signal in signals.iter().filter_map(Weak::upgrade) {
                signal.notify();
            }
        }
    }

    /// The window became key or lost it: watchers that rest in the back
    /// wake (or settle) at once.
    pub(crate) fn set_foreground(active: bool) {
        if FOREGROUND.swap(active, Ordering::Relaxed) != active {
            wake_all();
        }
    }

    /// The push-to-talk background-poll opt-in changed.
    pub(crate) fn set_background_poll(on: bool) {
        if BACKGROUND_POLL.swap(on, Ordering::Relaxed) != on {
            wake_all();
        }
    }

    /// Set by the flags-changed monitors, taken by the watcher thread.
    #[derive(Default)]
    struct Signal {
        changed: Mutex<bool>,
        cv: Condvar,
    }

    impl Signal {
        fn notify(&self) {
            crate::energy::hit(crate::energy::C::PttWake);
            if let Ok(mut changed) = self.changed.lock() {
                *changed = true;
                self.cv.notify_one();
            }
        }

        /// Sleep until a modifier changes, or `timeout` (`None`: no timer).
        fn wait(&self, timeout: Option<Duration>) {
            let Ok(guard) = self.changed.lock() else {
                std::thread::sleep(timeout.unwrap_or(POLL_IDLE));
                return;
            };
            match timeout {
                Some(timeout) => {
                    if let Ok((mut changed, _)) =
                        self.cv.wait_timeout_while(guard, timeout, |c| !*c)
                    {
                        *changed = false;
                    }
                }
                None => {
                    if let Ok(mut changed) = self.cv.wait_while(guard, |c| !*c) {
                        *changed = false;
                    }
                }
            }
        }
    }

    /// The `NSEvent` flags-changed monitors; removed on drop. Installed and
    /// dropped on the main thread (the watchers live there).
    struct Monitors(Vec<*mut AnyObject>);

    impl Monitors {
        /// `global`: also watch other apps (needs Accessibility).
        fn install(signal: &Arc<Signal>, global: bool) -> Option<Self> {
            let cls = AnyClass::get(c"NSEvent")?;
            let mut monitors: Vec<*mut AnyObject> = Vec::with_capacity(2);
            let local = {
                let signal = signal.clone();
                block2::RcBlock::new(move |event: *mut AnyObject| -> *mut AnyObject {
                    signal.notify();
                    event
                })
            };
            // SAFETY: the block matches `NSEvent *(^)(NSEvent *)`; AppKit
            // copies it and keeps the monitor until `removeMonitor:`.
            monitors.push(unsafe {
                msg_send![cls, addLocalMonitorForEventsMatchingMask: FLAGS_CHANGED, handler: &*local]
            });
            if global {
                let handler = {
                    let signal = signal.clone();
                    block2::RcBlock::new(move |_event: *mut AnyObject| signal.notify())
                };
                // SAFETY: the block matches `void (^)(NSEvent *)`; as above.
                monitors.push(unsafe {
                    msg_send![cls, addGlobalMonitorForEventsMatchingMask: FLAGS_CHANGED, handler: &*handler]
                });
            }
            if monitors.iter().any(|m| m.is_null()) {
                drop(Self(monitors));
                return None;
            }
            Some(Self(monitors))
        }
    }

    impl Drop for Monitors {
        fn drop(&mut self) {
            let Some(cls) = AnyClass::get(c"NSEvent") else {
                return;
            };
            for monitor in self.0.drain(..).filter(|m| !m.is_null()) {
                // SAFETY: a monitor `add…Monitor…` returned, removed once.
                unsafe {
                    let _: () = msg_send![cls, removeMonitor: monitor];
                }
            }
        }
    }

    /// What wakes a key watcher thread: flags-changed monitors (global with
    /// Accessibility, local always) and focus changes. Built on the main
    /// thread; the thread keeps a [`Waiter`].
    pub(crate) struct ModifierWatch {
        signal: Arc<Signal>,
        global: bool,
        local: bool,
        _monitors: Option<Monitors>,
    }

    /// The thread's side of a [`ModifierWatch`].
    pub(crate) struct Waiter {
        signal: Arc<Signal>,
        global: bool,
        local: bool,
    }

    impl ModifierWatch {
        pub(crate) fn install() -> Self {
            let signal = Arc::new(Signal::default());
            // SAFETY: a constant-free C query.
            let trusted = unsafe { AXIsProcessTrusted() };
            let monitors = Monitors::install(&signal, trusted)
                .or_else(|| trusted.then(|| Monitors::install(&signal, false)).flatten());
            let local = monitors.is_some();
            let global = local && trusted && monitors.as_ref().is_some_and(|m| m.0.len() == 2);
            if let Ok(mut signals) = SIGNALS.lock() {
                signals.push(Arc::downgrade(&signal));
            }
            Self {
                signal,
                global,
                local,
                _monitors: monitors,
            }
        }

        pub(crate) fn waiter(&self) -> Waiter {
            Waiter {
                signal: self.signal.clone(),
                global: self.global,
                local: self.local,
            }
        }

        /// Wake the thread (to see a stop flag).
        pub(crate) fn wake(&self) {
            self.signal.notify();
        }
    }

    impl Waiter {
        /// What can wake the thread now. `poll_in_background`: whether this
        /// watcher polls in the back without a global monitor.
        pub(crate) fn reach(&self, poll_in_background: bool) -> Reach {
            Reach {
                global: self.global,
                local: self.local,
                foreground: FOREGROUND.load(Ordering::Relaxed),
                poll_in_background,
            }
        }

        pub(crate) fn wait(&self, timeout: Option<Duration>) {
            self.signal.wait(timeout);
        }
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceFlagsState(state: i32) -> u64;
        fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
        fn CGEventSourceCounterForEventType(state: i32, event: u32) -> u32;
    }

    /// kCGEventSourceStateHIDSystemState.
    const HID_STATE: i32 = 1;
    /// kCGEventKeyDown.
    const KEY_DOWN: u32 = 10;
    const SHIFT: u64 = 0x0002_0000;
    const CONTROL: u64 = 0x0004_0000;
    const ALTERNATE: u64 = 0x0008_0000;
    const COMMAND: u64 = 0x0010_0000;
    const FN: u64 = 0x0080_0000;
    /// NX_DEVICE*KEYMASK: which side of a modifier pair is down.
    const LEFT_ALT: u64 = 0x20;
    const LEFT_CMD: u64 = 0x08;
    const LEFT_CTRL: u64 = 0x01;

    /// (virtual key code, its own flag, its left twin's device bit).
    fn key(name: &str) -> (u16, u64, u64) {
        match name {
            "right_cmd" => (54, COMMAND, LEFT_CMD),
            "right_ctrl" => (62, CONTROL, LEFT_CTRL),
            "fn" => (63, FN, 0),
            _ => (61, ALTERNATE, LEFT_ALT),
        }
    }

    /// Live while the shortcut is on; dropping it stops the thread.
    pub(crate) struct Watcher {
        stop: Arc<AtomicBool>,
        watch: ModifierWatch,
    }

    impl Drop for Watcher {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            // Wake a resting thread so it sees the stop.
            self.watch.wake();
        }
    }

    impl Watcher {
        pub(crate) fn new(name: &str) -> Result<(Self, UnboundedReceiver<PttEvent>), String> {
            let (tx, rx) = unbounded();
            let stop = Arc::new(AtomicBool::new(false));
            let flag = stop.clone();
            let (code, own, twin) = key(name);
            let watch = ModifierWatch::install();
            let waiter = watch.waiter();
            tracing::debug!(
                global = watch.global,
                local = watch.local,
                "push-to-talk watcher"
            );
            std::thread::Builder::new()
                .name("voice-ptt".into())
                .spawn(move || {
                    let mut detector = Detector::default();
                    while !flag.load(Ordering::Relaxed) {
                        // SAFETY: plain state queries with constant arguments.
                        let sample = unsafe {
                            let flags = CGEventSourceFlagsState(HID_STATE);
                            let others = (SHIFT | CONTROL | ALTERNATE | COMMAND | FN) & !own;
                            Sample {
                                key_down: CGEventSourceKeyState(HID_STATE, code),
                                // Both Options down is a chord too.
                                other_modifiers: flags & others != 0
                                    || (twin != 0 && flags & twin != 0),
                                key_presses: CGEventSourceCounterForEventType(HID_STATE, KEY_DOWN),
                                at: Instant::now(),
                            }
                        };
                        if let Some(event) = detector.update(sample)
                            && tx.unbounded_send(event).is_err()
                        {
                            break;
                        }
                        let reach = waiter.reach(BACKGROUND_POLL.load(Ordering::Relaxed));
                        waiter.wait(reach.wait(detector.held(), POLL_HELD, POLL_IDLE));
                    }
                })
                .map_err(|e| format!("The push-to-talk watcher did not start ({e})."))?;
            Ok((Self { stop, watch }, rx))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Keys {
        d: Detector,
        t0: Instant,
        presses: u32,
    }

    impl Keys {
        fn new() -> Self {
            Self {
                d: Detector::default(),
                t0: Instant::now(),
                presses: 7,
            }
        }
        fn at(&mut self, ms: u64, down: bool, others: bool) -> Option<PttEvent> {
            self.d.update(Sample {
                key_down: down,
                other_modifiers: others,
                key_presses: self.presses,
                at: self.t0 + Duration::from_millis(ms),
            })
        }
    }

    #[test]
    fn hold_starts_and_release_stops() {
        let mut k = Keys::new();
        assert_eq!(k.at(0, true, false), None);
        assert!(k.d.held());
        assert_eq!(k.at(100, true, false), None);
        assert_eq!(k.at(200, true, false), Some(PttEvent::Start));
        assert_eq!(k.at(2000, true, false), None);
        assert_eq!(k.at(2030, false, false), Some(PttEvent::Stop));
        assert!(!k.d.held());
    }

    #[test]
    fn a_tap_does_nothing() {
        let mut k = Keys::new();
        k.at(0, true, false);
        assert_eq!(k.at(100, false, false), None);
        assert_eq!(k.at(300, false, false), None);
    }

    #[test]
    fn typing_during_the_hold_is_a_chord() {
        let mut k = Keys::new();
        k.at(0, true, false);
        k.presses += 1;
        assert_eq!(k.at(100, true, false), None);
        assert_eq!(k.at(500, true, false), None, "a chord never starts");
        assert_eq!(k.at(600, false, false), None);
    }

    #[test]
    fn typing_after_the_start_cancels() {
        let mut k = Keys::new();
        k.at(0, true, false);
        assert_eq!(k.at(200, true, false), Some(PttEvent::Start));
        k.presses += 1;
        assert_eq!(k.at(300, true, false), Some(PttEvent::Cancel));
        assert_eq!(k.at(400, false, false), None);
    }

    #[test]
    fn other_modifiers_make_a_chord() {
        let mut k = Keys::new();
        // Pressed together with Shift.
        assert_eq!(k.at(0, true, true), None);
        assert_eq!(k.at(300, true, false), None);
        k.at(400, false, false);
        // Shift added during an active take.
        k.at(500, true, false);
        assert_eq!(k.at(700, true, false), Some(PttEvent::Start));
        assert_eq!(k.at(800, true, true), Some(PttEvent::Cancel));
    }

    const HELD: Duration = Duration::from_millis(33);
    const IDLE: Duration = Duration::from_millis(100);

    fn reach(global: bool, local: bool, foreground: bool, poll_in_background: bool) -> Reach {
        Reach {
            global,
            local,
            foreground,
            poll_in_background,
        }
    }

    /// The regression: without Accessibility the watcher woke 10 times a
    /// second forever. In the back, not opted in, it now has no timer.
    #[test]
    fn without_accessibility_the_back_has_no_timer() {
        let r = reach(false, true, false, false);
        assert_eq!(r.wait(false, HELD, IDLE), None);
        // Held when the window went to the back: the release is still seen.
        assert_eq!(r.wait(true, HELD, IDLE), Some(HELD));
    }

    #[test]
    fn in_front_the_local_monitor_wakes_it() {
        assert_eq!(
            reach(false, true, true, false).wait(false, HELD, IDLE),
            None
        );
        // No monitor could be installed: a poll while in front.
        assert_eq!(
            reach(false, false, true, false).wait(false, HELD, IDLE),
            Some(IDLE)
        );
    }

    #[test]
    fn accessibility_makes_it_event_driven_everywhere() {
        for foreground in [true, false] {
            let r = reach(true, true, foreground, false);
            assert_eq!(r.wait(false, HELD, IDLE), None, "no safety timer");
            assert_eq!(r.wait(true, HELD, IDLE), Some(HELD));
        }
    }

    #[test]
    fn the_background_poll_is_an_opt_in() {
        assert_eq!(
            reach(false, true, false, true).wait(false, HELD, IDLE),
            Some(IDLE)
        );
    }
}
