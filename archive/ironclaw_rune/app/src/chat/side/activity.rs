//! Activity: what the agent is doing and what waits for you. MonoCode's
//! Activity tab as a checklist per turn: every tool call, approval and run
//! notice of the conversation, newest turn first, read from the same live rows
//! the transcript draws. Open approvals sit on top with their buttons.

use std::collections::HashSet;

use crate::design::kit::{self, Spinner};
use crate::design::motion;
use rune::{El, col, el, icon, row};
use rune_kit::Kit;
use zlo_client::GateDecision;
use zlo_client::contract::ProductGateKind;
use zlo_client::transcript::{GateState, Row, ToolStatus};

use super::ui::{self, sm, sm_med, xs, xs_med};
use super::{bridge, side, side_mut};
use crate::icons;
use crate::state::State;

/// Older turns load on demand, a few at a time.
const TURNS_PAGE: usize = 6;

#[derive(Default)]
pub(super) struct ActivityState {
    /// Steps the reader expanded, by row key.
    open: HashSet<String>,
    /// Turns shown beyond the first page.
    more: usize,
}

impl ActivityState {
    /// Expand a step, as a click on it does (scenes).
    pub(super) fn open_step(&mut self, key: &str) {
        self.open.insert(key.to_string());
    }
}

/// One turn: its prompt and the steps under it.
struct Turn<'a> {
    /// The prompt row's key ("" for steps before any prompt): the turn's
    /// identity, which a newer turn on top never shifts.
    key: &'a str,
    prompt: &'a str,
    steps: Vec<&'a Row>,
}

/// The turns that took steps, newest first.
fn turns(rows: &[std::rc::Rc<Row>]) -> Vec<Turn<'_>> {
    let mut out = every_turn(rows);
    out.retain(|t| !t.steps.is_empty());
    out.reverse();
    out
}

/// Every turn, oldest first.
fn every_turn(rows: &[std::rc::Rc<Row>]) -> Vec<Turn<'_>> {
    let mut out: Vec<Turn> = Vec::new();
    for row in rows {
        let row: &Row = row;
        match row {
            Row::User { key, text, .. } => out.push(Turn {
                key,
                prompt: text,
                steps: Vec::new(),
            }),
            Row::Tool { .. }
            | Row::Gate { .. }
            | Row::RunNotice { .. }
            | Row::Skills { .. }
            | Row::Subagent { .. } => {
                if out.is_empty() {
                    out.push(Turn {
                        key: "",
                        prompt: "",
                        steps: Vec::new(),
                    });
                }
                if let Some(turn) = out.last_mut() {
                    turn.steps.push(row);
                }
            }
            _ => {}
        }
    }
    out
}

fn is_open_gate(r: &Row) -> bool {
    matches!(
        r,
        Row::Gate {
            state: GateState::Open,
            ..
        }
    )
}

/// Open approvals and questions, for the tab badge.
pub(super) fn waiting(s: &State) -> usize {
    bridge::rows(s).iter().filter(|r| is_open_gate(r)).count()
}

/// Failed steps of one turn.
fn failed_steps(turn: &Turn<'_>) -> usize {
    turn.steps
        .iter()
        .filter(|s| {
            matches!(
                s,
                Row::Tool {
                    status: ToolStatus::Failed,
                    ..
                }
            ) || matches!(s, Row::RunNotice { failed: true, .. })
        })
        .count()
}

/// The dock header's line for this tab: what the agent is doing now, or
/// how its last turn went. `(text, tone)`.
pub(super) fn status(s: &State) -> (String, super::Tone) {
    use super::Tone;
    let waiting = waiting(s);
    if waiting > 0 {
        return (format!("Needs you · {waiting}"), Tone::Warn);
    }
    let rows = bridge::rows(s);
    let last = every_turn(rows).pop();
    let steps = |n| crate::remote::everything::count(n, "step");
    if bridge::running(s) {
        let n = last.map_or(0, |t| t.steps.len());
        return (format!("Working · {}", steps(n)), Tone::Live);
    }
    // An answer that took no step leaves the ones before it to the list.
    match last.filter(|turn| !turn.steps.is_empty()) {
        None => ("Idle".into(), Tone::Quiet),
        Some(turn) => match failed_steps(&turn) {
            0 => (
                format!("Last turn · {}", steps(turn.steps.len())),
                Tone::Good,
            ),
            f => (
                format!("Last turn · {} · {f} failed", steps(turn.steps.len())),
                Tone::Bad,
            ),
        },
    }
}

pub(super) fn view(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let rows = bridge::rows(s);
    let running = bridge::running(s);
    let waiting: Vec<&Row> = rows
        .iter()
        .map(|r| &**r)
        .filter(|r| is_open_gate(r))
        .collect();
    let turns = turns(rows);
    let mut list = col().w_full();

    if running {
        list = list.child(
            row()
                .key("activity-working")
                .mx(12.)
                .mt(4.)
                .px(12.)
                .py(8.)
                .gap(8.)
                .items_center()
                .radius(8.)
                .fill(p.accent_wash)
                .child(Spinner::new().size(12.).build(k))
                .child(ui::line("Working", sm(), p.text).grow(1.))
                .child(
                    ui::outline("Stop")
                        .icon(&icons::SQUARE)
                        .on_press(bridge::stop)
                        .build(k)
                        .key("activity-stop"),
                ),
        );
    }

    if !waiting.is_empty() {
        list = list.child(ui::heading(s, format!("Needs you · {}", waiting.len())));
        for row in waiting {
            list = list.child(waiting_card(s, k, row));
        }
    }

    if turns.is_empty() && !running {
        let empty = ui::empty_card(
            s,
            &icons::ACTIVITY,
            "No activity yet",
            "Tool calls, approvals, and run notices appear here live as the agent works.",
            None,
        );
        return ui::scroll("activity-list", list.child(empty));
    }

    let shown = TURNS_PAGE + side(s).map_or(0, |x| x.activity.more);
    let total = turns.len();
    for (ix, turn) in turns.into_iter().take(shown).enumerate() {
        let failed = failed_steps(&turn);
        let prompt = if turn.prompt.is_empty() {
            "Earlier".to_string()
        } else {
            turn.prompt.lines().next().unwrap_or_default().to_string()
        };
        let summary = match failed {
            0 => crate::remote::everything::count(turn.steps.len(), "step"),
            n => format!(
                "{} · {n} failed",
                crate::remote::everything::count(turn.steps.len(), "step")
            ),
        };
        let key = if turn.key.is_empty() {
            "activity-turn-earlier".to_string()
        } else {
            format!("activity-turn-{}", turn.key)
        };
        let mut group = col().px(12.).pt(12.).gap(2.).child(
            row()
                .gap(8.)
                .items_center()
                .child(
                    ui::line(
                        prompt,
                        xs_med(),
                        if ix == 0 { p.text } else { p.text_muted },
                    )
                    .grow(1.)
                    .min_w(0.),
                )
                .child(ui::line(summary, xs(), p.text_faint)),
        );
        for step in turn.steps {
            group = group.child(step_row(s, step));
        }
        list = list.child(group.key(key));
    }
    if total > shown {
        list = list.child(
            row().px(12.).pt(8.).child(
                ui::btn(format!(
                    "Show {} older turns",
                    (total - shown).min(TURNS_PAGE)
                ))
                .on_press(|s: &mut State| {
                    if let Some(x) = side_mut(s) {
                        x.activity.more += TURNS_PAGE;
                    }
                })
                .build(k)
                .key("activity-more"),
            ),
        );
    }
    ui::scroll("activity-list", list)
}

/// An open gate as a card with its answers.
fn waiting_card(s: &State, k: &Kit, row_: &Row) -> El {
    let p = &s.palette;
    let Row::Gate {
        run_id,
        gate_ref,
        kind,
        headline,
        body,
        allow_always,
        reason,
        ..
    } = row_
    else {
        return el();
    };
    let approval = *kind == ProductGateKind::Approval;
    let answer = |label: &'static str, decision: GateDecision, primary: bool| {
        let (run, gate) = (run_id.clone(), gate_ref.clone());
        let b = if primary {
            ui::primary(label)
        } else {
            ui::outline(label)
        };
        b.on_press(move |s: &mut State| {
            bridge::resolve_gate(s, run.clone(), gate.clone(), decision)
        })
        .build(k)
        .key(format!("gate-{label}-{gate_ref}"))
    };
    let mut card = col()
        .key(format!("activity-gate-{gate_ref}"))
        .mx(12.)
        .mb(8.)
        .padding(12.)
        .gap(8.)
        .radius(8.)
        .fill(p.warning.alpha(0.08))
        .border(1., p.warning.alpha(0.5))
        .child(
            row()
                .gap(8.)
                .items_start()
                .child(icon(&icons::TRIANGLE_ALERT, 12.).color(p.warning).mt(2.))
                .child(ui::para(headline.clone(), sm_med(), p.text).grow(1.)),
        );
    if let Some(text) = reason.clone().or(body.clone()) {
        card = card.child(ui::para(text, xs(), p.text_muted).max_lines(4));
    }
    card = card.child(if approval {
        let mut answers = row().gap(4.).child(answer(
            "Approve",
            GateDecision::Approve { always: false },
            true,
        ));
        if *allow_always {
            answers = answers.child(answer(
                "Always",
                GateDecision::Approve { always: true },
                false,
            ));
        }
        let (run, gate) = (run_id.clone(), gate_ref.clone());
        answers
            .child(answer("Deny", GateDecision::Decline, false))
            .child(
                ui::outline("Reject…")
                    .on_press(move |s: &mut State| {
                        bridge::start_reject(s, run.clone(), gate.clone())
                    })
                    .build(k)
                    .key(format!("gate-reject-{gate_ref}")),
            )
    } else {
        ui::line("Answer it in the conversation.", xs(), p.text_faint)
    });
    // "No, do X instead", answered right here when opened from here.
    if approval && let Some(editor) = bridge::reject_editor(s, gate_ref) {
        card = card.child(editor);
    }
    card
}

/// One checklist line: status mark, title, and its detail when opened.
fn step_row(s: &State, row_: &Row) -> El {
    let p = &s.palette;
    let mark = |i: &'static rune::Icon, c| icon(i, 12.).color(c);
    let (key, mark, title, detail): (&str, El, String, Option<String>) = match row_ {
        Row::Tool {
            key,
            title,
            detail,
            status,
            reason,
        } => {
            let mark = match status {
                // Breathes at 15 fps (Rune's rotation loops draw at the
                // display's rate, uncapped).
                ToolStatus::Running => {
                    kit::busy_glyph("mark", &icons::LOADER_CIRCLE, true, 12., p.text_muted)
                }
                ToolStatus::Completed => mark(&icons::CHECK, p.success),
                ToolStatus::Failed => mark(&icons::CIRCLE_X, p.danger),
                ToolStatus::Stopped => mark(&icons::SQUARE, p.text_faint),
                ToolStatus::Declined => mark(&icons::BAN, p.text_faint),
            };
            let detail = match (reason, detail) {
                (Some(r), Some(d)) => Some(format!("{r}\n\n{d}")),
                (r, d) => r.clone().or(d.clone()),
            };
            let words = crate::chat::flow::tool_words(title);
            let words = match status {
                ToolStatus::Stopped => format!("{words}, stopped"),
                ToolStatus::Declined => format!("{words}, declined"),
                _ => words,
            };
            (key, mark, words, detail)
        }
        Row::Gate {
            key,
            headline,
            state,
            ..
        } => {
            let (i, color, verb) = match state {
                GateState::Open => (&icons::TRIANGLE_ALERT, p.warning, "Waiting"),
                GateState::Resolving(_) => (&icons::LOADER, p.text_muted, "Answering"),
                GateState::Closed(Some(GateDecision::Decline)) => {
                    (&icons::BAN, p.text_faint, "Declined")
                }
                GateState::Closed(Some(_)) => (&icons::CIRCLE_CHECK, p.success, "Approved"),
                GateState::Closed(None) => (&icons::CIRCLE_CHECK, p.text_faint, "Answered"),
            };
            let resolving = matches!(state, GateState::Resolving(_));
            let mark = if resolving {
                kit::busy_glyph("mark", i, true, 12., color)
            } else {
                mark(i, color)
            };
            (key, mark, format!("{verb}: {headline}"), None)
        }
        Row::RunNotice {
            key, text, failed, ..
        } => (
            key,
            if *failed {
                mark(&icons::CIRCLE_ALERT, p.danger)
            } else {
                mark(&icons::INFO, p.text_faint)
            },
            text.lines().next().unwrap_or_default().to_string(),
            text.contains('\n').then(|| text.clone()),
        ),
        Row::Skills { key, names } => (
            key,
            mark(&icons::BOOK_OPEN, p.text_faint),
            format!("Skills: {}", names.join(", ")),
            None,
        ),
        // The delegate call it took the place of, as its subagent.
        Row::Subagent { key, task, preview } => (
            key,
            mark(
                &icons::BOT,
                match task.status {
                    status if status.is_live() => p.accent,
                    zlo_client::orchestration::TaskStatus::Failed
                    | zlo_client::orchestration::TaskStatus::Interrupted => p.danger,
                    _ => p.text_faint,
                },
            ),
            format!("Subagent: {}", task.title),
            preview.clone(),
        ),
        _ => return el(),
    };
    let open = side(s).is_some_and(|x| x.activity.open.contains(key));
    let mut line = row()
        .key(format!("step-{key}"))
        .gap(8.)
        .px(4.)
        .py(3.)
        .items_center()
        .radius(6.)
        .child(row().w(14.).justify_center().child(mark))
        .child(ui::line(title, xs(), p.text_muted).grow(1.).min_w(0.));
    if detail.is_some() {
        let toggle_key = key.to_string();
        line = line
            .hover(p.hover)
            .hover_motion(motion::hover(), motion::hover())
            .press_scale(motion::press_card())
            .cursor(rune::Cursor::Pointer)
            .on_press(move |s: &mut State| {
                if let Some(x) = side_mut(s)
                    && !x.activity.open.remove(&toggle_key)
                {
                    x.activity.open.insert(toggle_key.clone());
                }
            });
    }
    let mut out = col().child(line);
    if open && let Some(detail) = detail {
        out = out.child(
            el().ml(22.)
                .mb(4.)
                .padding(8.)
                .radius(6.)
                .fill(p.hover)
                .child(ui::para(detail, xs(), p.text_muted)),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(rows: &[Row]) -> Vec<std::rc::Rc<Row>> {
        rows.iter().cloned().map(std::rc::Rc::new).collect()
    }

    fn user(t: &str) -> Row {
        Row::User {
            key: t.into(),
            text: t.into(),
            pending: false,
            attachments: Vec::new(),
            steer: None,
            scheduled: None,
        }
    }

    fn tool(k: &str) -> Row {
        Row::Tool {
            key: k.into(),
            title: k.into(),
            detail: None,
            status: ToolStatus::Completed,
            reason: None,
        }
    }

    #[test]
    fn turns_group_steps_newest_first() {
        let rows = [
            tool("early"),
            user("a"),
            tool("t1"),
            user("b"),
            user("c"),
            tool("t2"),
        ];
        let rows = shared(&rows);
        let t = turns(&rows);
        assert_eq!(t.len(), 3);
        assert_eq!(t[0].prompt, "c");
        assert_eq!(t[2].prompt, "");
    }

    /// The header speaks of the turn that was last, not of an older one that
    /// happened to use tools; a "no" and a stop are not failures.
    #[test]
    fn the_header_is_about_the_last_turn_and_a_no_is_not_a_failure() {
        let call = |status| Row::Tool {
            key: "k".into(),
            title: "builtin.shell".into(),
            detail: None,
            status,
            reason: None,
        };
        let rows = shared(&[
            user("a"),
            call(ToolStatus::Declined),
            call(ToolStatus::Stopped),
            user("b"),
        ]);
        let every = every_turn(&rows);
        assert_eq!(failed_steps(&every[0]), 0);
        assert!(every[1].prompt == "b" && every[1].steps.is_empty());
        assert_eq!(turns(&rows).len(), 1);
    }

    /// A delegate call drawn as its subagent row stays a step of its turn
    /// (review 8).
    #[test]
    fn a_launched_subagent_is_a_step_of_its_turn() {
        let subagent = Row::Subagent {
            key: "subagent:a".into(),
            task: Box::new(
                serde_json::from_value(serde_json::json!({
                    "taskId": "a", "title": "Look around", "status": "running"
                }))
                .expect("task decodes"),
            ),
            preview: Some("Reading flow.rs".into()),
        };
        let rows = [user("p"), tool("t1"), subagent];
        let rows = shared(&rows);
        let t = turns(&rows);
        assert_eq!(t.len(), 1);
        assert_eq!(
            t[0].steps.len(),
            2,
            "the call is still listed, as its subagent"
        );
    }
}
