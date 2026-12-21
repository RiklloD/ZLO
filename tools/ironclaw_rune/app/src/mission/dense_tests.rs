//! A crowded profile stays readable (`mission-dense`): thirty tasks with
//! sentence-long names and results written as markdown, driven through
//! `rune::Runtime` like `runtime_tests`.

use rune::Runtime;
use zlo_client::mission::MapTaskState;

use super::dense;
use super::labels;
use super::model::NodeId;
use super::near::{LABEL_W, PROJECT_LABEL_W, task_line};
use super::quiet;
use super::runtime_tests::{runtime, settle, shown};
use crate::state::State;

/// The dense profile's names as they are placed now.
fn placed(rt: &Runtime<State>) -> labels::Labels {
    let m = &rt.state.mission;
    let pp = m
        .placed
        .profiles
        .iter()
        .find(|pp| pp.profile_id == "default")
        .expect("the dense profile is placed");
    let profile = &m.store.map.profiles[pp.index];
    labels::layout(&rt.state, pp, profile, m.camera.k())
}

/// The element keyed `key`, in page points.
fn bounds(rt: &Runtime<State>, key: &str) -> [f32; 4] {
    rt.elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("{key} is on the page"))
        .rect
}

fn middle(rt: &Runtime<State>, key: &str) -> (f32, f32) {
    let rect = bounds(rt, key);
    (rect[0] + rect[2] / 2., rect[1] + rect[3] / 2.)
}

#[test]
fn a_crowded_profile_names_what_matters_and_leaves_the_rest_to_the_pointer() {
    let rt = runtime(dense::focused);
    let labels = placed(&rt);
    assert!(
        labels.crowded,
        "twenty tasks are more than can all be named"
    );
    let map = &rt.state.mission.store.map;
    let tasks: Vec<_> = map.profiles[0]
        .projects
        .iter()
        .flat_map(|p| &p.tasks)
        .collect();
    // Work at rest keeps its dot and drops its name; no label is drawn.
    for task in tasks.iter().filter(|t| quiet::voice(t.state) == 0) {
        assert!(labels.quiet.contains(&task.thread_id), "{}", task.title);
        assert!(!shown(&rt, &format!("mc-tl-{}", task.thread_id)));
        assert!(shown(&rt, &NodeId::Task(task.thread_id.clone()).key()));
    }
    // What came back keeps its name wherever there is room for it.
    let named = tasks
        .iter()
        .filter(|t| t.state == MapTaskState::NewResult)
        .filter(|t| shown(&rt, &format!("mc-tl-{}", t.thread_id)))
        .count();
    assert!(named >= 4, "{named} of 7 new results are named");
}

#[test]
fn wide_task_fans_clear_neighbouring_seals_and_captions() {
    let mut rt = runtime(dense::focused);
    for size in [(1440., 900.), (1280., 820.), (960., 680.), (950., 670.)] {
        rt.set_viewport(size, 1.);
        settle(&mut rt);
        let m = &rt.state.mission;
        let pp = m
            .placed
            .profiles
            .iter()
            .find(|p| p.profile_id == "default")
            .expect("placed");
        let elements = rt.elements();
        let centre = |id: NodeId| {
            let key = id.key();
            let [x, y, w, h] = elements
                .iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(&key))
                .expect("visible node")
                .rect;
            (x + w / 2., y + h / 2.)
        };
        let project_titles = &m.store.map.profiles[pp.index].projects;
        let [left, _] = super::stage_edges(&rt.state);
        for task in pp.projects.iter().flat_map(|p| &p.tasks) {
            let (a, b) = centre(NodeId::Task(task.thread_id.clone()));
            for project in &pp.projects {
                let (x, y) = centre(NodeId::Project(project.project_id.clone()));
                let distance = (x - a).hypot(y - b);
                assert!(
                    distance >= 18.,
                    "{} is only {distance} from {} at {size:?}",
                    task.thread_id,
                    project.project_id
                );
            }
            for item in &elements {
                let Some(name) = &item.text else { continue };
                let [x, y, w, h] = item.rect;
                if x >= left
                    && !item.exiting
                    && (name.ends_with(" more") || project_titles.iter().any(|p| p.title == *name))
                {
                    let gap = (a - a.clamp(x, x + w)).hypot(b - b.clamp(y, y + h));
                    assert!(gap >= 8., "{name} covers {} at {size:?}", task.thread_id);
                }
            }
        }
    }
}

#[test]
fn no_name_of_a_crowded_profile_lies_on_another_or_runs_past_its_label() {
    let rt = runtime(dense::focused);
    let titles: Vec<String> = rt.state.mission.store.map.profiles[0]
        .projects
        .iter()
        .flat_map(|p| {
            p.tasks
                .iter()
                .map(|t| t.title.clone())
                .chain([p.title.clone()])
        })
        .collect();
    let [left, right] = super::stage_edges(&rt.state);
    let names: Vec<(String, [f32; 4])> = rt
        .elements()
        .iter()
        .filter(|e| !e.exiting && e.rect[0] >= left)
        .filter_map(|e| Some((e.text.clone()?, e.rect)))
        .filter(|(text, _)| titles.contains(text))
        .collect();
    assert!(names.len() >= 8, "{} names are drawn", names.len());
    for (text, r) in &names {
        let project = rt.state.mission.store.map.profiles[0]
            .projects
            .iter()
            .any(|p| &p.title == text);
        let widest = if project { PROJECT_LABEL_W } else { LABEL_W };
        assert!(r[2] <= widest + 1., "{text:?} is {} wide", r[2]);
        assert!(r[0] + r[2] <= right + 1., "{text:?} ends past the stage");
    }
    for (i, (a, ra)) in names.iter().enumerate() {
        for (b, rb) in &names[i + 1..] {
            let on = quiet::crowds(
                [ra[0], ra[1], ra[0] + ra[2], ra[1] + ra[3]],
                [rb[0], rb[1], rb[0] + rb[2], rb[1] + rb[3]],
            );
            assert!(!on, "{a:?} lies on {b:?}");
        }
    }
}

#[test]
fn overview_titles_keep_space_between_neighbouring_profiles() {
    let mut rt = runtime(super::fixtures::crowded);
    rt.set_viewport((1080., 740.), 1.);
    settle(&mut rt);
    let profiles = &rt.state.mission.store.map.profiles;
    let [left, _] = super::stage_edges(&rt.state);
    // The index and the decision kicker also name profiles.
    let [_, top, _, height] = bounds(&rt, "mc-deck-pane");
    let mut titles = Vec::new();
    for element in rt
        .elements()
        .iter()
        .filter(|e| !e.exiting && e.rect[0] >= left && e.rect[1] > top + height)
    {
        let Some(title) = &element.text else { continue };
        if profiles.iter().any(|p| p.display_name == *title) {
            let [x, y, w, h] = element.rect;
            let bounds = [x - 5., y, x + w + 5., y + h];
            for (other, rect) in &titles {
                assert!(!quiet::crowds(bounds, *rect), "{title} touches {other}");
            }
            titles.push((title.clone(), bounds));
        }
    }
    assert_eq!(titles.len(), profiles.len());
}

#[test]
fn the_dense_index_fits_the_page_and_reveals_the_keyboard_cursor() {
    let mut rt = runtime(dense::focused);
    super::runtime_tests::key(&mut rt, rune::Key::Up);
    settle(&mut rt);
    let cursor = rt.state.mission.cursor.as_ref().expect("index cursor");
    let [_, top, _, height] = bounds(&rt, "mc-index");
    let [_, page, _, room] = bounds(&rt, "mission");
    let [_, y, _, h] = bounds(&rt, &format!("mc-ix-{}", cursor.key()));
    assert!(
        top + height <= page + room,
        "the index ends above the status bar"
    );
    assert!(y >= top && y + h <= top + height, "the cursor is on screen");
}

#[test]
fn a_result_written_as_markdown_is_said_in_plain_words() {
    let rt = runtime(dense::focused);
    let s = &rt.state;
    let task = s.mission.store.task("d-f1").expect("the flats task");
    let (line, _) = task_line(s, task, &s.palette).expect("a new result says what it found");
    assert!(line.starts_with("The Zurich flat search"), "{line}");
    assert!(
        !line.contains('\n') && !line.contains('|') && !line.contains('#'),
        "{line}"
    );
    let unfold = labels::unfold(s, &NodeId::Task("d-f1".into())).expect("it unfolds");
    assert_eq!(unfold.state, "New result · on fedora");
    let detail = unfold.detail.expect("what it found");
    assert!(!detail.contains('\n') && !detail.contains('|'), "{detail}");
}

#[test]
fn a_quiet_dot_says_its_name_under_the_pointer() {
    let mut rt = runtime(dense::focused);
    assert!(!shown(&rt, "mc-tl-d-m4"));
    let (x, y) = middle(&rt, &NodeId::Task("d-m4".into()).key());
    rt.pointer_move(x, y);
    settle(&mut rt);
    assert!(
        shown(&rt, "mc-tl-d-m4") || shown(&rt, "mc-card"),
        "the hovered dot names itself"
    );
}

#[test]
fn a_small_profile_among_many_fills_the_stage_and_the_strip_stays_with_the_overview() {
    let mut rt = runtime(dense::overview);
    assert!(
        shown(&rt, "mc-sections"),
        "fifteen profiles in sections get the strip"
    );
    for size in [(1440., 900.), (1280., 820.), (1080., 740.), (960., 680.)] {
        rt.set_viewport(size, 1.);
        settle(&mut rt);
        let [_, y, _, h] = bounds(&rt, "mc-sections");
        let [_, deck, _, height] = bounds(&rt, "mc-deck-pane");
        let air = y - deck - height;
        assert!((8. ..=10.).contains(&air), "deck clearance {air} at {size:?}");
        for e in rt.elements().iter().filter(|e| !e.exiting && e.rect[1] > y + h && e.rect[0] >= super::index_room(&rt.state)) {
            assert!(!e.text_cut, "{:?} cut at {size:?}: {:?} {:?}", e.text, e.rect, e.text_style);
        }
        for name in ["DEV", "UNI"] {
            let heading = rt
                .elements()
                .into_iter()
                .find(|e| !e.exiting && e.text.as_deref() == Some(name))
                .expect("section heading");
            let gap = heading.rect[1] - y - h;
            assert!(
                gap >= 10.,
                "{name} only clears the strip by {gap} at {size:?}"
            );
        }
    }
    let rt = runtime(dense::focused);
    assert!(
        !shown(&rt, "mc-sections"),
        "one profile fills the stage: nothing to narrow"
    );
    let m = &rt.state.mission;
    let pp = m
        .placed
        .profiles
        .iter()
        .find(|pp| pp.profile_id == "default")
        .expect("placed");
    // One of fifteen is drawn small on the overview; focused, its ring is
    // as large on screen as a profile that has the map to itself.
    assert!(pp.radius < super::layout::RING_R);
    let across = 2. * pp.radius * m.camera.k();
    assert!(across > 300., "the ring is {across} points across");
}

#[test]
fn the_map_says_how_work_stands_without_the_pointer() {
    // Up close: a legend for the states, a ring of states round each hub,
    // and the profile's status with its ledger count under its name.
    let rt = runtime(dense::focused);
    assert!(shown(&rt, "mc-legend"));
    assert!(shown(&rt, "mc-gauge-d-flats"));
    // The opaque dial must cover the inner ends of the trunks, with
    // the interactive hub and core above both.
    let elements = rt.elements();
    let layer = |key: &str| {
        elements
            .iter()
            .position(|e| !e.exiting && e.key.as_deref() == Some(key))
            .expect("painted layer")
    };
    assert!(layer("mc-link-d-flats") < layer("mc-far-default"));
    assert!(layer("mc-far-default") < layer("mc-gauge-d-flats"));
    let says = |rt: &Runtime<State>, words: &str| {
        let [left, _] = super::stage_edges(&rt.state);
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.rect[0] >= left && e.text.as_deref() == Some(words))
    };
    assert!(says(&rt, "7 new") && says(&rt, "1612 settled"));
    // Stopped work has its own colour: amber is for what needs the person.
    let p = &rt.state.palette;
    assert_ne!(
        super::optics::state_ink(p, MapTaskState::Broken),
        super::optics::state_ink(p, MapTaskState::NeedsYou)
    );
    // Small state marks in both default themes should use the same ink
    // as the shell and remain distinct against either map or panel.
    use crate::design::{Palette, contrast, themes};
    for id in [themes::DEFAULT_THEME, themes::DEFAULT_LIGHT_THEME] {
        let p = Palette::from_seed(themes::find(id));
        assert_eq!(super::optics::ground(&p), p.bg);
        for (state, ink) in [
            (MapTaskState::NeedsYou, p.accent),
            (MapTaskState::Working, super::optics::working(&p)),
            (MapTaskState::Broken, p.danger),
            (MapTaskState::NewResult, p.success),
        ] {
            assert_eq!(super::optics::state_ink(&p, state), ink, "{id} {state:?}");
        }
        for state in [
            MapTaskState::NeedsYou,
            MapTaskState::Working,
            MapTaskState::Broken,
            MapTaskState::NewResult,
        ] {
            let ink = super::optics::state_ink(&p, state);
            for background in [p.bg, p.surface_card] {
                assert!(contrast(ink, background) >= 3., "{id} {state:?}");
            }
        }
    }
    // From afar a profile at rest is its name alone; one with news says so.
    let rt = runtime(dense::overview);
    // From afar a state is its mark and its count: no line of words to run
    // into the next profile's.
    assert!(says(&rt, "7") && !says(&rt, "7 new"));
    assert!(!says(&rt, "Nothing open"));
    assert!(
        !shown(&rt, "mc-legend"),
        "the legend is the focused profile's"
    );
    // Nova stands on its own pane over the map.
    assert!(shown(&rt, "mc-deck-pane"));
}

#[test]
fn nova_at_rest_can_be_asked_and_offers_the_next_thing_to_do() {
    // Nothing waits on the person and seven results came back: Nova shows
    // a line to ask it on, says so, and offers to read the next one.
    let mut rt = runtime(dense::focused);
    assert!(shown(&rt, "mc-nova-write"), "the ask line is always there");
    assert!(shown(&rt, "mc-deck-hearing"));
    assert!(shown(&rt, "mc-nova-offer-0"));
    let new_before = rt.state.mission.store.map.profiles[0]
        .projects
        .iter()
        .flat_map(|p| &p.tasks)
        .filter(|t| t.state == MapTaskState::NewResult)
        .count();
    rt.click("mc-nova-offer-0");
    settle(&mut rt);
    let m = &rt.state.mission;
    assert!(m.sheet.is_some(), "the next result opens in its sheet");
    assert!(matches!(m.selected, Some(NodeId::Task(_))));
    let new_after = m.store.map.profiles[0]
        .projects
        .iter()
        .flat_map(|p| &p.tasks)
        .filter(|t| t.state == MapTaskState::NewResult)
        .count();
    assert!(new_after < new_before, "opening it read it");
    // The line opens the real field.
    let mut rt = runtime(dense::focused);
    assert!(!rt.state.mission.bar.commanding());
    rt.click("mc-nova-write");
    rt.frame(1. / 60.);
    assert!(rt.state.mission.bar.commanding());
}
