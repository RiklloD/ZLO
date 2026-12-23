//! What comes in: hints that land in place, Nova's hand on the screen, and
//! the maps of linked computers.

use zlo_client::mission::{
    MapEnvironment, MapProjectState, MapTaskState, MissionHintEvent, MissionHintKind,
    MissionLiveVerb, MissionPlace, MissionPresentAction, MissionPresentDirective,
};

use super::super::live::{Request, on_hint, present, settled, take};
use super::super::{apply_hint, fixtures, open_project, open_thread};
use super::*;
use crate::state::{Conn, Page};
use zlo_client::ClientError;

#[test]
fn what_an_agent_does_lands_without_a_read_and_a_new_task_keeps_the_place() {
    let mut rt = runtime(fixtures::focused);
    let hint = MissionHintEvent {
        revision: 2,
        kind: MissionHintKind::Activity,
        thread_ids: vec!["zlo-layout".into()],
        live_verb: Some(MissionLiveVerb {
            thread_id: "zlo-layout".into(),
            verb: "Editing layout.rs".into(),
            activity_seq: 9,
        }),
        present: None,
    };
    rt.update(move |s, _| assert!(!apply_hint(s, &hint), "no read is needed"));
    let doing = rt.state.mission.store.task("zlo-layout");
    let verb = doing.and_then(|t| t.live_verb.as_deref());
    assert_eq!(verb, Some("Editing layout.rs"));

    remap(&mut rt, |map| {
        let new = fixtures::task("zlo-hit", "Hit testing", MapTaskState::Queued);
        map.profiles[0].projects[1].tasks.push(new);
    });
    assert!(shown(&rt, "mc-t-zlo-hit"));
    assert_eq!(focus(&rt), Some("zlo"), "the person stays where they are");
}

/// Told to go on, a project can be off the map until its next turn starts.
/// The camera used to leave it for good, with its sheet still open.
#[test]
fn the_camera_stays_with_the_open_project_through_a_gap() {
    let mut rt = runtime(fixtures::focused);
    let first = &rt.state.mission.store.map.profiles[0].projects[0];
    let first = project(&first.project_id);
    rt.update(move |s, tx| super::super::open_node(s, &first, tx));
    land(&mut rt);
    let at = |rt: &Runtime<State>| rt.state.mission.selected.clone();
    let open = at(&rt).expect("open");
    let gone = std::rc::Rc::new(std::cell::RefCell::new(None));
    let kept = gone.clone();
    remap(&mut rt, move |map| {
        *kept.borrow_mut() = Some(map.profiles[0].projects.clone());
        map.profiles[0].projects.clear();
    });
    assert_eq!(at(&rt), None);
    assert!(shown(&rt, "mc-sheet"), "the person still reads it");
    remap(&mut rt, move |map| {
        map.profiles[0].projects = gone.borrow_mut().take().expect("kept");
    });
    assert_eq!(at(&rt), Some(open));

    // Closed, or the camera at another planet: nothing pulls it back.
    key(&mut rt, Key::Escape);
    remap(&mut rt, |_| {});
    assert_eq!(at(&rt), None);
}

#[test]
fn nova_can_fly_the_camera_and_open_a_sheet() {
    let mut rt = runtime(calm);
    let mut show = |action, profile: Option<&str>, thread: Option<&str>| {
        let to = MissionPresentDirective {
            action,
            profile_id: profile.map(str::to_string),
            thread_id: thread.map(str::to_string),
            attention_ref: None,
            nova_suggestion: None,
            pending_start: None,
            message: None,
            place: None,
            file: None,
        };
        rt.update(move |s, tx| present(s, &to, tx));
        rt.frame(TICK);
        let m = &rt.state.mission;
        let sheet = m.sheet.as_ref().and_then(|x| x.thread.clone());
        (m.focus.clone().unwrap_or_default(), m.cursor.clone(), sheet)
    };
    let (at, ..) = show(MissionPresentAction::FlyToProfile, Some("research"), None);
    assert_eq!(at, "research");
    let (at, cursor, _) = show(
        MissionPresentAction::FlyToProject,
        None,
        Some("club-drafts"),
    );
    assert_eq!(
        (at.as_str(), cursor),
        ("club", Some(project("club-sponsors")))
    );
    let (.., sheet) = show(MissionPresentAction::OpenSheet, None, Some("thesis-ch3"));
    assert_eq!(sheet.as_deref(), Some("thesis-ch3"));
    // What a newer gateway asks for and this app does not know does nothing.
    let (at, _, sheet) = show(MissionPresentAction::Unknown, Some("club"), None);
    assert_eq!(
        (at.as_str(), sheet.as_deref()),
        ("thesis", Some("thesis-ch3"))
    );
    // A profile that is not here takes the person nowhere.
    let (at, ..) = show(MissionPresentAction::FlyToProfile, Some("gone"), None);
    assert_eq!(at, "thesis");
    // Work that was put away is read over the history it is in.
    let past = Some("zlo-settled-1");
    let (.., sheet) = show(MissionPresentAction::OpenHistory, Some("zlo"), past);
    assert_eq!(sheet.as_deref(), past);
    let (.., sheet) = show(MissionPresentAction::OpenHistory, None, None);
    assert_eq!(sheet, None);
    let ledger = rt
        .state
        .mission
        .ledger
        .as_ref()
        .expect("everybody's history");
    assert_eq!(ledger.profile_id, None);
}

#[test]
fn nova_can_set_the_person_out_on_the_walk_through_the_news() {
    let mut rt = runtime(calm);
    let walk = |rt: &mut Runtime<State>| {
        let to: MissionPresentDirective =
            serde_json::from_value(serde_json::json!({"action": "catch_up"})).expect("one");
        rt.update(move |s, tx| present(s, &to, tx));
        land(rt);
    };
    walk(&mut rt);
    let first = super::super::round::place(&rt.state);
    assert_eq!(first.map(|(at, _)| at), Some(0));
    rt.update(|s, tx| {
        super::super::round::next(s, tx);
    });
    let on = super::super::round::place(&rt.state);
    assert_ne!(on, first);
    // Asked again on the way, nothing starts over.
    walk(&mut rt);
    assert_eq!(super::super::round::place(&rt.state), on);
}

#[test]
fn nova_can_bring_the_left_column_out_on_a_place() {
    use super::super::desk::Place;
    let mut rt = runtime(calm);
    assert!(!shown(&rt, "mc-routines"));
    for (place, key) in [
        (MissionPlace::Routines, "mc-routines"),
        (MissionPlace::Computers, "mc-computers"),
        // One this app does not know changes nothing.
        (MissionPlace::Unknown, "mc-computers"),
    ] {
        let to: MissionPresentDirective =
            serde_json::from_value(serde_json::json!({"action": "open_place"})).expect("one");
        let to = MissionPresentDirective {
            place: Some(place),
            file: None,
            ..to
        };
        rt.update(move |s, tx| present(s, &to, tx));
        land(&mut rt);
        assert!(shown(&rt, key), "{place:?}");
    }
    assert_eq!(Place::of(&rt.state), Place::Computers);
}

/// A linked computer with the same ZLO profile, one project of its own, and
/// a profile this one does not have.
pub(super) fn theirs() -> MissionMap {
    let mut map = fixtures::empty();
    map.profiles.truncate(1);
    let run = fixtures::task("box-run", "Run the suite", MapTaskState::Working);
    map.profiles[0].projects.push(fixtures::project(
        "box-bench",
        "Benchmark on Linux",
        MapProjectState::Open,
        vec![run],
    ));
    let own = fixtures::profile("boxonly", "Fedora chores", 1, Vec::new());
    map.profiles.push(own);
    let mut ask = approval("box-gate");
    ask.thread_id = "box-run".into();
    ask.root_thread_id = "box-bench".into();
    ask.profile_id = "zlo".into();
    map.attention = vec![ask];
    map
}

pub(super) fn linked(rt: &mut Runtime<State>, reachable: bool) {
    rt.update(move |s, _| {
        take(s, Some("fedora".into()), "Fedora", reachable, theirs());
    });
    rt.frame(TICK);
}

#[test]
fn a_linked_computers_work_joins_the_same_planet_and_going_away_takes_only_its_own() {
    let mut rt = runtime(calm);
    let ours = {
        let mut map = fixtures::day();
        map.attention.clear();
        map
    };
    rt.update(move |s, _| take(s, None, "Mac", true, ours));
    linked(&mut rt, true);
    let on = |env: &Option<MapEnvironment>| env.as_ref().map(|e| (e.label.clone(), e.reachable));
    let m = &rt.state.mission;
    let ids: Vec<&str> = m
        .sky
        .planets
        .iter()
        .map(|p| p.profile_id.as_str())
        .collect();
    assert_eq!(ids.iter().filter(|id| **id == "zlo").count(), 1);
    assert!(ids.contains(&"boxonly"));
    let theirs = m.store.project("box-bench").expect("merged");
    assert_eq!(on(&theirs.runs_on), Some(("Fedora".into(), true)));
    let own = m.store.project("zlo-start").expect("ours");
    assert!(own.runs_on.is_none(), "this computer's work has no mark");
    assert_eq!(
        m.store.map.attention.len(),
        1,
        "their question is asked here"
    );

    // It goes away: its work stays, marked, and what it asked cannot be
    // answered now. Nothing of ours moves, and no banner says a word.
    let before = m.sky.planet("zlo").map(|p| p.moons.len());
    linked(&mut rt, false);
    let m = &rt.state.mission;
    let theirs = m.store.project("box-bench").expect("kept");
    assert_eq!(on(&theirs.runs_on), Some(("Fedora".into(), false)));
    assert!(m.store.map.attention.is_empty());
    assert_eq!(m.sky.planet("zlo").map(|p| p.moons.len()), before);
    assert!(m.toast.is_none());
}

/// Read while its computer is away: the garden shows it read whatever else
/// changes, no word is said about it, and its gateway hears of it once it
/// answers.
#[test]
fn what_is_read_while_its_computer_is_away_is_told_later() {
    let mut rt = runtime(calm);
    let theirs = || {
        let mut map = theirs();
        map.attention.clear();
        let project = &mut map.profiles[0].projects;
        project.retain(|p| p.project_id == "box-bench");
        project[0].state = MapProjectState::CompleteUnread;
        project[0].tasks.clear();
        map
    };
    rt.update(|s, _| take(s, None, "Mac", true, fixtures::day()));
    rt.update(move |s, _| take(s, Some("fedora".into()), "Fedora", false, theirs()));
    rt.frame(TICK);
    let state = |rt: &Runtime<State>| {
        let project = rt.state.mission.store.project("box-bench");
        project.expect("kept").state
    };
    assert_eq!(state(&rt), MapProjectState::CompleteUnread);
    rt.update(|s, tx| {
        crate::mission::mark_read(s, "box-bench");
        let mark = s.mission.live.sent.pop().expect("asked");
        let away = Err::<(), _>(ClientError::Away("Fedora".into()));
        settled(s, mark, away, tx);
    });
    assert!(rt.state.mission.toast.is_none(), "nothing to do about it");
    // This computer's map is read again: theirs is as the person left it.
    rt.update(|s, _| take(s, None, "Mac", true, fixtures::day()));
    assert_eq!(state(&rt), MapProjectState::CompleteRead);
    assert!(rt.state.mission.live.sent.is_empty());
    // It answers, still thinking it unread.
    rt.update(move |s, _| {
        take(s, Some("fedora".into()), "Fedora", true, theirs());
    });
    assert_eq!(state(&rt), MapProjectState::CompleteRead);
    let sent = &rt.state.mission.live.sent;
    assert!(
        matches!(sent.as_slice(), [Request::MarkRead(m)] if m.thread_id == "box-bench"),
        "{sent:?}"
    );
}

/// A line too long for the room it has wraps instead of running off.
#[test]
fn a_long_refusal_stays_inside_the_garden() {
    let mut rt = runtime(calm);
    rt.update(|s, tx| {
        crate::mission::refused(
            s,
            "That didn't go through. ZLO's engine and this app don't understand each other. \
             One of them needs an update."
                .repeat(2),
            Some(Request::NovaThread),
            tx,
        );
    });
    land(&mut rt);
    let [x, y, w, h] = rect(&rt, "mc-toast-words");
    let [left, right] = crate::mission::stage::edges(&rt.state);
    assert!(x >= left && x + w <= right, "{x} {w} in {left} {right}");
    assert!(h > 30., "more than one line: {h}");
    let again = rect(&rt, "mc-toast-retry");
    assert!(again[0] >= x + w || again[1] >= y + h, "{again:?}");
}

#[test]
fn a_linked_computers_hints_land_and_its_revisions_are_its_own() {
    let mut rt = runtime(calm);
    rt.update(|s, _| take(s, None, "Mac", true, fixtures::day()));
    linked(&mut rt, true);
    let ours = rt.state.mission.store.map.revision;
    let hint = MissionHintEvent {
        revision: 700,
        kind: MissionHintKind::Activity,
        thread_ids: vec!["box-run".into()],
        live_verb: Some(MissionLiveVerb {
            thread_id: "box-run".into(),
            verb: "Running the suite".into(),
            activity_seq: 9,
        }),
        present: None,
    };
    rt.update(move |s, tx| {
        assert!(on_hint(s, &Some("fedora".into()), &hint, tx));
    });
    let store = &rt.state.mission.store;
    let verb = store.task("box-run").and_then(|t| t.live_verb.as_deref());
    assert_eq!(verb, Some("Running the suite"));
    assert_eq!(store.map.revision, ours, "the local count is untouched");
}

#[test]
fn a_thread_on_another_computer_never_opens_on_this_one() {
    // This gateway does not know the thread: asking it would be a 404. The
    // app says so when that computer is not one it can open.
    let mut rt = runtime(calm);
    rt.update(|s, _| take(s, None, "Mac", true, fixtures::day()));
    linked(&mut rt, true);
    rt.update(|s, _| open_thread(s, "box-run"));
    rt.frame(TICK);
    let s = &rt.state;
    assert_eq!(s.page, Page::Mission);
    assert!(s.chat.is_none());
    let said = s.mission.toast.as_ref().map(|t| t.text.as_str());
    assert!(said.is_some_and(|t| t.contains("Fedora")), "{said:?}");
    // One that runs here opens here.
    rt.update(|s, _| open_thread(s, "zlo-build"));
    assert_eq!(rt.state.page, Page::Chat);
}

/// The computer answers, at launch or again after a drop: the home screen
/// stays, and what is open in it. It used to give way to the top thread.
#[test]
fn a_computer_that_answers_leaves_the_garden_on_screen() {
    let answers = |s: &mut State, tx: &mut rune::Tx| {
        let session = serde_json::from_str(r#"{"tenant_id":"t","user_id":"u"}"#).expect("session");
        let list = s.workspace.inbox.list.clone();
        crate::workspace::connected(
            s,
            session,
            list,
            crate::workspace::Landing::Reopen(None),
            tx,
        );
    };
    let mut rt = runtime(|s| {
        crate::workspace::fixtures::fixture_shell(s);
        s.chat = None;
        calm(s);
        s.conn = Conn::Connecting;
    });
    rt.update(answers);
    assert_eq!(rt.state.page, Page::Mission);
    assert!(rt.state.chat.is_none(), "nothing opens by itself");

    rt.update(|s, tx| open_project(s, "thesis-ch3", tx));
    rt.update(answers);
    assert_eq!(rt.state.page, Page::Mission);
    assert!(rt.state.mission.sheet.is_some(), "an open sheet stays");

    rt.update(|s, _| {
        s.chat = None;
        super::super::classic(s);
    });
    assert_eq!(rt.state.page, Page::Chat, "Classic has a thread to show");
    assert!(rt.state.chat.is_some());

    // Another computer: the sheet's thread is not there.
    rt.update(|s, tx| {
        super::super::open(s);
        open_project(s, "thesis-ch3", tx);
        crate::remote::connect::reset_for_switch(s);
    });
    assert!(rt.state.mission.sheet.is_none());
}

/// Ours asked theirs for a benchmark: it stood twice, as our task and as a
/// project of its own over there, and said it ran here.
#[test]
fn work_handed_over_stands_once_under_who_asked_for_it() {
    let mut rt = runtime(calm);
    let ours = {
        let mut map = fixtures::day();
        map.attention.clear();
        let mut task = fixtures::task("box-bench", "Benchmark on Linux", MapTaskState::Working);
        task.runs_on = Some(MapEnvironment {
            environment_id: "fedora".into(),
            label: "Fedora".into(),
            reachable: true,
        });
        let zlo = map.profiles.iter_mut().find(|p| p.profile_id == "zlo");
        let asker = zlo.and_then(|p| p.projects.iter_mut().find(|p| p.project_id == "zlo-start"));
        asker.expect("zlo-start").tasks.push(task);
        map
    };
    rt.update(move |s, _| take(s, None, "Mac", true, ours));
    linked(&mut rt, true);
    let store = &rt.state.mission.store;
    let home = |id: &str| store.locate(id).map(|(_, p)| p.project_id.clone());
    assert_eq!(home("box-bench").as_deref(), Some("zlo-start"));
    assert!(store.project("box-bench").is_none(), "no moon of its own");
    // What it waits for is asked in the asker's name, and answered there.
    let ask = &store.map.attention[0];
    assert_eq!(ask.root_thread_id, "zlo-start");
    assert_eq!(
        store.task("box-bench").map(|t| t.state),
        Some(MapTaskState::NeedsYou)
    );
    let there = super::super::live::runs_on(&rt.state, "box-bench");
    assert_eq!(there.as_deref(), Some("fedora"));
    assert_eq!(super::super::live::runs_on(&rt.state, "zlo-start"), None);

    // Put away, each part of it is told to the computer it is on.
    rt.update(|s, tx| {
        for p in &mut s.mission.store.map.profiles {
            for project in p
                .projects
                .iter_mut()
                .filter(|p| p.project_id == "zlo-start")
            {
                project.state = MapProjectState::CompleteRead;
                project
                    .tasks
                    .iter_mut()
                    .for_each(|t| t.state = MapTaskState::Done);
            }
        }
        s.mission.store.map.attention.clear();
        let gone = super::super::settling::settle_these(s, &["zlo-start".into()], tx);
        assert_eq!(gone, 1);
    });
    let parts: Vec<Vec<String>> = sent(&rt)
        .iter()
        .filter_map(|r| match r {
            Request::Settle(part) => Some(part.thread_ids.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(parts.len(), 2, "{parts:?}");
    assert_eq!(parts[1], ["box-bench"]);
    let there = super::super::live::runs_on(&rt.state, "box-bench");
    assert_eq!(there.as_deref(), Some("fedora"));

    // The asking computer out of reach, the work stands by itself again.
    let mut asker = fixtures::day();
    for p in asker.profiles.iter_mut().flat_map(|p| &mut p.projects) {
        p.tasks.clear();
    }
    let own = fixtures::project("run-1", "Asked by the Mac", MapProjectState::Open, vec![]);
    let mut away = theirs();
    let mut task = fixtures::task("run-1", "Asked by the Mac", MapTaskState::Working);
    task.runs_on = Some(MapEnvironment {
        environment_id: "here".into(),
        label: "Mac".into(),
        reachable: true,
    });
    away.profiles[0].projects[0].tasks.push(task);
    let mut here = asker;
    here.profiles[0].projects.push(own);
    let env = |reachable| MapEnvironment {
        environment_id: "fedora".into(),
        label: "Fedora".into(),
        reachable,
    };
    let stands = |reachable| {
        let map = super::super::model::merge(&here, &[(env(reachable), &away)]);
        let mut all = map.profiles.iter().flat_map(|p| &p.projects);
        all.any(|p| p.project_id == "run-1")
    };
    assert!(!stands(true) && stands(false));
}

/// A laptop asleep since yesterday was "working for 18 h".
#[test]
fn work_on_a_computer_that_is_away_claims_nothing_of_now() {
    use super::super::words;
    let mut rt = runtime(calm);
    rt.update(|s, _| take(s, None, "Mac", true, fixtures::empty()));
    linked(&mut rt, false);
    let m = &rt.state.mission;
    let project = m.store.project("box-bench").expect("kept");
    let sign = super::super::sky::sign_of(&m.store.map, project);
    assert_eq!(sign, super::super::sky::Sign::Still);
    let line = words::project_line(&m.store.map, project, sign, fixtures::NOW);
    assert_eq!(line.as_deref(), Some("Fedora is away"));
    let said = words::project_standing(project, sign, None, fixtures::NOW).said;
    assert!(said.starts_with("Last heard of"), "{said}");
    assert_eq!(words::task_label(&project.tasks[0]), "Away");
    let moon = m.sky.moon("box-bench").map(|(_, moon)| moon.away);
    assert_eq!(moon, Some(true));
}
