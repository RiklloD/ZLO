//! What each linked computer runs for this one: its tasks under way, the
//! machines it keeps between sends (a cloud's sessions) and what they cost.
//! Read when the Computers page loads its links; a computer that keeps no
//! such list (a plain ZLO) answers a refusal and simply shows none. Nothing
//! here draws (`pages::link_tasks`).

use std::collections::{HashMap, HashSet};

use rune::TextEdit;
use zlo_client::peer::{PeerLinkLimits, PeerLinkLimitsChange, PeerLinkTaskList};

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
    /// Per environment: its limits (largest machine, spend cap), when it has any.
    pub limits: HashMap<String, PeerLinkLimits>,
    /// The spend-cap box per environment, as typed.
    pub cap_inputs: HashMap<String, TextEdit>,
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
    s.remote.link_tasks.limits.retain(|env, _| envs.contains(env));
    for env in envs {
        load(s, env.clone());
        load_limits(s, env);
    }
}

fn load_limits(s: &mut State, env: String) {
    if s.rt.backend.is_none() {
        return;
    }
    let asked = env.clone();
    jobs::run(
        s,
        "link limits",
        move |c| async move { c.link_limits(&asked).await },
        move |s, result, _| match result {
            Ok(limits) => set_limits(s, env, limits),
            // A computer without limits (a plain ZLO): nothing to show
            Err(_) => {
                s.remote.link_tasks.limits.remove(&env);
            }
        },
    );
}

fn set_limits(s: &mut State, env: String, limits: PeerLinkLimits) {
    let t = &mut s.remote.link_tasks;
    t.cap_inputs.insert(
        env.clone(),
        TextEdit::new(limits.cap_usd.map(|c| format!("{c:.2}")).unwrap_or_default()),
    );
    t.limits.insert(env, limits);
}

/// The next largest-machine choice after `current`: any → smallest → … → largest → any.
pub fn next_max(current: Option<&str>, machines: &[String]) -> String {
    match current.and_then(|c| machines.iter().position(|m| m == c)) {
        None => machines.first().cloned().unwrap_or_else(|| "any".into()),
        Some(i) if i + 1 < machines.len() => machines[i + 1].clone(),
        Some(_) => "any".into(),
    }
}

/// The cap box as dollars: `Some(0.0)` lifts the cap, `None` is not a number.
pub fn cap_of(text: &str) -> Option<f64> {
    let t = text.trim().trim_start_matches('$');
    if t.is_empty() || t.eq_ignore_ascii_case("none") {
        return Some(0.0);
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

/// Change a link's limits, then show what it answered.
pub fn change_limits(s: &mut State, env: String, change: PeerLinkLimitsChange) {
    let e = env.clone();
    jobs::run(
        s,
        "set link limits",
        move |c| async move { c.set_link_limits(&e, &change).await },
        move |s, result, _| match result {
            Ok(limits) => set_limits(s, env, limits),
            Err(e) => s.remote.linked.error = Some(e.to_string()),
        },
    );
}

/// The cap box's value saved (Enter or Save).
pub fn save_cap(s: &mut State, env: String) {
    let text = s
        .remote
        .link_tasks
        .cap_inputs
        .get(&env)
        .map(|t| t.text.clone())
        .unwrap_or_default();
    match cap_of(&text) {
        Some(cap) => change_limits(
            s,
            env,
            PeerLinkLimitsChange {
                max_machine: None,
                cap_usd: Some(cap),
            },
        ),
        None => {
            s.remote.linked.error =
                Some("The spend cap is a dollar amount, or empty for none.".into())
        }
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
    fn the_largest_machine_cycles_and_the_cap_reads_as_dollars() {
        let sizes: Vec<String> = ["standard", "large", "xlarge", "max"].map(String::from).into();
        assert_eq!(next_max(None, &sizes), "standard");
        assert_eq!(next_max(Some("large"), &sizes), "xlarge");
        assert_eq!(next_max(Some("max"), &sizes), "any");
        assert_eq!(cap_of("$5"), Some(5.0));
        assert_eq!(cap_of(""), Some(0.0));
        assert_eq!(cap_of("none"), Some(0.0));
        assert_eq!(cap_of("five"), None);
        assert_eq!(cap_of("-1"), None);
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
