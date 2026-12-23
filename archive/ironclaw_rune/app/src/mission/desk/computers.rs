//! Computers: each one as something grasped in a second. Its name, one
//! sentence for how it is, four numbers, the last two minutes of its
//! processor as one line, and who is on it. Where it is and what it runs are
//! a press away, under its name.

use std::collections::VecDeque;

use rune::{Cursor, El, LineCap, Shape, Tx, canvas, col, el, row, text};
use zlo_client::peer::EnvironmentResources;

use super::crew::{self, Agent};
use super::parts::{self, GUTTER, HANG};
use crate::chat::side::computer::{
    self, GB, GIB, Pressure, Reading, STRIP, amount, disk_pressure, disk_share, memory_pressure,
    memory_share, temperature_pressure,
};
use crate::chat::side::machines::{self, Machine, Step};
use crate::design::motion;
use crate::icons;
use crate::mission::{optics, pane, phrase};
use crate::remote::{EnvState, config_sync, pairing};
use crate::state::{Page, State};

/// Between two computers: only room keeps them apart.
const APART: f32 = 34.;
/// How high the line of the last two minutes stands.
const LINE_H: f32 = 34.;

fn percent(share: f64) -> String {
    format!("{:.0}%", share * 100.)
}

/// What presses it now, the worst first, each in words.
fn pressed(r: &Reading<'_>) -> Vec<String> {
    let (cpu, busy) = r.busy;
    let mut out: Vec<(Pressure, String)> = Vec::new();
    if busy > Pressure::Calm {
        out.push((busy, format!("busy: CPU {}", percent(cpu))));
    }
    if let Some(share) = memory_share(r.now) {
        let left = amount(r.now.memory_available_bytes, GIB);
        out.push((
            memory_pressure(share),
            format!("only {left} of memory left"),
        ));
    }
    let left = amount(r.now.disk_available_bytes, GB);
    out.push((disk_pressure(r.now), format!("only {left} of disk left")));
    if let Some(c) = r.now.cpu_temperature_c {
        out.push((temperature_pressure(c), format!("running hot at {c:.0} °C")));
    }
    out.retain(|(pressure, _)| *pressure > Pressure::Calm);
    out.sort_by_key(|(pressure, _)| std::cmp::Reverse(*pressure));
    out.into_iter().map(|(_, words)| words).collect()
}

/// What waits for it: the person's words, and what is to start there.
fn held(s: &State, key: &str) -> Option<String> {
    let (words, starts) = crate::mission::held::count(s, key);
    let words = match words {
        0 => None,
        1 => Some("your message goes out".to_string()),
        n => Some(format!("your {} messages go out", phrase::count(n))),
    };
    let starts = match starts {
        0 => None,
        1 => Some("one project starts".to_string()),
        n => Some(format!("{} projects start", phrase::count(n))),
    };
    let both: Vec<String> = [words, starts].into_iter().flatten().collect();
    (!both.is_empty()).then(|| phrase::capital(&both.join(" and ")))
}

/// The one sentence for how it is.
fn sentence(s: &State, m: &Machine<'_>, reading: Option<&Reading<'_>>) -> String {
    if let Some(reading) = reading {
        let mut pressed = pressed(reading);
        pressed.truncate(2);
        return if pressed.is_empty() {
            "Calm".into()
        } else {
            phrase::capital(&pressed.join(", "))
        };
    }
    match &m.state {
        EnvState::Connected if computer::unread(s, &m.key) => {
            "It does not say how it is. Its ZLO may be older than this one.".into()
        }
        EnvState::Connected => "Asking how it is".into(),
        EnvState::Connecting => "Connecting".into(),
        EnvState::Silent => match held(s, &m.key) {
            Some(what) => format!("It isn't answering. {what} as soon as it is back."),
            None => "It isn't answering. It goes on here as soon as it is back.".into(),
        },
        EnvState::Asleep => match held(s, &m.key) {
            Some(what) => format!("Asleep. {what} as soon as it wakes."),
            None => "Asleep. It is back here as soon as it wakes.".into(),
        },
        EnvState::Saved => "Not connected yet".into(),
        EnvState::Blocked(_) => machines::why(m).unwrap_or_else(|| "Not connected".into()),
    }
}

/// One number and what it is. What presses the computer stands out.
fn figure(s: &State, key: &str, number: String, of: &'static str, tip: String, hot: bool) -> El {
    let p = &s.palette;
    col()
        .key(format!("mc-computer-{of}-{key}"))
        .w_frac(0.25)
        .min_w(0.)
        .shrink()
        .gap(1.)
        .label(format!("{of}: {tip}"))
        .help(tip)
        .child(
            text(number)
                .font(optics::lead())
                .color(if hot {
                    p.text
                } else {
                    p.text.mix(p.text_muted, 0.4)
                })
                .truncate(),
        )
        .child(
            text(of)
                .font(optics::small())
                .color(if hot { p.text_muted } else { p.text_faint })
                .truncate(),
        )
}

fn figures(s: &State, key: &str, reading: &Reading<'_>) -> El {
    let r: &EnvironmentResources = reading.now;
    let (cpu, busy) = reading.busy;
    let cores = match r.cpu_count {
        0 => String::new(),
        1 => ", one core".into(),
        n => format!(", {n} cores"),
    };
    let mut line = row().w_full().px(GUTTER).gap(8.).child(figure(
        s,
        key,
        percent(cpu),
        "CPU",
        format!("{} in use{cores}", percent(cpu)),
        busy > Pressure::Calm,
    ));
    if let Some(share) = memory_share(r) {
        let used = r.memory_total_bytes - r.memory_available_bytes.min(r.memory_total_bytes);
        line = line.child(figure(
            s,
            key,
            percent(share),
            "Memory",
            format!(
                "{} of {} in use",
                amount(used, GIB),
                amount(r.memory_total_bytes, GIB)
            ),
            memory_pressure(share) > Pressure::Calm,
        ));
    }
    if let Some(share) = disk_share(r) {
        line = line.child(figure(
            s,
            key,
            percent(share),
            "Disk",
            format!(
                "{} free of {}",
                amount(r.disk_available_bytes, GB),
                amount(r.disk_total_bytes, GB)
            ),
            disk_pressure(r) > Pressure::Calm,
        ));
    }
    if let Some(c) = r.cpu_temperature_c {
        line = line.child(figure(
            s,
            key,
            format!("{c:.0}°"),
            "Heat",
            format!("{c:.0} °C at the processor\u{2019}s hottest core"),
            temperature_pressure(c) > Pressure::Calm,
        ));
    }
    line
}

/// The processor over the last two minutes, the newest at the right end;
/// what was not read yet is bare ground.
fn history(s: &State, key: &str, cpu: &VecDeque<f32>) -> El {
    let p = &s.palette;
    let w = super::width(s) - 2. * GUTTER;
    let ground = LINE_H - 1.;
    let step = w / (STRIP - 1) as f32;
    let from = w - step * (cpu.len().saturating_sub(1)) as f32;
    // A hair of smoothing: the shape of the load, not its jitter.
    let value = |i: usize| {
        let near = [i.saturating_sub(1), i, (i + 1).min(cpu.len() - 1)];
        near.iter().filter_map(|i| cpu.get(*i)).sum::<f32>() / 3.
    };
    let points: Vec<[f32; 2]> = (0..cpu.len())
        .map(|i| {
            let y = 3. + (ground - 5.) * (1. - value(i).clamp(0., 1.));
            [from + step * i as f32, y]
        })
        .collect();
    let mut shape = Shape::new().line(
        [0., ground],
        [w, ground],
        1.,
        LineCap::Butt,
        p.text.alpha(0.07),
    );
    if let (Some(first), Some(last)) = (points.first().copied(), points.last().copied())
        && points.len() > 1
    {
        let mut area = points.clone();
        area.push([last[0], ground]);
        area.push([first[0], ground]);
        shape = shape
            .fill(area, p.text.alpha(if p.light { 0.05 } else { 0.06 }))
            .stroke(points, 1.5, p.text.alpha(0.55));
    }
    el().w_full().px(GUTTER).child(
        canvas(shape)
            .key(format!("mc-computer-line-{key}"))
            .w(w)
            .h(LINE_H)
            .label("CPU over the last two minutes")
            .help("CPU over the last two minutes"),
    )
}

/// What can be done about it, at the end of its name.
fn act(s: &State, m: &Machine<'_>) -> El {
    let p = &s.palette;
    let Some(step) = machines::step_of(m) else {
        let said = if m.in_use { "In use" } else { "" };
        return text(said).font(optics::line().lh(28.)).color(p.text_faint);
    };
    let (label, tip) = match step {
        Step::Switch => ("Switch", format!("Work on {}", m.label)),
        Step::Wake => ("Look again", format!("Look for {} again", m.label)),
        Step::Connect => ("Connect", format!("Connect to {}", m.label)),
        Step::Fix => ("Fix", "See what it needs".to_string()),
    };
    let key = m.key.clone();
    pane::word(s, &format!("mc-computer-step-{}", m.key), label)
        .fill(optics::wash(p))
        .hover_fill(optics::wash_hover(p))
        .help(tip)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            tx.animated();
            #[cfg(test)]
            s.mission
                .desk
                .asked
                .push((key.clone(), format!("{step:?}").to_lowercase()));
            machines::take(s, &key, step);
        })
}

fn fact(s: &State, key: String, name: &str, value: String, copied: bool) -> El {
    let p = &s.palette;
    let line = row()
        .key(key)
        .w_full()
        .px(HANG)
        .py(4.)
        .gap(10.)
        .radius(optics::CONTROL_RADIUS)
        .child(
            text(name.to_string())
                .font(optics::line())
                .color(p.text_faint)
                .w(68.),
        )
        .child(
            el().grow(1.).min_w(0.).child(
                text(value.clone())
                    .font(optics::line())
                    .color(p.text_muted)
                    .w_full()
                    .wrap_anywhere()
                    .max_lines(if copied { 1 } else { 3 }),
            ),
        );
    if !copied {
        return line;
    }
    line.hover_fill(optics::wash(p))
        .hover_group()
        .role("button")
        .cursor(Cursor::Pointer)
        .label(format!("Copy {value}"))
        .child(
            el().pt(2.).child(
                rune::icon(&icons::COPY, 13.)
                    .color(p.text_faint)
                    .group_color(p.text),
            ),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            tx.copy(value.clone());
            crate::mission::notice(s, format!("Copied {value}."), tx);
        })
}

/// What is tucked away under its name.
fn facts(s: &State, m: &Machine<'_>) -> El {
    let mut all = Vec::new();
    if let Some(address) = &m.address {
        let key = format!("mc-computer-address-{}", m.key);
        all.push(fact(s, key, "Address", address.clone(), true));
    }
    if let Some(version) = &m.version {
        let key = format!("mc-computer-version-{}", m.key);
        all.push(fact(s, key, "ZLO", version.clone(), false));
    }
    if let Some(sync) = config_sync::line(s, &m.key, &m.label) {
        let key = format!("mc-computer-sync-{}", m.key);
        all.push(fact(s, key, "Sync", sync.text, false));
    }
    if all.is_empty() {
        let key = format!("mc-computer-address-{}", m.key);
        let only = "Only this app reaches it";
        all.push(fact(s, key, "Address", only.into(), false));
    }
    parts::rows(all)
        .key(format!("mc-computer-facts-{}", m.key))
        .transition(motion::reveal())
}

fn head(s: &State, m: &Machine<'_>, sentence: String) -> El {
    let p = &s.palette;
    let away = !matches!(m.state, EnvState::Connected);
    let key = m.key.clone();
    let name = parts::pressed(
        s,
        format!("mc-computer-{}", m.key),
        format!("{}: {sentence}", m.label),
    )
    .grow(1.)
    .min_w(0.)
    .shrink()
    .py(5.)
    .on_press(move |s: &mut State, tx: &mut Tx| {
        tx.animated();
        let opened = &mut s.mission.desk.opened;
        *opened = (opened.as_ref() != Some(&key)).then(|| key.clone());
    })
    .child(
        el().pt(4.)
            .child(rune::icon(machines::glyph(&m.label), 17.).color(if away {
                p.text_faint
            } else {
                p.text_muted
            })),
    )
    .child(
        col()
            .grow(1.)
            .min_w(0.)
            .child(
                text(m.label.clone())
                    .font(optics::lead())
                    .color(if away { p.text_muted } else { p.text })
                    .truncate(),
            )
            .child(
                text(sentence)
                    .font(optics::line())
                    .color(p.text_muted)
                    .w_full()
                    .wrap()
                    .max_lines(3),
            ),
    );
    row()
        .w_full()
        .pl(GUTTER - HANG)
        .pr(GUTTER)
        .gap(6.)
        .items_start()
        .child(name)
        .child(el().pt(4.).child(act(s, m)))
}

fn agents(s: &State, key: &str, on_it: &[Agent]) -> El {
    let Some(said) = crew::told(on_it.iter()) else {
        return text("Nobody at work")
            .font(optics::line())
            .color(s.palette.text_faint)
            .px(GUTTER);
    };
    el().w_full().px(GUTTER - HANG).child(
        row().child(
            pane::word(s, &format!("mc-computer-agents-{key}"), &said)
                .on_press(|s: &mut State, tx: &mut Tx| super::pick(s, super::Place::Agents, tx)),
        ),
    )
}

fn one(s: &State, m: &Machine<'_>, at_work: &[Agent]) -> El {
    let reading = computer::reading(s, &m.key);
    let mut out = col()
        .key(format!("mc-computer-of-{}", m.key))
        .w_full()
        .gap(12.)
        .role("group")
        .label(m.label.clone())
        .child(head(s, m, sentence(s, m, reading.as_ref())));
    if s.mission.desk.opened.as_ref() == Some(&m.key) {
        out = out.child(facts(s, m));
    }
    if let Some(reading) = &reading {
        out = out
            .child(history(s, &m.key, reading.cpu))
            .child(figures(s, &m.key, reading))
            .child(agents(s, &m.key, at_work));
    }
    out
}

/// The ways to one more: those found nearby, then the page that adds one.
fn more(s: &State) -> El {
    let p = &s.palette;
    let mut all: Vec<El> = Vec::new();
    for found in pairing::found_unsaved(s) {
        let label = found.descriptor.label.clone();
        all.push(
            parts::pressed(
                s,
                format!("mc-computer-found-{}", found.peer.dns_name),
                format!("Add {label}"),
            )
            .on_press(|s: &mut State, tx: &mut Tx| {
                tx.animated();
                crate::workspace::show(s, Page::Computers);
            })
            .child(parts::sign(
                rune::icon(machines::glyph(&label), 17.).color(p.text_faint),
                17.,
            ))
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .child(parts::name(label, p.text_muted))
                    .child(parts::under(vec![(
                        "Runs ZLO too. Add it?".into(),
                        p.text_faint,
                    )])),
            ),
        );
    }
    all.push(
        row().child(pane::word(s, "mc-computer-add", "Add a computer").on_press(
            |s: &mut State, tx: &mut Tx| {
                tx.animated();
                crate::workspace::show(s, Page::Computers);
            },
        )),
    );
    parts::rows(all)
}

pub fn view(s: &State) -> El {
    let mut fleet = machines::fleet(s);
    fleet.sort_by_key(|m| !m.in_use);
    let crews = crew::crews(s);
    let mut list = col().w_full().gap(APART);
    if fleet.is_empty() {
        list = list.child(parts::note(
            s,
            "No computer yet. Add one and how it is doing shows up here.",
        ));
    }
    for m in &fleet {
        list = list.child(one(s, m, crew::on(&crews, &m.key)));
    }
    el().key("mc-computers")
        .w_full()
        .h_full()
        .child(parts::scroll("mc-computers-scroll", list.child(more(s))).h_full())
}
