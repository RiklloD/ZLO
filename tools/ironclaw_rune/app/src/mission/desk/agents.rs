//! Agents: who is at work now, computer by computer, each with those it
//! sent under it. What waits on the person says what it asks. A press goes
//! to its planet and opens its sheet; one is stopped from here, in two
//! presses, for a stop cannot be taken back.

use std::collections::HashSet;
use std::time::Duration;

use rune::{El, Tx, col, el, row, text};
use zlo_client::{Client, ClientError};

use super::crew::{self, Agent, Crew};
use super::parts::{self, APART, GAP, GUTTER, HANG};
use crate::chat::side::machines;
use crate::design::motion;
use crate::icons;
use crate::mission::model::NodeId;
use crate::mission::sky::Sign;
use crate::mission::{optics, pane, phrase, words};
use crate::remote::EnvState;
use crate::state::State;

const LOGO: f32 = 15.;
/// How far one agent's helpers are set in under it.
const SET_IN: f32 = LOGO + GAP;
/// How long "Stop?" waits for its second press.
const ARMED_FOR: Duration = Duration::from_secs(4);

/// The stops asked for here.
#[derive(Default)]
pub struct Stops {
    /// The agent whose stop was pressed once.
    pub armed: Option<String>,
    /// Those told to stop, until they have.
    pub told: HashSet<String>,
}

/// Go to an agent: its sheet beside its planet. One the map does not list
/// opens by the closest one above it that it does.
fn go(s: &mut State, computer: &str, agent: &Agent, tx: &mut Tx) {
    tx.animated();
    let store = &s.mission.store;
    let listed = [Some(&agent.id), agent.parent.as_ref()]
        .into_iter()
        .flatten()
        .find(|id| store.locate(id).is_some())
        .cloned();
    if let Some(id) = listed {
        let node = match store.task(&id) {
            Some(_) => NodeId::Task(id),
            None => NodeId::Project(id),
        };
        crate::mission::open_node(s, &node, tx);
    } else if s.onboarding.computer.key() == computer {
        if s.mission.sky.planet(&agent.profile_id).is_some() {
            crate::mission::focus_profile(s, &agent.profile_id);
        }
        crate::mission::sheet::open(s, &agent.id, agent.title.clone(), false, tx);
    } else {
        crate::remote::peers::focus_thread(s, computer, agent.id.clone());
    }
}

/// End what `id` is doing: as the task it is to `parent`, with everything it
/// sent; else its running turn, or those it waits for.
async fn end(c: Client, id: String, parent: Option<String>) -> Result<(), ClientError> {
    if let Some(parent) = parent {
        // silent-ok: a computer that keeps no task of it still has its run.
        let tasks = c.thread_tasks(&parent).await.map(|t| t.tasks);
        let task = tasks
            .iter()
            .flatten()
            .find(|t| t.status.is_live() && t.child_thread_id.as_deref() == Some(id.as_str()));
        if let Some(task) = task {
            return c.cancel_task(&task.task_id).await.map(|_| ());
        }
    }
    if let Some(run) = c.thread_queue(&id).await?.active_run_id {
        return c.cancel_run(&id, &run).await.map(|_| ());
    }
    for task in c.thread_tasks(&id).await?.tasks {
        if task.status.is_live() {
            c.cancel_task(&task.task_id).await?;
        }
    }
    Ok(())
}

pub(super) fn stop(s: &mut State, computer: &str, agent: &Agent, tx: &mut Tx) {
    tx.animated();
    let stops = &mut s.mission.desk.stops;
    if stops.armed.as_ref() != Some(&agent.id) {
        stops.armed = Some(agent.id.clone());
        let id = agent.id.clone();
        crate::jobs::after_if(s, ARMED_FOR, move |s, tx| {
            let armed = &mut s.mission.desk.stops.armed;
            let still = armed.as_ref() == Some(&id);
            if still {
                *armed = None;
                tx.animated();
            }
            still
        });
        return;
    }
    stops.armed = None;
    stops.told.insert(agent.id.clone());
    #[cfg(test)]
    let asked = (computer.to_string(), format!("stop {}", agent.id));
    #[cfg(test)]
    s.mission.desk.asked.push(asked);
    let (id, parent) = (agent.id.clone(), agent.parent.clone());
    let (told, title, key) = (id.clone(), agent.title.clone(), computer.to_string());
    super::ask(
        s,
        computer,
        move |c| end(c, id, parent),
        move |s, result, tx| {
            if let Err(e) = result {
                s.mission.desk.stops.told.remove(&told);
                let why = phrase::refusal(&e);
                crate::mission::notice(s, format!("\u{201c}{title}\u{201d} goes on. {why}"), tx);
            }
            crate::workspace::refresh_inbox(s);
            crate::remote::peers::refresh_one(s, &key);
            crate::mission::live::refetch(s, tx);
        },
    );
}

/// The end of a row's first line: how long, and under the pointer the way to
/// stop it.
fn end_of(s: &State, computer: &str, agent: &Agent) -> El {
    let since = agent.since.map(|x| words::span(x, s.mission.now_ms()));
    let time = since.map(|x| parts::time(s, x));
    let key = format!("mc-agent-stop-{}", agent.id);
    let (on, who) = (computer.to_string(), agent.clone());
    let press = move |s: &mut State, tx: &mut Tx| stop(s, &on, &who, tx);
    if s.mission.desk.stops.armed.as_ref() == Some(&agent.id) {
        return el()
            .h(19.)
            .child(
                pane::word(s, &key, "Stop it?")
                    .pin(None, Some(-5.), Some(-HANG), None)
                    .fill(optics::wash_hover(&s.palette))
                    .on_press(press),
            )
            .w(58.);
    }
    if s.mission.desk.stops.told.contains(&agent.id) {
        return el().h(19.);
    }
    el().h(19.)
        .min_w(18.)
        .child(row().justify_end().group_opacity(1., 0.).children(time))
        .child(
            el().pin(None, Some(-4.), Some(-6.), None)
                .group_opacity(0., 1.)
                .child(pane::sign_button(s, &key, &icons::CIRCLE_STOP, "Stop it").on_press(press)),
        )
}

/// One on a computer that does not answer: what it was last heard doing.
fn last_heard(s: &State, computer: &str, agent: Agent) -> El {
    let p = &s.palette;
    let (on, who) = (computer.to_string(), agent.clone());
    let mut said = col().grow(1.).min_w(0.).gap(1.).child(
        row()
            .w_full()
            .child(parts::name(agent.title.clone(), p.text_muted)),
    );
    if let Some(doing) = &agent.doing {
        said = said.child(parts::under(vec![(
            format!("Last heard: {doing}"),
            p.text_faint,
        )]));
    }
    parts::thread_row(
        s,
        format!("mc-agent-{}", agent.id),
        agent.title.clone(),
        &agent.id,
    )
    .on_press(move |s: &mut State, tx: &mut Tx| go(s, &on, &who, tx))
    .child(parts::sign(
        parts::engine(s, &agent.engine, LOGO).opacity(0.6),
        LOGO,
    ))
    .child(said)
}

fn agent_row(s: &State, computer: &str, agent: Agent) -> El {
    let p = &s.palette;
    let told = s.mission.desk.stops.told.contains(&agent.id);
    let doing = if told {
        Some("Stopping".to_string())
    } else {
        agent.doing.clone()
    };
    let ink = if agent.sign == Sign::Asks && !told {
        optics::orange(p)
    } else {
        p.text_muted
    };
    let spoken = [Some(agent.title.clone()), doing.clone()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
    let mut said = col().grow(1.).min_w(0.).gap(1.).child(
        row()
            .w_full()
            .gap(10.)
            .child(parts::name(
                agent.title.clone(),
                if agent.depth == 0 {
                    p.text
                } else {
                    p.text.mix(p.text_muted, 0.45)
                },
            ))
            .child(end_of(s, computer, &agent)),
    );
    if let Some(doing) = doing {
        said = said.child(if agent.sign == Sign::Asks && !told {
            text(doing)
                .font(optics::line())
                .color(ink)
                .w_full()
                .wrap_anywhere()
                .max_lines(2)
        } else {
            parts::under(vec![(doing, ink)])
        });
    }
    let (on, who) = (computer.to_string(), agent.clone());
    let mut line = parts::thread_row(s, format!("mc-agent-{}", agent.id), spoken, &agent.id)
        .motion(motion::row_resort())
        .transition(motion::reveal())
        .on_press(move |s: &mut State, tx: &mut Tx| go(s, &on, &who, tx))
        .child(parts::sign(parts::engine(s, &agent.engine, LOGO), LOGO))
        .child(said);
    if agent.depth > 0 {
        line = line.pl(HANG + agent.depth as f32 * SET_IN);
        // The line it hangs from, down from who sent it.
        for level in 0..agent.depth {
            line = line.child(
                el().pin(
                    Some(HANG + level as f32 * SET_IN + LOGO / 2. - 0.5),
                    Some(0.),
                    None,
                    Some(0.),
                )
                .w(1.)
                .fill(p.border_strong)
                .inert(),
            );
        }
    }
    line
}

/// One that ended: its name and when, quietly; one that broke says so.
fn ended(s: &State, computer: &str, agent: Agent) -> El {
    let p = &s.palette;
    let broke = agent.sign == Sign::Broken;
    let ago = agent
        .since
        .map(|x| words::span(x, s.mission.now_ms()))
        .map(|x| parts::time(s, x));
    let mut said = col().grow(1.).min_w(0.).gap(1.).child(
        row()
            .w_full()
            .gap(10.)
            .child(parts::name(
                agent.title.clone(),
                if agent.sign == Sign::News {
                    p.text
                } else {
                    p.text_muted
                },
            ))
            .children(ago),
    );
    if broke {
        said = said.child(parts::under(vec![(
            "Stopped on an error".into(),
            optics::crimson(p),
        )]));
    }
    let (on, who) = (computer.to_string(), agent.clone());
    parts::thread_row(
        s,
        format!("mc-agent-{}", agent.id),
        agent.title.clone(),
        &agent.id,
    )
    .py(5.)
    .motion(motion::row_resort())
    .on_press(move |s: &mut State, tx: &mut Tx| go(s, &on, &who, tx))
    .child(parts::sign(
        parts::engine(s, &agent.engine, LOGO).opacity(0.6),
        LOGO,
    ))
    .child(said)
}

/// How a computer with nobody to list stands, in a word or two.
fn standing(crew: &Crew) -> String {
    match &crew.state {
        EnvState::Connected if !crew.known => "Reading its list".into(),
        EnvState::Connected => match crew.at_work.len() {
            0 => "Nobody at work".into(),
            n => format!("{n} at work"),
        },
        EnvState::Connecting => "Connecting".into(),
        EnvState::Asleep => "Asleep".into(),
        EnvState::Saved => "Not connected yet".into(),
        EnvState::Blocked(_) => "Not connected".into(),
    }
}

fn section(s: &State, crew: Crew, alone: bool) -> El {
    let p = &s.palette;
    let away = !crew.answers();
    let mut out = col()
        .key(format!("mc-crew-{}", crew.key))
        .w_full()
        .gap(3.)
        .role("group")
        .label(format!("{}, {}", crew.label, standing(&crew)));
    if !alone {
        out = out.child(
            row()
                .w_full()
                .px(GUTTER)
                .pb(3.)
                .gap(GAP)
                .center_y()
                .child(rune::icon(machines::glyph(&crew.label), LOGO).color(p.text_faint))
                .child(
                    el().shrink().min_w(0.).child(
                        text(crew.label.clone())
                            .font(optics::word())
                            .color(if away { p.text_faint } else { p.text_muted })
                            .truncate(),
                    ),
                )
                .child(el().grow(1.))
                .child(
                    text(standing(&crew))
                        .font(optics::small())
                        .color(p.text_faint),
                ),
        );
    }
    let Crew {
        key,
        at_work,
        finished,
        ..
    } = crew;
    out = out.child(parts::rows(at_work.into_iter().map(|a| {
        if away {
            last_heard(s, &key, a)
        } else {
            agent_row(s, &key, a)
        }
    })));
    if !finished.is_empty() {
        out = out
            .child(parts::heading("Finished lately", p.text_faint).pt(12.))
            .child(parts::rows(finished.into_iter().map(|a| ended(s, &key, a))));
    }
    out
}

/// "Five agents at work".
fn lead(crews: &[Crew]) -> String {
    let answer = crews.iter().filter(|c| c.answers());
    match answer.map(|c| c.at_work.len()).sum() {
        0 => "Nobody is at work".into(),
        1 => "One agent at work".into(),
        n => format!("{} agents at work", phrase::capital(&phrase::count(n))),
    }
}

pub fn view(s: &State) -> El {
    let crews = crew::crews(s);
    // Computers with somebody on them first; the rest keep their order.
    let alone = crews.len() < 2;
    let mut list = col().w_full().gap(APART);
    let idle = crews
        .iter()
        .all(|c| c.at_work.is_empty() && c.finished.is_empty());
    list = list.child(if idle && alone {
        let then = "Whoever you send off shows up here, with what they are doing.";
        parts::empty(s, "Nobody is at work", then)
    } else {
        parts::lead(s, lead(&crews))
    });
    for crew in crews {
        list = list.child(section(s, crew, alone));
    }
    el().key("mc-agents")
        .w_full()
        .h_full()
        .child(parts::scroll("mc-agents-scroll", list).h_full())
}
