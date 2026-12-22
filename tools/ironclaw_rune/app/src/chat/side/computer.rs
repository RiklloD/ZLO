//! Computer: how loaded each computer ZLO works on is right now. One card
//! a computer: CPU, memory, disk and CPU temperature as label · bar ·
//! value rows (t3code's machine load section of its thread details), the
//! CPU and its temperature over the last two minutes, then what the computer is (its address, version, settings and
//! computer use). What runs on each computer is the Agents tab's
//! "Everywhere" view; a card links there.
//!
//! While the tab shows (and the window is in front) it reads every
//! connected computer's `GET /api/peer/v1/resources` every couple of
//! seconds: the focused one on the app's own client, the others on their
//! peer connections. Nothing is read while the tab is hidden, so the CPU
//! strip starts over when it comes back.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use rune::{Color, El, col, el, icon, row};
use rune_kit::Kit;
use zlo_client::ClientError;
use zlo_client::peer::EnvironmentResources;

use super::machines::{self, Machine};
use super::ui::{self, micro_semi, sm_med, tiny, xs, xs_med};
use super::{Dock, Tab};
use crate::design::Palette;
use crate::icons;
use crate::jobs;
use crate::remote::{EnvState, peers};
use crate::state::{Page, State};

/// How often a shown computer is read.
const POLL: Duration = Duration::from_secs(2);
/// Readings the CPU strip keeps: two minutes of them.
pub(crate) const STRIP: usize = 60;
/// A reading older than this is not shown as the computer's load now.
const FRESH_FOR: Duration = Duration::from_secs(10);
/// A read asked for longer ago than this is taken as lost (a computer
/// switch drops the answer of a read in flight).
const LOST_AFTER: Duration = Duration::from_secs(6);
/// Readings the CPU's tone is averaged over, so one spike does not flash.
const CPU_SMOOTH: usize = 5;
/// From this pane width two computers sit side by side.
const SPLIT_MIN: f32 = 640.;

pub(crate) const GIB: f64 = 1024. * 1024. * 1024.;
pub(crate) const GB: f64 = 1e9;

/// The tab's memory (`s.workspace.computer`).
#[derive(Default)]
pub struct ComputerNav {
    polling: bool,
    /// What each computer last said, by its key.
    loads: HashMap<String, Load>,
}

/// One computer's readings.
#[derive(Default)]
struct Load {
    latest: Option<EnvironmentResources>,
    /// When `latest` landed.
    at: Option<Instant>,
    /// CPU in use (0..=1) at each reading, oldest first.
    cpu: VecDeque<f32>,
    /// The CPU's temperature (°C) at each reading that had one, oldest
    /// first.
    temp: VecDeque<f32>,
    /// When the read in flight was asked for.
    asked: Option<Instant>,
    /// It answered the last read with a refusal.
    failed: bool,
}

impl ComputerNav {
    /// A computer switch: the answers of reads in flight never land
    /// (`jobs::run` and `peers::run` drop them), so nothing waits on them.
    pub(crate) fn reset_for_switch(&mut self) {
        for load in self.loads.values_mut() {
            load.asked = None;
        }
    }
}

impl Load {
    /// The reading to show: the latest, while it is recent.
    fn now(&self) -> Option<&EnvironmentResources> {
        self.latest
            .as_ref()
            .filter(|_| self.at.is_some_and(|at| at.elapsed() < FRESH_FOR))
    }
}

/// How hard one resource is pressed.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Pressure {
    Calm,
    High,
    Critical,
}

impl Pressure {
    fn ink(self, p: &Palette, calm: Color) -> Color {
        match self {
            Pressure::Calm => calm,
            Pressure::High => p.warning,
            Pressure::Critical => p.danger,
        }
    }
}

/// CPU in use, 0..=1: the measured share, or (from a backend that reports
/// none) the load average over the cores.
pub(crate) fn cpu_share(r: &EnvironmentResources) -> f64 {
    r.cpu_usage
        .unwrap_or_else(|| {
            if r.cpu_count == 0 {
                0.
            } else {
                r.load_1m / f64::from(r.cpu_count)
            }
        })
        .clamp(0., 1.)
}

pub(super) fn cpu_pressure(share: f64) -> Pressure {
    match share {
        s if s >= 0.95 => Pressure::Critical,
        s if s >= 0.8 => Pressure::High,
        _ => Pressure::Calm,
    }
}

/// Memory in use, 0..=1; `None` when the computer reported no size.
pub(crate) fn memory_share(r: &EnvironmentResources) -> Option<f64> {
    (r.memory_total_bytes > 0).then(|| {
        1. - r.memory_available_bytes.min(r.memory_total_bytes) as f64 / r.memory_total_bytes as f64
    })
}

pub(crate) fn memory_pressure(share: f64) -> Pressure {
    match share {
        s if s >= 0.93 => Pressure::Critical,
        s if s >= 0.85 => Pressure::High,
        _ => Pressure::Calm,
    }
}

/// Disk in use, 0..=1; `None` when the computer reported no disk (an
/// older backend, or a platform it cannot read).
pub(crate) fn disk_share(r: &EnvironmentResources) -> Option<f64> {
    (r.disk_total_bytes > 0).then(|| {
        1. - r.disk_available_bytes.min(r.disk_total_bytes) as f64 / r.disk_total_bytes as f64
    })
}

/// A disk is pressed by how little is left, as a share and in bytes: 5%
/// of a large disk is still room to work in.
pub(crate) fn disk_pressure(r: &EnvironmentResources) -> Pressure {
    let Some(used) = disk_share(r) else {
        return Pressure::Calm;
    };
    let free = r.disk_available_bytes as f64;
    // A small disk (a 20 GB cloud volume) is not full at half used.
    if used >= 0.95 && free < 20. * GB || used >= 0.8 && free < 5. * GB {
        Pressure::Critical
    } else if used >= 0.9 && free < 50. * GB || used >= 0.75 && free < 15. * GB {
        Pressure::High
    } else {
        Pressure::Calm
    }
}

/// "14.7 GB": memory in binary units and disks in decimal ones, as macOS
/// itself counts them.
pub(crate) fn amount(bytes: u64, unit: f64) -> String {
    let gb = bytes as f64 / unit;
    let step = if unit == GIB { 1024. } else { 1000. };
    match gb {
        g if g >= step => format!("{:.2} TB", g / step),
        g if g >= 100. => format!("{g:.0} GB"),
        g if g >= 1. => format!("{g:.1} GB"),
        g => format!("{:.0} MB", g * step),
    }
}

/// The temperature a CPU is hot at, and the one it throttles near: Intel
/// and AMD parts stop at about 100 °C, Apple silicon at about 105 °C.
const HOT_C: f64 = 85.;
const CRITICAL_C: f64 = 95.;

pub(crate) fn temperature_pressure(celsius: f64) -> Pressure {
    match celsius {
        c if c >= CRITICAL_C => Pressure::Critical,
        c if c >= HOT_C => Pressure::High,
        _ => Pressure::Calm,
    }
}

fn degrees(celsius: f64) -> String {
    format!("{celsius:.0} °C")
}

fn percent(share: f64) -> String {
    format!("{:.0}%", share * 100.)
}

// ── reading ──

fn visible(s: &State) -> bool {
    if s.page == Page::Mission {
        return crate::workspace::window_active(s)
            && !crate::design::look::saving(s)
            && crate::mission::shows_computers(s);
    }
    s.chat.is_some()
        && s.page == Page::Chat
        && crate::workspace::window_active(s)
        && !crate::design::look::saving(s)
        && super::dock_open(s, Dock::Side)
        && super::dock_tab(s, Dock::Side) == Tab::Computer
}

/// The tab was shown, or its Refresh pressed: read now, and keep reading
/// while it shows. Also looks for computers that were asleep.
pub(crate) fn load(s: &mut State) {
    machines::load(s);
    if s.workspace.computer.polling {
        read_all(s);
    } else {
        ensure_poll(s);
    }
}

/// Start the tab's reading loop if it shows and none runs. It stops once
/// the tab hides, the window goes behind or the battery saver holds; the
/// app's poll calls this, so coming back restarts it with a read at once.
pub(crate) fn ensure_poll(s: &mut State) {
    if s.workspace.computer.polling || !visible(s) {
        return;
    }
    s.workspace.computer.polling = true;
    read_all(s);
    schedule_tick(s);
}

fn schedule_tick(s: &State) {
    jobs::after_if(s, POLL, |s, _| {
        if !visible(s) {
            s.workspace.computer.polling = false;
            return false;
        }
        // A reading that aged out with no newer one (its computer went
        // away) comes off the screen now, not at the next unrelated draw.
        let mut aged = false;
        for load in s.workspace.computer.loads.values_mut() {
            if load.latest.is_some() && load.now().is_none() {
                load.latest = None;
                aged = true;
            }
        }
        read_all(s);
        schedule_tick(s);
        aged
    });
}

/// Read every connected computer that has no read in flight.
fn read_all(s: &mut State) {
    let due: Vec<(String, bool)> = machines::fleet(s)
        .iter()
        .filter(|m| matches!(m.state, EnvState::Connected))
        .map(|m| (m.key.clone(), m.in_use))
        .collect();
    // A computer taken off the line takes its readings with it.
    let on_line: Vec<String> = machines::fleet(s).iter().map(|m| m.key.clone()).collect();
    s.workspace
        .computer
        .loads
        .retain(|key, _| on_line.contains(key));
    for (key, in_use) in due {
        let load = s.workspace.computer.loads.entry(key.clone()).or_default();
        if load.asked.is_some_and(|at| at.elapsed() < LOST_AFTER) {
            continue;
        }
        load.asked = Some(Instant::now());
        let call = |c: zlo_client::Client| async move { c.resources().await };
        let landed = key.clone();
        let done = move |s: &mut State,
                         result: Result<EnvironmentResources, ClientError>,
                         _: &mut rune::Tx| land(s, &landed, result);
        if in_use {
            jobs::run(s, "computer load", call, done);
        } else {
            peers::run(s, &key, "computer load", call, done);
        }
    }
}

fn land(s: &mut State, key: &str, result: Result<EnvironmentResources, ClientError>) {
    let Some(load) = s.workspace.computer.loads.get_mut(key) else {
        return;
    };
    load.asked = None;
    match result {
        Ok(r) => {
            // A gap (the tab was hidden) would read as two minutes that
            // were not: the strip starts over.
            if load.at.is_none_or(|at| at.elapsed() > 3 * POLL) {
                load.cpu.clear();
                load.temp.clear();
            }
            load.cpu.push_back(cpu_share(&r) as f32);
            while load.cpu.len() > STRIP {
                load.cpu.pop_front();
            }
            match r.cpu_temperature_c {
                Some(celsius) => {
                    load.temp.push_back(celsius as f32);
                    while load.temp.len() > STRIP {
                        load.temp.pop_front();
                    }
                }
                // The sensor stopped answering: its old bars are not now.
                None => load.temp.clear(),
            }
            load.latest = Some(r);
            load.at = Some(Instant::now());
            load.failed = false;
        }
        // It did not answer at all: that says nothing about its version.
        Err(ClientError::Network(_)) => load.failed = false,
        Err(_) => load.failed = true,
    }
}

/// What a connected computer said last, while that is recent.
pub(crate) struct Reading<'a> {
    pub now: &'a EnvironmentResources,
    /// CPU in use (0..=1) at each reading, oldest first.
    pub cpu: &'a VecDeque<f32>,
    /// The CPU now, and how pressed it has been over its last few readings.
    pub busy: (f64, Pressure),
}

pub(crate) fn reading<'a>(s: &'a State, key: &str) -> Option<Reading<'a>> {
    if !matches!(crate::remote::state_of(s, key), EnvState::Connected) {
        return None;
    }
    let load = s.workspace.computer.loads.get(key)?;
    let now = load.now()?;
    Some(Reading {
        now,
        cpu: &load.cpu,
        busy: cpu_now(load, now),
    })
}

/// The last read of `key` failed: it may be too old to say how loaded it is.
pub(crate) fn unread(s: &State, key: &str) -> bool {
    let load = s.workspace.computer.loads.get(key);
    load.is_some_and(|load| load.failed && load.latest.is_none())
}

/// A computer's readings for a scene or a test: `cpu` and `temp` are the
/// strips, oldest first.
pub(crate) fn fixture(
    s: &mut State,
    key: &str,
    r: EnvironmentResources,
    cpu: &[f32],
    temp: &[f32],
) {
    s.workspace.computer.loads.insert(
        key.to_string(),
        Load {
            latest: Some(r),
            at: Some(Instant::now()),
            cpu: cpu.iter().copied().collect(),
            temp: temp.iter().copied().collect(),
            asked: None,
            failed: false,
        },
    );
}

// ── what the dock says ──

/// The CPU's pressure over its last few readings.
fn cpu_now(load: &Load, r: &EnvironmentResources) -> (f64, Pressure) {
    let share = cpu_share(r);
    let recent = load.cpu.iter().rev().take(CPU_SMOOTH);
    let n = recent.len();
    let smooth = if n == 0 {
        share
    } else {
        f64::from(recent.sum::<f32>()) / n as f64
    };
    (share, cpu_pressure(smooth))
}

/// The worst of a computer's pressures.
fn worst(load: &Load, r: &EnvironmentResources) -> Pressure {
    cpu_now(load, r)
        .1
        .max(memory_share(r).map_or(Pressure::Calm, memory_pressure))
        .max(disk_pressure(r))
        .max(
            r.cpu_temperature_c
                .map_or(Pressure::Calm, temperature_pressure),
        )
}

/// The dock header's words: the computer in use and its CPU.
pub(super) fn status(s: &State) -> (String, super::Tone) {
    let label = crate::remote::computer_label(s);
    let key = s.onboarding.computer.key();
    let Some((load, r)) = s
        .workspace
        .computer
        .loads
        .get(&key)
        .filter(|_| matches!(crate::remote::state_of(s, &key), EnvState::Connected))
        .and_then(|load| load.now().map(|r| (load, r)))
    else {
        return (label, super::Tone::Quiet);
    };
    let tone = match worst(load, r) {
        Pressure::Calm => super::Tone::Good,
        Pressure::High => super::Tone::Warn,
        Pressure::Critical => super::Tone::Bad,
    };
    (format!("{label} · CPU {}", percent(cpu_share(r))), tone)
}

/// The tab's buttons in the dock's titlebar.
pub(super) fn actions(k: &Kit) -> Vec<El> {
    vec![
        ui::ibtn(&icons::REFRESH_CW, "Refresh")
            .on_press(|s: &mut State| {
                load(s);
                peers::wake_asleep(s);
            })
            .build(k)
            .key("computer-refresh"),
        ui::ibtn(&icons::SETTINGS, "Manage computers")
            .on_press(|s: &mut State| crate::workspace::show(s, Page::Computers))
            .build(k)
            .key("computer-manage"),
    ]
}

// ── drawing ──

const PAD: f32 = 12.;
const NAME_W: f32 = 62.;
const STRIP_H: f32 = 40.;

/// One label · bar · value row (t3code's `UsageRow`).
fn meter(s: &State, key: String, name: &str, share: f64, pressure: Pressure, value: String) -> El {
    let p = &s.palette;
    let f = (share.clamp(0., 1.) * 100.) as f32;
    let tip = format!("{name}: {} used", percent(share));
    row()
        .key(key)
        .w_full()
        .h(26.)
        .px(PAD)
        .gap(12.)
        .items_center()
        .label(format!("{name}: {value}"))
        .help(tip)
        .child(ui::line(name.to_string(), xs(), p.text_muted).w(NAME_W))
        .child(
            row()
                .grow(1.)
                .min_w(24.)
                .h(4.)
                .radius(2.)
                .fill(p.border)
                .child(
                    el().key("fill")
                        .grow(f.max(0.01))
                        .min_w(if f > 0. { 4. } else { 0. })
                        .motion(crate::design::motion::pill())
                        .h(4.)
                        .radius(2.)
                        .fill(pressure.ink(p, p.text_muted)),
                )
                .child(
                    el().key("rest")
                        .grow((100. - f).max(0.01))
                        .motion(crate::design::motion::pill()),
                ),
        )
        .child(ui::line(value, xs_med(), pressure.ink(p, p.text)))
}

/// What a strip draws: its readings, how tall each bar is (0..=1) and how
/// pressed, and the words for its peak.
struct Series<'a> {
    /// The strip's element key.
    id: String,
    title: &'static str,
    readings: &'a VecDeque<f32>,
    height: fn(f32) -> f32,
    pressure: fn(f64) -> Pressure,
    peak: fn(f64) -> String,
}

/// The CPU's share over the readings in hand.
fn cpu_series<'a>(key: &'a str, load: &'a Load) -> Series<'a> {
    Series {
        id: format!("computer-strip-{key}"),
        title: "CPU OVER TIME",
        readings: &load.cpu,
        height: |share| share,
        pressure: cpu_pressure,
        peak: percent,
    }
}

/// The CPU's temperature: bars from 30 °C (a cool idle) to 100 °C, so a
/// climb shows.
fn temp_series<'a>(key: &'a str, load: &'a Load) -> Series<'a> {
    Series {
        id: format!("computer-temp-strip-{key}"),
        title: "TEMPERATURE OVER TIME",
        readings: &load.temp,
        height: |celsius| (celsius - 30.) / 70.,
        pressure: temperature_pressure,
        peak: degrees,
    }
}

/// A series over the readings in hand: a bar a reading, the newest at the
/// right; readings not taken yet are flat.
fn strip(s: &State, series: Series<'_>) -> El {
    let p = &s.palette;
    let Series {
        id,
        title,
        readings,
        height,
        pressure,
        peak,
    } = series;
    let mut bars = row().w_full().h(STRIP_H).gap(1.).items_end().a11y_hidden();
    let blank = STRIP - readings.len().min(STRIP);
    for ix in 0..STRIP {
        let reading = ix.checked_sub(blank).and_then(|at| readings.get(at));
        let newest = ix == STRIP - 1;
        bars = bars.child(match reading {
            Some(value) => el()
                .grow(1.)
                .h((2. + (STRIP_H - 2.) * height(*value).clamp(0., 1.)).round())
                .radius(1.)
                .fill(match pressure(f64::from(*value)) {
                    Pressure::Calm if newest => p.text_muted,
                    Pressure::Calm => p.text_faint,
                    hot => hot.ink(p, p.text_faint),
                }),
            None => el().grow(1.).h(2.).radius(1.).fill(p.border_strong),
        });
    }
    let top = readings.iter().copied().fold(0_f32, f32::max);
    let span = match readings.len() * POLL.as_secs() as usize {
        secs if secs < 60 => format!("{secs} s ago"),
        secs => format!("{} min ago", secs / 60),
    };
    col()
        .key(id)
        .w_full()
        .px(PAD)
        .gap(5.)
        .child(
            row()
                .w_full()
                .items_center()
                .child(ui::line(title, micro_semi(), p.text_faint))
                .child(ui::grow())
                .child(ui::line(
                    format!("peak {}", peak(f64::from(top))),
                    tiny(),
                    p.text_faint,
                )),
        )
        .child(bars)
        .child(
            row()
                .w_full()
                .child(ui::line(span, tiny(), p.text_faint))
                .child(ui::grow())
                .child(ui::line("now", tiny(), p.text_faint)),
        )
}

fn rule(s: &State) -> El {
    el().w_full().h(1.).fill(s.palette.border)
}

/// The words under a computer's name: what presses it, or that nothing does.
fn standing(s: &State, m: &Machine<'_>, load: Option<&Load>) -> (String, Color) {
    let p = &s.palette;
    let Some((load, r)) = load.and_then(|load| load.now().map(|r| (load, r))) else {
        return match &m.state {
            EnvState::Connected => ("Reading…".into(), p.text_faint),
            EnvState::Blocked(_) => ("Not connected".into(), p.danger),
            EnvState::Connecting => ("Connecting…".into(), p.text_faint),
            EnvState::Silent => ("Not answering".into(), p.text_muted),
            EnvState::Asleep => ("Asleep".into(), p.text_faint),
            EnvState::Saved => ("Not connected yet".into(), p.text_faint),
        };
    };
    let mut pressed = Vec::new();
    if cpu_now(load, r).1 > Pressure::Calm {
        pressed.push("CPU is busy");
    }
    if memory_share(r).is_some_and(|m| memory_pressure(m) > Pressure::Calm) {
        pressed.push("memory is short");
    }
    if disk_pressure(r) > Pressure::Calm {
        pressed.push("disk is nearly full");
    }
    if r.cpu_temperature_c
        .is_some_and(|c| temperature_pressure(c) > Pressure::Calm)
    {
        pressed.push("CPU is hot");
    }
    if pressed.is_empty() {
        let cores = match r.cpu_count {
            0 => String::new(),
            1 => " · 1 core".into(),
            n => format!(" · {n} cores"),
        };
        return (format!("Calm{cores}"), p.text_faint);
    }
    let mut words = pressed.join(", ");
    if let Some(first) = words.get(..1) {
        words = format!("{}{}", first.to_uppercase(), &words[1..]);
    }
    (words, worst(load, r).ink(p, p.text_faint))
}

/// How many agents run on a computer, and the way to them.
fn agents_row(s: &State, m: &Machine<'_>, r: &EnvironmentResources) -> El {
    let p = &s.palette;
    let running = if m.known() {
        m.running().len()
    } else {
        r.active_turns as usize
    };
    row()
        .key(format!("computer-agents-{}", m.key))
        .w_full()
        .min_h(26.)
        .px(PAD)
        .gap(12.)
        .items_center()
        .radius(crate::design::ROW_RADIUS)
        .role("button")
        .label("See the agents on every computer")
        .hover(p.hover)
        .press(p.hover)
        .hover_motion(
            crate::design::motion::hover(),
            crate::design::motion::hover(),
        )
        .cursor(rune::Cursor::Pointer)
        .child(ui::line("Agents", xs(), p.text_muted).w(NAME_W))
        .child(
            ui::line(
                match running {
                    0 => "None running".to_string(),
                    n => format!("{n} running"),
                },
                xs_med(),
                if running > 0 { p.text } else { p.text_faint },
            )
            .grow(1.)
            .min_w(0.),
        )
        .child(icon(&icons::ARROW_RIGHT, 12.).color(p.text_faint))
        .on_press(super::agents::show_everywhere)
}

/// One computer.
fn card(s: &State, k: &Kit, m: &Machine<'_>) -> El {
    let p = &s.palette;
    // A computer that went away has no load now, whatever it last said.
    let load = s
        .workspace
        .computer
        .loads
        .get(&m.key)
        .filter(|_| matches!(m.state, EnvState::Connected));
    let (words, ink) = standing(s, m, load);
    let mut title = row().gap(6.).items_center().min_w(0.).child(
        ui::line(m.label.clone(), sm_med(), p.text)
            .shrink()
            .min_w(0.),
    );
    if m.in_use {
        title = title.child(machines::tag("In use", p.text_muted, p.hover));
    }
    let mut head = row()
        .w_full()
        .min_h(46.)
        .px(10.)
        .py(7.)
        .gap(10.)
        .items_center()
        .child(
            el().size(30., 30.)
                .radius(8.)
                .center()
                .fill(p.hover)
                .child(icon(machines::glyph(&m.label), 15.).color(p.text)),
        )
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(2.)
                .child(title)
                .child(ui::line(words, xs(), ink)),
        );
    if let Some(step) = machines::step_of(m) {
        head = head.child(
            machines::step_button(k, m, step, false).key(format!("computer-step-{}", m.key)),
        );
    }
    let menu_key = m.key.clone();
    let mut out = col()
        .key(format!("computer-card-{}", m.key))
        .w_full()
        .pb(6.)
        .gap(6.)
        .radius(10.)
        .border(1., p.border)
        .fill(p.surface_card.alpha(if p.light { 0.8 } else { 0.55 }))
        .on_secondary_press(move |s: &mut State, at, tx| machines::menu(s, &menu_key, at, tx))
        .child(head);

    match load.and_then(|load| load.now().map(|r| (load, r))) {
        Some((load, r)) => {
            let (cpu, cpu_tone) = cpu_now(load, r);
            let mut meters = col().w_full().child(meter(
                s,
                format!("computer-cpu-{}", m.key),
                "CPU",
                cpu,
                cpu_tone,
                percent(cpu),
            ));
            if let Some(share) = memory_share(r) {
                meters = meters.child(meter(
                    s,
                    format!("computer-memory-{}", m.key),
                    "Memory",
                    share,
                    memory_pressure(share),
                    format!(
                        "{} / {}",
                        amount(
                            r.memory_total_bytes
                                - r.memory_available_bytes.min(r.memory_total_bytes),
                            GIB
                        ),
                        amount(r.memory_total_bytes, GIB)
                    ),
                ));
            }
            if let Some(share) = disk_share(r) {
                meters = meters.child(
                    meter(
                        s,
                        format!("computer-disk-{}", m.key),
                        "Disk",
                        share,
                        disk_pressure(r),
                        format!(
                            "{} / {}",
                            amount(
                                r.disk_total_bytes - r.disk_available_bytes.min(r.disk_total_bytes),
                                GB
                            ),
                            amount(r.disk_total_bytes, GB)
                        ),
                    )
                    .help(format!("{} free", amount(r.disk_available_bytes, GB))),
                );
            }
            if let Some(celsius) = r.cpu_temperature_c {
                let pressure = temperature_pressure(celsius);
                meters = meters.child(
                    meter(
                        s,
                        format!("computer-temp-{}", m.key),
                        "Temp",
                        celsius / 100.,
                        pressure,
                        degrees(celsius),
                    )
                    .help(format!(
                        "CPU temperature: {} at its hottest core. Hot from {}, throttling near {}.",
                        degrees(celsius),
                        degrees(HOT_C),
                        degrees(CRITICAL_C),
                    )),
                );
            }
            out = out
                .child(meters)
                .child(el().h(2.))
                .child(strip(s, cpu_series(&m.key, load)));
            if !load.temp.is_empty() {
                out = out
                    .child(el().h(2.))
                    .child(strip(s, temp_series(&m.key, load)));
            }
            out = out
                .child(el().h(2.))
                .child(rule(s))
                .child(agents_row(s, m, r));
        }
        None => {
            let why = match (&m.state, load.is_some_and(|l| l.failed)) {
                (EnvState::Connected, true) => Some(format!(
                    "{} did not say how loaded it is. Its ZLO may be older than this one.",
                    m.label
                )),
                (EnvState::Connected, false) => None,
                _ => machines::why(m),
            };
            if let Some(why) = why {
                out = out.child(el().w_full().px(PAD).pb(4.).child(ui::para(
                    why,
                    xs(),
                    if matches!(m.state, EnvState::Blocked(_)) {
                        p.danger
                    } else {
                        p.text_muted
                    },
                )));
            }
        }
    }
    let facts = machines::facts(s, m);
    if !facts.is_empty() {
        out = out
            .child(rule(s))
            .child(col().w_full().px(4.).children(facts));
    }
    out
}

pub(super) fn view(s: &State, k: &Kit, width: f32) -> El {
    let fleet = machines::fleet(s);
    if fleet.is_empty() {
        return ui::blank(
            s,
            &icons::MONITOR,
            "No computer yet",
            "Add one and its load shows up here.",
            Some(
                ui::outline("Add a computer")
                    .on_press(|s: &mut State| crate::workspace::show(s, Page::Computers))
                    .build(k)
                    .key("computer-add"),
            ),
        );
    }
    let columns = if width >= SPLIT_MIN && fleet.len() > 1 {
        2
    } else {
        1
    };
    // One computer keeps a readable width in a wide pane.
    let inner = (width - 2. * 12.).min(if columns == 1 { 620. } else { f32::MAX });
    let card_w = ((inner - 10. * (columns - 1) as f32) / columns as f32).floor();
    let mut stacks: Vec<El> = (0..columns).map(|_| col().w(card_w).gap(10.)).collect();
    for (ix, m) in fleet.iter().enumerate() {
        let at = ix % columns;
        stacks[at] = std::mem::replace(&mut stacks[at], el()).child(card(s, k, m));
    }
    let mut grid = row().w_full().px(12.).pt(12.).pb(8.).gap(10.).items_start();
    for stack in stacks {
        grid = grid.child(stack);
    }
    // Under the computers: the ways to another one.
    let mut more = col().w_full().px(12.).pb(16.).gap(2.);
    if let Some(e) = &s.remote.page.error {
        more = more.child(ui::error_line(s, e.clone()));
    }
    for (_, offer) in machines::offers(s, k) {
        more = more.child(offer);
    }
    ui::scroll("computer-list", col().w_full().child(grid).child(more))
}

#[cfg(test)]
#[path = "computer_tests.rs"]
mod tests;
