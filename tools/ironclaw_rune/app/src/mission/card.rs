//! What a hovered node is ([`inspect`]): its whole name, its state and what
//! it found or asks. Hovering unfolds the node's own label with it
//! (`near`); the covering card is the fallback where there is no room.

use rune::{Color, El, TextStyle, col, el, row, text};

use super::labels::{Rect, overlap};
use zlo_client::mission::{MapProjectState, MapTaskState};

use super::camera::HALF;
use super::layout::PlacedProfile;
use super::model::NodeId;
use super::near::{project_state_label, small_font, task_state_label};
use crate::state::State;

const CARD_W: f32 = 300.;
/// How far the card stands off its node, and off the stage's edges.
const OFF: f32 = 16.;
const EDGE: f32 = 10.;

/// How many lines `words` wrap to at `per_char` points a character.
fn wrapped(words: &str, per_char: f32) -> f32 {
    words
        .lines()
        .map(|line| {
            (line.chars().count() as f32 * per_char / (CARD_W - 24.))
                .ceil()
                .max(1.)
        })
        .sum::<f32>()
        .max(1.)
}

/// Where the card goes, as its top-left corner's offset from its node in
/// screen points: the corner of the node where it covers the fewest names
/// and nodes (`taken`, in scaled points), kept whole inside the stage.
fn offset(s: &State, pos: [f32; 2], height: f32, taken: &[Rect]) -> [f32; 2] {
    let camera = &s.mission.camera;
    let k = camera.k();
    let c = [pos[0] * k, pos[1] * k];
    // The stage, in the same scaled points as `taken`.
    let zero = camera.screen_of([0., 0.]);
    let [left, right] = super::stage_edges(s);
    // Under Nova's deck, above the page's lower edge.
    let bottom = camera.viewport[1] - EDGE;
    let stage = [
        left + EDGE - zero[0],
        super::nova::room(s, super::panel_room(s)) - 8. - zero[1],
        right - EDGE - zero[0],
        bottom - zero[1],
    ];
    let fit = |from: f32, size: f32, lo: f32, hi: f32| from.min(hi - size).max(lo);
    let best = [(true, true), (false, true), (true, false), (false, false)]
        .into_iter()
        .enumerate()
        .map(|(rank, (right, below))| {
            let x = if right {
                c[0] + OFF
            } else {
                c[0] - OFF - CARD_W
            };
            let y = if below {
                c[1] + OFF
            } else {
                c[1] - OFF - height
            };
            // Slid back inside the stage if this corner runs out of it.
            let x = fit(x, CARD_W, stage[0], stage[2]);
            let y = fit(y, height, stage[1], stage[3]);
            let rect = [x, y, x + CARD_W, y + height];
            let covered: f32 = taken.iter().map(|b| overlap(rect, *b)).sum();
            ([x - c[0], y - c[1]], covered + rank as f32)
        })
        .min_by(|a, b| a.1.total_cmp(&b.1));
    best.map_or([OFF, OFF], |(at, _)| at)
}

/// What a node is, for inspection: its whole name, its state (with the
/// state's own ink), and what it found or asks.
pub(super) struct Inspect {
    pub title: String,
    pub state: String,
    pub state_ink: Option<Color>,
    pub body: Option<String>,
    hint: &'static str,
}

/// What hovering `id` shows: the unfolded label and, where there is no
/// room for it, the card.
pub(super) fn inspect(s: &State, id: &NodeId) -> Option<Inspect> {
    let p = &s.palette;
    let store = &s.mission.store;
    let (title, state, state_ink, body, hint): (
        String,
        String,
        Option<Color>,
        Option<String>,
        &str,
    ) = match id {
        NodeId::Project(project_id) => {
            let project = store.project(project_id)?;
            let needs = store
                .map
                .attention
                .iter()
                .any(|a| &a.root_thread_id == project_id);
            let pinned = if project.keep {
                " · kept on the map"
            } else {
                ""
            };
            (
                project.title.clone(),
                format!("{}{pinned}", project_state_label(project.state)),
                match project.state {
                    _ if needs => Some(p.warning),
                    MapProjectState::CompleteUnread => Some(super::optics::mint(p)),
                    _ if project.working_since.is_some() => Some(super::optics::ice(p)),
                    _ => Some(p.text_faint),
                },
                project
                    .outcome
                    .as_deref()
                    .or_else(|| project.goal.as_ref().map(|g| g.objective.as_str()))
                    .map(super::words::gist),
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
            }
            // A result is a document; the card says what it states.
            .map(|body| super::words::gist(&body));
            let ink = Some(match task.state {
                MapTaskState::NeedsYou => p.warning,
                MapTaskState::Working => super::optics::ice(p),
                MapTaskState::NewResult => super::optics::mint(p),
                _ => p.text_faint,
            });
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
                None,
                Some(names.join("\n")),
                "",
            )
        }
        NodeId::Profile(_) => return None,
    };
    Some(Inspect {
        title,
        state,
        state_ink,
        body,
        hint,
    })
}

/// The card over a hovered node, where its label has no room to unfold:
/// its name, state and what it found or asks. Long titles are whole here.
pub(super) fn card(s: &State, id: &NodeId, pos: [f32; 2], taken: &[Rect]) -> Option<El> {
    let p = &s.palette;
    let Inspect {
        title,
        state,
        state_ink,
        body,
        hint,
    } = inspect(s, id)?;
    // Its height, near enough to place it: the name, its state, what it
    // found or asks, and the hint.
    let mut height = 24. + 18. * wrapped(&title, 7.4) + 4. + 15.;
    if let Some(body) = &body {
        height += 4. + 17. * wrapped(body, 6.6);
    }
    if !hint.is_empty() {
        height += 4. + 15.;
    }
    let [dx, dy] = offset(s, pos, height, taken);
    let mut body_col = super::optics::glass(col(), p)
        .key("mc-card-body")
        .pin(Some(dx), Some(dy), None, None)
        .w(CARD_W)
        .px(13.)
        .py(11.)
        .gap(4.)
        .radius(14.)
        .border_gradient(1., p.text.alpha(0.26), p.border)
        .shadow(
            10.,
            28.,
            Color::BLACK.alpha(if p.light { 0.1 } else { 0.45 }),
        )
        // One point of light along its top edge.
        .child(
            el().pin(Some(14.), Some(1.), Some(14.), None)
                .h(1.)
                .inert()
                .linear_gradient(
                    std::f32::consts::FRAC_PI_2,
                    [
                        (0., Color::WHITE.alpha(0.)),
                        (0.5, Color::WHITE.alpha(if p.light { 0.9 } else { 0.14 })),
                        (1., Color::WHITE.alpha(0.)),
                    ],
                ),
        )
        .child(
            text(title)
                .font(TextStyle::new(13.5, 500.))
                .color(p.text)
                .wrap(),
        )
        .child({
            // Its state, with a dot of the state's own colour.
            let mut line = row().gap(6.).center_y();
            if let Some(ink) = state_ink {
                line = line.child(el().size(6., 6.).radius(3.).fill(ink));
            }
            line.child(text(state).font(small_font()).color(match state_ink {
                Some(ink) if ink == p.warning => p.warning,
                _ => p.text_muted,
            }))
        });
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
            .size(1., 1.)
            .origin(0., 0.)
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
