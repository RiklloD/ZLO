//! The card under a hovered or open node: its whole name, its state and
//! what it found or asks.

use rune::{Color, El, TextStyle, col, el, text};
use zlo_client::mission::MapTaskState;

use super::camera::HALF;
use super::layout::PlacedProfile;
use super::model::NodeId;
use super::near::{project_state_label, small_font, task_state_label};
use crate::state::State;

const CARD_W: f32 = 300.;

/// The card under a hovered or selected node: its name, state and what it
/// found or asks. Long titles are whole here.
pub(super) fn card(s: &State, id: &NodeId, pos: [f32; 2]) -> Option<El> {
    let p = &s.palette;
    let store = &s.mission.store;
    let (title, state, state_ink, body, hint): (String, String, Color, Option<String>, &str) =
        match id {
            NodeId::Project(project_id) => {
                let project = store.project(project_id)?;
                let pinned = if project.keep {
                    " · kept on the map"
                } else {
                    ""
                };
                (
                    project.title.clone(),
                    format!("{}{pinned}", project_state_label(project.state)),
                    p.text_muted,
                    project
                        .outcome
                        .clone()
                        .or_else(|| project.goal.as_ref().map(|g| g.objective.clone())),
                    "Press to open",
                )
            }
            NodeId::Task(thread_id) => {
                let task = store.task(thread_id)?;
                let ask = store
                    .map
                    .attention
                    .iter()
                    .find(|a| &a.thread_id == thread_id);
                let body = match ask {
                    Some(item) => Some(match &item.why {
                        Some(why) => format!("{} {why}", item.question),
                        None => item.question.clone(),
                    }),
                    None => task.outcome.clone().or_else(|| {
                        task.heat
                            .as_ref()
                            .map(|h| format!("{} tool calls so far. {}", h.tool_calls, h.reason))
                    }),
                };
                let ink = if task.state == MapTaskState::NeedsYou {
                    p.warning
                } else {
                    p.text_muted
                };
                (
                    task.title.clone(),
                    task_state_label(task.state).to_string(),
                    ink,
                    body,
                    "Press to open",
                )
            }
            NodeId::More(profile_id) | NodeId::Parked(profile_id) => {
                let profile = store
                    .map
                    .profiles
                    .iter()
                    .find(|x| &x.profile_id == profile_id)?;
                let pp = s
                    .mission
                    .placed
                    .profiles
                    .iter()
                    .find(|x| &x.profile_id == profile_id)?;
                let (group, title) = match id {
                    NodeId::More(_) => (pp.more.as_ref()?, "More open projects"),
                    _ => (pp.parked.as_ref()?, "Parked"),
                };
                let names: Vec<String> = group
                    .ids
                    .iter()
                    .filter_map(|pid| {
                        profile
                            .projects
                            .iter()
                            .chain(&profile.parked_projects)
                            .find(|x| &x.project_id == pid)
                    })
                    .take(6)
                    .map(|x| x.title.clone())
                    .collect();
                (
                    title.to_string(),
                    format!("{} projects", group.ids.len()),
                    p.text_muted,
                    Some(names.join("\n")),
                    "",
                )
            }
            NodeId::Profile(_) => return None,
        };
    let mut body_col = col()
        .w(CARD_W)
        .padding(12.)
        .gap(4.)
        .radius(10.)
        .fill(p.surface_overlay)
        .border(1., p.border_strong)
        .child(
            text(title)
                .font(TextStyle::new(13., 600.))
                .color(p.text)
                .wrap(),
        )
        .child(text(state).font(small_font()).color(state_ink));
    if let Some(body) = body {
        body_col = body_col.child(
            text(body)
                .font(TextStyle::new(12.5, 400.))
                .color(p.text_muted)
                .wrap(),
        );
    }
    if !hint.is_empty() {
        body_col = body_col.child(text(hint).font(small_font()).color(p.text_faint));
    }
    Some(
        el().key("mc-card")
            .pin(Some(HALF + pos[0]), Some(HALF + pos[1]), None, None)
            .origin(0., 0.)
            .pt(18.)
            .pl(18.)
            .screen_box(true)
            .inert()
            .transition(crate::design::motion::pop(4.))
            .child(body_col),
    )
}

/// Where a node sits, for its card.
pub(super) fn position(pp: &PlacedProfile, id: &NodeId) -> Option<[f32; 2]> {
    match id {
        NodeId::Project(project_id) => pp
            .projects
            .iter()
            .find(|p| &p.project_id == project_id)
            .map(|p| p.pos),
        NodeId::Task(thread_id) => pp
            .projects
            .iter()
            .flat_map(|p| p.tasks.iter())
            .find(|t| &t.thread_id == thread_id)
            .map(|t| t.pos),
        NodeId::More(_) => pp.more.as_ref().map(|g| g.pos),
        NodeId::Parked(_) => pp.parked.as_ref().map(|g| g.pos),
        NodeId::Profile(_) => None,
    }
}
