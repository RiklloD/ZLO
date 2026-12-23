//! Ways to a thing that is not a press on it: the sections, the keyboard's
//! walk, the command menu.

use rune::Key;
use zlo_client::mission::MapTaskState;

use super::super::{
    command_entries, dense, fixtures, nova_fixtures, open_from_command, show_section, words,
};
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

/// Back at a profile after days, the person reads where it stands, and gives
/// it what could come next without thinking up the words.
#[test]
fn a_planet_says_where_it_stands_and_takes_the_next_step_from_there() {
    let mut rt = runtime(nova_fixtures::stands);
    land(&mut rt);
    let text = |rt: &Runtime<State>, key: &str| {
        let all = rt.elements();
        let one = all.iter().find(|e| e.key.as_deref() == Some(key));
        one.and_then(|e| e.text.clone()).unwrap_or_default()
    };
    assert!(text(&rt, "mc-intro-about").starts_with("Chapter 3 is drafted"));
    assert_eq!(text(&rt, "mc-intro-under"), "Written 25 min ago.");
    let step = "Draw the three figures of the method chapter";
    rt.click(&format!("mc-next-thesis-{step}"));
    let bar = &rt.state.mission.bar;
    assert!(bar.input.focused, "it can be said better first");
    assert_eq!(bar.input.text, step);
    let to = crate::mission::bar::address(&rt.state);
    assert!(matches!(to, crate::mission::bar::Address::Profile { id, .. } if id == "thesis"));
    // Put aside, a word on the line is not lost to another press.
    rt.update(|s, _| crate::mission::bar::rest(s));
    land(&mut rt);
    rt.click("mc-next-thesis-Ask the supervisor for a date in February");
    let line = &rt.state.mission.bar.input.text;
    assert_eq!(line.lines().count(), 2, "{line}");

    // Passing over a quiet planet says the same in a line.
    let rt = runtime(nova_fixtures::stands_point);
    let said = crate::mission::rest::words(&rt.state);
    assert!(
        said.starts_with("Homelab: Backups run every night"),
        "{said}"
    );
}

/// With several things side by side, a quiet moment offers one next step in
/// each: a press writes it, addressed there, and what is not wanted goes for
/// good.
#[test]
fn a_quiet_garden_offers_what_could_come_next_across_profiles() {
    let mut rt = runtime(nova_fixtures::could_come);
    land(&mut rt);
    let offered = |rt: &Runtime<State>| -> Vec<String> {
        let all = rt.elements();
        let keys = all.iter().filter_map(|e| e.key.as_deref());
        let steps = keys.filter_map(|key| key.strip_prefix("mc-next-"));
        let steps = steps.filter(|key| !key.starts_with("not-"));
        steps.map(str::to_string).collect()
    };
    let club = "club-Write to the three speakers for the open evening";
    let thesis = "thesis-Draw the three figures of the method chapter";
    let mut all = offered(&rt);
    all.sort();
    assert_eq!(all, [club, thesis], "one each, where there is one");

    rt.click(&format!("mc-next-not-{thesis}"));
    land(&mut rt);
    let next = "thesis-Prepare the questions for the January interviews";
    assert!(offered(&rt).contains(&next.to_string()));
    assert!(!offered(&rt).contains(&thesis.to_string()));

    rt.click(&format!("mc-next-{club}"));
    let to = crate::mission::bar::address(&rt.state);
    assert!(matches!(to, crate::mission::bar::Address::Profile { id, .. } if id == "club"));
    let line = &rt.state.mission.bar.input.text;
    assert_eq!(line, "Write to the three speakers for the open evening");
}

/// Up close a profile says what it is for and where it works, and its
/// settings are one press away.
#[test]
fn a_planet_introduces_itself_and_its_settings_are_a_press_away() {
    let said = |rt: &Runtime<State>, key: &str| {
        let all = rt.elements();
        let one = all.iter().find(|e| e.key.as_deref() == Some(key));
        one.and_then(|e| e.text.clone()).unwrap_or_default()
    };
    let mut rt = runtime(|s| {
        let mut map = fixtures::day();
        map.attention.clear();
        let mut quiet = fixtures::profile("tax", "Tax", 0, Vec::new());
        quiet.about = Some("Swiss taxes: how much, by when".into());
        quiet.folder = Some("/srv/a/rather/long/way/down/to/the/shelf/Tax 2026".into());
        quiet.last_activity_at = None;
        map.profiles.push(quiet);
        fixtures::scene(s, map);
        crate::mission::focus_profile(s, "tax");
        s.mission.rig.still();
    });
    assert_eq!(
        said(&rt, "mc-intro-about"),
        "Swiss taxes: how much, by when"
    );
    assert_eq!(
        said(&rt, "mc-intro-under"),
        "Works in the folder Tax 2026. Nothing was asked of it yet."
    );
    assert!(!shown(&rt, "mc-nova-history"), "there is none yet");
    let garden = rect(&rt, "mc-core-tax");
    let intro = rect(&rt, "mc-intro");
    assert!(
        garden[1] + garden[3] < intro[1],
        "it stands under the planet"
    );

    rt.click("mc-nova-settings");
    assert_eq!(rt.state.page, crate::state::Page::Profiles);

    // The folder every profile without one gets is no place to name.
    let mut rt = runtime(fixtures::focused);
    rt.update(|s, _| {
        let profile = &mut s.mission.store.map.profiles[0];
        profile.folder = Some("/home/me/.zlo/profiles/zlo".into());
        s.mission.store.map.attention.clear();
    });
    land(&mut rt);
    assert!(!said(&rt, "mc-intro-under").contains("Works in"));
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
fn the_garden_is_walked_and_entered_with_the_keyboard_without_a_list() {
    let mut rt = runtime(calm);
    key(&mut rt, Key::Down);
    key(&mut rt, Key::Down);
    let cursor = |rt: &Runtime<State>| rt.state.mission.cursor.clone();
    assert_eq!(cursor(&rt), Some(NodeId::Profile("mobile".into())));
    key(&mut rt, Key::Enter);
    assert_eq!(focus(&rt), Some("mobile"));
    // Its projects and tasks are stops now.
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
fn what_is_pointed_at_and_leaves_the_map_is_pointed_at_no_longer() {
    let mut rt = runtime(fixtures::focused);
    rt.update(|s, _| s.mission.hover = Some(NodeId::Profile("club".into())));
    remap(&mut rt, |map| {
        map.profiles.retain(|p| p.profile_id != "club")
    });
    assert_eq!(rt.state.mission.hover, None);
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
    // What matters most is first, and each says how it stands.
    let of = |id: &str| entries.iter().position(|(entry, ..)| entry == id);
    assert!(entries[0].2.starts_with("Waits on you"), "{:?}", entries[0]);
    assert!(of("thesis-ch3") < of("club-sponsors"));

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
        .find(|(entry, ..)| entry.starts_with("mc-dial:") && entry.ends_with(":zlo"))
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
