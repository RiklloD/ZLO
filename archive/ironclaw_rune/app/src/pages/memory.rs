//! What ZLO remembers. Two clearly separate stores:
//!
//! - **Local**: the memory provider's documents (`MEMORY.md`, `USER.md`,
//!   `SOUL.md`, daily logs, notes). Browse, search, edit with a conflict
//!   check, create, and remove — remove archives the document under
//!   `archive/`, nothing is deleted.
//! - **Supermemory** (`supermemory.rs`): the chosen profile's container on
//!   the user's own Supermemory account — what was captured there, semantic
//!   search, and deleting a wrong document or forgetting a wrong memory.
//!
//! `draft.rs` holds the open document and the late-reply rules for saves and
//! archives.

mod draft;
#[cfg(test)]
mod motion_tests;
mod supermemory;

use crate::pages::common::controls::{
    Look, header_with, keyed_refresh, press_button, press_icon, removed_there_line, styled,
};
use crate::pages::common::ts::{body_semibold, sm, sm_medium, xs};
use crate::pages::common::{block_fill, empty_state, error_line, page_body};
use rune::{Cursor, Cx, El, TextEdit, col, el, row};
use rune_kit::{Kit, Markdown, TextInput};
use std::collections::HashMap;
use zlo_client::memory_page::{
    MemoryArchiveOutcome, MemoryDocument, MemoryDocumentEntry, MemoryDocumentKind,
    MemoryPageWriteOutcome, MemorySearchHit, MemoryWikiStatus, SupermemoryDocumentPage,
    SupermemoryMemoryHit, SupermemoryStatus,
};

use self::draft::{Effect, SaveReply, apply_archived, apply_save};
use crate::design::kit::mono_editor;
use crate::icons;
use crate::jobs;
use crate::state::State;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Local,
    Supermemory,
}

type Open = draft::Open<TextEdit>;

pub struct MemoryState {
    tab: Tab,
    error: Option<String>,
    notice: Option<String>,
    busy: bool,
    // local
    available: bool,
    loaded: bool,
    documents: Vec<MemoryDocumentEntry>,
    open: Option<Open>,
    /// Source of `Open::generation`; also tags open requests so only the
    /// latest one is shown.
    next_generation: u64,
    pub confirm_archive: bool,
    search: TextEdit,
    hits: Option<Vec<MemorySearchHit>>,
    new_path: TextEdit,
    /// The knowledge wiki under `wiki/`; `None` until read (or unreadable).
    wiki: Option<MemoryWikiStatus>,
    // Supermemory
    profiles: Vec<(String, String)>,
    profile: Option<String>,
    status: Option<SupermemoryStatus>,
    container: Option<String>,
    page: Option<SupermemoryDocumentPage>,
    sm_search: TextEdit,
    sm_hits: Option<Vec<SupermemoryMemoryHit>>,
    confirm_remote: Option<String>,
    /// Where a Supermemory key was found (Hermes) when none is stored here.
    sm_import: Option<String>,
    /// Takes an edit that arrives after the editor closed (`on_edit` must
    /// hand Rune some `TextEdit`).
    scratch: TextEdit,
}

impl Default for MemoryState {
    fn default() -> Self {
        Self {
            tab: Tab::Local,
            error: None,
            notice: None,
            busy: false,
            available: true,
            loaded: false,
            documents: Vec::new(),
            open: None,
            next_generation: 0,
            confirm_archive: false,
            search: TextEdit::new(""),
            hits: None,
            new_path: TextEdit::new(""),
            wiki: None,
            profiles: Vec::new(),
            profile: None,
            status: None,
            container: None,
            page: None,
            sm_search: TextEdit::new(""),
            sm_hits: None,
            confirm_remote: None,
            sm_import: None,
            scratch: TextEdit::new(""),
        }
    }
}

/// The thread whose own notes `path` holds (`threads/<thread>/<run>.md`).
fn thread_of(path: &str) -> Option<&str> {
    path.strip_prefix("threads/")?
        .split_once('/')
        .map(|(id, _)| id)
}

/// What a document is called: a conversation's notes go by the
/// conversation, everything else by its path.
fn name_of(s: &State, path: &str) -> String {
    match thread_of(path) {
        Some(thread) => crate::workspace::title_of(s, thread)
            .unwrap_or_else(|| "An earlier conversation".into()),
        None => path.to_string(),
    }
}

/// What each document is, beside its name: which of a conversation's notes,
/// when it has several.
fn kinds(documents: &[MemoryDocumentEntry]) -> Vec<String> {
    let mut of = HashMap::<&str, usize>::new();
    for thread in documents.iter().filter_map(|d| thread_of(&d.path)) {
        *of.entry(thread).or_default() += 1;
    }
    let mut met = HashMap::<&str, usize>::new();
    let kinds = documents.iter().map(|d| match thread_of(&d.path) {
        None => kind_label(d.kind).into(),
        Some(thread) if of[thread] == 1 => "Conversation".into(),
        Some(thread) => {
            let at = met.entry(thread).or_default();
            *at += 1;
            format!("Conversation, {at} of {}", of[thread])
        }
    });
    kinds.collect()
}

fn kind_label(kind: MemoryDocumentKind) -> &'static str {
    match kind {
        MemoryDocumentKind::Standing => "Standing memory",
        MemoryDocumentKind::Identity => "Identity",
        MemoryDocumentKind::Profile => "Profile",
        MemoryDocumentKind::DailyLog => "Daily log",
        MemoryDocumentKind::Archived => "Archived",
        MemoryDocumentKind::Note => "Note",
    }
}

/// The page became visible: load on first visit, refresh after.
pub fn opened(s: &mut State) {
    refresh(s);
}

fn refresh(s: &mut State) {
    match s.pages.memory.tab {
        Tab::Local => load_tree(s),
        Tab::Supermemory => supermemory::load(s),
    }
}

fn fail(s: &mut State, error: impl std::fmt::Display) {
    let m = &mut s.pages.memory;
    m.busy = false;
    m.error = Some(error.to_string());
}

// --- local ---

fn load_tree(s: &mut State) {
    jobs::run(
        s,
        "memory",
        |c| async move {
            let tree = c.memory_tree().await?;
            // silent-ok: an older gateway has no wiki route; the card then stays hidden.
            let wiki = c.memory_wiki_status().await.ok();
            Ok((tree, wiki))
        },
        |s, result, _tx| {
            if let Ok((tree, _)) = &result {
                let threads = tree.documents.iter().filter_map(|d| thread_of(&d.path));
                // One request each: the ones on the first screens.
                let threads: Vec<String> = threads.take(60).map(str::to_string).collect();
                crate::workspace::titles_ensure(s, threads);
            }
            let m = &mut s.pages.memory;
            m.loaded = true;
            match result {
                Ok((tree, wiki)) => {
                    m.available = tree.available;
                    m.documents = tree.documents;
                    // What it knows, before what was said in each thread.
                    m.documents.sort_by_key(|d| thread_of(&d.path).is_some());
                    m.wiki = wiki;
                    m.error = None;
                }
                Err(e) => m.error = Some(e.to_string()),
            }
        },
    );
}

/// Scaffold the knowledge wiki (`wiki/SCHEMA.md`, `index.md`, `log.md`);
/// the gateway never overwrites a page that is there.
fn build_wiki(s: &mut State) {
    s.pages.memory.busy = true;
    jobs::run(
        s,
        "memory",
        |c| async move { c.memory_wiki_init().await },
        |s, result, tx| {
            tx.animated();
            let m = &mut s.pages.memory;
            m.busy = false;
            match result {
                Ok(done) if done.status.initialized => {
                    m.wiki = Some(done.status);
                    m.notice = Some(if done.created.is_empty() {
                        "The wiki was already there; nothing changed.".into()
                    } else {
                        "Wiki ready: agents keep it under wiki/ (start with wiki/SCHEMA.md).".into()
                    });
                    m.error = None;
                    load_tree(s);
                }
                Ok(_) => fail(s, "The wiki could not be read back; try again."),
                Err(e) => fail(s, e),
            }
        },
    );
}

/// A Supermemory key was set or removed (Settings → Keys): read the
/// Supermemory tab again if it was loaded.
pub fn key_changed(s: &mut State) {
    if s.pages.memory.status.is_some() {
        supermemory::load(s);
    }
}

fn wiki_card(s: &State, k: &Kit) -> Option<El> {
    let p = &s.palette;
    let m = &s.pages.memory;
    let wiki = m.wiki.as_ref().filter(|wiki| wiki.available)?;
    let (title, line) = if wiki.initialized {
        (
            "Knowledge wiki",
            format!(
                "{} page{} under wiki/. Agents keep it current (Karpathy's LLM wiki): they file sources, update entity and concept pages, and log every change.",
                wiki.pages,
                if wiki.pages == 1 { "" } else { "s" }
            ),
        )
    } else {
        (
            "Knowledge wiki (not built yet)",
            "Build a wiki in local memory that your agents maintain: sources, people, projects and ideas as linked pages, with an index and a log."
                .to_string(),
        )
    };
    let mut row_el = row().w_full().gap(12.0).center_y().child(
        col()
            .grow(1.0)
            .min_w(0.0)
            .gap(2.0)
            .child(styled(title, sm_medium(), p.text))
            .child(styled(line, xs(), p.text_muted).wrap()),
    );
    if !wiki.initialized {
        row_el = row_el.child(press_button(
            k,
            "memory-wiki-build",
            "Build the wiki",
            Look::Primary,
            None,
            m.busy,
            build_wiki,
        ));
    }
    Some(
        col()
            .key("memory-wiki")
            .transition(crate::design::motion::reveal())
            .w_full()
            .padding(12.0)
            .radius(12.0)
            .fill(block_fill(p))
            .child(row_el),
    )
}

impl MemoryState {
    fn bump_generation(&mut self) -> u64 {
        self.next_generation += 1;
        self.next_generation
    }
}

fn open_document(s: &mut State, path: String) {
    let m = &mut s.pages.memory;
    m.confirm_archive = false;
    // Only the latest open request may replace what is shown.
    let request = m.bump_generation();
    jobs::run(
        s,
        "memory",
        move |c| async move { c.memory_document(&path).await },
        move |s, result, tx| {
            let m = &mut s.pages.memory;
            if m.next_generation != request {
                return;
            }
            // The person's click: the selection glides to the document and
            // its card opens with motion.
            tx.animated();
            match result {
                Ok(document) => {
                    let generation = m.bump_generation();
                    m.open = Some(Open {
                        document,
                        editor: None,
                        conflict: false,
                        generation,
                    });
                    m.error = None;
                }
                Err(e) => m.error = Some(e.to_string()),
            }
        },
    );
}

fn start_edit(s: &mut State) {
    let m = &mut s.pages.memory;
    let Some(open) = m.open.as_mut() else {
        return;
    };
    let mut editor = TextEdit::new(open.document.content.clone());
    editor.focused = true;
    open.editor = Some(editor);
    open.conflict = false;
    m.next_generation += 1;
    if let Some(open) = m.open.as_mut() {
        open.generation = m.next_generation;
    }
}

fn create(s: &mut State) {
    let m = &mut s.pages.memory;
    let path = m.new_path.text.trim().to_string();
    if path.is_empty() {
        return;
    }
    m.new_path.clear();
    let mut editor = TextEdit::new("");
    editor.focused = true;
    let generation = m.bump_generation();
    m.open = Some(Open {
        generation,
        document: MemoryDocument {
            kind: MemoryDocumentKind::Note,
            path,
            content: String::new(),
            content_hash: String::new(),
            word_count: 0,
            provenance: Default::default(),
        },
        editor: Some(editor),
        conflict: false,
    });
}

fn save(s: &mut State) {
    let m = &mut s.pages.memory;
    let Some(open) = m.open.as_ref() else {
        return;
    };
    let Some(editor) = open.editor.as_ref() else {
        return;
    };
    let content = editor.text.clone();
    let ticket = open.ticket();
    let path = ticket.path.clone();
    // A new document carries no hash, so the save cannot overwrite one.
    let expected =
        (!open.document.content_hash.is_empty()).then(|| open.document.content_hash.clone());
    m.busy = true;
    jobs::run(
        s,
        "memory",
        move |c| async move { c.memory_write(&path, &content, expected.as_deref()).await },
        move |s, result, tx| {
            // The person's Save: the editor gives way and the notice wipes in.
            tx.animated();
            let m = &mut s.pages.memory;
            m.busy = false;
            let reply = match result {
                Ok(response) => match (response.outcome, response.document) {
                    (MemoryPageWriteOutcome::Written, Some(document)) => {
                        SaveReply::Written(document)
                    }
                    (MemoryPageWriteOutcome::Conflict, current) => SaveReply::Conflict(current),
                    (MemoryPageWriteOutcome::Written, None) => SaveReply::WrittenWithoutReadBack,
                },
                Err(e) => {
                    m.error = Some(e.to_string());
                    return;
                }
            };
            let saved = matches!(reply, SaveReply::Written(_));
            // Only the draft that sent this save is touched.
            match apply_save(&mut m.open, &ticket, reply, &mut m.next_generation) {
                Effect::Notice(text) => {
                    m.notice = Some(text);
                    m.error = None;
                }
                Effect::Error(text) => m.error = Some(text),
            }
            if saved {
                load_tree(s);
            }
        },
    );
}

fn cancel_edit(s: &mut State) {
    let m = &mut s.pages.memory;
    if let Some(open) = m.open.as_mut() {
        open.editor = None;
        open.conflict = false;
    }
    if m.open
        .as_ref()
        .is_some_and(|o| o.document.content_hash.is_empty())
    {
        m.open = None;
    }
}

fn archive(s: &mut State) {
    let m = &mut s.pages.memory;
    let Some(open) = m.open.as_ref() else {
        return;
    };
    let ticket = open.ticket();
    let (path, hash) = (ticket.path.clone(), open.document.content_hash.clone());
    m.confirm_archive = false;
    m.busy = true;
    jobs::run(
        s,
        "memory",
        move |c| async move { c.memory_archive(&path, &hash).await },
        move |s, result, tx| {
            tx.animated();
            let m = &mut s.pages.memory;
            m.busy = false;
            match result {
                Ok(response) if response.outcome == MemoryArchiveOutcome::Archived => {
                    m.notice = Some(format!(
                        "Removed. Kept at {}.",
                        response.archived_path.unwrap_or_default()
                    ));
                    apply_archived(&mut m.open, &ticket);
                    load_tree(s);
                }
                Ok(_) => {
                    m.error = Some("It changed since you opened it; reopen and try again.".into());
                }
                Err(e) => m.error = Some(e.to_string()),
            }
        },
    );
}

fn run_search(s: &mut State) {
    let m = &mut s.pages.memory;
    let query = m.search.text.trim().to_string();
    if query.is_empty() {
        m.hits = None;
        return;
    }
    jobs::run(
        s,
        "memory",
        move |c| async move { c.memory_search(&query, 20).await },
        |s, result, tx| {
            // The person's search: the hits wipe in.
            tx.animated();
            let m = &mut s.pages.memory;
            match result {
                Ok(found) => m.hits = Some(found.hits),
                Err(e) => m.error = Some(e.to_string()),
            }
        },
    );
}

// --- rendering ---

fn set_tab(s: &mut State, tab: Tab) {
    let m = &mut s.pages.memory;
    m.tab = tab;
    m.error = None;
    m.notice = None;
    refresh(s);
}

fn tabs(s: &State, k: &Kit) -> El {
    crate::pages::common::tab_bar(
        k,
        "memory-tabs",
        &[
            (
                Tab::Local,
                zlo_client::mac_or!("Local (on this Mac)", "Local (on this computer)"),
            ),
            (Tab::Supermemory, "Supermemory (remote)"),
        ],
        s.pages.memory.tab,
        set_tab,
    )
    .pb(12.0)
}

/// The height a line of `style` takes (Rune's default leading is 1.25 ×
/// the size), so a list can give its rows the height their text gave them
/// and a pill can know where each row sits.
pub(super) fn line_of(style: rune::TextStyle) -> f32 {
    if style.line_height > 0.0 {
        style.line_height
    } else {
        style.size * 1.25
    }
}

/// The pill behind a list's selected row: the rows' own selected fill and
/// corners, gliding between rows on the selection spring
/// (`motion::pill`) instead of jumping, and fading out where it was when
/// nothing is selected. `top` is the selected row's offset in its column;
/// the rows over it draw no selected fill of their own.
/// (`kit::slide_pill_sized` draws the sidebars' lighter wash and 8 pt
/// corners; these lists keep their own look.)
pub(super) fn list_pill(
    p: &crate::design::Palette,
    key: &str,
    top: Option<f32>,
    height: f32,
    radius: f32,
) -> Option<El> {
    let top = top?;
    Some(
        el().key(key.to_string())
            .pin(Some(0.), Some(top), Some(0.), None)
            .h(height)
            .radius(radius)
            .fill(p.active)
            .a11y_hidden()
            .motion(crate::design::motion::pill())
            .transition(rune::Transition::opacity()),
    )
}

/// A text field with a trailing button.
pub(super) fn field_row(field: El, action: El) -> El {
    row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(el().grow(1.0).min_w(0.0).child(field))
        .child(action)
}

fn render_local(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let m = &s.pages.memory;
    if m.loaded && !m.available {
        return empty_state(
            p,
            "The bound memory provider has no documents to show (memory is off or \
             served by a third-party provider).",
        );
    }
    let selected = m.open.as_ref().map(|o| o.document.path.as_str());
    // The selection is one pill behind the rows that glides from the last
    // document to the next instead of jumping (`list_pill`).
    // The 14 pt path sets the line (the kind beside it is smaller), plus the
    // 6 pt above and below the rows were padded with.
    let row_h = line_of(sm()).max(line_of(xs())) + 12.0;
    let at = selected.and_then(|path| m.documents.iter().position(|e| e.path == path));
    let mut list = col().key("memory-docs").w_full().children(list_pill(
        p,
        "memory-doc-pill",
        at.map(|ix| ix as f32 * row_h),
        row_h,
        6.0,
    ));
    for (entry, kind) in m.documents.iter().zip(kinds(&m.documents)) {
        let path = entry.path.clone();
        let name = name_of(s, &entry.path);
        list = list.child(
            row()
                .key(format!("memory-doc-{}", entry.path))
                .role("button")
                .label(name.clone())
                .w_full()
                .h(row_h)
                .gap(12.0)
                .px(8.0)
                .radius(6.0)
                .center_y()
                .cursor(Cursor::Pointer)
                .hover(p.hover)
                .hover_motion(
                    crate::design::motion::hover(),
                    crate::design::motion::hover(),
                )
                .press_scale(crate::design::motion::press_card())
                .child(styled(name, sm(), p.text).truncate().grow(1.0).min_w(0.0))
                .child(styled(kind, xs(), p.text_muted))
                .on_press(move |s: &mut State| open_document(s, path.clone())),
        );
    }
    let search = field_row(
        TextInput::new(&m.search)
            .width(None)
            .placeholder("Search local memory")
            .label("Search local memory")
            .on_edit(|s: &mut State| &mut s.pages.memory.search)
            .on_submit(|s: &mut State, _| run_search(s))
            .build(k)
            .key("memory-search-field"),
        press_icon(
            k,
            "memory-search",
            &icons::SEARCH,
            "Search local memory",
            run_search,
        ),
    );
    let mut c = col().w_full().gap(12.0);
    if let Some(card) = wiki_card(s, k) {
        c = c.child(card);
    }
    c = c.child(search);
    if let Some(hits) = &m.hits {
        if hits.is_empty() {
            c = c.child(empty_state(p, "Nothing matches.").key("memory-hits-none"));
        } else {
            let mut h = col()
                .key("memory-hits")
                .w_full()
                .pb(16.0)
                .transition(crate::design::motion::reveal());
            for (ix, hit) in hits.iter().enumerate() {
                let path = hit.path.clone();
                // Keyed by document and place: a new search that finds the
                // same document keeps its line.
                h = h.child(
                    col()
                        .key(format!("memory-hit-{}-{ix}", hit.path))
                        .transition(crate::design::motion::reveal())
                        .role("button")
                        .w_full()
                        .py(6.0)
                        .cursor(Cursor::Pointer)
                        .child(styled(name_of(s, &hit.path), sm_medium(), p.text))
                        .child(
                            styled(
                                hit.snippet.chars().take(240).collect::<String>(),
                                xs(),
                                p.text_muted,
                            )
                            .wrap(),
                        )
                        .on_press(move |s: &mut State| open_document(s, path.clone())),
                );
                h = h.child(
                    crate::pages::common::controls::rule(p)
                        .key(format!("memory-hit-rule-{}-{ix}", hit.path))
                        .transition(crate::design::motion::fade()),
                );
            }
            c = c.child(h);
        }
    }
    c = c.child(field_row(
        TextInput::new(&m.new_path)
            .width(None)
            .placeholder("New document, e.g. notes/work.md")
            .label("New document path")
            .on_edit(|s: &mut State| &mut s.pages.memory.new_path)
            .on_submit(|s: &mut State, _| create(s))
            .build(k)
            .key("memory-new-field"),
        press_button(
            k,
            "memory-new",
            "New",
            Look::Outline,
            Some(&icons::PLUS),
            false,
            create,
        ),
    ));
    if m.loaded && m.documents.is_empty() {
        c = c.child(empty_state(p, "No memory documents yet.").key("memory-none"));
    }
    c = c.child(list);
    if let Some(open) = render_open(s, k) {
        c = c.child(open);
    }
    c
}

fn render_open(s: &State, k: &Kit) -> Option<El> {
    let p = &s.palette;
    let m = &s.pages.memory;
    let open = m.open.as_ref()?;
    let doc = &open.document;
    let is_new = doc.content_hash.is_empty();
    let archived = doc.kind == MemoryDocumentKind::Archived;
    let provenance = if is_new {
        "New document".to_string()
    } else {
        let mut line = format!(
            "{} · {} words · {} earlier version{}",
            kind_label(doc.kind),
            doc.word_count,
            doc.provenance.version_count,
            if doc.provenance.version_count == 1 {
                ""
            } else {
                "s"
            }
        );
        if let Some(by) = &doc.provenance.last_changed_by {
            line.push_str(&format!(" · last saved by {by}"));
        }
        line.push_str(" · which thread wrote it is not recorded");
        line
    };
    let actions = match (&open.editor, archived) {
        (Some(_), _) => row()
            .gap(8.0)
            .child(press_button(
                k,
                "memory-cancel",
                "Cancel",
                Look::Ghost,
                None,
                false,
                cancel_edit,
            ))
            .child(press_button(
                k,
                "memory-save",
                if open.conflict { "Save anyway" } else { "Save" },
                Look::Primary,
                None,
                m.busy,
                save,
            )),
        (None, true) => row(),
        (None, false) => row()
            .gap(8.0)
            .child(press_button(
                k,
                "memory-edit",
                "Edit",
                Look::Outline,
                None,
                false,
                start_edit,
            ))
            .child(if m.confirm_archive {
                press_button(
                    k,
                    "memory-archive-confirm",
                    "Remove (keeps a copy in archive/)",
                    Look::Danger,
                    None,
                    m.busy,
                    archive,
                )
            } else {
                press_icon(
                    k,
                    "memory-archive",
                    &icons::DELETE,
                    "Remove",
                    |s: &mut State| s.pages.memory.confirm_archive = true,
                )
                .label("Remove document")
            }),
    };
    let body = match &open.editor {
        // The editor is in the mono font.
        Some(editor) => mono_editor(editor)
            .rows(10, 36)
            .label(format!("Edit {}", doc.path))
            .on_edit(|s: &mut State| {
                match s.pages.memory.open.as_mut().and_then(|o| o.editor.as_mut()) {
                    Some(e) => e,
                    // The editor closed between frames: the edit lands nowhere.
                    None => &mut s.pages.memory.scratch,
                }
            })
            .build(k)
            .key(format!("memory-editor-{}", open.generation)),
        None => {
            let version = (
                doc.content.as_str(),
                s.palette_rev,
                s.prefs.ui_font_size.to_bits(),
            );
            rune::memo(format!("memory-md-memo:{}", doc.path), version, || {
                Markdown::new(doc.content.as_str())
                    .selectable(true)
                    .build(k)
                    .key(format!("memory:{}", doc.path))
            })
        }
    };
    // Opens under the list with a wipe, and its height springs as the
    // editor takes the reader's place (and back).
    let mut card = col()
        .key("memory-open")
        .transition(crate::design::motion::reveal())
        .motion(crate::design::motion::slide())
        .w_full()
        .gap(8.0)
        .mt(16.0)
        .padding(16.0)
        .radius(12.0)
        .fill(block_fill(p))
        .child(
            row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(styled(name_of(s, &doc.path), body_semibold(), p.text).wrap())
                        .child(styled(provenance, xs(), p.text_muted).wrap()),
                )
                .child(actions),
        );
    if m.confirm_archive && open.editor.is_none() && !archived {
        card = card.children(removed_there_line(s));
    }
    if open.conflict {
        card = card.child(
            styled(
                "This document changed since you opened it (the agent may have \
                 written to it). Your text is kept; Save anyway replaces the \
                 newer version, which stays in the history.",
                sm(),
                p.danger,
            )
            .wrap()
            .key("memory-conflict")
            .transition(crate::design::motion::reveal()),
        );
    }
    Some(card.child(body))
}

pub fn view(s: &State, _cx: &mut Cx<State>, k: &Kit, _layer: &mut Vec<El>) -> El {
    let p = &s.palette;
    let m = &s.pages.memory;
    let actions = keyed_refresh(k, "refresh-memory", refresh);
    let content = match m.tab {
        Tab::Local => render_local(s, k).key("memory-local"),
        Tab::Supermemory => supermemory::render(s, k).key("memory-supermemory"),
    };
    let mut body = col()
        .w_full()
        .child(header_with(p, "Memory", vec![actions]))
        .child(tabs(s, k));
    if let Some(e) = &m.error {
        body = body.child(error_line(p, e).key("memory-error"));
    }
    if let Some(n) = &m.notice {
        body = body.child(
            el().key("memory-notice")
                .transition(crate::design::motion::reveal())
                .pb(12.0)
                .child(styled(n.clone(), sm(), p.text_muted)),
        );
    }
    page_body("memory-page", body.child(content))
}

// --- fixtures (scenes.rs) ---

fn fixture_tree(m: &mut MemoryState) {
    use MemoryDocumentKind::*;
    m.loaded = true;
    m.available = true;
    m.documents = [
        ("MEMORY.md", Standing),
        ("USER.md", Profile),
        ("SOUL.md", Identity),
        ("daily/2026-11-07.md", DailyLog),
        ("daily/2026-11-06.md", DailyLog),
        ("notes/rune-port.md", Note),
        ("archive/notes/old-plan.md", Archived),
        ("threads/t1/r1.md", Note),
        ("threads/t1/r2.md", Note),
        ("threads/t2/r1.md", Note),
    ]
    .into_iter()
    .map(|(path, kind)| MemoryDocumentEntry {
        path: path.into(),
        kind,
    })
    .collect();
}

fn fixture_doc() -> MemoryDocument {
    MemoryDocument {
        path: "MEMORY.md".into(),
        kind: MemoryDocumentKind::Standing,
        content: "# Standing memory\n\n- The user builds **ZLO** on Rune, page by page.\n\
                  - Prefers short commit messages ending with a co-author line.\n\
                  - Never deletes LLM data; archives instead.\n\n## Projects\n\n\
                  1. IronClaw Reborn\n2. ZLO desktop app\n"
            .into(),
        content_hash: "sha256:fixture".into(),
        word_count: 38,
        provenance: zlo_client::memory_page::MemoryProvenance {
            version_count: 4,
            last_changed_by: Some("agent".into()),
        },
    }
}

/// Local tab: the document list, a search with hits, MEMORY.md open.
pub fn fixture_local(s: &mut State) {
    let m = &mut s.pages.memory;
    fixture_tree(m);
    m.search = TextEdit::new("rune");
    m.hits = Some(vec![MemorySearchHit {
        path: "notes/rune-port.md".into(),
        snippet: "ZLO on Rune: one state tree, slots per area, headless scenes for every page."
            .into(),
        score: 0.82,
    }]);
    m.next_generation = 1;
    m.open = Some(Open {
        document: fixture_doc(),
        editor: None,
        conflict: false,
        generation: 1,
    });
}

/// Local tab: MEMORY.md in the editor after a save hit a newer version.
pub fn fixture_draft(s: &mut State) {
    fixture_local(s);
    let m = &mut s.pages.memory;
    m.hits = None;
    m.search = TextEdit::new("");
    m.error = Some("MEMORY.md changed since you opened it; your text is kept.".into());
    if let Some(open) = m.open.as_mut() {
        open.editor = Some(TextEdit::new(
            "# Standing memory\n\n- The user ports ZLO to Rune.\n- My edit, not yet saved.\n",
        ));
        open.conflict = true;
    }
}

/// Supermemory tab: a profile with its container, a search and documents.
pub fn fixture_supermemory(s: &mut State) {
    supermemory::fixture(&mut s.pages.memory);
    s.pages.memory.tab = Tab::Supermemory;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The notes ZLO keeps of each conversation were listed by the ids of
    /// their thread and run.
    #[test]
    fn a_conversations_notes_go_by_the_conversation() {
        let mut s = crate::chat::fixtures::test_state();
        fixture_tree(&mut s.pages.memory);
        assert_eq!(name_of(&s, "notes/rune-port.md"), "notes/rune-port.md");
        assert_eq!(name_of(&s, "threads/t9/r1.md"), "An earlier conversation");
        let said = kinds(&s.pages.memory.documents);
        assert_eq!(said[0], "Standing memory");
        let last = &said[said.len() - 3..];
        assert_eq!(
            last,
            [
                "Conversation, 1 of 2",
                "Conversation, 2 of 2",
                "Conversation"
            ]
        );
    }
}
