//! Rooms: parallel draft threads kept in one place beside a Main Bot that
//! stays dormant until the person talks to it.
//!
//! The backend owns the grouping (`zlo_client::rooms`); this holds the last
//! list it answered ([`RoomsState::list`]), which room is open, and the Main
//! Bot's chat. A room's drafts are ordinary threads: the open one is the
//! main chat (`State::chat`), so the composer, model picker, stream,
//! worktree, approvals and tool cards are the chat's own. The Main Bot's
//! thread is an embedded chat ([`RoomsState::lead`]) with its own stream
//! lane, found by `chat::chat_for` like a side chat, so both stay live.
//!
//! Every write answers with the room as it now is and lands through
//! [`upsert`]; a list read that left before a write is dropped
//! ([`RoomsState::writes`]). `workspace::open_thread` asks [`thread_opening`]
//! first, which keeps the open room in step with the open thread.
//!
//! Files: `view.rs` draws the sidebar section, the tab strip and the Main
//! Bot pane.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use rune::{Key, KeyEvent, PopupItem, PopupMenu, TextEdit, Tx};
use zlo_client::inbox::InboxStatus;
use zlo_client::rooms::{DraftChange, DraftSpec, DraftTurn, LeadState, Room, RoomDraft, RoomSeed};

use crate::chat::side::SideChat;
use crate::jobs;
use crate::state::{Page, State};

#[cfg(test)]
mod tests;
pub(super) mod view;

/// A list read with no answer for this long is taken as lost (its reply
/// was dropped by a reconnect), so the next read goes out.
const READ_LOST_AFTER: Duration = Duration::from_secs(30);

pub struct RoomsState {
    /// The rooms as the backend last listed them, archived ones left out.
    pub list: Vec<Room>,
    /// The room in the main column (drawn while the page is the chat).
    pub open: Option<String>,
    /// The sidebar's Rooms section is folded.
    pub folded: bool,
    /// The Main Bot pane shows beside the open draft.
    pub lead_open: bool,
    /// The open room's Main Bot chat, once its thread exists.
    pub lead: Option<SideChat>,
    /// The dormant Main Bot's composer.
    pub lead_input: TextEdit,
    /// The room whose Main Bot is being woken.
    pub waking: Option<String>,
    /// The room whose title is being edited, and the field.
    pub rename: Option<(String, TextEdit)>,
    /// The draft each room last showed, so coming back finds it.
    last_draft: HashMap<String, String>,
    /// The last write the backend refused, shown in the sidebar section.
    pub error: Option<String>,
    /// A room or draft is being created (its button waits).
    pub creating: bool,
    /// Bumped when `list` changes: what the sidebar's shelves key on.
    pub rev: u64,
    /// Bumped by every write that landed: a list read asked before one
    /// answers with the rooms it replaced.
    writes: u64,
    loading: Option<Instant>,
    stale: bool,
    /// The gateway has no rooms route (an older build): nothing is asked
    /// and the section is hidden until the next connection.
    unsupported: bool,
}

impl Default for RoomsState {
    fn default() -> Self {
        Self {
            list: Vec::new(),
            open: None,
            folded: false,
            lead_open: true,
            lead: None,
            lead_input: TextEdit::new(""),
            waking: None,
            rename: None,
            last_draft: HashMap::new(),
            error: None,
            creating: false,
            rev: 0,
            writes: 0,
            loading: None,
            stale: false,
            unsupported: false,
        }
    }
}

impl RoomsState {
    pub fn room(&self, room_id: &str) -> Option<&Room> {
        self.list.iter().find(|r| r.room_id == room_id)
    }

    /// The room holding `thread_id` as a draft or as its Main Bot.
    pub fn room_of(&self, thread_id: &str) -> Option<&Room> {
        self.list.iter().find(|r| r.holds(thread_id))
    }

    /// Whether the sidebar shows the Rooms section.
    pub fn supported(&self) -> bool {
        !self.unsupported
    }
}

// ── reading ────────────────────────────────────────────────────────────

/// The room in the main column, while the chat page shows.
pub fn shown(s: &State) -> Option<&Room> {
    if s.page != Page::Chat {
        return None;
    }
    let rooms = &s.workspace.rooms;
    rooms.room(rooms.open.as_deref()?)
}

/// `thread_id` belongs to a room on the focused computer, so the regular
/// thread list leaves it to its room.
pub fn holds(s: &State, thread_id: &str) -> bool {
    s.workspace.rooms.room_of(thread_id).is_some()
}

/// The open room's Main Bot chat when it shows `thread_id`.
pub(crate) fn lead_chat<'a>(s: &'a State, thread_id: &str) -> Option<&'a crate::chat::ChatState> {
    s.workspace
        .rooms
        .lead
        .as_ref()
        .filter(|c| c.thread_id == thread_id)
        .map(|c| &*c.state)
}

/// [`lead_chat`], mutable.
pub(crate) fn lead_chat_mut<'a>(
    s: &'a mut State,
    thread_id: &str,
) -> Option<&'a mut crate::chat::ChatState> {
    s.workspace
        .rooms
        .lead
        .as_mut()
        .filter(|c| c.thread_id == thread_id)
        .map(|c| &mut *c.state)
}

/// The open Main Bot chat's thread id.
pub(crate) fn lead_id(s: &State) -> Option<String> {
    s.workspace.rooms.lead.as_ref().map(|c| c.thread_id.clone())
}

/// A draft's tab name: the backend's title, else the title cache's.
pub(super) fn draft_title(s: &State, draft: &RoomDraft) -> String {
    match draft.title.as_deref().map(str::trim) {
        Some(title) if !title.is_empty() => title.to_string(),
        _ => crate::titles::get(s, &draft.thread_id).unwrap_or_else(|| draft.label().to_string()),
    }
}

/// What a draft's dot shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Dot {
    Idle,
    Running,
    Error,
}

/// A draft's live state: the room list's, or sooner the open chat's own
/// run and the inbox's (it polls while a thread works).
pub(super) fn draft_dot(s: &State, draft: &RoomDraft) -> Dot {
    let id = draft.thread_id.as_str();
    let open_runs = s
        .chat
        .as_ref()
        .is_some_and(|c| c.thread_id == id && c.running_run().is_some());
    let inbox = &s.workspace.inbox;
    let listed = inbox.row(id).is_some_and(|row| {
        matches!(
            inbox.shown_status(row),
            Some(InboxStatus::Working | InboxStatus::Background)
        )
    });
    if open_runs || listed || draft.turn_state == DraftTurn::Running {
        Dot::Running
    } else if draft.turn_state == DraftTurn::Error {
        Dot::Error
    } else {
        Dot::Idle
    }
}

/// The Main Bot's state: the room list's, or sooner its open chat's run.
pub(super) fn lead_state(s: &State, room: &Room) -> LeadState {
    let live = s.workspace.rooms.lead.as_ref().is_some_and(|c| {
        room.lead_thread_id.as_deref() == Some(c.thread_id.as_str())
            && c.state.running_run().is_some()
    });
    if live {
        LeadState::Running
    } else {
        room.lead_state
    }
}

/// A draft or the Main Bot of `room` has a turn going.
pub(super) fn running(s: &State, room: &Room) -> bool {
    room.running()
        || lead_state(s, room) == LeadState::Running
        || room.drafts.iter().any(|d| draft_dot(s, d) == Dot::Running)
}

// ── the list ───────────────────────────────────────────────────────────

/// A test's gateway has no rooms: nothing is asked of it.
#[cfg(test)]
pub(crate) fn without_rooms(s: &mut State) {
    s.workspace.rooms.unsupported = true;
}

/// A connection was made: ask again whether the gateway has rooms.
pub(super) fn connected(s: &mut State) {
    let rooms = &mut s.workspace.rooms;
    rooms.unsupported = false;
    rooms.loading = None;
    refresh(s);
}

/// Another computer is focused: its rooms are not this one's.
pub(super) fn reset_for_switch(s: &mut State) {
    let folded = s.workspace.rooms.folded;
    let lead_open = s.workspace.rooms.lead_open;
    let rev = s.workspace.rooms.rev.wrapping_add(1);
    s.workspace.rooms = RoomsState {
        folded,
        lead_open,
        rev,
        ..RoomsState::default()
    };
}

/// Read the rooms again. Rides the inbox's reads (`inbox::refresh`), so the
/// running dots follow without a timer of their own.
pub fn refresh(s: &mut State) {
    if s.fixture || s.rt.backend.is_none() || s.workspace.rooms.unsupported {
        return;
    }
    let rooms = &mut s.workspace.rooms;
    if rooms
        .loading
        .is_some_and(|at| at.elapsed() < READ_LOST_AFTER)
    {
        rooms.stale = true;
        return;
    }
    rooms.loading = Some(Instant::now());
    let asked = rooms.writes;
    jobs::run_rerouted(
        s,
        "rooms",
        |c| async move { c.rooms().await },
        move |s, reply, _tx| {
            s.workspace.rooms.loading = None;
            let mut again = std::mem::take(&mut s.workspace.rooms.stale);
            let changed = match reply {
                jobs::Reply::Rerouted => {
                    again = true;
                    false
                }
                // A write landed since this was asked: it lists the rooms
                // that write replaced.
                jobs::Reply::Fresh(Ok(_)) if s.workspace.rooms.writes != asked => {
                    again = true;
                    false
                }
                jobs::Reply::Fresh(Ok(list)) => set_list(s, list),
                jobs::Reply::Fresh(Err(e)) if e.is_not_found() => {
                    s.workspace.rooms.unsupported = true;
                    again = false;
                    set_list(s, Vec::new());
                    true
                }
                // silent-ok: the list keeps its last state; the next inbox read retries.
                jobs::Reply::Fresh(Err(e)) => {
                    tracing::debug!(error = %e, "rooms refresh failed");
                    false
                }
            };
            if again {
                refresh(s);
            }
            changed
        },
    );
}

/// Take a fresh list; whether it changed anything.
pub(super) fn set_list(s: &mut State, mut list: Vec<Room>) -> bool {
    list.retain(|r| r.archived_at.is_none());
    if s.workspace.rooms.list == list {
        return false;
    }
    let rooms = &mut s.workspace.rooms;
    rooms.list = list;
    rooms.rev = rooms.rev.wrapping_add(1);
    reconcile(s);
    true
}

/// A write's answer: the room as it now is (gone, when archived).
pub(super) fn upsert(s: &mut State, room: Room) {
    let rooms = &mut s.workspace.rooms;
    rooms.writes += 1;
    rooms.rev = rooms.rev.wrapping_add(1);
    rooms.error = None;
    let at = rooms.list.iter().position(|r| r.room_id == room.room_id);
    match (at, room.archived_at.is_some()) {
        (Some(ix), true) => {
            rooms.list.remove(ix);
        }
        (Some(ix), false) => rooms.list[ix] = room,
        // Newest first, as the backend lists them.
        (None, false) => rooms.list.insert(0, room),
        (None, true) => {}
    }
    reconcile(s);
}

/// Bring what is open back in step with the list: a room that went away
/// closes, a thread opened before the list was read joins its room, a
/// draft that left the open room gives way to a neighbour, and the Main
/// Bot's chat follows its room.
fn reconcile(s: &mut State) {
    let rooms = &s.workspace.rooms;
    if let Some((id, _)) = &rooms.rename
        && rooms.room(id).is_none()
    {
        s.workspace.rooms.rename = None;
    }
    let active = s.chat.as_ref().map(|c| c.thread_id.clone());
    let rooms = &s.workspace.rooms;
    match rooms.open.clone() {
        Some(open) => match rooms.room(&open) {
            None => close(s),
            Some(room) => {
                let stray = active.as_deref().is_some_and(|id| room.draft(id).is_none());
                if stray && s.page == Page::Chat {
                    open_room(s, open);
                }
            }
        },
        None => {
            // The last thread reopened at launch, before the rooms were read.
            let joins = active
                .as_deref()
                .filter(|_| s.page == Page::Chat)
                .and_then(|id| rooms.room_of(id))
                .map(|room| room.room_id.clone());
            if let Some(room) = joins {
                open_room(s, room);
            }
        }
    }
    sync_lead(s);
}

/// The Main Bot's chat follows the open room: built when its thread
/// exists, dropped (its stream with it) when the room closes.
fn sync_lead(s: &mut State) {
    let rooms = &s.workspace.rooms;
    let wanted = rooms
        .open
        .as_deref()
        .and_then(|id| rooms.room(id))
        .and_then(|room| room.lead_thread_id.clone())
        // Never two chats of one thread.
        .filter(|lead| crate::workspace::active_id(s) != Some(lead.as_str()));
    if lead_id(s) == wanted {
        return;
    }
    match wanted {
        Some(thread_id) => {
            let chat = SideChat::new(s, thread_id.clone());
            s.workspace.rooms.lead = Some(chat);
            crate::chat::start_side_chat(s, &thread_id);
        }
        None => s.workspace.rooms.lead = None,
    }
}

// ── opening ────────────────────────────────────────────────────────────

/// `workspace::open_thread` is about to open `thread_id`. A room's Main Bot
/// opens its room instead (true: handled); a draft brings its room along;
/// any other thread leaves the room.
pub(super) fn thread_opening(s: &mut State, thread_id: &str) -> bool {
    let rooms = &s.workspace.rooms;
    let Some(room) = rooms.room_of(thread_id) else {
        if rooms.open.is_some() {
            s.workspace.rooms.open = None;
            s.workspace.rooms.rename = None;
            sync_lead(s);
        }
        return false;
    };
    let room_id = room.room_id.clone();
    if room.lead_thread_id.as_deref() == Some(thread_id) {
        s.workspace.rooms.lead_open = true;
        open_room(s, room_id);
        focus_lead(s);
        return true;
    }
    let rooms = &mut s.workspace.rooms;
    if rooms.open.as_deref() != Some(room_id.as_str()) {
        rooms.lead_input = TextEdit::new("");
        rooms.rename = None;
    }
    rooms.last_draft.insert(room_id.clone(), thread_id.into());
    rooms.open = Some(room_id);
    sync_lead(s);
    false
}

/// Show `room_id` in the main column, on the draft it last showed.
pub fn open_room(s: &mut State, room_id: String) {
    let rooms = &s.workspace.rooms;
    let Some(room) = rooms.room(&room_id) else {
        return;
    };
    let draft = rooms
        .last_draft
        .get(&room_id)
        .filter(|id| room.draft(id).is_some())
        .or(room.drafts.first().map(|d| &d.thread_id))
        .cloned();
    match draft {
        // `thread_opening` marks the room open.
        Some(thread_id) => crate::workspace::open_thread(s, thread_id),
        None => {
            let rooms = &mut s.workspace.rooms;
            if rooms.open.as_deref() != Some(room_id.as_str()) {
                rooms.lead_input = TextEdit::new("");
                rooms.rename = None;
            }
            rooms.open = Some(room_id);
            s.remote.pending_thread = None;
            s.chat = None;
            s.page = Page::Chat;
            s.workspace.telemetry = None;
            sync_lead(s);
        }
    }
}

/// Leave the open room for the regular threads.
fn close(s: &mut State) {
    let rooms = &mut s.workspace.rooms;
    rooms.open = None;
    rooms.rename = None;
    sync_lead(s);
    if s.page != Page::Chat {
        return;
    }
    // Its drafts are regular threads again (detached or archived): the open
    // one stays open; with none, the first thread or a fresh draft.
    if s.chat.is_none() {
        match super::inbox::first_open(s) {
            Some(next) => crate::workspace::open_thread(s, next),
            None => super::show(s, Page::Draft),
        }
    }
}

// ── writes ─────────────────────────────────────────────────────────────

fn failed(s: &mut State, what: &str, e: &zlo_client::ClientError) {
    tracing::warn!(error = %e, "{what} failed");
    s.workspace.rooms.error = Some(format!("{what} failed: {e}"));
}

/// "+ New room" and "Move into a Room": make the room and open it.
pub fn create(s: &mut State, seed: RoomSeed) {
    if s.workspace.rooms.creating {
        return;
    }
    s.workspace.rooms.creating = true;
    jobs::run(
        s,
        "room create",
        move |c| async move { c.create_room(None, &seed).await },
        |s, result, tx| {
            s.workspace.rooms.creating = false;
            // The room the person asked for opens with motion.
            tx.animated();
            match result {
                Ok(room) => {
                    let id = room.room_id.clone();
                    s.workspace.rooms.folded = false;
                    upsert(s, room);
                    open_room(s, id);
                    super::inbox::refresh(s);
                }
                Err(e) => failed(s, "New room", &e),
            }
        },
    );
}

/// The tab strip's "+": a fresh draft, opened at once.
pub fn add_draft(s: &mut State, room_id: String) {
    if s.workspace.rooms.creating {
        return;
    }
    s.workspace.rooms.creating = true;
    let asked = room_id.clone();
    jobs::run(
        s,
        "room draft",
        move |c| async move { c.add_room_draft(&asked, &DraftSpec::default()).await },
        move |s, result, tx| {
            s.workspace.rooms.creating = false;
            tx.animated();
            match result {
                Ok(added) => {
                    upsert(s, added.room);
                    // Only into the room it was made for, if still open.
                    if s.workspace.rooms.open.as_deref() == Some(room_id.as_str()) {
                        crate::workspace::open_thread(s, added.thread_id);
                    }
                    super::inbox::refresh(s);
                }
                Err(e) => failed(s, "New draft", &e),
            }
        },
    );
}

/// The eye, the lock and the tab's ×.
pub fn change_draft(s: &mut State, room_id: String, thread_id: String, change: DraftChange) {
    jobs::run(
        s,
        "room draft update",
        move |c| async move { c.update_room_draft(&room_id, &thread_id, change).await },
        move |s, result, tx| {
            tx.animated();
            match result {
                Ok(room) => {
                    upsert(s, room);
                    // A detached draft is a regular thread again.
                    if change == DraftChange::Detach {
                        super::inbox::refresh(s);
                    }
                }
                Err(e) => failed(s, "Draft update", &e),
            }
        },
    );
}

pub fn archive(s: &mut State, room_id: String) {
    jobs::run(
        s,
        "room archive",
        move |c| async move { c.archive_room(&room_id).await },
        |s, result, tx| {
            tx.animated();
            match result {
                Ok(mut room) => {
                    // An archived room leaves the list whatever the answer
                    // stamps it with.
                    room.archived_at.get_or_insert(0);
                    upsert(s, room);
                    super::inbox::refresh(s);
                }
                Err(e) => failed(s, "Archive", &e),
            }
        },
    );
}

/// Edit the open room's title in place.
pub fn start_rename(s: &mut State) {
    let Some(room) = shown(s) else { return };
    let mut edit = TextEdit::new(room.title.clone());
    edit.focused = true;
    s.workspace.rooms.rename = Some((room.room_id.clone(), edit));
}

pub fn cancel_rename(s: &mut State) {
    s.workspace.rooms.rename = None;
}

/// Return or a click away: save the title if it changed.
pub fn commit_rename(s: &mut State) {
    let Some((room_id, edit)) = s.workspace.rooms.rename.take() else {
        return;
    };
    let title = edit.text.trim().to_string();
    let rooms = &mut s.workspace.rooms;
    let Some(room) = rooms.list.iter_mut().find(|r| r.room_id == room_id) else {
        return;
    };
    if title.is_empty() || title == room.title {
        return;
    }
    // Shown at once; the answer (or the next read) settles it.
    room.title = title.clone();
    jobs::run(
        s,
        "room rename",
        move |c| async move { c.rename_room(&room_id, &title).await },
        |s, result, _tx| match result {
            Ok(room) => upsert(s, room),
            Err(e) => {
                failed(s, "Rename", &e);
                refresh(s);
            }
        },
    );
}

/// The rename field, for `on_edit`.
pub(super) fn rename_edit(s: &mut State) -> &mut TextEdit {
    match s.workspace.rooms.rename.as_mut() {
        Some((_, edit)) => edit,
        None => crate::chat::orphan_edit(),
    }
}

// ── the Main Bot ───────────────────────────────────────────────────────

/// The dormant Main Bot's first message: create and bind its thread, then
/// send the message there.
pub fn wake_lead(s: &mut State) {
    let Some(room) = shown(s) else { return };
    let room_id = room.room_id.clone();
    if s.workspace.rooms.waking.is_some() || s.workspace.rooms.lead_input.text.trim().is_empty() {
        return;
    }
    s.workspace.rooms.waking = Some(room_id.clone());
    let asked = room_id.clone();
    jobs::run(
        s,
        "room lead",
        move |c| async move { c.start_room_lead(&asked).await },
        move |s, result, tx| {
            if s.workspace.rooms.waking.as_deref() == Some(room_id.as_str()) {
                s.workspace.rooms.waking = None;
            }
            tx.animated();
            let started = match result {
                Ok(started) => started,
                Err(e) => return failed(s, "Main Bot", &e),
            };
            let lead = started.lead_thread_id.clone();
            upsert(s, started.room);
            // The person left the room meanwhile: the text waits unsent.
            if s.workspace.rooms.open.as_deref() != Some(room_id.as_str())
                || lead_id(s).as_deref() != Some(lead.as_str())
            {
                return;
            }
            let text = std::mem::replace(&mut s.workspace.rooms.lead_input, TextEdit::new(""));
            crate::chat::set_composer_text(s, &lead, text.text.clone());
            crate::chat::actions::send(s, &lead, tx);
            focus_lead(s);
        },
    );
}

/// Put the caret in the Main Bot's composer (dormant or awake).
fn focus_lead(s: &mut State) {
    if let Some(c) = s.chat.as_mut() {
        c.composer.focused = false;
    }
    let rooms = &mut s.workspace.rooms;
    match rooms.lead.as_mut() {
        Some(lead) => lead.state.composer.focused = true,
        None => rooms.lead_input.focused = true,
    }
}

/// ⌘0 and the strip's button: show the Main Bot pane and focus it, or fold
/// it away and hand the keys back to the draft.
pub fn toggle_lead(s: &mut State) {
    let rooms = &mut s.workspace.rooms;
    rooms.lead_open = !rooms.lead_open;
    if rooms.lead_open {
        focus_lead(s);
        return;
    }
    rooms.lead_input.focused = false;
    if let Some(lead) = rooms.lead.as_mut() {
        lead.state.composer.focused = false;
    }
    crate::chat::focus_composer(s);
}

// ── keys and menus ─────────────────────────────────────────────────────

/// A room's shortcuts while it shows: ⌘1..⌘9 pick a draft tab, ⌘0 the Main
/// Bot pane. True when the key was a room's.
pub(super) fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Key::Command(c) = &ev.key else {
        return false;
    };
    if ev.mods.shift || ev.mods.alt {
        return false;
    }
    let Some(room) = shown(s) else { return false };
    match c.to_digit(10) {
        Some(0) => {
            tx.animated();
            tx.motion(crate::design::panels::REVEAL);
            toggle_lead(s);
            true
        }
        Some(n) => {
            // The digit is the room's even past its last tab: it must not
            // fall through to a thread of the regular list.
            if let Some(draft) = room.drafts.get(n as usize - 1) {
                let thread_id = draft.thread_id.clone();
                tx.animated();
                crate::workspace::open_thread(s, thread_id);
            }
            true
        }
        None => false,
    }
}

/// A room row's right-click menu.
pub(super) fn open_room_menu(room_id: String, at: rune::PointerPress, tx: &mut Tx) {
    let menu = PopupMenu::new()
        .item(PopupItem::new("open", "Open"))
        .item(PopupItem::new("rename", "Rename"))
        .separator()
        .item(PopupItem::new("archive", "Archive"));
    tx.popup_menu(menu, at, move |s: &mut State, picked, tx| {
        let Some(picked) = picked else { return };
        tx.animated();
        match picked {
            "open" => open_room(s, room_id.clone()),
            "rename" => {
                open_room(s, room_id.clone());
                start_rename(s);
            }
            "archive" => archive(s, room_id.clone()),
            _ => {}
        }
    });
}
