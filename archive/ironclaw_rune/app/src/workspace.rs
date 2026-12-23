//! Window root (t3code's layout): connects to the gateway; the sidebar lists
//! threads, or the settings pages while one is open; the panel shows the
//! open chat, the new-thread screen or a settings page under a breadcrumb.
//!
//! Its state is [`WorkspaceState`] in `State::workspace`. Its
//! timers (unread badge, status bar, inbox follow-up, the Working tick, the
//! snooze wake) are deadlines in [`Timers`], run from [`poll`] with
//! `Tx::wake_after`, instead of spawned loops. The chat and the pages call
//! [`open_thread`], [`show`], [`thread_updated`], [`run_ended`] and
//! [`open_run_logs`] to tell the workspace what happened.
//!
//! Files: `shell.rs` draws the window, `keys.rs` holds shortcuts and the
//! native menu, `status.rs` the bottom bar, `inbox*` the sidebar list,
//! `command.rs` ⌘K, `context.rs` the context meter, `draft.rs` the
//! new-thread screen, `message_search.rs` past-chat search and `quick.rs`
//! the ⇧⌘Space composer.

use std::time::{Duration, Instant};

use rune::{Cx, El, KeyEvent, Tx};
use zlo_client::inbox::InboxAction;
use zlo_client::usage::ThreadTelemetry;

use crate::alerts::Alerts;
use crate::jobs;
use crate::state::{Conn, Page, State};

mod command;
mod context;
mod draft;
pub mod fixtures;
pub(crate) mod inbox;
pub mod intro;
pub(crate) mod keys;
mod message_search;
#[cfg(test)]
mod motion_tests;
pub mod profile_icons;
pub mod quick;
pub mod settings_nav;
pub(crate) mod shell;
mod sidebar_pane;
mod status;
pub(crate) mod thread_drag;
mod triage;
pub(crate) mod ui;

// Voice and SnapShot call these.
pub(crate) use draft::send_to as send_draft_to;
pub use draft::{
    composer_edit, send as send_draft, stage_snapshot, start_in_profile, voice_composer,
};
#[cfg(test)]
pub use inbox::RowId;
pub use inbox::title_of as row_title;
pub(crate) use inbox::view::{profile_badge, profile_hue};
pub use inbox::{ProfileChange, profiles_changed};
pub use keys::{menu_items, on_close, quit};

/// The inbox has no live stream, so the badge polls. One tiny request.
const UNREAD_POLL: Duration = Duration::from_secs(15);
/// The unread poll while the window is in the back or idle: it still posts
/// system notifications then (the inbox stream is closed), just less often.
const UNREAD_POLL_RESTING: Duration = Duration::from_secs(30);
/// Enough to catch every new item between two polls.
const ALERT_PAGE: u32 = 20;
/// Retry schedule while the gateway is unreachable (seconds, last repeats).
/// It is a local listener, so a refused connect is free to repeat.
const CONNECT_RETRY: [u64; 5] = [1, 2, 5, 10, 30];
/// The app starts the gateway itself, so for this long after launch a
/// refused connect means "still booting": keep the loading screen and poll
/// fast instead of showing an error.
const STARTUP_GRACE: Duration = Duration::from_secs(25);
const STARTUP_POLL: Duration = Duration::from_millis(150);
/// Status bar refresh while the window is in use. Telemetry also refreshes
/// right after each run; usage windows are cached for a minute upstream.
const STATUS_POLL: Duration = Duration::from_secs(10);
/// How often terminal sessions are rescanned after the launch import.
const SESSION_RESCAN: Duration = Duration::from_secs(15 * 60);
/// The first look for updates after connecting.
const UPDATES_FIRST_POLL: Duration = Duration::from_secs(8);

/// Deadlines `poll` runs; `None` is off.
#[derive(Default)]
pub struct Timers {
    pub unread: Option<Instant>,
    pub status: Option<Instant>,
    /// The inbox follow-up while a row works (`inbox::POLL`).
    pub inbox: Option<Instant>,
    /// Repaints the Working timers once a second.
    pub tick: Option<Instant>,
    /// A snooze or usage limit that ends.
    pub wake: Option<Instant>,
    pub session_import: Option<Instant>,
    /// The background read of every computer's update status.
    pub updates: Option<Instant>,
    /// Earliest wake already requested from Rune via `tx.wake_after`, avoiding
    /// redundant timer re-arms on every frame.
    pub wake_asked: Option<Instant>,
}

pub struct WorkspaceState {
    /// The composers' shared-element flight id generation
    /// (`chat::composer::dock_matched`): bumped when one docked composer
    /// replaces another, so a thread switch never flies the composer onto
    /// itself; the new-thread composer and the dock keep one id and fly.
    pub dock_flight: u64,
    pub connect_attempt: usize,
    /// Bumped per connect: a stale connect answer or retry timer is dropped.
    pub connect_gen: jobs::Generation,
    pub inbox: inbox::Inbox,
    /// Profile folders' logos, per computer (`profile_icons`).
    pub profile_icons: profile_icons::ProfileIcons,
    /// Unread inbox notifications on the focused computer.
    pub focused_unread: usize,
    /// Total unread inbox notifications (focused + ready peers), for the
    /// Notifications badge. The notifications page writes the focused count
    /// through [`set_unread`].
    pub unread: usize,
    pub alerts: Alerts,
    pub titles: crate::titles::Titles,
    /// The right pane's Agents tab: the delegation family's tasks and the
    /// trail of agents opened from it. Kept across thread switches.
    pub agents: crate::chat::side::agents::AgentsNav,
    /// The Agents tab's "Everywhere" view: the station opened by hand.
    pub machines: crate::chat::side::machines::MachinesNav,
    /// The right pane's Computer tab: each computer's load readings.
    pub computer: crate::chat::side::computer::ComputerNav,
    pub run_clock: crate::run_clock::RunClock,
    pub drafts: crate::drafts::Store,
    /// The new-thread screen, kept while its draft lives.
    pub draft: Option<draft::DraftState>,
    /// Bumped per new draft, so a late attach never lands in a newer one.
    pub draft_opens: jobs::Generation,
    /// The new-thread draft's triage state while it is a triage draft;
    /// kept across a switch to another computer (`triage::carry`).
    pub(crate) triage: Option<triage::TriageDraft>,
    /// An unsent new-thread draft carried across a computer focus switch
    /// ("Runs on" picker or "New threads start on" preference).
    pub(crate) carried_draft: Option<draft::runs_on::CarriedDraft>,
    /// Whether the "New threads start on" select menu on Settings → Computers
    /// is open.
    pub default_computer_menu: bool,
    /// The settings were opened from Mission Control: Back goes there.
    pub from_mission: bool,
    /// The settings sidebar's search (`settings_nav::search`).
    pub settings_search: rune::TextEdit,
    /// The ⌘K menu while open.
    pub command: Option<command::CommandMenu>,
    pub command_opens: u64,
    /// The thread last started from the new-thread screen and its profile,
    /// so "the current profile" knows it before the inbox lists the thread.
    pub started: Option<(String, String)>,
    /// Message-text search shared by ⌘K and the inbox field.
    pub message_search: message_search::MessageSearch,
    pub quick: quick::Quick,
    /// The open thread's telemetry for the status bar (`None` until known,
    /// or when the gateway lacks the route).
    pub telemetry: Option<ThreadTelemetry>,
    /// The context meter's popover, report and banner state.
    pub context: context::ContextMeter,
    /// The sidebar pane: its width and whether it shows (the frame's
    /// `SplitView` drags and peeks it). Prefs mirror it (`persist_sidebar`).
    pub sidebar: rune_kit::shell::PaneState,
    /// A sidebar thread being dragged onto a chat or the draft.
    pub thread_drag: thread_drag::ThreadDrag,
    /// The window is the key window.
    pub window_active: bool,
    /// A text field held the caret when the window was last in front
    /// (noted by the view, `shell::note_field_focus`), so coming back
    /// leaves focus there instead of moving it to the composer.
    pub field_focused: std::cell::Cell<bool>,
    /// The sidebar was just toggled; the view that commits the slide
    /// queues its follow-ups (`settle_sidebar_slide`).
    pub sidebar_slid: std::cell::Cell<bool>,
    /// The window has drawn once (`shell::view`): later system appearance
    /// flips morph instead of landing.
    pub(crate) painted: std::cell::Cell<bool>,
    /// The thread whose delete is being confirmed.
    pub confirm_delete: Option<inbox::RowId>,
    /// The footer's update dialog is open, for these computers (the ones
    /// with an update waiting when it opened): only they are ever listed or
    /// updated from it.
    pub confirm_update: Option<Vec<String>>,
    /// The update button's "What's changed" card.
    pub update_preview: shell::update_button::UpdatePreview,
    pub timers: Timers,
    /// A scene shows the quick composer's card over the shell.
    pub quick_fixture: bool,
    /// Session import ran its launch pass.
    session_import_launched: bool,
}

impl Default for WorkspaceState {
    fn default() -> Self {
        Self {
            dock_flight: 0,
            connect_attempt: 0,
            connect_gen: Default::default(),
            inbox: inbox::Inbox::new(),
            profile_icons: profile_icons::ProfileIcons::default(),
            focused_unread: 0,
            unread: 0,
            alerts: Alerts::default(),
            titles: Default::default(),
            agents: Default::default(),
            machines: Default::default(),
            computer: Default::default(),
            run_clock: Default::default(),
            drafts: Default::default(),
            draft: None,
            draft_opens: Default::default(),
            triage: None,
            carried_draft: None,
            default_computer_menu: false,
            settings_search: rune::TextEdit::default(),
            from_mission: false,
            command: None,
            command_opens: 0,
            started: None,
            message_search: Default::default(),
            quick: Default::default(),
            telemetry: None,
            context: Default::default(),
            sidebar: rune_kit::shell::PaneState::new(crate::design::SIDEBAR_WIDTH),
            thread_drag: Default::default(),
            window_active: true,
            field_focused: Default::default(),
            sidebar_slid: Default::default(),
            painted: Default::default(),
            confirm_delete: None,
            confirm_update: None,
            update_preview: Default::default(),
            timers: Timers::default(),
            quick_fixture: false,
            session_import_launched: false,
        }
    }
}

impl WorkspaceState {
    /// A scene's unsent new-thread draft, in memory only.
    pub fn drafts_fixture(&mut self, text: &str, profile: Option<&str>) {
        let mut draft = crate::drafts::Draft::text(text);
        draft.profile = profile.map(str::to_string);
        self.drafts.insert_fixture(crate::drafts::NEW_THREAD, draft);
    }
}

/// Called once from `App::init`, before the first frame.
pub fn start(s: &mut State) {
    // Headless runs (scenes, scripts, traces) never touch the user's world:
    // no gateway connection (a scripted click on a fixture would otherwise
    // send real requests, e.g. create inbox rows for fixture threads), no
    // hotkeys, voice monitor, notifications or saved drafts. Scenes set the
    // state they render themselves.
    if rune::is_headless() {
        return;
    }
    crate::drafts::load(s);
    crate::alerts::install(s.rt.handle.clone());
    crate::snapshot::start(s);
    crate::voice::start(s);
    // A `gateway.json` computer not in use is moved into the computers
    // list on the side.
    crate::remote::connect::migrate_in_background(s);
    connect(s);
}

/// The open thread's id, if any.
pub fn active_id(s: &State) -> Option<&str> {
    s.chat.as_ref().map(|c| c.thread_id.as_str())
}

/// Whether the bottom status bar shows. Toggled app-wide with ⇧⌘S.
pub fn toggle_status_bar(s: &mut State) {
    s.update_prefs(|p| p.status_bar_hidden = !p.status_bar_hidden);
}

/// Flip between the light and dark theme without opening Settings (⇧⌘Y).
/// The palette and the wallpaper's repaint are asked in one handler, so the
/// colours glide while the picture repaints for the new side.
pub fn toggle_scheme(s: &mut State, tx: &mut Tx) {
    crate::design::motion::color_morph(tx);
    let dark = crate::design::scheme_is_dark(&s.prefs, s.system_dark);
    s.update_prefs(|p| p.scheme = if dark { "light" } else { "dark" }.into());
    crate::design::look::reload(s);
}

use sidebar_pane::persist_sidebar;
pub use sidebar_pane::{set_sidebar_open, sidebar_pane};

/// Fold the sidebar away or bring it back. One spring owns the motion:
/// the sidebar, the panel, the transcript and the composer all move on it.
///
/// The transcript rewraps at its new width at once. Its rows would hold
/// their old heights for a moment and then ease to the new ones well after
/// the slide; instead the next commit lands them (an instant commit leaves
/// the running slide alone), and the one after has rows pinned to the end
/// ride the viewport's bottom edge as the composer rewraps (`follow_edge`),
/// so nothing moves vertically once the slide is over.
///
/// Those follow-ups wait for the frame that starts the slide
/// ([`settle_sidebar_slide`]). ⌘B reaches here as a menu item, which Rune
/// runs as a queued update; updates merge into the next frame's commit,
/// so follow-ups queued from here could land in the slide's own commit
/// and their `instant()` would cancel it.
pub fn toggle_sidebar(s: &mut State, tx: &mut rune::Tx) {
    tx.motion(crate::design::panels::reveal());
    tx.follow_edge();
    s.workspace.sidebar.toggle();
    persist_sidebar(s);
    s.workspace.sidebar_slid.set(true);
}

/// From the view that commits a sidebar slide: queue its follow-ups
/// ([`toggle_sidebar`]), now that the slide itself is committed.
pub(crate) fn settle_sidebar_slide(s: &State) {
    if !s.workspace.sidebar_slid.replace(false) {
        return;
    }
    s.rt.handle.update(|s, tx| {
        tx.instant();
        s.rt.handle.update(|_, tx| {
            tx.motion(crate::design::panels::reveal());
            tx.follow_edge();
        });
    });
}

mod connection;
mod polling;

use connection::connect;
#[cfg(test)]
pub(crate) use connection::triage_test;
pub(crate) use connection::{
    Landing, carry_triage, catch_up, connect_failed, connected, triage_in_terminal,
};
pub use connection::{
    cli_found, prompt_sent, reconnect, refresh_inbox, release_session_import, retry_connect,
    send_failed,
};
#[cfg(test)]
use connection::{friendly_unreachable, terminal_failed_note, triage_command};
pub(crate) use polling::post_notice;
pub use polling::{alert_clicked, alert_pressed, poll, refresh_unread};
pub(crate) use polling::{
    multiple_computers_connected, peer_notifications_landed, reset_for_switch, sync_unread,
};

/// Open a thread in the main column. Other areas call this.
pub fn open_thread(s: &mut State, thread_id: String) {
    // A newer navigation: a thread click still waiting on a switch no
    // longer decides what opens when that switch lands.
    s.remote.pending_thread = None;
    s.remote.keep_settings_on = None;
    // A docked composer is in the tree (shown, or kept under a settings page).
    let docked = s.chat.is_some() && s.page != Page::Draft;
    s.page = Page::Chat;
    s.workspace.context.close();
    inbox::visit(s, &thread_id);
    if active_id(s) == Some(thread_id.as_str()) {
        crate::chat::focus_composer(s);
        return;
    }
    // One docked composer replaces another: a new flight id, so neither is
    // matched to the other.
    if docked {
        s.workspace.dock_flight += 1;
    }
    // Replacing the chat drops the old one, which closes its stream and
    // frees one of the gateway's per-user stream slots.
    crate::chat::open(s, thread_id);
    s.workspace.telemetry = None;
    status::refresh_telemetry(s);
}

/// Open the sidebar's top card, or a fresh draft when there is none.
pub fn open_first(s: &mut State) {
    match inbox::first_open(s) {
        Some(next) => open_thread(s, next),
        None => draft::open(s),
    }
}

/// Open `thread_id` scrolled to `message_id` (a message-search hit).
pub fn open_thread_at(s: &mut State, thread_id: String, message_id: String) {
    open_thread(s, thread_id.clone());
    if active_id(s) == Some(thread_id.as_str()) {
        // The chat scrolls to it once its timeline holds it.
        s.rt.handle
            .update(move |s, tx| crate::chat::reveal_message(s, message_id, tx));
    }
}

/// Re-read the open thread's telemetry now (the status bar polls it; the
/// thread details card's context row asks when it opens).
pub fn refresh_telemetry(s: &mut State) {
    status::refresh_telemetry(s);
}

/// 51200 -> "51.2k", as the status bar shows token counts.
pub fn short_tokens(n: u64) -> String {
    status::tokens(n)
}

/// Show a page in the main column, loading it on first visit and refreshing
/// it after. Other areas call this.
pub fn show(s: &mut State, page: Page) {
    if s.rt.backend.is_none() && !s.fixture {
        return;
    }
    if page == Page::Draft {
        draft::open(s);
        return;
    }
    if page == Page::Chat {
        back_to_threads(s);
        return;
    }
    if crate::pages::profiles::asks_before(s, Some(page)) {
        return;
    }
    if page == Page::Providers {
        // The orchestrator catalog (CLI agents) is read through any thread.
        let catalog = s
            .workspace
            .inbox
            .list
            .rows
            .first()
            .map(|r| r.thread_id.clone());
        crate::pages::providers::set_catalog_thread(s, catalog);
    }
    // Settings open on the whole list, never an old search, however they
    // were left (Back, Esc, ⌘K, a sidebar thread).
    if !in_settings(s) {
        s.workspace.settings_search = rune::TextEdit::default();
        s.workspace.from_mission = s.page == Page::Mission;
    }
    s.page = page;
    crate::pages::opened(s, page);
}

/// Leave settings for where the person came from: Mission Control, else the
/// open thread, or the new-thread screen.
pub fn back_to_threads(s: &mut State) {
    if crate::pages::profiles::asks_before(s, None) {
        return;
    }
    if in_settings(s) && std::mem::take(&mut s.workspace.from_mission) {
        crate::mission::back_from_settings(s);
        return;
    }
    match active_id(s).map(str::to_string) {
        Some(id) => open_thread(s, id),
        None => draft::open(s),
    }
}

pub fn in_settings(s: &State) -> bool {
    !matches!(s.page, Page::Chat | Page::Draft | Page::Mission)
}

/// Esc closes what the user last opened: a model picker, else
/// the settings pages. The command menu handles its own Esc.
fn dismiss(s: &mut State) -> bool {
    if s.workspace.command.is_some() {
        return false;
    }
    // Closing a chat's picker hands the keys back to that chat's composer.
    if crate::chat::model_picker::close_open(s) || inbox::picker::close(s) {
        return true;
    }
    if crate::chat::viewer::close(s) || crate::chat::find::close(s) {
        return true;
    }
    if let Some(d) = s.workspace.draft.as_mut()
        && d.runs_on_open
    {
        d.runs_on_open = false;
        return true;
    }
    if s.workspace.default_computer_menu {
        s.workspace.default_computer_menu = false;
        return true;
    }
    if s.remote.config_sync.main.menu {
        s.remote.config_sync.main.menu = false;
        return true;
    }
    if in_settings(s) {
        // A search in the settings sidebar clears before settings close.
        if !s.workspace.settings_search.text.is_empty() {
            s.workspace.settings_search = rune::TextEdit::default();
            return true;
        }
        if crate::pages::profiles::stay(s) {
            return true;
        }
        back_to_threads(s);
        return true;
    }
    // The panel over the thread list closes; what it filters by stays.
    if s.workspace.inbox.filters_open && s.page != crate::state::Page::Mission {
        s.workspace.inbox.filters_open = false;
        return true;
    }
    false
}

pub use settings_nav::{page_label, settings_pages};

/// The gateway's web UI in the browser.
pub fn open_in_browser(s: &State, tx: &mut Tx) {
    if let Some(backend) = &s.rt.backend {
        let url = backend.client().connection().base_url.clone();
        if let Err(e) = tx.open_url(&url) {
            tracing::warn!(error = %e, "could not open the web UI");
        }
    }
}

/// Delete a thread; it leaves the list only after the gateway confirmed.
/// Its worktree goes first when it holds no work (a worktree with changes
/// or commits stays, and the git bar of another thread never sees it).
pub fn delete_thread(s: &mut State, thread_id: String) {
    let id = thread_id.clone();
    jobs::run(
        s,
        "delete thread",
        move |c| async move {
            // Best effort: an older gateway, or a worktree that holds work,
            // never blocks the delete.
            if let Err(e) = c.clean_thread_worktree(&id).await {
                tracing::debug!(error = %e, "worktree not cleaned before delete");
            }
            c.delete_thread(&id).await
        },
        move |s, result, tx| {
            // Remove only after the gateway confirmed the delete.
            if result.is_err() {
                return;
            }
            // The person asked for it: the row fades and the rows under it
            // close the gap on `ROW_RESORT`, and a fallback thread opens with
            // the usual motion (a reply is a queued update, instant otherwise).
            tx.animated();
            s.workspace
                .inbox
                .list
                .rows
                .retain(|t| t.thread_id != thread_id);
            if active_id(s) == Some(thread_id.as_str()) {
                s.chat = None;
                open_first(s);
            }
        },
    );
}

// ── what the chat reports ──────────────────────────────────────────────

/// The open chat changed its thread: the list and
/// the badge catch up.
pub fn thread_updated(s: &mut State) {
    inbox::refresh(s);
    refresh_unread(s);
    crate::remote::peers::refresh(s);
}

/// A run of `thread_id` ended; the chat calls this.
pub fn run_ended(s: &mut State, thread_id: String, failed: bool) {
    status::refresh_telemetry(s);
    crate::run_clock::end(s, &thread_id);
    inbox::forget_sent(s, &thread_id);
    if !failed {
        inbox::poll_for_title(s);
    }
    // Watched live: the result is seen, so no Done badge.
    if s.workspace.window_active && s.page == Page::Chat {
        inbox::mark_quietly(s, thread_id.clone(), InboxAction::Visit);
    } else {
        inbox::refresh(s);
    }
    crate::remote::peers::refresh(s);
    if s.workspace.window_active || crate::mission::herald::tells_of(s, &thread_id) {
        return;
    }
    let chat = s.chat.as_ref().filter(|c| c.thread_id == thread_id);
    let said = chat
        .and_then(|c| crate::voice::last_reply(&c.rows))
        .map(str::to_string);
    if !crate::mission::herald::nova_answered(s, &thread_id, failed, said.as_deref()) {
        let title = crate::titles::get(s, &thread_id);
        let computer = s.onboarding.computer.key();
        let label = multiple_computers_connected(s).then(|| s.onboarding.computer.label());
        s.workspace.alerts.post_run(
            &computer,
            label.as_deref(),
            &thread_id,
            failed,
            title.as_deref(),
            said.as_deref(),
        );
    }
}

/// A chat asked for its run's logs: the Operator page.
pub fn open_run_logs(s: &mut State, run: String) {
    show(s, Page::Operator);
    crate::pages::operator::show_run_logs(s, run);
}

/// `App::on_focus`: the window became key or lost it.
pub fn window_focus(s: &mut State, focused: bool, tx: &mut Tx) {
    s.workspace.window_active = focused;
    if !focused && s.page == Page::Mission {
        crate::mission::herald::turned_away(s);
    }
    // Key watchers rest in the back without Accessibility (`voice::ptt`).
    if !s.fixture {
        crate::voice::window_focus(focused);
    }
    // Timers that rest while the window is in the back (the status bar's,
    // a live chat's seconds) start again from the poll: ask for one now.
    if focused {
        s.workspace.timers.wake_asked = None;
        tx.wake_after(Duration::ZERO);
        crate::remote::peers::wake_asleep(s);
        crate::remote::silence::look_now(s);
        crate::remote::peers::refresh(s);
        crate::remote::config_sync::window_active(s);
        crate::remote::agent_links::window_active(s);
        crate::chat::computer::on_focus(s);
    }
    if !matches!(s.conn, Conn::Ready) {
        return;
    }
    crate::onboarding::window_focus(s, focused);
    // Back in front: catch up on whatever finished meanwhile.
    if focused {
        // After the connection: the scan reads This Mac's devices.
        crate::remote::tailnet_offer::window_active(s);
        inbox::refresh(s);
        restore_composer(s);
    }
}

/// Keep the composer ready to type: on a chat or
/// the draft, focus it when nothing else holds focus. Another field (the
/// URL bar, a search box, the command menu, a side chat) keeps its focus.
fn restore_composer(s: &mut State) {
    if s.workspace.command.is_some() || s.workspace.field_focused.get() {
        return;
    }
    match s.page {
        Page::Chat => crate::chat::focus_composer(s),
        Page::Draft => {
            if let Some(d) = s.workspace.draft.as_mut() {
                d.input.focused = true;
            }
        }
        _ => {}
    }
}

pub fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    keys::on_key(s, ev, tx)
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    shell::view(s, cx)
}

// Thread titles, window focus and the unread badge, as the chat, side pane
// and pages call them.

/// Whether the main window is in front.
pub fn window_active(s: &State) -> bool {
    s.workspace.window_active
}

/// A thread's title if known (the inbox, or fetched by [`titles_ensure`]).
pub fn title_of(s: &State, thread_id: &str) -> Option<String> {
    crate::titles::get(s, thread_id)
}

/// A free profile id made from `name`.
pub fn profile_id_for(name: &str, taken: &[String]) -> String {
    inbox::picker::profile_id_for(name, taken)
}

/// Fetch the titles of these threads if not known yet.
pub fn titles_ensure(s: &mut State, thread_ids: impl IntoIterator<Item = String>) {
    crate::titles::ensure(s, thread_ids);
}

/// The Notifications page counted unread items on the focused computer itself.
pub fn set_unread(s: &mut State, unread: usize) {
    s.workspace.focused_unread = unread;
    sync_unread(s);
}

/// Whether a handler asked for motion (`Tx::animated`). Rune keeps the flag
/// private; its `Debug` shows it. A headless `Runtime` animates every
/// commit, so a test that wants to know whether a queued update (a reply, a
/// menu item) will move in a real window runs the handler on a fresh `Tx`
/// and reads this.
#[cfg(test)]
pub(crate) fn asked_motion(tx: &Tx) -> bool {
    format!("{tx:?}").contains("asked_motion: true")
}

/// Whether a handler set a colour spring for its commit (`Tx::color_motion`).
#[cfg(test)]
pub(crate) fn asked_color_motion(tx: &Tx) -> bool {
    !format!("{tx:?}").contains("color_motion: None")
}

/// Whether a handler or poll requested a timed wake (`Tx::wake_after`).
#[cfg(test)]
pub(crate) fn asked_wake(tx: &Tx) -> bool {
    !format!("{tx:?}").contains("wakes: []")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The seam the motion tests read: a fresh `Tx` asks nothing, and
    /// `animated` is what sets the flag (`motion` alone does not).
    #[test]
    fn triage_runs_the_bundled_cli_by_full_path() {
        let backend =
            std::path::Path::new("/Users/a b/Applications/ZLO.app/Contents/MacOS/zlo-backend");
        assert_eq!(
            super::triage_command(backend, None),
            "'/Users/a b/Applications/ZLO.app/Contents/MacOS/zlo-backend' triage"
        );
        assert_eq!(
            super::triage_command(backend, Some(std::ffi::OsStr::new("/tmp/zh"))),
            "ZLO_HOME=/tmp/zh '/Users/a b/Applications/ZLO.app/Contents/MacOS/zlo-backend' triage"
        );
        assert!(
            !super::triage_command(backend, Some(std::ffi::OsStr::new(""))).contains("ZLO_HOME")
        );
        // No Terminal: the screen shows the command itself.
        let line = super::triage_command(backend, None);
        assert!(super::terminal_failed_note(&line).ends_with(&line));
    }

    #[test]
    fn asked_motion_reads_the_flag() {
        let mut tx = Tx::default();
        assert!(!asked_motion(&tx) && !asked_color_motion(&tx));
        tx.motion(crate::design::motion::dock());
        assert!(!asked_motion(&tx), "a spring alone leaves it unprompted");
        tx.animated();
        assert!(asked_motion(&tx));
        crate::design::motion::color_morph(&mut tx);
        assert!(asked_color_motion(&tx));
    }

    #[test]
    fn an_unreachable_mac_says_what_to_do() {
        // ZLO runs this Mac's engine itself: no terminal steps (a
        // `zlo service install` would even be retired by the app on start).
        let own = friendly_unreachable("down", true);
        assert!(own.contains("Triage"), "{own}");
        assert!(!own.contains("zlo "), "{own}");
        assert!(
            friendly_unreachable("down", false).contains(zlo_client::mac_or!(
                "Run ZLO on this Mac",
                "Run ZLO on this computer"
            ))
        );
    }

    /// A thread switch gives the new dock its own flight id, so the
    /// composer never flies onto itself; the new-thread composer and the
    /// dock it hands off to share one, so the send still flies.
    #[test]
    fn only_the_hand_off_flies_the_composer() {
        let mut s = crate::chat::fixtures::test_state();
        s.fixture = true;
        s.conn = Conn::Ready;
        s.page = Page::Draft;
        open_thread(&mut s, "a".into());
        assert_eq!(s.workspace.dock_flight, 0, "new thread → dock flies");
        open_thread(&mut s, "b".into());
        assert_eq!(s.workspace.dock_flight, 1, "dock → dock: a new id");
        s.page = Page::Settings;
        open_thread(&mut s, "a".into());
        assert_eq!(
            s.workspace.dock_flight, 2,
            "the kept dock under settings too"
        );
    }

    /// While the battery saver holds, a status refresh is skipped: the
    /// timer must not keep waking the app only to skip it.
    #[test]
    fn the_status_timer_is_off_while_the_battery_saver_holds() {
        let mut s = crate::chat::fixtures::test_state();
        s.fixture = false;
        s.conn = Conn::Ready;
        status::start(&mut s);
        let mut tx = Tx::default();
        poll(&mut s, &mut tx);
        assert!(s.workspace.timers.status.is_some(), "in use: it polls");

        s.look.battery.set_active(false);
        poll(&mut s, &mut tx);
        assert!(s.workspace.timers.status.is_none(), "saving: no timer");

        // The saver lets go (the window is back in front, or input ended
        // an idle spell): the bar refreshes and the timer runs again.
        s.look.battery.set_active(true);
        let before = Instant::now();
        poll(&mut s, &mut tx);
        let next = s.workspace.timers.status.expect("the timer runs again");
        assert!(next >= before + STATUS_POLL);
    }
}
