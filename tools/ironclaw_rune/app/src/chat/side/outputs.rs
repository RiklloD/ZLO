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
use rune::{TextEdit, Tx};
use zlo_client::ClientError;
use zlo_client::workspace_views::{ProjectFsEntry, ProjectFsEntryKind};

use super::preview::{self, Opened};
use super::{SideState, Tab, side, side_mut, side_of, tab_shown, thread_id};
use crate::jobs::{self, Generation};
use crate::state::State;

mod shelf;
mod view;
pub(super) use view::{actions, status, view};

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
                    // The index is of the old listing: drop it, and any read
                    // of it still on its way.
                    o.index = None;
                    o.index_gen.bump();
                    o.index_loading = false;
                    o.index_partial = false;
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
    // Without a filter no row is highlighted, so Return has nothing to open.
    if x.outputs.needle().is_empty() {
        return;
    }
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
        x.outputs.filter.clear();
        x.outputs.cursor = 0;
        x.outputs.expanded.extend(above);
        x.outputs.expanded.insert(node.path.clone());
    }
    refresh(s);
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
