//! Nova asks: who and what about, the question, why, and the answers, set
//! straight on the sand (`queue.rs` decides what is asked and what an answer
//! does). An answer settles before the next question rises: its plate lights
//! for a moment while the others step back.

use rune::{Align, Color, Cursor, El, TextStyle, Tx, row, text};
use zlo_client::mission::{AttentionItem, AttentionKind};

use super::queue::{self, Answer, Signal, Weight};
use super::words::elapsed;
use super::{bar, nova, phrase, talk};
use crate::icons;
use crate::state::State;

/// How long an answered question stays, its answer lit.
const HOLD: f64 = 0.45;
const PLATE_H: f32 = 36.;
const PLATE_GAP: f32 = 8.;
const FROM_H: f32 = 26.;
const WHY: f32 = 14.;
const WHY_LINE: f32 = 21.;
const OVER_PLATES: f32 = 16.;
const CODE: f32 = 13.;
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
        of: (at, n),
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
    let of = up(s).filter(|x| x.signal.id() == source_ref);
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
    size: f32,
    line: f32,
    /// The width that breaks it evenly.
    measure: f32,
    lines: usize,
    /// Commands, letter for letter.
    code: bool,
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
    let across = (width / (CODE * 0.6)).max(1.) as usize;
    let lines = words
        .lines()
        .map(|line| line.chars().count().div_ceil(across).max(1))
        .sum::<usize>();
    Set {
        words,
        size: CODE,
        line: 20.,
        measure: width,
        lines: lines.min(COMMANDS + 1),
        code: true,
    }
}

/// The command a CLI asks to run, out of "Run Bash: git push".
fn command(item: &AttentionItem) -> Option<&str> {
    (item.kind == AttentionKind::CliApproval)
        .then(|| item.question.split_once(": "))
        .flatten()
        .map(|(_, command)| command)
}

fn set(words: String, size: f32, line: f32, tracking: f32, width: f32, most: usize) -> Set {
    Set {
        measure: phrase::balanced(&words, size, tracking, width),
        lines: phrase::lines(&words, size, tracking, width).min(most),
        words,
        size,
        line,
        code: false,
    }
}

/// Whether a stack is answered as one.
fn together(s: &State, stack: &[AttentionItem]) -> bool {
    stack.len() > 1
        && s.mission.queue.stepping.as_deref() != stack.first().map(|a| a.source_ref.as_str())
}

/// The question: large, and smaller when it is long or the window low.
fn question(s: &State, x: &Up, width: f32) -> Set {
    let words = match &x.signal {
        Signal::Start(confirm) => confirm.start.prompt.clone(),
        Signal::Decision(stack) if together(s, stack) => format!(
            "Allow {} {} times?",
            stack[0].tool_name.as_deref().unwrap_or("this"),
            phrase::count(stack.len())
        ),
        Signal::Decision(stack) => match stack.first() {
            Some(a) if command(a).is_some() => {
                format!("Allow {}?", a.tool_name.as_deref().unwrap_or("this"))
            }
            _ => queue::headline(s, stack),
        },
    };
    let low = s.mission.size[1] < nova::LOW;
    let (size, line) = [(26., 33.), (21., 28.)]
        .into_iter()
        .find(|(size, _)| {
            let tracking = crate::design::display(*size).tracking;
            !low && phrase::lines(&words, *size, tracking, width) <= 2
        })
        .unwrap_or(if low { (19., 25.) } else { (19., 26.) });
    let tracking = crate::design::display(size).tracking;
    set(words, size, line, tracking, width, if low { 2 } else { 4 })
}

fn why(s: &State, x: &Up, width: f32) -> Option<Set> {
    let words = match &x.signal {
        Signal::Start(confirm) => match &confirm.message {
            Some(message) => format!("{message} Approvals stay on."),
            None => "A new project. Approvals stay on.".to_string(),
        },
        Signal::Decision(stack) => {
            let first = stack.first()?;
            // Several at once: what each of them is, for nobody should allow
            // what they cannot see.
            let why = if together(s, stack) {
                let each: Vec<&str> = stack
                    .iter()
                    .map(|a| command(a).unwrap_or(&a.question))
                    .collect();
                return Some(commands(&each, width));
            } else if let Some(one) = command(first) {
                return Some(commands(&[one], width));
            } else {
                first.why.clone()
            };
            let late = stack.iter().any(queue::nudging).then(|| {
                format!(
                    "This has waited {}.",
                    elapsed(first.raised_at, s.mission.now_ms())
                )
            });
            match (why, late) {
                (Some(why), Some(late)) => format!("{why} {late}"),
                (why, late) => why.or(late)?,
            }
        }
    };
    Some(set(words, WHY, WHY_LINE, 0., width * 0.9, 2))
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
    let p = &s.palette;
    let small = |w: String, weight, ink| text(w).font(TextStyle::new(13., weight)).color(ink);
    let (who, about) = from(s, &x.signal);
    let mut line = row()
        .h(FROM_H)
        .max_w(width)
        .gap(7.)
        .center()
        .child(small(who, 600., p.text).nowrap())
        .child(small(about, 400., p.text_muted).truncate());
    let (at, n) = x.of;
    if n > 1 {
        let turn = |forward: bool| {
            let (key, glyph, label) = if forward {
                ("mc-ask-on", &icons::CHEVRON_RIGHT, "The next question")
            } else {
                ("mc-ask-back", &icons::CHEVRON_LEFT, "The question before")
            };
            row()
                .key(key)
                .size(24., 24.)
                .center()
                .radius(12.)
                .hover_group()
                .hover_fill(p.text.alpha(0.08))
                .press_scale(crate::design::motion::press())
                .role("button")
                .cursor(Cursor::Pointer)
                .label(label)
                .child(
                    rune::icon(glyph, 13.)
                        .color(p.text_faint)
                        .group_color(p.text),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    queue::step(s, forward, tx);
                })
        };
        line = line.child(
            row()
                .ml(5.)
                .center_y()
                .child(turn(false))
                .child(small(format!("{} of {n}", at + 1), 400., p.text_faint).nowrap())
                .child(turn(true)),
        );
    }
    line
}

/// One answer as a plate: its number, then its words. The recommended one
/// is the light one.
pub(super) fn plate(s: &State, key: String, n: Option<usize>, label: &str, weight: Weight) -> El {
    let p = &s.palette;
    let (fill, hover, ink, faint) = match weight {
        Weight::Primary => (p.text, p.text.mix(p.bg, 0.12), p.bg, p.bg.alpha(0.6)),
        Weight::Plain => (p.text.alpha(0.09), p.text.alpha(0.16), p.text, p.text_muted),
        Weight::Quiet => (
            Color::TRANSPARENT,
            p.text.alpha(0.08),
            p.text_muted,
            p.text_faint,
        ),
    };
    row()
        .key(key)
        .h(PLATE_H)
        .px(14.)
        .gap(9.)
        .center_y()
        .radius(10.)
        .fill(fill)
        .hover_fill(hover)
        .press_scale(crate::design::motion::press())
        .role("button")
        .cursor(Cursor::Pointer)
        .label(label.to_string())
        .children(n.map(|n| {
            text(n.to_string())
                .font(TextStyle::new(12., 500.))
                .color(faint)
        }))
        .child(
            text(label.to_string())
                .font(TextStyle::new(14., 550.))
                .color(ink)
                .truncate(),
        )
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
                (_, true) => Weight::Quiet,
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
        let w = (phrase::width(&x.label, 14., 0.) + 28. + number).min(width);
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
                let mut e = plate(s, key, n, &label, weight).max_w(width);
                if let Some(help) = help {
                    e = e.help(help);
                }
                return e.on_press(move |s: &mut State, tx: &mut Tx| follow(s, &act, tx));
            };
            // Answered: the one taken lights, the others step back.
            if &key == taken {
                plate(s, key, None, &label, Weight::Primary)
                    .max_w(width)
                    .child(rune::icon(&icons::CHECK, 13.).color(p.bg))
                    .inert()
            } else {
                plate(s, key, n, &label, weight)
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
    let font = crate::design::display(q.size).lh(q.line);
    let mut ask = text(q.words)
        .key(queue::question_id(&id))
        .font(font)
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
                .font(if w.code {
                    TextStyle::new(w.size, 400.).lh(w.line).mono()
                } else {
                    TextStyle::new(w.size, 400.).lh(w.line)
                })
                .color(p.text_muted)
                .max_w(w.measure)
                .align(Align::Center)
                .wrap_anywhere()
                .max_lines(w.lines),
            2,
        ));
    }
    out
}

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
                .font(TextStyle::new(13., 400.).lh(18.))
                .color(s.palette.text_muted),
            4,
        ));
    }
    out
}

/// The question alone, over the line it is being answered on.
pub(super) fn over_writing(s: &State, width: f32) -> Vec<El> {
    up(s).map(|x| ask_lines(s, &x, width)).unwrap_or_default()
}

fn words_height(s: &State, x: &Up, width: f32) -> f32 {
    let q = question(s, x, width);
    let why = why(s, x, width).map_or(0., |w| 5. + w.lines as f32 * w.line);
    FROM_H + q.lines as f32 * q.line + why
}

/// How tall the question stands with its answers.
pub(super) fn height(s: &State, width: f32) -> f32 {
    let Some(x) = up(s) else { return 0. };
    let n = rows(&plates(s, &x), width) as f32;
    let aside = if aside(s, &x).is_some() { 26. } else { 0. };
    words_height(s, &x, width) + OVER_PLATES + n * PLATE_H + (n - 1.) * PLATE_GAP + aside
}

/// The same without them.
pub(super) fn height_over_writing(s: &State, width: f32) -> f32 {
    up(s).map_or(0., |x| words_height(s, &x, width))
}

/// Whether keys may answer now: nothing else has the person's attention.
pub(super) fn hears(s: &State) -> bool {
    !s.mission.bar.commanding() && !talk::showing(s) && !queue::folded(s)
}
