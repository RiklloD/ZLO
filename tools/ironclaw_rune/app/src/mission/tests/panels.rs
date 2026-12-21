//! What lies beside the garden: the sheet, the ledger, the drawer. Each
//! opens on its own thing and `Esc` closes one of them at a time.

use rune::Key;
use zlo_client::mission::{MissionLedgerPage, MissionSettleRequest};

use super::super::live::Request;
use super::super::{fixtures, ledger};
use super::*;

#[test]
fn escape_closes_one_thing_at_a_time_and_never_leaves_the_page() {
    let mut rt = runtime(fixtures::sheet_decision);
    assert!(rt.state.mission.sheet.is_some());
    key(&mut rt, Key::Escape);
    let m = &rt.state.mission;
    assert!(m.sheet.is_none() && m.selected.is_none());
    assert_eq!(focus(&rt), Some("zlo"), "the planet stays");
    typed(&mut rt, "l");
    assert!(rt.state.mission.ledger.is_some());
    key(&mut rt, Key::Escape);
    assert!(rt.state.mission.ledger.is_none());
    assert_eq!(focus(&rt), Some("zlo"));
    key(&mut rt, Key::Escape);
    assert_eq!(focus(&rt), None);
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.page, crate::state::Page::Mission);
}

#[test]
fn a_profiles_ledger_reads_searches_and_puts_work_back() {
    let mut rt = runtime(fixtures::focused);
    typed(&mut rt, "l");
    land(&mut rt);
    assert!(shown(&rt, "mc-ledger"));
    let Some(Request::Ledger { request, asked }) = sent(&rt).last().cloned() else {
        panic!("no page was asked for");
    };
    assert_eq!(request.profile_id, "zlo");
    assert!(request.cursor.is_none() && request.query.is_none());
    let rows = |rt: &Runtime<State>| rt.state.mission.ledger.as_ref().map(|l| l.rows.len());
    let full = rows(&rt).expect("open");
    assert!(full > 1);

    // An older query's page that arrives late is dropped.
    rt.update(move |s, _| {
        let page = MissionLedgerPage {
            rows: Vec::new(),
            next_cursor: None,
            total_count: 0,
        };
        ledger::landed(s, "zlo", asked - 1, false, Ok(page));
    });
    assert_eq!(rows(&rt), Some(full));

    rt.click("mc-ledger-zlo-settled-1-reopen");
    let back = Request::Settle(MissionSettleRequest {
        thread_ids: vec!["zlo-settled-1".into()],
        settle: false,
    });
    assert_eq!(sent(&rt).last(), Some(&back));
    assert_eq!(rows(&rt), Some(full - 1));

    // Searching: what is typed goes to the field and not to the page.
    let mut rt = runtime(|s| fixtures::focused_on(s, "research"));
    typed(&mut rt, "l");
    land(&mut rt);
    rt.click("mc-ledger-search");
    for letter in ["s", "u", "r", "v", "e", "y"] {
        typed(&mut rt, letter);
    }
    assert_eq!(rows(&rt), Some(1), "one settled project mentions it");
    assert!(!rt.state.mission.bar.commanding());
}

#[test]
fn novas_conversation_opens_in_the_sheet_and_closing_it_stops_nothing() {
    for open in ["key", "lantern"] {
        let mut rt = runtime(calm);
        match open {
            "key" => command(&mut rt, 'n'),
            _ => rt.click("mc-nova"),
        }
        land(&mut rt);
        assert!(rt.state.mission.sheet.as_ref().is_some_and(|x| x.nova));
        // Its thread is made on first use.
        assert_eq!(sent(&rt), [Request::NovaThread]);
        key(&mut rt, Key::Escape);
        assert!(rt.state.mission.sheet.is_none());
        assert_eq!(sent(&rt).len(), 1, "closing sends nothing about a run");
    }
}

#[test]
fn idle_work_stays_in_reach_until_it_is_settled_and_can_go_on() {
    let mut rt = runtime(fixtures::focused);
    let store = &rt.state.mission.store;
    assert!(store.can_settle("zlo-old-1"));
    rt.click("mc-p-zlo-old-1");
    land(&mut rt);
    rt.click("mc-sheet-resume");
    assert_eq!(
        sent(&rt).last(),
        Some(&Request::Continue {
            thread_id: "zlo-old-1".into(),
            run_id: None,
        })
    );
}

#[test]
fn what_a_planet_cannot_carry_is_one_press_away() {
    let mut rt = runtime(|s| {
        let mut map = fixtures::day();
        map.attention.clear();
        let zlo = &mut map.profiles[0].projects;
        for i in 0..20 {
            let state = zlo_client::mission::MapProjectState::Open;
            zlo.push(fixtures::project(
                &format!("x{i}"),
                "One more",
                state,
                vec![],
            ));
        }
        fixtures::scene(s, map);
        super::super::focus_profile(s, "zlo");
    });
    let more = rt
        .state
        .mission
        .sky
        .planet("zlo")
        .expect("zlo")
        .more
        .clone();
    assert!(!more.is_empty());
    rt.click("mc-nova-more");
    land(&mut rt);
    assert!(shown(&rt, "mc-drawer"));
    rt.click(&format!("mc-drawer-{}", more[0]));
    land(&mut rt);
    let m = &rt.state.mission;
    assert!(m.drawer.is_none());
    let open = m.sheet.as_ref().and_then(|x| x.thread.as_deref());
    assert_eq!(open, Some(more[0].as_str()));
}
