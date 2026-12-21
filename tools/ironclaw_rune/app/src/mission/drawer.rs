//! The projects past what a planet carries, on a small pane at the foot of
//! the garden: each with its way in, and its way out when it is read.

use rune::{Cursor, El, Tx, col, el, row, text};

use super::model::NodeId;
use super::sky::sign_of;
use super::{optics, pane, words};
use crate::state::State;

const WIDTH: f32 = 440.;
/// The most of it that shows; the rest scrolls.
const TALLEST: f32 = 380.;

fn line(s: &State, project_id: &str) -> Option<El> {
    let p = &s.palette;
    let map = &s.mission.store.map;
    let project = s.mission.store.project(project_id)?;
    let sign = sign_of(map, project);
    let key = format!("mc-drawer-{project_id}");
    let said = words::project_line(map, project, sign, s.mission.now_ms());
    let (open, settle) = (project_id.to_string(), project_id.to_string());
    let mut end = row().h(28.).center_y();
    if s.mission.store.can_settle(project_id) {
        end = end.child(el().group_opacity(0., 1.).child(
            pane::word(s, &format!("{key}-settle"), "Settle").on_press(
                move |s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    super::settle(s, &settle, tx);
                },
            ),
        ));
    }
    Some(
        row()
            .key(key.clone())
            .w_full()
            .px(12.)
            .py(8.)
            .gap(12.)
            .center_y()
            .radius(optics::CONTROL_RADIUS + 2.)
            .hover_fill(optics::wash(p))
            .hover_group()
            .role("button")
            .cursor(Cursor::Pointer)
            .label(format!("Open {}", project.title))
            .on_press(move |s: &mut State, tx: &mut Tx| super::open_project(s, &open, tx))
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .gap(1.)
                    .child(
                        text(project.title.clone())
                            .font(optics::name())
                            .color(p.text)
                            .truncate(),
                    )
                    .children(said.map(|said| {
                        text(said)
                            .font(optics::line())
                            .color(match sign {
                                super::sky::Sign::Still => p.text_faint,
                                other => words::sign_ink(p, other),
                            })
                            .truncate()
                    })),
            )
            .child(end),
    )
}

pub(super) fn view(s: &State) -> Option<El> {
    let Some(NodeId::More(profile_id)) = s.mission.drawer.as_ref() else {
        return None;
    };
    let ids = &s.mission.sky.planet(profile_id)?.more;
    let p = &s.palette;
    let [left, right] = super::stage::edges(s);
    let width = WIDTH.min(right - left - 32.);
    let tallest = TALLEST.min(s.mission.size[1] * 0.6);
    let name = super::profile_name(s, profile_id).unwrap_or_default();
    let list = col()
        .w_full()
        .px(8.)
        .pb(10.)
        .gap(1.)
        .children(ids.iter().filter_map(|id| line(s, id)));
    let sheet = optics::glass(col().key("mc-drawer-pane"), p)
        .w(width)
        .max_h(tallest)
        .radius(optics::PANEL_RADIUS)
        .role("group")
        .label(format!("More in {name}"))
        .on_wheel(|_: &mut State, _: rune::WheelEvent, tx: &mut Tx| {
            tx.live_only();
            true
        })
        .on_press(|_: &mut State| {})
        .child(
            row()
                .w_full()
                .pl(20.)
                .pr(12.)
                .pt(12.)
                .pb(6.)
                .center_y()
                .child(
                    el().grow(1.).child(
                        text(format!("More in {name}"))
                            .font(optics::word())
                            .color(p.text_muted),
                    ),
                )
                .child(
                    pane::sign_button(s, "mc-drawer-close", &crate::icons::CLOSE, "Close  Esc")
                        .on_press(|s: &mut State, tx: &mut Tx| {
                            tx.animated();
                            s.mission.drawer = None;
                        }),
                ),
        )
        .child(pane::scroll("mc-drawer-scroll", list));
    Some(
        row()
            .key("mc-drawer")
            .pin(
                Some(left),
                None,
                Some(s.mission.size[0] - right),
                Some(super::nova::room(s) + 8.),
            )
            .justify_center()
            // Glass travels, it does not fade (`pane.rs`).
            .transition(
                rune::Transition::offset(0., 24.)
                    .combined(rune::Transition::opacity())
                    .springs(rune::SpringPair::with_exit_ratio(
                        crate::design::panels::reveal(),
                        0.6,
                    )),
            )
            .child(sheet),
    )
}
