//! What each linked computer runs for this one: its tasks under way, the
//! machines it keeps between sends (a cloud's sessions) and what they cost.
//! Read when the Computers page loads its links; a computer that keeps no
//! such list (a plain ZLO) answers a refusal and simply shows none. Nothing
//! here draws (`pages::link_tasks`).

use std::collections::{HashMap, HashSet};

use zlo_client::peer::PeerLinkTaskList;

use crate::jobs;
use crate::state::State;

#[derive(Default)]
pub struct LinkTasksState {
    /// Per environment id: its list, or why it could not be read. A computer
    /// with no list is absent.
    pub lists: HashMap<String, Result<PeerLinkTaskList, String>>,
    /// Environments being read now.
    loading: HashSet<String>,
    /// `(environment, task)` being ended.
    pub ending: Option<(String, String)>,
}

/// Read every usable link's list (the Computers page opened, or the links
/// were read again).
pub fn load_all(s: &mut State) {
    let envs: Vec<String> = match &s.remote.linked.links {
        Some(Ok(links)) => links
            .iter()
            .filter(|l| !l.revoked)
            .map(|l| l.environment_id.clone())
            .collect(),
        _ => return,
    };
    s.remote.link_tasks.lists.retain(|env, _| envs.contains(env));
    for env in envs {
        load(s, env);
    }
}

pub fn load(s: &mut State, env: String) {
    if s.rt.backend.is_none() || !s.remote.link_tasks.loading.insert(env.clone()) {
        return;
    }
    let asked = env.clone();
    jobs::run(
        s,
        "link tasks",
        move |c| async move { c.link_tasks(&asked).await },
        move |s, result, _| {
            let t = &mut s.remote.link_tasks;
            t.loading.remove(&env);
            match result {
                Ok(list) => {
                    t.lists.insert(env, Ok(list));
                }
                // A computer without a list (a plain ZLO, an older one): show
                // nothing rather than an error under every link.
                Err(e) if keeps_no_list(&e) => {
                    t.lists.remove(&env);
                }
                Err(e) => {
                    t.lists.insert(env, Err(e.to_string()));
                }
            }
        },
    );
}

/// The answers that mean "this computer keeps no such list".
fn keeps_no_list(e: &zlo_client::ClientError) -> bool {
    e.is_not_found()
        || matches!(e, zlo_client::ClientError::Refused { code, .. }
            if code == "unsupported" || code == "not_supported" || code == "unknown_action")
}

/// Stop a task, or give up a kept machine, then read the list again.
pub fn end(s: &mut State, env: String, task: String) {
    if s.remote.link_tasks.ending.is_some() {
        return;
    }
    s.remote.link_tasks.ending = Some((env.clone(), task.clone()));
    let (e, t) = (env.clone(), task);
    jobs::run(
        s,
        "end link task",
        move |c| async move { c.end_link_task(&e, &t).await },
        move |s, result, _| {
            s.remote.link_tasks.ending = None;
            if let Err(e) = result {
                s.remote.linked.error = Some(e.to_string());
            }
            load(s, env);
        },
    );
}

/// One line for a row's cost: so far, and per hour while billed.
pub fn cost_line(cost: Option<f64>, per_minute: Option<f64>) -> Option<String> {
    let so_far = cost.map(|c| format!("${c:.2} so far"));
    let now = per_minute
        .filter(|m| *m > 0.)
        .map(|m| format!("${:.2}/h now", m * 60.));
    match (so_far, now) {
        (Some(a), Some(b)) => Some(format!("{a} · {b}")),
        (a, b) => a.or(b),
    }
}

/// What a row's button says: a task under way stops, a kept machine ends,
/// a finished task has none.
pub fn end_label(kind: &str, live: bool) -> Option<&'static str> {
    match (kind, live) {
        ("session", _) => Some("End"),
        (_, true) => Some("Stop"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn costs_read_plainly() {
        assert_eq!(
            cost_line(Some(0.1234), Some(0.004)).as_deref(),
            Some("$0.12 so far · $0.24/h now")
        );
        assert_eq!(cost_line(Some(1.), Some(0.)).as_deref(), Some("$1.00 so far"));
        assert_eq!(cost_line(None, None), None);
    }

    #[test]
    fn only_running_tasks_and_kept_machines_can_be_ended() {
        assert_eq!(end_label("session", false), Some("End"));
        assert_eq!(end_label("task", true), Some("Stop"));
        assert_eq!(end_label("task", false), None);
    }

    #[test]
    fn a_list_reads_from_the_other_computers_words() {
        let list: PeerLinkTaskList = serde_json::from_value(serde_json::json!({
            "items": [{
                "taskId": "k1", "kind": "session", "title": "Fix the parser",
                "label": "Idle, sleeps in 6 min", "state": "idle",
                "machineLabel": "4 vCPU / 8 GB", "costUSD": 0.31, "usdPerMinute": 0.0049,
                "live": false, "repo": "o/r", "branch": "verpin/fix", "turns": 2
            }],
            "spentUSD": 1.5
        }))
        .unwrap();
        assert_eq!(list.items[0].kind, "session");
        assert_eq!(list.spent_usd, Some(1.5));
    }
}
