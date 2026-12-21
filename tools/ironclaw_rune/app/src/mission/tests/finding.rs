//! Ways to a thing that is not a press on it: the sections, the sidebar's
//! tree, the command menu.

use rune::Key;
use zlo_client::mission::MapTaskState;

use super::super::{command_entries, dense, fixtures, open_from_command, show_section, words};
use super::*;

fn hidden(rt: &Runtime<State>, id: &str) -> bool {
    !shown(rt, &format!("mc-core-{id}"))
}

/// The ids of the planets of `section` in the crowded garden.
fn members(rt: &Runtime<State>, section: &str) -> Vec<String> {
    let profiles = &rt.state.mission.store.map.profiles;
    let of = |p: &&zlo_client::mission::MapProfile| p.section.as_deref() == Some(section);
    profiles
        .iter()
        .filter(of)
        .map(|p| p.profile_id.clone())
        .collect()
}

#[test]
fn a_section_narrows_a_crowded_garden_and_a_small_one_has_none() {
    let mut rt = runtime(fixtures::crowded);
    let study = members(&rt, "Study");
    let all = rt.state.mission.sky.planets.len();
    rt.click("mc-section-Study");
    land(&mut rt);
    let left = |rt: &Runtime<State>| {
        let planets = &rt.state.mission.sky.planets;
        planets
            .iter()
            .filter(|p| !hidden(rt, &p.profile_id))
            .count()
    };
    assert_eq!(left(&rt), study.len());
    assert!(study.iter().all(|id| !hidden(&rt, id)));
    // The hand and the arrows only go to what is in view.
    let front = rt.state.mission.rig.front().expect("one in front");
    assert!(study.iter().any(|id| id == front));
    for _ in 0..study.len() {
        key(&mut rt, Key::Right);
        let Some(NodeId::Profile(at)) = rt.state.mission.cursor.clone() else {
            panic!("the arrows went nowhere");
        };
        assert!(study.contains(&at), "{at} is not in view");
    }
    rt.click("mc-section-All");
    land(&mut rt);
    assert_eq!(left(&rt), all);
    let rt = runtime(calm);
    assert!(!shown(&rt, "mc-section-All"));
}

#[test]
fn the_arrows_go_on_when_the_cursors_planet_left_or_is_out_of_the_section() {
    let mut rt = runtime(fixtures::crowded);
    let (work, study) = (members(&rt, "Work"), members(&rt, "Study"));
    let cursor = |rt: &Runtime<State>| match rt.state.mission.cursor.clone() {
        Some(NodeId::Profile(id)) => id,
        other => panic!("the arrows went nowhere: {other:?}"),
    };
    let at = work[0].clone();
    rt.update(move |s, _| {
        s.mission.cursor = Some(NodeId::Profile(at));
        show_section(s, Some("Study".into()));
    });
    land(&mut rt);
    key(&mut rt, Key::Right);
    let now = cursor(&rt);
    assert!(study.contains(&now));
    let gone = now.clone();
    remap(&mut rt, move |map| {
        map.profiles.retain(|p| p.profile_id != gone)
    });
    key(&mut rt, Key::Right);
    assert_ne!(cursor(&rt), now);
}

#[test]
fn going_to_a_planet_outside_the_section_opens_the_garden_again() {
    // `Space`, a number, Nova and the command menu may all take the person
    // to a planet the section hides: it must be there when they arrive.
    let mut rt = runtime(fixtures::crowded);
    let work = members(&rt, "Work");
    rt.update(|s, _| show_section(s, Some("Study".into())));
    land(&mut rt);
    let (id, key) = (work[0].clone(), format!("mc-core-{}", work[0]));
    rt.update(move |s, tx| {
        tx.animated();
        super::super::focus_profile(s, &id);
    });
    land(&mut rt);
    assert!(shown(&rt, &key), "the camera stands before nothing");
    assert_eq!(rt.state.mission.section, None);
    // One that is in it leaves the section alone.
    let study = members(&rt, "Study")[0].clone();
    rt.update(move |s, _| {
        show_section(s, Some("Study".into()));
        super::super::focus_profile(s, &study);
    });
    assert_eq!(rt.state.mission.section.as_deref(), Some("Study"));
}

#[test]
fn the_sidebars_tree_is_walked_and_entered_with_the_keyboard() {
    let mut rt = runtime(|s| {
        calm(s);
        s.workspace.sidebar.set_open(true);
    });
    key(&mut rt, Key::Down);
    key(&mut rt, Key::Down);
    let cursor = |rt: &Runtime<State>| rt.state.mission.cursor.clone();
    assert_eq!(cursor(&rt), Some(NodeId::Profile("mobile".into())));
    key(&mut rt, Key::Enter);
    assert_eq!(focus(&rt), Some("mobile"));
    // Its projects and tasks are rows now.
    key(&mut rt, Key::Tab);
    assert_eq!(cursor(&rt), Some(project("mob-rel")));
    key(&mut rt, Key::Tab);
    let at = cursor(&rt).expect("a task");
    assert!(matches!(at, NodeId::Task(_)));
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.mission.selected, Some(at));
    key(&mut rt, Key::Escape);
    key(&mut rt, Key::Up);
    key(&mut rt, Key::Up);
    assert_eq!(cursor(&rt), Some(NodeId::Profile("mobile".into())));
}

#[test]
fn the_sidebar_shows_the_row_the_cursor_goes_to_however_long_it_is() {
    let mut rt = runtime(|s| {
        dense::focused(s);
        s.workspace.sidebar.set_open(true);
    });
    key(&mut rt, Key::Up);
    land(&mut rt);
    let cursor = rt.state.mission.cursor.as_ref().expect("a cursor").key();
    let [_, top, _, height] = rect(&rt, "mc-index");
    let [_, y, _, h] = rect(&rt, &format!("mc-ix-{cursor}"));
    assert!(
        y >= top && y + h <= top + height,
        "{cursor} is off the page"
    );
}

#[test]
fn a_row_and_its_body_answer_to_the_same_hover() {
    let mut rt = runtime(|s| {
        fixtures::focused(s);
        s.workspace.sidebar.set_open(true);
    });
    let row = "mc-ix-mc-t-zlo-layout";
    let lit = |rt: &Runtime<State>| {
        let all = rt.elements();
        let e = all.iter().find(|e| e.key.as_deref() == Some(row));
        e.expect("the row").fill.a
    };
    let rest = lit(&rt);
    rt.update(|s, _| s.mission.hover = Some(task("zlo-layout")));
    land(&mut rt);
    assert!(lit(&rt) > rest, "the row of the body under the pointer");
    let at = middle(&rt, "mc-ix-mc-core-club");
    rt.pointer_move(at.0, at.1);
    rt.frame(TICK);
    assert_eq!(rt.state.mission.hover, Some(NodeId::Profile("club".into())));
}

#[test]
fn the_command_menu_lists_every_project_and_opens_what_is_picked() {
    let mut rt = runtime(calm);
    let entries = command_entries(&rt.state);
    let lists = |id: &str| entries.iter().any(|(entry, ..)| entry == id);
    for profile in &rt.state.mission.store.map.profiles {
        for project in &profile.projects {
            assert!(
                lists(&project.lead_thread_id),
                "{} is missing",
                project.title
            );
        }
    }
    rt.update(|s, tx| open_from_command(s, "club-sponsors", tx));
    assert_eq!(focus(&rt), Some("club"));
    assert_eq!(rt.state.mission.selected, Some(project("club-sponsors")));

    // A settled thread the search found opens alone, in its sheet.
    rt.update(|s, tx| {
        s.mission.found.rows = fixtures::ledger_rows("zlo");
        open_from_command(s, "zlo-settled-1", tx);
    });
    let m = &rt.state.mission;
    let open = m.sheet.as_ref().and_then(|x| x.thread.as_deref());
    assert_eq!((open, m.selected.as_ref()), (Some("zlo-settled-1"), None));
}

#[test]
fn a_planets_glaze_is_picked_in_the_command_menu_and_kept() {
    let mut rt = runtime(calm);
    let wears = |s: &State, id: &str| s.mission.sky.planet(id).map(|p| p.dial);
    let club = wears(&rt.state, "club");
    let (entry, ..) = command_entries(&rt.state)
        .into_iter()
        .find(|(_, title, _)| title == "Another planet for ZLO")
        .expect("one entry a planet");
    let before = wears(&rt.state, "zlo");
    rt.update(move |s, tx| open_from_command(s, &entry, tx));
    let picked = wears(&rt.state, "zlo");
    assert_ne!(picked, before);
    remap(&mut rt, |map| map.profiles.reverse());
    assert_eq!(wears(&rt.state, "zlo"), picked, "it holds across maps");
    assert_eq!(wears(&rt.state, "club"), club, "and nobody else's changed");
}

#[test]
fn a_result_written_as_markdown_is_said_in_plain_words() {
    let rt = runtime(dense::focused);
    let m = &rt.state.mission;
    let found = m.store.task("d-f1").expect("the flats task");
    assert_eq!(found.state, MapTaskState::NewResult);
    let line = words::task_line(&m.store.map, found, m.now_ms()).expect("what it found");
    assert!(line.contains("The Zurich flat search"), "{line}");
    assert!(!line.contains(['\n', '|', '#', '*']), "{line}");
}
