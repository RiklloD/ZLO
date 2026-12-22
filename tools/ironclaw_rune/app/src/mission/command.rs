//! The command menu's view of the map: every project on it, the settled
//! work its search finds, each profile's glaze, and acting on any.

use rune::Tx;
use zlo_client::mission::{MadeFile, MissionLedgerRow};

use super::sky::{self, Sign};
use super::{close_panels, open, open_project, relayout, sheet};
use super::{glaze, words};
use crate::state::{Page, State};

/// The prefix of the command menu's glaze entries (they travel in the
/// thread-id slot): `mc-dial:<glaze index>:<profile id>`.
const GLAZE: &str = "mc-dial:";
/// The same for a document an agent made: `mc-file:<which>:<its thread>`.
pub const FILE: &str = "mc-file:";

/// The glaze a profile's planet wears.
fn glaze_of(s: &State, profile_id: &str) -> usize {
    s.mission.sky.planet(profile_id).map_or(0, |p| p.dial)
}

/// How long ago something was, as the command menu tells like-named things
/// apart.
pub fn ago(s: &State, at_ms: i64) -> String {
    format!("{} ago", words::span(at_ms, s.mission.now_ms()))
}

/// How a project stands, in as few words as tell it from the next.
fn standing(s: &State, sign: Sign, at_ms: i64) -> String {
    let ago = ago(s, at_ms);
    match sign {
        Sign::Asks => "Waits on you".into(),
        Sign::Broken => format!("Stopped {ago}"),
        Sign::News => format!("New {ago}"),
        Sign::Working => "Working".into(),
        Sign::Still => ago,
    }
}

/// What the command menu lists from the map: every project on it, what
/// matters most first, then the settled work its search found, the documents
/// of both once something is typed, then each profile's planet (the next glaze; the focused profile lists all ten).
/// `(id, title, hint)`.
pub fn command_entries(s: &State) -> Vec<(String, String, String)> {
    let map = &s.mission.store.map;
    let mut projects: Vec<_> = map
        .profiles
        .iter()
        .flat_map(|profile| {
            let all = profile.projects.iter().chain(&profile.parked_projects);
            all.map(move |project| (profile, project, sky::sign_of(map, project)))
        })
        .filter(|(_, p, _)| !p.project_id.starts_with("starting:"))
        .collect();
    projects.sort_by_key(|(_, project, sign)| {
        let rank = match sign {
            Sign::Asks => 0,
            Sign::Broken => 1,
            Sign::News => 2,
            Sign::Working => 3,
            Sign::Still => 4,
        };
        (rank, std::cmp::Reverse(project.last_activity_at))
    });
    let name = |id: &str| {
        map.profiles
            .iter()
            .find(|p| p.profile_id == id)
            .map_or_else(|| id.to_string(), |p| p.display_name.clone())
    };
    let mut files = Vec::new();
    if !s.mission.found.query.is_empty() {
        let mut add = |thread: &str, made: &[MadeFile], whose: &str, title: &str| {
            files.extend(made.iter().enumerate().map(|(i, file)| {
                let id = format!("{FILE}{i}:{thread}");
                (id, file.name.clone(), format!("Open it · {whose}, {title}"))
            }));
        };
        for (profile, project, _) in &projects {
            let whose = &profile.display_name;
            add(
                &project.lead_thread_id,
                &project.made,
                whose,
                &project.title,
            );
            for task in &project.tasks {
                add(&task.thread_id, &task.made, whose, &task.title);
            }
        }
        for row in &s.mission.found.rows {
            add(
                &row.thread_id,
                &row.made,
                &name(&row.profile_id),
                &row.title,
            );
        }
    }
    let mut out: Vec<(String, String, String)> = projects
        .into_iter()
        .map(|(profile, project, sign)| {
            let standing = standing(s, sign, project.last_activity_at);
            (
                project.lead_thread_id.clone(),
                project.title.clone(),
                format!("{standing} · {}", profile.display_name),
            )
        })
        .collect();
    out.extend(s.mission.found.rows.iter().map(|row| {
        (
            row.thread_id.clone(),
            row.title.clone(),
            format!(
                "Settled {} · {}",
                ago(s, row.settled_at),
                name(&row.profile_id)
            ),
        )
    }));
    out.extend(files);
    for profile in &map.profiles {
        let id = &profile.profile_id;
        let now = glaze_of(s, id);
        let of = |i: usize, title: String, hint: String| (format!("{GLAZE}{i}:{id}"), title, hint);
        if s.mission.focus.as_deref() == Some(id.as_str()) {
            for (i, name) in glaze::NAMES.iter().enumerate() {
                let now = if i == now { " · now" } else { "" };
                out.push(of(
                    i,
                    format!("Glaze {}: {name}", profile.display_name),
                    format!("Its planet in Mission control{now}"),
                ));
            }
        } else {
            let next = (now + 1) % glaze::NAMES.len();
            out.push(of(
                next,
                format!("Glaze {}: {}", profile.display_name, glaze::NAMES[next]),
                format!("Its planet in Mission control, now {}", glaze::NAMES[now]),
            ));
        }
    }
    out
}

/// Give a planet the glaze the person picked: stored with its seat, kept
/// until they pick another.
pub fn set_glaze(s: &mut State, profile_id: &str, glaze: usize) {
    let mut dials = s.prefs.mission_dials.clone();
    dials.insert(profile_id.to_string(), glaze);
    if s.fixture {
        s.prefs.mission_dials = dials;
    } else {
        s.update_prefs(|p| p.mission_dials = dials);
    }
    relayout(s);
}

/// The command menu's search changed: look the words up in the history of
/// every profile, on every computer.
pub fn command_search(s: &mut State, query: &str) {
    let query = query.trim().to_string();
    let found = &mut s.mission.found;
    if found.query == query {
        return;
    }
    found.query = query.clone();
    found.asked += 1;
    if query.chars().count() < 2 {
        found.rows.clear();
        return;
    }
    let asked = found.asked;
    super::live::search_history(s, query, asked);
}

/// Settled work one more computer found for search number `asked`.
pub(super) fn found_there(s: &mut State, asked: u64, rows: Vec<MissionLedgerRow>) {
    let found = &mut s.mission.found;
    if found.asked != asked {
        return;
    }
    // The first to answer clears what the search before had found.
    if std::mem::replace(&mut found.taken, asked) != asked {
        found.rows.clear();
    }
    for row in rows {
        if found.rows.iter().all(|r| r.thread_id != row.thread_id) {
            found.rows.push(row);
        }
    }
    found.rows.sort_by_key(|r| std::cmp::Reverse(r.settled_at));
    found.rows.truncate(FOUND_MAX);
}

/// Settled projects the command menu lists at most.
const FOUND_MAX: usize = 24;

/// Open a project or settled thread picked in the command menu: on the map
/// when it is there, else its sheet alone.
pub fn open_from_command(s: &mut State, thread_id: &str, tx: &mut Tx) {
    if s.page != Page::Mission {
        open(s);
    }
    if let Some(rest) = thread_id.strip_prefix(GLAZE) {
        if let Some((index, profile_id)) = rest.split_once(':')
            && let Some(glaze) = index.parse().ok().filter(|i| *i < glaze::NAMES.len())
        {
            set_glaze(s, profile_id, glaze);
        }
        return;
    }
    if let Some((index, thread)) = thread_id
        .strip_prefix(FILE)
        .and_then(|rest| rest.split_once(':'))
    {
        let store = &s.mission.store;
        let made = match (store.task(thread), store.project(thread)) {
            (Some(task), _) => Some(&task.made),
            (_, Some(project)) => Some(&project.made),
            _ => {
                let mut rows = s.mission.found.rows.iter();
                rows.find(|r| r.thread_id == thread).map(|r| &r.made)
            }
        };
        let index: Option<usize> = index.parse().ok(); // silent-ok: this menu wrote it
        let file = made.and_then(|made| made.get(index?)).cloned();
        if let Some(file) = file {
            super::made::open(s, thread, &file, tx);
        }
        return;
    }
    if let Some(project_id) = s
        .mission
        .store
        .locate(thread_id)
        .map(|(_, project)| project.project_id.clone())
    {
        open_project(s, &project_id, tx);
        return;
    }
    let rows = &s.mission.found.rows;
    let past = rows.iter().find(|r| r.thread_id == thread_id).cloned();
    close_panels(s);
    match past {
        Some(past) => sheet::open_past(s, past, tx),
        None => sheet::open(s, thread_id, String::new(), tx),
    }
}
