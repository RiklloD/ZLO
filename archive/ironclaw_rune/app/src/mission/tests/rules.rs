//! The store's rules, with no page round it: what may settle, what stacks,
//! when Nova speaks up, and which hints need a new map.

use zlo_client::mission::{
    AttentionItem, AttentionKind, MapProjectState, MapTaskState, MissionHintEvent, MissionHintKind,
    MissionLiveVerb, MissionMap, MissionPresenceMode,
};

use super::super::fixtures::{self, NOW};
use super::super::model::{self, Store};

fn holding(map: MissionMap) -> Store {
    let mut store = Store::default();
    store.replace(map);
    store
}

fn gate(source: &str, root: &str, tool: Option<&str>) -> AttentionItem {
    AttentionItem {
        kind: AttentionKind::CliApproval,
        root_thread_id: root.into(),
        tool_name: tool.map(str::to_string),
        raised_at: NOW,
        ..super::approval(source)
    }
}

#[test]
fn only_the_same_gate_on_the_same_tool_in_one_project_stacks() {
    let mut items = vec![
        gate("a1", "p1", Some("shell")),
        gate("a2", "p1", Some("shell")),
        gate("a3", "p2", Some("shell")),
        gate("a4", "p1", Some("write_file")),
        gate("a5", "p1", Some("shell")),
        gate("a6", "p1", None),
    ];
    items.extend(fixtures::day().attention);
    let stacks = model::stacks(&items);
    let sizes: Vec<Vec<usize>> = stacks.into_iter().map(|s| s.items).collect();
    assert_eq!(
        sizes,
        [vec![0, 1, 4], vec![2], vec![3], vec![5], vec![6], vec![7]],
        "another project, another tool, an unnamed tool and questions stand alone"
    );
}

#[test]
fn what_is_left_unseen_escalates_once_and_what_was_seen_never_does() {
    let here = MissionPresenceMode::Here;
    let one = gate("a1", "p1", Some("shell"));
    let ask = fixtures::day().attention.remove(0);
    assert_eq!(model::nudge_at(&one, here), Some(NOW + 2 * 60_000));
    assert_eq!(
        model::nudge_at(&ask, here),
        Some(ask.raised_at + 10 * 60_000)
    );
    assert_eq!(model::nudge_at(&one, MissionPresenceMode::Quiet), None);
    assert_eq!(model::nudge_at(&one, MissionPresenceMode::Away), Some(NOW));

    let map = MissionMap {
        revision: 1,
        attention: vec![one],
        ..MissionMap::default()
    };
    let mut store = holding(map.clone());
    assert!(store.escalate(NOW + 60_000, here).is_empty(), "too early");
    assert_eq!(store.next_escalation(here), Some(NOW + 120_000));
    assert_eq!(store.escalate(NOW + 120_000, here).len(), 1);
    assert!(store.escalate(NOW + 180_000, here).is_empty(), "once only");
    assert_eq!(
        store.next_escalation(here),
        None,
        "nothing left to wake for"
    );

    let mut store = holding(map);
    assert!(store.mark_seen("a1", NOW + 1_000).is_some());
    assert!(store.escalate(NOW + 600_000, here).is_empty());
    assert_eq!(store.next_escalation(here), None);
}

#[test]
fn work_settles_only_once_it_is_read_and_finished_and_can_come_back() {
    let mut store = holding(fixtures::day());
    assert!(!store.can_settle("thesis-ch3"), "its outcome is unread");
    assert!(store.settle("thesis-ch3", NOW).is_none());
    assert!(!store.can_settle("zlo-start"), "a task is still open");

    let read = store.mark_read("thesis-ch3", NOW).expect("it was unread");
    assert_eq!(read.thread_id, "thesis-ch3");
    assert!(store.mark_read("thesis-ch3", NOW).is_none(), "already read");
    let project = store.project("thesis-ch3").expect("still on the map");
    assert_eq!(project.state, MapProjectState::CompleteRead);
    assert!(project.tasks.iter().all(|t| t.state == MapTaskState::Done));

    let count = |store: &Store| {
        let thesis = |p: &&zlo_client::mission::MapProfile| p.profile_id == "thesis";
        store
            .map
            .profiles
            .iter()
            .find(thesis)
            .map(|p| p.settled_count)
    };
    let before = count(&store).expect("thesis");
    let request = store.settle("thesis-ch3", NOW).expect("read work settles");
    assert!(request.settle);
    assert_eq!(request.thread_ids.len(), 4, "the lead and its three tasks");
    assert!(store.project("thesis-ch3").is_none());
    assert_eq!(count(&store), Some(before + 1));

    let undo = store.undo_settle();
    let [undo] = undo.as_slice() else {
        panic!("one settle to undo: {undo:?}");
    };
    assert!(!undo.settle);
    assert!(store.project("thesis-ch3").is_some(), "it is back");
    assert_eq!(count(&store), Some(before));
    assert!(store.undo_settle().is_empty());
}

#[test]
fn a_verb_lands_in_place_and_everything_else_asks_for_the_map() {
    let mut store = holding(fixtures::day());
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
    let doing = |store: &Store| store.task("zlo-layout").and_then(|t| t.live_verb.clone());
    assert!(!store.apply_hint(&verb(2, 5, "Editing layout.rs")));
    assert_eq!(doing(&store).as_deref(), Some("Editing layout.rs"));
    // An older verb that arrives late does not overwrite a newer one.
    store.apply_hint(&verb(3, 4, "Reading layout.rs"));
    assert_eq!(doing(&store).as_deref(), Some("Editing layout.rs"));
    assert!(store.apply_hint(&verb(9, 6, "Testing")), "a gap");
    for kind in [
        MissionHintKind::Structure,
        MissionHintKind::Attention,
        MissionHintKind::Outcome,
    ] {
        let hint = MissionHintEvent {
            revision: 4,
            kind,
            thread_ids: Vec::new(),
            live_verb: None,
            present: None,
        };
        assert!(store.apply_hint(&hint), "{kind:?} must refetch");
    }
    // A gateway that restarted counts from the start: its map is the news.
    store.map.revision = 5;
    store.replace(MissionMap {
        revision: 1,
        ..MissionMap::default()
    });
    assert!(store.map.profiles.is_empty());
}
