//! The app's one state tree. Rune hands every handler `&mut State`; there are
//! no per-view entities. Each feature area owns its sub-state type in its own
//! module and a slot here, so areas plug in without touching each other:
//!
//! | Slot | Owner module | Holds |
//! |---|---|---|
//! | `workspace` | `workspace` | the shell, inbox, alerts, drafts, titles |
//! | `chat` | `chat` | the open chat and its extras (minus the side pane) |
//! | `pages` | `pages` | the settings and operator pages |
//! | `voice` | `voice` | dictation and spoken replies |
//! | `snapshot` | `snapshot` | SnapShots |
//! | `design` | `design::look` | wallpaper, battery saver, motion prefs |
//! | `plugins` | `plugins` | plugin UI slots and trees |
//! | `mission` | `mission` | mission control's map, camera and motion |
//!
//! Handlers reach their slot from the root (`s.chat.as_mut()`, `&mut s.pages`)
//! — Rune has no state lenses, every handler closure is `Fn(&mut State)`.

use zlo_client::wire::SessionInfo;

use crate::design::{self, Palette, prefs::Prefs};
use crate::jobs::Rt;

/// What the main column shows. The sidebar and the page router read it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Page {
    #[default]
    Chat,
    /// The new-thread screen.
    Draft,
    Notifications,
    Automations,
    Files,
    Projects,
    Profiles,
    Extensions,
    Skills,
    Settings,
    /// Settings → Threads (`pages::settings`).
    Threads,
    Appearance,
    Permissions,
    Traces,
    Voice,
    Providers,
    Operator,
    Usage,
    Memory,
    /// Settings → Keys (`pages::keys`).
    Keys,
    Hooks,
    /// Settings → Computers (`pages::computers`).
    Computers,
    /// Mission control: the map of profiles, projects and tasks (`mission`).
    Mission,
}

/// Gateway connection state.
#[derive(Clone, Debug, Default)]
pub enum Conn {
    #[default]
    Connecting,
    /// `retry_in` is set when the app retries on its own.
    Failed {
        message: String,
        retry_in: Option<u64>,
    },
    Ready,
}

pub struct State {
    pub rt: Rt,
    /// This window's part in rune-kit's formula typesetting (LaTeX in
    /// replies): woken when a formula finishes on its worker (`main::poll`).
    pub math: rune_kit::math::Client,
    /// The live tuning panel and its values (`design::tune`).
    pub knobs: rune_knobs::Knobs,
    /// The picture viewer (`chat::viewer`).
    pub viewer: crate::chat::viewer::ViewerState,
    pub prefs: Prefs,
    /// Resolved from `prefs` and the system appearance; see `design::resolve`.
    pub palette: Palette,
    /// Bumped whenever `palette` is replaced ([`State::set_palette`]): what
    /// memoized views key their look on, instead of hashing the palette.
    pub palette_rev: u64,
    /// The system appearance last seen by the view (for "system" scheme).
    pub system_dark: bool,
    pub conn: Conn,
    pub session: Option<SessionInfo>,
    pub page: Page,
    pub launched: std::time::Instant,
    /// A headless scene's fixture state: async replies (gateway, timers)
    /// are dropped so they cannot overwrite it. Set by `scenes.rs`.
    pub fixture: bool,
    /// On macOS, and in tests: see [`State::has_mac_parts`].
    pub mac_parts: bool,
    pub workspace: crate::workspace::WorkspaceState,
    /// The open thread, if any.
    pub chat: Option<crate::chat::ChatState>,
    pub pages: crate::pages::PagesState,
    pub voice: crate::voice::VoiceState,
    pub snapshot: crate::snapshot::SnapshotState,
    /// Wallpaper, battery saver and other look state (area G).
    pub look: crate::design::look::LookState,
    /// At most two native macOS views (area S).
    pub native: crate::native_view::NativeViews,
    /// First-run setup (t3code's onboarding).
    pub onboarding: crate::onboarding::OnboardingState,
    /// The saved computers and the connection to the active one.
    pub remote: crate::remote::RemoteState,
    /// Plugin UI slots and the trees plugins sent (`plugins`).
    pub plugins: crate::plugins::PluginsState,
    /// A `bench-*` scene's feed (`crate::bench`); `None` otherwise.
    pub bench: Option<Box<crate::bench::Bench>>,
    /// Threads made ready under a resting pointer (`chat::prewarm`).
    pub prewarm: crate::chat::prewarm::Prewarm,
    /// The launch intro (`workspace::intro`); spent unless `main` armed it.
    pub intro: crate::workspace::intro::Intro,
    /// Coding-agent CLIs being installed from the app (`cli_install`).
    pub cli_installs: crate::cli_install::Installs,
    /// Antigravity's sign-in run from the app (`agy_login`).
    pub agy_login: crate::agy_login::AgyLogin,
    /// One live-stream slot per chat pane (`chat::StreamLanes`).
    pub stream_lanes: crate::chat::StreamLanes,
    /// Mission control's map (`mission`).
    pub mission: crate::mission::MissionState,
    /// The open menu the system could not draw (`menus`).
    pub menu: Option<rune::PopupMenuRequest>,
}

impl State {
    /// Whether the parts that only work on macOS are offered: voice,
    /// SnapShots, folder by folder access, the see-through window. A
    /// computer that cannot do them says nothing about them. Fixtures have
    /// them all, so they can be looked at and tested from any computer.
    pub fn has_mac_parts(&self) -> bool {
        self.mac_parts || self.fixture
    }

    /// A state with preferences read from disk (tests and benches; the app
    /// reads them once at launch and uses [`State::with_prefs`]).
    #[cfg(test)]
    pub fn new(rt: Rt) -> Self {
        Self::with_prefs(rt, Prefs::load())
    }

    /// [`State::new`] with preferences already read (the launch reads them
    /// once, before the window, and hands them here).
    pub fn with_prefs(rt: Rt, prefs: Prefs) -> Self {
        let palette = design::resolve(&prefs, true);
        let mut workspace: crate::workspace::WorkspaceState = Default::default();
        workspace.sidebar = crate::workspace::sidebar_pane(&prefs);
        Self {
            rt,
            math: Default::default(),
            knobs: design::tune::restore(&prefs.tuning),
            viewer: Default::default(),
            prefs,
            palette,
            palette_rev: 0,
            system_dark: true,
            conn: Conn::Connecting,
            session: None,
            page: Page::Chat,
            launched: std::time::Instant::now(),
            fixture: false,
            mac_parts: cfg!(any(target_os = "macos", test)),
            workspace,
            chat: None,
            pages: Default::default(),
            voice: Default::default(),
            snapshot: Default::default(),
            look: Default::default(),
            native: Default::default(),
            onboarding: Default::default(),
            remote: Default::default(),
            plugins: Default::default(),
            bench: None,
            prewarm: Default::default(),
            intro: Default::default(),
            cli_installs: Default::default(),
            agy_login: Default::default(),
            stream_lanes: Default::default(),
            mission: Default::default(),
            menu: None,
        }
    }

    /// Edit preferences, save them and re-resolve the palette.
    pub fn update_prefs(&mut self, edit: impl FnOnce(&mut Prefs)) {
        edit(&mut self.prefs);
        self.prefs.save();
        let palette = design::resolve(&self.prefs, self.system_dark);
        self.set_palette(palette);
    }

    /// Replace the palette, bumping [`State::palette_rev`].
    pub fn set_palette(&mut self, palette: Palette) {
        self.palette = palette;
        self.palette_rev = self.palette_rev.wrapping_add(1);
    }
}
