//! One station: its head (what it is, how it stands, what to do about
//! it) and, when it is the open one, its detail: the day at a glance,
//! running and latest threads, and what its agents can reach. What the
//! computer itself is (`facts`: address, version, settings, computer use)
//! is drawn by the Computer tab, beside its load.

use chrono::Utc;
use rune::{Color, El, Icon, col, el, icon, row};
use rune_kit::Kit;
use zlo_client::inbox::{InboxRow, InboxStatus};

use super::super::ui::{self, micro_semi, sm_med, tiny, xs, xs_med};
use super::{DAY_HOURS, Machine, Step, nested, since, step_of, take};
use crate::design::motion;
use crate::icons;
use crate::remote::{self, EnvState, config_sync, peers};
use crate::state::{Page, State};

/// The glyph for a computer, guessed from what it is called.
pub(crate) fn glyph(label: &str) -> &'static Icon {
    let name = label.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
    if has(&["cloud"]) {
        &icons::CLOUD
    } else if has(&["server", "vps", "box", "node", "linux", "rack"]) {
        &icons::SERVER
    } else if has(&["book", "laptop", "air"]) {
        &icons::LAPTOP
    } else {
        &icons::MONITOR
    }
}

pub(super) fn state_color(st: &EnvState, s: &State) -> Color {
    let p = &s.palette;
    match st {
        EnvState::Connected => p.success,
        EnvState::Connecting => p.accent,
        EnvState::Blocked(_) => p.danger,
        EnvState::Silent => p.text_muted,
        EnvState::Asleep | EnvState::Saved => p.text_faint,
    }
}

fn state_label(st: &EnvState) -> &'static str {
    match st {
        EnvState::Connected => "Connected",
        EnvState::Connecting => "Connecting…",
        EnvState::Silent => "Not answering",
        EnvState::Asleep => "Asleep",
        EnvState::Blocked(_) => "Not connected",
        EnvState::Saved => "Not connected yet",
    }
}

/// The logo of the model a thread runs on (its own engine, the first one),
/// in a round chip; a bot glyph when the row names no engine.
fn engine_mark(s: &State, r: &InboxRow, size: f32) -> El {
    let p = &s.palette;
    let ids: Vec<&str> = r
        .engines
        .first()
        .map(|e| {
            [
                e.provider.as_deref(),
                Some(e.runtime_id.as_str()),
                e.model.as_deref(),
            ]
            .into_iter()
            .flatten()
            .filter(|id| !id.is_empty())
            .collect()
        })
        .unwrap_or_default();
    let glyph = (size * 0.62).round();
    el().size(size, size)
        .radius(size / 2.)
        .border(1., p.border)
        .fill(p.surface_card)
        .center()
        .child(if ids.is_empty() {
            icon(&icons::BOT, glyph).color(p.text_muted)
        } else {
            crate::design::brands::provider_logo(s, &ids, glyph)
        })
}

pub(in crate::chat::side) fn tag(label: &str, ink: Color, wash: Color) -> El {
    el().h(16.)
        .px(5.)
        .radius(5.)
        .center()
        .fill(wash)
        .child(ui::line(label, tiny(), ink))
}

fn title_of(r: &InboxRow) -> String {
    r.title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| "Untitled thread".into())
}

/// A station's button for its next step.
pub(in crate::chat::side) fn step_button(k: &Kit, m: &Machine<'_>, step: Step, strong: bool) -> El {
    let key = m.key.clone();
    let button = if strong {
        ui::primary(step.label())
    } else {
        ui::outline(step.label())
    };
    button
        .help(match step {
            Step::Switch => format!("Work on {}", m.label),
            Step::Wake => format!("Look for {} again", m.label),
            Step::Connect => format!("Connect to {}", m.label),
            Step::Fix => "Open Settings → Computers".to_string(),
        })
        .on_press(move |s: &mut State| take(s, &key, step))
        .build(k)
        .key(format!("machine-step-{}", m.key))
}

/// The words under a station's name: its work when ZLO can see it, else
/// how the connection stands and where it is.
fn meta(s: &State, m: &Machine<'_>) -> El {
    let p = &s.palette;
    let mut line = row().gap(5.).items_center().min_w(0.);
    if m.known() {
        let running = m.running().len();
        let needs = m.needs();
        line = line.child(ui::line(
            match running {
                0 => "Idle".to_string(),
                n => format!("{n} running"),
            },
            xs(),
            if running > 0 {
                p.text_muted
            } else {
                p.text_faint
            },
        ));
        if needs > 0 {
            line = line
                .child(ui::line("·", xs(), p.text_faint))
                .child(ui::line(
                    match needs {
                        1 => "1 needs you".to_string(),
                        n => format!("{n} need you"),
                    },
                    xs(),
                    p.warning,
                ));
        }
        return line;
    }
    let mut words = vec![state_label(&m.state).to_string()];
    words.extend(m.address.clone());
    line.child(
        ui::line(
            words.join(" · "),
            xs(),
            if matches!(m.state, EnvState::Blocked(_)) {
                p.danger
            } else {
                p.text_faint
            },
        )
        .shrink()
        .min_w(0.),
    )
}

/// A station's head. Pressing it opens the station (or folds the open
/// one); right-click lists what else can be done.
pub(super) fn head(s: &State, k: &Kit, m: &Machine<'_>, open: bool, wide: bool) -> El {
    let p = &s.palette;
    let mut title = row().gap(6.).items_center().min_w(0.).child(
        ui::line(m.label.clone(), sm_med(), p.text)
            .shrink()
            .min_w(0.),
    );
    if m.in_use {
        title = title.child(tag("In use", p.text_muted, p.hover));
    }
    if m.unread > 0 {
        title = title.child(tag(&format!("{} new", m.unread), p.accent, p.accent_wash));
    }
    let mut head =
        row()
            .key(format!("machine-{}", m.key))
            .w_full()
            .min_h(46.)
            .px(10.)
            .py(7.)
            .gap(10.)
            .items_center()
            .radius(9.)
            .child(el().size(30., 30.).radius(8.).center().fill(p.hover).child(
                icon(glyph(&m.label), 15.).color(if m.known() { p.text } else { p.text_faint }),
            ))
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .gap(2.)
                    .child(title)
                    .child(meta(s, m)),
            );
    // Folded, the running threads' models stand in for the list.
    if !open && !wide && step_of(m).is_none() {
        let running = m.running();
        let roots: Vec<&InboxRow> = nested(&running)
            .into_iter()
            .filter(|(_, depth)| *depth == 0)
            .map(|(r, _)| r)
            .collect();
        if !roots.is_empty() {
            let mut marks = row().items_center();
            for (ix, r) in roots.iter().take(3).enumerate() {
                marks = marks.child(engine_mark(s, r, 20.).ml(if ix == 0 { 0. } else { -6. }));
            }
            if roots.len() > 3 {
                marks = marks.child(el().pl(4.).child(ui::line(
                    format!("+{}", roots.len() - 3),
                    tiny(),
                    p.text_faint,
                )));
            }
            head = head.child(marks);
        }
    }
    if let Some(step) = step_of(m) {
        head = head.child(step_button(k, m, step, false));
    }
    if !wide {
        head = head.child(
            icon(
                if open {
                    &icons::CHEVRON_UP
                } else {
                    &icons::CHEVRON_DOWN
                },
                13.,
            )
            .color(p.text_faint),
        );
    }
    let (key, menu_key) = (m.key.clone(), m.key.clone());
    head.role("button")
        .label(format!("{}: {}", m.label, state_label(&m.state)))
        .expanded(open)
        .hover(p.hover)
        .press(p.hover)
        .hover_motion(motion::hover(), motion::hover())
        .cursor(rune::Cursor::Pointer)
        .on_secondary_press(move |s: &mut State, at, tx| super::menu(s, &menu_key, at, tx))
        .on_press(move |s: &mut State| super::pick(s, &key, wide))
}

fn rule(s: &State) -> El {
    el().w_full().h(1.).fill(s.palette.border)
}

fn label(s: &State, words: &str) -> El {
    el().w_full().px(8.).pt(2.).child(ui::line(
        words.to_uppercase(),
        micro_semi(),
        s.palette.text_faint,
    ))
}

/// One count of the day row.
fn figure(s: &State, count: usize, words: &str, ink: Color) -> El {
    let p = &s.palette;
    col()
        .grow(1.)
        .min_w(0.)
        .gap(1.)
        .child(ui::line(
            count.to_string(),
            ui::figure(),
            if count == 0 { p.text_faint } else { ink },
        ))
        .child(ui::line(words.to_uppercase(), micro_semi(), p.text_faint))
}

/// The day at a glance: what runs now, what waits on the person, how many
/// threads were touched, and those by the hour.
fn day(s: &State, m: &Machine<'_>, tall: bool) -> El {
    let p = &s.palette;
    let now = Utc::now().timestamp_millis();
    let pulse = m.pulse(now);
    let running = m.running().len();
    let peak = pulse.iter().copied().max().unwrap_or(0).max(1) as f32;
    let h = if tall { 44. } else { 28. };
    let mut bars = row().w_full().h(h).gap(2.).items_end();
    for (ix, count) in pulse.iter().enumerate() {
        let live = ix == DAY_HOURS - 1 && running > 0;
        let ago = DAY_HOURS - 1 - ix;
        let when = match ago {
            0 => "in the last hour".to_string(),
            n => format!("{n} to {} h ago", n + 1),
        };
        bars = bars.child(
            el().grow(1.)
                .help(match *count {
                    0 => format!("No thread active {when}"),
                    1 => format!("1 thread last active {when}"),
                    n => format!("{n} threads last active {when}"),
                })
                .h(if *count == 0 {
                    2.
                } else {
                    (4. + (h - 4.) * *count as f32 / peak).round()
                })
                .radius(1.5)
                .fill(if live {
                    p.accent
                } else if *count == 0 {
                    p.border_strong
                } else {
                    p.text_faint
                }),
        );
    }
    col()
        .w_full()
        .max_w(560.)
        .px(8.)
        .gap(10.)
        .child(
            row()
                .w_full()
                .gap(8.)
                .child(figure(s, running, "Running", p.text))
                .child(figure(s, m.needs(), "Need you", p.warning))
                .child(figure(s, pulse.iter().sum(), "Last 24 h", p.text)),
        )
        .child(
            col().w_full().gap(4.).child(bars).child(
                row()
                    .w_full()
                    .child(ui::line("24 h ago", tiny(), p.text_faint))
                    .child(ui::grow())
                    .child(ui::line("now", tiny(), p.text_faint)),
            ),
        )
}

/// The rail's stroke, and how far it reaches up past its row to meet the
/// logo above (over the list's gap and the row's own padding).
const RAIL_W: f32 = 1.5;
const RAIL_REACH: f32 = -12.;
const ROW_GAP: f32 = 2.;

/// Where a subagent row at `depth` draws its rail (under its parent's logo)
/// and how far its own row is indented. Row padding 8; logos 22 (main) and
/// 18 (subagent).
fn rail(depth: usize) -> (f32, f32) {
    let mut rail_x = 8. + 11. - RAIL_W / 2.;
    let mut indent = rail_x + 8.;
    for _ in 1..depth.min(3) {
        rail_x = indent + 8. + 9. - RAIL_W / 2.;
        indent = rail_x + 8.;
    }
    (rail_x, indent)
}

/// The station's running threads as a tree: each main thread, its running
/// subagents on a rail under it. A press opens the thread on its computer.
fn running(s: &State, m: &Machine<'_>) -> Vec<El> {
    let p = &s.palette;
    let rows = m.running();
    let tree = nested(&rows);
    let mut out = Vec::with_capacity(tree.len());
    for (ix, &(r, depth)) in tree.iter().enumerate() {
        let status = m.status(&r.thread_id);
        let kid_count = tree[ix + 1..]
            .iter()
            .take_while(|(_, d)| *d > depth)
            .filter(|(_, d)| *d == depth + 1)
            .count();
        let word = match status {
            Some(InboxStatus::NeedsInput) => "Needs you".to_string(),
            Some(InboxStatus::Background) => match kid_count {
                0 => "Subagents working".to_string(),
                1 => "1 subagent working".to_string(),
                n => format!("{n} subagents working"),
            },
            _ => "Working".to_string(),
        };
        let mut meta = Vec::new();
        if depth == 0
            && let Some(parent) = r.parent_thread_id.as_deref()
        {
            // Its main thread is not running: name it, so it does not read
            // as a thread of its own.
            let parent_title = m
                .all()
                .iter()
                .find(|(x, _)| x.thread_id == parent)
                .and_then(|(x, _)| x.title.clone())
                .filter(|t| !t.trim().is_empty());
            meta.push(match parent_title {
                Some(t) => format!("Subagent of {t}"),
                None => "Subagent".to_string(),
            });
        }
        meta.push(word);
        let child = depth > 0;
        let (computer, thread) = (m.key.clone(), r.thread_id.clone());
        let mut line = ui::hover_row(s, format!("machine-thread-{}-{}", m.key, r.thread_id))
            // Live-sorted: a resort glides, an arrival or a finished
            // thread wipes in and out, in commits that animate.
            .motion(motion::row_resort())
            .transition(rune::Transition::reveal(rune::Edge::Top))
            .min_h(if child { 32. } else { 40. })
            .py(4.)
            .child(engine_mark(s, r, if child { 18. } else { 22. }))
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .gap(1.)
                    .child(if child {
                        ui::line(title_of(r), xs(), p.text_muted)
                    } else {
                        ui::line(title_of(r), sm_med(), p.text)
                    })
                    .child(ui::line(
                        meta.join(" · "),
                        if child { tiny() } else { xs() },
                        if status == Some(InboxStatus::NeedsInput) {
                            p.warning
                        } else {
                            p.text_faint
                        },
                    )),
            );
        if let Some(ms) = r.working_since {
            line = line.child(ui::line(since(ms), tiny(), p.text_faint));
        }
        let mut line =
            line.on_press(move |s: &mut State| peers::focus_thread(s, &computer, thread.clone()));
        if child {
            // A rail down from the main thread's logo, with a tick into each
            // subagent's: ├ for one with siblings below it, └ for the last.
            // Whether a later row hangs on the rail at `level`: the next row
            // at that level or above it is a sibling, not an ancestor's.
            let goes_on = |level: usize| {
                tree[ix + 1..]
                    .iter()
                    .find(|(_, d)| *d <= level)
                    .is_some_and(|(_, d)| *d == level)
            };
            let last = !goes_on(depth);
            let (rail_x, indent) = rail(depth);
            // Under the main thread, reach up to its logo; under a sibling,
            // only over the list's gap (an overlap would paint the
            // translucent stroke twice).
            let reach = if tree[ix - 1].1 < depth {
                RAIL_REACH
            } else {
                -ROW_GAP
            };
            let rail_line = el()
                .pin(
                    Some(rail_x),
                    Some(reach),
                    None,
                    if last { None } else { Some(0.) },
                )
                .w(RAIL_W)
                .fill(p.border_strong);
            line = row()
                .key(format!("machine-thread-box-{}-{}", m.key, r.thread_id))
                .w_full()
                .child(
                    row()
                        .w(indent)
                        .self_stretch()
                        .items_center()
                        // The rails of the levels above pass through.
                        .children((1..depth).filter(|level| goes_on(*level)).map(|level| {
                            el().pin(Some(rail(level).0), Some(-ROW_GAP), None, Some(0.))
                                .w(RAIL_W)
                                .fill(p.border_strong)
                        }))
                        .child(if last {
                            rail_line.h(-reach + 16.)
                        } else {
                            rail_line
                        })
                        .child(
                            el().ml(rail_x)
                                .w(indent - rail_x + 6.)
                                .h(RAIL_W)
                                .fill(p.border_strong),
                        ),
                )
                .child(el().grow(1.).min_w(0.).child(line));
        }
        out.push(line);
    }
    out
}

/// The threads last worked on here that are not running: the way back
/// into a computer that sits idle.
fn latest(s: &State, m: &Machine<'_>) -> Vec<El> {
    let p = &s.palette;
    m.recent(3)
        .into_iter()
        .map(|r| {
            let (computer, thread) = (m.key.clone(), r.thread_id.clone());
            ui::hover_row(s, format!("machine-latest-{}-{}", m.key, r.thread_id))
                .min_h(28.)
                .child(el().w(22.).center().child(ui::dot(p.border_strong, 5.)))
                .child(ui::line(title_of(r), xs(), p.text_muted).grow(1.).min_w(0.))
                .child(ui::line(since(r.last_activity_at), tiny(), p.text_faint))
                .on_press(move |s: &mut State| peers::focus_thread(s, &computer, thread.clone()))
        })
        .collect()
}

/// The environments linked to the computer in use: where its agents can
/// delegate work and run tools.
fn reach(s: &State, m: &Machine<'_>) -> Vec<El> {
    let p = &s.palette;
    if !m.in_use {
        return Vec::new();
    }
    let links = match &s.remote.linked.links {
        Some(Ok(links)) if !links.is_empty() => links,
        Some(Err(e)) => {
            return vec![
                label(s, "Agents here can reach"),
                ui::error_line(s, e.clone()),
            ];
        }
        _ => return Vec::new(),
    };
    let mut out = vec![label(s, "Agents here can reach")];
    let now = Utc::now();
    for link in links {
        let days = (link.expires_at - now).num_days();
        let mut words = vec![
            remote::linked::access_label(link.access).to_string(),
            remote::linked::preference_label(link.preference).to_string(),
        ];
        let (dot, ink) = if link.revoked || link.expires_at <= now {
            words = vec!["Link revoked or expired".to_string()];
            (p.danger, p.danger)
        } else if days < 7 {
            words.push(match days {
                d if d < 1 => "expires today".to_string(),
                1 => "1 day left".to_string(),
                d => format!("{d} days left"),
            });
            (p.warning, p.warning)
        } else {
            (p.success, p.text_faint)
        };
        let host = link
            .urls
            .first()
            .map(|url| zlo_client::environments::host_of(url).to_string());
        let mut line = ui::hover_row(s, format!("machine-link-{}", link.environment_id))
            .min_h(38.)
            .child(
                el().w(22.)
                    .center()
                    .child(icon(glyph(&link.label), 14.).color(p.text_muted)),
            )
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .gap(1.)
                    .child(ui::line(link.label.clone(), xs_med(), p.text))
                    .child(ui::line(words.join(" · "), tiny(), ink)),
            )
            .child(ui::dot(dot, 6.))
            .on_press(|s: &mut State| crate::workspace::show(s, Page::Computers));
        if let Some(host) = host {
            line = line.help(host);
        }
        out.push(line);
    }
    out
}

/// One fact: what it is, then its value, which a press copies when
/// `copy` says so.
fn fact(s: &State, key: String, name: &str, value: String, ink: Color, copy: bool) -> El {
    let p = &s.palette;
    let line = row()
        .key(key)
        .w_full()
        .min_h(24.)
        .px(8.)
        .gap(8.)
        .items_center()
        .radius(crate::design::ROW_RADIUS)
        .child(el().w(64.).child(ui::line(name, tiny(), p.text_faint)))
        .child(
            ui::line(value.clone(), xs(), ink)
                .grow(1.)
                .min_w(0.)
                .help_when_truncated(value.clone()),
        );
    if !copy {
        return line;
    }
    line.child(icon(&icons::COPY, 11.).color(p.text_faint))
        .hover(p.hover)
        .press(p.hover)
        .hover_motion(motion::hover(), motion::hover())
        .cursor(rune::Cursor::Pointer)
        .help("Copy")
        .on_press(move |_: &mut State, tx: &mut rune::Tx| tx.copy(value.clone()))
}

pub(in crate::chat::side) fn facts(s: &State, m: &Machine<'_>) -> Vec<El> {
    let p = &s.palette;
    let mut out = Vec::new();
    if let Some(address) = &m.address {
        out.push(fact(
            s,
            format!("machine-fact-address-{}", m.key),
            "Address",
            address.clone(),
            p.text_muted,
            true,
        ));
    } else if m.key == zlo_client::environments::THIS_MAC {
        out.push(fact(
            s,
            format!("machine-fact-address-{}", m.key),
            "Address",
            zlo_client::mac_or!(
                "Only this Mac can reach it",
                "Only this computer can reach it"
            )
            .into(),
            p.text_faint,
            false,
        ));
    }
    if let Some(version) = &m.version {
        out.push(fact(
            s,
            format!("machine-fact-version-{}", m.key),
            "Version",
            version.clone(),
            p.text_muted,
            false,
        ));
    }
    if let Some(sync) = config_sync::line(s, &m.key, &m.label) {
        out.push(fact(
            s,
            format!("machine-fact-sync-{}", m.key),
            "Settings",
            sync.text,
            match sync.tone {
                config_sync::Tone::Quiet | config_sync::Tone::Good => p.text_muted,
                config_sync::Tone::Warn => p.warning,
                config_sync::Tone::Bad => p.danger,
            },
            false,
        ));
    }
    let hands = if m.in_use {
        s.remote.focused_computer_readiness.as_ref()
    } else {
        peers::get(s, &m.key).and_then(|peer| peer.computer_readiness.as_ref())
    };
    if let Some(hands) = hands {
        let ready = hands.ready();
        out.push(fact(
            s,
            format!("machine-fact-hands-{}", m.key),
            "Computer use",
            if ready { "Ready" } else { "Needs setup" }.into(),
            if ready { p.text_muted } else { p.warning },
            false,
        ));
    }
    out
}

/// Why ZLO cannot see into a station, in a sentence.
pub(crate) fn why(m: &Machine<'_>) -> Option<String> {
    match &m.state {
        EnvState::Blocked(why) => Some(why.clone()),
        EnvState::Asleep => Some(format!(
            "{} is offline on your tailnet. ZLO reconnects when it is back.",
            m.label
        )),
        EnvState::Silent => Some(format!(
            "{} isn't answering. ZLO keeps trying and goes on as soon as it is back.",
            m.label
        )),
        EnvState::Saved => Some("ZLO has not connected to it yet.".into()),
        EnvState::Connecting => Some("Connecting…".into()),
        EnvState::Connected if !m.known() => Some("Loading its threads…".into()),
        EnvState::Connected => None,
    }
}

/// The open station's detail. `roomy` (the wide layout's right half)
/// draws the day strip taller.
pub(super) fn detail(s: &State, m: &Machine<'_>, roomy: bool) -> El {
    let p = &s.palette;
    let mut out = col()
        .key(format!("machine-detail-{}", m.key))
        .w_full()
        .gap(8.)
        .transition(rune::Transition::reveal(rune::Edge::Top));
    if let Some(why) = why(m) {
        out = out.child(el().w_full().px(8.).child(ui::para(
            why,
            xs(),
            if matches!(m.state, EnvState::Blocked(_)) {
                p.danger
            } else {
                p.text_muted
            },
        )));
    }
    if m.known() {
        out = out.child(day(s, m, roomy));
        let running = running(s, m);
        let latest = latest(s, m);
        if running.is_empty() && latest.is_empty() {
            out = out.child(el().w_full().px(8.).child(ui::line(
                format!("No threads on {} yet.", m.label),
                xs(),
                p.text_faint,
            )));
        }
        if !running.is_empty() {
            out = out.child(rule(s)).child(
                col()
                    .w_full()
                    .gap(ROW_GAP)
                    .child(label(s, "Running"))
                    .children(running),
            );
        }
        if !latest.is_empty() {
            out = out.child(rule(s)).child(
                col()
                    .w_full()
                    .gap(ROW_GAP)
                    .child(label(s, "Latest"))
                    .children(latest),
            );
        }
    }
    let reach = reach(s, m);
    if !reach.is_empty() {
        out = out
            .child(rule(s))
            .child(col().w_full().gap(ROW_GAP).children(reach));
    }
    out
}
