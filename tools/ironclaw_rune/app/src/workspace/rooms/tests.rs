use rune::{Key, KeyEvent, Mods, Tx};
use zlo_client::inbox::{InboxListResponse, InboxState};
use zlo_client::rooms::{DraftTurn, LeadState, Room, RoomDraft};

use super::*;
use crate::state::Conn;
use crate::workspace::inbox;

fn draft(id: &str) -> RoomDraft {
    RoomDraft {
        thread_id: id.into(),
        title: Some(format!("Draft {id}")),
        ..RoomDraft::default()
    }
}

fn room(id: &str, drafts: &[&str], lead: Option<&str>) -> Room {
    Room {
        room_id: id.into(),
        title: format!("Room {id}"),
        lead_thread_id: lead.map(str::to_string),
        lead_state: if lead.is_some() {
            LeadState::Idle
        } else {
            LeadState::Dormant
        },
        draft_count: drafts.len(),
        drafts: drafts.iter().map(|d| draft(d)).collect(),
        ..Room::default()
    }
}

/// A connected fixture state with threads `a`..`d` and `lead` in the inbox
/// and one room holding `a` and `b` with `lead` as its Main Bot.
fn state() -> State {
    let mut s = crate::chat::fixtures::test_state();
    s.fixture = true;
    s.conn = Conn::Ready;
    s.page = Page::Chat;
    let rows = ["a", "b", "c", "d", "lead"]
        .into_iter()
        .map(|id| crate::workspace::fixtures::row(id, id, "default", InboxState::Inbox, 1))
        .collect();
    inbox::apply(
        &mut s,
        InboxListResponse {
            rows,
            ..Default::default()
        },
    );
    set_list(&mut s, vec![room("r1", &["a", "b"], Some("lead"))]);
    s
}

fn listed(s: &State) -> Vec<String> {
    inbox::shelf_slots(s)
        .main
        .iter()
        .map(|slot| slot.id.thread_id.clone())
        .collect()
}

fn cmd(c: char) -> KeyEvent {
    KeyEvent {
        key: Key::Command(c),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    }
}

#[test]
fn a_rooms_threads_stay_out_of_the_regular_list_until_it_is_archived() {
    let mut s = state();
    assert_eq!(
        listed(&s),
        ["c", "d"],
        "drafts and the Main Bot are grouped"
    );
    assert_eq!(
        inbox::jump_target(&s, 1).map(|id| id.thread_id),
        Some("c".into())
    );

    // A draft detached (the write's answer): it is a regular thread again,
    // and the cached shelves follow.
    upsert(&mut s, room("r1", &["a"], Some("lead")));
    assert_eq!(listed(&s), ["b", "c", "d"]);

    // Archived: the room leaves the list and gives its threads back.
    let mut gone = room("r1", &["a"], Some("lead"));
    gone.archived_at = Some(1);
    upsert(&mut s, gone);
    assert!(s.workspace.rooms.list.is_empty());
    assert_eq!(listed(&s), ["a", "b", "c", "d", "lead"]);
}

#[test]
fn opening_a_thread_keeps_the_room_in_step() {
    let mut s = state();
    crate::workspace::open_thread(&mut s, "b".into());
    assert_eq!(s.workspace.rooms.open.as_deref(), Some("r1"));
    assert_eq!(shown(&s).map(|r| r.room_id.as_str()), Some("r1"));
    assert_eq!(lead_id(&s).as_deref(), Some("lead"), "the Main Bot's chat");
    assert!(crate::chat::chat_ref(&s, "lead").is_some_and(|c| c.embedded));
    assert!(crate::chat::side::side_chat_ids(&s).contains(&"lead".to_string()));

    // A regular thread leaves the room and drops the Main Bot's chat.
    crate::workspace::open_thread(&mut s, "c".into());
    assert!(s.workspace.rooms.open.is_none() && shown(&s).is_none());
    assert!(lead_id(&s).is_none());
    assert!(crate::chat::chat_ref(&s, "lead").is_none());

    // The room comes back on the draft it last showed.
    open_room(&mut s, "r1".into());
    assert_eq!(crate::workspace::active_id(&s), Some("b"));
}

#[test]
fn the_main_bots_thread_opens_its_room_never_a_second_chat() {
    let mut s = state();
    s.workspace.rooms.lead_open = false;
    crate::workspace::open_thread(&mut s, "lead".into());
    assert_eq!(
        crate::workspace::active_id(&s),
        Some("a"),
        "a draft is the chat"
    );
    assert_eq!(lead_id(&s).as_deref(), Some("lead"));
    let rooms = &s.workspace.rooms;
    assert!(rooms.lead_open, "the pane shows");
    assert!(
        rooms
            .lead
            .as_ref()
            .is_some_and(|c| c.state.composer.focused)
    );
    assert!(!s.chat.as_ref().is_some_and(|c| c.composer.focused));
}

#[test]
fn a_room_without_drafts_opens_empty_and_settings_come_back_to_it() {
    let mut s = state();
    crate::workspace::open_thread(&mut s, "c".into());
    upsert(&mut s, room("r2", &[], None));
    open_room(&mut s, "r2".into());
    assert!(s.chat.is_none() && s.page == Page::Chat);
    assert_eq!(shown(&s).map(|r| r.room_id.as_str()), Some("r2"));
    assert!(lead_id(&s).is_none(), "dormant: no chat yet");

    s.page = Page::Settings;
    assert!(shown(&s).is_none(), "not drawn under settings");
    crate::workspace::back_to_threads(&mut s);
    assert_eq!(s.page, Page::Chat);
    assert_eq!(shown(&s).map(|r| r.room_id.as_str()), Some("r2"));
}

#[test]
fn a_fresh_list_reconciles_what_is_open() {
    // The last thread reopened at launch, before the rooms were read.
    let mut s = state();
    s.workspace.rooms = RoomsState::default();
    crate::workspace::open_thread(&mut s, "b".into());
    assert!(s.workspace.rooms.open.is_none());
    assert!(set_list(&mut s, vec![room("r1", &["a", "b"], None)]));
    assert_eq!(
        s.workspace.rooms.open.as_deref(),
        Some("r1"),
        "it joins its room"
    );
    assert!(
        !set_list(&mut s, vec![room("r1", &["a", "b"], None)]),
        "unchanged"
    );

    // The open draft was detached: a neighbour takes its place.
    upsert(&mut s, room("r1", &["a"], None));
    assert_eq!(crate::workspace::active_id(&s), Some("a"));
    assert_eq!(s.workspace.rooms.open.as_deref(), Some("r1"));

    // The Main Bot woke: its chat appears.
    upsert(&mut s, room("r1", &["a"], Some("lead")));
    assert_eq!(lead_id(&s).as_deref(), Some("lead"));

    // The room went away (archived elsewhere): the thread stays open, alone.
    set_list(&mut s, Vec::new());
    assert!(s.workspace.rooms.open.is_none() && lead_id(&s).is_none());
    assert_eq!(crate::workspace::active_id(&s), Some("a"));
}

#[test]
fn a_list_read_asked_before_a_write_is_not_the_newest() {
    let mut s = state();
    let asked = s.workspace.rooms.writes;
    upsert(&mut s, room("r2", &["c"], None));
    assert_ne!(
        s.workspace.rooms.writes, asked,
        "the read is dropped and asked again"
    );
    assert_eq!(s.workspace.rooms.list[0].room_id, "r2", "newest first");
    assert!(holds(&s, "c"));
}

#[test]
fn command_digits_pick_draft_tabs_and_zero_the_main_bot() {
    let mut s = state();
    let mut tx = Tx::default();
    crate::workspace::open_thread(&mut s, "a".into());
    assert!(crate::workspace::on_key(&mut s, &cmd('2'), &mut tx));
    assert_eq!(crate::workspace::active_id(&s), Some("b"));
    assert!(crate::workspace::asked_motion(&tx), "the switch moves");
    // Past the last tab the digit is still the room's, not the inbox's.
    assert!(crate::workspace::on_key(&mut s, &cmd('5'), &mut tx));
    assert_eq!(crate::workspace::active_id(&s), Some("b"));
    assert!(s.workspace.rooms.open.is_some());

    assert!(s.workspace.rooms.lead_open);
    assert!(crate::workspace::on_key(&mut s, &cmd('0'), &mut tx));
    assert!(!s.workspace.rooms.lead_open, "⌘0 folds the pane");
    assert!(s.chat.as_ref().is_some_and(|c| c.composer.focused));
    assert!(crate::workspace::on_key(&mut s, &cmd('0'), &mut tx));
    let rooms = &s.workspace.rooms;
    assert!(
        rooms.lead_open
            && rooms
                .lead
                .as_ref()
                .is_some_and(|c| c.state.composer.focused)
    );

    // Outside a room the digits are the sidebar's again.
    crate::workspace::open_thread(&mut s, "c".into());
    assert!(crate::workspace::on_key(&mut s, &cmd('2'), &mut tx));
    assert_eq!(crate::workspace::active_id(&s), Some("d"));
    assert!(!crate::workspace::on_key(&mut s, &cmd('0'), &mut tx));
}

#[test]
fn renaming_shows_the_new_title_at_once_and_ignores_an_empty_one() {
    let mut s = state();
    crate::workspace::open_thread(&mut s, "a".into());
    start_rename(&mut s);
    rename_edit(&mut s).replace_text("Ship it");
    commit_rename(&mut s);
    assert!(s.workspace.rooms.rename.is_none());
    assert_eq!(s.workspace.rooms.list[0].title, "Ship it");

    start_rename(&mut s);
    rename_edit(&mut s).replace_text("   ");
    commit_rename(&mut s);
    assert_eq!(s.workspace.rooms.list[0].title, "Ship it");
    start_rename(&mut s);
    cancel_rename(&mut s);
    assert!(s.workspace.rooms.rename.is_none());
}

#[test]
fn the_dots_follow_the_list_the_inbox_and_the_open_chat() {
    let mut s = state();
    crate::workspace::open_thread(&mut s, "a".into());
    let r = s.workspace.rooms.list[0].clone();
    assert_eq!(draft_dot(&s, &r.drafts[0]), Dot::Idle);
    assert!(!running(&s, &r));

    let mut failed = draft("b");
    failed.turn_state = DraftTurn::Error;
    assert_eq!(draft_dot(&s, &failed), Dot::Error);

    // The open chat's own run shows before the next list read.
    if let Some(c) = s.chat.as_mut() {
        c.fixture_run = Some("run-1".into());
    }
    assert_eq!(draft_dot(&s, &r.drafts[0]), Dot::Running);
    assert!(running(&s, &r));
    if let Some(c) = s.chat.as_mut() {
        c.fixture_run = None;
    }
    if let Some(lead) = s.workspace.rooms.lead.as_mut() {
        lead.state.fixture_run = Some("run-2".into());
    }
    assert_eq!(lead_state(&s, &r), LeadState::Running);
}

#[test]
fn a_switch_to_another_computer_forgets_this_ones_rooms() {
    let mut s = state();
    crate::workspace::open_thread(&mut s, "a".into());
    s.workspace.rooms.folded = true;
    let rev = s.workspace.rooms.rev;
    reset_for_switch(&mut s);
    let rooms = &s.workspace.rooms;
    assert!(rooms.list.is_empty() && rooms.open.is_none() && rooms.lead.is_none());
    assert!(rooms.folded, "the fold is the person's, not the computer's");
    assert_ne!(rooms.rev, rev, "the sidebar reads its shelves again");
}

/// The room draws around the chat: the strip, a tab per draft, the Main
/// Bot pane; a click on a tab opens that draft.
#[test]
fn the_room_draws_its_strip_tabs_and_main_bot_and_a_tab_click_switches() {
    let app = rune::App::new(rune::AppSpec::new(
        "ZLO test",
        (1480., 860.),
        crate::placeholder_init,
        crate::view,
    ));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    s.prefs = Default::default();
    crate::workspace::fixtures::fixture_rooms(&mut s);
    let mut rt = rune::Runtime::new(s, crate::view, (1480., 860.), rune::Env::new(true, 1.));
    rt.frame(0.);
    rt.frame(1. / 60.);
    let rect = |rt: &rune::Runtime<State>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .map(|e| e.rect)
    };
    for key in [
        "rooms-section",
        "room-r-launch",
        "room-running-r-launch",
        "room-strip",
        "room-title",
        "room-tab-t1",
        "room-tab-t-plain",
        "room-add-draft",
        "room-lead",
        "room-lead-dormant",
    ] {
        assert!(rect(&rt, key).is_some(), "{key} is drawn");
    }
    assert!(
        rect(&rt, "room-running-r-notes").is_none(),
        "an idle room has no dot"
    );
    let strip = rect(&rt, "room-strip").expect("strip");
    let chat = rect(&rt, "chat-root").expect("chat");
    let lead = rect(&rt, "room-lead").expect("lead");
    assert!(
        chat[1] >= strip[1] + strip[3] - 0.5,
        "the chat sits under the strip"
    );
    assert!(
        lead[0] >= chat[0] + chat[2] - 0.5,
        "the Main Bot sits beside the chat"
    );

    let tab = rect(&rt, "room-tab-t-plain").expect("tab");
    let (x, y) = (tab[0] + 20., tab[1] + tab[3] / 2.);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1. / 60.);
    assert_eq!(crate::workspace::active_id(&rt.state), Some("t-plain"));
    assert_eq!(rt.state.workspace.rooms.open.as_deref(), Some("r-launch"));

    // ⌘0's handler folds the pane out of the tree.
    rt.update(|s, _| toggle_lead(s));
    for _ in 0..40 {
        rt.frame(1. / 60.);
    }
    assert!(rect(&rt, "room-lead").is_none());
}

/// The list rides the inbox's read; a gateway without the route (an older
/// build) is asked once and the section goes away.
#[test]
fn a_gateway_without_rooms_is_asked_once_and_hides_the_section() {
    use crate::jobs::harness::Pump;
    use crate::test_gateway::{Answer, Gateway};
    use std::time::Duration;

    let gateway = Gateway::start(vec![Answer::ok(
        serde_json::to_string(&InboxListResponse::default()).expect("json"),
    )]);
    let mut s = crate::chat::fixtures::test_state();
    s.rt.backend = Some(gateway.backend());
    let mut pump = Pump::install(&mut s);
    assert!(s.workspace.rooms.supported());
    inbox::refresh(&mut s);
    assert!(pump.until(&mut s, Duration::from_secs(10), |s| {
        !s.workspace.rooms.supported()
    }));
    inbox::refresh(&mut s);
    assert!(pump.until(&mut s, Duration::from_secs(10), |s| {
        !s.workspace.inbox.is_loading()
    }));
    assert_eq!(gateway.requests_to("/rooms?include_archived=false"), 1);

    // A served route answers with the rooms, and a new connection asks again.
    gateway.route(
        "/rooms?include_archived=false",
        Answer::ok(r#"{"rooms":[{"roomId":"r1","title":"Launch","drafts":[{"threadId":"a"}]}]}"#),
    );
    connected(&mut s);
    assert!(pump.until(&mut s, Duration::from_secs(10), |s| {
        !s.workspace.rooms.list.is_empty()
    }));
    assert!(s.workspace.rooms.supported() && holds(&s, "a"));
}
