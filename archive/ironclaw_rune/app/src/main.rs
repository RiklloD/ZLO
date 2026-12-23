//! ZLO: a native Rune window onto the local IronClaw gateway.
//!
//! How the app is put together, its rules and the checks that need a real
//! window are in `../../README.md`.
//!
//! Opening the app starts this Mac's gateway and quitting (⌘Q) stops it
//! (`service.rs`), unless "Run IronClaw on this Mac" is off (`remote.rs`). Closing the window keeps the app and the gateway
//! running; clicking the Dock icon brings the window back. The app finds the
//! gateway and its token on its own; see
//! `zlo_client::Connection::discover`.

// Off macOS, the macOS-only features (voice, SnapShots, native previews,
// computer-use permissions) are compiled out, which leaves their shared
// state and helpers unused there; macOS builds keep the full check.
#![cfg_attr(not(target_os = "macos"), allow(dead_code, unreachable_code))]

mod agy_login;
mod alerts;
mod auto_login;
mod backdrop;
mod bench;
mod chat;
mod cli_install;
mod cli_link;
mod design;
mod drafts;
mod energy;
mod folder_access;
mod icons;
mod jobs;
mod login_item;
mod login_path;
mod logs;
mod menus;
mod mission;
mod native_view;
mod onboarding;
mod pages;
mod permissions;
mod persist;
mod plugins;
mod relaunch;
mod remote;
mod run_clock;
mod scenes;
mod schedule_words;
mod service;
mod snapshot;
mod state;
mod system;
mod terminal;
#[cfg(test)]
mod test_gateway;
mod titles;
mod voice;
mod window_frame;
mod window_state;
mod workspace;

use rune::{App, AppSpec, Chrome, Cx, El, KeyEvent, Tx};

use crate::state::State;

fn view(s: &State, cx: &mut Cx<State>) -> El {
    energy::hit(energy::C::ViewRun);
    // Appearance → UI font size scales every shared text style this build.
    design::styles::set_type_scale(&s.prefs);
    design::look::apply_motion(s, cx);
    design::tune::sync(&s.knobs);
    if let Some(preview) = design::gallery::preview(s, cx) {
        return preview;
    }
    let app = workspace::view(s, cx);
    window_frame::around(s, cx, app)
}

/// Hands the window's waker to the formula typesetter, so a formula that
/// finishes on its worker wakes [`poll`].
fn setup(s: &mut State, wake: rune::Waker) {
    s.math.set_waker(wake);
}

fn poll(s: &mut State, clock: f64, tx: &mut Tx) -> bool {
    use energy::{C, polled};
    energy::hit(C::PollCall);
    // The battery saver first: the pollers below read it, and resume in
    // this same poll when it lets go.
    let mut changed = polled(C::PollLook, design::look::poll(s, tx));
    // The launch intro steps from the frame clock while it plays.
    changed |= workspace::intro::poll(s, clock, tx);
    changed |= polled(C::PollWorkspace, workspace::poll(s, tx));
    changed |= polled(C::PollPeers, remote::peers::poll(s, tx));
    // The inbox push streams follow the connections (opens and closes only).
    remote::inbox_stream::sync(s);
    // Profile logos follow the listed revisions (fetches only; a decoded
    // logo wakes the window itself).
    workspace::profile_icons::sync(s);
    // Configuration sync starts the passes that are due (no timer).
    remote::config_sync::sync(s);
    // Agents on every connected computer are linked both ways (no timer).
    remote::agent_links::sync(s);
    // The quick composer's voice controls live in its own window.
    changed |= polled(C::PollQuick, workspace::quick::poll(s));
    // The chat counts its own sources (pacer, clock, copy check, computer).
    changed |= chat::poll(s, tx);
    // A thinking level let go on last frame is picked in its own commit.
    changed |= chat::model_picker::poll(s, tx);
    // A thread under a resting pointer warms; it never changes the view.
    chat::prewarm::poll(s, tx);
    // A closed dock's column stays drawn until its clip has slid shut.
    changed |= polled(C::PollSide, chat::side::poll(s, clock, tx));
    changed |= polled(C::PollVoice, voice::poll(s, tx));
    changed |= polled(C::PollSnapshot, snapshot::poll(s, tx));
    // Show, place and hide the native previews (QuickLook, WebKit).
    changed |= polled(C::PollNativeView, native_view::poll(s, tx));
    // The picture viewer's zoom glides, and its picture arriving.
    changed |= chat::viewer::poll(s, clock, tx);
    // A value moved in the tuning panel: saved, and rows build again.
    changed |= design::tune::poll(s);
    // A formula finished typesetting: rows that drew its source build again.
    changed |= s.math.changed();
    // Mission control: the garden's next frame, and its deadlines.
    changed |= mission::poll(s, clock, tx);
    // Bench scenes' feeds (`bench.rs`); nothing outside them.
    changed |= bench::poll(s, clock, tx);
    changed
}

/// Window focus: the battery saver (reduced motion while unfocused) first,
/// so the workspace's refreshes on refocus see it released, then the
/// workspace (refreshes, composer focus).
fn window_focus(s: &mut State, focused: bool, tx: &mut Tx) {
    design::look::on_focus(s, focused, tx);
    workspace::window_focus(s, focused, tx);
}

fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.is_command('q') && !ev.mods.shift {
        workspace::quit(s, tx);
        return true;
    }
    // The tuning panel's shortcut, and its own keys while it is open.
    if design::tune::key(s, ev, tx) {
        return true;
    }
    // Nothing under the launch intro's stage takes keys until it opens.
    if s.intro.covers() {
        return true;
    }
    if ev.key == rune::Key::Left && !ev.mods.cmd && chat::side::details_left_closes_menu(s) {
        return true;
    }
    workspace::on_key(s, ev, tx)
}

/// This install's single-instance name: the full app and ZLO Light run side
/// by side (bundle ids `com.numoh.desktop` and `.light`, as in `bundle.sh`).
fn instance_id() -> &'static str {
    if service::light_bundle() {
        "com.numoh.desktop.light"
    } else {
        "com.numoh.desktop"
    }
}

/// The id the window reports to a Linux desktop (Wayland `app_id`, X11
/// `WM_CLASS`): the name of the app-menu entry `install-linux.sh` writes
/// (`zlo.desktop`, `zlo-light.desktop`), so the dock and the window switcher
/// show ZLO's name and icon instead of an unknown app.
pub(crate) fn desktop_app_id(light: bool) -> &'static str {
    if light { "zlo-light" } else { "zlo" }
}

fn main() {
    rune::set_app_id(desktop_app_id(service::light_bundle()));
    // `zlo --apply-update …` is the restart-to-install supervisor
    // (`install_app.sh`): it runs instead of the app and exits here.
    #[cfg(target_os = "macos")]
    rune_update::macos::run_if_asked(|| None);
    // `--stage-warm` (bundle.sh, after a build) warms the new binary and
    // exits; under the supervisor this reports "main started" (Rune itself
    // reports the first frame).
    rune::handoff::Handoff::new().init();
    logs::init();
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "ZLO (Rune) started");
    // ZLO owns the local backend's lifetime: started at launch, stopped on
    // quit (`service.rs`). Headless scenes and scripts leave it be.
    let headless = rune::is_headless();
    system::warm_computer_name();
    // One process per install. macOS reopens the running app itself; Linux
    // starts a new process for every launch (the app menu, autostart), and a
    // second one would take the first's backend for a stale one and stop
    // it. A later launch hands over to the first (its window comes forward)
    // and ends here, before it starts anything.
    if !headless && !rune::single_instance(instance_id()) {
        return;
    }
    // The computers list decides whether this Mac runs a backend at all
    // (Settings → Computers); it is read before anything starts.
    let launch = (!headless).then(remote::Launch::read);
    if let Some(launch) = &launch {
        service::set_allowed(launch.runs_local_backend());
        // Folders granted one by one, opened before the backend starts so
        // both the app's early reads and the backend inherit them (`folder_access.rs`).
        folder_access::restore();
        service::start();
        service::stop_on_terminate();
        energy::start();
        // Keep `~/.zlo/bin/zlo` pointing at this bundle (`cli_link.rs`).
        cli_link::refresh_in_background();
    }
    let (size, maximized) = window_state::opening(headless);
    let spec = AppSpec::<State> {
        min_size: Some((720.0, 480.0)),
        fonts: design::FONTS,
        families: design::FAMILIES,
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        scenes: scenes::SCENES,
        ..AppSpec::new("ZLO", size, placeholder_init, view)
    };
    // Translucency is fixed when Rune creates the window, so the pref is
    // read here, at launch (`design::styles`). The same read seeds the
    // state: preferences come off disk once per launch.
    let prefs = design::prefs::Prefs::load();
    let translucent = !headless && cfg!(target_os = "macos") && prefs.translucent;
    if !headless {
        design::styles::set_window_translucent(translucent);
        design::paper::prewarm_background(&prefs);
    }
    // Content runs under a transparent titlebar; the sidebar keeps its top
    // strip free (`.window_drag()`) so the window still drags from it.
    let mut app = App::new(spec)
        // Keys a focused field would swallow before any handler sees them
        // (Backspace in the map bar's empty field).
        .on_key_capture(mission::on_key_capture)
        .chrome(Chrome {
            full_size_content: true,
            traffic_lights: Some((16.0, 17.0)),
            drag_regions: true,
        })
        .window_options(window_frame::options(translucent))
        .maximized(maximized)
        .keep_running()
        // On macOS, motion nobody steers (a reply streaming in, the list
        // following it) draws at most 60 frames a second once input has
        // rested 600 ms. New input lifts the cap, and motion that input
        // started keeps the full rate for up to 2 s, so scrolling and typing
        // keep 120 Hz. This caps the frames Rune draws, not the panel's
        // refresh rate.
        .ambient_fps(60.0)
        // When word fades are the only thing moving, they step on a 30 Hz
        // timer instead of the display link; alongside other motion they
        // draw at that motion's rate. 30 divides both 60 and 120 Hz panels,
        // so the steps don't judder.
        .reveal_fps(30.0)
        // ⌘ held alone shows the sidebar's ⌘N badges.
        .modifier_keys()
        .on_focus(window_focus)
        // Only where the system has no menus of its own (Linux).
        .on_popup_menu(menus::asked)
        // The energy meter's frame counts: one atomic add per frame.
        .on_frame_encoded(energy::frame)
        .on_close(workspace::on_close)
        .on_window(move |window| {
            window_state::created(window);
            backdrop::on_window(window, translucent);
            // Native previews sit beside the window's content view.
            native_view::on_window(window);
        })
        .on_reopen(|_, has_visible, _| has_visible);
    for item in workspace::menu_items() {
        app = app.menu_item(item);
    }
    let (app, quick) = workspace::quick::install(app);
    let handle = app.handle();
    let app = app.init(move || {
        let mut s = State::with_prefs(jobs::Rt::new(handle), prefs);
        // The launch intro plays once, here; reconnects never replay it.
        // Mission Control has an opening of its own.
        if !rune::is_headless() && !s.prefs.mission_home {
            s.intro = workspace::intro::Intro::launch();
        }
        if let Some(launch) = launch {
            s.remote.launched(launch);
        }
        workspace::quick::attach(&mut s, quick);
        design::look::start(&mut s);
        workspace::profile_icons::start(&mut s);
        chat::thumbs::start(&s);
        workspace::start(&mut s);
        // Mission control is the home screen unless the person turned that
        // off; a headless scene sets its own page.
        if s.prefs.mission_home && !rune::is_headless() {
            mission::open_at_launch(&mut s);
        }
        if !rune::is_headless() && !s.fixture {
            relaunch::watch(s.rt.handle.clone());
        }
        s
    });
    app.run();
    if !headless {
        service::stop();
        remote::tunnel::close();
    }
}

/// `AppSpec::init` wants a plain fn; the real state comes from `App::init`.
/// Headless scenes use this one, with no window behind its handle.
fn placeholder_init() -> State {
    unreachable!("ZLO's state is built by App::init")
}

#[cfg(test)]
mod tests {
    use super::desktop_app_id;

    /// The app id must name the entry the installer writes, or GNOME shows
    /// the window as an unknown app with a generic icon.
    #[test]
    fn desktop_app_id_names_the_installed_menu_entry() {
        let script = include_str!("../../install-linux.sh");
        assert!(script.contains("StartupWMClass=$entry\n"));
        assert!(script.contains("  entry=zlo-light\n"));
        assert!(script.contains("  entry=zlo\n"));
        assert_eq!(desktop_app_id(false), "zlo");
        assert_eq!(desktop_app_id(true), "zlo-light");
    }
}
