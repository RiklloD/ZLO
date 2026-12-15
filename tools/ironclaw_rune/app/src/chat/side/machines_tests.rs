use zlo_client::inbox::InboxState;

use super::nested;

fn row(id: &str, parent: Option<&str>) -> zlo_client::inbox::InboxRow {
    let mut r = crate::workspace::fixtures::row(id, id, "default", InboxState::Working, 1);
    r.parent_thread_id = parent.map(Into::into);
    r
}

#[test]
fn subagents_sit_under_their_running_main_thread() {
    let rows = [
        row("kid-a", Some("main")),
        row("other", None),
        row("main", None),
        row("orphan", Some("idle-main")),
        row("grandkid", Some("kid-a")),
        row("kid-b", Some("main")),
    ];
    let refs: Vec<_> = rows.iter().collect();
    let got: Vec<(&str, usize)> = nested(&refs)
        .into_iter()
        .map(|(r, d)| (r.thread_id.as_str(), d))
        .collect();
    assert_eq!(
        got,
        vec![
            ("other", 0),
            ("main", 0),
            ("kid-a", 1),
            ("grandkid", 2),
            ("kid-b", 1),
            ("orphan", 0),
        ]
    );
}

#[test]
fn a_parent_cycle_still_shows_every_row() {
    let rows = [row("a", Some("b")), row("b", Some("a"))];
    let refs: Vec<_> = rows.iter().collect();
    assert_eq!(nested(&refs).len(), 2);
}

mod tab {
    use rune::{Env, Runtime};

    use super::super::{Step, fleet, open_key, running_count, status, step_of};
    use crate::chat::side::fixtures;
    use crate::pages::computers::fixtures::{MINI, OLD, STUDIO};
    use crate::state::State;

    fn fleet_state() -> State {
        let mut s = crate::chat::fixtures::test_state();
        fixtures::machines(&mut s);
        // The fixture's unpaired computers would raise the "is on your
        // tailnet" toast over the line; these tests press the line.
        s.prefs.tailnet_offer_dismissed = s
            .remote
            .page
            .discovery
            .iter()
            .flat_map(|d| d.found.iter())
            .map(|f| f.descriptor.environment_id.clone())
            .collect();
        s
    }

    fn runtime(s: State) -> Runtime<State> {
        let mut rt = Runtime::new(s, crate::view, (1100., 860.), Env::new(true, 1.));
        settle(&mut rt);
        rt
    }

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..60 {
            rt.frame(1. / 60.);
        }
    }

    /// Press a station's head on its name, clear of its button.
    fn press(rt: &mut Runtime<State>, key: &str) {
        let (r, _) = rt
            .presented(key)
            .unwrap_or_else(|| panic!("{key} is not on screen"));
        let (x, y) = (r[0] + 70., r[1] + r[3] / 2.);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }

    fn open(rt: &mut Runtime<State>) -> Option<String> {
        let mut out = None;
        rt.update(|s, _| out = open_key(s, &fleet(s)));
        out
    }

    #[test]
    fn every_computer_is_on_the_line_with_what_zlo_knows_of_it() {
        let s = fleet_state();
        let fleet = fleet(&s);
        let labels: Vec<&str> = fleet.iter().map(|m| m.label.as_str()).collect();
        let me = crate::system::this_computer_label();
        assert_eq!(labels, [me.as_str(), "Studio", "Mac mini", "Old laptop"]);
        // This Mac's own threads, and Studio's from its peer connection.
        assert_eq!(fleet[0].running().len(), 5);
        assert_eq!(fleet[0].needs(), 1);
        assert_eq!(fleet[1].running().len(), 1);
        assert_eq!(fleet[1].unread, 2);
        // No list from a computer ZLO is not connected to.
        assert!(!fleet[2].known() && !fleet[3].known());
        let steps: Vec<_> = fleet.iter().map(step_of).collect();
        assert_eq!(
            steps,
            [None, Some(Step::Switch), Some(Step::Wake), Some(Step::Fix)]
        );
        assert_eq!(running_count(&s), Some(6));
        assert_eq!(status(&s), ("4 computers · 6 running".to_string(), true));
    }

    #[test]
    fn the_day_strip_counts_threads_by_the_hour_they_were_last_active() {
        let s = fleet_state();
        let fleet = fleet(&s);
        let now = chrono::Utc::now().timestamp_millis();
        let pulse = fleet[1].pulse(now);
        // Studio: one working now, 20 min ago; 64 and 70 min; four ~7 h ago.
        assert_eq!(pulse[23], 2);
        assert_eq!(pulse[22], 2);
        assert_eq!(pulse.iter().sum::<usize>(), 8);
        assert_eq!(
            fleet[1]
                .recent(3)
                .iter()
                .map(|r| r.thread_id.as_str())
                .collect::<Vec<_>>(),
            ["s-old-0", "s-old-1", "s-old-2"]
        );
    }

    #[test]
    fn one_station_is_open_and_a_press_on_its_head_moves_or_folds_it() {
        let mut rt = runtime(fleet_state());
        assert_eq!(open(&mut rt).as_deref(), Some("this-mac"), "in use is open");
        assert!(rt.presented("machine-detail-this-mac").is_some());
        press(&mut rt, &format!("machine-{STUDIO}"));
        assert_eq!(open(&mut rt).as_deref(), Some(STUDIO));
        assert!(rt.presented(&format!("machine-detail-{STUDIO}")).is_some());
        assert!(rt.presented("machine-detail-this-mac").is_none());
        // Its own threads are listed, each a way into that computer.
        assert!(
            rt.presented(&format!("machine-thread-{STUDIO}-s-work"))
                .is_some()
        );
        press(&mut rt, &format!("machine-{STUDIO}"));
        assert_eq!(open(&mut rt), None, "a second press folds it");
        // A computer ZLO cannot see into says why, and offers the way out.
        press(&mut rt, &format!("machine-{OLD}"));
        assert!(rt.presented(&format!("machine-detail-{OLD}")).is_some());
        assert!(rt.presented(&format!("machine-step-{MINI}")).is_some());
    }

    #[test]
    fn one_mac_alone_still_has_a_line_and_adding_another_is_the_computer_tabs() {
        let mut s = crate::chat::fixtures::test_state();
        fixtures::machines_solo(&mut s);
        assert_eq!(
            status(&s),
            (
                format!("{} · idle", crate::system::this_computer_label()),
                false
            )
        );
        let rt = runtime(s);
        for key in [
            "machines-origin",
            "machine-detail-this-mac",
            "machine-link-verpin-cloud",
        ] {
            assert!(rt.presented(key).is_some(), "{key} is drawn");
        }
        assert!(rt.presented("machines-add").is_none());
    }

    #[test]
    fn a_thread_stamped_by_a_clock_ahead_of_this_one_counts_as_now() {
        let mut s = fleet_state();
        let now = chrono::Utc::now().timestamp_millis();
        s.workspace.inbox.list.rows[0].last_activity_at = now + 90_000;
        let fleet = fleet(&s);
        let total: usize = fleet[0].pulse(now).iter().sum();
        assert_eq!(total, 16, "none of This Mac's threads is dropped");
    }

    #[test]
    fn links_read_from_one_computer_do_not_follow_a_switch_to_another() {
        let mut s = fleet_state();
        assert!(s.remote.linked.links.is_some());
        s.remote.linked.loading = true;
        crate::remote::connect::reset_for_switch(&mut s);
        assert!(s.remote.linked.links.is_none());
        assert!(!s.remote.linked.loading, "the next load is not held back");
    }
}

/// The Agents tab's switch between this thread's family and the map.
mod scope {
    use rune::{Env, Runtime};

    use crate::chat::side::agents::{self, Scope};
    use crate::chat::side::fixtures;
    use crate::state::State;

    fn runtime(s: State) -> Runtime<State> {
        let mut rt = Runtime::new(s, crate::view, (1100., 860.), Env::new(true, 1.));
        settle(&mut rt);
        rt
    }

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..60 {
            rt.frame(1. / 60.);
        }
    }

    #[test]
    fn a_conversation_without_subagents_shows_every_computer() {
        let mut s = crate::chat::fixtures::test_state();
        fixtures::machines_solo(&mut s);
        s.workspace.agents.scope = None;
        assert_eq!(agents::scope(&s), Scope::Everywhere);
        let rt = runtime(s);
        assert!(
            rt.presented("agents-scope").is_some(),
            "the switch is drawn"
        );
        assert!(rt.presented("machines-origin").is_some());
        assert!(rt.presented("agents-fork-empty").is_none());
    }

    #[test]
    fn a_conversation_with_subagents_shows_its_family_until_everywhere_is_picked() {
        let mut s = crate::chat::fixtures::test_state();
        fixtures::agents(&mut s);
        assert_eq!(agents::scope(&s), Scope::Thread);
        let mut rt = runtime(s);
        assert!(rt.presented("agents-progress").is_some());
        assert!(rt.presented("machines-origin").is_none());
        rt.update(|s, _| s.workspace.agents.scope = Some(Scope::Everywhere));
        settle(&mut rt);
        assert!(rt.presented("machines-origin").is_some());
        assert!(rt.presented("agents-progress").is_none());
        // The pick is for this conversation's family: another one starts over.
        rt.update(|s, _| {
            assert!(agents::everywhere(s));
            crate::workspace::open_thread(s, "t2".into());
            agents::sync_trail(s);
            assert_eq!(s.workspace.agents.scope, None);
        });
    }
}
