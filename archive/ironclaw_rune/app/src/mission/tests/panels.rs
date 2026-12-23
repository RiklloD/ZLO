//! What lies beside the garden: the sheet, the ledger, the drawer. Each
//! opens on its own thing and `Esc` closes one of them at a time.

use rune::{GesturePhase, Key, WheelEvent};
use zlo_client::mission::{
    MapProjectState, MissionLedgerPage, MissionLedgerRow, MissionSettleRequest,
};

use super::super::live::Request;
use super::super::{fixtures, ledger, open_project};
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
    let Some(Request::Ledger { request, asked, .. }) = sent(&rt).last().cloned() else {
        panic!("no page was asked for");
    };
    assert_eq!(request.profile_id.as_deref(), Some("zlo"));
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
        ledger::landed(s, &None, asked - 1, false, Ok(page));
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
    // Open, it comes out of the fold, however quiet it is, and the camera
    // is at it; put down again, it folds with the others.
    let out = |rt: &Runtime<State>| {
        let m = &rt.state.mission;
        let planet = m.sky.planet("zlo").expect("there");
        assert_eq!(planet.moons.len(), super::super::sky::MAX_MOONS);
        m.sky.moon(&more[0]).is_some()
    };
    assert!(out(&rt));
    remap(&mut rt, |_| {});
    assert!(out(&rt) && rt.state.mission.selected == Some(project(&more[0])));
    key(&mut rt, Key::Escape);
    remap(&mut rt, |_| {});
    assert!(!out(&rt));
}

/// Two fingers down on the middle of `over`, moved by `dy` a frame, let go.
fn read_on(rt: &mut Runtime<State>, over: &str, dy: f32) {
    let at = middle(rt, over);
    rt.pointer_move(at.0, at.1);
    let mut send = |dy: f32, phase| {
        let mut e = WheelEvent::new(0., dy).at(at.0, at.1).phase(phase);
        e.precise = true;
        rt.wheel_event(e);
        rt.frame(TICK);
    };
    send(0., GesturePhase::Began);
    for _ in 0..12 {
        send(dy, GesturePhase::Moved);
    }
    send(0., GesturePhase::Ended);
    land(rt);
}

/// What lies on a panel scrolls under the hand, to its end and no further:
/// the garden behind it never takes the gesture.
#[test]
fn a_panel_scrolls_under_the_hand_and_the_garden_behind_it_stays() {
    let long = |s: &mut State| {
        let said = "One more paragraph of what it found, long enough to fill a line.\n\n";
        fixtures::scene(s, fixtures::day());
        fixtures::sheet_on(
            s,
            project("thesis-ch3"),
            vec![
                fixtures::said("msg:1", "Draft chapter 3."),
                fixtures::answered("msg:2", &said.repeat(60)),
            ],
        );
    };
    let check = |mut rt: Runtime<State>, panel: &str, list: &str, down: bool| {
        land(&mut rt);
        let (from, selected) = (
            focus(&rt).map(String::from),
            rt.state.mission.selected.clone(),
        );
        let offset = |rt: &Runtime<State>| rt.scroll_offset_f64(list).map(|o| o.1);
        let before = offset(&rt).unwrap_or_else(|| panic!("{list} scrolls"));
        // A transcript rests at its end: it is read back up.
        let by = if down { -30. } else { 30. };
        read_on(&mut rt, panel, by);
        let after = offset(&rt).expect("still there");
        assert!((after - before).abs() > 100., "{list}: {before} to {after}");
        for _ in 0..12 {
            read_on(&mut rt, panel, by);
        }
        assert_eq!(focus(&rt), from.as_deref(), "{list}: the camera stays");
        assert_eq!(rt.state.mission.selected, selected);
    };
    check(runtime(long), "mc-pane", "mc-sheet-scroll", true);
    let work = move |s: &mut State| {
        long(s);
        s.mission.sheet.as_mut().expect("open").work = true;
    };
    check(runtime(work), "mc-pane", "transcript:thesis-ch3", false);

    let mut rt = runtime(fixtures::focused);
    typed(&mut rt, "l");
    rt.update(|s, _| {
        let row = |i: i64| MissionLedgerRow {
            thread_id: format!("old-{i}"),
            profile_id: "zlo".into(),
            title: format!("Settled project {i}"),
            goal_objective: None,
            outcome: Some("It is done.".into()),
            outcome_source: None,
            made: Vec::new(),
            changed: None,
            settled_at: fixtures::NOW - i * 3_600_000,
            last_activity_at: fixtures::NOW,
            task_count: 0,
        };
        s.mission.ledger.as_mut().expect("open").rows = (0..60).map(row).collect();
    });
    check(rt, "mc-pane", "mc-ledger-scroll", true);
}

/// Out in the garden the titlebar's history is everybody's, and nobody is
/// flown to. What is opened from it lies over the list, and closing that
/// comes back to it.
#[test]
fn history_in_the_garden_is_everybodys_and_waits_behind_what_is_opened() {
    let mut rt = runtime(calm);
    rt.click("mc-work-toggle");
    land(&mut rt);
    assert_eq!(focus(&rt), None, "the camera stays out");
    let whose = |rt: &Runtime<State>| {
        let ledger = rt.state.mission.ledger.as_ref().expect("open");
        let mut ids: Vec<_> = ledger.rows.iter().map(|r| r.profile_id.clone()).collect();
        let newest_first = ledger
            .rows
            .is_sorted_by_key(|r| std::cmp::Reverse(r.settled_at));
        assert!(newest_first, "one list, by time");
        ids.sort();
        ids.dedup();
        (ledger.profile_id.clone(), ids)
    };
    let (of, ids) = whose(&rt);
    assert!(of.is_none() && ids.len() > 2, "{ids:?}");

    rt.click("mc-ledger-zlo-settled-1-open");
    land(&mut rt);
    let m = &rt.state.mission;
    let open = m.sheet.as_ref().and_then(|x| x.thread.as_deref());
    assert_eq!(open, Some("zlo-settled-1"));
    assert!(shown(&rt, "mc-sheet-reopen"), "it can come back from here");
    assert!(shown(&rt, "mc-place-profile"), "it says whose it was");
    key(&mut rt, Key::Escape);
    land(&mut rt);
    assert!(shown(&rt, "mc-ledger") && !shown(&rt, "mc-sheet"));
    rt.click("mc-work-toggle");
    land(&mut rt);
    assert!(rt.state.mission.ledger.is_none());

    // Kept from there: it comes back, and stays.
    rt.click("mc-work-toggle");
    land(&mut rt);
    rt.click("mc-ledger-zlo-settled-1-open");
    land(&mut rt);
    rt.click("mc-sheet-keep");
    let keep = Request::Keep {
        thread_id: "zlo-settled-1".into(),
        keep: true,
    };
    let back = Request::Settle(MissionSettleRequest {
        thread_ids: vec!["zlo-settled-1".into()],
        settle: false,
    });
    assert!(sent(&rt).ends_with(&[back, keep]), "{:?}", sent(&rt));

    // At a planet it is that planet's, with everybody's a press away.
    let mut rt = runtime(fixtures::focused);
    rt.click("mc-work-toggle");
    land(&mut rt);
    assert_eq!(whose(&rt), (Some("zlo".into()), vec!["zlo".into()]));
    rt.click("mc-ledger-all");
    land(&mut rt);
    assert!(whose(&rt).1.len() > 2);
    assert_eq!(focus(&rt), Some("zlo"));
    rt.click("mc-ledger-one");
    land(&mut rt);
    assert_eq!(whose(&rt).0.as_deref(), Some("zlo"));
}

/// An answer came in on the open sheet, in front of the person, and stayed
/// "New to read" until they pressed "Mark read".
#[test]
fn an_answer_on_the_open_sheet_is_read_when_the_person_moves() {
    let mut rt = runtime(fixtures::sheet_decision);
    let id = {
        let sheet = rt.state.mission.sheet.as_ref().expect("a sheet");
        let thread = sheet.thread.clone().expect("a thread");
        let (_, project) = rt.state.mission.store.locate(&thread).expect("mapped");
        project.project_id.clone()
    };
    let now = rt.state.mission.now_ms();
    let lands = |rt: &mut Runtime<State>, ago: i64| {
        let id = id.clone();
        remap(rt, move |map| {
            map.attention.clear();
            for profile in &mut map.profiles {
                for p in profile.projects.iter_mut().filter(|p| p.project_id == id) {
                    p.state = MapProjectState::CompleteUnread;
                    p.last_ended_at = Some(now - ago);
                }
            }
        });
        land(rt);
    };
    let state = |rt: &Runtime<State>| rt.state.mission.store.project(&id).map(|p| p.state);
    // It is just in: a hand already moving has read nothing yet.
    lands(&mut rt, 100);
    let [x, y, ..] = rect(&rt, "mc-pane");
    let (x, y) = (x + 90., y + 24.);
    rt.pointer_move(x, y);
    rt.frame(TICK);
    assert_eq!(state(&rt), Some(MapProjectState::CompleteUnread));
    // It has stood there, and nobody moved: still new.
    lands(&mut rt, 60_000);
    frames(&mut rt, 120);
    assert_eq!(state(&rt), Some(MapProjectState::CompleteUnread));
    rt.pointer_move(x + 3., y);
    rt.frame(TICK);
    assert_eq!(state(&rt), Some(MapProjectState::CompleteRead));
    assert!(sent(&rt).iter().any(|r| matches!(r, Request::MarkRead(_))));
}

/// A title of one long line ran through the time and out of the card.
#[test]
fn a_long_title_in_the_history_ends_before_its_time() {
    let mut rt = runtime(fixtures::focused);
    typed(&mut rt, "l");
    land(&mut rt);
    rt.update(|s, tx| {
        tx.animated();
        let rows = s.mission.ledger.as_mut().map(|l| &mut l.rows);
        for (i, row) in rows.into_iter().flatten().take(2).enumerate() {
            row.title = ["{\"a\":\"b\"}".repeat(12), "Rent and ".repeat(12)][i].clone();
        }
    });
    land(&mut rt);
    let rows = rt.state.mission.ledger.as_ref().map(|l| &l.rows);
    let ids: Vec<String> = rows
        .into_iter()
        .flatten()
        .take(2)
        .map(|r| r.thread_id.clone())
        .collect();
    assert_eq!(ids.len(), 2);
    for id in ids {
        let at = |part: &str| {
            rt.presented(&format!("mc-ledger-{id}-{part}"))
                .expect("drawn")
                .0
        };
        let (title, end) = (at("title"), at("end"));
        assert!(
            title[0] + title[2] <= end[0] + 0.5,
            "{title:?} before {end:?}"
        );
        assert!(title[3] < 45., "two lines at most: {title:?}");
    }
}

/// "Neighbourhood Allotment and Orchard Restoration Committee" ran under the
/// close button and out of the card, and the project after it with it.
#[test]
fn where_a_pane_is_ends_before_what_closes_it() {
    let long = |s: &mut State| {
        for p in &mut s.mission.store.map.profiles {
            p.display_name = "Neighbourhood Allotment and Orchard Restoration Committee".into();
        }
    };
    let end = |rt: &Runtime<State>, key: &str| {
        let ([x, _, w, _], _) = rt.presented(key).expect("drawn");
        x + w
    };
    let mut rt = runtime(calm);
    rt.update(move |s, tx| {
        long(s);
        open_project(s, "thesis-ch3", tx);
    });
    land(&mut rt);
    assert!(end(&rt, "mc-place-profile") < rect(&rt, "mc-sheet-close")[0]);

    // The page of a document names the project as well.
    let mut rt = runtime(super::super::chrome_scenes::read);
    rt.update(move |s, tx| {
        tx.animated();
        long(s);
    });
    land(&mut rt);
    let close = rect(&rt, "mc-read-close")[0];
    for key in ["mc-place-profile", "mc-place-project"] {
        assert!(end(&rt, key) < close, "{key} ends at {}", end(&rt, key));
    }
}
