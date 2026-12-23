//! Profiles: list (most recently used first), edit, create and archive
//! profiles, start a thread on one, and run the one-time Hermes import. Each
//! profile has its own SOUL.md, default model, tool allowlist, folder and
//! Supermemory container; skills, keys and MCP servers stay shared, and a
//! profile only hides or enables some of them. Every field but the id, name and
//! SOUL.md picks from what IronClaw has (`pickers.rs`).
//!
//! Other areas call [`new_profile`] (the inbox's New profile button).

mod fixtures;
mod holds;
#[cfg(test)]
mod motion_tests;
mod pickers;
#[cfg(test)]
mod refresh_tests;
#[cfg(test)]
mod section_tests;
mod unsaved;
#[cfg(test)]
mod unsaved_tests;
mod view;

pub use fixtures::{
    fixture_editor, fixture_holds, fixture_list, fixture_pickers, fixture_soul_copy,
    fixture_unsaved,
};
pub use unsaved::{asks_before, save_open, stay};

use crate::design::kit::hover_wash;
use crate::pages::common::controls::{
    Look, header_with, keyed_refresh, keyed_setting_row, press_button, styled,
};
use crate::pages::common::ts::{sm, sm_medium, title as page_title, xs};
use crate::pages::common::{
    block_fill, empty_state, error_line, glyph, group_header, page_body, rows_card, switch,
};
use rune::{Cursor, Cx, El, TextEdit, col, el, row};
use rune_kit::{Badge, Kit, TextArea, TextInput};
use zlo_client::orchestration::PickerPrefs;
use zlo_client::profiles::{HermesImportResponse, MAX_ABOUT_CHARS, ProfileInfo, ProfileSettings};

use self::pickers::{Catalog, Menu, Picks};
use self::unsaved::{Leave, Word};
use crate::icons;
use crate::jobs;
use crate::state::State;

/// Width of the controls on the right of each setting row.
const CONTROL_WIDTH: f32 = 280.;

#[derive(Default)]
pub struct ProfilesState {
    items: Vec<ProfileInfo>,
    last_used: Option<String>,
    /// The profile in the editor; `None` while creating a new one.
    selected: Option<String>,
    // The free-text fields; every other field is a picker (`pickers.rs`).
    id: TextEdit,
    name: TextEdit,
    /// The section, typed: an existing one is picked from the chips under
    /// it, a new name makes a new section on save.
    section: TextEdit,
    /// What the profile is for, in one line.
    about: TextEdit,
    soul: TextEdit,
    /// Something that is to hold from now on, being written.
    word: TextEdit,
    picks: Picks,
    /// The picks the form opened with, to tell edited fields apart.
    origin: Picks,
    /// The settings the form opened with, and what it would have saved
    /// then: anything else is an edit ([`unsaved`]).
    base: Option<ProfileSettings>,
    before: ProfileSettings,
    /// What the bar says, and the settings it was said about.
    said: Option<(Word, ProfileSettings)>,
    catalog: Catalog,
    picker_prefs: PickerPrefs,
    /// The open picker menu.
    menu: Option<Menu>,
    /// The provider whose models the model menu lists.
    rail: Option<String>,
    search: TextEdit,
    saving: bool,
    deleting: bool,
    mutation_gen: jobs::Generation,
    importing: bool,
    loaded: bool,
    error: Option<String>,
    notice: Option<String>,
    confirm_delete: bool,
    /// The detail view is showing (`selected` is `None` while creating).
    open: bool,
    /// The profile to open in the editor once the list is read ([`edit`]).
    wanted: Option<String>,
}

impl ProfilesState {
    fn selected_profile(&self) -> Option<&ProfileInfo> {
        let id = self.selected.as_deref()?;
        self.items.iter().find(|p| p.profile_id == id)
    }

    /// The id a new profile gets: the one typed, else its name's. Empty
    /// while it has neither.
    fn new_id(&self) -> String {
        let (typed, name) = (self.id.text.trim(), self.name.text.trim());
        if !typed.is_empty() || name.is_empty() {
            return typed.to_string();
        }
        let taken: Vec<String> = self.items.iter().map(|p| p.profile_id.clone()).collect();
        crate::workspace::profile_id_for(name, &taken)
    }

    /// The settings to save: `base` with what this form edits written over
    /// it, so nothing the form does not show is lost.
    fn settings(&self, base: Option<&ProfileSettings>) -> ProfileSettings {
        let about = self.about.text.split_whitespace().collect::<Vec<_>>();
        let about: String = about.join(" ").chars().take(MAX_ABOUT_CHARS).collect();
        let mut settings = ProfileSettings {
            display_name: self.name.text.trim().to_string(),
            soul: self.soul.text.clone(),
            section: resolve_section(&self.section.text, &self.known_sections()),
            about: Some(about).filter(|line| !line.is_empty()),
            ..base.cloned().unwrap_or_default()
        };
        self.picks.apply(&mut settings, base);
        settings
    }

    /// Every section a profile names.
    fn known_sections(&self) -> Vec<String> {
        sections(self.items.iter().map(|p| p.settings.section.as_deref()))
    }

    /// The form as the selected profile is (blank while creating one).
    fn fill(&mut self) {
        self.picks = Picks::of(self.selected_profile());
        self.origin = self.picks.clone();
        let profile = self.selected_profile().cloned();
        let s = profile.as_ref().map(|p| &p.settings);
        self.id.replace_text(
            profile
                .as_ref()
                .map(|p| p.profile_id.clone())
                .unwrap_or_default(),
        );
        self.name
            .replace_text(s.map(|s| s.display_name.clone()).unwrap_or_default());
        self.section
            .replace_text(s.and_then(|s| s.section.clone()).unwrap_or_default());
        self.about
            .replace_text(s.and_then(|s| s.about.clone()).unwrap_or_default());
        self.soul
            .replace_text(s.map(|s| s.soul.clone()).unwrap_or_default());
        self.settled();
    }
}

/// The page became visible: load on first visit, refresh after.
pub fn opened(s: &mut State) {
    refresh(s);
}

fn refresh(s: &mut State) {
    load_catalog(s);
    jobs::run(
        s,
        "profiles",
        |c| async move { c.profiles().await },
        |s, result, _tx| {
            let ps = &mut s.pages.profiles;
            let untouched = ps.open && !ps.changed();
            match result {
                Ok(list) => {
                    ps.items = list.profiles;
                    ps.last_used = list.last_used_profile_id;
                    ps.error = None;
                    // A form nobody has touched follows its profile.
                    let now = ps.selected_profile().map(|p| &p.settings);
                    if untouched && now.is_some() && now != ps.base.as_ref() {
                        ps.fill();
                    }
                }
                Err(e) => ps.error = Some(e.to_string()),
            }
            ps.loaded = true;
            if let Some(id) = ps.wanted.take() {
                if ps.items.iter().any(|p| p.profile_id == id) {
                    unsaved::leave(s, Leave::Profile(id));
                } else if ps.error.is_none() {
                    ps.error = Some("That profile is not on this computer.".into());
                }
            }
        },
    );
}

/// What the pickers offer: signed-in providers, tools, skills, MCP servers.
fn load_catalog(s: &mut State) {
    jobs::run(
        s,
        "profiles",
        |c| async move { c.providers().await },
        |s, result, _tx| {
            let ps = &mut s.pages.profiles;
            match result {
                Ok(catalog) => {
                    let prefs = catalog.picker;
                    ps.catalog.providers = catalog
                        .providers
                        .into_iter()
                        .filter(|p| p.authenticated && !prefs.provider_hidden(&p.provider))
                        .collect();
                    ps.picker_prefs = prefs;
                }
                Err(e) => ps.error = Some(format!("Providers: {e}")),
            }
        },
    );
    jobs::run(
        s,
        "profiles",
        |c| async move { c.tool_settings().await },
        |s, result, _tx| {
            let ps = &mut s.pages.profiles;
            match result {
                Ok(list) => {
                    let mut tools: Vec<(String, String)> = list
                        .entries
                        .into_iter()
                        .filter(|e| e.key.starts_with("tool."))
                        .filter_map(|e| {
                            // silent-ok: a row the gateway shapes differently is skipped.
                            serde_json::from_value::<zlo_client::wire::ToolPermission>(e.value).ok()
                        })
                        .map(|t| (t.name, t.description))
                        .collect();
                    tools.sort();
                    ps.catalog.tools = tools;
                }
                Err(e) => ps.error = Some(format!("Tools: {e}")),
            }
        },
    );
    jobs::run(
        s,
        "profiles",
        |c| async move { c.skills().await },
        |s, result, _tx| {
            let ps = &mut s.pages.profiles;
            match result {
                Ok(list) => {
                    let mut skills: Vec<(String, String)> = list
                        .skills
                        .into_iter()
                        .map(|s| (s.name, s.description))
                        .collect();
                    skills.sort();
                    ps.catalog.skills = skills;
                }
                Err(e) => ps.error = Some(format!("Skills: {e}")),
            }
        },
    );
    jobs::run(
        s,
        "profiles",
        |c| async move { c.extensions().await },
        |s, result, _tx| {
            let ps = &mut s.pages.profiles;
            match result {
                Ok(list) => {
                    let mut mcp: Vec<(String, String)> = list
                        .extensions
                        .into_iter()
                        .filter(|e| e.runtime == "mcp")
                        .map(|e| (e.package_ref.id.as_str().to_string(), e.display_name))
                        .collect();
                    mcp.sort_by(|a, b| a.1.cmp(&b.1));
                    ps.catalog.mcp = mcp;
                }
                Err(e) => ps.error = Some(format!("MCP servers: {e}")),
            }
        },
    );
}

/// Every profile id Settings knows (archived ones it lists included).
pub fn known_ids(s: &State) -> Vec<String> {
    s.pages
        .profiles
        .items
        .iter()
        .map(|p| p.profile_id.clone())
        .collect()
}

/// Longest section name the backend takes (`MAX_SECTION_CHARS`).
const MAX_SECTION_CHARS: usize = 40;

/// The sections `profiles` name, each once (its first spelling, matched
/// case-insensitively), in name order. Sections are made by naming them on
/// a profile; there are no presets.
pub fn sections<'a>(profiles: impl IntoIterator<Item = Option<&'a str>>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in profiles.into_iter().flatten() {
        let name = name.trim();
        if !name.is_empty() && !out.iter().any(|s| s.to_lowercase() == name.to_lowercase()) {
            out.push(name.to_string());
        }
    }
    out.sort_by_key(|s| s.to_lowercase());
    out
}

/// What typing `typed` in a profile's Section field saves: nothing when
/// blank, an existing section's own spelling when it names one ("work"
/// joins "Work"), else a new section.
pub fn resolve_section(typed: &str, existing: &[String]) -> Option<String> {
    let typed: String = typed.trim().chars().take(MAX_SECTION_CHARS).collect();
    let typed = typed.trim();
    if typed.is_empty() {
        return None;
    }
    let lower = typed.to_lowercase();
    Some(
        existing
            .iter()
            .find(|s| s.to_lowercase() == lower)
            .cloned()
            .unwrap_or_else(|| typed.to_string()),
    )
}

/// Put profile `id` in `section` (`None`: out of every section) on the
/// server, keeping its other settings as the server has them. The pickers
/// move it at once; a failed save re-reads them.
pub fn set_section(s: &mut State, id: String, section: Option<String>) {
    if let Some(p) = s
        .workspace
        .inbox
        .list
        .profiles
        .iter_mut()
        .find(|p| p.profile_id == id)
    {
        p.section = section.clone();
    }
    jobs::run(
        s,
        "profiles",
        move |c| async move {
            let list = c.profiles().await?;
            let current = list
                .profiles
                .into_iter()
                .find(|p| p.profile_id == id)
                .ok_or_else(|| zlo_client::ClientError::Config(format!("no profile {id}")))?;
            let mut settings = current.settings;
            settings.section = section;
            c.update_profile(&id, &settings).await
        },
        |s, result, tx| {
            tx.animated();
            match result {
                Ok(saved) => {
                    crate::workspace::profiles_changed(
                        s,
                        crate::workspace::ProfileChange::Saved(&saved),
                    );
                    let ps = &mut s.pages.profiles;
                    if let Some(row) = ps
                        .items
                        .iter_mut()
                        .find(|p| p.profile_id == saved.profile_id)
                    {
                        row.settings.section = saved.settings.section.clone();
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "saving a profile's section failed");
                    s.pages.profiles.error = Some(format!("Section not saved: {e}"));
                    crate::workspace::profiles_changed(
                        s,
                        crate::workspace::ProfileChange::Reloaded,
                    );
                }
            }
        },
    );
}

/// The editor's Section field, saved on its own as soon as it is picked or
/// entered (and on Done), so leaving the profile never loses it.
fn save_section(s: &mut State) {
    let ps = &mut s.pages.profiles;
    let Some(id) = ps.selected.clone() else {
        return;
    };
    let section = resolve_section(&ps.section.text, &ps.known_sections());
    ps.section.replace_text(section.clone().unwrap_or_default());
    ps.section_settled();
    let saved = ps
        .selected_profile()
        .and_then(|p| p.settings.section.clone());
    if saved == section {
        return;
    }
    if let Some(row) = ps.items.iter_mut().find(|p| p.profile_id == id) {
        row.settings.section = section.clone();
    }
    set_section(s, id, section);
}

/// Whether `profile` sits in the section tab `section` (`None`: All).
pub fn in_section(profile: Option<&str>, section: Option<&str>) -> bool {
    match section {
        None => true,
        Some(tab) => profile.is_some_and(|p| p.to_lowercase() == tab.to_lowercase()),
    }
}

/// A profile made outside the editor (the pickers' "Add profile") joins
/// Settings' list.
pub fn remember_saved(s: &mut State, saved: &ProfileInfo) {
    let ps = &mut s.pages.profiles;
    if !ps.items.iter().any(|p| p.profile_id == saved.profile_id) {
        ps.items.insert(0, saved.clone());
    }
}

/// Open the editor on `id` (a planet's Settings in Mission Control), as soon
/// as its settings are known.
pub fn edit(s: &mut State, id: String) {
    let ps = &mut s.pages.profiles;
    if ps.items.iter().any(|p| p.profile_id == id) {
        unsaved::leave(s, Leave::Profile(id));
    } else {
        ps.wanted = Some(id);
    }
}

/// Open the editor on a blank profile (the inbox's New profile button).
pub fn new_profile(s: &mut State) {
    unsaved::leave(s, Leave::New);
}

fn select(s: &mut State, id: Option<String>) {
    let ps = &mut s.pages.profiles;
    ps.selected = id;
    ps.open = true;
    ps.confirm_delete = false;
    ps.notice = None;
    ps.menu = None;
    ps.said = None;
    ps.word = TextEdit::default();
    ps.fill();
}

fn save(s: &mut State) {
    let ps = &mut s.pages.profiles;
    if ps.saving || ps.deleting {
        return;
    }
    let settings = ps.settings(ps.selected_profile().map(|p| &p.settings));
    let existing = ps.selected.clone();
    let id = existing.clone().unwrap_or_else(|| ps.new_id());
    if settings.display_name.is_empty() {
        ps.say(Word::Problem("Give it a name first.".into()));
        ps.name.focused = true;
        return;
    }
    ps.saving = true;
    let generation = ps.mutation_gen.bump();
    let (picks, origin) = (ps.picks.clone(), ps.origin.clone());
    let sent = ps.settings(ps.base.as_ref());
    let leaving = match ps.word() {
        Some(Word::Leaving(to)) => Some(to.clone()),
        _ => None,
    };
    jobs::run(
        s,
        "profiles",
        move |c| async move {
            match existing {
                Some(id) => {
                    // Untouched security fields follow the server's current
                    // value, not the one the form opened with.
                    let mut settings = settings;
                    let list = c.profiles().await?;
                    if let Some(current) = list.profiles.iter().find(|p| p.profile_id == id) {
                        picks.keep_untouched(&origin, &mut settings, &current.settings);
                    }
                    c.update_profile(&id, &settings).await
                }
                None => c.create_profile(&id, settings).await,
            }
        },
        move |s, result, tx| {
            // The reply to the person's own action: let it move.
            tx.animated();

            let ps = &mut s.pages.profiles;
            ps.saving = false;
            if ps.mutation_gen != generation {
                return;
            }
            match result {
                Ok(saved) => {
                    crate::workspace::profiles_changed(
                        s,
                        crate::workspace::ProfileChange::Saved(&saved),
                    );
                    let ps = &mut s.pages.profiles;
                    let id = saved.profile_id.clone();
                    match ps.items.iter_mut().find(|p| p.profile_id == id) {
                        Some(row) => *row = saved,
                        None => ps.items.insert(0, saved),
                    }
                    ps.error = None;
                    // Written while it was being saved: that stays, unsaved.
                    if ps.selected.is_some() && ps.settings(ps.base.as_ref()) != sent {
                        ps.said = None;
                        ps.base = ps.selected_profile().map(|p| p.settings.clone());
                        ps.before = sent;
                        return approval_mode_changed(s);
                    }
                    match leaving {
                        Some(to) => unsaved::go(s, to),
                        None => {
                            select(s, Some(id));
                            unsaved::say_saved(s);
                        }
                    }
                    approval_mode_changed(s);
                }
                Err(e) => ps.say(Word::Problem(format!("Not saved. {e}"))),
            }
        },
    );
}

/// Every approval pill reloads.
fn approval_mode_changed(s: &mut State) {
    crate::chat::approval_mode_changed(s);
}

fn delete(s: &mut State) {
    let ps = &mut s.pages.profiles;
    if ps.saving || ps.deleting {
        return;
    }
    let Some(id) = ps.selected.clone() else {
        return;
    };
    ps.confirm_delete = false;
    ps.deleting = true;
    let generation = ps.mutation_gen.bump();
    let job_id = id.clone();
    jobs::run(
        s,
        "profiles",
        move |c| async move { c.delete_profile(&job_id).await },
        move |s, result, tx| {
            // The reply to the person's own action: let it move.
            tx.animated();
            s.pages.profiles.deleting = false;
            if s.pages.profiles.mutation_gen != generation {
                return;
            }
            match result {
                Ok(()) => {
                    crate::workspace::profiles_changed(
                        s,
                        crate::workspace::ProfileChange::Deleted(&id),
                    );
                    s.pages.profiles.items.retain(|p| p.profile_id != id);
                    unsaved::go(s, Leave::List);
                }
                Err(e) => s
                    .pages
                    .profiles
                    .say(Word::Problem(format!("Not archived. {e}"))),
            }
        },
    );
}

fn new_thread(s: &mut State, id: String) {
    jobs::run(
        s,
        "profiles",
        move |c| async move { c.create_profile_thread(&id).await },
        |s, result, _tx| match result {
            Ok(created) => crate::workspace::open_thread(s, created.thread_id),
            Err(e) => s.pages.profiles.error = Some(e.to_string()),
        },
    );
}

fn import(s: &mut State) {
    let ps = &mut s.pages.profiles;
    if ps.importing {
        return;
    }
    ps.importing = true;
    jobs::run(
        s,
        "profiles",
        |c| async move { c.import_hermes_profiles().await },
        |s, result, tx| {
            // The reply to the person's own action: let it move.
            tx.animated();

            let ps = &mut s.pages.profiles;
            ps.importing = false;
            match result {
                Ok(report) => {
                    ps.notice = Some(view::import_summary(&report));
                    ps.error = None;
                    refresh(s);
                    crate::workspace::profiles_changed(
                        s,
                        crate::workspace::ProfileChange::Reloaded,
                    );
                }
                Err(e) => ps.error = Some(e.to_string()),
            }
        },
    );
}

/// Leave the detail view for the list.
fn back(s: &mut State) {
    save_section(s);
    unsaved::leave(s, Leave::List);
}

pub fn view(s: &State, _cx: &mut Cx<State>, k: &Kit, layer: &mut Vec<El>) -> El {
    view::page(s, k, layer)
}
