//! The sidebar's grouping of the visible rows into shelves, and the
//! ⌘1..⌘9 jump order.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use zlo_client::inbox::{InboxListResponse, InboxState, InboxStatus};

use super::merged::{self, Entry, RowId};
use super::subagents;
use crate::remote::peers::{self, PeerConn};
use crate::state::{Conn, State};

/// The visible rows, grouped as the sidebar draws them, plus the ⌘1..⌘9
/// jump order. Shared by the view and the ⌘N shortcut.
pub(in crate::workspace) struct Shelves<'a> {
    pub(in crate::workspace) tree: subagents::Tree,
    pub(in crate::workspace) pinned: Vec<Entry<'a>>,
    pub(in crate::workspace) main: Vec<Entry<'a>>,
    pub(in crate::workspace) working: Vec<Entry<'a>>,
    pub(in crate::workspace) snoozed: Vec<Entry<'a>>,
    pub(in crate::workspace) settled: Vec<Entry<'a>>,
    /// Searching or filtering on a parked state unfolds it.
    pub(in crate::workspace) unfold: bool,
    pub(in crate::workspace) working_open: bool,
    /// Rows ⌘1..⌘9 open, in the order the cards show.
    pub(in crate::workspace) jump: Vec<RowId>,
}

/// One row of a shelf, by where it lives: `(computer_ix, row_ix)` into the
/// focused and peer lists (`merged::entry_at`) and its stable identity.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::workspace) struct Slot {
    pub(in crate::workspace) computer_ix: usize,
    pub(in crate::workspace) row_ix: usize,
    pub(in crate::workspace) id: RowId,
}

impl Slot {
    fn of(e: &Entry<'_>) -> Self {
        Slot {
            computer_ix: e.computer_ix,
            row_ix: e.row_ix,
            id: e.id.clone(),
        }
    }
}

/// [`Shelves`] owned, by slot: what the sidebar's view reads on every
/// build, kept across builds until what it was read from changes
/// ([`shelf_slots`]).
pub(in crate::workspace) struct ShelfSlots {
    pub(in crate::workspace) tree: Rc<subagents::Tree>,
    pub(in crate::workspace) pinned: Vec<Slot>,
    pub(in crate::workspace) main: Vec<Slot>,
    pub(in crate::workspace) working: Vec<Slot>,
    pub(in crate::workspace) snoozed: Vec<Slot>,
    pub(in crate::workspace) settled: Vec<Slot>,
    pub(in crate::workspace) unfold: bool,
    pub(in crate::workspace) working_open: bool,
    pub(in crate::workspace) jump: Vec<RowId>,
}

/// Everything the shelves are read from (with no search typed): the lists
/// of every computer, the filters, the folds, the side chats and the sends
/// still waiting on the backend. Compared against the state on each view
/// build without copying anything; copied only when it moved.
#[derive(Default, PartialEq)]
struct Inputs {
    conn_ready: bool,
    focused: (String, String),
    list: InboxListResponse,
    /// Every peer in order (the slot numbering counts them all): its key,
    /// label and, when ready, its list.
    peers: Vec<(String, String, Option<Option<InboxListResponse>>)>,
    profile: Option<String>,
    model: Option<String>,
    state: Option<InboxState>,
    imported_only: bool,
    show_working: bool,
    side_chats: HashMap<String, Vec<String>>,
    /// The rooms' revision (`rooms::RoomsState::rev`): their threads stay
    /// out of the list.
    rooms_rev: u64,
    /// Sends the backend has not listed yet: whether each still claims its
    /// card (it expires on its own) and the status it went out with.
    sent: Vec<(String, bool, Option<InboxStatus>)>,
}

impl Inputs {
    fn read(s: &State) -> Self {
        let inbox = &s.workspace.inbox;
        Inputs {
            conn_ready: matches!(s.conn, Conn::Ready),
            focused: (s.onboarding.computer.key(), s.onboarding.computer.label()),
            list: inbox.list.clone(),
            peers: peers::list(s)
                .into_iter()
                .map(|p| {
                    let ready = p.conn == PeerConn::Ready;
                    (
                        p.computer.key(),
                        p.computer.label(),
                        ready.then(|| p.inbox.clone()),
                    )
                })
                .collect(),
            profile: inbox.profile.clone(),
            model: inbox.model.clone(),
            state: inbox.state,
            imported_only: inbox.imported_only,
            show_working: inbox.show_working,
            side_chats: s.prefs.side_chats.clone(),
            rooms_rev: s.workspace.rooms.rev,
            sent: sent_of(&inbox.sent),
        }
    }

    /// Whether `s` still reads as these inputs.
    fn matches(&self, s: &State) -> bool {
        let inbox = &s.workspace.inbox;
        let computer = &s.onboarding.computer;
        let peers = peers::list(s);
        self.conn_ready == matches!(s.conn, Conn::Ready)
            && self.list == inbox.list
            && self.profile == inbox.profile
            && self.model == inbox.model
            && self.state == inbox.state
            && self.imported_only == inbox.imported_only
            && self.show_working == inbox.show_working
            && self.side_chats == s.prefs.side_chats
            && self.rooms_rev == s.workspace.rooms.rev
            && self.focused.0 == computer.key()
            && self.focused.1 == computer.label()
            && self.peers.len() == peers.len()
            && self
                .peers
                .iter()
                .zip(&peers)
                .all(|((key, label, list), p)| {
                    let ready = p.conn == PeerConn::Ready;
                    *key == p.computer.key()
                        && *label == p.computer.label()
                        && match list {
                            Some(list) => ready && *list == p.inbox,
                            None => !ready,
                        }
                })
            && self.sent.len() == inbox.sent.len()
            && self
                .sent
                .iter()
                .zip(&inbox.sent)
                .all(|((id, live, before), (tid, sent))| {
                    id == tid && *live == sent.live() && *before == sent.before
                })
    }
}

fn sent_of(sent: &BTreeMap<String, super::Sent>) -> Vec<(String, bool, Option<InboxStatus>)> {
    sent.iter()
        .map(|(id, s)| (id.clone(), s.live(), s.before))
        .collect()
}

/// The shelves the sidebar draws, by slot, read again only when what they
/// come from changed: the view builds on every frame of any animation (a
/// streaming reply), and the sidebar rarely moves meanwhile. A typed search
/// also matches message text, so it always reads afresh.
pub(in crate::workspace) fn shelf_slots(s: &State) -> Rc<ShelfSlots> {
    let inbox = &s.workspace.inbox;
    let searching = !inbox.query().is_empty();
    if !searching
        && let Some((inputs, slots)) = inbox.shelf_cache.0.borrow().as_ref()
        && inputs.matches(s)
    {
        return Rc::clone(slots);
    }
    let sh = shelves(s);
    let slots = Rc::new(ShelfSlots {
        pinned: sh.pinned.iter().map(Slot::of).collect(),
        main: sh.main.iter().map(Slot::of).collect(),
        working: sh.working.iter().map(Slot::of).collect(),
        snoozed: sh.snoozed.iter().map(Slot::of).collect(),
        settled: sh.settled.iter().map(Slot::of).collect(),
        unfold: sh.unfold,
        working_open: sh.working_open,
        jump: sh.jump,
        tree: Rc::new(sh.tree),
    });
    *inbox.shelf_cache.0.borrow_mut() = (!searching).then(|| (Inputs::read(s), Rc::clone(&slots)));
    slots
}

/// The cache [`shelf_slots`] keeps in the inbox.
#[derive(Default)]
pub(in crate::workspace) struct ShelfCache(RefCell<Option<(Inputs, Rc<ShelfSlots>)>>);

pub(in crate::workspace) fn shelves(s: &State) -> Shelves<'_> {
    let inbox = &s.workspace.inbox;
    let query = inbox.query();
    let multi = merged::multi_connected(s);
    let merge_sort = merged::has_peer_rows(s);
    let side_chats: std::collections::HashSet<(&str, &str)> = s
        .prefs
        .side_chats
        .iter()
        .flat_map(|(k, children)| {
            let computer = k
                .split_once('~')
                .map_or(zlo_client::environments::THIS_MAC, |(c, _)| c);
            children.iter().map(move |child| (computer, child.as_str()))
        })
        .collect();
    let search = &s.workspace.message_search;
    let entries: Vec<Entry<'_>> = merged::entries(s)
        .into_iter()
        .filter(|e| {
            merged::matches_entry(s, e, &query, multi)
                // A message in the thread matches (focused computer's index):
                // the filters still apply.
                || (e.focused
                    && search.hit(&query, &e.row.thread_id).is_some()
                    && merged::matches_entry(s, e, "", multi))
        })
        // Side chats live under their parent on their own computer; a search
        // still finds them.
        .filter(|e| {
            !query.is_empty()
                || !side_chats.contains(&(e.id.computer.as_str(), e.row.thread_id.as_str()))
        })
        // A room's drafts and its Main Bot are grouped in their room (the
        // focused computer's rooms); a search still finds them.
        .filter(|e| {
            !query.is_empty() || !e.focused || !crate::workspace::rooms::holds(s, &e.row.thread_id)
        })
        .collect();
    // Subagents fold under their parent on the same computer; the rest of the
    // list is the top-level threads only.
    let tree = subagents::Tree::new(entries.iter().map(|e| (&e.id, e.focused, e.row)));
    // Working threads sit on the Working shelf (folded by default), as in
    // t3code; `shown_state` moves a just-sent focused one there before the
    // backend confirms it. Working rows from every computer go into it.
    // One pass deals every top-level entry onto its shelf, moved, not cloned.
    let (mut pinned, mut main, mut working, mut snoozed, mut settled) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for e in entries {
        if tree.is_nested(&e.id) {
            continue;
        }
        match e.shown_state(inbox) {
            InboxState::Pinned => pinned.push(e),
            InboxState::Inbox => main.push(e),
            InboxState::Working => working.push(e),
            InboxState::Snoozed => snoozed.push(e),
            InboxState::Settled => settled.push(e),
        }
    }
    if merge_sort {
        for shelf in [&mut pinned, &mut main, &mut working, &mut snoozed] {
            shelf.sort_by_key(|e| Reverse(e.row.last_activity_at));
        }
        settled.sort_by_key(|e| Reverse(e.row.settled_at.unwrap_or(e.row.last_activity_at)));
    }
    let unfold = !query.is_empty() || inbox.state.is_some();
    let working_open = inbox.show_working || unfold;
    // ⌘1..⌘9 follow the full cards top to bottom, Working last when its
    // shelf is open, as t3code numbers its visible threads.
    let jump = pinned
        .iter()
        .chain(main.iter())
        .chain(working.iter().filter(|_| working_open))
        .take(9)
        .map(|e| e.id.clone())
        .collect();
    Shelves {
        tree,
        pinned,
        main,
        working,
        snoozed,
        settled,
        unfold,
        working_open,
        jump,
    }
}

/// The row ⌘N (1-based `n`) opens.
pub(in crate::workspace) fn jump_target(s: &State, n: usize) -> Option<RowId> {
    shelves(s).jump.get(n.checked_sub(1)?).cloned()
}
