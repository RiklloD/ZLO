//! What the computer says while ZLO is in the back: the question itself with
//! its answers, a result in its own words, and nothing the person can see.

use ironclaw_host_api::agent_plan::QuestionValue;
use rune::Tx;
use zlo_client::mission::{MapProjectState, MissionPresenceMode};

use super::super::live::{Request, take};
use super::super::{fixtures, herald};
use super::*;
use crate::alerts::Post;
use crate::state::Page;

/// The day on this computer, already heard once, with the window in the back.
fn away() -> Runtime<State> {
    let mut rt = runtime(calm);
    rt.update(|s, _| {
        s.workspace.window_active = false;
        take(s, None, "Mac", true, quiet());
    });
    rt
}

fn quiet() -> MissionMap {
    let mut map = fixtures::day();
    map.attention.clear();
    map
}

/// The computer's next map: the calm day, changed.
fn next(rt: &mut Runtime<State>, change: impl FnOnce(&mut MissionMap) + 'static) {
    rt.update(|s, tx| {
        tx.animated();
        let mut map = quiet();
        change(&mut map);
        take(s, None, "Mac", true, map);
    });
    rt.frame(TICK);
}

/// The Tech Club's question, as a gateway that can take its answer lists it.
fn undated() -> AttentionItem {
    let mut item = fixtures::day()
        .attention
        .into_iter()
        .find(|a| a.profile_id == "club")
        .expect("the day has it");
    item.run_id = Some("run-event".into());
    item
}

/// `id` finished, with `line` as what came of it.
fn done(map: &mut MissionMap, id: &str, line: Option<&str>) {
    let mut projects = map.profiles.iter_mut().flat_map(|p| p.projects.iter_mut());
    let project = projects
        .find(|p| p.project_id == id)
        .expect("a project of the day");
    project.state = MapProjectState::CompleteUnread;
    project.last_ended_at = Some(fixtures::NOW);
    project.outcome = line.map(str::to_string);
}

fn posted(rt: &Runtime<State>) -> &[Post] {
    &rt.state.mission.herald.posted
}

/// Let what waits for its line have waited long enough.
fn long_after(rt: &mut Runtime<State>) {
    rt.update(|s, _| herald::hurry(s));
    rt.frame(TICK);
}

#[test]
fn a_question_is_answered_from_the_notification_and_the_window_stays() {
    let mut rt = away();
    assert!(posted(&rt).is_empty(), "what was there before is no news");
    next(&mut rt, |map| map.attention = vec![undated()]);
    let [post] = posted(&rt) else {
        panic!("one notification: {:?}", posted(&rt));
    };
    let item = undated();
    assert_eq!(post.title, "Tech Club asks");
    assert!(post.body.starts_with(&item.question), "{}", post.body);
    let labels: Vec<&str> = post.buttons.iter().map(|b| b.label.as_str()).collect();
    let choices: Vec<&str> = item.choices.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(labels, choices);

    let (tag, button) = (post.tag.clone(), post.buttons[1].id.clone());
    rt.update(move |s, tx| {
        crate::workspace::alert_pressed(s, &tag, &button, tx);
    });
    let answer = sent(&rt).iter().find_map(|r| match r {
        Request::AnswerQuestion { run_id, value, .. } => Some((run_id.clone(), value.clone())),
        _ => None,
    });
    let label = item.choices[1].label.clone();
    let expected = ("run-event".into(), QuestionValue::Choices(vec![label]));
    assert_eq!(answer, Some(expected));
    assert!(rt.state.mission.sheet.is_none() && focus(&rt).is_none());
    assert_eq!(posted(&rt).len(), 1, "the same map again says nothing");
}

#[test]
fn what_is_let_happen_is_read_in_full_first() {
    let mut rt = away();
    next(&mut rt, |map| {
        let mut long = undated();
        long.source_ref = "long".into();
        long.choices[0].label = "Keep the event hidden until the venue confirms".into();
        map.attention = vec![approval("a-1"), long];
    });
    let [ok, long] = posted(&rt) else {
        panic!("two notifications: {:?}", posted(&rt));
    };
    assert_eq!(ok.title, "ZLO Mobile needs your OK");
    assert!(ok.body.contains("git push --force"), "{}", ok.body);
    assert!(ok.buttons.is_empty(), "an approval is given in the app");
    assert!(
        long.buttons.is_empty(),
        "an answer that would be cut is not offered"
    );
}

/// The report is ready, and ZLO in the back: one press on the notification
/// opens the report. ZLO comes forward only with what it shows itself.
#[test]
fn a_document_opens_from_the_notification_of_its_result() {
    let press = |name: Option<&'static str>, label: &str, forward: bool| {
        let mut rt = away();
        next(&mut rt, move |map| {
            done(map, "club-sponsors", Some("The list has twelve names."));
            let mut projects = map.profiles.iter_mut().flat_map(|p| &mut p.projects);
            let project = projects.find(|p| p.project_id == "club-sponsors");
            let project = project.expect("on the map");
            project.made = name.map(fixtures::file).into_iter().collect();
            project.changed = Some(zlo_client::mission::CodeChange {
                files: 3,
                added: 24,
                removed: 7,
                mixed: false,
                undone: false,
            });
        });
        let [post] = posted(&rt) else {
            panic!("one notification: {:?}", posted(&rt));
        };
        let [open] = post.buttons.as_slice() else {
            panic!("one button: {:?}", post.buttons);
        };
        assert_eq!(open.label, label);
        let (tag, button) = (post.tag.clone(), open.id.clone());
        rt.update(move |s, tx| {
            // Whichever page was left open.
            s.page = Page::Chat;
            let comes = crate::workspace::alert_pressed(s, &tag, &button, tx);
            assert_eq!(comes, forward);
            assert_eq!(s.page == Page::Mission, forward);
        });
        rt
    };
    let rt = press(Some("Sponsors.png"), "Open Sponsors.png", true);
    assert!(crate::chat::viewer::holds(
        &rt.state,
        "/home/sam/Documents/Sponsors.png"
    ));
    let rt = press(Some("Sponsors.csv"), "Open Sponsors.csv", true);
    assert!(rt.state.mission.reading.is_some());
    let rt = press(None, "See what changed", true);
    assert!(rt.state.mission.reading.is_some());

    let rt = press(Some("Sponsors.xlsx"), "Open Sponsors.xlsx", false);
    let asked = rt.state.mission.desk.asked.last();
    let file = "open /home/sam/Documents/Sponsors.xlsx".to_string();
    assert_eq!(asked, Some(&("club-sponsors".to_string(), file)));
    assert!(rt.state.mission.sheet.is_none() && focus(&rt).is_none());
}

#[test]
fn a_result_is_told_in_its_own_words_once_they_are_written() {
    let mut rt = away();
    // Its last run left a line behind. That one is not this run's.
    next(&mut rt, |map| {
        done(map, "club-sponsors", Some("Eight drafts were ready."));
        map.profiles[2].projects[1].state = MapProjectState::Open;
    });
    next(&mut rt, |map| {
        done(map, "club-sponsors", Some("Eight drafts were ready."))
    });
    assert!(
        posted(&rt).is_empty(),
        "the old line is not told as the new one"
    );
    next(&mut rt, |map| {
        done(
            map,
            "club-sponsors",
            Some("All **twelve** emails are drafted."),
        );
    });
    let [post] = posted(&rt) else {
        panic!("one notification: {:?}", posted(&rt));
    };
    assert_eq!(post.title, "Tech Club finished Sponsor outreach");
    assert_eq!(post.body, "All twelve emails are drafted.");
    long_after(&mut rt);
    assert_eq!(posted(&rt).len(), 1, "told once");

    // One whose line never comes is told all the same.
    let mut rt = away();
    next(&mut rt, |map| done(map, "club-sponsors", None));
    assert!(posted(&rt).is_empty());
    long_after(&mut rt);
    let [post] = posted(&rt) else {
        panic!("one notification: {:?}", posted(&rt));
    };
    assert_eq!(post.body, "Sponsor outreach");
}

#[test]
fn pressing_it_goes_to_that_thing_in_the_garden() {
    let mut rt = away();
    next(&mut rt, |map| map.attention = vec![undated()]);
    let tag = posted(&rt)[0].tag.clone();
    rt.update(move |s, tx| {
        s.page = Page::Settings;
        crate::workspace::alert_clicked(s, &tag, tx);
    });
    assert_eq!(rt.state.page, Page::Mission);
    assert_eq!(focus(&rt), Some("club"));
    assert_eq!(
        rt.state.mission.walked.as_deref(),
        Some(undated().source_ref.as_str()),
        "Enter takes its answer now"
    );
}

#[test]
fn many_at_once_are_one_and_open_the_walk() {
    let mut rt = away();
    next(&mut rt, |map| {
        map.attention = vec![undated(), approval("a-1")];
        done(map, "club-sponsors", Some("All twelve emails are drafted."));
        done(
            map,
            "zlo-map",
            Some("The map draws at 120 frames a second."),
        );
    });
    let [post] = posted(&rt) else {
        panic!("one notification: {:?}", posted(&rt));
    };
    assert_eq!(post.title, "Two things wait on you, and two came in");
    assert_eq!(post.body, "Tech Club, ZLO Mobile and ZLO");
    let tag = post.tag.clone();
    rt.update(move |s, tx| crate::workspace::alert_clicked(s, &tag, tx));
    assert!(super::super::round::going(&rt.state), "the walk has begun");
}

#[test]
fn nothing_is_said_in_front_of_the_garden_or_when_asked_to_be_quiet() {
    for (active, mode) in [
        (true, MissionPresenceMode::Here),
        (false, MissionPresenceMode::Quiet),
    ] {
        let mut rt = away();
        rt.update(move |s, _| {
            s.workspace.window_active = active;
            s.prefs.mission_presence = mode;
        });
        next(&mut rt, |map| map.attention = vec![undated()]);
        assert!(posted(&rt).is_empty(), "{active} {mode:?}");
    }
}

#[test]
fn what_came_in_as_the_person_turned_away_is_told() {
    let leave = |rt: &mut Runtime<State>| {
        rt.update(|s, tx| crate::workspace::window_focus(s, false, tx));
        rt.frame(TICK);
    };
    let mut rt = away();
    rt.state.workspace.window_active = true;
    next(&mut rt, |map| map.attention = vec![undated()]);
    assert!(posted(&rt).is_empty(), "it is in front of them");
    leave(&mut rt);
    assert_eq!(posted(&rt).len(), 1);
    // Once is enough.
    rt.state.workspace.window_active = true;
    leave(&mut rt);
    assert_eq!(posted(&rt).len(), 1);

    // What they answered before they went is over.
    let mut rt = away();
    rt.state.workspace.window_active = true;
    next(&mut rt, |map| map.attention = vec![undated()]);
    rt.update(|s, _| {
        let asked = undated().source_ref;
        s.mission.store.drop_attention(&asked);
    });
    leave(&mut rt);
    assert!(posted(&rt).is_empty());
}

#[test]
fn an_answer_that_did_not_get_through_is_said_where_the_person_is() {
    let mut rt = away();
    rt.update(|s, _| {
        let words = "Your answer didn't get through. The computer is asleep.";
        super::super::refused(s, words.into(), None, &mut Tx::default());
    });
    let [post] = posted(&rt) else {
        panic!("one notification: {:?}", posted(&rt));
    };
    assert_eq!(post.title, "Your answer didn't get through.");
    assert_eq!(post.body, "The computer is asleep.");
}

#[test]
fn nova_answers_by_name_and_pressing_it_opens_the_talk() {
    let mut rt = away();
    rt.update(|s, _| {
        s.mission.store.map.nova_thread_id = Some("nova".into());
        assert!(!herald::nova_answered(s, "zlo-map", false, None));
        let said = Some("Two profiles are **done**.\n\n| a | b |\n|---|---|");
        assert!(herald::nova_answered(s, "nova", false, said));
    });
    let post = posted(&rt)[0].clone();
    assert_eq!(post.title, "Nova answered");
    assert_eq!(post.body, "Two profiles are done.");
    rt.update(move |s, tx| crate::workspace::alert_clicked(s, &post.tag, tx));
    rt.frame(TICK);
    assert!(super::super::talk::showing(&rt.state));
}

/// The day before, once, and at an hour people are up.
#[test]
fn tomorrow_is_told_once_to_a_person_who_is_elsewhere() {
    use super::super::desk::{Place, scenes};
    let mut rt = away();
    let remind = |rt: &mut Runtime<State>| {
        rt.update(|s, _| herald::remind(s));
        rt.frame(TICK);
    };
    remind(&mut rt);
    assert!(posted(&rt).is_empty(), "nothing is ahead");
    rt.update(|s, _| scenes::ahead(s));
    rt.update(|s, _| s.prefs.mission_presence = MissionPresenceMode::Quiet);
    remind(&mut rt);
    assert!(posted(&rt).is_empty(), "it is to stay quiet");
    rt.update(|s, _| s.prefs.mission_presence = MissionPresenceMode::default());
    remind(&mut rt);
    remind(&mut rt);
    let [post] = posted(&rt) else {
        panic!("one notification: {:?}", posted(&rt));
    };
    assert_eq!(post.title, "Tomorrow: Sponsors' evening, 18:30");
    assert_eq!(post.body, "Tech Club");
    let tag = post.tag.clone();
    rt.update(|s, tx| herald::pressed(s, &tag, tx));
    assert_eq!(Place::of(&rt.state), Place::Routines);
}
