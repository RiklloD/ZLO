//! The command menu's view of the map: every project on it, the settled
//! work its search finds, and opening either.

use rune::Tx;

use super::{close_panels, open, open_project, refit, sheet};
use crate::state::{Page, State};

/// What the command menu lists from the map: every project on it, then the
/// settled work its search found. `(thread id, title, hint)`.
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
    out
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
