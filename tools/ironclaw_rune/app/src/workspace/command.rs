//! The command menu (⌘K): one search field over threads, new threads per profile,
//! every settings page and the view actions. Its "New thread in…" view
//! (t3code's) lists the profiles with where they work: the current one
//! first, then pinned ones, then by last use (`inbox::picker::ordered`),
//! with "Add profile" last; the new-thread button opens ⌘K straight on it.
//! A tab strip under the search (All, then each section, ⇥ / ⇧⇥ to move,
//! and "+ New section" to name one) narrows the list to one section; there
//! "Add profiles to Work…" lists the others to put in it, and
//! "Add profile" there makes the new profile in it. The scrim fades in and the card rises
//! a few points into place as it mounts, and both go faster than they came when it
//! closes ([`SCRIM`], [`CARD_RISE`]); one wash glides to the selected row. Rows are
//! keyed by what they open ([`Cmd::key`]), never by position.

use rune::{Color, El, Icon, Key, KeyEvent, ScrollSpec, TextEdit, Transition, Tx, col, el, row};
use rune_kit::{Kit, TextInput};
use zlo_client::history::HistoryHit;
use zlo_client::profiles::DEFAULT_PROFILE_ID;

use super::inbox::picker;
use super::inbox::view::{MARK_SIZE, profile_mark};
use super::ui::{self, XS, t};
use super::{message_search, row_title};
use crate::icons;
use crate::state::{Page, State};

const ROW_H: f32 = 36.;
/// The list's inset around its rows (each line's sides, the first line's
/// top, the last line's bottom).
const LINE_INSET: f32 = 4.;
/// The "In messages" section header above the message hits.
const HEADER_H: f32 = 28.;
/// Message hits shown: threads, and hits per thread.
const MESSAGE_THREADS: usize = 8;
const HITS_PER_THREAD: usize = 2;
const LIST_MAX_H: f32 = 380.;
const RESULTS: usize = 60;
/// How far below its place the card starts as it opens.
const CARD_RISE: f32 = 8.;

/// The scrim's presence: a plain fade (Rune's default 0.2 s in, 0.15 s out).
fn scrim_transition() -> Transition {
    Transition::opacity()
}

#[derive(Clone, PartialEq)]
enum Cmd {
    Thread(String),
    /// A Mission Control project, on the map or settled (by its thread).
    Project(String),
    /// A history-search hit: open the thread at the message.
    Message {
        thread_id: String,
        message_id: String,
    },
    NewThread(String),
    /// Open the "New thread in…" view.
    NewThreadIn,
    /// Pick a folder and make a profile for it.
    AddProfile,
    /// On a section tab: list the profiles outside it, to add them.
    PickForSection,
    /// Put this profile in the open section tab.
    AddToSection(String),
    Page(Page),
    /// One setting on a settings page (`settings_nav`): opens its page.
    Setting(Page, &'static str),
    Scheme(&'static str),
    StatusBar,
    ToggleScheme,
    Tune,
    /// Every key of Mission Control (`mission::keys`).
    Keys,
    Browser,
    Triage,
}

impl Cmd {
    /// The entry's identity, for its row's key: the same entry keeps its
    /// row (and its wash's spring) as the list filters and reorders.
    fn key(&self) -> String {
        match self {
            Cmd::Thread(id) => format!("thread:{id}"),
            Cmd::Project(id) => format!("project:{id}"),
            Cmd::Message { message_id, .. } => format!("message:{message_id}"),
            Cmd::NewThread(profile) => format!("new:{profile}"),
            Cmd::NewThreadIn => "new-thread-in".into(),
            Cmd::AddProfile => "add-profile".into(),
            Cmd::PickForSection => "pick-for-section".into(),
            Cmd::AddToSection(id) => format!("add-to-section:{id}"),
            Cmd::Page(page) => format!("page:{page:?}"),
            Cmd::Setting(page, name) => format!("setting:{page:?}:{name}"),
            Cmd::Scheme(value) => format!("scheme:{value}"),
            Cmd::StatusBar => "status-bar".into(),
            Cmd::ToggleScheme => "toggle-scheme".into(),
            Cmd::Tune => "tune".into(),
            Cmd::Browser => "browser".into(),
            Cmd::Keys => "keys".into(),
            Cmd::Triage => "triage".into(),
        }
    }
}

/// A list line's key: `cmdk-line-` plus its entry's identity.
fn line_key(e: &Entry) -> String {
    format!("cmdk-line-{}", e.cmd.key())
}

#[derive(Clone)]
struct Entry {
    cmd: Cmd,
    icon: &'static Icon,
    title: String,
    /// Right-hand hint: the kind of entry, or its shortcut.
    hint: String,
    /// Message hits draw their snippet in place of the title.
    hit: Option<HistoryHit>,
    /// A profile row draws the profile's mark in place of the glyph, and
    /// its pin: `(profile id, display name)`.
    profile: Option<(String, String)>,
}

impl Entry {
    fn new(
        cmd: Cmd,
        icon: &'static Icon,
        title: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            cmd,
            icon,
            title: title.into(),
            hint: hint.into(),
            hit: None,
            profile: None,
        }
    }
}

/// Which list the menu shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Mode {
    /// Everything: threads, settings, actions.
    Root,
    /// The profiles a new thread can start in. `direct` when the menu
    /// opened on it (Escape closes) rather than from the root (Escape goes
    /// back).
    NewThreadIn { direct: bool },
}

pub struct CommandMenu {
    pub input: TextEdit,
    pub(super) selected: usize,
    /// Bumped per open, so every open replays the entrance.
    pub(super) opened: u64,
    pub(super) mode: Mode,
    /// The profile order frozen when "New thread in…" opened, so pinning
    /// a row never moves it.
    order: Vec<String>,
    /// The section tab "New thread in…" shows; `None` is All.
    section: Option<String>,
    /// "+ New section" is open: the name being typed.
    naming: Option<TextEdit>,
    /// The section tab lists the profiles outside it, to add them.
    adding: bool,
}

impl CommandMenu {
    /// A root menu holding `text`, `selected` highlighted (scenes, tests).
    pub(super) fn root(text: &str, selected: usize, opened: u64) -> Self {
        Self {
            input: TextEdit::new(text),
            selected,
            opened,
            mode: Mode::Root,
            order: Vec::new(),
            section: None,
            naming: None,
            adding: false,
        }
    }
}

impl CommandMenu {
    /// Scenes: open the section tab `section`.
    pub(super) fn fixture_section(&mut self, section: &str) {
        self.section = Some(section.into());
    }
}

/// ⌘K: open the menu, or close it when open.
pub(super) fn toggle(s: &mut State) {
    if s.workspace.command.take().is_some() {
        return;
    }
    open(s, Mode::Root);
}

/// The new-thread button and ⌘N with profiles to choose from: ⌘K on
/// "New thread in…".
pub(in crate::workspace) fn open_new_thread_in(s: &mut State) {
    open(s, Mode::NewThreadIn { direct: true });
}

/// Whether the menu is open on "New thread in…".
pub(in crate::workspace) fn is_new_thread_in(s: &State) -> bool {
    s.workspace
        .command
        .as_ref()
        .is_some_and(|m| matches!(m.mode, Mode::NewThreadIn { .. }))
}

fn open(s: &mut State, mode: Mode) {
    let mut input = TextEdit::new("");
    input.focused = true;
    s.workspace.command_opens += 1;
    let order = profile_order(s);
    s.workspace.command = Some(CommandMenu {
        input,
        selected: 0,
        opened: s.workspace.command_opens,
        mode,
        order,
        section: None,
        naming: None,
        adding: false,
    });
}

fn profile_order(s: &State) -> Vec<String> {
    picker::ordered(s)
        .into_iter()
        .map(|p| p.profile_id)
        .collect()
}

/// Switch the open menu to `mode`, with a clean field.
fn enter(s: &mut State, mode: Mode) {
    let order = profile_order(s);
    if let Some(menu) = s.workspace.command.as_mut() {
        menu.mode = mode;
        menu.selected = 0;
        menu.input.replace_text("");
        menu.input.focused = true;
        menu.order = order;
        menu.section = None;
        menu.naming = None;
        menu.adding = false;
    }
}

/// The section tabs after All: every section a profile names, and the
/// ones made here that no profile is in yet.
fn section_tabs(s: &State) -> Vec<String> {
    crate::pages::profiles::sections(
        s.workspace
            .inbox
            .list
            .profiles
            .iter()
            .map(|p| p.section.as_deref())
            .chain(s.prefs.profile_sections.iter().map(|n| Some(n.as_str()))),
    )
}

/// The open menu, made blank if none is (the text fields' edit targets).
fn menu_mut(s: &mut State) -> &mut CommandMenu {
    s.workspace.command.get_or_insert_with(|| CommandMenu {
        input: TextEdit::new(""),
        selected: 0,
        opened: 0,
        mode: Mode::Root,
        order: Vec::new(),
        section: None,
        naming: None,
        adding: false,
    })
}

/// "+ New section": type its name in the strip.
fn start_naming(s: &mut State) {
    if let Some(menu) = s.workspace.command.as_mut() {
        let mut edit = TextEdit::new("");
        edit.focused = true;
        menu.naming = Some(edit);
        menu.input.focused = false;
    }
}

fn stop_naming(s: &mut State) {
    if let Some(menu) = s.workspace.command.as_mut() {
        menu.naming = None;
        menu.input.focused = true;
    }
}

/// Make the typed section (joining an existing one whatever its case) and
/// open its tab; a section no profile is in yet opens on adding them.
fn create_section(s: &mut State) {
    let tabs = section_tabs(s);
    let typed = s
        .workspace
        .command
        .as_ref()
        .and_then(|m| m.naming.as_ref())
        .map(|e| e.text.clone())
        .unwrap_or_default();
    let Some(name) = crate::pages::profiles::resolve_section(&typed, &tabs) else {
        stop_naming(s);
        return;
    };
    if !tabs.contains(&name) {
        let made = name.clone();
        s.update_prefs(|p| p.profile_sections.push(made));
    }
    let empty = !s
        .workspace
        .inbox
        .list
        .profiles
        .iter()
        .any(|p| crate::pages::profiles::in_section(p.section.as_deref(), Some(&name)));
    stop_naming(s);
    if let Some(menu) = s.workspace.command.as_mut() {
        menu.section = Some(name);
        menu.adding = empty;
        menu.selected = 0;
        menu.input.replace_text("");
    }
}

/// The open section tab, while it still names a section (a tab whose last
/// profile left shows All).
fn active_section(s: &State, menu: &CommandMenu) -> Option<String> {
    let tab = menu.section.as_deref()?;
    section_tabs(s)
        .into_iter()
        .find(|t| t.to_lowercase() == tab.to_lowercase())
}

/// Show the section tab `delta` steps along (All, then the sections,
/// wrapping).
fn step_section(s: &mut State, delta: isize) {
    let tabs = section_tabs(s);
    let Some(menu) = s.workspace.command.as_ref() else {
        return;
    };
    if tabs.is_empty() {
        return;
    }
    let at = active_section(s, menu)
        .and_then(|a| tabs.iter().position(|t| *t == a))
        .map_or(0, |i| i + 1);
    let next = (at as isize + delta).rem_euclid(tabs.len() as isize + 1) as usize;
    let section = next.checked_sub(1).and_then(|i| tabs.get(i).cloned());
    show_section(s, section);
}

fn show_section(s: &mut State, section: Option<String>) {
    if let Some(menu) = s.workspace.command.as_mut() {
        menu.section = section;
        menu.selected = 0;
        menu.adding = false;
    }
}

/// "New thread in…": the profiles in the frozen order, each with where it
/// works, then "Add profile".
fn profile_entries(s: &State, menu: &CommandMenu) -> Vec<Entry> {
    let current = picker::current_profile(s);
    let list = s.workspace.inbox.list.profiles.clone();
    let all = if list.is_empty() {
        picker::ordered(s)
    } else {
        picker::in_order(list, &menu.order)
    };
    let query = menu.input.text.trim();
    let section = active_section(s, menu);
    if let Some(name) = section.as_deref().filter(|_| menu.adding) {
        return all
            .into_iter()
            .filter(|p| !crate::pages::profiles::in_section(p.section.as_deref(), Some(name)))
            .filter(|p| picker::matches(p, query))
            .map(|p| {
                let hint = match &p.section {
                    Some(other) => format!("In {other} · move to {name}"),
                    None => format!("Add to {name}"),
                };
                let mut e = Entry::new(
                    Cmd::AddToSection(p.profile_id.clone()),
                    &icons::PLUS,
                    p.display_name.clone(),
                    hint,
                );
                e.profile = Some((p.profile_id, p.display_name));
                e
            })
            .collect();
    }
    let mut out: Vec<Entry> = all
        .into_iter()
        .filter(|p| crate::pages::profiles::in_section(p.section.as_deref(), section.as_deref()))
        .filter(|p| picker::matches(p, query))
        .map(|p| {
            let folder = p.folder.as_deref().map(picker::short_folder);
            let hint = match (p.profile_id == current, folder) {
                (true, Some(f)) => format!("Current · {f}"),
                (true, None) => "Current".into(),
                (false, Some(f)) => f,
                (false, None) => String::new(),
            };
            let mut e = Entry::new(
                Cmd::NewThread(p.profile_id.clone()),
                &icons::PLUS,
                p.display_name.clone(),
                hint,
            );
            e.profile = Some((p.profile_id, p.display_name));
            e
        })
        .collect();
    if let Some(name) = section.as_deref().filter(|_| query.is_empty()) {
        out.push(Entry::new(
            Cmd::PickForSection,
            &icons::PLUS,
            format!("Add profiles to {name}…"),
            "From your other profiles",
        ));
    }
    if query.is_empty() && picker::can_add_profile(s) {
        out.push(Entry::new(
            Cmd::AddProfile,
            &icons::FOLDER_PLUS,
            match &section {
                Some(name) => format!("New profile in {name}…"),
                None => "Add profile…".into(),
            },
            "Pick a folder",
        ));
    }
    out
}

fn entries(s: &State) -> Vec<Entry> {
    let mut out = Vec::new();
    let list = &s.workspace.inbox.list;
    out.push(Entry::new(
        Cmd::NewThreadIn,
        &icons::SQUARE_PEN,
        "New thread in…",
        zlo_client::mac_or!("⌘N", "Ctrl+N"),
    ));
    // Every profile is searchable from the root too (t3code's project
    // results); unsearched, "New thread in…" stands for them.
    let typed = s
        .workspace
        .command
        .as_ref()
        .is_some_and(|m| !m.input.text.trim().is_empty());
    if typed {
        let mut profiles: Vec<(String, String)> = list
            .profiles
            .iter()
            .map(|p| (p.profile_id.clone(), p.display_name.clone()))
            .collect();
        if profiles.is_empty() {
            profiles.push((DEFAULT_PROFILE_ID.into(), "Default".into()));
        }
        for (id, name) in profiles {
            let mut e = Entry::new(
                Cmd::NewThread(id.clone()),
                &icons::PLUS,
                format!("New thread in {name}"),
                "New thread",
            );
            e.profile = Some((id, name));
            out.push(e);
        }
    }
    // Each thing is listed once: from Mission Control as the map has it,
    // elsewhere as the thread it is.
    let garden = s.page == Page::Mission;
    let mut mapped = if typed || garden {
        crate::mission::command_entries(s)
    } else {
        Vec::new()
    };
    let mut rows: Vec<_> = list.rows.iter().collect();
    // What went on elsewhere is listed from there, not as the copy it left.
    rows.retain(|r| {
        r.moved_to.is_none() || mapped.iter().all(|(_, title, _)| *title != row_title(r))
    });
    if garden {
        rows.retain(|r| mapped.iter().all(|(id, ..)| *id != r.thread_id));
    } else {
        mapped.retain(|(id, ..)| rows.iter().all(|r| *id != r.thread_id));
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.last_activity_at));
    let nova = s.mission.store.map.nova_thread_id.as_deref();
    for r in rows {
        let profile = list
            .profiles
            .iter()
            .find(|p| p.profile_id == r.profile_id)
            .map(|p| p.display_name.clone());
        out.push(Entry {
            cmd: Cmd::Thread(r.thread_id.clone()),
            icon: &icons::INBOX,
            title: row_title(r).to_string(),
            hint: match profile {
                Some(profile) => {
                    let ago = crate::mission::ago(s, r.last_activity_at);
                    format!("{ago} · {profile}")
                }
                None if nova == Some(r.thread_id.as_str()) => "Nova".into(),
                None => "Thread".into(),
            },
            hit: None,
            profile: None,
        });
    }
    // Mission Control's projects, and the settled work its search found.
    for (thread_id, title, hint) in mapped {
        let file = thread_id.starts_with(crate::mission::FILE);
        out.push(Entry::new(
            Cmd::Project(thread_id),
            if file {
                &icons::FILE_TEXT
            } else {
                &icons::TARGET
            },
            title,
            hint,
        ));
    }
    for (page, icon, label) in super::settings_pages(s) {
        out.push(Entry {
            cmd: Cmd::Page(page),
            icon,
            title: label.into(),
            hint: "Settings".into(),
            hit: None,
            profile: None,
        });
    }
    // Typed, every single setting finds its page too ("Wallpaper" →
    // Appearance); unsearched, the pages stand for them.
    if typed {
        for (setting, page) in super::settings_nav::all_settings(s) {
            out.push(Entry {
                cmd: Cmd::Setting(page.page, setting),
                icon: page.icon,
                title: setting.into(),
                hint: format!("Settings › {}", page.label),
                hit: None,
                profile: None,
            });
        }
    }
    for (value, icon, label) in [
        ("system", &icons::SETTINGS_2, "Theme: System"),
        ("light", &icons::SUN, "Theme: Light"),
        ("dark", &icons::MOON, "Theme: Dark"),
    ] {
        if s.prefs.scheme != value {
            out.push(Entry {
                cmd: Cmd::Scheme(value),
                icon,
                title: label.into(),
                hint: "Appearance".into(),
                hit: None,
                profile: None,
            });
        }
    }
    out.push(Entry {
        cmd: Cmd::StatusBar,
        icon: &icons::PANEL_BOTTOM,
        title: "Toggle status bar".into(),
        hint: zlo_client::mac_or!("⇧⌘S", "Ctrl+Shift+S").into(),
        hit: None,
        profile: None,
    });
    out.push(Entry {
        cmd: Cmd::ToggleScheme,
        icon: &icons::PALETTE,
        title: "Toggle light and dark".into(),
        hint: zlo_client::mac_or!("⇧⌘Y", "Ctrl+Shift+Y").into(),
        hit: None,
        profile: None,
    });
    out.push(Entry {
        cmd: Cmd::Tune,
        icon: &icons::SLIDERS_HORIZONTAL,
        title: "Tune motion".into(),
        hint: zlo_client::mac_or!("⌃⌥⌘K", "Ctrl+Alt+K").into(),
        hit: None,
        profile: None,
    });
    out.push(Entry {
        cmd: Cmd::Keys,
        icon: &icons::KEYBOARD,
        title: "Show every key of Mission Control".into(),
        hint: "?".into(),
        hit: None,
        profile: None,
    });
    out.push(Entry {
        cmd: Cmd::Browser,
        icon: &icons::GLOBE,
        title: "Open the web UI in the browser".into(),
        hint: "Action".into(),
        hit: None,
        profile: None,
    });
    out.push(Entry {
        cmd: Cmd::Triage,
        icon: &icons::CIRCLE_ALERT,
        title: "Triage an issue".into(),
        hint: "Help".into(),
        hit: None,
        profile: None,
    });
    out
}

/// How far a single setting's entry ranks under any other entry with the
/// same score (a word-start match is worth 500).
const SETTING_PENALTY: i32 = 600;

/// Entries matching the query, best first. An empty query keeps the natural
/// order: new thread, recent threads, settings, actions.
fn matches(s: &State) -> Vec<Entry> {
    if let Some(menu) = s.workspace.command.as_ref()
        && menu.mode != Mode::Root
    {
        return profile_entries(s, menu);
    }
    let query = s
        .workspace
        .command
        .as_ref()
        .map(|m| m.input.text.trim().to_lowercase())
        .unwrap_or_default();
    let all = entries(s);
    if query.is_empty() {
        return all.into_iter().take(RESULTS).collect();
    }
    let mut scored: Vec<(i32, Entry)> = all
        .into_iter()
        .filter_map(|e| {
            // A setting ranks under a page, thread or action that matches
            // as well: "status bar" still toggles the bar first.
            let penalty = if matches!(e.cmd, Cmd::Setting(..)) {
                SETTING_PENALTY
            } else {
                0
            };
            score(&query, &e.title.to_lowercase()).map(|sc| (sc - penalty, e))
        })
        .collect();
    scored.sort_by_key(|(sc, _)| std::cmp::Reverse(*sc));
    let mut out: Vec<Entry> = scored.into_iter().take(RESULTS).map(|(_, e)| e).collect();
    out.extend(message_entries(s, &query));
    out
}

/// The "In messages" section: snippet rows from the message search.
fn message_entries(s: &State, query: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    for thread in s
        .workspace
        .message_search
        .results(query)
        .iter()
        .take(MESSAGE_THREADS)
    {
        let title = thread
            .title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| "Conversation".into());
        let hint = match message_search::origin_label(thread.origin) {
            Some(origin) => format!("{origin} · {title}"),
            None => title,
        };
        for hit in thread.hits.iter().take(HITS_PER_THREAD) {
            out.push(Entry {
                cmd: Cmd::Message {
                    thread_id: hit.thread_id.clone(),
                    message_id: hit.message_id.clone(),
                },
                icon: &icons::MESSAGES_SQUARE,
                title: hit.snippet.clone(),
                hint: hint.clone(),
                hit: Some(hit.clone()),
                profile: None,
            });
        }
    }
    out
}

fn move_selection(s: &mut State, delta: isize, tx: &mut Tx) {
    let entries = matches(s);
    let count = entries.len();
    if let Some(menu) = s.workspace.command.as_mut()
        && count > 0
    {
        menu.selected = (menu.selected as isize + delta).rem_euclid(count as isize) as usize;
        if let Some(e) = entries.get(menu.selected) {
            tx.scroll_into_view(line_key(e));
        }
    }
}

fn run_selected(s: &mut State, tx: &mut Tx) {
    let Some(selected) = s.workspace.command.as_ref().map(|m| m.selected) else {
        return;
    };
    // Clamped as the highlight is drawn: a list that shrank under it runs
    // the row shown highlighted.
    let entries = matches(s);
    let selected = selected.min(entries.len().saturating_sub(1));
    if let Some(entry) = entries.into_iter().nth(selected) {
        run(s, entry.cmd, tx);
    }
}

fn run(s: &mut State, cmd: Cmd, tx: &mut Tx) {
    if cmd == Cmd::NewThreadIn {
        enter(s, Mode::NewThreadIn { direct: false });
        return;
    }
    let section = s
        .workspace
        .command
        .as_ref()
        .and_then(|m| active_section(s, m));
    match &cmd {
        Cmd::PickForSection => {
            if let Some(menu) = s.workspace.command.as_mut() {
                menu.adding = true;
                menu.selected = 0;
                menu.input.replace_text("");
            }
            return;
        }
        // The menu stays open: add several, Esc when done.
        Cmd::AddToSection(id) => {
            if section.is_some() {
                crate::pages::profiles::set_section(s, id.clone(), section);
            }
            return;
        }
        _ => {}
    }
    s.workspace.command = None;
    match cmd {
        Cmd::NewThreadIn => {}
        Cmd::AddProfile => picker::add_profile(s, section, tx),
        Cmd::PickForSection | Cmd::AddToSection(_) => {}
        Cmd::Thread(id) => super::open_thread(s, id),
        Cmd::Project(id) => crate::mission::open_from_command(s, &id, tx),
        Cmd::Message {
            thread_id,
            message_id,
        } => super::open_thread_at(s, thread_id, message_id),
        Cmd::NewThread(profile) => super::start_in_profile(s, profile),
        Cmd::Page(page) => super::show(s, page),
        Cmd::Setting(page, setting) => super::settings_nav::open(s, page, Some(setting), tx),
        Cmd::Scheme(value) => {
            crate::design::motion::color_morph(tx);
            s.update_prefs(|p| p.scheme = value.into());
            crate::design::look::reload(s);
        }
        Cmd::StatusBar => super::toggle_status_bar(s),
        Cmd::ToggleScheme => super::toggle_scheme(s, tx),
        Cmd::Tune => crate::design::tune::toggle(s, tx),
        Cmd::Browser => super::open_in_browser(s, tx),
        Cmd::Keys => crate::mission::keys::show(s, tx),
        Cmd::Triage => super::triage::start(s),
    }
}

fn on_input_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let mode = s.workspace.command.as_ref().map(|m| m.mode);
    match ev.key {
        Key::Escape if s.workspace.command.as_ref().is_some_and(|m| m.adding) => {
            if let Some(menu) = s.workspace.command.as_mut() {
                menu.adding = false;
                menu.selected = 0;
                menu.input.replace_text("");
            }
        }
        Key::Escape => match mode {
            Some(Mode::NewThreadIn { direct: false }) => enter(s, Mode::Root),
            _ => s.workspace.command = None,
        },
        Key::Up => move_selection(s, -1, tx),
        Key::Down => move_selection(s, 1, tx),
        Key::Tab
            if matches!(mode, Some(Mode::NewThreadIn { .. })) && !section_tabs(s).is_empty() =>
        {
            step_section(s, if ev.mods.shift { -1 } else { 1 });
        }
        _ if matches!(mode, Some(Mode::NewThreadIn { .. })) && picker::is_pin_chord(ev) => {
            let selected = s.workspace.command.as_ref().map_or(0, |m| m.selected);
            let entries = matches(s);
            let selected = selected.min(entries.len().saturating_sub(1));
            if let Some((id, _)) = entries.into_iter().nth(selected).and_then(|e| e.profile) {
                picker::toggle_pin(s, &id);
            }
        }
        _ => return false,
    }
    true
}

fn input_changed(s: &mut State) {
    let Some(menu) = s.workspace.command.as_mut() else {
        return;
    };
    menu.selected = 0;
    // "New thread in…" lists profiles only: no history search behind it.
    if menu.mode != Mode::Root {
        return;
    }
    let query = menu.input.text.clone();
    message_search::search(s, &query);
    // Settled work is looked up in the ledgers, as messages are in history.
    crate::mission::command_search(s, &query);
}

/// The open menu, pushed into `layer`.
pub(super) fn view(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let Some(menu) = s.workspace.command.as_ref() else {
        return;
    };
    let p = &s.palette;
    let entries = matches(s);
    let in_profiles = menu.mode != Mode::Root;
    let typed = menu.input.text.clone();
    let indexing =
        !in_profiles && !typed.trim().is_empty() && s.workspace.message_search.indexing(&typed);
    let selected = menu.selected.min(entries.len().saturating_sub(1));
    let first_message = entries.iter().position(|e| e.hit.is_some());
    let empty = entries.is_empty();

    // Every thread is an entry: the list builds only the rows near its
    // viewport (Rune virtual rows), each keyed by what it opens.
    let count = entries.len();
    let entries = std::rc::Rc::new(entries);
    let keys = entries.clone();
    // The selection is one pill gliding behind the rows (arrowing slides
    // it); virtual rows hold no other children, so it sits beside them.
    let pill = (!empty)
        .then(|| selected_top(selected, first_message))
        .and_then(|top| {
            crate::design::kit::slide_pill_sized(s, "cmdk-pill", Some(top), ROW_H).map(|pill| {
                pill.pin(Some(LINE_INSET), Some(top), Some(LINE_INSET), None)
                    .fill(p.active)
            })
        });
    let list = col()
        .key("cmdk-list")
        .w_full()
        .max_h(LIST_MAX_H)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col().key("cmdk-body").w_full().children(pill).child(
                col()
                    .key("cmdk-rows")
                    .w_full()
                    .growth(rune::GrowthSpec::default())
                    .whole_rows()
                    .virtual_rows(
                        count,
                        ROW_H,
                        move |_: &State, ix| match keys.get(ix) {
                            Some(e) => line_key(e).into(),
                            None => format!("cmdk-line-{ix}").into(),
                        },
                        move |s: &State, ix| {
                            let mut line = col().w_full().px(LINE_INSET);
                            if ix == 0 {
                                line = line.pt(LINE_INSET);
                            }
                            if ix + 1 == count {
                                line = line.pb(LINE_INSET);
                            }
                            let Some(e) = entries.get(ix) else {
                                return line;
                            };
                            if Some(ix) == first_message {
                                line = line.child(messages_header(&s.palette, indexing));
                            }
                            line.child(entry_row(s, ix, e, ix == selected))
                        },
                    ),
            ),
        );
    let list = crate::design::look::scroll_bar(list);
    let input = TextInput::new(&menu.input)
        .width(None)
        .placeholder(if menu.adding {
            "Search profiles to add…"
        } else if in_profiles {
            "Search profiles…"
        } else {
            "Search threads, messages, settings and actions"
        })
        .plain()
        .on_edit(|s: &mut State| &mut menu_mut(s).input)
        .on_change(|s: &mut State, _| input_changed(s))
        .on_key(on_input_key)
        .on_submit(run_selected)
        .build(k);
    let mut footer = row()
        .h(30.)
        .px(16.)
        .gap(16.)
        .center_y()
        .child(t("↑↓ move", XS, p.text_faint))
        .child(t(
            if menu.adding {
                "↵ add"
            } else if in_profiles {
                "↵ start"
            } else {
                "↵ open"
            },
            XS,
            p.text_faint,
        ))
        .children((in_profiles && !menu.adding).then(|| {
            t(
                zlo_client::mac_or!("⇧⌘P pin", "Ctrl+Shift+P pin"),
                XS,
                p.text_faint,
            )
        }))
        .children(
            (in_profiles && !section_tabs(s).is_empty()).then(|| t("⇥ section", XS, p.text_faint)),
        )
        .child(t(
            if menu.adding || matches!(menu.mode, Mode::NewThreadIn { direct: false }) {
                "esc back"
            } else {
                "esc close"
            },
            XS,
            p.text_faint,
        ));
    if indexing {
        footer = footer.child(el().grow(1.0)).child(searching_line(p));
    }
    let mut card = col()
        .w(600.)
        .clip_rounded(crate::design::PANEL_RADIUS)
        // A press on a row (or a profile's pin) leaves the keys with the
        // search field: typing, arrows and Enter go on working.
        .preserve_focus_on_press(true)
        .child(
            row()
                .h(52.)
                .px(16.)
                .gap(12.)
                .center_y()
                .child(ui::glyph(
                    if in_profiles {
                        &icons::SQUARE_PEN
                    } else {
                        &icons::SEARCH
                    },
                    16.,
                    p.text_muted,
                ))
                .children(in_profiles.then(|| {
                    // t3code's addon: the view's name, a quiet chip.
                    row()
                        .key("cmdk-mode")
                        .h(22.)
                        .px(8.)
                        .center_y()
                        .radius(6.)
                        .fill(p.hover)
                        .child(t("New thread in", XS, p.text_muted))
                }))
                .child(el().grow(1.0).min_w(0.0).child(input)),
        )
        .children(in_profiles.then(|| section_strip(s, k, menu)))
        .child(ui::rule(p))
        .child(list);
    if empty {
        card = card.child(el().padding(24.).child(t(
            if in_profiles {
                if menu.adding {
                    "Every profile is already in this section."
                } else {
                    "No matching profiles."
                }
            } else {
                "Nothing matches"
            },
            ui::SM,
            p.text_muted,
        )));
    }
    card = card.child(ui::rule(p)).child(footer);
    // The scrim and the card are separate layer entries: an element that
    // mounts with its parent rides the parent's entrance, so a card inside
    // the scrim would only fade with it, never rise on its own.
    layer.push(
        el().key(format!("cmdk-{}", menu.opened))
            .pin(Some(0.), Some(0.), Some(0.), Some(0.))
            .fill(Color::BLACK.alpha(0.22))
            .transition(scrim_transition()),
    );
    layer.push(
        row()
            .key(format!("cmdk-rise-{}", menu.opened))
            .pin(Some(0.), Some(96.), Some(0.), None)
            .justify_center()
            .transition(crate::design::motion::pop(CARD_RISE))
            .child(
                // A press outside the card (on the scrim) closes it, as Esc.
                crate::design::kit::compact::panel_surface(p, card)
                    .key("cmdk-card")
                    .modal(true, |s: &mut State| s.workspace.command = None),
            ),
    );
}

/// The section tabs under the search: All, each section, then "+ New
/// section" (a name field while it is open).
fn section_strip(s: &State, k: &Kit, menu: &CommandMenu) -> El {
    let tabs = section_tabs(s);
    let p = &s.palette;
    let active = active_section(s, menu);
    let tab = |label: String, section: Option<String>| {
        let on = active == section;
        let key = section
            .as_deref()
            .map_or_else(|| "all".to_string(), str::to_lowercase);
        row()
            .key(format!("cmdk-section-{key}"))
            .role("tab")
            .label(label.clone())
            .h(26.)
            .px(10.)
            .center_y()
            .radius(6.)
            .cursor(rune::Cursor::Pointer)
            .fill(if on { p.active } else { Color::TRANSPARENT })
            .hover(crate::design::kit::hover_wash(p))
            .on_press(move |s: &mut State| show_section(s, section.clone()))
            .child(t(label, 13., if on { p.text } else { p.text_muted }))
    };
    let mut strip = row()
        .key("cmdk-sections")
        .w_full()
        .h(38.)
        .px(12.)
        .gap(2.)
        .center_y()
        .scroll_x()
        .child(tab("All".into(), None));
    for name in tabs {
        strip = strip.child(tab(name.clone(), Some(name)));
    }
    let new = match &menu.naming {
        Some(edit) => el().key("cmdk-section-name").w(170.).child(
            TextInput::new(edit)
                .width(Some(170.))
                .placeholder("Section name, then ↵")
                .label("New section name")
                .on_edit(|s: &mut State| {
                    menu_mut(s).naming.get_or_insert_with(|| TextEdit::new(""))
                })
                .on_key(|s: &mut State, ev: &KeyEvent, _: &mut Tx| {
                    if ev.key == Key::Escape {
                        stop_naming(s);
                        return true;
                    }
                    false
                })
                .on_submit(|s: &mut State, _: &mut Tx| create_section(s))
                .build(k),
        ),
        None => row()
            .key("cmdk-section-new")
            .role("button")
            .label("New section")
            .h(26.)
            .px(10.)
            .gap(4.)
            .center_y()
            .radius(6.)
            .cursor(rune::Cursor::Pointer)
            .hover(crate::design::kit::hover_wash(p))
            .on_press(start_naming)
            .child(ui::glyph(&icons::PLUS, 12., p.text_faint))
            .child(t("New section", 13., p.text_faint)),
    };
    strip.child(new)
}

/// Where row `ix` sits in the list's content: the top inset, the rows
/// above it, and the "In messages" header once past the first message hit.
fn selected_top(ix: usize, first_message: Option<usize>) -> f32 {
    let header = if first_message.is_some_and(|f| ix >= f) {
        HEADER_H
    } else {
        0.
    };
    LINE_INSET + ix as f32 * ROW_H + header
}

/// "Searching older chats…" in the footer, breathing on the small loaders'
/// 15 fps clock while the index catches up (still under Reduce Motion).
fn searching_line(p: &crate::design::Palette) -> El {
    t("Searching older chats…", XS, p.text_faint)
        .key("cmdk-searching")
        .cycle(crate::design::kit::loops::breathe(
            1.2,
            0.,
            &crate::design::kit::loops::BREATH_55,
        ))
}

/// "In messages" over the first message hit.
fn messages_header(p: &crate::design::Palette, indexing: bool) -> El {
    row()
        .key("cmdk-messages")
        .h(HEADER_H)
        .px(12.)
        .pb(4.)
        .items_end()
        .child(t(
            if indexing {
                "In messages · indexing older chats…"
            } else {
                "In messages"
            },
            XS,
            p.text_faint,
        ))
}

/// One entry: its glyph (a profile's mark), its title (a message hit's
/// snippet), its hint, and a profile's pin.
fn entry_row(s: &State, ix: usize, e: &Entry, on: bool) -> El {
    let p = &s.palette;
    let label = match &e.hit {
        Some(hit) => message_search::snippet_text(p, hit, 13.).truncate(),
        None => t(
            e.title.clone(),
            13.,
            if on { p.text } else { p.text.alpha(0.82) },
        )
        .truncate(),
    };
    let cmd = e.cmd.clone();
    row()
        .key(format!("cmdk-row-{}", e.cmd.key()))
        .role("option")
        .h(ROW_H)
        .px(12.)
        .gap(12.)
        .center_y()
        .radius(8.)
        .cursor(rune::Cursor::Pointer)
        .on_hover(move |s: &mut State| {
            if let Some(m) = s.workspace.command.as_mut()
                && m.selected != ix
            {
                m.selected = ix;
            }
        })
        .on_press(move |s: &mut State, tx: &mut Tx| run(s, cmd.clone(), tx))
        .child(match &e.profile {
            Some((id, name)) => el().size(MARK_SIZE, MARK_SIZE).center().child(profile_mark(
                s,
                &s.onboarding.computer.key(),
                id,
                name,
            )),
            None => ui::glyph(e.icon, 16., if on { p.text } else { p.text_muted }),
        })
        .child(el().grow(1.0).min_w(0.0).child(label))
        .child(
            el().max_w(260.)
                .child(t(e.hint.clone(), XS, p.text_faint).truncate()),
        )
        .children(
            e.profile
                .as_ref()
                .filter(|_| {
                    s.workspace
                        .command
                        .as_ref()
                        .is_some_and(|m| m.mode != Mode::Root && !m.adding)
                })
                .map(|(id, name)| {
                    picker::pin_button(
                        p,
                        format!("cmdk-pin-{id}"),
                        id,
                        name,
                        picker::is_pinned(s, id),
                        on,
                    )
                }),
        )
}

/// How well `text` answers `query`, both in lower case; `None` when it does
/// not. The words as typed come first, at the start of a word before inside
/// one. Then what was only begun or mistyped: the first letters of words
/// ("ntg": New thread in Garden), or one with a letter left out ("setings").
/// Letters that merely occur somewhere in that order are no match.
pub(super) fn score(query: &str, text: &str) -> Option<i32> {
    if let Some(at) = text.find(query) {
        let word = at == 0 || !text[..at].ends_with(char::is_alphanumeric);
        return Some(1_000 - at as i32 + if word { 500 } else { 0 });
    }
    // Several words each count, in whatever order they come to mind.
    let mut words = query.split_whitespace().peekable();
    let first = words.next()?;
    if words.peek().is_some() {
        let (mut sum, mut n) = (score(first, text)?, 1);
        for word in words {
            sum += score(word, text)?;
            n += 1;
        }
        return Some(sum / n - 1);
    }
    /// A letter next to the one before it, one that starts a word, and the
    /// one leap inside a word.
    const NEXT: i32 = 8;
    const START: i32 = 6;
    const LEAP: i32 = 1;
    let text: Vec<char> = text.chars().collect();
    let starts =
        |at: usize| text[at].is_alphanumeric() && (at == 0 || !text[at - 1].is_alphanumeric());
    let better = |a: Option<i32>, b: Option<i32>| a.max(b);
    // The best way to match the query so far that ends on each letter,
    // without a leap and with one.
    let mut ends: Vec<[Option<i32>; 2]> = Vec::new();
    for (nth, q) in first.chars().enumerate() {
        let mut now = vec![[None; 2]; text.len()];
        // The best that ended before this letter, and in this same word.
        let (mut before, mut word) = ([None; 2], None);
        for at in 0..text.len() {
            if !text[at].is_alphanumeric() {
                word = None;
            }
            if text[at] == q {
                if nth == 0 {
                    now[at][0] = starts(at).then_some(START);
                } else {
                    for leaps in 0..2 {
                        let next = at.checked_sub(1).and_then(|i| ends[i][leaps]);
                        let mut best = next.map(|s| s + NEXT);
                        if starts(at) {
                            best = better(best, before[leaps].map(|s: i32| s + START));
                        }
                        if leaps == 1 {
                            best = better(best, word.map(|s: i32| s + LEAP));
                        }
                        now[at][leaps] = best;
                    }
                }
            }
            if nth > 0 {
                for leaps in 0..2 {
                    before[leaps] = better(before[leaps], ends[at][leaps]);
                }
                word = better(word, ends[at][0]);
            }
        }
        ends = now;
    }
    let best = ends.into_iter().flatten().flatten().max()?;
    Some(best - text.len() as i32 / 8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::Mods;
    use zlo_client::inbox::InboxProfile;

    fn state() -> State {
        let mut s = crate::chat::fixtures::test_state();
        // A fixture's backend counts as This Mac's (Add profile offered).
        s.fixture = true;
        let profile = |id: &str, used: Option<i64>, folder: Option<&str>| InboxProfile {
            profile_id: id.into(),
            display_name: id.to_uppercase(),
            git_branch: None,
            last_used_at: used,
            folder: folder.map(str::to_string),
            icon_revision: None,
            section: None,
        };
        s.workspace.inbox.list.profiles = vec![
            profile("a", Some(3), Some("/w/a")),
            profile("b", Some(9), None),
            profile("c", None, Some("/w/c")),
        ];
        s.workspace.inbox.list.last_used_profile_id = Some("b".into());
        s
    }

    /// A project of the map is a thread too: it is listed once, as what the
    /// page it is searched from is about.
    #[test]
    fn a_project_and_its_thread_are_one_line() {
        let mut s = crate::chat::fixtures::test_state();
        crate::mission::fixtures::live(&mut s);
        let id = "club-sponsors";
        s.workspace.inbox.list.rows = vec![
            serde_json::from_value(serde_json::json!({
                "thread_id": id, "profile_id": "club", "title": "Sponsor letters",
                "state": "inbox", "last_activity_at": 0,
            }))
            .expect("row"),
        ];
        let listed = |s: &State| -> Vec<bool> {
            let of = |e: &Entry| match &e.cmd {
                Cmd::Thread(t) if t == id => Some(false),
                Cmd::Project(t) if t == id => Some(true),
                _ => None,
            };
            entries(s).iter().filter_map(of).collect()
        };
        s.page = Page::Mission;
        open(&mut s, Mode::Root);
        assert_eq!(listed(&s), [true]);
        s.page = Page::Chat;
        s.workspace.command = None;
        open(&mut s, Mode::Root);
        if let Some(menu) = s.workspace.command.as_mut() {
            menu.input.replace_text("sponsor");
        }
        assert_eq!(listed(&s), [false]);
    }

    fn esc(s: &mut State) {
        let ev = KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        };
        on_input_key(s, &ev, &mut Tx::default());
    }

    fn titles(s: &State) -> Vec<String> {
        matches(s).into_iter().map(|e| e.title).collect()
    }

    /// "New thread in…" lists the current profile first (tagged, with its
    /// folder), then by last use, then "Add profile"; typing filters and
    /// drops "Add profile"; Enter starts the thread.
    #[test]
    fn new_thread_in_lists_profiles_with_where_they_work() {
        let mut s = state();
        open_new_thread_in(&mut s);
        assert_eq!(titles(&s), ["B", "A", "C", "Add profile…"]);
        let rows = matches(&s);
        assert_eq!(rows[0].hint, "Current");
        assert_eq!(rows[1].hint, "/w/a");
        s.workspace
            .command
            .as_mut()
            .expect("open")
            .input
            .replace_text("c");
        assert_eq!(titles(&s), ["C"]);
        run_selected(&mut s, &mut Tx::default());
        assert!(s.workspace.command.is_none());
        assert_eq!(s.workspace.draft.as_ref().expect("draft").profile, "c");
    }

    /// Sections give "New thread in…" tabs: All, then each section by
    /// name. A tab narrows the list (and Add profile names it), ⇥ walks
    /// the tabs and wraps, and a list with no sections shows no tabs.
    #[test]
    fn section_tabs_narrow_new_thread_in() {
        let mut s = state();
        open_new_thread_in(&mut s);
        assert!(section_tabs(&s).is_empty(), "no sections, no tabs");
        let tab = |ev_shift: bool, s: &mut State| {
            let ev = KeyEvent {
                key: Key::Tab,
                mods: Mods {
                    shift: ev_shift,
                    ..Mods::default()
                },
            };
            on_input_key(s, &ev, &mut Tx::default())
        };
        assert!(!tab(false, &mut s), "Tab is left alone without sections");

        let profiles = &mut s.workspace.inbox.list.profiles;
        profiles[0].section = Some("Work".into());
        profiles[2].section = Some("work".into());
        profiles[1].section = Some("School".into());
        assert_eq!(section_tabs(&s), ["School", "Work"]);

        assert!(tab(false, &mut s));
        assert_eq!(
            titles(&s),
            ["B", "Add profiles to School…", "New profile in School…"]
        );
        assert!(tab(false, &mut s));
        assert_eq!(
            titles(&s),
            ["A", "C", "Add profiles to Work…", "New profile in Work…"]
        );
        assert!(tab(false, &mut s));
        assert_eq!(titles(&s), ["B", "A", "C", "Add profile…"], "wraps to All");
        assert!(tab(true, &mut s));
        assert_eq!(
            titles(&s),
            ["A", "C", "Add profiles to Work…", "New profile in Work…"],
            "⇧⇥ goes back"
        );

        // A tab whose last profile left falls back to All.
        for p in &mut s.workspace.inbox.list.profiles {
            p.section = (p.profile_id == "b").then(|| "School".into());
        }
        assert_eq!(titles(&s), ["B", "A", "C", "Add profile…"]);
    }

    /// ⇥ typed into the real search field moves the tab (the field's key
    /// handler sees it before focus traversal), and pressing a tab shows it.
    #[test]
    fn tab_key_and_press_move_the_section() {
        use rune::{Env, Runtime};
        let mut s = state();
        s.workspace.inbox.list.profiles[0].section = Some("Work".into());
        open_new_thread_in(&mut s);
        let mut rt = Runtime::new(s, crate::view, (1200., 800.), Env::new(true, 1.));
        let mut t = 0.;
        let mut frames = |rt: &mut Runtime<State>, n: usize| {
            for _ in 0..n {
                t += 1. / 60.;
                rt.frame(t);
            }
        };
        frames(&mut rt, 30);
        rt.key(KeyEvent {
            key: Key::Tab,
            mods: Mods::default(),
        });
        frames(&mut rt, 5);
        let menu = rt.state.workspace.command.as_ref().expect("open");
        assert_eq!(menu.section.as_deref(), Some("Work"));
        assert!(menu.input.focused, "the search keeps the keys");
        let (r, _) = rt
            .presented("cmdk-section-all")
            .expect("the All tab is drawn");
        let (x, y) = (r[0] + r[2] / 2., r[1] + r[3] / 2.);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        frames(&mut rt, 5);
        let menu = rt.state.workspace.command.as_ref().expect("open");
        assert_eq!(menu.section, None);
        assert!(menu.input.focused);
    }

    /// A list that shrank under the highlight runs the row shown
    /// highlighted (the last one), never nothing or another kind of row.
    #[test]
    fn enter_runs_the_row_shown_highlighted() {
        let mut s = state();
        open_new_thread_in(&mut s);
        if let Some(m) = s.workspace.command.as_mut() {
            m.selected = 3;
            m.input.replace_text("b");
        }
        assert_eq!(titles(&s), ["B"]);
        run_selected(&mut s, &mut Tx::default());
        assert_eq!(s.workspace.draft.as_ref().expect("draft").profile, "b");
    }

    /// GPT review: typed, each setting is its own row (two settings of one
    /// page never share a key), and a setting never outranks the action or
    /// page it is named after ("status bar" still toggles the bar first).
    #[test]
    fn settings_rows_are_unique_and_rank_under_actions() {
        let mut s = state();
        open(&mut s, Mode::Root);
        if let Some(m) = s.workspace.command.as_mut() {
            m.input.replace_text("port");
        }
        let keys: Vec<String> = matches(&s).iter().map(|e| e.cmd.key()).collect();
        let mut unique = keys.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(keys.len(), unique.len(), "duplicate row keys: {keys:?}");

        if let Some(m) = s.workspace.command.as_mut() {
            m.input.replace_text("status bar");
        }
        let first = matches(&s).into_iter().next().expect("a match");
        assert!(matches!(first.cmd, Cmd::StatusBar), "got {}", first.title);
    }

    /// Clicking "New thread in…" keeps the keys in the search field, so
    /// typing filters the profiles at once.
    #[test]
    fn clicking_into_new_thread_in_keeps_the_search_focused() {
        use rune::{Env, Runtime};
        let mut s = crate::chat::fixtures::test_state();
        crate::workspace::fixtures::fixture_shell(&mut s);
        toggle(&mut s);
        let mut rt = Runtime::new(s, crate::view, (1200., 800.), Env::new(true, 1.));
        let mut t = 0.;
        let mut frames = |rt: &mut Runtime<State>, n: usize| {
            for _ in 0..n {
                t += 1. / 60.;
                rt.frame(t);
            }
        };
        frames(&mut rt, 30);
        let (r, _) = rt
            .presented("cmdk-row-new-thread-in")
            .expect("the row is drawn");
        let (x, y) = (r[0] + r[2] / 2., r[1] + r[3] / 2.);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        frames(&mut rt, 10);
        assert!(is_new_thread_in(&rt.state));
        let menu = rt.state.workspace.command.as_ref().expect("open");
        assert!(menu.input.focused, "the search field keeps the keys");
    }

    /// Opened straight on the profiles, Escape closes; reached from the
    /// root, it goes back there.
    #[test]
    fn escape_closes_or_goes_back() {
        let mut s = state();
        open_new_thread_in(&mut s);
        esc(&mut s);
        assert!(s.workspace.command.is_none());

        toggle(&mut s);
        assert!(matches(&s)[0].cmd == Cmd::NewThreadIn);
        run(&mut s, Cmd::NewThreadIn, &mut Tx::default());
        assert!(is_new_thread_in(&s));
        esc(&mut s);
        assert!(s.workspace.command.is_some(), "back, not closed");
        assert!(!is_new_thread_in(&s));
    }

    #[test]
    fn substring_and_word_starts_rank_first() {
        let q = "pro";
        let a = score(q, "profiles").unwrap_or_default();
        let b = score(q, "new thread in pro").unwrap_or_default();
        let c = score(q, "permissions route order").unwrap_or_default();
        assert!(a > b && b > c, "{a} {b} {c}");
        assert!(score("xyz", "profiles").is_none());
    }

    #[test]
    fn letters_strewn_over_a_line_are_no_match() {
        for line in [
            "read the bank statement",
            "import from hermes",
            "let my other devices use this computer",
            "please clear out the old build folder now",
        ] {
            assert_eq!(score("theme", line), None, "{line}");
        }
        for (typed, line) in [
            ("ntg", "new thread in garden notes"),
            ("setings", "settings"),
            ("stbar", "toggle status bar"),
            ("prfile", "new profile"),
            ("darktheme", "dark theme"),
            ("théâtre", "le théâtre"),
            ("hedge cut", "when to cut the hedge"),
        ] {
            assert!(score(typed, line).is_some(), "{typed} in {line}");
        }
    }
}
