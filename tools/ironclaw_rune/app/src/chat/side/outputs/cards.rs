//! Drawing the shelf: a lens over the kinds of file, the pinned cards,
//! then each turn under its prompt: a card per deliverable showing what is
//! in it, and the turn's working files folded under them.

use chrono::{Local, TimeZone, Utc};
use rune::{Color, El, SurfaceFit, col, el, icon, row};
use rune_kit::Kit;

use super::super::ui::{self, sm, sm_med, xs};
use super::super::{SideState, side_mut};
use super::peek::{Line, Peek};
use super::shelf::{Kind, Section, Shelf};
use super::view::{Shape, age, entry, glyph};
use super::{Change, Node, OutputsState, local_copy, open, story, toggle_pin, within};
use crate::design::kit::{self, Turn};
use crate::design::motion;
use crate::icons;
use crate::jobs;
use crate::state::State;

const PAD: f32 = 12.;
const GAP: f32 = 8.;
/// The lens shows from this many files up.
const LENS_FROM: usize = 6;

/// Cards across a shelf `width` wide.
fn columns(width: f32) -> usize {
    match width {
        w if w >= 760. => 3,
        w if w >= 400. => 2,
        _ => 1,
    }
}

/// One lens chip: a kind and how many files of it there are.
fn lens_chip(s: &State, kind: Option<Kind>, count: usize, on: bool) -> El {
    let p = &s.palette;
    row()
        .key(format!("outputs-lens-{}", kind.map_or("all", Kind::id)))
        .role("button")
        .label(format!("{}: {count}", kind.map_or("All", Kind::label)))
        .focusable(true)
        .focus_ring(2., 2., crate::design::kit(p).c.border_focus)
        .h(24.)
        .px(9.)
        .gap(5.)
        .items_center()
        .radius(12.)
        .fill(if on { p.active } else { Color::TRANSPARENT })
        .border(1., if on { p.border_strong } else { p.border })
        .hover(p.hover)
        .press(p.hover)
        .hover_motion(motion::HOVER, motion::HOVER)
        .press_scale(motion::PRESS)
        .motion(motion::SLIDE)
        .cursor(rune::Cursor::Pointer)
        .child(row().child(ui::line(
            kind.map_or("All", Kind::label),
            ui::xs_med(),
            if on { p.text } else { p.text_muted },
        )))
        .child(row().child(ui::line(count.to_string(), xs(), p.text_faint)))
        .on_press(move |s: &mut State| {
            if let Some(x) = side_mut(s) {
                x.outputs.lens = kind;
            }
        })
}

/// The lens: one chip per kind of file, in one row that scrolls sideways.
/// Only for a workspace with enough files of enough kinds to want
/// narrowing; a handful reads faster whole.
fn lens(s: &State, o: &OutputsState) -> Option<El> {
    let files = o.files();
    let counts: Vec<(Kind, usize)> = Kind::ALL
        .iter()
        .map(|k| (*k, files.iter().filter(|f| Kind::of(&f.name) == *k).count()))
        .filter(|(_, n)| *n > 0)
        .collect();
    if o.lens.is_none() && (files.len() <= LENS_FROM || counts.len() < 3) {
        return None;
    }
    let mut chips = row().key("outputs-lens").px(PAD).gap(6.).child(lens_chip(
        s,
        None,
        files.len(),
        o.lens.is_none(),
    ));
    for (kind, n) in counts {
        chips = chips.child(lens_chip(s, Some(kind), n, o.lens == Some(kind)));
    }
    Some(
        row()
            .key("outputs-lens-strip")
            .w_full()
            .pb(4.)
            .scroll_x()
            .child(chips),
    )
}

/// A cell that reads as a number: its column sets to the right.
fn numeric(cell: &str) -> bool {
    let digits = cell.trim_end_matches('%').replace([',', '.', '-', '+'], "");
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

/// What a card shows of its file, when there is something of it to show
/// small. A file with nothing (an Office document, a PDF, a binary) gets
/// no window on it: its card is the name alone.
fn peek(s: &State, o: &OutputsState, node: &Node, width: f32) -> Option<El> {
    let p = &s.palette;
    match o.peeks.get(node)? {
        Peek::Image(image) if image.error().is_none() => {
            // As tall as the picture, within what a card may take.
            let aspect = image
                .intrinsic_size()
                .map_or(1.6, |[w, h]| (w / h.max(1.)).clamp(0.6, 3.));
            Some(
                el().key("peek-image")
                    .w_full()
                    .h((width / aspect).clamp(72., 150.).round())
                    .clip_rounded(0.)
                    .pixels_fit(image.pixels(), SurfaceFit::Fill),
            )
        }
        Peek::Text { title, lines, mono } => {
            let mut text = col().w_full().px(10.).pt(9.).pb(8.).gap(2.);
            if let Some(title) = title {
                text = text.child(ui::line(title.clone(), sm_med(), p.text));
            }
            for (kind, line) in lines.iter().take(if title.is_some() { 5 } else { 7 }) {
                text = text.child(match (*mono, kind) {
                    (true, _) => ui::line(line.clone(), ui::MONO_XS, p.text_muted),
                    (false, Line::Head) => ui::line(line.clone(), ui::xs_med(), p.text).pt(3.),
                    (false, Line::Bullet) => row()
                        .w_full()
                        .gap(6.)
                        .child(row().child(ui::line("•", xs(), p.text_faint)))
                        .child(
                            ui::line(line.clone(), xs(), p.text_muted)
                                .grow(1.)
                                .min_w(0.),
                        ),
                    (false, Line::Body) => ui::line(line.clone(), xs(), p.text_muted),
                });
            }
            Some(text)
        }
        Peek::Table(rows) => {
            // Each column as wide as its longest cell asks, so a column of
            // dates is not cut to make room for one of single digits.
            let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
            let weight = |ix: usize| {
                rows.iter()
                    .filter_map(|r| r.get(ix))
                    .map(|c| c.chars().count())
                    .max()
                    .unwrap_or(1)
                    .clamp(3, 18) as f32
            };
            let mut table = col().w_full().pt(4.);
            for (at, cells) in rows.iter().enumerate() {
                let mut line = row().w_full().h(20.).px(10.).gap(10.).items_center();
                for ix in 0..columns {
                    let cell = cells.get(ix).cloned().unwrap_or_default();
                    // A column of numbers sets to the right, header and all.
                    let right = rows.len() > 1
                        && rows
                            .iter()
                            .skip(1)
                            .filter_map(|r| r.get(ix))
                            .all(|c| numeric(c));
                    let text = ui::line(
                        cell,
                        if at == 0 { ui::xs_med() } else { xs() },
                        if at == 0 { p.text } else { p.text_muted },
                    )
                    .shrink()
                    .min_w(0.);
                    let slot = row().grow(weight(ix)).min_w(0.);
                    line = line.child(if right { slot.justify_end() } else { slot }.child(text));
                }
                table = table.child(line);
                if at == 0 {
                    table = table.child(el().w_full().h(1.).fill(p.border));
                }
            }
            Some(table.pb(4.))
        }
        // On its way: the card holds a window's room so it does not jump.
        Peek::Loading => Some(el().w_full().h(56.)),
        _ => None,
    }
}

/// The word and facts under a card's name: what the turn did to it, its
/// folder, its size, how long ago.
fn facts(o: &OutputsState, node: &Node) -> String {
    let mut parts = Vec::new();
    match o.change(node) {
        Some(Change::New) => parts.push("New".to_string()),
        Some(Change::Edited) => parts.push("Edited".to_string()),
        None => {}
    }
    if let Some(dir) = within(&node.path) {
        parts.push(dir);
    }
    if let Some(size) = node.size {
        parts.push(zlo_client::attachments::format_bytes(size));
    }
    if let Some(at) = node.modified {
        parts.push(age(at, Local::now()));
    }
    parts.join(" · ")
}

/// One deliverable's card: a window on what is in it (when there is
/// something to show small) over its name and facts. Pressing it puts the
/// file on stage, its corner pins it, and it drags out of the window as
/// the file itself.
fn card(s: &State, k: &Kit, o: &OutputsState, node: &Node, width: f32, pinned: bool) -> El {
    let p = &s.palette;
    // On stage: the person's pick, or the lead a wide pane follows.
    let showing = o.opened_path.as_deref() == Some(node.path.as_str())
        || (o.opened.is_none()
            && o.lead_at
                .as_ref()
                .is_some_and(|(path, _)| *path == node.path));
    let (stem, ext) = match node.name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.len() <= 8 => {
            (stem.to_string(), format!(".{ext}"))
        }
        _ => (node.name.clone(), String::new()),
    };
    let fresh = o.change(node).is_some();
    let pin_path = node.path.clone();
    let pin = ui::ibtn(
        if pinned { &icons::PIN_OFF } else { &icons::PIN },
        if pinned { "Unpin" } else { "Pin to the top" },
    )
    .on_press(move |s: &mut State| toggle_pin(s, pin_path.clone()))
    .build(k)
    .key("pin");
    let foot = col()
        .w_full()
        .pl(10.)
        .pr(4.)
        .py(6.)
        .child(
            row()
                .w_full()
                .gap(6.)
                .items_center()
                .child(icon(glyph(node, false), 13.).color(p.text_faint))
                .child(
                    row()
                        .grow(1.)
                        .min_w(0.)
                        .items_center()
                        .child(
                            ui::line(stem, sm(), p.text)
                                .shrink()
                                .min_w(0.)
                                .help_when_truncated(node.name.clone()),
                        )
                        .child(row().child(ui::line(ext, sm(), p.text_muted))),
                )
                // The pin shows on a pinned card, and under the pointer.
                .child(if pinned {
                    pin
                } else {
                    pin.group_opacity(0., 1.)
                }),
        )
        .child(
            row()
                .w_full()
                .gap(6.)
                .items_center()
                .pr(6.)
                .child(if fresh { ui::dot(p.accent, 5.) } else { el() })
                .child(
                    ui::line(facts(o, node), xs(), p.text_faint)
                        .grow(1.)
                        .min_w(0.),
                ),
        );
    let (path, drag) = (node.path.clone(), node.path.clone());
    let mut card = col()
        .key(format!("output-card-{}", node.path))
        .role("button")
        .label(node.name.clone())
        .focusable(true)
        .focus_ring(2., 2., crate::design::kit(p).c.border_focus)
        .w(width)
        .radius(10.)
        .clip_rounded(10.)
        .border(1., if showing { p.border_strong } else { p.border })
        .hover(p.hover)
        .press(p.hover)
        .hover_motion(motion::HOVER, motion::HOVER)
        .hover_group()
        .press_scale(motion::PRESS_CARD)
        .cursor(rune::Cursor::Pointer)
        .transition(motion::fade());
    if let Some(window) = peek(s, o, node, width) {
        card = card.child(window).child(el().w_full().h(1.).fill(p.border));
    }
    card = card.child(foot);
    // On stage: a bar down its side, crisp in both themes.
    if showing {
        card = card.child(
            el().key("staged")
                .pin(Some(0.), Some(0.), None, Some(0.))
                .w(2.)
                .fill(p.accent),
        );
    }
    card
        // Out of the window as the file itself, once a copy is on disk.
        .drag_out(move |s: &State| {
            let local = local_copy(s, &drag)?;
            local.exists().then(|| rune::DragItem::new().file(local))
        })
        .on_press(move |s: &mut State| open(s, path.clone()))
}

/// Cards in columns, each column as wide as the next.
fn grid(s: &State, k: &Kit, o: &OutputsState, nodes: &[Node], width: f32, pinned: bool) -> El {
    let n = columns(width);
    let card_w = ((width - 2. * PAD - GAP * (n - 1) as f32) / n as f32).floor();
    // Columns fill in turn, so cards of uneven height pack close.
    let mut stacks: Vec<El> = (0..n).map(|_| col().w(card_w).gap(GAP)).collect();
    for (ix, node) in nodes.iter().enumerate() {
        let at = ix % n;
        stacks[at] =
            std::mem::replace(&mut stacks[at], el()).child(card(s, k, o, node, card_w, pinned));
    }
    let mut out = row().w_full().px(PAD).gap(GAP).items_start();
    for stack in stacks {
        out = out.child(stack);
    }
    out
}

/// When a turn began, for its heading: today's by how long ago, older
/// ones by their date.
pub(super) fn turn_time(at: i64) -> Option<String> {
    let at = Utc.timestamp_millis_opt(at).single()?;
    Some(if (Utc::now() - at).num_hours() < 24 {
        jobs::ago(at)
    } else {
        at.with_timezone(&Local).format("%-d %b").to_string()
    })
}

/// A turn's heading: its prompt's first line and when it was sent.
/// Pressing it takes the conversation to that message.
fn heading(s: &State, section: &Section) -> El {
    let p = &s.palette;
    let mut line = row()
        .key(format!("outputs-turn-{}", section.key))
        .w_full()
        .min_h(26.)
        .px(4.)
        .gap(6.)
        .items_center()
        .radius(crate::design::ROW_RADIUS)
        .child(
            ui::line(section.title.clone(), ui::xs_med(), p.text_muted)
                .shrink()
                .min_w(0.)
                .group_color(p.text),
        );
    if let Some(when) = section.at.and_then(turn_time) {
        line = line.child(row().child(ui::line(when, xs(), p.text_faint)));
    }
    line = line.child(ui::grow());
    if let Some(message) = section.message_id.clone() {
        line = line
            .role("button")
            .label(format!("Go to “{}”", section.title))
            .help("Show this message in the conversation")
            .hover(p.hover)
            .hover_motion(motion::HOVER, motion::HOVER)
            .hover_group()
            .cursor(rune::Cursor::Pointer)
            // Always there, so the heading reads as a way back to its
            // message, not as a caption.
            .child(
                icon(&icons::CORNER_LEFT_UP, 12.)
                    .color(p.text_faint)
                    .group_color(p.text),
            )
            .on_press(move |s: &mut State| super::show_message(s, message.clone()));
    }
    el().w_full().px(PAD - 4.).pt(10.).pb(2.).child(line)
}

/// A turn's working files: one line that unfolds into their rows.
fn working(s: &State, o: &OutputsState, section: &Section, width: f32) -> El {
    let p = &s.palette;
    let open = o.unfolded.contains(&section.key);
    let key = section.key.clone();
    let n = section.working.len();
    let mut out = col().w_full().child(
        el().w_full().px(PAD - 4.).child(
            row()
                .key(format!("outputs-working-{}", section.key))
                .role("button")
                .label("Working files")
                .expanded(open)
                .w_full()
                .min_h(26.)
                .px(4.)
                .gap(6.)
                .items_center()
                .radius(crate::design::ROW_RADIUS)
                .hover(p.hover)
                .hover_motion(motion::HOVER, motion::HOVER)
                .cursor(rune::Cursor::Pointer)
                .child(kit::chevron(
                    "chevron",
                    open,
                    Turn::Disclose,
                    10.,
                    p.text_faint,
                ))
                .child(ui::line(
                    if n == 1 {
                        "1 working file".to_string()
                    } else {
                        format!("{n} working files")
                    },
                    xs(),
                    p.text_faint,
                ))
                .on_press(move |s: &mut State| {
                    if let Some(x) = side_mut(s) {
                        let set = &mut x.outputs.unfolded;
                        if !set.remove(&key) {
                            set.insert(key.clone());
                        }
                    }
                }),
        ),
    );
    if open {
        let mut rows = col()
            .key(format!("outputs-working-{}-rows", section.key))
            .transition(motion::reveal())
            .w_full();
        for node in &section.working {
            rows = rows.child(entry(
                s,
                o,
                node,
                Shape {
                    depth: 0,
                    within: within(&node.path).as_deref(),
                    has_dirs: false,
                    width,
                    cursor: false,
                },
            ));
        }
        out = out.child(rows);
    }
    out
}

/// The shelf, under the filter.
pub(super) fn shelf(s: &State, k: &Kit, x: &SideState, width: f32) -> El {
    let p = &s.palette;
    let o = &x.outputs;
    let (prompts, pins) = story(s);
    let shelf: Shelf = o.shelf(&prompts, &pins);
    let mut out = col().w_full().pb(8.);
    if let Some(lens) = lens(s, o) {
        out = out.child(lens);
    }
    if !shelf.pinned.is_empty() {
        out = out
            .child(
                row()
                    .w_full()
                    .px(PAD)
                    .pt(10.)
                    .pb(6.)
                    .gap(5.)
                    .items_center()
                    .child(icon(&icons::PIN, 11.).color(p.text_faint))
                    .child(ui::line("Pinned", ui::xs_med(), p.text_muted)),
            )
            .child(grid(s, k, o, &shelf.pinned, width, true));
    }
    if shelf.sections.is_empty() && shelf.pinned.is_empty() {
        return out.child(ui::empty(
            s,
            match o.lens {
                Some(kind) => format!("No {} here.", kind.label().to_lowercase()),
                None => "Only folders so far.".to_string(),
            },
        ));
    }
    for section in &shelf.sections {
        out = out.child(heading(s, section));
        if !section.delivered.is_empty() {
            out = out.child(el().w_full().pt(4.).child(grid(
                s,
                k,
                o,
                &section.delivered,
                width,
                false,
            )));
        }
        if !section.working.is_empty() {
            out = out.child(working(s, o, section, width));
        }
    }
    ui::scroll("outputs-shelf", out)
}
