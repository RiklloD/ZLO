//! The left column: its five places, what a press does in each, on which
//! computer, and the foot that opens in it.

use rune::Key;
use zlo_client::environments::THIS_MAC;
use zlo_client::mission::{MapProjectState, MissionPresenceMode};

use super::super::desk::scenes::{self, FEDORA};
use super::super::desk::{Over, Place};
use super::super::toggle_activity;
use super::*;
use crate::state::Page;

/// The key of what each place shows.
const INSIDE: [(Place, &str); 5] = [
    (Place::Activity, "mc-now"),
    (Place::Agents, "mc-agents"),
    (Place::Browser, "mc-browser"),
    (Place::Routines, "mc-routines"),
    (Place::Computers, "mc-computers"),
];

/// A working day on `place`, in a window tall enough to show all of it.
fn on(place: Place) -> Runtime<State> {
    sized((1280., 1200.), move |s| scenes::day(s, place))
}

fn press(rt: &mut Runtime<State>, key: &str) {
    rt.click(key);
    land(rt);
}

/// Every text of the column, top to bottom.
fn words(rt: &Runtime<State>) -> Vec<String> {
    rt.elements()
        .iter()
        .filter(|e| !e.exiting && e.path.contains("mc-desk"))
        .filter_map(|e| e.text.clone())
        .collect()
}

fn says(rt: &Runtime<State>, what: &str) -> bool {
    words(rt).iter().any(|w| w == what)
}

fn asked(rt: &Runtime<State>) -> Vec<(&str, &str)> {
    let asked = &rt.state.mission.desk.asked;
    asked
        .iter()
        .map(|(c, a)| (c.as_str(), a.as_str()))
        .collect()
}

fn wheel(rt: &mut Runtime<State>, at: (f32, f32), dy: f32) {
    for _ in 0..6 {
        let mut e = rune::WheelEvent::new(0., dy).at(at.0, at.1);
        e.precise = true;
        rt.wheel_event(e);
        rt.frame(TICK);
    }
    land(rt);
}

#[test]
fn each_place_opens_by_its_glyph_and_by_its_key_and_is_kept() {
    let mut rt = on(Place::Activity);
    for (place, inside) in INSIDE.into_iter().rev() {
        press(&mut rt, &format!("mc-desk-{}", place.id()));
        assert!(shown(&rt, inside), "{inside}");
        let others = INSIDE.iter().filter(|(p, _)| *p != place);
        assert!(others.clone().all(|(_, key)| !shown(&rt, key)), "{inside}");
        assert!(says(&rt, place.name()), "the picked one is named");
        assert!(others.clone().all(|(p, _)| !says(&rt, p.name())));
        assert_eq!(rt.state.prefs.mission_place, place.id());
    }
    for (n, (_, inside)) in ['1', '2', '3', '4', '5'].into_iter().zip(INSIDE) {
        command(&mut rt, n);
        land(&mut rt);
        assert!(shown(&rt, inside), "{n}");
    }
    assert_eq!(rt.state.page, Page::Mission);
}

/// The hand learns where a glyph is: picking one must not move the others.
#[test]
fn the_glyphs_keep_their_places_whichever_is_picked() {
    let mut rt = on(Place::Activity);
    let places = |rt: &Runtime<State>| {
        Place::ALL.map(|p| rect(rt, &format!("mc-desk-{}", p.id())).map(f32::round))
    };
    let first = places(&rt);
    for place in Place::ALL {
        press(&mut rt, &format!("mc-desk-{}", place.id()));
        assert_eq!(places(&rt), first, "{}", place.name());
        assert!(says(&rt, place.name()));
    }
}

#[test]
fn a_key_brings_the_folded_column_out_and_the_panels_key_puts_it_away() {
    let mut rt = runtime(|s| {
        scenes::day(s, Place::Computers);
        s.workspace.sidebar.set_open(false);
    });
    rt.update(toggle_activity);
    land(&mut rt);
    assert!(rt.state.workspace.sidebar.is_open() && shown(&rt, "mc-now"));
    // On another place it turns to what is going on; there it goes.
    command(&mut rt, '4');
    rt.update(toggle_activity);
    land(&mut rt);
    assert!(rt.state.workspace.sidebar.is_open() && shown(&rt, "mc-now"));
    rt.update(toggle_activity);
    land(&mut rt);
    assert!(!rt.state.workspace.sidebar.is_open());
    command(&mut rt, '5');
    land(&mut rt);
    assert!(rt.state.workspace.sidebar.is_open() && shown(&rt, "mc-computers"));
}

#[test]
fn activity_says_what_waits_first_and_a_row_goes_to_its_place() {
    let mut rt = on(Place::Activity);
    assert!(says(&rt, "Three things wait on you"));
    let top = |rt: &Runtime<State>, key: &str| rect(rt, key)[1];
    // The longest wait, then what is new, then what runs.
    let order = [
        "mc-now-mc-t-club-event",
        "mc-now-mc-t-zlo-build",
        "mc-now-mc-t-mob-pair",
        "mc-now-mc-t-zlo-layout",
    ];
    for pair in order.windows(2) {
        assert!(top(&rt, pair[0]) < top(&rt, pair[1]), "{pair:?}");
    }
    let mut keys: Vec<String> = rt
        .elements()
        .iter()
        .filter_map(|e| e.key.as_deref())
        .filter(|k| k.starts_with("mc-now-mc-"))
        .map(str::to_string)
        .collect();
    let all = keys.len();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), all, "nothing is listed twice");

    // Its planet lights under a row; a press opens it, and the column stays.
    let at = middle(&rt, "mc-now-mc-t-mob-pair");
    rt.pointer_move(at.0, at.1);
    rt.frame(TICK);
    let mobile = NodeId::Profile("mobile".into());
    assert_eq!(rt.state.mission.hover, Some(mobile));
    press(&mut rt, "mc-now-mc-t-zlo-layout");
    assert_eq!(rt.state.mission.selected, Some(task("zlo-layout")));
    assert!(shown(&rt, "mc-sheet") && shown(&rt, "mc-now"));

    // What is new can be read off without opening it.
    press(&mut rt, "mc-now-read-mc-p-thesis-ch3");
    assert!(
        sent(&rt)
            .iter()
            .any(|r| matches!(r, Request::MarkRead(m) if m.thread_id == "thesis-ch3")),
        "{:?}",
        sent(&rt)
    );
    assert_eq!(rt.state.mission.selected, Some(task("zlo-layout")));
}

#[test]
fn a_project_that_waits_on_the_person_is_not_also_at_work() {
    let mut rt = on(Place::Activity);
    remap(&mut rt, |map| {
        // Its own run asks: it goes on counting as running until answered.
        let project = map
            .profiles
            .iter_mut()
            .flat_map(|p| &mut p.projects)
            .find(|p| p.project_id == "mob-rel")
            .expect("the release");
        project.tasks.clear();
        project.state = MapProjectState::Planning;
        project.working_since = Some(fixtures::NOW - 60_000);
        let mut ask = approval("own");
        ask.thread_id = "mob-rel".into();
        ask.task_title = None;
        map.attention = vec![ask];
    });
    land(&mut rt);
    let rows = rt
        .elements()
        .iter()
        .filter(|e| e.key.as_deref() == Some("mc-now-mc-p-mob-rel"))
        .count();
    assert_eq!(rows, 1);
}

#[test]
fn a_stopped_thread_says_why_in_its_row() {
    let mut rt = on(Place::Activity);
    remap(&mut rt, |map| {
        let mut stopped = approval("stopped");
        stopped.kind = AttentionKind::Broken;
        stopped.question = "It stopped before it was done".into();
        stopped.why = Some("OpenRouter is out of credit. Add some, then retry.".into());
        map.attention = vec![stopped];
    });
    land(&mut rt);
    assert!(says(&rt, "OpenRouter is out of credit."));
    assert!(!says(&rt, "It stopped before it was done"));
}

#[test]
fn how_to_be_reached_is_picked_in_words() {
    let mut rt = on(Place::Activity);
    // Behind the bell: it is changed once in a while, and read never.
    assert!(!shown(&rt, "mc-reach-My phone"));
    press(&mut rt, "mc-desk-bell");
    for (words, mode) in [
        ("My phone", MissionPresenceMode::Away),
        ("Stay quiet", MissionPresenceMode::Quiet),
        ("Tell me here", MissionPresenceMode::Here),
    ] {
        press(&mut rt, &format!("mc-reach-{words}"));
        assert_eq!(rt.state.prefs.mission_presence, mode);
    }
}

#[test]
fn agents_of_every_computer_are_listed_with_their_helpers_under_them() {
    let mut rt = on(Place::Agents);
    assert!(says(&rt, "10 agents, three need you"), "{:?}", words(&rt));
    let left = |key: &str| {
        let logo = rect(&rt, key);
        (logo[1], logo[3])
    };
    // A helper right under the one that sent it.
    let (lead, high) = left("mc-agent-zlo-map");
    let (helper, _) = left("mc-agent-zlo-feed");
    assert!((helper - lead - high).abs() < 2.);
    assert!(shown(&rt, "mc-agent-res-coverage"), "fedora's too");
    // What waits says what it asks; what ended lately is at its foot.
    assert!(says(&rt, "Ship the compact sidebar build?"));
    assert!(says(&rt, "Stopped on an error"));
    press(&mut rt, "mc-agent-res-coverage");
    assert_eq!(focus(&rt), Some("research"));
    assert_eq!(rt.state.mission.selected, Some(task("res-coverage")));
}

#[test]
fn stopping_one_takes_two_presses_and_asks_the_computer_it_is_on() {
    let mut rt = on(Place::Agents);
    press(&mut rt, "mc-agent-stop-res-coverage");
    assert!(says(&rt, "Stop it?"));
    assert!(asked(&rt).is_empty(), "one press asks nothing");
    // Pressing another arms that one instead.
    press(&mut rt, "mc-agent-stop-zlo-layout");
    press(&mut rt, "mc-agent-stop-res-coverage");
    assert!(asked(&rt).is_empty());
    press(&mut rt, "mc-agent-stop-res-coverage");
    assert_eq!(asked(&rt), [(FEDORA, "stop res-coverage")]);
    assert!(says(&rt, "Stopping") && !says(&rt, "Stop it?"));
    assert!(rt.state.mission.sheet.is_none(), "and opens nothing");
}

#[test]
fn who_is_on_a_computer_that_does_not_answer_is_not_said_to_be_at_work() {
    let rt = runtime(|s| scenes::alone(s, Place::Agents));
    assert!(says(&rt, "Seven agents, two need you"), "{:?}", words(&rt));
    assert!(says(&rt, "Last heard: Reading march.parquet"));
    assert!(!shown(&rt, "mc-agent-stop-res-coverage"));
    let rt = runtime(|s| scenes::alone(s, Place::Routines));
    assert!(says(
        &rt,
        "fedora and Mac mini are away, so their routines are not here."
    ));
    assert!(!shown(&rt, &routine("s-fuzz")));
    let rt = runtime(|s| scenes::alone(s, Place::Computers));
    assert!(!shown(&rt, &format!("mc-computer-line-{FEDORA}")));
}

/// The key of a routine's row, or of one of its buttons.
fn routine(id: &str) -> String {
    let on = if id.ends_with("s-fuzz") {
        FEDORA
    } else {
        THIS_MAC
    };
    format!("mc-routine-{id}-{on}")
}

#[test]
fn routines_stand_in_the_order_they_run_and_act_on_their_own_computer() {
    let mut rt = on(Place::Routines);
    assert!(says(&rt, "Next one in 35 min"));
    let top = |key: &str| rect(&rt, key)[1];
    let order = ["s-flats", "s-fuzz", "s-mail", "a-audit", "a-club"];
    for pair in order.windows(2) {
        let [a, b] = [pair[0], pair[1]].map(|id| top(&routine(id)));
        assert!(a < b, "{pair:?}");
    }
    press(&mut rt, &routine("run-s-fuzz"));
    press(&mut rt, &routine("pause-s-mail"));
    press(&mut rt, &routine("resume-a-club"));
    let want = [
        (FEDORA, "run s-fuzz"),
        (THIS_MAC, "pause s-mail"),
        (THIS_MAC, "resume a-club"),
    ];
    assert_eq!(asked(&rt), want);
    assert!(says(&rt, "Starting") && says(&rt, "Pausing"));
    assert!(rt.state.mission.sheet.is_none());
    // A press on one goes to what its last run did.
    press(&mut rt, &routine("a-audit"));
    let open = rt.state.mission.sheet.as_ref();
    assert_eq!(open.and_then(|x| x.thread.as_deref()), Some("x-audit"));
}

#[test]
fn an_agent_elsewhere_opens_here_whether_or_not_the_garden_has_it() {
    let mut rt = on(Place::Agents);
    rt.update(|s, _| {
        super::super::live::take(s, Some(FEDORA.into()), "fedora", true, fixtures::empty())
    });
    land(&mut rt);
    let here = rt.state.onboarding.computer.key();
    // It ended there, and the map does not list it.
    press(&mut rt, "mc-agent-fed-fuzz");
    let open = rt.state.mission.sheet.as_ref();
    assert_eq!(open.and_then(|x| x.thread.as_deref()), Some("fed-fuzz"));
    let on = super::super::live::runs_on(&rt.state, "fed-fuzz");
    assert_eq!(on.as_deref(), Some(FEDORA), "it is asked of its computer");
    assert_eq!(rt.state.onboarding.computer.key(), here);
    assert_eq!(rt.state.page, Page::Mission);
}

#[test]
fn a_computer_is_one_sentence_and_its_address_a_press_away() {
    let mut rt = on(Place::Computers);
    assert!(says(&rt, "Calm") && says(&rt, "Busy: CPU 86%"));
    assert!(says(&rt, "Seven agents, two need you"));
    assert!(says(&rt, "Three agents, one needs you"));
    let address = format!("mc-computer-address-{FEDORA}");
    assert!(!shown(&rt, &address));
    press(&mut rt, &format!("mc-computer-{FEDORA}"));
    assert!(shown(&rt, &address));
    press(&mut rt, &format!("mc-computer-{FEDORA}"));
    assert!(!shown(&rt, &address));
    press(&mut rt, &format!("mc-computer-agents-{FEDORA}"));
    assert!(shown(&rt, "mc-agents"));
    command(&mut rt, '5');
    land(&mut rt);
    press(&mut rt, &format!("mc-computer-step-{FEDORA}"));
    assert_eq!(asked(&rt), [(FEDORA, "switch")]);
}

#[test]
fn an_address_is_typed_in_the_column_and_not_to_nova() {
    let mut rt = on(Place::Browser);
    // Links of recent work, what is served here, what was opened before.
    assert!(says(&rt, "spring.techclub.dev") && says(&rt, "localhost:5173"));
    rt.click("mc-web-field");
    rt.frame(TICK);
    for letter in ["d", "o", "c", "s", ".", "r", "s", "1"] {
        typed(&mut rt, letter);
    }
    assert!(!rt.state.mission.bar.input.focused);
    assert_eq!(focus(&rt), None, "a digit is no planet while typing");
    key(&mut rt, Key::Enter);
    land(&mut rt);
    assert_eq!(asked(&rt), [("", "open https://docs.rs1")]);
    press(&mut rt, "mc-web-served-5173");
    assert_eq!(asked(&rt)[1], ("", "open http://localhost:5173"));
    // `Esc` hands the keys back.
    rt.click("mc-web-field");
    rt.frame(TICK);
    key(&mut rt, Key::Escape);
    typed(&mut rt, "h");
    assert!(rt.state.mission.bar.input.focused);
}

#[test]
fn a_page_stays_while_sheets_come_and_go() {
    let mut rt = runtime(scenes::page);
    assert!(shown(&rt, "native-browser"));
    rt.update(|s, tx| super::super::open_project(s, "thesis-ch3", tx));
    land(&mut rt);
    assert!(shown(&rt, "mc-sheet") && shown(&rt, "native-browser"));
    let [_, _, w, h] = rect(&rt, "native-browser");
    assert!(w > 250. && h > 400., "it fills the column: {w} x {h}");
    press(&mut rt, "mc-web-close");
    assert!(!shown(&rt, "native-browser") && shown(&rt, "mc-sheet"));
}

#[test]
fn the_bell_opens_in_the_column_and_its_rows_go_to_the_work() {
    let mut rt = runtime(|s| {
        scenes::bell(s);
        s.mission.desk.over = None;
    });
    press(&mut rt, "mc-desk-bell");
    assert!(shown(&rt, "mc-bell") && !shown(&rt, "mc-now"));
    assert_eq!(rt.state.page, Page::Mission, "the garden stays");
    // Both computers', the newest first.
    let top = |key: &str| rect(&rt, key)[1];
    assert!(top("mc-bell-f1") < top("mc-bell-n1"));
    assert!(top("mc-bell-n1") < top("mc-bell-n2"));
    press(&mut rt, "mc-bell-f1");
    assert_eq!(rt.state.mission.selected, Some(task("res-backtest")));
    assert!(shown(&rt, "mc-bell"), "the list stays to go on from");
    key(&mut rt, Key::Escape);
    land(&mut rt);
    assert!(shown(&rt, "mc-now") && shown(&rt, "mc-sheet"));
    press(&mut rt, "mc-desk-bell");
    press(&mut rt, "mc-desk-usage");
    assert!(shown(&rt, "mc-usage") && !shown(&rt, "mc-bell"));
    press(&mut rt, "mc-desk-routines");
    assert!(shown(&rt, "mc-routines") && !shown(&rt, "mc-usage"));
}

#[test]
fn usage_says_each_limit_and_when_it_resets() {
    let rt = runtime(scenes::limits);
    assert!(says(&rt, "72%") && says(&rt, "94%"));
    let words = words(&rt);
    assert!(
        words
            .iter()
            .any(|w| w.starts_with("Almost used up, resets in")),
        "{words:?}"
    );
}

#[test]
fn settings_and_the_whole_pages_come_back_to_the_garden() {
    for (open, page) in [
        ("mc-desk-settings", Page::Settings),
        ("mc-bell-page", Page::Notifications),
    ] {
        let mut rt = runtime(scenes::bell);
        press(&mut rt, open);
        assert_eq!(rt.state.page, page);
        rt.update(|s, _| crate::workspace::show(s, Page::Usage));
        rt.update(|s, _| crate::workspace::back_to_threads(s));
        land(&mut rt);
        assert_eq!(rt.state.page, Page::Mission, "{open}");
        assert_eq!(rt.state.mission.desk.over, Some(Over::Bell), "as it was");
    }
    // `Esc` is the same way back.
    let mut rt = on(Place::Agents);
    press(&mut rt, "mc-desk-settings");
    key(&mut rt, Key::Escape);
    land(&mut rt);
    assert!(shown(&rt, "mc-agents"));
    // From a chat, Back goes to the chat.
    rt.update(|s, _| {
        s.page = Page::Chat;
        crate::workspace::show(s, Page::Settings);
        crate::workspace::back_to_threads(s);
    });
    assert_ne!(rt.state.page, Page::Mission);
}

#[test]
fn the_wheel_scrolls_the_list_under_it_and_leaves_the_garden_alone() {
    for (place, row) in [
        (Place::Activity, "mc-now-mc-t-club-event"),
        (Place::Agents, "mc-agent-zlo-map"),
        (Place::Routines, "mc-routine-s-flats-this-mac"),
        (Place::Computers, "mc-computer-this-mac"),
    ] {
        let mut rt = sized((1100., 420.), |s| scenes::day(s, place));
        let before = rect(&rt, row)[1];
        let at = middle(&rt, row);
        let planet = rect(&rt, "mc-core-zlo");
        wheel(&mut rt, at, -30.);
        let after = rect(&rt, row)[1];
        assert!(after < before - 60., "{row}: {before} then {after}");
        assert_eq!(rect(&rt, "mc-core-zlo"), planet, "{row}");
        assert_eq!(focus(&rt), None);
    }
}

#[test]
fn no_place_draws_past_the_column_at_any_width() {
    for width in [220., 300., 460., 520.] {
        for place in Place::ALL {
            let rt = runtime(move |s| scenes::wide(s, place, width));
            for e in rt.elements() {
                let inside = !e.exiting && e.path.contains("mc-desk") && e.text.is_some();
                let right = e.rect[0] + e.rect[2];
                assert!(
                    !inside || right <= width + 0.5,
                    "{place:?} at {width}: {:?} ends at {right}",
                    e.text
                );
            }
        }
    }
}

#[test]
fn a_resting_column_asks_for_no_frames() {
    let places = Place::ALL.map(|p| (Some(p), None));
    let overs = [Over::Bell, Over::Usage].map(|o| (None, Some(o)));
    for shown in places.into_iter().chain(overs) {
        let mut rt = runtime(|s| match shown {
            (Some(place), _) => scenes::day(s, place),
            (_, Some(Over::Bell)) => scenes::bell(s),
            _ => scenes::limits(s),
        });
        rt.update(|s, tx| crate::window_focus(s, true, tx));
        land(&mut rt);
        for _ in 0..30 {
            assert!(!rt.frame(TICK), "{shown:?}: it drew a frame at rest");
        }
        assert!(!rt.animating(), "{shown:?}");
    }
}

/// Nothing goes on, and the person still sees what came of the last work:
/// one line for each project, whether it is in the garden or put away.
#[test]
fn a_quiet_morning_says_what_came_of_the_last_work() {
    let mut rt = sized((1280., 1200.), scenes::morning);
    assert!(says(&rt, "Nothing waits on you") && says(&rt, "Lately"));
    assert!(!says(
        &rt,
        "Nothing is running either. Ask Nova for something."
    ));
    let lately = |rt: &Runtime<State>| -> Vec<String> {
        let rows = rt.elements().into_iter().filter(|e| !e.exiting);
        let keys = rows.filter_map(|e| e.key);
        keys.filter_map(|k| k.strip_prefix("mc-lately-").map(str::to_string))
            .collect()
    };
    let all = lately(&rt);
    assert!((3..=6).contains(&all.len()), "{all:?}");
    let projects: Vec<Option<String>> = all
        .iter()
        .map(|thread| {
            let place = rt.state.mission.store.locate(thread);
            place.map(|(_, project)| project.project_id.clone())
        })
        .collect();
    let here: Vec<_> = projects.iter().flatten().collect();
    let mut once = here.clone();
    once.dedup();
    assert_eq!(here, once, "a project is said once");

    // One that was put away opens as history does, over the garden.
    let past = all[projects.iter().position(Option::is_none).expect("one")].clone();
    press(&mut rt, &format!("mc-lately-{past}"));
    let sheet = rt.state.mission.sheet.as_ref().expect("its sheet");
    assert_eq!(sheet.thread.as_deref(), Some(past.as_str()));
    assert!(sheet.past.is_some() && rt.state.page == Page::Mission);
    key(&mut rt, Key::Escape);
    assert!(rt.state.mission.sheet.is_none());

    // One in the garden is gone to there.
    let there = all[projects.iter().position(Option::is_some).expect("one")].clone();
    press(&mut rt, &format!("mc-lately-{there}"));
    assert!(focus(&rt).is_some() && rt.state.mission.selected.is_some());
}
