//! A project leaving the map: its moon is drawn into its planet, which takes
//! it with a short swell; then the passing line with the way back, "Settle
//! all read", the timer's settle and undo.

use std::time::{Duration, Instant};

use rune::Tx;
use zlo_client::mission::MissionSettleRequest;

use super::model::NodeId;
use super::{TOAST_TIME, Toast, live, relayout, sheet};
use crate::state::State;

/// How long the moon takes home (`Rig` flies it while `settling` holds).
const SETTLE_TIME: Duration = Duration::from_millis(520);

/// Settle a read project: it goes home into its planet, then leaves the map.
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
    s.mission.settling = Some((project_id.to_string(), Instant::now() + SETTLE_TIME));
    tx.wake_after(SETTLE_TIME);
    s.mission.drawer = None;
}

/// Take the settling project off the map, tell its gateway, and say so
/// above the bar with the way back.
pub(super) fn finish_settle(s: &mut State) -> bool {
    let Some((project_id, _)) = s.mission.settling.take() else {
        return false;
    };
    let home = s
        .mission
        .sky
        .moon(&project_id)
        .map(|(planet, _)| planet.profile_id.clone());
    s.mission.store.next_batch();
    let settled = settle_now(s, &project_id).is_some();
    if let Some(home) = home.filter(|_| settled) {
        s.mission.rig.hit(&home);
    }
    settled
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
    // Off the map it no longer says which computers it and its tasks are on.
    let on = computers(s, project_id);
    let request = s.mission.store.settle(project_id, now)?;
    let undo = s.mission.store.last_settled() == Some(title.as_str());
    tell(s, request, &on);
    // Its sheet goes with it.
    if s.mission.selected == Some(NodeId::Project(project_id.to_string()))
        || s.mission.sheet.as_ref().is_some_and(|x| x.thread == thread)
    {
        sheet::close(s);
    }
    s.mission.drawer = None;
    s.prefs.mission_slots.remove(project_id);
    relayout(s);
    let m = &mut s.mission;
    m.dropped.clear();
    m.toast = Some(Toast {
        text: format!("Settled '{title}'"),
        undo,
        retry: None,
        until: (!s.fixture).then(|| Instant::now() + TOAST_TIME),
    });
    Some(title)
}

/// Where a project's threads run: those on another computer than the
/// project itself were handed over.
fn computers(s: &State, project_id: &str) -> Vec<(String, live::Who)> {
    let Some(project) = s.mission.store.project(project_id) else {
        return Vec::new();
    };
    let tasks = project.tasks.iter().map(|t| &t.thread_id);
    std::iter::once(&project.lead_thread_id)
        .chain(tasks)
        .map(|id| (id.clone(), live::runs_on(s, id)))
        .collect()
}

/// Send `request` to every computer that has a part of it.
fn tell(s: &mut State, request: MissionSettleRequest, on: &[(String, live::Who)]) {
    let settle = request.settle;
    let mut parts: Vec<(live::Who, Vec<String>)> = Vec::new();
    for id in request.thread_ids {
        let who = on.iter().find(|(thread, _)| *thread == id);
        let who = who.and_then(|(_, who)| who.clone());
        match parts.iter_mut().find(|(w, _)| *w == who) {
            Some((_, ids)) => ids.push(id),
            None => parts.push((who, vec![id])),
        }
    }
    for (who, thread_ids) in parts {
        live::remember(s, &who, thread_ids.clone());
        let part = MissionSettleRequest { thread_ids, settle };
        live::send(s, live::Request::Settle(part));
    }
}

/// "Settle all read": every finished, read project of a profile at once.
pub fn settle_all_read(s: &mut State, profile_id: &str, tx: &mut Tx) {
    let ids = s.mission.store.settleable(profile_id);
    settle_these(s, &ids, tx);
}

/// Settle several projects in one go, undone in one go. Those that may not
/// settle stay. How many went.
pub(super) fn settle_these(s: &mut State, ids: &[String], tx: &mut Tx) -> usize {
    tx.animated();
    finish_settle(s);
    s.mission.store.next_batch();
    let homes: Vec<String> = ids
        .iter()
        .filter_map(|id| {
            let home = s.mission.store.locate(id)?.0.profile_id.clone();
            settle_now(s, id).map(|_| home)
        })
        .collect();
    let count = homes.len();
    for home in homes {
        s.mission.rig.hit(&home);
    }
    if count > 1
        && let Some(toast) = s.mission.toast.as_mut()
    {
        toast.text = format!("Settled {count} read projects");
    }
    tx.wake_after(TOAST_TIME);
    count
}

/// The timer's settle: a read, finished project whose hours are up.
pub(super) fn settle_due(s: &mut State, project_id: &str) -> bool {
    finish_settle(s);
    s.mission.store.next_batch();
    settle_now(s, project_id).is_some()
}

/// Take back what was done last (`mod+z`, the toast's Undo).
pub fn undo(s: &mut State, tx: &mut Tx) -> bool {
    super::ahead::undo(s, tx) || undo_settle(s, tx)
}

/// Put the last settled project back (`mod+z`, the toast's Undo). One still
/// on its way home turns round: nobody was told of it yet.
pub(super) fn undo_settle(s: &mut State, tx: &mut Tx) -> bool {
    if s.mission.settling.take().is_some() {
        tx.animated();
        return true;
    }
    let back = s.mission.store.undo_settle();
    if back.is_empty() {
        return false;
    }
    tx.animated();
    // Each to the computer it is on, and its tasks to theirs.
    for request in back {
        let lead = request.thread_ids.first().cloned().unwrap_or_default();
        let on = computers(s, &lead);
        tell(s, request, &on);
    }
    s.mission.toast = None;
    relayout(s);
    true
}
