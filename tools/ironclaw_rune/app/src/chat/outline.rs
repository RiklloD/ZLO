//! The prompt outline, after MonoCode's `transcript/outline.rs` (MIT): one short tick per message you sent,
//! stacked on the transcript's right edge. The tick for the part on screen
//! is lit. Pointing at the rail magnifies the ticks around the pointer like
//! the macOS Dock and shows the prompt with the start of its answer; a click
//! jumps there.
//!
//! Each prompt row reports
//! where it lies ([`saw`]) and the view re-runs only when the lit tick moves.

use std::collections::HashMap;
use std::rc::Rc;

use rune::{El, Tx, col, el, row, text};
use zlo_client::transcript::{self, Row};

use super::{ChatState, Item, flow};
use crate::state::State;

/// How far above the viewport's top a prompt's row starts before the
/// pinned chip stands in for it.
const PIN_PAST: f32 = 24.;
/// The pinned chip's top inside the transcript area, under the header.
const PIN_TOP: f32 = 8.;
const PIN_MAX_WIDTH: f32 = 520.;
const BAR_HEIGHT: f32 = 2.;
const BAR_WIDTH: f32 = 11.;
const BAR_WIDTH_LIFTED: f32 = 24.;
const BAR_OPACITY_IDLE: f32 = 0.18;
const BAR_OPACITY_LIT: f32 = 0.85;
const BAR_GAP: f32 = 10.;
const BAR_GAP_MIN: f32 = 1.;
const STACK_MAX: f32 = 330.;
/// Bars on each side of the pointer that lift with it.
const RIPPLE_SPAN: usize = 2;
const MIN_PROMPTS: usize = 2;
/// Narrower transcripts keep the reading column clear.
const MIN_WIDTH: f32 = 900.;
const CARD_WIDTH: f32 = 288.;
/// The stack's padding above the first tick.
const BAR_PAD: f32 = 8.;
/// The card's top against its tick's row (it sat 24 pt above the row).
const CARD_LIFT: f32 = -24.;
/// A tick's lift and ink: quick and critically damped, so the ripple
/// follows the pointer without trailing it.
const TICK_SPRING: rune::Spring = rune::Spring::new(0.18, 0.);
/// The preview card gliding between ticks, and the rail's own entrance.
const CARD_SPRING: rune::Spring = rune::Spring::new(0.2, 0.);

#[derive(Clone, PartialEq)]
pub(crate) struct Prompt {
    /// The user row's item key in the transcript list.
    pub key: String,
    pub label: String,
    pub reply: Option<String>,
}

#[derive(Default)]
pub(crate) struct OutlineState {
    prompts: Vec<Prompt>,
    /// The rows `prompts` was read from: each prompt's user row and the
    /// reply under it, so a fold that moved neither (a streaming token
    /// past the reply's first line) costs a pointer compare per prompt.
    sources: Vec<(Rc<Row>, Option<Rc<Row>>)>,
    pub(super) hovered: Option<usize>,
    /// The prompt at the top of the viewport.
    active: Option<usize>,
    /// The active prompt's own row has scrolled off the top: the pinned
    /// chip ([`pin`]) stands in for it.
    pinned: bool,
    /// Where each prompt row was laid out last (window y), by key.
    tops: HashMap<String, f32>,
    /// The transcript viewport: its top (window y), width and height.
    pub(crate) viewport: [f32; 3],
}

impl OutlineState {
    /// Follow a new item list: prompts are worked out again only for the
    /// user rows (and the replies under them) that changed.
    pub(crate) fn sync(&mut self, items: &[Item]) {
        let sources = prompt_sources(items);
        let same = sources.len() == self.sources.len()
            && sources.iter().zip(&self.sources).all(|((u, r), (ou, or))| {
                Rc::ptr_eq(u, ou)
                    && match (r, or) {
                        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                        (None, None) => true,
                        _ => false,
                    }
            });
        if same {
            return;
        }
        let users_same = sources.len() == self.sources.len()
            && sources
                .iter()
                .zip(&self.sources)
                .all(|((u, _), (ou, _))| Rc::ptr_eq(u, ou));
        let prompts = if users_same {
            // Only replies moved (a streaming answer): relabel those.
            let mut prompts = self.prompts.clone();
            for (ix, ((_, reply), (_, was))) in sources.iter().zip(&self.sources).enumerate() {
                let moved = match (reply, was) {
                    (Some(a), Some(b)) => !Rc::ptr_eq(a, b),
                    (None, None) => false,
                    _ => true,
                };
                if moved && let Some(p) = prompts.get_mut(ix) {
                    p.reply = reply.as_deref().and_then(reply_line);
                }
            }
            prompts
        } else {
            sources
                .iter()
                .map(|(u, r)| prompt_of(u, r.as_deref()))
                .collect()
        };
        self.sources = sources;
        self.set(prompts);
    }

    pub(crate) fn set(&mut self, prompts: Vec<Prompt>) {
        if self.prompts != prompts {
            self.tops.retain(|k, _| prompts.iter().any(|p| p.key == *k));
            self.prompts = prompts;
            self.active = self.compute_active();
            self.pinned = self.compute_pinned();
        }
    }

    /// Whether the active prompt's row starts above the viewport ([`PIN_PAST`]
    /// or more), or is not laid out at all (virtualized away above).
    fn compute_pinned(&self) -> bool {
        let Some(p) = self.active.and_then(|ix| self.prompts.get(ix)) else {
            return false;
        };
        match self.tops.get(&p.key) {
            Some(y) => *y < self.viewport[0] - PIN_PAST,
            // No row for it: above the rows the list keeps, once the list
            // has been laid out at all (a thread opened at its end).
            None => self.viewport[2] > 0.,
        }
    }

    fn compute_active(&self) -> Option<usize> {
        let top = self.viewport[0] + 40.;
        let mut active = None;
        for (ix, p) in self.prompts.iter().enumerate() {
            match self.tops.get(&p.key) {
                Some(y) if *y <= top => active = Some(ix),
                Some(_) => break,
                // Not laid out (virtualized away above): it is above.
                None if active.is_some() || ix == 0 => active = Some(ix),
                None => {}
            }
        }
        active
    }

    /// Record where the prompt row `key` was laid out (window `y`). Returns
    /// whether the view must run again (the lit tick or the chip changed),
    /// and whether that change should animate: the chip rises in and drops
    /// away with the hand's scroll, while a row's first layout (a thread
    /// opening) lands it with everything else.
    pub(crate) fn place(&mut self, key: &str, y: f32) -> (bool, bool) {
        let seen = self.tops.insert(key.to_string(), y).is_some();
        let active = self.compute_active();
        let moved = active != self.active;
        self.active = active;
        let pinned = self.compute_pinned();
        let flipped = pinned != self.pinned;
        self.pinned = pinned;
        (moved || flipped, flipped && seen)
    }
}

/// A prompt row of `thread` was laid out at window `y`. Unless the lit tick
/// moved, the view does not run again.
pub(crate) fn saw(s: &mut State, thread: &str, key: &str, y: f32, tx: &mut Tx) {
    let Some(c) = super::chat_for(s, thread) else {
        tx.live_only();
        return;
    };
    match c.outline.place(key, y) {
        (_, true) => tx.animated(),
        (true, _) => {}
        _ => tx.live_only(),
    }
}

/// The prompt being answered on screen, pinned as one line at the top of
/// the transcript once its own row has scrolled away: what a sticky section
/// header is to a list (the rows are virtual, so the row itself cannot
/// stick). A click goes back to the prompt.
pub(crate) fn pin(s: &State, chat: &ChatState) -> Option<El> {
    let o = &chat.outline;
    if !o.compute_pinned() {
        return None;
    }
    let prompt = o.prompts.get(o.active?)?;
    if prompt.label.is_empty() {
        return None;
    }
    let p = &s.palette;
    let thread = chat.thread_id.clone();
    let target = super::view::row_key(&prompt.key);
    let chip = row()
        .key("prompt-pin-chip")
        .role("button")
        .label(format!("Your message: {}", prompt.label))
        .h(28.)
        .max_w(PIN_MAX_WIDTH)
        .min_w(0.)
        .px(12.)
        .gap(8.)
        .center_y()
        .radius(14.)
        .fill(p.surface_overlay)
        .border(1., p.border_strong)
        .hover(p.hover)
        .cursor(rune::Cursor::Pointer)
        .press_scale(crate::design::motion::press())
        .child(rune::icon(&crate::icons::ARROW_UP, 12.).color(p.text_faint))
        .child(
            text(prompt.label.clone())
                .key("prompt-pin-text")
                .font(flow::type_at(s, 12., 16., 400.))
                .color(p.text_muted)
                .single_line()
                .truncate()
                .min_w(0.),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if let Some(c) = super::chat_for(s, &thread) {
                c.climb_until = None;
            }
            tx.scroll_into_view(target.clone());
        });
    Some(
        row()
            .key("prompt-pin")
            .pin(Some(48.), Some(PIN_TOP), Some(48.), None)
            .justify_center()
            .transition(crate::design::motion::pop(-6.))
            .child(chip),
    )
}

/// Each sent message's row and the reply its outline card previews: the
/// first non-empty reply under it.
fn prompt_sources(items: &[Item]) -> Vec<(Rc<Row>, Option<Rc<Row>>)> {
    let mut out: Vec<(Rc<Row>, Option<Rc<Row>>)> = Vec::new();
    for item in items {
        let Item::Row(row) = item else { continue };
        match &**row {
            Row::User { .. } => out.push((Rc::clone(row), None)),
            Row::Assistant { text, .. } => {
                if let Some((_, reply)) = out.last_mut()
                    && reply.is_none()
                    && !text.trim().is_empty()
                {
                    *reply = Some(Rc::clone(row));
                }
            }
            _ => {}
        }
    }
    out
}

fn reply_line(reply: &Row) -> Option<String> {
    match reply {
        Row::Assistant { text, .. } => Some(first_line(text, 120)),
        _ => None,
    }
}

fn prompt_of(user: &Row, reply: Option<&Row>) -> Prompt {
    let label = match user {
        Row::User {
            text, attachments, ..
        } => first_line(&transcript::readable(text, attachments), 160),
        _ => String::new(),
    };
    Prompt {
        key: user.key().to_string(),
        label,
        reply: reply.and_then(reply_line),
    }
}

/// The first non-empty line, whitespace collapsed, at most `max` chars.
pub(crate) fn first_line(text: &str, max: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("```"))
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut out: String = line.chars().take(max).collect();
    if line.chars().count() > max {
        out.push('…');
    }
    out
}

/// One bar per prompt while they fit; the gap shrinks first, then a window
/// slides to keep the active prompt in view, preferring the newest.
fn bar_stack(count: usize, active: Option<usize>, budget: f32) -> (usize, usize, f32) {
    let fit = (((budget + BAR_GAP_MIN) / (BAR_HEIGHT + BAR_GAP_MIN)).floor() as usize).max(1);
    let (start, end) = if count <= fit {
        (0, count)
    } else {
        let newest = count - fit;
        let start = active.map_or(newest, |a| a.min(newest));
        (start, start + fit)
    };
    let shown = end - start;
    let gap = if shown > 1 {
        ((budget - shown as f32 * BAR_HEIGHT) / (shown - 1) as f32)
            .floor()
            .clamp(BAR_GAP_MIN, BAR_GAP)
    } else {
        0.
    };
    (start, end, gap)
}

/// Dock magnification: 1 on the hovered bar, tapering to 0 past the span.
fn bar_lift(index: usize, hover: Option<usize>) -> f32 {
    let Some(hover) = hover else { return 0. };
    let distance = index.abs_diff(hover);
    if distance > RIPPLE_SPAN {
        return 0.;
    }
    (RIPPLE_SPAN + 1 - distance) as f32 / (RIPPLE_SPAN + 1) as f32
}

/// The rail over the transcript's right edge, or nothing when there are
/// too few prompts or too little room.
pub(crate) fn view(s: &State, chat: &ChatState) -> Option<El> {
    let o = &chat.outline;
    let [_, width, height] = o.viewport;
    if o.prompts.len() < MIN_PROMPTS || width < MIN_WIDTH {
        return None;
    }
    let p = &s.palette;
    let budget = STACK_MAX.min((height * 0.6).floor()).max(BAR_HEIGHT);
    let (start, end, gap) = bar_stack(o.prompts.len(), o.active, budget);
    let hover = o.hovered.filter(|h| (start..end).contains(h));
    let ink = |a: f32| {
        if p.light {
            rune::Color::BLACK.alpha(a)
        } else {
            rune::Color::WHITE.alpha(a)
        }
    };
    let mut bars = col()
        .key("outline")
        .role("toolbar")
        .label("Your messages")
        .w(BAR_WIDTH_LIFTED)
        .py(BAR_PAD);
    for ix in start..end {
        let prompt = &o.prompts[ix];
        let lift = bar_lift(ix, hover);
        let lit = match hover {
            Some(h) => ix == h,
            None => Some(ix) == o.active,
        };
        let thread = chat.thread_id.clone();
        let hover_thread = chat.thread_id.clone();
        let target = super::view::row_key(&prompt.key);
        // Keyed by the prompt, so a window sliding over a long thread keeps
        // each tick's identity; the tick's width and ink spring on
        // `TICK_SPRING`, so the lift ripples out around the pointer.
        let bar = row()
            .key(format!("outline-bar:{}", prompt.key))
            .role("button")
            .label(prompt.label.clone())
            .w_full()
            .h(BAR_HEIGHT + gap)
            .center_y()
            .justify_end()
            .cursor(rune::Cursor::Pointer)
            .child(
                el().key("tick")
                    .h(BAR_HEIGHT)
                    .w(BAR_WIDTH + (BAR_WIDTH_LIFTED - BAR_WIDTH) * lift)
                    .radius(1.)
                    .fill(ink(if lit {
                        BAR_OPACITY_LIT
                    } else {
                        BAR_OPACITY_IDLE
                    }))
                    .motion(TICK_SPRING),
            )
            .on_hover_change(move |s: &mut State, on: bool, _tx: &mut Tx| {
                if let Some(c) = super::chat_for(s, &hover_thread) {
                    if on {
                        c.outline.hovered = Some(ix);
                    } else if c.outline.hovered == Some(ix) {
                        c.outline.hovered = None;
                    }
                }
            })
            .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                if let Some(c) = super::chat_for(s, &thread) {
                    c.outline.hovered = None;
                    // Somewhere to go: a send's climb stops chasing the end.
                    c.climb_until = None;
                }
                tx.scroll_into_view(target.clone());
            });
        bars = bars.child(bar);
    }
    // One preview card for the whole rail, beside the hovered tick: moving
    // down the rail glides it from tick to tick (and swaps its words)
    // instead of building a new card under each bar.
    if let Some(h) = hover {
        let prompt = &o.prompts[h];
        let top = BAR_PAD + (h - start) as f32 * (BAR_HEIGHT + gap) + CARD_LIFT;
        let mut card = col()
            .key("outline-card")
            .w(CARD_WIDTH)
            .gap(6.)
            .padding(12.)
            .radius(12.)
            .border(1., p.border)
            .fill(p.surface_overlay)
            .shadow(8., 24., rune::Color::BLACK.alpha(0.25))
            // A preview, not a target: the pointer passes through to the
            // transcript under it.
            .inert()
            .motion(CARD_SPRING)
            .transition(
                rune::Transition::offset(6., 0.)
                    .combined(rune::Transition::opacity())
                    .springs(rune::SpringPair::with_exit_ratio(CARD_SPRING, 0.6)),
            )
            .child(
                text(prompt.label.clone())
                    .font(flow::type_at(s, 13., 18., 400.))
                    .color(p.text)
                    .wrap()
                    .max_lines(2),
            );
        if let Some(reply) = &prompt.reply {
            card = card.child(
                text(reply.clone())
                    .key("reply")
                    .font(flow::type_at(s, 13., 18., 400.))
                    .color(p.text_muted)
                    .wrap()
                    .max_lines(2),
            );
        }
        bars = bars.child(card.pin(None, Some(top), Some(BAR_WIDTH_LIFTED + 10.), None));
    }
    Some(
        col()
            .key("outline-rail")
            .pin(None, Some(44.), Some(14.), Some(150.))
            .justify_center()
            .transition(
                rune::Transition::opacity()
                    .combined(rune::Transition::offset(10., 0.))
                    .springs(rune::SpringPair::with_exit_ratio(CARD_SPRING, 0.6)),
            )
            .child(bars),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(key: &str, text: &str) -> Item {
        Item::Row(Rc::new(Row::User {
            key: key.into(),
            text: text.into(),
            pending: false,
            attachments: Vec::new(),
            steer: None,
            scheduled: None,
        }))
    }

    fn reply(key: &str, text: &str) -> Item {
        Item::Row(Rc::new(Row::Assistant {
            key: key.into(),
            text: text.into(),
            streaming: true,
        }))
    }

    /// The pinned chip stands in for the prompt on screen only once that
    /// prompt's own row has scrolled off the top (or was never built).
    #[test]
    fn the_prompt_pins_once_its_row_has_left_the_top() {
        let mut o = OutlineState::default();
        o.sync(&[
            user("u1", "first"),
            reply("a1", "answer"),
            user("u2", "second"),
        ]);
        assert!(!o.compute_pinned(), "nothing is laid out yet");
        o.viewport = [50., 800., 600.];
        o.tops.insert("u1".into(), 60.);
        o.tops.insert("u2".into(), 900.);
        o.active = o.compute_active();
        assert_eq!(o.active, Some(0));
        assert!(!o.compute_pinned(), "the prompt is in view");
        o.tops.insert("u1".into(), 50. - PIN_PAST - 1.);
        assert!(o.compute_pinned(), "its row starts above the viewport");
        o.tops.remove("u1");
        assert!(o.compute_pinned(), "its row is not built: it is above");
        // The next prompt reaches the top: it is on screen, so no chip.
        o.tops.insert("u2".into(), 70.);
        o.active = o.compute_active();
        assert_eq!(o.active, Some(1));
        assert!(!o.compute_pinned());
    }

    /// The outline follows the items by pointer: a fold that moved no
    /// prompt and no reply under one leaves it as it was, and a streaming
    /// reply relabels only its own prompt.
    #[test]
    fn sync_reads_only_the_prompts_that_moved() {
        let mut o = OutlineState::default();
        let mut items = vec![
            user("u1", "first question"),
            reply("a1", "first answer"),
            user("u2", "second question"),
        ];
        o.sync(&items);
        assert_eq!(o.prompts.len(), 2);
        assert_eq!(o.prompts[0].reply.as_deref(), Some("first answer"));
        assert_eq!(o.prompts[1].reply, None);
        let before = o.prompts.as_ptr();
        o.sync(&items);
        assert_eq!(o.prompts.as_ptr(), before, "nothing moved: no new list");
        // The newest reply streams in.
        items.push(reply("a2", "streaming"));
        o.sync(&items);
        assert_eq!(o.prompts[0].label, "first question");
        assert_eq!(o.prompts[1].reply.as_deref(), Some("streaming"));
        items.pop();
        items.push(reply("a2", "streaming more"));
        o.sync(&items);
        assert_eq!(o.prompts[1].reply.as_deref(), Some("streaming more"));
        // A new prompt reads them all again.
        items.push(user("u3", "third"));
        o.sync(&items);
        assert_eq!(o.prompts.len(), 3);
        assert_eq!(o.prompts[2].label, "third");
    }

    #[test]
    fn stack_shrinks_the_gap_then_windows_on_the_newest() {
        let (s, e, gap) = bar_stack(5, None, 330.);
        assert_eq!((s, e, gap), (0, 5, BAR_GAP));
        let (s, e, _) = bar_stack(500, None, 330.);
        assert_eq!(e, 500);
        assert!(s > 0);
        let (s, _, _) = bar_stack(500, Some(3), 330.);
        assert_eq!(s, 3);
    }

    #[test]
    fn lift_tapers_across_the_ripple() {
        assert_eq!(bar_lift(4, Some(4)), 1.);
        assert!(bar_lift(5, Some(4)) > bar_lift(6, Some(4)));
        assert_eq!(bar_lift(8, Some(4)), 0.);
        assert_eq!(first_line("\n  hello   world \nsecond", 40), "hello world");
    }
}
