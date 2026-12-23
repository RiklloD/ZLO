//! The finished agents' results as one readout, and the tab's empty state.

use rune::{El, col, el, row};
use rune_kit::Kit;

use super::super::bridge;
use super::super::flash;
use super::super::ui::{self, sm_med, xs};
use super::Member;
use super::view::{Group, elapsed, engine, mark, outcome_ink, status, title};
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

/// One finished agent's result: who, how long, what came of it, and the
/// two things to do with it.
fn card(s: &State, k: &Kit, m: &Member<'_>, width: f32) -> El {
    let p = &s.palette;
    let (_, group) = status(s, m.row, m.task);
    let mut head = row()
        .w_full()
        .gap(6.)
        .items_center()
        .child(mark(p, &format!("result-{}", m.key), group, false))
        .child(ui::line(title(s, m), sm_med(), p.text).shrink().min_w(0.))
        .child(ui::grow());
    if let Some((logo, model)) = engine(s, m) {
        head = head.child(logo.help(model));
    }
    if let Some(time) = m.task.and_then(elapsed) {
        head = head.child(row().child(ui::line(time, xs(), p.text_faint)));
    }
    let mut card = col()
        .key(format!("agents-result-{}", m.key))
        .w(width)
        .padding(12.)
        .gap(8.)
        .radius(10.)
        .border(1., p.border)
        .child(head);
    match outcome(m) {
        Some((text, failed)) => {
            card = card.child(
                crate::design::kit::selectable(k, text.clone())
                    .font(xs())
                    .color(if failed {
                        outcome_ink(p, group, p.text_muted)
                    } else {
                        p.text_muted
                    })
                    .wrap()
                    .w_full()
                    .max_lines(18),
            );
            let (copy, quote) = (text.clone(), text);
            let card_key = m.key.clone();
            // This card's own check, not every card's.
            let copied = flash::shows(s, "agents-copy-card")
                && s.workspace.agents.copied.as_deref() == Some(m.key.as_str());
            card = card.child(
                row()
                    .w_full()
                    .gap(4.)
                    .child(
                        ui::btn(if copied { "Copied" } else { "Copy" })
                            .icon(if copied { &icons::CHECK } else { &icons::COPY })
                            .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                                tx.copy(copy.clone());
                                s.workspace.agents.copied = Some(card_key.clone());
                                flash::flash(s, "agents-copy-card", tx);
                            })
                            .build(k)
                            .key("copy"),
                    )
                    .child(
                        ui::btn("Quote in reply")
                            .icon(&icons::CORNER_UP_RIGHT)
                            .on_press(move |s: &mut State| super::quote(s, &quote))
                            .build(k)
                            .key("quote"),
                    ),
            );
        }
        None => card = card.child(ui::line("It left no summary.", xs(), p.text_faint)),
    }
    card
}

/// Every finished agent's result, to read in one pass and take away: a
/// fan-out of reviewers or researchers is harvested here, not by opening
/// each lane. A wide pane sets them side by side, to compare.
pub(super) fn results(s: &State, k: &Kit, fam: &[Member<'_>], width: f32) -> El {
    const PAD: f32 = 14.;
    const GAP: f32 = 10.;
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
    let mut out = col().key("agents-results").w_full().px(PAD).pt(4.).gap(GAP);
    if !all.is_empty() {
        out = out.child(
            row().w_full().child(ui::grow()).child(
                ui::btn(if copied { "Copied" } else { "Copy all" })
                    .icon(if copied { &icons::CHECK } else { &icons::COPY })
                    .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                        tx.copy(all.clone());
                        flash::flash(s, "agents-copy-all", tx);
                    })
                    .build(k)
                    .key("agents-copy-all"),
            ),
        );
    }
    let columns = match width {
        w if w >= 1040. => 3,
        w if w >= 620. => 2,
        _ => 1,
    };
    let inner = width - 2. * PAD;
    let card_w = ((inner - GAP * (columns - 1) as f32) / columns as f32).floor();
    // Columns fill top to bottom, so cards of uneven height pack close.
    let mut stacks: Vec<El> = (0..columns).map(|_| col().w(card_w).gap(GAP)).collect();
    for (ix, m) in finished.into_iter().enumerate() {
        let at = ix % columns;
        stacks[at] = std::mem::replace(&mut stacks[at], el()).child(card(s, k, m, card_w));
    }
    let mut grid = row().w_full().gap(GAP).items_start();
    for stack in stacks {
        grid = grid.child(stack);
    }
    out.child(grid)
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
}
