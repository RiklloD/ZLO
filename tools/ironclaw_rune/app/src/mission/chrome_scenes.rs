//! Scenes of the chrome round the garden: the left column docked and
//! peeking, and the sheets a day does not always bring. The column's own
//! places are in `desk/scenes.rs`.

use zlo_client::mission::{MapProjectState as P, MapTaskState as T};

use super::NodeId;
use super::fixtures::{
    NOW, day, day_busy, empty, profile, project, said, scene, sheet_on, stop, task,
};
use crate::state::State;

const MINUTE: i64 = 60_000;

/// `mission-dawn`: the app opens on a working day.
pub fn dawn(s: &mut State) {
    scene(s, day_busy());
    s.mission.rig.first_light();
}

/// `mission-dawn-alone`: the app opens and its gateway takes its time.
pub fn dawn_alone(s: &mut State) {
    let mut nobody = empty();
    nobody.profiles.clear();
    scene(s, nobody);
    s.conn = crate::state::Conn::Connecting;
    s.mission.rig.first_light();
}

/// `mission-now`: nothing selected, the column on what is going on.
pub fn now(s: &mut State) {
    scene(s, day_busy());
    dock(s);
}

/// `mission-file`: the map saved in the file `ZLO_SCENE_MAP` names (what
/// `GET …/mission/map` answers), at the present hour; empty without one.
/// For looking at a person's own garden without touching their window: in
/// their own type and colours too, with `ZLO_SCENE_PREFS` naming a
/// `prefs.json`.
pub fn from_file(s: &mut State) {
    let read =
        |name: &str| std::env::var_os(name).and_then(|path| std::fs::read_to_string(path).ok());
    let map = read("ZLO_SCENE_MAP").and_then(|text| serde_json::from_str(&text).ok());
    scene(s, map.unwrap_or_else(empty));
    s.mission.clock_ms = None;
    if let Some(prefs) = read("ZLO_SCENE_PREFS").and_then(|text| serde_json::from_str(&text).ok()) {
        s.prefs = prefs;
        s.set_palette(crate::design::resolve(&s.prefs, true));
    }
}

/// `mission-now-quiet`: the same, when nothing goes on.
pub fn now_quiet(s: &mut State) {
    scene(s, empty());
    dock(s);
}

/// `mission-sidebar`: the column docked beside the garden, a planet entered.
pub fn sidebar(s: &mut State) {
    scene(s, day_busy());
    dock(s);
    super::focus_profile(s, "zlo");
    s.mission.rig.still();
}

/// `mission-sidebar-many`: twenty profiles in three sections, and the column.
pub fn sidebar_many(s: &mut State) {
    super::fixtures::crowded(s);
    dock(s);
}

fn dock(s: &mut State) {
    super::desk::scenes::dock(s, super::desk::Place::Activity);
}

/// `mission-sidebar-peek`: folded, brought out by the window's left edge.
pub fn sidebar_peek(s: &mut State) {
    scene(s, day_busy());
    s.workspace.sidebar.peek();
}

/// `mission-broken`: a project whose name runs on, stopped on an error.
pub fn broken(s: &mut State) {
    let mut map = day();
    let mut failed = task("ops-restore", "Restore the photo library", T::Broken);
    failed.last_activity_at = NOW - 40 * MINUTE;
    let mut p = project(
        "ops",
        "Move the family photo library from the old disk to the server and check every album against it",
        P::Open,
        vec![
            failed,
            task("ops-copy", "Copy 214 GB to the server", T::Done),
        ],
    );
    p.last_activity_at = NOW - 40 * MINUTE;
    p.outcome = Some("The old disk stopped answering after 181 GB. Nothing on it was changed; the copy can go on from where it stopped once the disk is back.".into());
    let at = map.profiles[0].profile_id.clone();
    let titles = (p.title.as_str(), p.tasks[0].title.as_str());
    map.attention.push(stop(&at, "ops", titles, &p.tasks[0]));
    map.profiles[0].projects.push(p);
    scene(s, map);
    sheet_on(
        s,
        NodeId::Project("ops".into()),
        vec![said(
            "msg:1",
            "Move the photo library over and compare every album.",
        )],
    );
}

/// `mission-work`: a finished project's sheet, turned to the whole work.
pub fn work(s: &mut State) {
    super::fixtures::sheet_result(s);
    if let Some(sheet) = s.mission.sheet.as_mut() {
        sheet.work = true;
    }
}

/// `mission-round`: catching up: the first result on the way.
pub fn round(s: &mut State) {
    let mut map = day();
    map.attention.clear();
    scene(s, map);
    super::round::next(s, &mut rune::Tx::default());
    s.mission.rig.still();
}

/// A made-up chart, drawn by hand: bars that grow over a grid.
fn chart() -> ([u32; 2], Vec<u8>) {
    let (w, h) = (640u32, 400u32);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let (bar, within) = ((x.saturating_sub(60)) / 46, (x.saturating_sub(60)) % 46);
            let high = 60 + bar * 21 + (bar * 37) % 40;
            let filled = x >= 60 && bar < 12 && within < 30 && y > 350 - high.min(290) && y < 350;
            let grid = x > 50 && x < 610 && y % 70 == 0 && y > 40;
            let ink: [u8; 3] = match (filled, grid || y == 350) {
                (true, _) if bar == 11 => [196, 92, 60],
                (true, _) => [122, 108, 170],
                (_, true) => [222, 218, 210],
                _ => [250, 248, 243],
            };
            rgba.extend_from_slice(&[ink[0], ink[1], ink[2], 255]);
        }
    }
    ([w, h], rgba)
}

/// The day whose chapter comes with a chart.
fn with_chart(s: &mut State) {
    let file = super::fixtures::file("Readings by month.png");
    let mut map = day();
    map.attention.clear();
    for project in map.profiles.iter_mut().flat_map(|p| &mut p.projects) {
        if project.project_id == "thesis-ch3" {
            project.made.insert(0, file.clone());
        }
    }
    scene(s, map);
    let (size, rgba) = chart();
    super::pictures::put(s, "thesis-ch3", &file, size, rgba);
}

/// What a made-up agent wrote after a walk through the beds.
pub const NOTES: &str = "# Field notes, week 51\n\nThe frost came on Tuesday night. What was \
covered held; the open rows did not.\n\n## What to do first\n\n1. **Lift the leeks** in bed 4 before the \
ground closes again.\n2. Double the fleece over the lamb's lettuce.\n3. Empty the rain barrels: two of them \
have started to bulge.\n\n## The readings\n\n| Bed | Lowest | Covered |\n|---|---|---|\n| 2 | \u{2212}1.5 \u{b0}C | yes |\n\
| 4 | \u{2212}4.0 \u{b0}C | no |\n| 7 | \u{2212}2.1 \u{b0}C | yes |\n\n> Bed 4 is the one to plan for next year: it lies \
lowest, and cold air runs down to it.\n\nThe sensor in bed 7 lost six hours on Wednesday. Its battery is at \
11 %, so change it with the next visit.";

/// The day whose chapter comes with notes to read.
pub fn with_notes(s: &mut State) {
    super::fixtures::sheet_result(s);
    let mut map = s.mission.store.map.clone();
    for project in map.profiles.iter_mut().flat_map(|p| &mut p.projects) {
        if project.project_id == "thesis-ch3" {
            project.made = vec![super::fixtures::file("Field notes.md")];
        }
    }
    super::set_map(s, map);
}

/// `mission-read`: a document an agent wrote, set as a page.
pub fn read(s: &mut State) {
    with_notes(s);
    let file = super::fixtures::file("Field notes.md");
    super::reader::open(s, "thesis-ch3", &file, &mut rune::Tx::default());
    super::reader::say(s, NOTES);
    s.mission.rig.still();
}

/// What an agent did to the code, as the engine keeps it.
pub(super) const CHANGE: &str = include_str!("change.patch");

/// The day whose chapter is a piece of code.
pub fn with_change(s: &mut State) {
    super::fixtures::sheet_result(s);
    let mut map = s.mission.store.map.clone();
    for project in map.profiles.iter_mut().flat_map(|p| &mut p.projects) {
        if project.project_id == "thesis-ch3" {
            project.made.clear();
            project.changed = Some(zlo_client::mission::CodeChange {
                files: 3,
                added: 24,
                removed: 7,
                mixed: false,
                undone: false,
            });
        }
    }
    super::set_map(s, map);
}

/// `mission-change`: what changed in the code, on the pane.
pub fn change(s: &mut State) {
    with_change(s);
    let changed = s
        .mission
        .store
        .project("thesis-ch3")
        .and_then(|p| p.changed);
    if let Some(changed) = changed {
        super::changes::open(s, "thesis-ch3", changed, &mut rune::Tx::default());
    }
    if let Some(reading) = &mut s.mission.reading {
        reading.page = super::changes::page_of(CHANGE, false);
        reading.loose = true;
    }
    s.mission.rig.still();
}

/// `mission-change-undone`: the same, taken back.
pub fn undone(s: &mut State) {
    super::changes::undone(s, "thesis-ch3", true, &mut rune::Tx::default());
}

/// `mission-table`: a table one wrote, as rows and columns.
pub fn table(s: &mut State) {
    with_notes(s);
    let file = super::fixtures::file("Harvest by bed.csv");
    super::reader::open(s, "thesis-ch3", &file, &mut rune::Tx::default());
    let rows = "Bed,Crop,Sown,Harvest (kg),Note\n1,Leek,2025-03-12,18.4,\"Lifted early, frost\"\n\
2,Winter cabbage,2025-05-02,31.0,\n3,Kale,2025-05-20,12.75,Second cut in January\n\
4,Beetroot,2025-04-18,\"1,024.5\",\"Weighed with the leaves | see notes\"\n";
    super::reader::say(s, &super::tables::markdown(rows).0);
    s.mission.rig.still();
}

/// `mission-look`: the chart at its full size, and the others beside it.
pub fn look(s: &mut State) {
    sheet_picture(s);
    let file = super::fixtures::file("Readings by month.png");
    let mut map = s.mission.store.map.clone();
    for project in map.profiles.iter_mut().flat_map(|p| &mut p.projects) {
        if project.project_id == "thesis-ch3" {
            project.made = vec![file.clone(), super::fixtures::file("Readings by hour.png")];
        }
    }
    super::set_map(s, map);
    super::pictures::look(s, "thesis-ch3", &file, &mut rune::Tx::default());
    s.mission.rig.still();
}

/// `mission-round-picture`: catching up shows the chart itself.
pub fn round_picture(s: &mut State) {
    with_chart(s);
    super::round::next(s, &mut rune::Tx::default());
    s.mission.rig.still();
}

/// `mission-sheet-picture`: and so does its sheet.
pub fn sheet_picture(s: &mut State) {
    super::fixtures::sheet_result(s);
    let file = super::fixtures::file("Readings by month.png");
    let mut map = s.mission.store.map.clone();
    for project in map.profiles.iter_mut().flat_map(|p| &mut p.projects) {
        if project.project_id == "thesis-ch3" {
            project.made.insert(0, file.clone());
        }
    }
    super::set_map(s, map);
    let (size, rgba) = chart();
    super::pictures::put(s, "thesis-ch3", &file, size, rgba);
}

/// `mission-round-ask`: catching up begins with what waits on the person.
pub fn round_ask(s: &mut State) {
    scene(s, day());
    super::round::next(s, &mut rune::Tx::default());
    s.mission.rig.still();
}

/// `mission-round-many`: catching up after a week away: what one profile did
/// meanwhile is one stop.
pub fn round_many(s: &mut State) {
    let mut map = super::nova_fixtures::standing();
    map.attention.clear();
    let done = [
        (
            "Interview guide",
            "Twelve questions in four parts, tried out on two friends.",
        ),
        (
            "Related work",
            "22 papers are summarised, 9 of them worth citing.",
        ),
        (
            "Mail to the supervisor",
            "She can meet on 14 or 15 January, both in the morning.",
        ),
        (
            "Clean the survey data",
            "412 of 430 answers can be used. The rest are listed with why.",
        ),
        (
            "Figures of chapter 2",
            "All four are redrawn in one style and readable in print.",
        ),
        (
            "Check the citations",
            "Three page numbers were wrong. They are corrected.",
        ),
        (
            "Title and abstract",
            "Three titles to choose from, with an abstract of 180 words.",
        ),
        ("Print shop", "Two offers, the cheaper one takes four days."),
    ];
    for profile in &mut map.profiles {
        if profile.profile_id != "thesis" {
            profile.projects.clear();
            continue;
        }
        for (i, (title, said)) in done.iter().enumerate() {
            let mut p = project(&format!("week-{i}"), title, P::CompleteUnread, vec![]);
            p.outcome = Some((*said).to_string());
            p.last_activity_at = NOW - (i as i64 * 19 + 40) * 15 * MINUTE;
            profile.projects.push(p);
        }
        if let Some(standing) = &mut profile.standing {
            standing.written_at = NOW - 5 * MINUTE;
        }
    }
    scene(s, map);
    super::round::next(s, &mut rune::Tx::default());
    s.mission.rig.still();
}

/// `mission-round-end`: all of it seen.
pub fn round_end(s: &mut State) {
    round(s);
    for _ in 0..12 {
        if s.mission.focus.is_none() {
            break;
        }
        super::round::next(s, &mut rune::Tx::default());
    }
    s.mission.rig.still();
}

/// `mission-plain`: the same day with frosted surfaces switched off.
pub fn plain(s: &mut State) {
    super::fixtures::sheet_decision(s);
    s.prefs.frosted_menus = false;
}

/// `mission-one`: one profile, and nothing beside it.
pub fn one(s: &mut State) {
    let mut map = day();
    map.profiles.truncate(1);
    let id = map.profiles[0].profile_id.clone();
    map.attention.retain(|a| a.profile_id == id);
    scene(s, map);
    dock(s);
}

/// `mission-none`: no profile at all.
pub fn none(s: &mut State) {
    let mut map = empty();
    map.profiles.clear();
    scene(s, map);
    dock(s);
}

/// `mission-keys`: every key, over the garden.
pub fn keys(s: &mut State) {
    super::fixtures::overview(s);
    s.mission.keys = true;
}

/// `mission-drawer`: sixty projects in one profile with a long name, and
/// the drawer of those past its moons.
pub fn drawer(s: &mut State) {
    let mut map = day();
    let projects = (0..60)
        .map(|n| {
            let state = if n % 3 == 0 { P::Open } else { P::Parked };
            let mut p = project(
                &format!("many-{n}"),
                &format!("Errand number {n} for the spring move"),
                state,
                Vec::new(),
            );
            p.last_activity_at = NOW - i64::from(n) * 47 * MINUTE;
            p
        })
        .collect();
    map.profiles.push(profile(
        "sixty",
        "Everything about the house and the move in April",
        412,
        projects,
    ));
    scene(s, map);
    super::focus_profile(s, "sixty");
    s.mission.drawer = Some(NodeId::More("sixty".into()));
    s.mission.rig.still();
}
