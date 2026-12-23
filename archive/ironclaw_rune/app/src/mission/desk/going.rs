//! What is going on everywhere, on every computer: what waits on the
//! person, what broke, what has something new to read, what is running.

use zlo_client::mission::{
    AttentionItem, AttentionKind, CodeChange, MadeFile, MapProjectState, MapTaskState,
};

use crate::mission::model::NodeId;
use crate::mission::sky::Sign;
use crate::mission::{changes, made, queue, words};
use crate::state::State;

/// One thing going on.
pub struct Thing {
    pub profile_id: String,
    pub profile: String,
    /// The project it is in, which is what a reading marks.
    pub project_id: String,
    pub id: NodeId,
    pub title: String,
    pub said: Option<String>,
    pub since: Option<i64>,
    /// The documents it hands over, and the thread that made them.
    pub made: Option<(String, Vec<MadeFile>)>,
    /// What it changed in the code, and the thread that did.
    pub changed: Option<(String, CodeChange)>,
    /// The question it stands for: a press goes to that one.
    pub ask: Option<AttentionItem>,
}

/// Everything going on, strongest first; a group with nothing in it is not
/// there.
pub fn groups(s: &State) -> Vec<(Sign, Vec<Thing>)> {
    let map = &s.mission.store.map;
    let now = s.mission.now_ms();
    let (mut asks, mut broken) = (Vec::new(), Vec::new());
    for stack in queue::stacks(s) {
        let Some(first) = stack.first() else { continue };
        let stopped = first.kind == AttentionKind::Broken;
        let id = match s.mission.store.task(&first.thread_id) {
            Some(_) => NodeId::Task(first.thread_id.clone()),
            None => NodeId::Project(first.root_thread_id.clone()),
        };
        let thing = Thing {
            profile_id: first.profile_id.clone(),
            profile: crate::mission::profile_name(s, &first.profile_id).unwrap_or_default(),
            project_id: first.root_thread_id.clone(),
            id,
            title: first
                .task_title
                .clone()
                .unwrap_or_else(|| first.project_title.clone()),
            // Why it stopped is what tells one from the next. What to do
            // about it is said with the button that does it.
            said: first
                .why
                .as_deref()
                .filter(|why| stopped && !why.trim().is_empty())
                .map(|why| words::brief(&words::told(why).0))
                .or_else(|| Some(queue::headline(s, &stack))),
            since: stack.iter().map(|a| a.raised_at).min(),
            made: None,
            changed: None,
            ask: Some(first.clone()),
        };
        if stopped { &mut broken } else { &mut asks }.push(thing);
    }
    let (mut news, mut busy) = (Vec::new(), Vec::new());
    for profile in &map.profiles {
        for project in &profile.projects {
            let thing = |id: NodeId, title: &str, said: Option<String>, since: Option<i64>| Thing {
                profile_id: profile.profile_id.clone(),
                profile: profile.display_name.clone(),
                project_id: project.project_id.clone(),
                id,
                title: title.to_string(),
                said,
                since,
                made: None,
                changed: None,
                ask: None,
            };
            let handed = |id: NodeId, thing: Thing| {
                let made = made::of(s, &id).map(|(t, made)| (t.to_string(), made.to_vec()));
                let changed = changes::of(s, &id).map(|(t, c)| (t.to_string(), c));
                Thing {
                    made,
                    changed,
                    ..thing
                }
            };
            // A finished project speaks for its tasks.
            let finished = project.state == MapProjectState::CompleteUnread;
            if finished {
                let id = NodeId::Project(project.project_id.clone());
                let said = project.outcome.as_deref().map(words::brief);
                let at = Some(project.last_activity_at);
                news.push(handed(id.clone(), thing(id, &project.title, said, at)));
            }
            let working = project
                .tasks
                .iter()
                .any(|t| t.state == MapTaskState::Working);
            // One that waits on the person is said there, not here too.
            let itself = NodeId::Project(project.project_id.clone());
            let waits = asks.iter().chain(&broken).any(|x: &Thing| x.id == itself);
            if !working
                && !waits
                && (project.working_since.is_some() || project.state == MapProjectState::Planning)
            {
                busy.push(thing(
                    NodeId::Project(project.project_id.clone()),
                    &project.title,
                    words::project_line(map, project, Sign::Working, now),
                    project.working_since,
                ));
            }
            for task in &project.tasks {
                let since = match task.state {
                    MapTaskState::Working => task.working_since,
                    _ => Some(task.last_activity_at),
                };
                let one = |said| {
                    thing(
                        NodeId::Task(task.thread_id.clone()),
                        &task.title,
                        said,
                        since,
                    )
                };
                let known = |list: &[Thing]| {
                    list.iter()
                        .any(|x| x.id == NodeId::Task(task.thread_id.clone()))
                };
                match task.state {
                    MapTaskState::NeedsYou if !known(&asks) => asks.push(one(None)),
                    MapTaskState::NewResult if !finished => {
                        let id = NodeId::Task(task.thread_id.clone());
                        news.push(handed(id, one(words::task_line(map, task, now))));
                    }
                    MapTaskState::Working if !known(&asks) && !known(&broken) => {
                        busy.push(one(words::task_line(map, task, now)))
                    }
                    _ => {}
                }
            }
        }
    }
    // What has waited longest, what is freshest to read, what has run longest.
    asks.sort_by_key(|x| x.since);
    broken.sort_by_key(|x| std::cmp::Reverse(x.since));
    news.sort_by_key(|x| std::cmp::Reverse(x.since));
    busy.sort_by_key(|x| x.since.unwrap_or(i64::MAX));
    let all = [
        (Sign::Asks, asks),
        (Sign::Broken, broken),
        (Sign::News, news),
        (Sign::Working, busy),
    ];
    all.into_iter()
        .filter(|(_, list)| !list.is_empty())
        .collect()
}
