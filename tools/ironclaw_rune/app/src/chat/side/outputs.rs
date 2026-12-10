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

use chrono::Utc;
use rune::{TextEdit, Tx};
use zlo_client::ClientError;
use zlo_client::workspace_views::{ProjectFsEntry, ProjectFsEntryKind};

use super::preview::{self, Opened};
use super::{SideState, Tab, side, side_mut, side_of, tab_shown, thread_id};
use crate::jobs::{self, Generation};
use crate::state::State;

mod cards;
mod delta;
mod peek;
mod sheet;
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

/// What the tab shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Mode {
    /// What the conversation made, turn by turn, as cards.
    #[default]
    Shelf,
    /// The workspace's folders, as a tree.
    Files,
}

/// Folders one listing reads into, and entries it holds, at most: the
/// shelf is of what a conversation made, not of a whole checkout.
const CRAWL_DIRS: usize = 30;
const CRAWL_ENTRIES: usize = 2_500;
/// Cards whose peeks are read after a listing.
const PEEKS: usize = 24;
/// While a turn runs and the tab shows, the workspace is read this often.
const WATCH_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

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
    /// Shelf (what was made, turn by turn) or Files (the folders).
    mode: Mode,
    /// The one kind of file the shelf shows, when narrowed.
    lens: Option<shelf::Kind>,
    /// Files a reply named: the shelf's deliverables ([`shelf::mentioned`]).
    named: HashSet<String>,
    /// Turns whose working files are unfolded, by section key.
    unfolded: HashSet<String>,
    /// What the shelf's cards show of their files.
    peeks: peek::Peeks,
    /// Every file's modified time when the latest turn began: a file that
    /// changed since was edited, one that was not there is new.
    before_turn: Option<HashSet<String>>,
    /// The modified time `opened` was read at: a later one reloads it.
    opened_stamp: Option<i64>,
    /// The shelf's lead file, kept loaded for a wide pane's stage while
    /// nothing is picked, and the path and time it was read at.
    lead: Option<Opened>,
    lead_at: Option<(String, Option<i64>)>,
    lead_gen: Generation,
    /// The shelf as arranged, with what its header and lens say, worked
    /// out when a listing lands or a pin or the lens changes
    /// ([`rearrange`]), never per frame.
    arranged: shelf::Shelf,
    kinds: Vec<(shelf::Kind, usize)>,
    total: usize,
    fresh_total: usize,
    /// The conversation's prompts the shelf was arranged by.
    prompts: Vec<zlo_client::transcript::Prompt>,
    /// What a staged file held before the agent rewrote it, by path, as
    /// its diff against what it holds now (worked out once, when the new
    /// text lands). Only for files the stage showed twice.
    befores: HashMap<String, Before>,
    /// The lead being loaded: its path and modified time.
    lead_want: Option<(String, Option<i64>)>,
    /// The lead whose load failed: not asked for again until it changes
    /// or the person refreshes.
    lead_failed: Option<(String, Option<i64>)>,
    /// The pane's width when last drawn: the stage follows the shelf's
    /// lead only in a pane wide enough to show both.
    pane_w: std::cell::Cell<f32>,
    /// Bumped per watch timer; an older one ends itself.
    watch_gen: Generation,
    /// How far the staged picture is zoomed and where it is panned to.
    zoom: rune_kit::StageZoom,
    /// The staged file as a table, when it is one ([`sheet`]).
    sheet: Option<sheet::Sheet>,
    /// The stage shows the staged file's changes, not the file.
    diffing: bool,
    /// The watch timer is set ([`watch`]).
    watching: bool,
    /// Scenes: the prompts the shelf is arranged by, in place of the
    /// transcript's (a fixture chat has rows but no stored timeline).
    scene_prompts: Option<Vec<zlo_client::transcript::Prompt>>,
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
            filter: TextEdit::new(""),
            index: None,
            index_partial: false,
            index_loading: false,
            cursor: 0,
            opened: None,
            opened_path: None,
            mode: Mode::default(),
            lens: None,
            named: HashSet::new(),
            unfolded: HashSet::new(),
            peeks: peek::Peeks::default(),
            before_turn: None,
            opened_stamp: None,
            lead: None,
            lead_at: None,
            lead_gen: Generation::default(),
            arranged: shelf::Shelf::default(),
            kinds: Vec::new(),
            total: 0,
            fresh_total: 0,
            prompts: Vec::new(),
            befores: HashMap::new(),
            lead_want: None,
            lead_failed: None,
            pane_w: std::cell::Cell::new(0.),
            watch_gen: Generation::default(),
            zoom: rune_kit::StageZoom::default(),
            sheet: None,
            diffing: false,
            watching: false,
            scene_prompts: None,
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

    /// Every file listed, folders left out.
    fn files(&self) -> Vec<Node> {
        let mut seen = HashSet::new();
        self.children
            .values()
            .flatten()
            .filter(|n| !n.dir && seen.insert(n.path.as_str()))
            .cloned()
            .collect()
    }

    /// Arrange the shelf again from what is listed: after a listing, a
    /// pin, or a change of lens.
    fn rearrange(&mut self, prompts: Vec<zlo_client::transcript::Prompt>, pins: &[String]) {
        let files = self.files();
        self.total = files.len();
        self.fresh_total = files.iter().filter(|f| self.fresh(f)).count();
        self.kinds = shelf::Kind::ALL
            .iter()
            .map(|k| {
                let n = files
                    .iter()
                    .filter(|f| shelf::Kind::of(&f.name) == *k)
                    .count();
                (*k, n)
            })
            .filter(|(_, n)| *n > 0)
            .collect();
        self.arranged = shelf::arrange(&files, &prompts, &self.named, pins, self.lens);
        self.prompts = prompts;
    }

    /// What the latest turn did to `node`, if anything.
    fn change(&self, node: &Node) -> Option<Change> {
        if !self.fresh(node) {
            return None;
        }
        Some(
            match self.before_turn.as_ref().map(|b| b.contains(&node.path)) {
                Some(true) => Change::Edited,
                _ => Change::New,
            },
        )
    }

    fn node(&self, path: &str) -> Option<&Node> {
        self.children
            .values()
            .flatten()
            .chain(self.index.iter().flatten())
            .find(|n| n.path == path)
    }
}

/// A staged file's difference from what it held before it was rewritten.
struct Before {
    added: usize,
    removed: usize,
    rows: Vec<delta::Row>,
}

/// From this pane width the shelf stays beside the stage.
pub(super) const SPLIT_MIN: f32 = 620.;

impl OutputsState {
    /// The pane is wide enough to show the shelf and the stage together.
    fn wide(&self) -> bool {
        self.pane_w.get() >= SPLIT_MIN
    }

    /// The file a wide pane's stage shows: the person's pick, else the
    /// lead it follows.
    pub(super) fn staged(&self) -> Option<&Opened> {
        self.opened
            .as_ref()
            .or_else(|| self.lead.as_ref().filter(|_| self.wide()))
    }
}

/// What the latest turn did to a file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Change {
    New,
    Edited,
}

/// The open thread's prompts and pins: what the shelf is arranged by.
fn story(s: &State) -> (Vec<zlo_client::transcript::Prompt>, Vec<String>) {
    let Some(c) = s.chat.as_ref() else {
        return (Vec::new(), Vec::new());
    };
    (
        c.side
            .outputs
            .scene_prompts
            .clone()
            .unwrap_or_else(|| c.transcript.prompts()),
        s.prefs
            .output_pins
            .get(&c.thread_id)
            .cloned()
            .unwrap_or_default(),
    )
}

/// Everything the agent said in the open conversation, lowercased: where
/// the shelf looks for the files it named.
fn said(s: &State) -> String {
    use zlo_client::transcript::Row as Line;
    let mut out = String::new();
    for row in super::bridge::rows(s) {
        if let Line::Assistant { text, .. } | Line::WorkSummary { text, .. } = &**row {
            out.push_str(&text.to_lowercase());
            out.push('\n');
        }
    }
    out
}

/// Arrange the open thread's shelf again ([`OutputsState::rearrange`]).
fn rearrange(s: &mut State) {
    let (prompts, pins) = story(s);
    if let Some(x) = side_mut(s) {
        x.outputs.rearrange(prompts, &pins);
    }
}

/// Narrow the shelf to one kind of file, or show them all.
fn set_lens(s: &mut State, lens: Option<shelf::Kind>) {
    if let Some(x) = side_mut(s) {
        x.outputs.lens = lens;
    }
    rearrange(s);
}

/// Pin or unpin a file on the open thread's shelf.
fn toggle_pin(s: &mut State, path: String) {
    let Some(thread) = thread_id(s) else { return };
    s.update_prefs(|p| {
        let pins = p.output_pins.entry(thread).or_default();
        match pins.iter().position(|x| *x == path) {
            Some(ix) => {
                pins.remove(ix);
            }
            None => pins.push(path),
        }
        p.output_pins.retain(|_, pins| !pins.is_empty());
    });
    rearrange(s);
}

// ── the rows the Files tree and the filter show ──

/// One row: a file or folder, how deep it sits, and (for a filter's
/// match) the folder it is in.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    node: Node,
    depth: usize,
    within: Option<String>,
}

impl Row {
    fn key(&self) -> String {
        format!("output-{}", self.node.path)
    }
}

fn by_name(a: &Node, b: &Node) -> std::cmp::Ordering {
    a.name
        .to_lowercase()
        .cmp(&b.name.to_lowercase())
        .then_with(|| a.name.cmp(&b.name))
}

/// Folders first, then by name.
fn sorted(nodes: &[Node]) -> Vec<&Node> {
    let mut out: Vec<&Node> = nodes.iter().collect();
    out.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| by_name(a, b)));
    out
}

/// The parent folder of a scoped path, relative to the workspace root
/// (`None` at the root).
fn within(path: &str) -> Option<String> {
    let rel = path.strip_prefix(ROOT).unwrap_or(path).trim_matches('/');
    rel.rsplit_once('/').map(|(dir, _)| dir.to_string())
}

/// The rows now: a filter's matches, else the folders as a tree.
fn rows(o: &OutputsState) -> Vec<Row> {
    let query = o.needle();
    if !query.is_empty() {
        return matches(o, &query);
    }
    let Some(top) = o.children.get(TOP) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for node in sorted(top) {
        push_tree(o, node, 0, &mut out);
    }
    out
}

fn push_tree(o: &OutputsState, node: &Node, depth: usize, out: &mut Vec<Row>) {
    out.push(Row {
        node: node.clone(),
        depth,
        within: None,
    });
    if !node.dir || !o.expanded.contains(&node.path) {
        return;
    }
    if let Some(children) = o.children.get(&node.path) {
        for child in sorted(children) {
            push_tree(o, child, depth + 1, out);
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
        .map(|(_, n)| Row {
            node: n.clone(),
            depth: 0,
            within: within(&n.path),
        })
        .collect()
}

/// The rows' files and folders, in order: what the cursor counts over.
fn entries(rows: &[Row]) -> impl Iterator<Item = &Node> {
    rows.iter().map(|r| &r.node)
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
        let o = &mut x.outputs;
        o.turn_started = Some(Utc::now().timestamp_millis());
        o.before_turn = o.loaded.then(|| {
            o.children
                .values()
                .flatten()
                .filter(|n| !n.dir)
                .map(|n| n.path.clone())
                .collect()
        });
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
            // The open folders first, then the rest breadth first, within
            // the crawl's bounds: the shelf wants every file's time, and a
            // conversation's own folders are few.
            let mut queue: std::collections::VecDeque<String> = dirs.into_iter().collect();
            let below = |entries: &[ProjectFsEntry]| -> Vec<String> {
                entries
                    .iter()
                    .filter(|e| matches!(e.kind, ProjectFsEntryKind::Directory))
                    .filter(|e| !shelf::bulk_dir(&e.name))
                    .map(|e| e.path.clone())
                    .collect()
            };
            queue.extend(below(&top.entries));
            let mut asked_for = HashSet::new();
            let mut held = top.entries.len();
            let mut folders = Vec::new();
            while let Some(dir) = queue.pop_front() {
                if folders.len() >= CRAWL_DIRS || held >= CRAWL_ENTRIES {
                    break;
                }
                if !asked_for.insert(dir.clone()) {
                    continue;
                }
                let listed = c.thread_files(&asked, Some(&dir)).await;
                if let Ok(list) = &listed {
                    held += list.entries.len();
                    queue.extend(below(&list.entries));
                }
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
            settle(s, &thread);
        },
    );
}

/// A listing landed: work out which files the replies named, read the
/// cards' peeks, keep the stage's lead loaded, and reload the open file if
/// the agent rewrote it.
fn settle(s: &mut State, thread: &str) {
    if thread_id(s).as_deref() != Some(thread) {
        return;
    }
    let spoken = said(s);
    let (prompts, pins) = story(s);
    let Some(x) = side_mut(s) else { return };
    let o = &mut x.outputs;
    if !o.loaded {
        return;
    }
    let files = o.files();
    o.named = shelf::mentioned(&files, &spoken);
    let live: HashSet<&str> = files.iter().map(|f| f.path.as_str()).collect();
    o.peeks.keep(&|path| live.contains(path));
    // Peeks and the lead are of the whole shelf, whatever the lens shows.
    let shelf = shelf::arrange(&files, &prompts, &o.named, &pins, None);
    o.rearrange(prompts, &pins);
    let cards: Vec<Node> = shelf
        .cards()
        .filter(|n| peek::wanted(n) && o.peeks.stale(n))
        .take(PEEKS)
        .cloned()
        .collect();
    for node in &cards {
        o.peeks.begin(node);
    }
    // The file on stage, rewritten since it was read: load it again in
    // place (its preview stays until the new one lands).
    let reopen = o.opened_path.clone().filter(|path| {
        o.node(path)
            .is_some_and(|n| n.modified.is_some() && n.modified != o.opened_stamp)
    });
    // Only a pane wide enough for shelf and stage keeps the lead loaded;
    // a narrow one fetches nothing it will not show.
    let lead = shelf
        .lead()
        .cloned()
        .filter(|_| o.wide() && o.opened.is_none());
    let follow = lead.filter(|n| {
        let at = Some((n.path.clone(), n.modified));
        o.lead_at != at && o.lead_want != at && o.lead_failed != at
    });
    if o.opened.is_some() || shelf.lead().is_none() || !o.wide() {
        o.lead = None;
        o.lead_at = None;
        o.lead_want = None;
    }
    for node in cards {
        read_peek(s, thread.to_string(), node);
    }
    if let Some(path) = reopen {
        open(s, path);
    }
    if let Some(node) = follow {
        follow_lead(s, thread.to_string(), node);
    }
}

/// Where a workspace file's copy lands on this computer once fetched (a
/// card's peek, the stage): what Open, Reveal and a drag out hand over.
fn local_copy(s: &State, path: &str) -> Option<PathBuf> {
    let thread = thread_id(s)?;
    let file = crate::chat::downloads::file_name(path);
    Some(crate::chat::downloads::dir_for("output", &[&thread, path]).join(file))
}

/// Put a file into the message being written, as the agent knows it (its
/// workspace path), under any passage the person selected in it.
fn ask_about(s: &mut State, path: &str, passage: Option<String>) {
    let quoted: String = passage
        .iter()
        .flat_map(|text| text.trim().lines())
        .map(|line| format!("> {line}\n"))
        .collect();
    let text = if quoted.is_empty() {
        format!("`{path}` ")
    } else {
        format!("In `{path}`:\n{quoted}\n")
    };
    super::bridge::composer_insert(s, &text);
}

/// A file's right-click menu: what its card and its stage offer, where
/// the pointer is.
fn file_menu(s: &State, path: &str, at: rune::PointerPress, tx: &mut Tx) {
    use rune::{PopupItem, PopupMenu};
    let pinned = s
        .chat
        .as_ref()
        .and_then(|c| s.prefs.output_pins.get(&c.thread_id))
        .is_some_and(|pins| pins.iter().any(|p| p == path));
    let on_disk = local_copy(s, path).filter(|local| local.exists());
    let mut menu = PopupMenu::new()
        .item(PopupItem::new("open", "Open"))
        .item(PopupItem::new("ask", "Ask about this"))
        .item(PopupItem::new(
            "pin",
            if pinned { "Unpin" } else { "Pin to the top" },
        ))
        .item(PopupItem::new("copy", "Copy path"));
    if on_disk.is_some() {
        menu = menu
            .item(PopupItem::new("app", "Open in its app"))
            .item(PopupItem::new("reveal", "Show in Finder"));
    }
    let path = path.to_string();
    tx.popup_menu(menu, at, move |s: &mut State, picked, tx| match picked {
        Some("open") => open(s, path),
        Some("ask") => ask_about(s, &path, None),
        Some("pin") => toggle_pin(s, path),
        Some("copy") => tx.copy(path),
        Some("app") => {
            if let Some(local) = &on_disk {
                super::ui::open_path(local, false);
            }
        }
        Some("reveal") => {
            if let Some(local) = &on_disk {
                super::ui::open_path(local, true);
            }
        }
        _ => {}
    });
}

/// Take the conversation to one of its messages.
fn show_message(s: &mut State, message_id: String) {
    if let Some(thread) = thread_id(s) {
        crate::workspace::open_thread_at(s, thread, message_id);
    }
}

/// The turn that last changed `path`: its prompt's message id and words.
fn turn_of(o: &OutputsState, path: &str) -> Option<(String, String)> {
    let changed = o.node(path)?.modified?;
    let prompt = o.prompts.iter().rev().find(|p| p.sent_ms <= changed)?;
    Some((prompt.message_id.clone(), shelf::heading(&prompt.text)))
}

/// Fetch one card's file and keep its peek.
fn read_peek(s: &mut State, thread: String, node: Node) {
    let (asked, path) = (thread.clone(), node.path.clone());
    jobs::run(
        s,
        "outputs",
        move |c| async move {
            let bytes = c.thread_file_bytes(&asked, &path).await?;
            // Kept on disk too, so the card drags out as a file.
            let file = crate::chat::downloads::file_name(&path);
            let dir = crate::chat::downloads::dir_for("output", &[&asked, &path]);
            if let Err(e) = crate::chat::downloads::save_async(dir, file, bytes.clone()).await {
                tracing::debug!(error = %e, "output copy not saved");
            }
            Ok::<_, ClientError>(bytes)
        },
        move |s, result, _| {
            let peek = match result {
                Ok(bytes) => peek::read(s, &node, bytes),
                // The card shows its kind instead.
                Err(e) => {
                    tracing::debug!(error = %e, "output peek not read");
                    peek::Peek::Plain
                }
            };
            if let Some(x) = side_of(s, &thread) {
                x.outputs.peeks.land(&node.path, node.modified, peek);
            }
        },
    );
}

/// Load the shelf's lead file for a wide pane's stage.
fn follow_lead(s: &mut State, thread: String, node: Node) {
    let file = crate::chat::downloads::file_name(&node.path);
    let name = file.to_string_lossy().into_owned();
    let dir = crate::chat::downloads::dir_for("output", &[&thread, &node.path]);
    let Some(x) = side_mut(s) else { return };
    let o = &mut x.outputs;
    // A lead already on stage stays, with its own facts, until its
    // successor has loaded.
    if o.lead.is_none() {
        o.lead = Some(Opened::loading(name.clone(), dir.join(&file)));
        o.lead_at = Some((node.path.clone(), node.modified));
    }
    let want = (node.path.clone(), node.modified);
    o.lead_want = Some(want.clone());
    let generation = o.lead_gen.bump();
    let (asked, path) = (thread.clone(), node.path.clone());
    jobs::run(
        s,
        "outputs",
        move |c| async move {
            let bytes = c.thread_file_bytes(&asked, &path).await?;
            crate::chat::downloads::save_async(dir, file, bytes)
                .await
                .map_err(|e| ClientError::Decode(format!("Couldn't save the file: {e}")))
        },
        move |s, result, _| {
            let local = match result {
                Ok(local) => local,
                Err(e) => {
                    // The next listing asks again.
                    if let Some(x) =
                        side_of(s, &thread).filter(|x| x.outputs.lead_gen == generation)
                    {
                        let o = &mut x.outputs;
                        o.lead_failed = o.lead_want.take();
                        if o.lead
                            .as_ref()
                            .is_some_and(|lead| matches!(lead.preview, preview::Preview::Loading))
                        {
                            o.lead = None;
                            o.lead_at = None;
                        }
                    }
                    tracing::debug!(error = %e, "output lead not read");
                    return;
                }
            };
            jobs::blocking(
                s,
                move || (preview::read(&local), local),
                move |s, (read, local), _| {
                    if matches!(read, preview::Preview::Native) {
                        crate::native_view::refresh(&crate::native_view::Source::File(
                            local.clone(),
                        ));
                    }
                    let Some(x) = side_of(s, &thread)
                        .filter(|x| x.outputs.lead_gen == generation && x.outputs.opened.is_none())
                    else {
                        return;
                    };
                    let o = &mut x.outputs;
                    let same = o.lead_at.as_ref().is_some_and(|(path, _)| *path == want.0);
                    match (o.lead.as_ref(), same) {
                        // The same lead, rewritten: keep what it held.
                        (Some(was), true) => {
                            keep_before(&mut o.befores, &want.0, &was.preview, &read)
                        }
                        // Another file took the stage: its own view.
                        _ => o.diffing = false,
                    }
                    o.sheet = sheet_of(&want.0, &read);
                    o.lead_at = Some(want);
                    o.lead_want = None;
                    o.lead = Some(Opened {
                        title: name,
                        path: local,
                        preview: read,
                    });
                },
            );
        },
    );
}

/// The tab is where the person can see it: shown, in a window in front,
/// with the battery saver off.
fn in_view(s: &State) -> bool {
    tab_shown(s, Tab::Outputs)
        && s.page == crate::state::Page::Chat
        && crate::workspace::window_active(s)
        && !crate::design::look::saving(s)
}

/// The app's poll: while a turn runs and the tab is in view, read the
/// workspace every few seconds, so files appear and the staged one
/// reloads as the agent writes; and give a pane that just became wide the
/// lead its stage follows. One timer at a time: it ends with the turn or
/// when the tab leaves view, and this starts it again.
pub(super) fn poll(s: &mut State) {
    let Some(thread) = thread_id(s) else { return };
    let Some(o) = side(s).map(|x| &x.outputs) else {
        return;
    };
    if !o.loaded || !in_view(s) {
        return;
    }
    // Widened since the last listing: the stage has nothing to follow yet.
    if o.wide()
        && o.opened.is_none()
        && o.lead.is_none()
        && o.lead_want.is_none()
        && o.lead_failed.is_none()
        && o.arranged.lead().is_some()
    {
        settle(s, &thread);
    }
    if !super::bridge::running(s) {
        return;
    }
    let Some(x) = side_mut(s) else { return };
    if std::mem::replace(&mut x.outputs.watching, true) {
        return;
    }
    let generation = x.outputs.watch_gen.bump();
    jobs::after_if(s, WATCH_EVERY, move |s, _| {
        // Another conversation's side, or a newer timer: not this one's.
        let Some(x) = side_of(s, &thread).filter(|x| x.outputs.watch_gen == generation) else {
            return false;
        };
        x.outputs.watching = false;
        if in_view(s) && super::bridge::running(s) && side(s).is_some_and(|x| !x.outputs.refreshing)
        {
            refresh(s);
        }
        // The app's next poll starts the next timer, if it still should.
        true
    });
}

/// The conversation's messages loaded: the files its replies named can
/// be told now (a listing that landed first had no replies to read).
pub(super) fn on_timeline(s: &mut State) {
    if let Some(thread) = thread_id(s) {
        settle(s, &thread);
    }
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
    let o = &mut x.outputs;
    // The same file again (the agent rewrote it): what shows stays until
    // the new copy has loaded.
    if o.opened_path.as_deref() != Some(path.as_str()) || o.opened.is_none() {
        o.opened = Some(Opened::loading(name, local));
    }
    if o.opened_path.as_deref() != Some(path.as_str()) {
        o.diffing = false;
        // Another picture starts fitted.
        o.zoom = rune_kit::StageZoom::default();
    }
    o.opened_stamp = o.node(&path).and_then(|n| n.modified);
    o.opened_path = Some(path.clone());
    o.lead = None;
    o.lead_at = None;
    let generation = o.open_gen.bump();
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
    let max_px = preview::max_pane_px(s);
    jobs::blocking(
        s,
        move || {
            let read = preview::read(&local, max_px);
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
    if let Some(x) = side_of(s, thread).filter(|x| x.outputs.open_gen == generation) {
        let o = &mut x.outputs;
        if let (Some(opened), Some(path)) = (o.opened.as_ref(), o.opened_path.clone()) {
            keep_before(&mut o.befores, &path, &opened.preview, &read);
            o.sheet = sheet_of(&path, &read);
        }
        if let Some(opened) = o.opened.as_mut() {
            preview::land(opened, read, tx);
        }
    }
}

/// The staged file's table, when `read` is the text of a table file.
fn sheet_of(path: &str, read: &preview::Preview) -> Option<sheet::Sheet> {
    match read {
        preview::Preview::Text { text, .. } if sheet::is_table(path) => {
            sheet::Sheet::parse(path, text)
        }
        _ => None,
    }
}

/// A staged text file is about to show new text: keep what it held, to
/// diff against. Bounded: a long session starts the memory over.
fn keep_before(
    befores: &mut HashMap<String, Before>,
    path: &str,
    was: &preview::Preview,
    now: &preview::Preview,
) {
    const KEPT: usize = 12;
    if let (preview::Preview::Text { text: old, .. }, preview::Preview::Text { text: new, .. }) =
        (was, now)
        && old != new
    {
        if befores.len() >= KEPT && !befores.contains_key(path) {
            befores.clear();
        }
        let (added, removed) = delta::count(old, new);
        befores.insert(
            path.to_string(),
            Before {
                added,
                removed,
                rows: delta::rows(old, new),
            },
        );
    }
}

fn close_preview(s: &mut State) {
    let Some(thread) = thread_id(s) else { return };
    if let Some(x) = side_mut(s) {
        x.outputs.opened = None;
        x.outputs.opened_path = None;
        x.outputs.opened_stamp = None;
        x.outputs.diffing = false;
        x.outputs.sheet = None;
        // A read still in flight must not reopen it.
        x.outputs.open_gen.bump();
    }
    // The stage goes back to following the shelf's lead.
    settle(s, &thread);
}

/// The files before and after the open one, if it is among those the tab
/// lists: the shelf's cards in shelf order, else the rows' files.
fn neighbours(o: &OutputsState) -> (Option<String>, Option<String>) {
    let Some(open) = o.opened_path.as_deref() else {
        return (None, None);
    };
    let order: Vec<String> = if o.mode == Mode::Shelf && o.needle().is_empty() {
        o.arranged.cards().map(|n| n.path.clone()).collect()
    } else {
        let rows = rows(o);
        entries(&rows)
            .filter(|n| !n.dir)
            .map(|n| n.path.clone())
            .collect()
    };
    let Some(at) = order.iter().position(|path| path == open) else {
        return (None, None);
    };
    let path = |ix: Option<usize>| ix.and_then(|ix| order.get(ix)).cloned();
    (path(at.checked_sub(1)), path(at.checked_add(1)))
}

fn step(s: &mut State, by: isize) {
    let to = side(s).and_then(|x| {
        let (before, after) = neighbours(&x.outputs);
        if by < 0 { before } else { after }
    });
    if let Some(path) = to {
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
    let rows = rows(&x.outputs);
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
        // The folder shows in the tree, not on the shelf.
        x.outputs.mode = Mode::Files;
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

/// Scenes: the conversation's prompts as (id, words, milliseconds ago),
/// oldest first, and the files its replies named.
pub(super) fn fixture_story(x: &mut SideState, prompts: &[(&str, &str, i64)], named: &[&str]) {
    let now = Utc::now().timestamp_millis();
    x.outputs.scene_prompts = Some(
        prompts
            .iter()
            .map(|(id, text, ago)| zlo_client::transcript::Prompt {
                message_id: (*id).into(),
                text: (*text).into(),
                sent_ms: now - ago,
            })
            .collect(),
    );
    x.outputs.named = named.iter().map(|path| (*path).to_string()).collect();
    let prompts = x.outputs.scene_prompts.clone().unwrap_or_default();
    x.outputs.rearrange(prompts, &[]);
}

/// Scenes: a text file's peek from its first lines.
pub(super) fn fixture_peek(x: &mut SideState, path: &str, head: &str) {
    let o = &mut x.outputs;
    let Some(node) = o.node(path).cloned() else {
        return;
    };
    o.peeks.begin(&node);
    o.peeks
        .land(path, node.modified, peek::text(&node.name, head));
}

/// Scenes: an image file's peek from raw pixels.
pub(super) fn fixture_image(s: &mut State, path: &str, width: u32, height: u32, rgba: Vec<u8>) {
    let Some(node) = side(s).and_then(|x| x.outputs.node(path).cloned()) else {
        return;
    };
    let image = peek::raw(s, width, height, rgba);
    if let Some(x) = side_mut(s) {
        x.outputs.peeks.begin(&node);
        x.outputs
            .peeks
            .land(path, node.modified, peek::Peek::Image(image));
    }
}

/// Scenes: the lead file loaded for a wide pane's stage.
pub(super) fn fixture_lead(x: &mut SideState, path: &str, text: &str) {
    let name = path.rsplit('/').next().unwrap_or(path).to_string();
    let modified = x.outputs.node(path).and_then(|n| n.modified);
    x.outputs.lead = Some(Opened {
        title: name,
        path: PathBuf::from(path),
        preview: preview::Preview::Text {
            text: text.into(),
            lang: None,
            cut: false,
        },
    });
    x.outputs.lead_at = Some((path.into(), modified));
}

/// Scenes: a picture open on the stage, from raw pixels.
pub(super) fn fixture_picture(
    x: &mut SideState,
    path: &str,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
) {
    let pixels = rune::Pixels::new();
    pixels.set(width, height, rgba);
    x.outputs.opened = Some(Opened {
        title: path.rsplit('/').next().unwrap_or(path).to_string(),
        path: PathBuf::from(path),
        preview: preview::Preview::Image(pixels, width as f32 / height.max(1) as f32),
    });
    x.outputs.opened_path = Some(path.into());
}

/// Scenes: the folders as a tree, not the shelf.
pub(super) fn fixture_files_mode(x: &mut SideState) {
    x.outputs.mode = Mode::Files;
}

/// Scenes: the text a file held before the agent rewrote it, and whether
/// the stage shows the changes.
pub(super) fn fixture_before(x: &mut SideState, path: &str, old: &str, diffing: bool) {
    let o = &mut x.outputs;
    if let Some(now) = o.opened.as_ref().map(|opened| &opened.preview) {
        let was = preview::Preview::Text {
            text: old.into(),
            lang: None,
            cut: false,
        };
        keep_before(&mut o.befores, path, &was, now);
    }
    o.diffing = diffing;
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
    x.outputs.sheet = x
        .outputs
        .opened
        .as_ref()
        .and_then(|opened| sheet_of(path, &opened.preview));
}

#[cfg(test)]
#[path = "outputs_tests.rs"]
mod tests;
