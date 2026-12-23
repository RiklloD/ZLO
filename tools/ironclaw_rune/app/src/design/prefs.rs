//! Appearance preferences, saved as a small JSON file next to the app's
//! other local state. Client-only: the gateway never sees them.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Wallpaper {
    None,
    /// The old generated colour wash; read as the default scene.
    Aurora,
    /// A scene painted in code (`paint::SCENES`), "auto" picks one
    /// by the color scheme.
    Scene {
        name: String,
    },
    /// A picture the user picked.
    Image {
        path: PathBuf,
    },
    /// A random picture from this folder for every new chat.
    Folder {
        path: PathBuf,
    },
}

/// What a message sent while a turn runs does by default (Settings →
/// Follow-ups); ⌘↵ does the other for one message. t3code's
/// `followUpBehavior`, default Steer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowUps {
    /// It joins the running turn.
    #[default]
    Steer,
    /// It waits in the queue for the turn to end.
    Queue,
}

/// Preference file layout version; see [`Prefs::load`].
const VERSION: u32 = 6;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// 0 when the file predates versioning (field-level default).
    #[serde(default)]
    pub version: u32,
    /// The dark theme (the field predates light/dark pairs).
    pub theme: String,
    pub light_theme: String,
    /// "system", "light" or "dark", as Zeron's color scheme cards.
    pub scheme: String,
    /// A Zeron accent preset id, or empty for the theme's own.
    pub accent: String,
    /// "system" (the battery saver decides), "on" or "off".
    pub reduce_motion: String,
    /// Interface text size in px; 0 keeps the style's own.
    pub ui_font_size: f32,
    /// Reading column width in px.
    pub conversation_width: f32,
    pub wallpaper: Wallpaper,
    /// How the wallpaper is redrawn: "none", "dither", "halftone" or
    /// "scanlines" (Zeron's background effects).
    pub wallpaper_effect: String,
    /// Where the wallpaper lies over the app, as in shalldie's
    /// vscode-background: "window", "conversation", "sidebar" or "pane".
    pub wallpaper_area: String,
    /// How strongly the wallpaper shows over the app, 0..1.
    pub wallpaper_opacity: f32,
    /// "cover" crops the picture to fill its area, "contain" shows all of it.
    pub wallpaper_fit: String,
    /// A folder moves on to its next picture every this many minutes;
    /// 0 waits for a new chat.
    pub wallpaper_interval: u32,
    /// The paper texture over the window (`design::paper`): "auto" on
    /// night themes, "on" or "off".
    pub paper: String,
    /// macOS blurs the desktop through the sidebar and panels.
    pub translucent: bool,
    /// Menus and popovers let a blur of what is under them show through
    /// (Appearance → Frosted menus). On by default.
    pub frosted_menus: bool,
    pub status_bar_hidden: bool,
    /// The model picker's last picks, newest first: (provider, model).
    pub recent_models: Vec<(String, String)>,
    /// The model picker's provider order (provider ids); unlisted ones follow.
    pub provider_order: Vec<String>,
    /// Sidebar width in px, dragged at its edge; 0 keeps the default.
    pub sidebar_width: f32,
    /// The left sidebar is folded away; the panel's top strip reopens it.
    pub sidebar_hidden: bool,
    /// The chat's right pane: shown, its width (0 keeps the default) and
    /// the tab last picked.
    pub side_open: bool,
    pub side_width: f32,
    pub side_tab: String,
    /// The work panel between the conversation and the right pane
    /// (Changes, Files, Outputs): shown, width (0 keeps the default), tab.
    pub work_open: bool,
    pub work_width: f32,
    pub work_tab: String,
    /// Side chats by parent thread, newest last. They live under their
    /// parent (session card, right pane), not in the inbox list.
    pub side_chats: std::collections::HashMap<String, Vec<String>>,
    /// The project folder each thread's coding tabs read (thread id → path),
    /// and the last one picked, offered to threads without their own.
    pub project_folders: std::collections::HashMap<String, PathBuf>,
    pub last_project: Option<PathBuf>,
    /// Steer or queue a message sent while a turn runs.
    pub follow_ups: FollowUps,
    /// Thread details items shown or hidden by id (t3code's
    /// `threadDetailsItems`). Only choices that differ from an item's
    /// default are kept, so a later default change reaches everyone else.
    pub thread_details_items: std::collections::BTreeMap<String, bool>,
    /// The app the thread details card's "Open in" row uses, by name;
    /// empty picks the first one installed.
    pub open_in_editor: String,
    /// New threads of a profile whose folder is a git checkout start in
    /// their own worktree and branch, made from `main` (Settings → Threads
    /// → Worktrees). Off: they work in the profile's folder.
    pub thread_worktrees: bool,
    /// Use the 2D Signal Matrix model picker (with Pareto frontier over
    /// connected providers) instead of the list (Settings → Threads → Composer).
    pub signal_matrix_picker: bool,
    /// Mark misspelled words in the message field with the system's spell
    /// checker (Settings → Threads → Composer). On by default.
    pub spellcheck: bool,
    /// Motion values moved off their defaults in the tuning panel
    /// (`design::tune`, ⌃⌥⌘K), by knob name.
    pub tuning: std::collections::BTreeMap<String, f32>,
    /// Where new threads start (Settings → Computers): `None` means the
    /// computer last used; `Some(key)` names a computer (`this-mac` or an
    /// `environment_id`).
    pub default_computer: Option<String>,
    /// Computers that do not receive This Mac's configuration (Settings →
    /// Computers); every other paired computer does.
    pub config_sync_off: Vec<String>,
    /// Computers (`environment_id`) whose "on your tailnet" offer was
    /// dismissed; they are never offered again (`remote::tailnet_offer`).
    pub tailnet_offer_dismissed: Vec<String>,
    /// Computers (`environment_id`) whose agent link the person removed
    /// here (or that were removed): agent links are never made with them
    /// again on their own, only by "Link both ways" (`remote::agent_links`).
    pub agent_links_declined: Vec<String>,
    /// Profiles pinned in the new-thread pickers, in pin order (t3code's
    /// pinned projects), as `computer/profile_id`: they follow the current
    /// profile at the top.
    pub pinned_profiles: Vec<String>,
    /// Files pinned on each thread's Outputs shelf (thread id → scoped
    /// paths), newest pin last.
    pub output_pins: std::collections::HashMap<String, Vec<String>>,
    /// Sections made in the picker ("+ New section") before any profile is
    /// in them; a section a profile names needs no entry here.
    pub profile_sections: Vec<String>,
    /// Mission control: each profile's seat on the map (profile id → cell of
    /// its section's hexagonal spiral). A seat is taken once and kept.
    pub mission_seats: std::collections::HashMap<String, usize>,
    /// Mission control: each open project's angle slot on its profile's
    /// ring (project id → slot), kept until the project settles.
    pub mission_slots: std::collections::HashMap<String, usize>,
    /// Mission control: words that wait for a computer that is away.
    pub mission_held: Vec<crate::mission::held::Held>,
    /// Mission control: each profile's dial (profile id → one of the ten
    /// dial shapes), taken once and changed only by the person.
    pub mission_dials: std::collections::HashMap<String, usize>,
    /// Mission control: each profile's last ring size, so it does not
    /// change size every time one task finishes.
    pub mission_sizes: std::collections::HashMap<String, u8>,
    /// Mission control is the home screen instead of the classic sidebar.
    pub mission_home: bool,
    /// Hours a read, finished project stays on the map before it settles.
    pub mission_settle_hours: u32,
    /// Hours without activity before an open project parks.
    pub mission_park_hours: u32,
    /// How far "needs you" escalates (`MissionPresenceMode`).
    pub mission_presence: zlo_client::mission::MissionPresenceMode,
    /// The place Mission Control's left column was last on (`Place::id`).
    pub mission_place: String,
    /// Mission control: what could come next and was turned down
    /// ("profile id: step"), the last ones.
    pub mission_declined: Vec<String>,
    /// Mission control: the days ahead ("date id: day") the person was
    /// reminded of, the last ones.
    pub mission_reminded: Vec<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            version: VERSION,
            theme: super::themes::DEFAULT_THEME.into(),
            light_theme: super::themes::DEFAULT_LIGHT_THEME.into(),
            scheme: "dark".into(),
            accent: String::new(),
            reduce_motion: "system".into(),
            ui_font_size: 0.,
            conversation_width: 800.,
            wallpaper: Wallpaper::None,
            wallpaper_effect: "dither".into(),
            wallpaper_area: "window".into(),
            wallpaper_opacity: 0.2,
            wallpaper_fit: "cover".into(),
            wallpaper_interval: 0,
            paper: "auto".into(),
            translucent: false,
            frosted_menus: true,
            status_bar_hidden: false,
            recent_models: Vec::new(),
            provider_order: Vec::new(),
            sidebar_width: 0.,
            sidebar_hidden: false,
            side_open: false,
            side_width: 0.,
            side_tab: String::new(),
            work_open: false,
            work_width: 0.,
            work_tab: String::new(),
            side_chats: Default::default(),
            project_folders: Default::default(),
            last_project: None,
            follow_ups: FollowUps::Steer,
            thread_details_items: Default::default(),
            open_in_editor: String::new(),
            thread_worktrees: false,
            signal_matrix_picker: false,
            spellcheck: true,
            tuning: Default::default(),
            default_computer: None,
            config_sync_off: Vec::new(),
            tailnet_offer_dismissed: Vec::new(),
            agent_links_declined: Vec::new(),
            pinned_profiles: Vec::new(),
            output_pins: std::collections::HashMap::new(),
            profile_sections: Vec::new(),
            mission_seats: Default::default(),
            mission_slots: Default::default(),
            mission_held: Vec::new(),
            mission_dials: Default::default(),
            mission_sizes: Default::default(),
            mission_home: true,
            mission_settle_hours: 4,
            mission_park_hours: 48,
            mission_presence: Default::default(),
            mission_place: String::new(),
            mission_declined: Vec::new(),
            mission_reminded: Vec::new(),
        }
    }
}

impl Prefs {
    /// Prefs saved before the rename to ZLO move to the new folder once.
    fn file() -> Option<PathBuf> {
        // Tests neither read nor write the person's own file: a saved
        // sidebar width there once decided whether a layout test passed.
        if cfg!(test) {
            return None;
        }
        let config = dirs::config_dir()?;
        let dir = config.join("ZLO");
        for old_name in ["Numoh", "IronClaw Desktop"] {
            let old = config.join(old_name);
            if !dir.exists() && old.exists() {
                let _ = std::fs::rename(&old, &dir);
            }
        }
        Some(dir.join("prefs.json"))
    }

    /// Read the saved file. A file from before the appearance redesign
    /// (version 1, four styles and fifty themes) keeps its layout choices
    /// and moves to the new look: IronClaw's themes (the painted scene it
    /// once moved to is dropped again by version 6, the flat look).
    pub fn load() -> Self {
        let raw: Option<serde_json::Value> = Self::file()
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|b| serde_json::from_slice(&b).ok());
        // The baseline is the file as read, so keys a migration below
        // changes (the version among them) count as changed on first save.
        if let Some(serde_json::Value::Object(keys)) = &raw {
            *baseline().lock().unwrap_or_else(|e| e.into_inner()) = Some(keys.clone());
        }
        let prefs: Self = raw
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        prefs.migrate()
    }

    /// Bring a file of an older layout version up to this one.
    fn migrate(mut self) -> Self {
        let prefs = &mut self;
        if prefs.version < 3 {
            let fresh = Self::default();
            prefs.theme = fresh.theme;
            prefs.light_theme = fresh.light_theme;
            prefs.accent = fresh.accent;
            if !matches!(prefs.wallpaper, Wallpaper::Image { .. }) {
                prefs.wallpaper = fresh.wallpaper;
            }
        }
        if prefs.version < 6
            && matches!(prefs.wallpaper, Wallpaper::Scene { .. } | Wallpaper::Aurora)
        {
            // Version 6 is the flat look: the painted scenes are no longer
            // laid over the window unless picked again. A picture or folder
            // of the user's own stays.
            prefs.wallpaper = Wallpaper::None;
        }
        if prefs.version < 5 && prefs.conversation_width == 720. {
            // Version 5 widens the default reading column.
            prefs.conversation_width = Self::default().conversation_width;
        }
        prefs.version = VERSION;
        self
    }

    /// Save to disk off the UI thread. Callers edit `State::prefs` in place,
    /// then call this; the view re-runs on its own after the handler.
    ///
    /// Only the keys this app changed since it last loaded or saved are
    /// written over what is on disk (see `persist`); the rest keeps whatever
    /// another writer saved.
    pub fn save(&self) {
        let Some(file) = Self::file() else { return };
        let new = match serde_json::to_value(self) {
            Ok(serde_json::Value::Object(keys)) => keys,
            Ok(_) => return,
            Err(e) => {
                tracing::warn!("could not encode preferences: {e}");
                return;
            }
        };
        let changes = {
            let mut base = baseline().lock().unwrap_or_else(|e| e.into_inner());
            let changes = changed(base.as_ref(), &new);
            *base = Some(new.clone());
            changes
        };
        if !changes.is_empty() {
            crate::persist::global().patch(file, changes, serde_json::Value::Object(new));
        }
    }
}

type Keys = serde_json::Map<String, serde_json::Value>;

/// The preferences as this app last read or wrote them.
fn baseline() -> &'static std::sync::Mutex<Option<Keys>> {
    static BASE: std::sync::OnceLock<std::sync::Mutex<Option<Keys>>> = std::sync::OnceLock::new();
    BASE.get_or_init(Default::default)
}

/// The top-level keys of `new` that differ from `base` (all without one).
fn changed(base: Option<&Keys>, new: &Keys) -> Keys {
    new.iter()
        .filter(|(k, v)| base.is_none_or(|b| b.get(*k) != Some(*v)))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The flat look drops the painted scenes from older files; a picture of
    /// the user's own stays, and a scene picked again after it stays too.
    #[test]
    fn version_6_drops_painted_scenes_only() {
        let old = |wallpaper| Prefs {
            version: 5,
            wallpaper,
            ..Prefs::default()
        };
        let scene = Wallpaper::Scene {
            name: "night".into(),
        };
        assert_eq!(old(scene.clone()).migrate().wallpaper, Wallpaper::None);
        assert_eq!(old(Wallpaper::Aurora).migrate().wallpaper, Wallpaper::None);
        let image = Wallpaper::Image {
            path: "/tmp/x.png".into(),
        };
        assert_eq!(old(image.clone()).migrate().wallpaper, image);
        let current = Prefs {
            wallpaper: scene.clone(),
            ..Prefs::default()
        };
        assert_eq!(current.migrate().wallpaper, scene);
        assert_eq!(Prefs::default().wallpaper, Wallpaper::None);
    }

    #[test]
    fn only_changed_keys_are_patched() {
        let mut prefs = Prefs::default();
        let serde_json::Value::Object(base) = serde_json::to_value(&prefs).unwrap() else {
            panic!()
        };
        assert_eq!(changed(None, &base).len(), base.len());
        prefs.conversation_width += 10.;
        let serde_json::Value::Object(new) = serde_json::to_value(&prefs).unwrap() else {
            panic!()
        };
        let keys: Vec<_> = changed(Some(&base), &new).keys().cloned().collect();
        assert_eq!(keys, vec!["conversation_width".to_string()]);
    }
}
