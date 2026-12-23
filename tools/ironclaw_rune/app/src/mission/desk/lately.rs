//! Lately: what came of the last things done, one line for each project,
//! under everything that goes on. It is what a person coming back in the
//! morning wants to know when nothing waits: read already or put away, the
//! work is still said.

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Local, TimeZone};
use rune::{El, Tx, col, row, text};
use zlo_client::mission::{
    CodeChange, MadeFile, MapProjectState, MapTaskState, MissionLedgerRequest, MissionLedgerRow,
    OutcomeSource,
};

use super::parts;
use crate::chat::side::machines;
use crate::design::motion;
use crate::mission::model::NodeId;
use crate::mission::{changes, made, optics, pane, words};
use crate::remote::EnvState;
use crate::state::State;

/// The planet at a row's start.
const BALL: f32 = 14.;
/// How many are listed, and how many of each computer's settled work are
/// asked for to find them.
const SHOWN: usize = 6;
const PAGE: u32 = 12;
/// How far back lately goes.
const SPAN_MS: i64 = 8 * 24 * 3_600_000;

/// The newest settled work, by computer.
#[derive(Default)]
pub struct Lately {
    pub settled: BTreeMap<String, Vec<MissionLedgerRow>>,
    /// How much was settled when it was read.
    count: Option<u64>,
}

/// Where a line leads.
#[derive(Clone, Debug, PartialEq)]
pub enum Way {
    /// It is in the garden.
    Node(NodeId),
    /// It is settled.
    Past(Box<MissionLedgerRow>),
}

/// One thing that was done.
#[derive(Clone, Debug, PartialEq)]
pub struct Done {
    pub thread: String,
    pub profile_id: String,
    pub title: String,
    pub said: String,
    pub at: i64,
    /// The documents its result hands over.
    pub made: Vec<MadeFile>,
    /// What it changed in the code.
    pub changed: Option<CodeChange>,
    pub way: Way,
}

fn settled_in_all(s: &State) -> u64 {
    let profiles = &s.mission.store.map.profiles;
    profiles.iter().map(|p| p.settled_count).sum()
}

/// Read every connected computer's newest settled work.
pub fn load(s: &mut State) {
    s.mission.desk.lately.count = Some(settled_in_all(s));
    let mine = s.onboarding.computer.key();
    let keys: Vec<String> = machines::fleet(s)
        .iter()
        .filter(|m| matches!(m.state, EnvState::Connected))
        .map(|m| m.key.clone())
        .collect();
    let settled = &mut s.mission.desk.lately.settled;
    settled.retain(|key, _| keys.contains(key));
    for key in keys {
        let request = MissionLedgerRequest {
            profile_id: None,
            query: None,
            cursor: None,
            limit: Some(PAGE),
        };
        let of = key.clone();
        let who = (key != mine).then(|| key.clone());
        super::ask(
            s,
            &key,
            move |c| async move { c.mission_ledger(&request).await },
            move |s, result, _| match result {
                Ok(page) => {
                    let threads = page.rows.iter().map(|r| r.thread_id.clone()).collect();
                    crate::mission::live::remember(s, &who, threads);
                    s.mission.desk.lately.settled.insert(of, page.rows);
                }
                // silent-ok: what is in the garden is still listed.
                Err(e) => tracing::debug!(error = %e, "settled work not read"),
            },
        );
    }
}

/// Something was settled since the list was read.
pub fn old(s: &State) -> bool {
    let count = s.mission.desk.lately.count;
    count.is_some_and(|count| count != settled_in_all(s))
}

/// What was done lately, the newest first: the newest result of each project,
/// where it left a word about itself.
pub fn all(s: &State) -> Vec<Done> {
    let now = s.mission.now_ms();
    let mut out: Vec<Done> = Vec::new();
    for profile in &s.mission.store.map.profiles {
        for project in &profile.projects {
            let mut done = Vec::new();
            let mut add = |id: NodeId, thread: &str, title: &str, said: Option<&str>, src, at| {
                let said = came(said, src);
                if !said.is_empty() {
                    // Its own, so that a press asks the thread that made it.
                    let made = made::of(s, &id).filter(|(by, _)| *by == thread);
                    let changed = changes::of(s, &id).filter(|(by, _)| *by == thread);
                    done.push(Done {
                        made: made.map_or_else(Vec::new, |(_, made)| made.to_vec()),
                        changed: changed.map(|(_, c)| c),
                        thread: thread.to_string(),
                        profile_id: profile.profile_id.clone(),
                        title: title.to_string(),
                        said,
                        at,
                        way: Way::Node(id),
                    });
                }
            };
            // One with something new is listed above, as that.
            if project.state == MapProjectState::CompleteRead {
                add(
                    NodeId::Project(project.project_id.clone()),
                    &project.lead_thread_id,
                    &project.title,
                    project.outcome.as_deref(),
                    project.outcome_source,
                    project.last_ended_at.unwrap_or(project.last_activity_at),
                );
            }
            for task in &project.tasks {
                if task.state == MapTaskState::Done {
                    add(
                        NodeId::Task(task.thread_id.clone()),
                        &task.thread_id,
                        &task.title,
                        task.outcome.as_deref(),
                        task.outcome_source,
                        task.last_activity_at,
                    );
                }
            }
            out.extend(done.into_iter().max_by_key(|d| d.at));
        }
    }
    let known: HashSet<String> = out.iter().map(|d| d.thread.clone()).collect();
    for row in s.mission.desk.lately.settled.values().flatten() {
        let said = came(row.outcome.as_deref(), row.outcome_source);
        if said.is_empty() || known.contains(&row.thread_id) {
            continue;
        }
        out.push(Done {
            thread: row.thread_id.clone(),
            profile_id: row.profile_id.clone(),
            title: row.title.clone(),
            said,
            at: row.last_activity_at,
            made: row.made.clone(),
            changed: row.changed,
            way: Way::Past(Box::new(row.clone())),
        });
    }
    out.retain(|d| now - d.at < SPAN_MS);
    out.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.thread.cmp(&b.thread)));
    out.dedup_by(|a, b| a.thread == b.thread);
    out.truncate(SHOWN);
    out
}

/// What came of it. Of what stopped, the reason alone: it is dealt with, and
/// what to do about it no longer matters.
fn came(said: Option<&str>, source: Option<OutcomeSource>) -> String {
    match (said, source) {
        (Some(why), Some(OutcomeSource::Error)) => words::told(why).0,
        (Some(said), _) => words::gist(said),
        (None, _) => String::new(),
    }
}

/// "07:26" today, else "Yesterday", "Sunday".
pub fn when(at: i64, now: i64) -> String {
    let local = |ms: i64| -> Option<DateTime<Local>> { Local.timestamp_millis_opt(ms).single() };
    let (Some(then), Some(today)) = (local(at), local(now)) else {
        return String::new();
    };
    match (today.date_naive() - then.date_naive()).num_days() {
        0 => then.format("%H:%M").to_string(),
        1 => "Yesterday".into(),
        d if d < 7 => then.format("%A").to_string(),
        _ => then.format("%-d %b").to_string(),
    }
}

fn line(s: &State, done: Done) -> El {
    let p = &s.palette;
    let when = when(done.at, s.mission.now_ms());
    let whose = crate::mission::profile_name(s, &done.profile_id).unwrap_or_default();
    let spoken = [
        done.title.as_str(),
        whose.as_str(),
        &when,
        done.said.as_str(),
    ]
    .join(", ");
    let words = col()
        .grow(1.)
        .min_w(0.)
        .gap(1.)
        .child(
            row()
                .w_full()
                .gap(10.)
                .child(parts::name(
                    done.title.clone(),
                    p.text.mix(p.text_muted, 0.35),
                ))
                .child(parts::time(s, when)),
        )
        .child(
            text(done.said.clone())
                .font(optics::line())
                .color(p.text_muted)
                .w_full()
                .wrap_anywhere()
                .max_lines(3),
        )
        .children(made::slips(
            s,
            &format!("mc-lately-{}", done.thread),
            &done.thread,
            &done.made,
            done.changed.map(|c| (done.thread.as_str(), c)),
        ));
    let way = done.way;
    parts::thread_row(
        s,
        format!("mc-lately-{}", done.thread),
        spoken,
        &done.thread,
    )
    .motion(motion::row_resort())
    .transition(motion::reveal())
    .on_press(move |s: &mut State, tx: &mut Tx| match &way {
        Way::Node(id) => crate::mission::open_node(s, id, tx),
        Way::Past(row) => crate::mission::sheet::open_past(s, (**row).clone(), tx),
    })
    .child(parts::sign(pane::ball(s, &done.profile_id, BALL), BALL))
    .child(words)
}

/// The group, when there is anything to say.
pub fn view(s: &State) -> Option<El> {
    let all = all(s);
    if all.is_empty() {
        return None;
    }
    Some(
        col()
            .key("mc-lately")
            .w_full()
            .gap(3.)
            .role("group")
            .label("Lately")
            .child(parts::heading("Lately", s.palette.text_faint))
            .child(parts::rows(all.into_iter().map(|x| line(s, x)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_stopped_and_was_put_away_is_told_by_its_reason_alone() {
        let why = "The model's account is out of credit. Add some, or choose another model.";
        assert_eq!(
            came(Some(why), Some(OutcomeSource::Error)),
            "The model's account is out of credit."
        );
        assert_eq!(came(Some(why), Some(OutcomeSource::Excerpt)), why);
        assert_eq!(came(None, None), "");
    }
}
