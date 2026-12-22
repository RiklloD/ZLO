//! Who is at work, computer by computer. Two sources, put together by
//! thread: each computer's own list of threads (which knows every subagent,
//! its engine and how long it has run) and the garden's map (which knows
//! what a thread is doing this second, and what it asks).

use std::collections::HashSet;

use zlo_client::inbox::{InboxEngine, InboxRow, InboxStatus};
use zlo_client::mission::{MapEnvironment, MapProjectState, MapTaskState};

use crate::chat::side::machines::{self, Machine};
use crate::mission::sky::Sign;
use crate::mission::{phrase, words};
use crate::remote::EnvState;
use crate::state::State;

/// How far back "finished" looks, and how much of it is listed.
const LATELY_MS: i64 = 24 * 3_600_000;
const LATELY: usize = 4;

/// One agent.
#[derive(Clone, Debug, PartialEq)]
pub struct Agent {
    pub id: String,
    pub title: String,
    pub profile_id: String,
    /// Who sent it, when that one is known.
    pub parent: Option<String>,
    /// How deep under the agent that sent it: 0 is one the person started.
    pub depth: usize,
    /// What its logo is looked up by.
    pub engine: Vec<String>,
    /// What it is doing, or what it asks.
    pub doing: Option<String>,
    /// When it began, or when it ended.
    pub since: Option<i64>,
    pub sign: Sign,
}

/// One computer and who is on it.
pub struct Crew {
    pub key: String,
    pub label: String,
    pub state: EnvState,
    /// Its threads are known: with none at work, it is calm.
    pub known: bool,
    pub at_work: Vec<Agent>,
    pub finished: Vec<Agent>,
}

fn engine(e: Option<&InboxEngine>) -> Vec<String> {
    let Some(e) = e else { return Vec::new() };
    [
        e.provider.as_deref(),
        Some(e.runtime_id.as_str()),
        e.model.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter(|id| !id.is_empty())
    .map(str::to_string)
    .collect()
}

/// Whether a thread is somebody's work: not Nova's own talk, and not one
/// that went on elsewhere.
fn counts(row: &InboxRow) -> bool {
    row.profile_id != crate::mission::bar::NOVA && row.moved_to.is_none()
}

fn of_row(s: &State, row: &InboxRow, depth: usize, sign: Sign) -> Agent {
    let map = &s.mission.store;
    let asked = map
        .map
        .attention
        .iter()
        .find(|a| a.thread_id == row.thread_id)
        .map(|a| words::brief(&a.question));
    let verb = match map.task(&row.thread_id) {
        Some(task) => task.live_verb.as_deref(),
        None => map
            .locate(&row.thread_id)
            .and_then(|(_, project)| project.live_verb.as_deref()),
    };
    let doing = match sign {
        Sign::Asks => asked.or_else(|| Some("Waiting on you".into())),
        Sign::Working if row.status == Some(InboxStatus::Background) => {
            Some("Waiting for its helpers".into())
        }
        Sign::Working => verb.map(words::doing),
        _ => None,
    };
    Agent {
        id: row.thread_id.clone(),
        title: crate::workspace::inbox::title_of(row).to_string(),
        profile_id: row.profile_id.clone(),
        parent: row.parent_thread_id.clone(),
        depth: depth.min(2),
        engine: engine(row.engines.first()),
        doing: doing.filter(|d| !d.is_empty()),
        since: match sign {
            Sign::Asks | Sign::Working => row.working_since,
            _ => Some(row.last_activity_at),
        },
        sign,
    }
}

/// What the map says is at work, with the computer it is on; `None` is the
/// one in use.
fn on_the_map(s: &State) -> Vec<(Option<&MapEnvironment>, Agent)> {
    let map = &s.mission.store.map;
    let mut out = Vec::new();
    for profile in &map.profiles {
        for project in &profile.projects {
            let leads =
                project.working_since.is_some() || project.state == MapProjectState::Planning;
            if leads {
                out.push((
                    project.runs_on.as_ref(),
                    Agent {
                        id: project.lead_thread_id.clone(),
                        title: project.title.clone(),
                        profile_id: profile.profile_id.clone(),
                        parent: None,
                        depth: 0,
                        engine: engine(Some(&project.engine)),
                        doing: project.live_verb.as_deref().map(words::doing),
                        since: project.working_since,
                        sign: Sign::Working,
                    },
                ));
            }
            for task in &project.tasks {
                let sign = match task.state {
                    MapTaskState::Working => Sign::Working,
                    MapTaskState::NeedsYou => Sign::Asks,
                    _ => continue,
                };
                let asked = map.attention.iter().find(|a| a.thread_id == task.thread_id);
                out.push((
                    task.runs_on.as_ref(),
                    Agent {
                        id: task.thread_id.clone(),
                        title: task.title.clone(),
                        profile_id: profile.profile_id.clone(),
                        parent: Some(project.lead_thread_id.clone()),
                        depth: usize::from(leads),
                        engine: engine(Some(&task.engine)),
                        doing: match sign {
                            Sign::Asks => asked.map(|a| words::brief(&a.question)),
                            _ => task.live_verb.as_deref().map(words::doing),
                        },
                        since: match sign {
                            Sign::Asks => asked.map(|a| a.raised_at),
                            _ => task.working_since,
                        },
                        sign,
                    },
                ));
            }
        }
    }
    out
}

fn crew(s: &State, m: &Machine<'_>, now: i64) -> Crew {
    let running: Vec<&InboxRow> = m.running().into_iter().filter(|r| counts(r)).collect();
    let at_work = machines::nested(&running)
        .into_iter()
        .map(|(row, depth)| {
            let sign = match m.status(&row.thread_id) {
                Some(InboxStatus::NeedsInput) => Sign::Asks,
                _ => Sign::Working,
            };
            of_row(s, row, depth, sign)
        })
        .collect();
    let finished = m
        .recent(24)
        .into_iter()
        .filter(|r| counts(r) && now - r.last_activity_at < LATELY_MS)
        .filter_map(|r| {
            let sign = match m.status(&r.thread_id) {
                Some(InboxStatus::Done) => Sign::News,
                Some(InboxStatus::Failed | InboxStatus::Interrupted) => Sign::Broken,
                Some(InboxStatus::Limited | InboxStatus::Woke | InboxStatus::Stopped) => {
                    return None;
                }
                _ => Sign::Still,
            };
            Some(of_row(s, r, 0, sign))
        })
        .take(LATELY)
        .collect();
    Crew {
        key: m.key.clone(),
        label: m.label.clone(),
        state: m.state.clone(),
        known: m.known(),
        at_work,
        finished,
    }
}

/// Every computer, the one in use first, each with who is on it.
pub fn crews(s: &State) -> Vec<Crew> {
    let now = s.mission.now_ms();
    let fleet = machines::fleet(s);
    let mut out: Vec<Crew> = fleet.iter().map(|m| crew(s, m, now)).collect();
    let here = fleet.iter().position(|m| m.in_use);
    let mut known: HashSet<String> = out
        .iter()
        .flat_map(|c| c.at_work.iter().map(|a| a.id.clone()))
        .collect();
    for (env, agent) in on_the_map(s) {
        if agent.id.starts_with("starting:") || !known.insert(agent.id.clone()) {
            continue;
        }
        let at = match env {
            None => here,
            Some(env) => out.iter().position(|c| c.key == env.environment_id),
        };
        let at = at.unwrap_or_else(|| {
            // Linked to that computer, but not added in this app.
            out.push(Crew {
                key: env.map_or_else(String::new, |e| e.environment_id.clone()),
                label: env.map_or_else(|| crate::remote::computer_label(s), |e| e.label.clone()),
                state: match env {
                    Some(e) if !e.reachable => EnvState::Asleep,
                    _ => EnvState::Connected,
                },
                known: true,
                at_work: Vec::new(),
                finished: Vec::new(),
            });
            out.len() - 1
        });
        let list = &mut out[at].at_work;
        // Under the one that sent it, when that one is listed.
        let under = agent
            .parent
            .as_ref()
            .and_then(|id| list.iter().position(|a| &a.id == id));
        match under {
            Some(i) => {
                let depth = list[i].depth + 1;
                let past = list[i + 1..]
                    .iter()
                    .take_while(|a| a.depth >= depth)
                    .count();
                let agent = Agent {
                    depth: depth.min(2),
                    ..agent
                };
                list.insert(i + 1 + past, agent);
            }
            None => list.push(Agent { depth: 0, ..agent }),
        }
    }
    if let Some(here) = here.filter(|i| *i > 0) {
        let crew = out.remove(here);
        out.insert(0, crew);
    }
    out
}

impl Crew {
    /// It answers: who is listed on it is at work now, not when it was last
    /// heard of.
    pub fn answers(&self) -> bool {
        matches!(self.state, EnvState::Connected)
    }
}

/// Who is on `key`.
pub fn on<'a>(crews: &'a [Crew], key: &str) -> &'a [Agent] {
    crews
        .iter()
        .find(|c| c.key == key)
        .map_or(&[], |c| c.at_work.as_slice())
}

/// How many are at it, and how many of them only the person can help on:
/// "Five agents at work", "Five agents, two need you".
pub fn told<'a>(agents: impl Iterator<Item = &'a Agent>) -> Option<String> {
    let (mut all, mut waiting) = (0, 0);
    for agent in agents {
        all += 1;
        waiting += usize::from(agent.sign == Sign::Asks);
    }
    let many = phrase::capital(&phrase::count(all));
    Some(match (all, waiting) {
        (0, _) => return None,
        (1, 0) => "One agent at work".into(),
        (1, _) => "One agent needs you".into(),
        (_, 0) => format!("{many} agents at work"),
        (all, waiting) if all == waiting => format!("{many} agents need you"),
        (_, 1) => format!("{many} agents, one needs you"),
        (_, waiting) => format!("{many} agents, {} need you", phrase::count(waiting)),
    })
}
