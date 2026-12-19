//! The command menu's view of the map: every project on it, the settled
//! work its search finds, each profile's dial shape, and acting on any.

use rune::Tx;

use super::shapes::{self, Dial};
use super::{close_panels, open, open_project, refit, relayout, sheet};
use crate::state::{Page, State};

/// The prefix of the command menu's dial entries (they travel in the
/// thread-id slot): `mc-dial:<dial index>:<profile id>`.
const DIAL: &str = "mc-dial:";

/// A profile's dial as the map wears it.
fn dial_of(s: &State, profile_id: &str) -> Dial {
    s.mission
        .placed
        .profiles
        .iter()
        .find(|pp| pp.profile_id == profile_id)
        .map(|pp| pp.dial)
        .unwrap_or(Dial::Halo)
}

/// What the command menu lists from the map: every project on it, then the
/// settled work its search found, then each profile's "Dial shape" (the
/// next dial; the focused profile lists all ten). `(id, title, hint)`.
pub fn command_entries(s: &State) -> Vec<(String, String, String)> {
    let map = &s.mission.store.map;
    let mut out: Vec<(String, String, String)> = map
        .profiles
        .iter()
        .flat_map(|profile| {
            profile
                .projects
                .iter()
                .chain(&profile.parked_projects)
                .filter(|p| !p.project_id.starts_with("starting:"))
                .map(|project| {
                    (
                        project.lead_thread_id.clone(),
                        project.title.clone(),
                        format!("Project · {}", profile.display_name),
                    )
                })
        })
        .collect();
    let name = |id: &str| {
        map.profiles
            .iter()
            .find(|p| p.profile_id == id)
            .map_or_else(|| id.to_string(), |p| p.display_name.clone())
    };
    out.extend(s.mission.found.rows.iter().map(|row| {
        (
            row.thread_id.clone(),
            row.title.clone(),
            format!("Settled · {}", name(&row.profile_id)),
        )
    }));
    for profile in &map.profiles {
        let id = &profile.profile_id;
        let now = dial_of(s, id);
        if s.mission.focus.as_deref() == Some(id.as_str()) {
            for dial in shapes::ALL {
                let hint = if dial == now {
                    format!("Dial shape · {} · now", profile.display_name)
                } else {
                    format!("Dial shape · {}", profile.display_name)
                };
                out.push((
                    format!("{DIAL}{}:{id}", dial.index()),
                    format!("Dial shape: {}", dial.name()),
                    hint,
                ));
            }
        } else {
            let next = now.next();
            out.push((
                format!("{DIAL}{}:{id}", next.index()),
                format!("Dial shape for {}", profile.display_name),
                format!("{} → {}", now.name(), next.name()),
            ));
        }
    }
    out
}

/// Give a profile the dial the person picked: stored with its seat, kept
/// until they pick another.
pub fn set_dial(s: &mut State, profile_id: &str, dial: Dial) {
    let mut dials = s.prefs.mission_dials.clone();
    dials.insert(profile_id.to_string(), dial.index());
    if s.fixture {
        s.prefs.mission_dials = dials;
    } else {
        s.update_prefs(|p| p.mission_dials = dials);
    }
    relayout(s);
}

/// The command menu's search changed: look the words up in every profile's
/// ledger (one gateway job, a few rows per profile).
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
    let profiles: Vec<String> = s
        .mission
        .store
        .map
        .profiles
        .iter()
        .take(24)
        .map(|p| p.profile_id.clone())
        .collect();
    crate::jobs::run(
        s,
        "mission",
        move |c| async move {
            let mut rows = Vec::new();
            for profile_id in profiles {
                let request = zlo_client::mission::MissionLedgerRequest {
                    profile_id,
                    query: Some(query.clone()),
                    cursor: None,
                    limit: Some(4),
                };
                match c.mission_ledger(&request).await {
                    Ok(page) => rows.extend(page.rows),
                    Err(e) => tracing::debug!(error = %e, "ledger search failed"),
                }
            }
            Ok(rows)
        },
        move |s, result, _| {
            let found = &mut s.mission.found;
            if found.asked == asked
                && let Ok(rows) = result
            {
                found.rows = rows;
            }
        },
    );
}

/// Open a project or settled thread picked in the command menu: on the map
/// when it is there, else its sheet alone.
pub fn open_from_command(s: &mut State, thread_id: &str, tx: &mut Tx) {
    if s.page != Page::Mission {
        open(s);
    }
    if let Some(rest) = thread_id.strip_prefix(DIAL) {
        if let Some((index, profile_id)) = rest.split_once(':')
            && let Some(dial) = index.parse().ok().and_then(Dial::from_index)
        {
            set_dial(s, profile_id, dial);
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
    let title = s
        .mission
        .found
        .rows
        .iter()
        .find(|r| r.thread_id == thread_id)
        .map(|r| r.title.clone())
        .unwrap_or_default();
    close_panels(s);
    sheet::open(s, thread_id, title, false, tx);
    refit(s, false);
}
