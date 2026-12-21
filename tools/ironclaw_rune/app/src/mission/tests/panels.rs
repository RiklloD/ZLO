//! What lies beside the garden: the sheet, the ledger, the drawer. Each
//! opens on its own thing and `Esc` closes one of them at a time.

use rune::Key;
use zlo_client::mission::{MissionLedgerPage, MissionSettleRequest};

use super::super::live::Request;
use super::super::{fixtures, ledger, sheet};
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
fn a_sheet_on_a_decision_says_its_question_once_and_can_be_answered() {
    let rt = runtime(fixtures::sheet_decision);
    let item = |a: &&AttentionItem| a.source_ref == "ask-build";
    let all = &rt.state.mission.store.map.attention;
    let question = all
        .iter()
        .find(item)
        .expect("the question")
        .question
        .clone();
    // Its moon says it too, small, in the garden beside the sheet.
    let [left, ..] = rect(&rt, "mc-sheet");
    let copies = rt
        .elements()
        .iter()
        .filter(|e| !e.exiting && e.rect[0] >= left)
        .filter(|e| e.text.as_deref() == Some(question.as_str()))
        .count();
    assert_eq!(copies, 1);
    assert!(shown(&rt, "mc-q-ask-build-c0") && shown(&rt, "mc-q-ask-build-c1"));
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
    for open in ["key", "lantern", "titlebar"] {
        let mut rt = runtime(calm);
        match open {
            "key" => command(&mut rt, 'n'),
            "lantern" => rt.click("mc-nova"),
            _ => rt.click("mc-side-toggle"),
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
fn the_titlebars_two_buttons_open_and_close_the_side_panels() {
    let mut rt = runtime(calm);
    rt.click("mc-work-toggle");
    land(&mut rt);
    assert!(rt.state.mission.ledger.is_some());
    rt.click("mc-side-toggle");
    land(&mut rt);
    let m = &rt.state.mission;
    assert!(
        m.ledger.is_none() && m.sheet.is_some(),
        "one panel at a time"
    );
    rt.click("mc-side-toggle");
    assert!(rt.state.mission.sheet.is_none());
    rt.click("mc-work-toggle");
    land(&mut rt);
    rt.click("mc-work-toggle");
    assert!(rt.state.mission.ledger.is_none());
}

#[test]
fn a_closing_panel_never_lets_the_garden_show_through_its_words() {
    for (open, panel) in [
        (
            (|s: &mut State, tx: &mut rune::Tx| super::super::open_node(s, &task("zlo-layout"), tx))
                as fn(&mut State, &mut rune::Tx),
            "mc-sheet-zlo-layout",
        ),
        (|s, tx| ledger::open(s, "zlo", tx), sheet::LEDGER_KEY),
    ] {
        let mut rt = runtime(fixtures::focused);
        rt.update(open);
        land(&mut rt);
        key(&mut rt, Key::Escape);
        let mut seen = 0;
        for _ in 0..40 {
            rt.frame(TICK);
            for e in rt.elements() {
                if e.key.as_deref() == Some(panel) && e.exiting {
                    seen += 1;
                    let over = e.rect[0] < SIZE.0 - 40.;
                    assert!(!over || e.opacity > 0.99, "{panel} faded over the garden");
                }
            }
        }
        assert!(seen > 3, "{panel} left with a movement, not a cut");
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
    rt.click(&format!("mc-drawer-{}-open", more[0]));
    land(&mut rt);
    let m = &rt.state.mission;
    assert!(m.drawer.is_none());
    let open = m.sheet.as_ref().and_then(|x| x.thread.as_deref());
    assert_eq!(open, Some(more[0].as_str()));
}
