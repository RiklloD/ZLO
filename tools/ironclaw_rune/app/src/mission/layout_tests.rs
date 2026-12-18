//! The pure parts: seats, slots, ceilings (`layout`), stacking, escalation,
//! local changes and diffs (`model`), and the level hysteresis (`camera`).

use std::collections::HashMap;

use zlo_client::mission::{
    AttentionItem, AttentionKind, MapProjectState, MapTaskState, MissionHintEvent, MissionHintKind,
    MissionLiveVerb, MissionMap, MissionPresenceMode,
};

use super::camera::{Level, level_for};
use super::fixtures::{self, NOW};
use super::layout::{
    self, DORMANT_SCALE, LayoutPrefs, MAX_NOTCHES, MAX_SUB_DOTS, MAX_TASKS, Placed, RING_R,
    ROW_PITCH, SEAT_PITCH, SLOTS, hex_seat,
};
use super::model::{self, Change, NodeId, Store};

fn place(
    map: &MissionMap,
    seats: &HashMap<String, usize>,
    slots: &HashMap<String, usize>,
) -> Placed {
    layout::layout(
        map,
        &LayoutPrefs {
            seats,
            slots,
            now_ms: NOW,
        },
    )
}

fn fresh(map: &MissionMap) -> Placed {
    place(map, &HashMap::new(), &HashMap::new())
}

fn center(placed: &Placed, id: &str) -> [f32; 2] {
    placed
        .profiles
        .iter()
        .find(|p| p.profile_id == id)
        .map(|p| p.center)
        .expect("placed")
}

#[test]
fn the_spiral_has_a_middle_and_rings_of_distinct_cells() {
    assert_eq!(hex_seat(0), [0., 0.]);
    let cells: Vec<[f32; 2]> = (0..37).map(hex_seat).collect();
    for (i, a) in cells.iter().enumerate() {
        for b in &cells[i + 1..] {
            let d = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt();
            assert!(d > SEAT_PITCH - 1., "two seats share a cell or touch: {d}");
        }
    }
    // Ring one: a pitch out sideways, a row (taller than the lattice's own,
    // for the names under the rings) up or down.
    for cell in &cells[1..7] {
        let d = (cell[0].powi(2) + cell[1].powi(2)).sqrt();
        let row = cell[1].abs() > 1.;
        let want = if row {
            ((SEAT_PITCH / 2.).powi(2) + ROW_PITCH.powi(2)).sqrt()
        } else {
            SEAT_PITCH
        };
        assert!((d - want).abs() < 0.5, "ring one is one seat out: {d}");
        assert!(!row || (cell[1].abs() - ROW_PITCH).abs() < 0.5);
    }
    // Two rows leave the name and status line room between their rings.
    const { assert!(ROW_PITCH - 2. * RING_R >= 76.) };
}

#[test]
fn a_profile_keeps_its_seat_when_others_come_and_go() {
    let map = fixtures::day();
    let first = fresh(&map);
    let before: Vec<(String, [f32; 2])> = first
        .profiles
        .iter()
        .map(|p| (p.profile_id.clone(), p.center))
        .collect();

    // One leaves: nobody else moves.
    let mut fewer = map.clone();
    fewer.profiles.retain(|p| p.profile_id != "club");
    let after = place(&fewer, &first.seats, &first.slots);
    for (id, at) in before.iter().filter(|(id, _)| id != "club") {
        assert_eq!(center(&after, id), *at, "{id} moved when Tech Club left");
    }

    // A new one arrives first in the list: it takes the freed seat and
    // still nobody moves.
    let mut more = fewer.clone();
    more.profiles
        .insert(0, fixtures::profile("garden", "Garden", 0, Vec::new()));
    let mut seats = first.seats.clone();
    seats.remove("club");
    let again = place(&more, &seats, &first.slots);
    for (id, at) in before.iter().filter(|(id, _)| id != "club") {
        assert_eq!(center(&again, id), *at, "{id} moved when Garden arrived");
    }
    assert_eq!(
        center(&again, "garden"),
        before.iter().find(|(id, _)| id == "club").expect("club").1,
        "the newcomer takes the first free seat"
    );
}

#[test]
fn the_layout_is_the_same_for_the_same_input() {
    let map = fixtures::many();
    assert_eq!(fresh(&map), fresh(&map));
}

#[test]
fn a_project_keeps_its_slot_and_a_new_one_takes_the_furthest_free() {
    let mut map = fixtures::day();
    let first = fresh(&map);
    let slot = |placed: &Placed, id: &str| placed.slots.get(id).copied().expect("slot");
    let (a, b, c) = (
        slot(&first, "zlo-start"),
        slot(&first, "zlo-map"),
        slot(&first, "zlo-ledger"),
    );
    assert!(a != b && b != c && a != c);

    let zlo = map
        .profiles
        .iter_mut()
        .find(|p| p.profile_id == "zlo")
        .expect("zlo");
    zlo.projects.insert(
        0,
        fixtures::project(
            "zlo-new",
            "A new goal",
            MapProjectState::Planning,
            Vec::new(),
        ),
    );
    let after = place(&map, &first.seats, &first.slots);
    assert_eq!(
        slot(&after, "zlo-start"),
        a,
        "existing projects never slide"
    );
    assert_eq!(slot(&after, "zlo-map"), b);
    assert_eq!(slot(&after, "zlo-ledger"), c);
    let new = slot(&after, "zlo-new");
    let gap = |s: usize| {
        [a, b, c]
            .iter()
            .map(|t| s.abs_diff(*t).min(SLOTS - s.abs_diff(*t)))
            .min()
            .expect("taken")
    };
    let best = (0..SLOTS)
        .filter(|s| ![a, b, c].contains(s))
        .map(gap)
        .max()
        .expect("free");
    assert_eq!(
        gap(new),
        best,
        "the new project sits furthest from the others"
    );

    // One settles: the others stay put.
    let zlo = map
        .profiles
        .iter_mut()
        .find(|p| p.profile_id == "zlo")
        .expect("zlo");
    zlo.projects.retain(|p| p.project_id != "zlo-map");
    let later = place(&map, &after.seats, &after.slots);
    assert_eq!(slot(&later, "zlo-start"), a);
    assert_eq!(slot(&later, "zlo-new"), new);
}

#[test]
fn every_level_holds_its_ceiling() {
    let map = fixtures::many();
    let placed = fresh(&map);
    assert_eq!(placed.profiles.len(), 20);
    for pp in &placed.profiles {
        let more = pp.more.as_ref().expect("ten projects fold into + n more");
        assert_eq!(pp.projects.len(), SLOTS - 1, "seven drawn beside the fold");
        assert_eq!(more.ids.len(), 3);
        let mut slots: Vec<usize> = pp.projects.iter().map(|p| p.slot).collect();
        slots.sort_unstable();
        slots.dedup();
        assert_eq!(slots.len(), pp.projects.len(), "one project per slot");
        assert!(slots.iter().all(|s| *s < SLOTS));
        assert_eq!(pp.notches, MAX_NOTCHES);
        assert_eq!(pp.notch_count, Some(30), "past 18 the core shows a number");
        for pj in &pp.projects {
            let fold = pj.folded.as_ref().expect("nine tasks fold");
            assert_eq!(pj.tasks.len() + 1, MAX_TASKS, "seven nodes with the fold");
            assert_eq!(fold.count, 3);
            assert!(fold.all_done, "finished, read tasks fold first");
            for pt in &pj.tasks {
                assert!(pt.sub_dots <= MAX_SUB_DOTS);
                let project = &map.profiles[pp.index].projects[pj.index];
                let task = &project.tasks[pt.index];
                if task.state == MapTaskState::Working {
                    assert_eq!((pt.sub_dots, pt.sub_more), (4, 2));
                }
            }
        }
    }
}

#[test]
fn a_project_that_needs_you_is_never_folded() {
    let mut map = fixtures::many();
    map.profiles.truncate(1);
    // The three least recently active projects are the ones that would fold.
    let stale: Vec<String> = {
        let mut all: Vec<_> = map.profiles[0].projects.iter().collect();
        all.sort_by_key(|p| p.last_activity_at);
        all.iter().take(3).map(|p| p.project_id.clone()).collect()
    };
    for project in &mut map.profiles[0].projects {
        if stale.contains(&project.project_id) {
            project.tasks[3].state = MapTaskState::NeedsYou;
        }
    }
    let placed = fresh(&map);
    let pp = &placed.profiles[0];
    for id in &stale {
        assert!(
            pp.projects
                .iter()
                .any(|p| &p.project_id == id && p.needs_you),
            "{id} needs you and was folded"
        );
    }
    let more = pp.more.as_ref().expect("still more than eight");
    assert!(more.ids.iter().all(|id| !stale.contains(id)));
    // And a task that needs you is never in a "+ n done".
    for pj in pp.projects.iter().filter(|p| p.needs_you) {
        let project = &map.profiles[0].projects[pj.index];
        assert!(
            pj.tasks
                .iter()
                .any(|t| project.tasks[t.index].state == MapTaskState::NeedsYou)
        );
    }
}

#[test]
fn quiet_profiles_shrink_and_parked_work_is_one_node() {
    let map = fixtures::day();
    let placed = fresh(&map);
    let by = |id: &str| {
        placed
            .profiles
            .iter()
            .find(|p| p.profile_id == id)
            .expect("placed")
    };
    let finance = by("finance");
    assert!(finance.dormant, "nothing open and quiet for 20 days");
    assert_eq!(finance.radius, RING_R * DORMANT_SCALE);
    assert!(
        !by("homelab").dormant,
        "quiet for three days is not dormant"
    );
    let zlo = by("zlo");
    assert_eq!(zlo.parked.as_ref().map(|g| g.ids.len()), Some(2));
    assert_eq!((zlo.needs, zlo.working, zlo.fresh), (1, 3, 0));
    // Tasks fan away from the core.
    for pj in &zlo.projects {
        let out =
            |p: [f32; 2]| ((p[0] - zlo.center[0]).powi(2) + (p[1] - zlo.center[1]).powi(2)).sqrt();
        for pt in &pj.tasks {
            assert!(out(pt.pos) > out(pj.pos), "a task sits inside its project");
            assert!(out(pt.pos) < RING_R, "a task left its profile's ring");
        }
    }
}

fn approval(source: &str, root: &str, tool: Option<&str>, raised_at: i64) -> AttentionItem {
    AttentionItem {
        kind: AttentionKind::CliApproval,
        source_ref: source.into(),
        thread_id: format!("{root}-sub"),
        root_thread_id: root.into(),
        profile_id: "zlo".into(),
        project_title: "Project".into(),
        task_title: None,
        subagent_title: None,
        tool_name: tool.map(str::to_string),
        question: "Run `ls` in `~/ironclaw`".into(),
        why: None,
        choices: Vec::new(),
        nova_suggestion: None,
        raised_at,
        blocks: 0,
        seen_at: None,
        nudged_at: None,
        run_id: None,
        question_field_id: None,
    }
}

#[test]
fn the_same_gate_on_the_same_tool_in_one_project_stacks() {
    let mut items = vec![
        approval("a1", "p1", Some("shell"), 1),
        approval("a2", "p1", Some("shell"), 2),
        approval("a3", "p2", Some("shell"), 3),
        approval("a4", "p1", Some("write_file"), 4),
        approval("a5", "p1", Some("shell"), 5),
        approval("a6", "p1", None, 6),
    ];
    items.extend(fixtures::day().attention);
    let stacks = model::stacks(&items);
    let sizes: Vec<Vec<usize>> = stacks.iter().map(|s| s.items.clone()).collect();
    assert_eq!(
        sizes,
        vec![vec![0, 1, 4], vec![2], vec![3], vec![5], vec![6], vec![7]],
        "shell approvals in p1 stack; another project, another tool, an unnamed tool and questions do not"
    );
    assert_eq!(stacks[0].tool_name.as_deref(), Some("shell"));
}

#[test]
fn an_unseen_approval_escalates_after_two_minutes_and_a_question_after_ten() {
    let gate = approval("a1", "p1", Some("shell"), NOW);
    let ask = fixtures::day().attention.remove(0);
    let here = MissionPresenceMode::Here;
    assert_eq!(model::nudge_at(&gate, here), Some(NOW + 2 * 60_000));
    assert_eq!(
        model::nudge_at(&ask, here),
        Some(ask.raised_at + 10 * 60_000)
    );
    assert_eq!(model::nudge_at(&gate, MissionPresenceMode::Quiet), None);
    assert_eq!(model::nudge_at(&gate, MissionPresenceMode::Away), Some(NOW));

    let mut store = Store::default();
    store.replace(MissionMap {
        revision: 1,
        attention: vec![gate.clone()],
        ..MissionMap::default()
    });
    assert!(store.escalate(NOW + 60_000, here).is_empty(), "too early");
    assert_eq!(store.next_escalation(here), Some(NOW + 120_000));
    assert_eq!(store.escalate(NOW + 120_000, here).len(), 1);
    assert!(store.escalate(NOW + 180_000, here).is_empty(), "once only");
    assert_eq!(
        store.next_escalation(here),
        None,
        "nothing left to wake for"
    );

    // Seen before its time: it never escalates.
    let mut store = Store::default();
    store.replace(MissionMap {
        revision: 1,
        attention: vec![gate],
        ..MissionMap::default()
    });
    assert!(store.mark_seen("a1", NOW + 1_000).is_some());
    assert!(store.escalate(NOW + 600_000, here).is_empty());
    assert_eq!(store.next_escalation(here), None);
}

#[test]
fn unread_work_never_settles_and_a_settle_can_be_undone() {
    let mut store = Store::default();
    store.replace(fixtures::day());
    assert!(!store.can_settle("thesis-ch3"), "its outcome is unread");
    assert!(store.settle("thesis-ch3", NOW).is_none());
    assert!(!store.can_settle("zlo-start"), "a task is still open");

    let read = store.mark_read("thesis-ch3", NOW).expect("it was unread");
    assert_eq!(read.thread_id, "thesis-ch3");
    assert!(store.mark_read("thesis-ch3", NOW).is_none(), "already read");
    let project = store.project("thesis-ch3").expect("still on the map");
    assert_eq!(project.state, MapProjectState::CompleteRead);
    assert!(project.tasks.iter().all(|t| t.state == MapTaskState::Done));

    let settled_before = store.map.profiles[4].settled_count;
    let request = store.settle("thesis-ch3", NOW).expect("read work settles");
    assert!(request.settle);
    assert_eq!(request.thread_ids.len(), 4, "the lead and its three tasks");
    assert!(store.project("thesis-ch3").is_none());
    assert_eq!(store.map.profiles[4].settled_count, settled_before + 1);

    let undo = store.undo_settle().expect("one settle to undo");
    assert!(!undo.settle);
    assert!(store.project("thesis-ch3").is_some(), "it is back");
    assert_eq!(store.map.profiles[4].settled_count, settled_before);
    assert!(store.undo_settle().is_none());
}

#[test]
fn hints_apply_live_verbs_and_ask_for_a_fetch_on_a_gap() {
    let mut store = Store::default();
    store.replace(fixtures::day());
    let verb = |revision, seq, text: &str| MissionHintEvent {
        revision,
        kind: MissionHintKind::Activity,
        thread_ids: vec!["zlo-layout".into()],
        live_verb: Some(MissionLiveVerb {
            thread_id: "zlo-layout".into(),
            verb: text.into(),
            activity_seq: seq,
        }),
        present: None,
    };
    assert!(
        !store.apply_hint(&verb(2, 5, "Editing layout.rs")),
        "applied here"
    );
    assert_eq!(
        store
            .task("zlo-layout")
            .and_then(|t| t.live_verb.as_deref()),
        Some("Editing layout.rs")
    );
    // An older verb arriving late does not overwrite a newer one.
    store.apply_hint(&verb(3, 4, "Reading layout.rs"));
    assert_eq!(
        store
            .task("zlo-layout")
            .and_then(|t| t.live_verb.as_deref()),
        Some("Editing layout.rs")
    );
    assert!(
        store.apply_hint(&verb(9, 6, "Running tests")),
        "a revision was skipped"
    );
    let structure = MissionHintEvent {
        revision: 4,
        kind: MissionHintKind::Structure,
        thread_ids: Vec::new(),
        live_verb: None,
        present: None,
    };
    assert!(store.apply_hint(&structure), "structure always refetches");
    // A reply older than the map held is dropped.
    let mut stale = fixtures::day();
    stale.revision = 0;
    stale.profiles.clear();
    store.map.revision = 5;
    assert!(!store.replace(stale));
    assert_eq!(store.map.profiles.len(), 7);
}

#[test]
fn a_diff_names_what_entered_changed_moved_and_left() {
    let old = fixtures::day();
    let old_placed = fresh(&old);
    let mut new = old.clone();
    let zlo = &mut new.profiles[0];
    zlo.projects[1].tasks.push(fixtures::task(
        "zlo-hit",
        "Hit testing",
        MapTaskState::Working,
    ));
    zlo.projects[0].tasks[2].state = MapTaskState::Working;
    new.profiles[1].projects.clear();
    let new_placed = place(&new, &old_placed.seats, &old_placed.slots);
    let changes = model::diff((&old, &old_placed), (&new, &new_placed));
    let has = |c: &Change| changes.contains(c);
    assert!(has(&Change::Enter(NodeId::Task("zlo-hit".into()))));
    assert!(has(&Change::Update(NodeId::Task("zlo-build".into()))));
    assert!(has(&Change::Exit(NodeId::Project("mob-rel".into()))));
    assert!(has(&Change::Exit(NodeId::Task("mob-pair".into()))));
    // The two tasks beside the new one made room: they moved, nothing else.
    let moved: Vec<&NodeId> = changes
        .iter()
        .filter_map(|c| match c {
            Change::Move { id, .. } => Some(id),
            _ => None,
        })
        .collect();
    assert_eq!(moved.len(), 2, "{moved:?}");
    assert!(moved.contains(&&NodeId::Task("zlo-layout".into())));
    assert!(model::diff((&new, &new_placed), (&new, &new_placed)).is_empty());
}

#[test]
fn a_level_changes_at_one_scale_and_changes_back_at_a_lower_one() {
    // Zooming in from the overview.
    assert_eq!(level_for(Level::L1, 1.5), Level::L1);
    assert_eq!(level_for(Level::L1, 1.6), Level::L2);
    // Just below where it entered, it stays: no flicker at the boundary.
    assert_eq!(level_for(Level::L2, 1.5), Level::L2);
    assert_eq!(level_for(Level::L2, 1.4), Level::L2);
    assert_eq!(level_for(Level::L2, 1.3), Level::L1);
    assert_eq!(
        level_for(Level::L3, 1.4),
        Level::L3,
        "an open node stays open"
    );
    // And out to everything.
    assert_eq!(level_for(Level::L1, 0.52), Level::L1);
    assert_eq!(level_for(Level::L1, 0.38), Level::L0);
    assert_eq!(level_for(Level::L0, 0.44), Level::L0);
    assert_eq!(level_for(Level::L0, 0.6), Level::L1);
    assert_eq!(level_for(Level::L0, 2.0), Level::L2, "one long pinch");
    assert_eq!(level_for(Level::L2, 0.3), Level::L0);
}
