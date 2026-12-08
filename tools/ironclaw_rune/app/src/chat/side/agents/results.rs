//! The finished agents' results as one readout, and the tab's empty state.

use rune::{El, col, el, row};
use rune_kit::Kit;

use super::super::bridge;
use super::super::flash;
use super::super::ui::{self, sm, sm_med, xs};
use super::Member;
use super::view::{Group, elapsed, engine, mark, status, title};
use crate::icons;
use crate::state::State;

/// What came of one finished agent, as plain text.
fn outcome(m: &Member<'_>) -> Option<(String, bool)> {
    let task = m.task?;
    task.error
        .clone()
        .map(|e| (e, true))
        .or_else(|| task.summary.clone().map(|x| (x, false)))
        .map(|(text, failed)| (text.trim().to_string(), failed))
        .filter(|(text, _)| !text.is_empty())
}

/// Every finished agent's result, to read in one pass and take away: a
/// fan-out of reviewers or researchers is harvested here, not by opening
/// each lane.
pub(super) fn results(s: &State, k: &Kit, fam: &[Member<'_>]) -> El {
    let p = &s.palette;
    let finished: Vec<&Member<'_>> = fam
        .iter()
        .filter(|m| m.depth > 0)
        .filter(|m| matches!(status(s, m.row, m.task).1, Group::Done | Group::Failed))
        .collect();
    let all: String = finished
        .iter()
        .filter_map(|m| outcome(m).map(|(text, _)| format!("## {}\n\n{text}", title(s, m))))
        .collect::<Vec<_>>()
        .join("\n\n");
    let copied = flash::shows(s, "agents-copy-all");
    let mut out = col().key("agents-results").w_full().px(14.).pt(8.).gap(14.);
    if !all.is_empty() {
        out = out.child(
            row().w_full().child(ui::grow()).child(
                ui::btn(if copied { "Copied" } else { "Copy all" })
                    .icon(if copied { &icons::CHECK } else { &icons::COPY })
                    .on_press_tx(move |s: &mut State, tx| {
                        tx.copy(all.clone());
                        flash::flash(s, "agents-copy-all", tx);
                    })
                    .build(k)
                    .key("agents-copy-all"),
            ),
        );
    }
    for m in finished {
        let (_, group) = status(s, m.row, m.task);
        let mut head = row()
            .w_full()
            .gap(6.)
            .items_center()
            .child(mark(p, &m.key, group, false))
            .child(ui::line(title(s, m), sm_med(), p.text).shrink().min_w(0.))
            .child(ui::grow());
        if let Some((logo, model)) = engine(s, m) {
            head = head.child(logo.help(model));
        }
        if let Some(time) = m.task.and_then(elapsed) {
            head = head.child(row().child(ui::line(time, xs(), p.text_faint)));
        }
        let mut item = col()
            .key(format!("agents-result-{}", m.key))
            .w_full()
            .gap(4.)
            .child(head);
        item = item.child(match outcome(m) {
            Some((text, failed)) => crate::design::kit::selectable(k, text)
                .font(xs())
                .color(if failed { p.danger } else { p.text_muted })
                .wrap()
                .w_full()
                .max_lines(14)
                .pl(22.),
            None => ui::line("It left no summary.", xs(), p.text_faint).pl(22.),
        });
        out = out.child(item);
    }
    out
}

/// A conversation with no subagents: a still of what the tab shows once
/// there are some (lanes on a time axis), and the two ways to get there.
pub(super) fn empty(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    // Three lanes that started one after another and overlap.
    let mut still = col().w(168.).gap(9.).a11y_hidden();
    for (from, len) in [(0., 0.62), (0.2, 0.68), (0.46, 0.38)] {
        still = still.child(
            row()
                .w_full()
                .gap(8.)
                .items_center()
                .child(el().size(6., 6.).radius(3.).border(1.5, p.border_strong))
                .child(
                    el().grow(1.)
                        .h(6.)
                        .child(el().absolute(0., 2.5).w(154.).h(1.).fill(p.border))
                        .child(
                            el().absolute(154. * from, 0.)
                                .size(154. * len, 6.)
                                .radius(3.)
                                .fill(p.border_strong),
                        ),
                ),
        );
    }
    col()
        .w_full()
        .items_center()
        .px(24.)
        .pt(52.)
        .pb(24.)
        .gap(6.)
        .transition(crate::design::motion::fade())
        .child(still)
        .child(el().h(10.))
        .child(ui::line("No subagents yet", sm_med(), p.text))
        .child(
            el().w_full().max_w(290.).child(
                ui::para(
                    "When this conversation hands work to other agents, each gets a lane here: when it ran, what it is doing, and a line to steer it. Type @ in a message to bring in another profile.",
                    xs(),
                    p.text_muted,
                )
                .align(rune::Align::Center),
            ),
        )
        .child(el().h(8.))
        .child(
            ui::outline("Fork this conversation")
                .icon(&icons::GIT_FORK)
                .on_press(bridge::fork)
                .build(k)
                .key("agents-fork-empty"),
        )
        .child(el().h(0.).child(ui::line("", sm(), p.text)))
}
