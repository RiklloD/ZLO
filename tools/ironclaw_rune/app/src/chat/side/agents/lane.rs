//! One agent's lane: its mark, title and what it is on, over a track that
//! shows when it ran on the family's shared time axis (`scale`), with a
//! notch for every step the polls saw. Pressing a lane opens its drawer:
//! the whole result, the recent steps, and a line to write to the agent,
//! so looking at one or steering it never leaves the conversation. In a
//! narrow pane the drawer opens under its lane; a wide one keeps it in an
//! inspector beside the lanes ([`inspector`]).

use chrono::{Local, TimeZone};
use rune::{Color, El, col, el, icon, row};
use rune_kit::{Kit, TextInput};

use super::super::flash;
use super::super::ui::{self, sm, sm_med, tiny, xs};
use super::view::{Group, Plan, engine, mark, outcome_ink, run_of, span, status, title};
use super::{Beat, Member, cancel, open_tracked, send_reply};
use crate::design::kit;
use crate::design::motion;
use crate::icons;
use crate::state::State;

/// A lane's padding outside its plate, and inside it.
pub(super) const OUTER: f32 = 6.;
pub(super) const INNER: f32 = 8.;
/// A track's height, and its bar's.
const TRACK_H: f32 = 10.;
const BAR_H: f32 = 6.;
/// A live agent this long without a new step says so.
const QUIET_AFTER_MS: i64 = 90_000;
/// Steps a drawer lists.
const TRAIL: usize = 8;

fn clock(at: i64) -> String {
    Local
        .timestamp_millis_opt(at)
        .single()
        .map(|t| t.format("%H:%M").to_string())
        .unwrap_or_default()
}

/// The beats kept for `m`'s task.
fn beats<'a>(s: &'a State, m: &Member<'_>) -> &'a [Beat] {
    m.task
        .and_then(|t| s.workspace.agents.beats.get(&t.task_id))
        .map_or(&[], Vec::as_slice)
}

/// How long a live agent has shown nothing new, once that is long enough
/// to say. Measured from the last step the tab saw, so only for agents it
/// has watched for a while.
pub(super) fn quiet_for(beats: &[Beat], live: bool, now: i64) -> Option<i64> {
    let last = beats.iter().rev().find(|b| !b.mine)?;
    (live && now - last.at >= QUIET_AFTER_MS).then_some(now - last.at)
}

/// Tools that change or run something, as against reading.
fn acts(tool: &str) -> bool {
    let tool = tool.to_ascii_lowercase();
    [
        "edit", "write", "bash", "shell", "exec", "apply", "patch", "run", "create", "delete",
    ]
    .iter()
    .any(|word| tool.contains(word))
}

/// The time axis over the lanes: a clock time where each burst of work
/// starts, and "now" (or the last finish) at the right end.
pub(super) fn axis(s: &State, plan: &Plan<'_>) -> El {
    let p = &s.palette;
    let mut line = el().key("agents-axis").w(plan.track_w).h(14.).a11y_hidden();
    let last = plan.scale.bursts.len().saturating_sub(1);
    for (ix, burst) in plan.scale.bursts.iter().enumerate() {
        // A burst too narrow for a label goes without.
        if burst.w >= 40. {
            line = line.child(el().absolute(burst.x, 0.).child(ui::line(
                clock(burst.start),
                tiny(),
                p.text_faint,
            )));
        }
        if ix == last && burst.w >= 96. {
            let live = burst.end >= plan.now - 1_000;
            line = line.child(row().absolute(burst.x, 0.).w(burst.w).justify_end().child(
                ui::line(
                    if live { "now".into() } else { clock(burst.end) },
                    tiny(),
                    p.text_faint,
                ),
            ));
        }
    }
    el().w_full().px(OUTER + INNER).pt(4.).child(line)
}

/// A lane's track: the axis as hairlines (one per burst, the folded gaps
/// left open), the agent's run as a bar on it, a notch per step seen.
fn track(s: &State, m: &Member<'_>, plan: &Plan<'_>, run: (i64, i64), group: Group) -> El {
    let p = &s.palette;
    // A run with no length (it failed before its first turn) is a point
    // on the axis, not a bar.
    let point = run.1 - run.0 < 1_000;
    let (x, w) = plan.scale.bar(run.0, run.1, if point { BAR_H } else { 3. });
    let mut track = el()
        .key(format!("{}-track", m.key))
        .w(plan.track_w)
        .h(TRACK_H)
        .a11y_hidden();
    for burst in &plan.scale.bursts {
        track = track.child(
            el().absolute(burst.x, (TRACK_H - 1.) / 2.)
                .size(burst.w, 1.)
                .fill(p.border),
        );
    }
    // Asked for, then waited to start: a thin lead-in before the bar.
    let queued = m
        .task
        .map(|t| t.created_at)
        .filter(|at| *at > 0 && *at < run.0)
        .map(|at| plan.scale.x(at))
        .filter(|from| x - from >= 3.);
    if let Some(from) = queued {
        track = track.child(
            el().absolute(from, (TRACK_H - 2.) / 2.)
                .size(x - from, 2.)
                .fill(p.border_strong),
        );
    }
    track = track.child(
        el().key("bar")
            .absolute(x, (TRACK_H - BAR_H) / 2.)
            .size(w, BAR_H)
            .radius(BAR_H / 2.)
            .fill(match group {
                Group::Done => p.text_muted,
                Group::Stopped => p.border_strong,
                other => other.color(p),
            }),
    );
    // The newest steps only: a long run's would merge into a smear.
    for beat in beats(s, m).iter().rev().filter(|b| !b.mine).take(40) {
        let at = plan.scale.x(beat.at);
        if at > x + 2. && at < x + w - 2. {
            // Reading cuts a thin notch; changing or running something a
            // wider one, through the whole track.
            let heavy = beat.tool.as_deref().is_some_and(acts);
            let (nw, nh) = if heavy { (2., TRACK_H) } else { (1.5, BAR_H) };
            track = track.child(
                el().absolute(at - nw / 2., (TRACK_H - nh) / 2.)
                    .size(nw, nh)
                    .fill(p.surface),
            );
        }
    }
    track
}

/// One agent's lane. Pressing it opens its drawer.
pub(super) fn lane(s: &State, k: &Kit, m: &Member<'_>, open: Option<&str>, plan: &Plan<'_>) -> El {
    let p = &s.palette;
    let (word, group) = status(s, m.row, m.task);
    let live = matches!(group, Group::Needs | Group::Working);
    let here = m.thread.as_deref().is_some_and(|t| Some(t) == open);
    let drawn = plan.selected == Some(m.key.as_str());
    let name = title(s, m);
    let run = run_of(s, m, plan.now);
    let steps = beats(s, m);
    let quiet = quiet_for(steps, group == Group::Working, plan.now);
    // A filtered list is flat: an agent's parent may not be in it.
    let depth = if plan.filter.is_some() {
        0
    } else {
        m.depth.saturating_sub(1).min(4)
    };
    let indent = depth as f32 * 14.;

    let mut head = row()
        .w_full()
        .min_h(22.)
        .pl(indent)
        .gap(6.)
        .items_center()
        .child(mark(p, &m.key, group, m.task.is_none() && word == "Idle"))
        .child(
            ui::line(
                name.clone(),
                if m.depth == 0 { sm_med() } else { sm() },
                p.text,
            )
            .shrink()
            .min_w(0.)
            .help_when_truncated(name.clone()),
        );
    if m.depth == 0 {
        head = head.child(row().child(ui::line("Main", tiny(), p.text_faint)));
    }
    head = head.child(ui::grow());
    if let Some((logo, model)) = engine(s, m) {
        head = head.child(logo.help(model));
    }
    if here {
        head = head.child(row().child(ui::line("Viewing", tiny(), p.text_faint)));
    } else if let Some((start, end)) = run.filter(|(start, end)| end - start >= 1_000) {
        // A slot of its own width: a long title shortens, the time stays
        // whole, and the logos before it line up down the pane.
        head = head.child(row().w(42.).justify_end().child(ui::line(
            span((end - start) / 1000),
            xs(),
            p.text_faint,
        )));
    }

    // One line under the title: what a live agent is on, what came of a
    // finished one, else where it stands.
    let latest = steps.iter().rev().find(|b| !b.mine);
    let progress = m.task.filter(|_| live).and_then(|t| t.progress.as_ref());
    let (note, ink) = match m.task {
        Some(t) if t.error.as_deref().is_some_and(|e| !e.trim().is_empty()) => (
            t.error.clone().unwrap_or_default(),
            outcome_ink(p, group, p.text_muted),
        ),
        _ if group == Group::Needs => ("Waiting for you".to_string(), p.warning),
        _ if quiet.is_some() => (
            format!("No new output · {}", span(quiet.unwrap_or(0) / 1000)),
            p.warning,
        ),
        _ if live => (
            progress
                .and_then(|g| g.latest_output.clone().or(g.last_tool.clone()))
                .or(latest.map(|b| b.text.clone()))
                .unwrap_or_else(|| word.to_string()),
            p.text_muted,
        ),
        Some(t) if t.summary.as_deref().is_some_and(|x| !x.trim().is_empty()) => {
            (t.summary.clone().unwrap_or_default(), p.text_muted)
        }
        _ => (word.to_string(), p.text_faint),
    };
    let first_line = note.trim().lines().next().unwrap_or_default().to_string();
    let mut sub = row().w_full().pl(indent + 22.).gap(6.).items_center();
    // What kind of step a live agent is on: reading, editing, running.
    let tool = progress
        .and_then(|g| g.last_tool.clone())
        .or_else(|| latest.and_then(|b| b.tool.clone()))
        .filter(|tool| group == Group::Working && quiet.is_none() && *tool != first_line);
    if let Some(tool) = tool {
        sub = sub.child(
            row()
                .max_w(72.)
                .child(ui::line(tool, ui::MONO_XS, p.text_faint).shrink().min_w(0.)),
        );
    }
    let sub = sub.child(ui::line(first_line, xs(), ink).grow(1.).min_w(0.));

    let mut press = col()
        .key(format!("agent-{}-head", m.key))
        .w_full()
        .px(INNER)
        .pt(6.)
        .pb(if drawn && plan.inline { 6. } else { 7. })
        .gap(2.)
        .radius(8.)
        .child(head)
        .child(sub);
    if m.depth > 0
        && let Some(run) = run
    {
        press = press.child(el().w_full().pt(4.).child(track(s, m, plan, run, group)));
    }
    let mut plate = col()
        .key(format!("agent-{}", m.key))
        // Live-sorted: a resort glides, an arrival wipes in, in commits
        // that animate.
        .motion(motion::row_resort())
        .transition(rune::Transition::reveal(rune::Edge::Top))
        .w_full()
        .radius(8.)
        .fill(if here || drawn {
            p.active
        } else {
            Color::TRANSPARENT
        });
    // The open conversation's own lane has nothing to open or write to
    // unless it left a result.
    if here && m.task.is_none() {
        return el().w_full().px(OUTER).child(plate.child(press));
    }
    let (key, menu_key) = (m.key.clone(), m.key.clone());
    let press = press
        .role("button")
        .label(format!("{name}: {word}"))
        .expanded(drawn)
        .focusable(true)
        .focus_ring(2., -2., crate::design::kit(p).c.border_focus)
        .hover(p.hover)
        .press(p.hover)
        .hover_motion(motion::hover(), motion::hover())
        .cursor(rune::Cursor::Pointer)
        .on_secondary_press(move |s: &mut State, at, tx| super::lane_menu(s, &menu_key, at, tx))
        .on_press(move |s: &mut State| {
            let nav = &mut s.workspace.agents;
            if nav.drawer.as_deref() == Some(key.as_str()) {
                nav.drawer = None;
            } else {
                nav.drawer = Some(key.clone());
                // A message half-written to another agent is not this one's.
                nav.reply.clear();
            }
        });
    plate = plate.child(press);
    // Beside the lanes in a wide pane, the inspector holds the drawer.
    if drawn && plan.inline {
        plate = plate.child(
            el().w_full()
                .pl(INNER + indent + 7.)
                .pr(INNER)
                .pb(10.)
                .child(drawer(s, k, m, here)),
        );
    }
    el().w_full().px(OUTER).child(plate)
}

/// A wide pane's inspector: the picked agent's name and its drawer, in a
/// column of its own beside the lanes, so reading a long result never
/// moves them.
pub(super) fn inspector(s: &State, k: &Kit, m: &Member<'_>, open: Option<&str>) -> El {
    let p = &s.palette;
    let (_, group) = status(s, m.row, m.task);
    let here = m.thread.as_deref().is_some_and(|t| Some(t) == open);
    col()
        .key(format!("agents-inspector-{}", m.key))
        .transition(motion::fade())
        .w_full()
        .px(16.)
        .pt(12.)
        .gap(10.)
        .child(
            row()
                .w_full()
                .gap(6.)
                .items_center()
                .child(mark(p, &format!("inspect-{}", m.key), group, false))
                .child(ui::line(title(s, m), sm_med(), p.text).shrink().min_w(0.)),
        )
        .child(drawer(s, k, m, here))
}

/// An agent's drawer: who runs it and since when, all of what came of it,
/// its recent steps, the way to its conversation, and a line to write to
/// it. A rule in the agent's state colour runs down its side.
fn drawer(s: &State, k: &Kit, m: &Member<'_>, here: bool) -> El {
    let p = &s.palette;
    let (word, group) = status(s, m.row, m.task);
    let live = matches!(group, Group::Needs | Group::Working);
    let steps = beats(s, m);
    let mut out = col().grow(1.).min_w(0.).pl(12.).gap(10.);

    let mut facts = row().w_full().gap(5.).items_center();
    if let Some((logo, model)) = engine(s, m) {
        facts = facts
            .child(logo)
            .child(ui::line(model, xs(), p.text_muted).shrink().min_w(0.))
            .child(ui::line("·", xs(), p.text_faint));
    }
    facts = facts.child(
        ui::line(
            word,
            xs(),
            match group {
                Group::Needs | Group::Failed => group.color(p),
                _ => p.text_faint,
            },
        )
        .shrink()
        .min_w(0.),
    );
    if let Some(start) = m
        .task
        .map(|t| t.started_at.unwrap_or(t.created_at))
        .filter(|t| *t > 0)
    {
        facts = facts
            .child(ui::line("·", xs(), p.text_faint))
            .child(row().child(ui::line(
                format!("since {}", clock(start)),
                xs(),
                p.text_faint,
            )));
    }
    out = out.child(facts);

    let result = m.task.and_then(|t| {
        t.error
            .clone()
            .map(|e| (e, true))
            .or_else(|| t.summary.clone().map(|x| (x, false)))
            .map(|(text, failed)| (text.trim().to_string(), failed))
            .filter(|(text, _)| !text.is_empty())
    });
    if let Some((text, failed)) = &result {
        out = out.child(
            kit::selectable(k, text.clone())
                .key(format!("agent-{}-result", m.key))
                .font(xs())
                .color(if *failed {
                    outcome_ink(p, group, p.text)
                } else {
                    p.text
                })
                .wrap()
                .w_full()
                .max_lines(60),
        );
    }

    if !steps.is_empty() {
        let mut trail =
            col()
                .w_full()
                .gap(4.)
                .child(ui::line("RECENT STEPS", ui::micro_semi(), p.text_faint));
        let from = steps.len().saturating_sub(TRAIL);
        for (ix, beat) in steps.iter().enumerate().skip(from) {
            let newest = ix + 1 == steps.len();
            let mut words = col().grow(1.).min_w(0.);
            if beat.mine {
                words = words.child(ui::line("You", tiny(), p.text_faint));
            } else if let Some(tool) = beat.tool.as_deref().filter(|t| *t != beat.text) {
                words = words.child(ui::line(tool.to_string(), ui::MONO_XS, p.text_faint));
            }
            words = words.child(
                ui::para(
                    beat.text.trim().to_string(),
                    xs(),
                    if beat.mine || (newest && live) {
                        p.text
                    } else {
                        p.text_muted
                    },
                )
                .max_lines(3),
            );
            trail = trail.child(
                row()
                    .key(format!("beat-{}-{ix}", beat.at))
                    // A step the person's own press brought wipes in.
                    .transition(motion::reveal())
                    .w_full()
                    .gap(8.)
                    .items_start()
                    .child(row().w(32.).pt(1.).child(ui::line(
                        clock(beat.at),
                        tiny(),
                        p.text_faint,
                    )))
                    .child(words),
            );
        }
        out = out.child(trail);
    } else if live {
        out = out.child(ui::line(
            "Its steps show here as it works.",
            xs(),
            p.text_faint,
        ));
    }

    let mut actions = row().w_full().gap(6.).items_center().flex_wrap();
    if let Some(thread) = m.thread.clone().filter(|_| !here) {
        actions = actions.child(
            ui::outline("Open conversation")
                .icon(&icons::ARROW_UP_RIGHT)
                .on_press(move |s: &mut State| open_tracked(s, thread.clone()))
                .build(k)
                .key(format!("agent-open-{}", m.key)),
        );
    }
    if let Some((text, _)) = &result {
        let copied = flash::shows(s, "agent-copy");
        let copy = text.clone();
        actions = actions.child(
            ui::btn(if copied { "Copied" } else { "Copy" })
                .icon(if copied { &icons::CHECK } else { &icons::COPY })
                .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                    tx.copy(copy.clone());
                    flash::flash(s, "agent-copy", tx);
                })
                .build(k)
                .key(format!("agent-copy-{}", m.key)),
        );
        if !here {
            let quote = text.clone();
            actions = actions.child(
                ui::btn("Quote in reply")
                    .icon(&icons::CORNER_UP_RIGHT)
                    .on_press(move |s: &mut State| super::quote(s, &quote))
                    .build(k)
                    .key(format!("agent-quote-{}", m.key)),
            );
        }
    }
    if let Some(task) = m.task
        && task.status.is_live()
        && !task.cancel_requested
    {
        let (parent, id) = (task.parent_thread_id.clone(), task.task_id.clone());
        actions = actions.child(
            ui::btn("Stop")
                .icon(&icons::CIRCLE_STOP)
                .on_press(move |s: &mut State| cancel(s, parent.clone(), id.clone()))
                .build(k)
                .key(format!("agent-cancel-{}", task.task_id)),
        );
    }
    out = out.child(actions);

    // A line to the agent: a message in its own conversation, sent from
    // here. Only in the drawer the person opened: an agent a wide pane
    // shows by itself can change under a half-written message.
    let picked = s.workspace.agents.drawer.as_deref() == Some(m.key.as_str());
    if !picked && !here && m.thread.is_some() {
        let key = m.key.clone();
        out = out.child(
            row().w_full().child(
                ui::btn(match group {
                    Group::Needs => "Answer it",
                    Group::Working => "Steer it",
                    _ => "Ask a follow-up",
                })
                .icon(&icons::CORNER_UP_RIGHT)
                .on_press(move |s: &mut State| {
                    let nav = &mut s.workspace.agents;
                    nav.drawer = Some(key.clone());
                    nav.reply.clear();
                    nav.reply.focused = true;
                })
                .build(k)
                .key(format!("agent-write-{}", m.key)),
            ),
        );
    }
    if let Some(thread) = m.thread.clone().filter(|_| !here && picked) {
        let task = m.task.map(|t| t.task_id.clone());
        let sending = s.workspace.agents.sending;
        let (to, about) = (thread.clone(), task.clone());
        out = out.child(
            row()
                .w_full()
                .gap(4.)
                .items_center()
                .child(
                    row().grow(1.).min_w(0.).child(
                        TextInput::new(&s.workspace.agents.reply)
                            .width(None)
                            .placeholder(match group {
                                Group::Needs => "Answer it…",
                                Group::Working => "Steer it…",
                                _ => "Ask a follow-up…",
                            })
                            .label("Message this agent")
                            .on_edit(|s: &mut State| &mut s.workspace.agents.reply)
                            .on_submit(move |s: &mut State, _| {
                                send_reply(s, to.clone(), about.clone())
                            })
                            .build(k)
                            .key(format!("agent-reply-{}", m.key)),
                    ),
                )
                .child(
                    ui::busy(
                        ui::primary("Send").on_press(move |s: &mut State| {
                            send_reply(s, thread.clone(), task.clone())
                        }),
                        sending,
                    )
                    .disabled(sending || s.workspace.agents.reply.text.trim().is_empty())
                    .build(k)
                    .key(format!("agent-send-{}", m.key)),
                ),
        );
    }
    row()
        .key(format!("agent-{}-drawer", m.key))
        .transition(motion::reveal())
        .w_full()
        .child(el().w(2.).self_stretch().radius(1.).fill(match group {
            Group::Done | Group::Stopped => p.border_strong,
            other => other.color(p),
        }))
        .child(out)
}

/// The agents waiting on the person, pinned over everything else: a
/// subagent deep in the tree never stalls the family unseen. Pressing one
/// opens its drawer, ready for the answer.
pub(super) fn waiting(s: &State, fam: &[Member<'_>], open: Option<&str>) -> El {
    let p = &s.palette;
    let blocked: Vec<&Member<'_>> = fam
        .iter()
        .filter(|m| m.depth > 0 && status(s, m.row, m.task).1 == Group::Needs)
        .filter(|m| m.thread.as_deref() != open)
        .collect();
    if blocked.is_empty() {
        return el().key("agents-waiting");
    }
    let mut strip = col()
        .key("agents-waiting")
        .transition(motion::reveal())
        .w_full()
        .radius(8.)
        .border(1., p.warning.alpha(0.45))
        .child(row().w_full().px(10.).pt(8.).pb(2.).child(ui::line(
            if blocked.len() == 1 {
                "WAITING FOR YOU".to_string()
            } else {
                format!("{} WAITING FOR YOU", blocked.len())
            },
            ui::micro_semi(),
            p.warning,
        )));
    for m in blocked {
        let key = m.key.clone();
        let name = title(s, m);
        strip = strip.child(
            el().w_full().px(2.).child(
                ui::hover_row(s, format!("agents-waiting-{}", m.key))
                    .role("button")
                    .label(format!("Answer {name}"))
                    .child(ui::line(name, sm(), p.text).grow(1.).min_w(0.))
                    .child(row().child(ui::line("Answer", xs(), p.text_muted)))
                    .child(icon(&icons::CORNER_UP_RIGHT, 12.).color(p.text_faint))
                    .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                        let nav = &mut s.workspace.agents;
                        nav.results = false;
                        nav.filter = None;
                        nav.drawer = Some(key.clone());
                        nav.reply.clear();
                        nav.reply.focused = true;
                        tx.scroll_into_view(format!("agent-{key}"));
                    }),
            ),
        );
    }
    el().w_full().px(OUTER + 4.).pt(6.).child(strip.pb(4.))
}
