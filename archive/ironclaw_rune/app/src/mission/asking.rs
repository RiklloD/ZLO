//! Nova asks: who and what about, the question, why, and the answers, set
//! straight on the sand (`queue.rs` decides what is asked and what an answer
//! does). An answer settles before the next question rises: its plate lights
//! for a moment while the others step back.

use rune::{Align, Color, Cursor, El, TextStyle, Tx, col, el, row, text};
use zlo_client::mission::{AttentionItem, AttentionKind};

use super::queue::{self, Answer, Signal};
use super::words::span;
use super::{bar, edit, nova, optics, phrase, round, talk};
use crate::icons;
use crate::state::State;

/// How long an answered question stays, its answer lit.
const HOLD: f64 = 0.45;
pub(super) const PLATE_H: f32 = 38.;
const PLATE_GAP: f32 = 8.;
const FROM_H: f32 = 26.;
const OVER_PLATES: f32 = 16.;
/// The most commands shown of a stack.
const COMMANDS: usize = 5;

/// A decision answered a moment ago.
#[derive(Clone)]
pub struct Held {
    signal: Signal,
    answers: Vec<Answer>,
    /// The plate that was taken, by its key.
    taken: String,
    /// The person's own words, when they were the answer.
    words: Option<String>,
    of: (usize, usize),
    until: f64,
}

/// What is up: a question, its answers, and which of them was taken.
struct Up {
    signal: Signal,
    answers: Vec<Answer>,
    taken: Option<String>,
    words: Option<String>,
    /// Its place among what waits.
    of: (usize, usize),
}

/// The question being answered in words. It stays up while that is written,
/// whatever else comes to wait.
fn up_to_write(s: &State) -> Option<Up> {
    let id = &queue::writing(s)?.source_ref;
    let mut all = queue::stacks(s);
    let n = all.len();
    let at = all
        .iter()
        .position(|x| x.iter().any(|a| &a.source_ref == id))?;
    let stack = all.swap_remove(at);
    Some(Up {
        answers: queue::answers(s, &stack),
        signal: Signal::Decision(stack),
        taken: None,
        words: None,
        of: round::place(s).unwrap_or((at, n)),
    })
}

fn up(s: &State) -> Option<Up> {
    if let Some(held) = &s.mission.queue.held {
        return Some(Up {
            signal: held.signal.clone(),
            answers: held.answers.clone(),
            taken: Some(held.taken.clone()),
            words: held.words.clone(),
            of: held.of,
        });
    }
    let all = queue::asked(s);
    let at = queue::spot(s, &all);
    let n = all.len();
    let signal = all.into_iter().nth(at)?;
    let answers = match &signal {
        Signal::Decision(stack) => queue::answers(s, stack),
        Signal::Start(_) => Vec::new(),
    };
    Some(Up {
        signal,
        answers,
        taken: None,
        words: None,
        // While the person catches up, its place on the way.
        of: round::place(s).unwrap_or((at, n)),
    })
}

/// Whether Nova has something to ask here.
pub(super) fn asking(s: &State) -> bool {
    s.mission.queue.held.is_some() || queue::spotlight(s).is_some()
}

fn hold(s: &mut State, was: Up, taken: String, words: Option<String>, tx: &mut Tx) {
    s.mission.queue.held = Some(Held {
        signal: was.signal,
        answers: was.answers,
        taken,
        words,
        of: was.of,
        until: tx.clock() + HOLD,
    });
    tx.wake_after(std::time::Duration::from_secs_f64(HOLD));
    crate::design::motion::snap(tx);
}

/// Take one of the answers.
pub(super) fn take(s: &mut State, answer: &Answer, tx: &mut Tx) {
    if queue::too_soon(s) {
        return;
    }
    tx.animated();
    if queue::settles(s, answer)
        && let Some(was) = up(s)
    {
        hold(s, was, answer.key.clone(), None, tx);
    }
    queue::take(s, answer, tx);
}

/// Answer the question in the person's own words: the writing line opens
/// under it.
pub(super) fn write(s: &mut State, source_ref: &str, tx: &mut Tx) {
    tx.animated();
    bar::put_aside(s);
    s.mission.queue.writing = Some(source_ref.to_string());
    bar::focus(s, "");
}

/// The person's words are the answer.
pub(super) fn written(s: &mut State, source_ref: &str, words: String, tx: &mut Tx) {
    tx.animated();
    let of = up_to_write(s);
    queue::answer_in_words(s, source_ref, words.clone());
    s.mission.queue.writing = None;
    if let Some(was) = of {
        hold(s, was, write_key(source_ref), Some(words), tx);
    }
}

/// Let the answered question go once its moment is over.
pub(super) fn settle(s: &mut State, clock: f64, tx: &mut Tx) -> bool {
    let Some(until) = s.mission.queue.held.as_ref().map(|h| h.until) else {
        return false;
    };
    if clock < until {
        tx.wake_after(std::time::Duration::from_secs_f64(
            (until - clock).min(HOLD),
        ));
        return false;
    }
    tx.animated();
    s.mission.queue.held = None;
    round::tidy(s, tx);
    true
}

/// A scene keeps the answered question as it is.
pub(super) fn linger(s: &mut State) {
    if let Some(held) = s.mission.queue.held.as_mut() {
        held.until = f64::MAX;
    }
}

fn write_key(source_ref: &str) -> String {
    format!("mc-q-{source_ref}-write")
}

// ---- Setting it -------------------------------------------------------------

/// One line of the caption's type.
struct Set {
    words: String,
    font: TextStyle,
    /// The width that breaks it evenly.
    measure: f32,
    lines: usize,
}

impl Set {
    fn height(&self) -> f32 {
        self.lines as f32 * self.font.line_height
    }
}

/// Commands to be allowed, one to a line, exactly as they would run: the
/// reading face joins "--" into a dash.
fn commands(each: &[&str], width: f32) -> Set {
    let shown = if each.len() > COMMANDS {
        COMMANDS - 1
    } else {
        each.len()
    };
    let mut words = each
        .iter()
        .take(shown)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if each.len() > shown {
        words.push_str(&format!("\nand {} more", phrase::count(each.len() - shown)));
    }
    // The code face sets every letter 0.6 em wide.
    let font = optics::line().mono();
    let across = (width / (font.size * 0.6)).max(1.) as usize;
    let lines = words
        .lines()
        .map(|line| line.chars().count().div_ceil(across).max(1))
        .sum::<usize>();
    Set {
        words,
        font,
        measure: width,
        lines: lines.min(COMMANDS + 1),
    }
}

/// Exactly what a yes would let through: the command, the file, the
/// address. An engine older than the field puts it in the question ("Run
/// Bash: git push").
fn exactly(item: &AttentionItem) -> Option<&str> {
    match &item.approval {
        Some(ask) => ask.exactly.as_deref(),
        None => (item.kind == AttentionKind::CliApproval)
            .then(|| item.question.split_once(": "))
            .flatten()
            .map(|(_, command)| command),
    }
}

fn set(words: String, font: TextStyle, width: f32, most: usize) -> Set {
    Set {
        measure: phrase::balanced(&words, &font, width),
        lines: phrase::lines(&words, &font, width).min(most),
        words,
        font,
    }
}

/// Whether a stack is answered as one.
fn together(s: &State, stack: &[AttentionItem]) -> bool {
    stack.len() > 1
        && s.mission.queue.stepping.as_deref() != stack.first().map(|a| a.source_ref.as_str())
}

/// What a stack asks, in words.
pub(super) fn asked(s: &State, stack: &[AttentionItem]) -> String {
    let Some(first) = stack.first() else {
        return String::new();
    };
    if together(s, stack) {
        phrase::all_of(first, stack.len())
    } else if let Some(ask) = &first.approval {
        ask.question.clone()
    } else if exactly(first).is_some() {
        let tool = first.tool_name.as_deref().unwrap_or("this");
        format!("Allow {tool}?")
    } else {
        queue::headline(s, stack)
    }
}

/// What an answer would let through, one by one: nobody should allow what
/// they cannot see.
pub(super) fn unseen<'a>(s: &State, stack: &'a [AttentionItem]) -> Option<Vec<&'a str>> {
    let all = together(s, stack) || exactly(stack.first()?).is_some();
    all.then(|| {
        let shown = if together(s, stack) { stack.len() } else { 1 };
        let some = stack.iter().take(shown);
        some.map(|a| exactly(a).unwrap_or(&a.question)).collect()
    })
}

/// What a yes would do to the file it is about: nobody should allow a change
/// they cannot see.
pub(super) fn change<'a>(s: &State, stack: &'a [AttentionItem]) -> Option<&'a str> {
    let first = stack.first().filter(|_| !together(s, stack))?;
    first.approval.as_ref()?.change.as_deref()
}

/// The same under the question, and how many lines of it there is room for.
fn slip<'a>(s: &State, x: &'a Up) -> Option<(&'a str, usize)> {
    let Signal::Decision(stack) = &x.signal else {
        return None;
    };
    let low = s.mission.size[1] < nova::LOW;
    Some((change(s, stack)?, if low { edit::FEWER } else { edit::FEW }))
}

/// The question: large, and smaller when it is long or the window low.
fn question(s: &State, x: &Up, width: f32) -> Set {
    let words = match &x.signal {
        Signal::Start(confirm) => confirm.start.prompt.clone(),
        Signal::Decision(stack) => asked(s, stack),
    };
    let low = s.mission.size[1] < nova::LOW;
    let large = !low && phrase::lines(&words, &optics::title(), width) <= 2;
    let font = if large {
        optics::title()
    } else {
        optics::lead()
    };
    set(words, font, width, if low { 2 } else { 4 })
}

fn why(s: &State, x: &Up, width: f32) -> Option<Set> {
    let words = match &x.signal {
        Signal::Start(confirm) => match &confirm.message {
            Some(message) => message.clone(),
            None => "A new project, at its profile's own access.".to_string(),
        },
        Signal::Decision(stack) => {
            let first = stack.first()?;
            if let Some(each) = unseen(s, stack) {
                return Some(commands(&each, width));
            }
            let why = first.why.clone();
            let late = stack.iter().any(queue::nudging).then(|| {
                format!(
                    "This has waited {}.",
                    span(first.raised_at, s.mission.now_ms())
                )
            });
            match (why, late) {
                (Some(why), Some(late)) => format!("{why} {late}"),
                (why, late) => why.or(late)?,
            }
        }
    };
    Some(set(words, optics::reading(), width * 0.9, 2))
}

/// Who asks, and what about.
fn from(s: &State, signal: &Signal) -> (String, String) {
    match signal {
        Signal::Start(confirm) => (
            "Nova".into(),
            format!(
                "would like to start this in {}",
                queue::profile_name(s, &confirm.start.profile_id)
            ),
        ),
        Signal::Decision(stack) => stack.first().map_or_else(Default::default, |a| {
            (
                queue::profile_name(s, &a.profile_id),
                a.subagent_title.as_ref().map_or_else(
                    || a.project_title.clone(),
                    |sub| format!("{}, {sub}", a.project_title),
                ),
            )
        }),
    }
}

fn from_line(s: &State, x: &Up, width: f32) -> El {
    let (who, about) = from(s, &x.signal);
    heading(s, who, about, width)
}

/// A caption's first line: whose it is and what it is about.
pub(super) fn heading(s: &State, who: String, about: String, width: f32) -> El {
    let p = &s.palette;
    // What it is about says more than a long name: that gives way first.
    let room = width - 7.;
    let about_w = phrase::width(&about, &optics::line());
    let who_w = (room - about_w).max(room * 0.32);
    row()
        .h(FROM_H)
        .max_w(width)
        .gap(7.)
        .center()
        .child(
            el().max_w(who_w)
                .child(text(who).font(optics::word()).color(p.text).truncate()),
        )
        .child(
            text(about)
                .font(optics::line())
                .color(p.text_muted)
                .truncate(),
        )
}

const OVER_FOOT: f32 = 8.;
const FOOT_H: f32 = 28.;

/// Whether a caption has a foot under its answers.
fn footed(s: &State, of: (usize, usize)) -> bool {
    of.1 > 1 || beyond(s).is_some()
}

pub(super) fn foot_height(s: &State, of: Option<(usize, usize)>) -> f32 {
    match of.filter(|of| footed(s, *of)) {
        Some(_) => OVER_FOOT + FOOT_H,
        None => 0.,
    }
}

/// The way through what waits, under the answers: a caption stands on its
/// last line, so the arrows are where they were for the next press, however
/// long the words above them are.
pub(super) fn foot(s: &State, of: Option<(usize, usize)>) -> Option<El> {
    let (at, n) = of.filter(|of| footed(s, *of))?;
    let p = &s.palette;
    let turn = |forward: bool| {
        let (key, glyph, label) = if forward {
            ("mc-ask-on", &icons::CHEVRON_RIGHT, "The next one")
        } else {
            ("mc-ask-back", &icons::CHEVRON_LEFT, "The one before")
        };
        row()
            .key(key)
            .size(FOOT_H, FOOT_H)
            .center()
            .radius(FOOT_H / 2.)
            .hover_group()
            .hover_fill(p.text.alpha(0.08))
            .press_scale(crate::design::motion::press())
            .role("button")
            .cursor(Cursor::Pointer)
            .label(label)
            .child(
                rune::icon(glyph, 14.)
                    .color(p.text_faint)
                    .group_color(p.text),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if !round::step(s, forward, tx) {
                    queue::step(s, forward, tx);
                }
            })
    };
    let count = |at: usize| format!("{at} of {n}");
    // As wide as it gets, so nothing moves while it counts.
    let wide = phrase::width(&count(n), &optics::line()).ceil() + 2.;
    let pager = (n > 1).then(|| {
        row()
            .center_y()
            .child(turn(false))
            .child(
                row().w(wide).center().child(
                    text(count(at + 1))
                        .font(optics::line())
                        .color(p.text_faint)
                        .nowrap(),
                ),
            )
            .child(turn(true))
    });
    let round = beyond(s).map(|n| {
        let label = format!("Catch up on all {}", phrase::count(n));
        nova::action(s, "mc-ask-round", label, "Space").on_press(|s: &mut State, tx: &mut Tx| {
            round::next(s, tx);
        })
    });
    Some(
        row()
            .key("mc-ask-foot")
            .h(FOOT_H)
            .mt(OVER_FOOT)
            .gap(6.)
            .center()
            .children(pager)
            .children(round),
    )
}

/// How much an answer weighs.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Weight {
    /// The agent's own recommendation: the light one.
    Primary,
    Plain,
    Quiet,
}

/// One answer as a plate: its number, its words, and with `about` what it
/// would mean. The open sheet and Nova offer the same ones.
pub(super) fn plate(
    s: &State,
    key: String,
    n: Option<usize>,
    label: &str,
    about: Option<&str>,
    weight: Weight,
) -> El {
    let p = &s.palette;
    let (fill, over, ink, quiet) = match weight {
        Weight::Primary => (p.text, p.text.mix(p.bg, 0.12), p.bg, p.bg.alpha(0.62)),
        Weight::Plain => (optics::wash(p), optics::wash_hover(p), p.text, p.text_muted),
        Weight::Quiet => (
            Color::TRANSPARENT,
            optics::wash(p),
            p.text_muted,
            p.text_faint,
        ),
    };
    let words = col()
        .min_w(0.)
        .shrink()
        .child(
            text(label.to_string())
                .font(optics::name())
                .color(ink)
                .truncate(),
        )
        .children(about.map(|about| {
            text(about.to_string())
                .font(optics::line())
                .color(quiet)
                .wrap()
                .max_lines(3)
        }));
    let plate = row()
        .key(key)
        .px(14.)
        .gap(9.)
        .radius(11.)
        .fill(fill)
        .hover_fill(over)
        .press_scale(crate::design::motion::press())
        .role("button")
        .cursor(Cursor::Pointer)
        .label(label.to_string())
        .children(n.map(|n| {
            text(n.to_string())
                .font(optics::small().lh(19.))
                .color(quiet)
                .a11y_hidden()
        }))
        .child(words);
    if about.is_some() {
        plate.w_full().py(10.).items_start()
    } else {
        plate.h(PLATE_H).center_y()
    }
}

/// What a plate is, before it is drawn: the caption's height needs only its
/// words.
struct Plate {
    key: String,
    n: Option<usize>,
    label: String,
    weight: Weight,
    help: Option<String>,
    act: Act,
}

#[derive(Clone)]
enum Act {
    Take(Answer),
    Write(String),
    /// Answered only in its own thread (a longer form).
    Open(Box<AttentionItem>),
    Step(String),
    Start,
    NotNow,
}

fn plates(s: &State, x: &Up) -> Vec<Plate> {
    let plain = |key: &str, label: &str, weight, act| Plate {
        key: key.to_string(),
        n: None,
        label: label.to_string(),
        weight,
        help: None,
        act,
    };
    let stack = match &x.signal {
        // No default here either: starting work is the person's click.
        Signal::Start(_) => {
            return vec![
                plain("mc-confirm-start", "Start it", Weight::Plain, Act::Start),
                plain("mc-confirm-cancel", "Not now", Weight::Quiet, Act::NotNow),
            ];
        }
        Signal::Decision(stack) => stack,
    };
    let Some(first) = stack.first() else {
        return Vec::new();
    };
    let numbered = queue::numbered(stack);
    let mut out: Vec<Plate> = x
        .answers
        .iter()
        .enumerate()
        .map(|(i, answer)| Plate {
            key: answer.key.clone(),
            n: numbered.then_some(i + 1),
            label: answer.label.clone(),
            weight: match (answer.default, answer.quiet) {
                (true, _) => Weight::Primary,
                // Allowing never looks likelier than refusing.
                (_, true) if numbered => Weight::Quiet,
                _ => Weight::Plain,
            },
            help: answer.more.clone(),
            act: Act::Take(answer.clone()),
        })
        .collect();
    if queue::takes_words(first) {
        let label = match (&x.words, out.is_empty()) {
            (Some(words), _) => words.as_str(),
            (None, true) => "Write an answer",
            (None, false) => "Something else",
        };
        out.push(Plate {
            key: write_key(&first.source_ref),
            n: Some(out.len() + 1),
            label: label.to_string(),
            weight: if out.is_empty() {
                Weight::Plain
            } else {
                Weight::Quiet
            },
            help: None,
            act: Act::Write(first.source_ref.clone()),
        });
    }
    if out.is_empty() {
        out.push(plain(
            "mc-ask-open",
            "Open it",
            Weight::Plain,
            Act::Open(Box::new(first.clone())),
        ));
    }
    if stack.len() > 1 {
        let stepping = s.mission.queue.stepping.as_deref() == Some(first.source_ref.as_str());
        out.push(plain(
            &format!("mc-q-{}-step", first.source_ref),
            if stepping {
                "Answer together"
            } else {
                "One by one"
            },
            Weight::Quiet,
            Act::Step(first.source_ref.clone()),
        ));
    }
    out
}

fn follow(s: &mut State, act: &Act, tx: &mut Tx) {
    match act {
        Act::Take(answer) => take(s, answer, tx),
        Act::Write(source_ref) => write(s, source_ref, tx),
        Act::Open(item) => super::go_to_attention(s, item, tx),
        Act::Step(first) => queue::step_through(s, first, tx),
        Act::Start => queue::confirm_start(s, tx),
        Act::NotNow => {
            tx.animated();
            s.mission.queue.confirm = None;
        }
    }
}

/// How many rows the plates take.
fn rows(plates: &[Plate], width: f32) -> usize {
    let (mut n, mut at) = (1, 0f32);
    for x in plates {
        let number = if x.n.is_some() { 17. } else { 0. };
        let w = (phrase::width(&x.label, &optics::name()) + 28. + number).min(width);
        let next = if at > 0. { at + PLATE_GAP + w } else { w };
        if next > width {
            n += 1;
            at = w;
        } else {
            at = next;
        }
    }
    n
}

fn plate_row(s: &State, x: &Up, all: Vec<Plate>, width: f32) -> El {
    let p = &s.palette;
    row()
        .max_w(width)
        .gap(PLATE_GAP)
        .flex_wrap()
        .center()
        .children(all.into_iter().map(|plate_| {
            let Plate {
                key,
                n,
                label,
                weight,
                help,
                act,
            } = plate_;
            let Some(taken) = &x.taken else {
                let mut e = plate(s, key, n, &label, None, weight).max_w(width);
                if let Some(help) = help {
                    e = e.help(help);
                }
                return e.on_press(move |s: &mut State, tx: &mut Tx| follow(s, &act, tx));
            };
            // Answered: the one taken lights, the others step back.
            if &key == taken {
                plate(s, key, None, &label, None, Weight::Primary)
                    .max_w(width)
                    .child(rune::icon(&icons::CHECK, 13.).color(p.bg))
                    .inert()
            } else {
                plate(s, key, n, &label, None, weight)
                    .max_w(width)
                    .opacity(0.22)
                    .inert()
            }
        }))
}

/// Nova's own word on a question, beside the agent's.
fn aside(s: &State, x: &Up) -> Option<String> {
    let Signal::Decision(stack) = &x.signal else {
        return None;
    };
    let first = stack.first().filter(|_| stack.len() == 1)?;
    queue::suggestion(s, first).map(|choice| format!("Nova would pick {}.", choice.label))
}

/// The question and why, as the lines of a caption from the `nth` on.
fn ask_lines(s: &State, x: &Up, width: f32) -> Vec<El> {
    let p = &s.palette;
    let id = x.signal.id().to_string();
    let q = question(s, x, width);
    let mut ask = text(q.words)
        .key(queue::question_id(&id))
        .font(q.font)
        .color(p.text)
        .max_w(q.measure)
        .align(Align::Center)
        .wrap_anywhere()
        .max_lines(q.lines);
    if let Signal::Decision(stack) = &x.signal
        && let Some(item) = stack.first().cloned()
        && x.taken.is_none()
    {
        // It travels into the thread's sheet when that opens.
        ask = ask
            .matched(queue::question_id(&id))
            .cursor(Cursor::Pointer)
            .help("Open where this comes from")
            .on_press(move |s: &mut State, tx: &mut Tx| {
                super::go_to_attention(s, &item, tx);
            });
    }
    let mut out = vec![
        nova::settling(from_line(s, x, width).key(format!("mc-ask-from-{id}")), 0),
        nova::settling(ask, 1),
    ];
    if let Some(w) = why(s, x, width) {
        out.push(nova::settling(
            text(w.words)
                .key(format!("mc-ask-why-{id}"))
                .mt(5.)
                .font(w.font)
                .color(p.text_muted)
                .max_w(w.measure)
                .align(Align::Center)
                .wrap_anywhere()
                .max_lines(w.lines),
            2,
        ));
    }
    if let Some((change, most)) = slip(s, x) {
        out.push(nova::settling(
            edit::view(s, change, width, most)
                .key(format!("mc-ask-change-{id}"))
                .mt(OVER_SLIP),
            2,
        ));
    }
    out
}

const OVER_SLIP: f32 = 10.;

/// What Nova asks, top line first.
pub(super) fn view(s: &State, width: f32) -> Vec<El> {
    let Some(x) = up(s) else {
        return Vec::new();
    };
    let id = x.signal.id().to_string();
    let mut out = ask_lines(s, &x, width);
    let all = plates(s, &x);
    out.push(nova::settling(
        plate_row(s, &x, all, width)
            .key(format!("mc-ask-plates-{id}"))
            .mt(OVER_PLATES),
        3,
    ));
    if let Some(words) = aside(s, &x) {
        out.push(nova::settling(
            text(words)
                .key(format!("mc-ask-aside-{id}"))
                .mt(8.)
                .font(optics::line())
                .color(s.palette.text_muted),
            4,
        ));
    }
    out.extend(foot(s, Some(x.of)).map(|foot| nova::settling(foot, 5)));
    out
}

/// How many things there are to catch up on, when it is more than what is
/// asked: out in the garden the question would hide them.
fn beyond(s: &State) -> Option<usize> {
    if s.mission.focus.is_some() || round::going(s) {
        return None;
    }
    let n = round::waiting(s);
    (n > queue::asked(s).len()).then_some(n)
}

/// The question alone, over the line it is being answered on.
pub(super) fn over_writing(s: &State, width: f32) -> Vec<El> {
    up_to_write(s)
        .map(|x| ask_lines(s, &x, width))
        .unwrap_or_default()
}

fn words_height(s: &State, x: &Up, width: f32) -> f32 {
    let why = why(s, x, width).map_or(0., |w| 5. + w.height());
    let slip = slip(s, x).map_or(0., |(change, most)| OVER_SLIP + edit::height(change, most));
    FROM_H + question(s, x, width).height() + why + slip
}

/// How tall the question stands with its answers.
pub(super) fn height(s: &State, width: f32) -> f32 {
    let Some(x) = up(s) else { return 0. };
    let n = rows(&plates(s, &x), width) as f32;
    let aside = if aside(s, &x).is_some() { 26. } else { 0. };
    let foot = foot_height(s, Some(x.of));
    words_height(s, &x, width) + OVER_PLATES + n * PLATE_H + (n - 1.) * PLATE_GAP + aside + foot
}

/// The same without them.
pub(super) fn height_over_writing(s: &State, width: f32) -> f32 {
    up_to_write(s).map_or(0., |x| words_height(s, &x, width))
}

/// Whether keys may answer now: nothing else has the person's attention.
pub(super) fn hears(s: &State) -> bool {
    !s.mission.bar.commanding() && !talk::showing(s) && !queue::folded(s) && !round::speaks(s)
}
