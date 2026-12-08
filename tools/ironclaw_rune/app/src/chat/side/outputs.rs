//! Outputs: the files this conversation produced (its own workspace on the
//! gateway, `GET /threads/{id}/files`), newest first.
//!
//! One list answers the three things a person comes here for:
//! - "what did it just make?": files sort by when they last changed, under
//!   day headings, and the ones the latest turn touched carry a dot (the tab
//!   carries one too until it is looked at);
//! - "where is that file?": the filter searches the whole workspace by name
//!   (the gateway's bounded index), and Return opens the highlighted match;
//! - "what else is in here?": folders open in place, as in Files.
//!
//! A file previews in the pane. In a narrow pane the preview replaces the
//! list (a drill-down); once the pane is wide enough the list stays beside
//! it, so stepping through files never loses the list.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use chrono::{DateTime, Local, TimeZone, Utc};
use rune::{El, Icon, Key, KeyEvent, TextEdit, Tx, col, el, icon, row};
use rune_kit::{Kit, TextInput};
use zlo_client::ClientError;
use zlo_client::workspace_views::{ProjectFsEntry, ProjectFsEntryKind};

use super::drill::{self, Level};
use super::preview::{self, Opened};
use super::ui::{self, sm, sm_med, xs};
use super::{SideState, Tab, Tone, side, side_mut, side_of, side_total, tab_shown, thread_id};
use crate::design::kit::{self, Turn};
use crate::design::motion;
use crate::icons;
use crate::jobs::{self, Generation};
use crate::state::State;

/// A list row's height: rows are fixed, so the list is virtual rows.
const ROW_H: f32 = 30.;
/// A folder level's indent.
const INDENT: f32 = 14.;
/// From this pane width the list stays beside the preview.
const SPLIT_MIN: f32 = 620.;
/// From this list width a file's size shows beside its age.
const SIZE_MIN: f32 = 330.;
/// The most matches a filter lists.
const MATCH_LIMIT: usize = 200;
/// The workspace root, as the index names it.
const ROOT: &str = "/workspace";
/// The root folder's key in [`OutputsState::children`].
const TOP: &str = "";
/// A file counts as made by the latest turn when it changed this long
/// before the turn's start at most (clocks and write buffering).
const FRESH_SLACK_MS: i64 = 2_000;

/// One file or folder of the workspace.
#[derive(Clone, Debug, PartialEq)]
struct Node {
    name: String,
    /// The scoped path (`/workspace/...`) the gateway reads it by.
    path: String,
    dir: bool,
    size: Option<u64>,
    /// Unix milliseconds.
    modified: Option<i64>,
}

impl Node {
    fn of(e: ProjectFsEntry) -> Self {
        Self {
            dir: matches!(e.kind, ProjectFsEntryKind::Directory),
            name: e.name,
            path: e.path,
            size: e.size_bytes,
            modified: e.modified_at,
        }
    }
}

/// Dot-files are the gateway's own bookkeeping.
fn nodes(entries: Vec<ProjectFsEntry>) -> Vec<Node> {
    entries
        .into_iter()
        .filter(|e| !e.name.starts_with('.'))
        .map(Node::of)
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Sort {
    /// Newest first, under day headings.
    #[default]
    Recent,
    /// Folders first, by name.
    Name,
}

pub(super) struct OutputsState {
    /// Listings by folder path ([`TOP`] is the root), as the gateway sent
    /// them. Replaced whole by a refresh.
    children: HashMap<String, Vec<Node>>,
    /// The root has been listed once.
    loaded: bool,
    error: Option<String>,
    refreshing: bool,
    /// Folders open in place.
    expanded: HashSet<String>,
    sort: Sort,
    filter: TextEdit,
    /// The whole workspace by path, for the filter. Read when the filter is
    /// first typed in, dropped by a refresh.
    index: Option<Vec<Node>>,
    /// The index stopped at one of the gateway's bounds.
    index_partial: bool,
    index_loading: bool,
    /// The match Return opens, counted over the listed files and folders.
    cursor: usize,
    pub(super) opened: Option<Opened>,
    /// The scoped path of `opened`, when it is one of the workspace's files.
    opened_path: Option<String>,
    /// When the latest turn started (Unix milliseconds).
    turn_started: Option<i64>,
    /// The latest turn made files nobody has looked at yet.
    unseen: bool,
    /// Bumped per listing, index read and opened file; late answers drop.
    list_gen: Generation,
    index_gen: Generation,
    open_gen: Generation,
}

impl Default for OutputsState {
    fn default() -> Self {
        Self {
            children: HashMap::new(),
            loaded: false,
            error: None,
            refreshing: false,
            expanded: HashSet::new(),
            sort: Sort::default(),
            filter: TextEdit::new(""),
            index: None,
            index_partial: false,
            index_loading: false,
            cursor: 0,
            opened: None,
            opened_path: None,
            turn_started: None,
            unseen: false,
            list_gen: Generation::default(),
            index_gen: Generation::default(),
            open_gen: Generation::default(),
        }
    }
}

impl OutputsState {
    /// Files and folders at the top of the workspace, once listed.
    pub(super) fn count(&self) -> Option<usize> {
        self.loaded
            .then(|| self.children.get(TOP).map_or(0, Vec::len))
    }

    /// The latest turn left files nobody has looked at.
    pub(super) fn unseen(&self) -> bool {
        self.unseen
    }

    fn needle(&self) -> String {
        self.filter.text.trim().to_lowercase()
    }

    fn fresh(&self, node: &Node) -> bool {
        match (self.turn_started, node.modified) {
            (Some(since), Some(at)) => at >= since - FRESH_SLACK_MS,
            _ => false,
        }
    }

    /// Whether any listed entry carries a time: without one (an older
    /// backend) the list sorts by name and offers no other order.
    fn dated(&self) -> bool {
        self.children
            .get(TOP)
            .is_some_and(|top| top.iter().any(|n| n.modified.is_some()))
    }

    fn node(&self, path: &str) -> Option<&Node> {
        self.children
            .values()
            .flatten()
            .chain(self.index.iter().flatten())
            .find(|n| n.path == path)
    }
}

// ── the rows the list shows ──

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Heading(&'static str),
    Entry {
        node: Node,
        depth: usize,
        /// A match's folder, shown beside its name.
        within: Option<String>,
    },
}

impl Row {
    fn key(&self) -> String {
        match self {
            Row::Heading(label) => format!("outputs-heading-{label}"),
            Row::Entry { node, .. } => format!("output-{}", node.path),
        }
    }
}

fn by_name(a: &Node, b: &Node) -> std::cmp::Ordering {
    a.name
        .to_lowercase()
        .cmp(&b.name.to_lowercase())
        .then_with(|| a.name.cmp(&b.name))
}

fn sorted(nodes: &[Node], sort: Sort) -> Vec<&Node> {
    let mut out: Vec<&Node> = nodes.iter().collect();
    match sort {
        Sort::Recent => out.sort_by(|a, b| {
            // Undated entries go last.
            b.modified
                .is_some()
                .cmp(&a.modified.is_some())
                .then_with(|| b.modified.cmp(&a.modified))
                .then_with(|| by_name(a, b))
        }),
        Sort::Name => out.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| by_name(a, b))),
    }
    out
}

/// The day heading a change at `at` falls under.
fn bucket(at: Option<i64>, now: DateTime<Local>) -> &'static str {
    let Some(day) = at
        .and_then(|ms| Local.timestamp_millis_opt(ms).single())
        .map(|t| t.date_naive())
    else {
        return "Earlier";
    };
    match (now.date_naive() - day).num_days() {
        d if d <= 0 => "Today",
        1 => "Yesterday",
        d if d < 7 => "This week",
        _ => "Earlier",
    }
}

/// The parent folder of a scoped path, relative to the workspace root
/// (`None` at the root).
fn within(path: &str) -> Option<String> {
    let rel = path.strip_prefix(ROOT).unwrap_or(path).trim_matches('/');
    rel.rsplit_once('/').map(|(dir, _)| dir.to_string())
}

/// What the list shows now: the matches of a filter, else the tree in the
/// picked order.
fn rows(o: &OutputsState, now: DateTime<Local>) -> Vec<Row> {
    let query = o.needle();
    if !query.is_empty() {
        return matches(o, &query);
    }
    let Some(top) = o.children.get(TOP) else {
        return Vec::new();
    };
    let sort = if o.dated() { o.sort } else { Sort::Name };
    let mut out = Vec::new();
    let mut heading = None;
    for node in sorted(top, sort) {
        if sort == Sort::Recent {
            let label = bucket(node.modified, now);
            if heading != Some(label) {
                heading = Some(label);
                out.push(Row::Heading(label));
            }
        }
        push_tree(o, node, 0, sort, &mut out);
    }
    out
}

fn push_tree(o: &OutputsState, node: &Node, depth: usize, sort: Sort, out: &mut Vec<Row>) {
    out.push(Row::Entry {
        node: node.clone(),
        depth,
        within: None,
    });
    if !node.dir || !o.expanded.contains(&node.path) {
        return;
    }
    if let Some(children) = o.children.get(&node.path) {
        for child in sorted(children, sort) {
            push_tree(o, child, depth + 1, sort, out);
        }
    }
}

/// Entries whose name or path holds `query` (lowercase): names that start
/// with it first, then names that hold it, then paths.
fn matches(o: &OutputsState, query: &str) -> Vec<Row> {
    // The index covers the whole workspace; until it lands, what is listed.
    let listed: Vec<&Node> = match &o.index {
        Some(index) => index.iter().collect(),
        None => o.children.values().flatten().collect(),
    };
    let mut hits: Vec<(u8, &Node)> = listed
        .into_iter()
        .filter_map(|n| {
            let name = n.name.to_lowercase();
            let rank = if name.starts_with(query) {
                0
            } else if name.contains(query) {
                1
            } else if n.path.to_lowercase().contains(query) {
                2
            } else {
                return None;
            };
            Some((rank, n))
        })
        .collect();
    hits.sort_by(|(ra, a), (rb, b)| {
        ra.cmp(rb)
            .then_with(|| by_name(a, b))
            .then_with(|| a.path.cmp(&b.path))
    });
    hits.dedup_by(|(_, a), (_, b)| a.path == b.path);
    hits.into_iter()
        .take(MATCH_LIMIT)
        .map(|(_, n)| Row::Entry {
            node: n.clone(),
            depth: 0,
            within: within(&n.path),
        })
        .collect()
}

/// The entries among `rows`, in order: what the cursor counts over.
fn entries(rows: &[Row]) -> impl Iterator<Item = &Node> {
    rows.iter().filter_map(|r| match r {
        Row::Entry { node, .. } => Some(node),
        Row::Heading(_) => None,
    })
}

// ── reading ──

/// The tab was shown: list the workspace the first time, and count its
/// new files as seen.
pub(super) fn ensure(s: &mut State) {
    let Some(x) = side_mut(s) else { return };
    x.outputs.unseen = false;
    if !x.outputs.loaded && !x.outputs.refreshing {
        refresh(s);
    }
}

/// A turn is about to start: files changed from now on are its own.
pub(super) fn on_turn_started(s: &mut State) {
    if let Some(x) = side_mut(s) {
        x.outputs.turn_started = Some(Utc::now().timestamp_millis());
    }
}

/// A turn ended: read the workspace again, whether or not the tab shows or
/// was ever opened (its count and its dot are on the tab's pill).
pub(super) fn on_turn_ended(s: &mut State) {
    refresh(s);
}

/// List the root and every open folder again. What is on screen stays
/// until the new listing lands, so a refresh never blanks the list.
pub(super) fn refresh(s: &mut State) {
    let Some(thread) = thread_id(s) else { return };
    let Some(x) = side_mut(s) else { return };
    let o = &mut x.outputs;
    o.refreshing = true;
    let generation = o.list_gen.bump();
    // Parents before their children.
    let mut dirs: Vec<String> = o.expanded.iter().cloned().collect();
    dirs.sort();
    let asked = thread.clone();
    jobs::run(
        s,
        "outputs",
        move |c| async move {
            let top = c.thread_files(&asked, None).await?;
            let mut folders = Vec::with_capacity(dirs.len());
            for dir in dirs {
                let listed = c.thread_files(&asked, Some(&dir)).await;
                folders.push((dir, listed));
            }
            Ok::<_, ClientError>((top.entries, folders))
        },
        move |s, result, tx| {
            let shown =
                thread_id(s).as_deref() == Some(thread.as_str()) && tab_shown(s, Tab::Outputs);
            let Some(x) = side_of(s, &thread).filter(|x| x.outputs.list_gen == generation) else {
                return;
            };
            let o = &mut x.outputs;
            o.refreshing = false;
            match result {
                Ok((top, folders)) => {
                    // The first listing fades in over the spinner.
                    if shown && !o.loaded {
                        tx.animated();
                    }
                    // A folder opened while this listing was on its way keeps
                    // the rows its own read brought.
                    let asked: HashSet<&String> = folders.iter().map(|(dir, _)| dir).collect();
                    let expanded = &o.expanded;
                    o.children
                        .retain(|dir, _| expanded.contains(dir) && !asked.contains(dir));
                    o.children.insert(TOP.into(), nodes(top));
                    for (dir, listed) in folders {
                        match listed {
                            Ok(list) => {
                                o.children.insert(dir, nodes(list.entries));
                            }
                            // The folder is gone, or unreadable now: shut it.
                            Err(e) => {
                                tracing::debug!(error = %e, "open output folder not listed");
                                o.expanded.remove(&dir);
                            }
                        }
                    }
                    o.loaded = true;
                    o.error = None;
                    o.index = None;
                    if !shown {
                        o.unseen = o.children.values().flatten().any(|n| !n.dir && o.fresh(n));
                    }
                }
                Err(e) => o.error = Some(e.to_string()),
            }
            if !o.needle().is_empty() {
                read_index(s);
            }
        },
    );
}

/// Read the whole workspace's paths for the filter, once per listing.
fn read_index(s: &mut State) {
    let Some(thread) = thread_id(s) else { return };
    let Some(x) = side_mut(s) else { return };
    let o = &mut x.outputs;
    if o.index.is_some() || o.index_loading {
        return;
    }
    o.index_loading = true;
    let generation = o.index_gen.bump();
    let asked = thread.clone();
    jobs::run(
        s,
        "outputs",
        move |c| async move { c.thread_file_index(&asked).await },
        move |s, result, _| {
            let Some(x) = side_of(s, &thread).filter(|x| x.outputs.index_gen == generation) else {
                return;
            };
            let o = &mut x.outputs;
            o.index_loading = false;
            match result {
                Ok(index) => {
                    let root = index.root.trim_end_matches('/').to_string();
                    o.index_partial = !index.complete;
                    o.index = Some(
                        index
                            .entries
                            .into_iter()
                            .filter(|e| !e.path.split('/').any(|part| part.starts_with('.')))
                            .map(|e| {
                                let path = format!("{root}/{}", e.path);
                                // What is already listed knows its size and time.
                                o.children
                                    .values()
                                    .flatten()
                                    .find(|n| n.path == path)
                                    .cloned()
                                    .unwrap_or_else(|| Node {
                                        name: e.path.rsplit('/').next().unwrap_or(&e.path).into(),
                                        dir: matches!(e.kind, ProjectFsEntryKind::Directory),
                                        path,
                                        size: None,
                                        modified: None,
                                    })
                            })
                            .collect(),
                    );
                }
                // The filter still searches what is listed.
                Err(e) => tracing::debug!(error = %e, "output index not read"),
            }
        },
    );
}

/// Open or shut a folder in place, listing it the first time.
fn toggle(s: &mut State, dir: String) {
    let Some(thread) = thread_id(s) else { return };
    let Some(x) = side_mut(s) else { return };
    let o = &mut x.outputs;
    if !o.expanded.insert(dir.clone()) {
        o.expanded.remove(&dir);
        return;
    }
    if o.children.contains_key(&dir) {
        return;
    }
    let generation = o.list_gen;
    let asked = thread.clone();
    let path = dir.clone();
    jobs::run(
        s,
        "outputs",
        move |c| async move { c.thread_files(&asked, Some(&path)).await },
        move |s, result, tx| {
            // A refresh since then listed the folder itself.
            let Some(x) = side_of(s, &thread).filter(|x| x.outputs.list_gen == generation) else {
                return;
            };
            // The folder the person opened: its rows come in with motion.
            tx.animated();
            match result {
                Ok(list) => {
                    x.outputs.children.insert(dir, nodes(list.entries));
                }
                Err(e) => {
                    x.outputs.expanded.remove(&dir);
                    x.outputs.error = Some(format!("Couldn't open the folder: {e}"));
                }
            }
        },
    );
}

/// Download one of the conversation's files to the temp folder and preview
/// it in the pane.
pub(super) fn open(s: &mut State, path: String) {
    let Some(thread) = thread_id(s) else { return };
    // Thread id and path come from the gateway: one folder per full remote
    // path (a hash, never a joined path), so two `report.md`s in different
    // folders never share a local copy.
    let file = crate::chat::downloads::file_name(&path);
    let name = file.to_string_lossy().into_owned();
    let dir = crate::chat::downloads::dir_for("output", &[&thread, &path]);
    let local = dir.join(&file);
    let Some(x) = side_mut(s) else { return };
    x.outputs.opened = Some(Opened::loading(name, local));
    x.outputs.opened_path = Some(path.clone());
    let generation = x.outputs.open_gen.bump();
    let asked = thread.clone();
    jobs::run(
        s,
        "outputs",
        move |c| async move {
            let bytes = c.thread_file_bytes(&asked, &path).await?;
            crate::chat::downloads::save_async(dir, file, bytes)
                .await
                .map_err(|e| ClientError::Decode(format!("Couldn't save the file: {e}")))
        },
        move |s, result, tx| match result {
            Ok(local) => read_into(s, thread, generation, local, true),
            Err(e) => land(
                s,
                &thread,
                generation,
                preview::Preview::Failed(e.to_string()),
                tx,
            ),
        },
    );
}

/// Preview a file on this Mac in the pane, as Files does.
pub(super) fn open_local(s: &mut State, path: PathBuf) {
    let Some(thread) = thread_id(s) else { return };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let Some(x) = side_mut(s) else { return };
    x.outputs.opened = Some(Opened::loading(name, path.clone()));
    x.outputs.opened_path = None;
    let generation = x.outputs.open_gen.bump();
    read_into(s, thread, generation, path, false);
}

fn read_into(s: &State, thread: String, generation: Generation, local: PathBuf, fetched: bool) {
    jobs::blocking(
        s,
        move || {
            let read = preview::read(&local);
            (read, local)
        },
        move |s, (read, local), tx| {
            // A copy already on screen was just rewritten.
            if fetched && matches!(read, preview::Preview::Native) {
                crate::native_view::refresh(&crate::native_view::Source::File(local));
            }
            land(s, &thread, generation, read, tx);
        },
    );
}

fn land(s: &mut State, thread: &str, generation: Generation, read: preview::Preview, tx: &mut Tx) {
    if let Some(x) = side_of(s, thread).filter(|x| x.outputs.open_gen == generation)
        && let Some(opened) = x.outputs.opened.as_mut()
    {
        preview::land(opened, read, tx);
    }
}

fn close_preview(s: &mut State) {
    if let Some(x) = side_mut(s) {
        x.outputs.opened = None;
        x.outputs.opened_path = None;
        // A read still in flight must not reopen it.
        x.outputs.open_gen.bump();
    }
}

/// The files before and after the open one in the list, if it is listed.
fn neighbours(o: &OutputsState) -> (Option<String>, Option<String>) {
    let Some(open) = o.opened_path.as_deref() else {
        return (None, None);
    };
    let rows = rows(o, Local::now());
    let files: Vec<&Node> = entries(&rows).filter(|n| !n.dir).collect();
    let Some(at) = files.iter().position(|n| n.path == open) else {
        return (None, None);
    };
    let path = |ix: Option<usize>| ix.and_then(|ix| files.get(ix)).map(|n| n.path.clone());
    (path(at.checked_sub(1)), path(at.checked_add(1)))
}

/// The file `by` places after (or before) the open one in the list.
fn neighbour(o: &OutputsState, by: isize) -> Option<String> {
    let (before, after) = neighbours(o);
    if by < 0 { before } else { after }
}

fn step(s: &mut State, by: isize) {
    if let Some(path) = side(s).and_then(|x| neighbour(&x.outputs, by)) {
        open(s, path);
    }
}

/// Open the match under the cursor: a file previews, a folder opens in
/// the tree (the filter clears to show it).
fn open_cursor(s: &mut State) {
    let Some(x) = side(s) else { return };
    let rows = rows(&x.outputs, Local::now());
    let Some(node) = entries(&rows).nth(x.outputs.cursor).cloned() else {
        return;
    };
    press(s, &node);
}

fn press(s: &mut State, node: &Node) {
    if !node.dir {
        open(s, node.path.clone());
        return;
    }
    let filtering = side(s).is_some_and(|x| !x.outputs.needle().is_empty());
    if !filtering {
        toggle(s, node.path.clone());
        return;
    }
    // A folder among the matches: show it open in the tree, with every
    // folder above it.
    let mut above = Vec::new();
    let mut at = node.path.as_str();
    while let Some((parent, _)) = at.rsplit_once('/') {
        if parent.len() <= ROOT.len() {
            break;
        }
        above.push(parent.to_string());
        at = parent;
    }
    if let Some(x) = side_mut(s) {
        x.outputs.filter = TextEdit::new("");
        x.outputs.cursor = 0;
        x.outputs.expanded.extend(above);
        x.outputs.expanded.insert(node.path.clone());
    }
    refresh(s);
}

// ── view ──

/// The header's one line for the tab.
pub(super) fn status(s: &State) -> (String, Tone) {
    let Some(o) = side(s).map(|x| &x.outputs) else {
        return ("Outputs".into(), Tone::Quiet);
    };
    let Some(top) = o.children.get(TOP).filter(|_| o.loaded) else {
        return ("Outputs".into(), Tone::Quiet);
    };
    let plural = |n: usize, one: &str, many: &str| match n {
        1 => format!("1 {one}"),
        n => format!("{n} {many}"),
    };
    let folders = top.iter().filter(|n| n.dir).count();
    let files = top.len() - folders;
    let fresh = o
        .children
        .values()
        .flatten()
        .filter(|n| !n.dir && o.fresh(n))
        .count();
    let mut parts = Vec::new();
    if files > 0 || folders == 0 {
        parts.push(plural(files, "file", "files"));
    }
    if folders > 0 {
        parts.push(plural(folders, "folder", "folders"));
    }
    if top.is_empty() {
        return ("No files yet".into(), Tone::Quiet);
    }
    if fresh > 0 {
        parts.push(format!("{fresh} new"));
    }
    (parts.join(" · "), Tone::Quiet)
}

pub(super) fn view(s: &State, k: &Kit, width: f32) -> El {
    let Some(x) = side(s) else {
        return ui::loading(k);
    };
    let o = &x.outputs;
    if width >= SPLIT_MIN {
        let list_w = (width * 0.36).clamp(250., 340.).round();
        let right = match o.opened.as_ref() {
            Some(opened) => ui::fill_col()
                .key(format!("outputs-pane-{}", opened.path.display()))
                .transition(motion::fade())
                .child(toolbar(s, k, o, opened, true))
                .child(preview::body(s, k, opened, &preview_key(opened))),
            None => ui::fill_col()
                .key("outputs-pane-none")
                .transition(motion::fade())
                .child(ui::blank(
                    s,
                    &icons::FILE_TEXT,
                    "Nothing open",
                    "Pick a file to read it here.",
                    None,
                )),
        };
        return row()
            .w_full()
            .grow(1.)
            .min_h(0.)
            .child(
                col()
                    .w(list_w)
                    .h_full()
                    .child(listing(s, k, x, list_w))
                    .child(
                        el().pin(None, Some(0.), Some(0.), Some(0.))
                            .w(1.)
                            .fill(s.palette.border),
                    ),
            )
            .child(col().grow(1.).min_w(0.).h_full().child(right));
    }
    match o.opened.as_ref() {
        Some(opened) => drill::level(
            "outputs",
            Level::Detail,
            ui::fill_col()
                .child(toolbar(s, k, o, opened, false))
                .child(preview::body(s, k, opened, &preview_key(opened))),
        ),
        None => drill::level("outputs", Level::List, listing(s, k, x, width)),
    }
}

/// The preview's scroll key: one per file, so each file opens at its own
/// place instead of where the last one was left.
fn preview_key(opened: &Opened) -> String {
    format!("outputs-preview-{}", opened.path.display())
}

/// The filter, the order switch and the list below them.
fn listing(s: &State, k: &Kit, x: &SideState, width: f32) -> El {
    let p = &s.palette;
    let o = &x.outputs;
    if !o.loaded {
        return match &o.error {
            Some(e) => failed(s, k, e),
            None => ui::loading(k),
        };
    }
    if o.children.get(TOP).is_none_or(Vec::is_empty) {
        return ui::blank(
            s,
            &icons::FILE_TEXT,
            "No files yet",
            "Reports, exports and anything else this conversation writes show up here, ready to open.",
            None,
        );
    }
    let query = o.needle();
    let list = std::rc::Rc::new(rows(o, Local::now()));

    let mut bar = row().w_full().px(8.).pt(2.).pb(6.).gap(6.).items_center();
    bar = bar.child(
        row().grow(1.).min_w(0.).child(
            TextInput::new(&o.filter)
                .width(None)
                .leading_icon(&icons::SEARCH)
                .placeholder("Filter files")
                .label("Filter files")
                .on_edit(|s: &mut State| &mut side_total(s).outputs.filter)
                .on_change(|s: &mut State, _| {
                    side_total(s).outputs.cursor = 0;
                    if side(s).is_some_and(|x| !x.outputs.needle().is_empty()) {
                        read_index(s);
                    }
                })
                .on_submit(|s: &mut State, _| open_cursor(s))
                .on_key(|s: &mut State, ev: &KeyEvent, tx| {
                    let o = &mut side_total(s).outputs;
                    let count = entries(&rows(o, Local::now())).count();
                    let to = match ev.key {
                        Key::Down => (o.cursor + 1).min(count.saturating_sub(1)),
                        Key::Up => o.cursor.saturating_sub(1),
                        Key::Escape if !o.filter.text.is_empty() => {
                            o.filter = TextEdit::new("");
                            o.cursor = 0;
                            return true;
                        }
                        _ => return false,
                    };
                    o.cursor = to;
                    let key = entries(&rows(o, Local::now()))
                        .nth(to)
                        .map(|n| format!("output-{}", n.path));
                    if let Some(key) = key {
                        tx.scroll_into_view(key);
                    }
                    true
                })
                .build(k)
                .key("outputs-filter"),
        ),
    );
    // Sizes and times come from the backend; without them there is one order.
    if o.dated() && query.is_empty() {
        bar = bar.child(kit::segmented(
            s,
            "outputs-sort",
            &["Recent", "Name"],
            match o.sort {
                Sort::Recent => 0,
                Sort::Name => 1,
            },
            false,
            |s: &mut State, ix| {
                if let Some(x) = side_mut(s) {
                    x.outputs.sort = if ix == 0 { Sort::Recent } else { Sort::Name };
                }
            },
        ));
    }

    let mut out = ui::fill_col().child(bar);
    if let Some(e) = &o.error {
        out = out.child(ui::error_line(s, e.clone()).key("outputs-error"));
    }
    if list.is_empty() {
        let note = if o.index_loading {
            "Searching…".to_string()
        } else {
            format!("Nothing matches “{}”.", o.filter.text.trim())
        };
        return out.child(ui::empty(s, note).key("outputs-no-match"));
    }
    let has_dirs = query.is_empty() && o.children.get(TOP).is_some_and(|t| t.iter().any(|n| n.dir));
    let filtering = !query.is_empty();
    let keys = list.clone();
    out = out.child(ui::virtual_scroll(
        "outputs-list",
        list.len(),
        ROW_H,
        move |_, i| keys.get(i).map(Row::key).unwrap_or_default(),
        move |s, i| match (side(s), list.get(i)) {
            (Some(_), Some(Row::Heading(label))) => heading(s, label, i == 0),
            (
                Some(x),
                Some(Row::Entry {
                    node,
                    depth,
                    within,
                }),
            ) => {
                // Matches are all entries, so a match's place is its row's.
                let nth = i;
                entry(
                    s,
                    &x.outputs,
                    node,
                    Shape {
                        depth: *depth,
                        within: within.as_deref(),
                        has_dirs,
                        width,
                        cursor: filtering && nth == x.outputs.cursor,
                    },
                )
            }
            _ => el(),
        },
    ));
    if filtering && o.index_partial {
        out = out.child(el().w_full().px(12.).py(6.).child(ui::line(
            "This workspace is large: some files may not be searched.",
            xs(),
            p.text_faint,
        )));
    }
    out
}

/// The first listing failed: the reason and a way to try again.
fn failed(s: &State, k: &Kit, error: &str) -> El {
    ui::blank(
        s,
        &icons::TRIANGLE_ALERT,
        "Couldn't read the files",
        error.to_string(),
        Some(
            ui::outline("Try again")
                .on_press(refresh)
                .build(k)
                .key("outputs-retry"),
        ),
    )
}

/// A day heading. The first one sits tight under the filter.
fn heading(s: &State, label: &str, first: bool) -> El {
    row()
        .w_full()
        .h(ROW_H)
        .px(16.)
        .pb(if first { 8. } else { 5. })
        .items_end()
        .child(ui::line(
            label.to_string(),
            ui::micro_semi(),
            s.palette.text_faint,
        ))
}

/// How one entry's row is laid out.
struct Shape<'a> {
    depth: usize,
    within: Option<&'a str>,
    /// The listing has folders, so every row keeps the chevron's column.
    has_dirs: bool,
    width: f32,
    /// The filter's Return opens this row.
    cursor: bool,
}

/// The glyph a file's extension earns.
fn glyph(node: &Node, open: bool) -> &'static Icon {
    if node.dir {
        return if open {
            &icons::FOLDER_OPEN
        } else {
            &icons::FOLDER
        };
    }
    let ext = node
        .name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        e if preview::is_image(e) => &icons::IMAGE,
        "md" | "markdown" | "txt" | "pdf" | "doc" | "docx" | "rtf" | "pages" | "odt" => {
            &icons::FILE_TEXT
        }
        "html" | "htm" => &icons::GLOBE,
        "csv" | "tsv" | "xls" | "xlsx" | "numbers" | "ods" | "parquet" => &icons::LAYOUT_GRID,
        "mp3" | "wav" | "m4a" | "ogg" | "flac" | "aac" => &icons::AUDIO_LINES,
        "mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v" => &icons::PLAY,
        "ppt" | "pptx" | "key" | "odp" => &icons::LAYOUT_DASHBOARD,
        "rs" | "py" | "js" | "mjs" | "ts" | "tsx" | "jsx" | "sh" | "bash" | "zsh" | "go" | "rb"
        | "java" | "kt" | "swift" | "c" | "h" | "cc" | "cpp" | "cs" | "php" | "sql" | "lua"
        | "json" | "jsonc" | "toml" | "yaml" | "yml" | "xml" | "css" | "scss" | "tex" => {
            &icons::FILE_CODE
        }
        _ => &icons::FILE,
    }
}

/// "now", "5m", "3h", "2d", then a date.
fn age(at: i64, now: DateTime<Local>) -> String {
    let secs = (now.timestamp_millis() - at) / 1000;
    match secs {
        s if s < 60 => "now".into(),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s if s < 7 * 86_400 => format!("{}d", s / 86_400),
        _ => Local
            .timestamp_millis_opt(at)
            .single()
            .map(|t| t.format("%-d %b").to_string())
            .unwrap_or_default(),
    }
}

fn entry(s: &State, o: &OutputsState, node: &Node, shape: Shape<'_>) -> El {
    let p = &s.palette;
    let open = node.dir && o.expanded.contains(&node.path);
    let showing = o.opened_path.as_deref() == Some(node.path.as_str());
    // The name keeps its extension when it has to shorten.
    let (stem, ext) = match node.name.rsplit_once('.') {
        Some((stem, ext)) if !node.dir && !stem.is_empty() && ext.len() <= 8 => {
            (stem.to_string(), format!(".{ext}"))
        }
        _ => (node.name.clone(), String::new()),
    };
    let ink = if showing || node.dir {
        p.text
    } else {
        p.text.alpha(0.92)
    };
    let mut line = row()
        .key(format!("output-{}", node.path))
        .role("button")
        .label(node.name.clone())
        .focusable(true)
        .focus_ring(2., -2., crate::design::kit(p).c.border_focus)
        .w_full()
        .h(ROW_H - 2.)
        .pl(8. + shape.depth as f32 * INDENT)
        .pr(10.)
        .gap(8.)
        .items_center()
        .radius(crate::design::ROW_RADIUS)
        .fill(if showing {
            p.active
        } else if shape.cursor {
            p.hover
        } else {
            rune::Color::TRANSPARENT
        })
        .hover(if showing { p.active } else { p.hover })
        .press(p.hover)
        .hover_motion(motion::HOVER, motion::HOVER)
        .press_scale(motion::PRESS_CARD)
        .cursor(rune::Cursor::Pointer);
    if shape.has_dirs {
        line = line.child(if node.dir {
            kit::chevron("chevron", open, Turn::Disclose, 11., p.text_faint)
        } else {
            el().w(11.)
        });
    }
    line = line
        .child(icon(glyph(node, open), 14.).color(if node.dir {
            p.text_muted
        } else {
            p.text_faint
        }))
        .child(
            row()
                .grow(1.)
                .min_w(0.)
                .items_center()
                .child(
                    ui::line(stem, sm(), ink)
                        .shrink()
                        .min_w(0.)
                        .help_when_truncated(node.name.clone()),
                )
                .child(ui::line(ext, sm(), p.text_muted)),
        );
    if node.dir {
        line = line.expanded(open);
    }
    if let Some(dir) = shape.within {
        line = line.child(
            ui::line(dir.to_string(), xs(), p.text_faint)
                .shrink()
                .min_w(0.)
                .max_w(shape.width * 0.4),
        );
    }
    if o.fresh(node) {
        line = line.child(ui::dot(p.accent, 5.).help("Changed in the latest turn"));
    }
    if shape.within.is_none() {
        if let Some(size) = node.size.filter(|_| !node.dir && shape.width >= SIZE_MIN) {
            line = line.child(row().w(62.).justify_end().child(ui::line(
                zlo_client::attachments::format_bytes(size),
                xs(),
                p.text_faint,
            )));
        }
        if let Some(at) = node.modified {
            line = line.child(row().min_w(26.).justify_end().child(
                ui::line(age(at, Local::now()), xs(), p.text_faint).help(jobs::when(
                    Utc.timestamp_millis_opt(at).single().unwrap_or_default(),
                )),
            ));
        }
    }
    let node = node.clone();
    el().w_full()
        .h(ROW_H)
        .px(6.)
        .child(line.on_press(move |s: &mut State| press(s, &node)))
}

/// The open file's bar: back (or close, beside the list), its name with
/// size and age, the previous and next file, then Open and Reveal.
fn toolbar(s: &State, k: &Kit, o: &OutputsState, opened: &Opened, beside: bool) -> El {
    let p = &s.palette;
    let node = o.opened_path.as_deref().and_then(|path| o.node(path));
    let mut facts = Vec::new();
    if let Some(dir) = o.opened_path.as_deref().and_then(within) {
        facts.push(dir);
    }
    if let Some(size) = node.and_then(|n| n.size) {
        facts.push(zlo_client::attachments::format_bytes(size));
    }
    if let Some(at) = node
        .and_then(|n| n.modified)
        .and_then(|ms| Utc.timestamp_millis_opt(ms).single())
    {
        facts.push(jobs::ago(at));
    }
    let mut title = col().grow(1.).min_w(0.).child(
        ui::line(opened.title.clone(), sm_med(), p.text).help_when_truncated(opened.title.clone()),
    );
    if !facts.is_empty() {
        title = title.child(ui::line(facts.join(" · "), xs(), p.text_faint));
    }
    let (open, reveal) = (opened.path.clone(), opened.path.clone());
    let mut bar = row().w_full().px(8.).h(44.).gap(2.).items_center().child(
        if beside {
            ui::ibtn(&icons::CLOSE, "Close")
        } else {
            ui::ibtn(&icons::ARROW_LEFT, "Back to the files")
        }
        .on_press(close_preview)
        .build(k)
        .key("outputs-back"),
    );
    bar = bar.child(el().w(4.)).child(title);
    // Only where there is a file to go to: a lone file has neither.
    let (before, after) = neighbours(o);
    if before.is_some() || after.is_some() {
        for (to, glyph, tip, key) in [
            (before, &icons::CHEVRON_UP, "Previous file", "outputs-prev"),
            (after, &icons::CHEVRON_DOWN, "Next file", "outputs-next"),
        ] {
            let by = if key == "outputs-prev" { -1 } else { 1 };
            bar = bar.child(
                ui::ibtn(glyph, tip)
                    .disabled(to.is_none())
                    .on_press(move |s: &mut State| step(s, by))
                    .build(k)
                    .key(key),
            );
        }
    }
    bar = bar
        .child(
            ui::ibtn(&icons::EXTERNAL_LINK, "Open in its app")
                .on_press(move |_: &mut State| ui::open_path(&open, false))
                .build(k)
                .key("outputs-open"),
        )
        .child(
            ui::ibtn(&icons::FOLDER, "Show in Finder")
                .on_press(move |_: &mut State| ui::open_path(&reveal, true))
                .build(k)
                .key("outputs-reveal"),
        );
    col()
        .w_full()
        .child(bar)
        .child(el().w_full().h(1.).fill(p.border))
}

/// The Outputs tab's refresh button, for the dock's title row.
pub(super) fn actions(s: &State, k: &Kit) -> Vec<El> {
    let Some(o) = side(s).map(|x| &x.outputs) else {
        return Vec::new();
    };
    let variant = rune_kit::IconButtonVariant::GhostMuted;
    let ink = kit::icon_ink(k, variant);
    vec![kit::glyph_button(
        k,
        "outputs-refresh",
        variant,
        "Refresh outputs",
        kit::busy_glyph(
            "outputs-refresh-glyph",
            &icons::REFRESH_CW,
            o.refreshing,
            16.,
            ink,
        ),
        |s: &mut State, _| refresh(s),
    )]
}

/// A fixture listing for scenes: `entries` at the root, `inside` the
/// folders named, the latest turn started `turn_ago_ms` ago.
pub(super) fn fixture(
    x: &mut SideState,
    entries: Vec<ProjectFsEntry>,
    inside: Vec<(&str, Vec<ProjectFsEntry>)>,
    turn_ago_ms: i64,
) {
    let o = &mut x.outputs;
    o.children.insert(TOP.into(), nodes(entries));
    for (dir, list) in inside {
        o.expanded.insert(dir.to_string());
        o.children.insert(dir.to_string(), nodes(list));
    }
    o.loaded = true;
    o.turn_started = Some(Utc::now().timestamp_millis() - turn_ago_ms);
}

/// Scenes: the filter as typed.
pub(super) fn fixture_filter(x: &mut SideState, text: &str) {
    x.outputs.filter = TextEdit::new(text);
}

/// Scenes: an empty workspace, listed.
pub(super) fn fixture_empty(x: &mut SideState) {
    x.outputs.children.insert(TOP.into(), Vec::new());
    x.outputs.loaded = true;
}

/// Scenes: a Markdown file open in the preview.
pub(super) fn fixture_open(x: &mut SideState, path: &str, text: &str) {
    let name = path.rsplit('/').next().unwrap_or(path).to_string();
    x.outputs.opened = Some(Opened {
        title: name,
        path: PathBuf::from(path),
        preview: preview::Preview::Text {
            text: text.into(),
            lang: None,
            cut: false,
        },
    });
    x.outputs.opened_path = Some(path.into());
}

#[cfg(test)]
#[path = "outputs_tests.rs"]
mod tests;
