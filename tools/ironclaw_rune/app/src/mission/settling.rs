//! A project leaving the map: finished work drawn back into its core (the
//! project and its tasks accelerate in along their links, and the core
//! takes them with a short swell as they land, while its count of settled
//! work gains a notch), the toast with the way back, "Settle all read",
//! the timer's settle and undo.

use std::time::Instant;

use rune::Tx;

use super::model::NodeId;
use super::{TOAST_TIME, Toast, all_nodes, live, motion, refit, relayout, restructure, sheet};
use crate::state::State;

/// Settle a read project: it is drawn into its core, then leaves the map.
pub fn settle(s: &mut State, project_id: &str, tx: &mut Tx) {
    if !s.mission.store.can_settle(project_id) {
        return;
    }
    // One at a time: a settle already on its way lands first.
    finish_settle(s);
    if crate::design::look::motion_reduced() {
        s.mission.settling = Some((project_id.to_string(), Instant::now()));
        finish_settle(s);
        return;
    }
    // The project and its tasks are drawn into the core together, each
    // along its own way in, and the core takes them as they land.
    let flight = s.mission.placed.profiles.iter().find_map(|pp| {
        let pj = pp.projects.iter().find(|pj| pj.project_id == project_id)?;
        let to_core = |pos: [f32; 2]| [pp.center[0] - pos[0], pp.center[1] - pos[1]];
        let mut ids = vec![(NodeId::Project(pj.project_id.clone()), to_core(pj.pos))];
        ids.extend(
            pj.tasks
                .iter()
                .map(|t| (NodeId::Task(t.thread_id.clone()), to_core(t.pos))),
        );
        Some((pp.center, ids))
    });
    if let Some((core, ids)) = flight {
        let now = Instant::now();
        // The hit is a deadline `poll` keeps.
        s.mission.motion.settle(&ids, core, now);
    }
    s.mission.settling = Some((project_id.to_string(), Instant::now() + motion::SETTLE_TIME));
    tx.wake_after(motion::SETTLE_TIME);
    s.mission.drawer = None;
}

/// Take the settling project off the map, tell its gateway, and say so
/// above the bar with the way back.
pub(super) fn finish_settle(s: &mut State) -> bool {
    let Some((project_id, _)) = s.mission.settling.take() else {
        return false;
    };
    settle_now(s, &project_id).is_some()
}

/// Settle without the flight (the timer, "Settle all read"). Returns the
/// settled project's title.
fn settle_now(s: &mut State, project_id: &str) -> Option<String> {
    let title = s.mission.store.project(project_id)?.title.clone();
    let thread = s
        .mission
        .store
        .project(project_id)
        .map(|p| p.lead_thread_id.clone());
    let now = s.mission.now_ms();
    let request = s.mission.store.settle(project_id, now)?;
    let undo = s.mission.store.last_settled() == Some(title.as_str());
    live::send(s, live::Request::Settle(request));
    // Its sheet goes with it.
    if s.mission.selected == Some(NodeId::Project(project_id.to_string()))
        || s.mission.sheet.as_ref().is_some_and(|x| x.thread == thread)
    {
        sheet::close(s);
        if s.mission.focus.is_some() {
            refit(s, false);
        }
    }
    s.mission.drawer = None;
    s.prefs.mission_slots.remove(project_id);
    relayout(s);
    let m = &mut s.mission;
    m.motion.ensure(all_nodes(&m.placed));
    m.toast = Some(Toast {
        text: format!("Settled '{title}'"),
        undo,
        until: (!s.fixture).then(|| Instant::now() + TOAST_TIME),
    });
    Some(title)
}

/// "Settle all read": every finished, read project of a profile at once.
pub fn settle_all_read(s: &mut State, profile_id: &str, tx: &mut Tx) {
    tx.animated();
    finish_settle(s);
    let ids = s.mission.store.settleable(profile_id);
    let count = ids.iter().filter(|id| settle_now(s, id).is_some()).count();
    if count > 1
        && let Some(toast) = s.mission.toast.as_mut()
    {
        toast.text = format!("Settled {count} read projects");
    }
    tx.wake_after(TOAST_TIME);
}

/// The timer's settle: a read, finished project whose hours are up.
pub(super) fn settle_due(s: &mut State, project_id: &str) -> bool {
    finish_settle(s);
    settle_now(s, project_id).is_some()
}

/// Put the last settled project back (`mod+z`, the toast's Undo).
pub fn undo_settle(s: &mut State, tx: &mut Tx) -> bool {
    let Some(request) = s.mission.store.undo_settle() else {
        return false;
    };
    tx.animated();
    live::send(s, live::Request::Settle(request));
    s.mission.toast = None;
    restructure(s, tx, |_| {});
    true
}
