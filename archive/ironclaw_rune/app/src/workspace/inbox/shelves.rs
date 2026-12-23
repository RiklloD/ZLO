//! The sidebar's grouping of the visible rows into shelves, and the
//! ⌘1..⌘9 jump order.

use std::cmp::Reverse;
use std::rc::Rc;

use zlo_client::inbox::InboxState;

use super::merged::{self, Entry, RowId};
use super::subagents;
use crate::state::State;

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

/// The shelves the sidebar draws, by slot.
pub(in crate::workspace) fn shelf_slots(s: &State) -> Rc<ShelfSlots> {
    let sh = shelves(s);
    Rc::new(ShelfSlots {
        pinned: sh.pinned.iter().map(Slot::of).collect(),
        main: sh.main.iter().map(Slot::of).collect(),
        working: sh.working.iter().map(Slot::of).collect(),
        snoozed: sh.snoozed.iter().map(Slot::of).collect(),
        settled: sh.settled.iter().map(Slot::of).collect(),
        unfold: sh.unfold,
        working_open: sh.working_open,
        jump: sh.jump,
        tree: Rc::new(sh.tree),
    })
}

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
    let all = merged::entries(s);
    // Threads continued on another computer; their subagents went with them.
    let moved: std::collections::HashSet<(String, String)> = all
        .iter()
        .filter(|e| e.row.moved_to.is_some())
        .map(|e| (e.id.computer.clone(), e.row.thread_id.clone()))
        .collect();
    let under_moved = |e: &Entry<'_>| {
        e.row
            .parent_thread_id
            .as_ref()
            .is_some_and(|p| moved.contains(&(e.id.computer.clone(), p.clone())))
    };
    let entries: Vec<Entry<'_>> = all
        .into_iter()
        .filter(|e| {
            merged::matches_entry(s, e, &query, multi)
                // A message in the thread matches (focused computer's index):
                // the filters still apply.
                || (e.focused
                    && search.hit(&query, &e.row.thread_id).is_some()
                    && merged::matches_entry(s, e, "", multi))
        })
        // Side chats live under their parent on their own computer, and a
        // thread continued on another computer lives there now; a search
        // still finds both. The backend says which they are; the prefs say
        // it for a backend too old to. Nova's own thread is no card at all:
        // Nova is spoken to in Mission Control.
        .filter(|e| {
            e.row.profile_id != crate::mission::bar::NOVA
                && (!query.is_empty()
                    || !(e.row.side_chat_of.is_some()
                        || e.row.moved_to.is_some()
                        || under_moved(e)
                        || side_chats
                            .contains(&(e.id.computer.as_str(), e.row.thread_id.as_str()))))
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
