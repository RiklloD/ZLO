//! Nova's voice: one caption at the foot of the garden, the way a film
//! speaks. No panel, no composer, no counters. It is one of four things at
//! a time:
//!
//! - **at rest**, one sentence about the day, its nouns the way there;
//! - **asking**, a decision that waits on the person, with its answers;
//! - **listening**, the person's own words, large, as they type them;
//! - and over any of these, one passing line (what settled, what failed).
//!
//! Nova itself is the lantern in the middle of the garden: it leans towards
//! what it speaks about ([`attends`]) and light walks out from it while it
//! thinks ([`thinking`]). A press on it opens its conversation.

use rune::{Cursor, El, TextStyle, Transition, Tx, col, el, row, text};
use rune_kit::Kit;
use zlo_client::mission::{MapProfile, MapProjectState, MapTaskState};

use super::bar::{self, Address};
use super::model::NodeId;
use super::orrery::DISC;
use super::queue::{self, Signal};
use super::sky::Sign;
use super::{optics, sheet, stage};
use crate::state::State;

/// The caption's measure, and its foot above the page's edge.
const WIDTH: f32 = 600.;
const FOOT: f32 = 22.;
const SAID: f32 = 20.;

/// The planet Nova turns to: the one its question is about, else the one
/// under the pointer.
pub(super) fn attends(s: &State) -> Option<String> {
    let m = &s.mission;
    if let Some(NodeId::Profile(id)) = &m.hover {
        return Some(id.clone());
    }
    if m.focus.is_some() || queue::folded(s) {
        return None;
    }
    let all = queue::signals(s);
    all.get(queue::spot(s, &all))
        .map(|x| x.profile_id().to_string())
}

/// Whether Nova is at work on something the person asked it.
pub(super) fn thinking(s: &State) -> bool {
    s.mission
        .store
        .map
        .nova_thread_id
        .as_deref()
        .and_then(|id| crate::chat::chat_ref(s, id))
        .is_some_and(|c| c.running_run().is_some())
}

/// How much of the page's foot the caption keeps: the garden stands above it.
pub(super) fn room(s: &State) -> f32 {
    let h: f32 = if s.mission.bar.commanding() {
        158.
    } else if queue::folded(s) {
        30.
    } else if !queue::signals(s).is_empty() {
        172.
    } else if s.mission.focus.is_some() {
        58.
    } else {
        92.
    };
    // A low window gives the words less so the garden stays one.
    h.min(s.mission.size[1] * 0.36)
}

/// The lantern's own press: Nova's conversation.
pub(super) fn lantern(s: &State) -> Option<El> {
    let lamp = &s.mission.rig.lamp;
    Some(
        el().key("mc-nova")
            .pin(Some(0.), Some(0.), None, None)
            .size(DISC, DISC)
            .radius(DISC / 2.)
            .live_offset(&lamp.disc)
            .live_scale(&lamp.disc_k)
            .role("button")
            .cursor(Cursor::Pointer)
            .label("Nova: open the conversation")
            .click_slop(stage::SLOP)
            .on_drag(|s: &mut State, d: &mut rune::Drag, tx: &mut Tx| {
                stage::dragged(s, d, tx);
            })
            .on_press(sheet::open_nova),
    )
}

/// Nova's mark: the lantern's silhouette in seven ribs.
pub(super) fn mark(s: &State, d: f32) -> El {
    let p = &s.palette;
    let rib = d / 9.5;
    let ribs = [0.46f32, 0.78, 0.95, 1., 0.95, 0.78, 0.46];
    col()
        .size(d, d)
        .center()
        .gap(rib * 0.42)
        .inert()
        .a11y_hidden()
        .children(ribs.map(|w| {
            el().size(d * w * 0.92, rib * 0.94)
                .radius(rib / 2.)
                .fill(p.text)
        }))
}

/// A quiet action: words, and the key that does the same.
pub(super) fn action(s: &State, key: &str, label: String, hint: &str) -> El {
    let p = &s.palette;
    row()
        .key(key.to_string())
        .h(30.)
        .px(11.)
        .gap(7.)
        .center_y()
        .radius(optics::CONTROL_RADIUS)
        .hover_group()
        .hover_fill(p.hover)
        .press_scale(crate::design::motion::press())
        .role("button")
        .cursor(Cursor::Pointer)
        .label(label.clone())
        .child(
            text(label)
                .font(TextStyle::new(13., 500.))
                .color(p.text_muted)
                .group_color(p.text),
        )
        .children((!hint.is_empty()).then(|| {
            text(hint.to_string())
                .font(TextStyle::new(12., 400.))
                .color(p.text_faint)
        }))
}

pub(super) fn keycap(s: &State, glyph: &str) -> El {
    text(glyph.to_string())
        .font(TextStyle::new(12., 500.))
        .color(s.palette.text_muted)
}

/// The profiles, the focused one first: what Nova points at is nearest
/// where the person already is.
fn nearest_first(s: &State) -> Vec<&MapProfile> {
    let focus = s.mission.focus.as_deref();
    let mut profiles: Vec<_> = s.mission.store.map.profiles.iter().collect();
    profiles.sort_by_key(|p| Some(p.profile_id.as_str()) != focus);
    profiles
}

/// Every result nobody has read, the nearest first.
fn unread(s: &State) -> Vec<NodeId> {
    nearest_first(s)
        .into_iter()
        .flat_map(|profile| &profile.projects)
        .filter_map(|project| {
            if project.state == MapProjectState::CompleteUnread {
                return Some(NodeId::Project(project.project_id.clone()));
            }
            project
                .tasks
                .iter()
                .find(|t| t.state == MapTaskState::NewResult)
                .map(|t| NodeId::Task(t.thread_id.clone()))
        })
        .collect()
}

/// Open the next result nobody has read (`R`).
pub(super) fn read_next(s: &mut State, tx: &mut Tx) -> bool {
    let Some(id) = unread(s).into_iter().next() else {
        return false;
    };
    tx.animated();
    super::open_node(s, &id, tx);
    true
}

/// A piece of what Nova says: plain words, or a way there.
enum Word {
    Plain(String),
    Planet { id: String, name: String },
    Unread(String),
}

/// The day in one sentence.
fn sentence(s: &State) -> Vec<Word> {
    let m = &s.mission;
    let plain = |w: &str| Word::Plain(w.to_string());
    if m.store.map.profiles.is_empty() {
        return vec![plain("Make a profile, and give it something to do.")];
    }
    let busy: Vec<(String, String)> = m
        .sky
        .planets
        .iter()
        .filter(|p| p.tally.working > 0 && super::in_section(s, p.index))
        .filter_map(|p| {
            let profile = m.store.map.profiles.get(p.index)?;
            Some((p.profile_id.clone(), profile.display_name.clone()))
        })
        .collect();
    let news = unread(s).len();
    let mut out = Vec::new();
    let shown = if busy.len() > 3 { 2 } else { busy.len() };
    for (i, (id, name)) in busy.iter().take(shown).enumerate() {
        if i > 0 {
            let last = i + 1 == busy.len();
            out.push(plain(if last { " and " } else { ", " }));
        }
        out.push(Word::Planet {
            id: id.clone(),
            name: name.clone(),
        });
    }
    match busy.len() {
        0 => {}
        1 => out.push(plain(" is working.")),
        n if n > shown => out.push(Word::Plain(format!(" and {} more are working.", n - shown))),
        _ => out.push(plain(" are working.")),
    }
    let lead = if out.is_empty() { "" } else { " " };
    match news {
        0 if out.is_empty() => out.push(plain("All quiet.")),
        0 => out.push(plain(" Nothing needs you.")),
        n => {
            out.push(plain(lead));
            out.push(Word::Unread(if n == 1 {
                "One result".into()
            } else {
                format!("{n} results")
            }));
            out.push(plain(" to read."));
        }
    }
    out
}

fn said(s: &State, words: Vec<Word>, width: f32) -> El {
    let p = &s.palette;
    let font = || crate::design::display(SAID).lh(27.);
    let link = |key: String, words: String, label: String| {
        el().key(key)
            .role("button")
            .cursor(Cursor::Pointer)
            .label(label)
            .hover_group()
            .child(text(words).font(font()).color(p.text).group_color(p.text))
    };
    row()
        .key("mc-said")
        .w(width)
        .flex_wrap()
        .justify_center()
        .children(words.into_iter().map(|w| match w {
            Word::Plain(w) => text(w).font(font()).color(p.text_muted),
            Word::Planet { id, name } => {
                let label = format!("Go to {name}");
                link(format!("mc-said-{id}"), name, label).on_press(
                    move |s: &mut State, tx: &mut Tx| {
                        tx.animated();
                        super::focus_profile(s, &id);
                    },
                )
            }
            Word::Unread(w) => {
                link("mc-said-unread".into(), w, "Read the next result".into()).on_press(
                    |s: &mut State, tx: &mut Tx| {
                        read_next(s, tx);
                    },
                )
            }
        }))
}

fn write(s: &mut State, tx: &mut Tx) {
    tx.animated();
    bar::focus(s, "");
}

fn resting(s: &State, width: f32) -> El {
    let m = &s.mission;
    let mut offers = row().gap(2.).center();
    let news = !unread(s).is_empty();
    let ask = match bar::address(s) {
        Address::Nova => "Ask Nova".to_string(),
        Address::Profile { name, .. } => format!("Give {} a goal", name.trim_start_matches('@')),
        Address::Task { .. } => "Reply".to_string(),
    };
    offers = offers.child(action(s, "mc-nova-write", ask, "/").on_press(write));
    if news {
        offers = offers.child(action(s, "mc-nova-read", "Read next".into(), "R").on_press(
            |s: &mut State, tx: &mut Tx| {
                read_next(s, tx);
            },
        ));
    }
    if let Some(profile_id) = m.focus.clone()
        && !queue::folded(s)
    {
        let more = m.sky.planet(&profile_id).map_or(0, |p| p.more.len());
        if more > 0 {
            let id = profile_id.clone();
            offers = offers.child(
                action(s, "mc-nova-more", format!("{more} more projects"), "").on_press(
                    move |s: &mut State, tx: &mut Tx| {
                        tx.animated();
                        let id = NodeId::More(id.clone());
                        let open = &mut s.mission.drawer;
                        *open = (open.as_ref() != Some(&id)).then_some(id);
                    },
                ),
            );
        }
        let n = m.store.settleable(&profile_id).len();
        if n > 0 {
            let id = profile_id.clone();
            offers = offers.child(
                action(s, "mc-nova-settle", format!("Settle {n} read"), "")
                    .on_press(move |s: &mut State, tx: &mut Tx| super::settle_all_read(s, &id, tx)),
            );
        }
        offers = offers.child(
            action(s, "mc-nova-history", "History".into(), "L").on_press(
                move |s: &mut State, tx: &mut Tx| super::ledger::open(s, &profile_id, tx),
            ),
        );
    }
    let mut block = col()
        .key("mc-rest")
        .w(width)
        .items_center()
        .gap(8.)
        .transition(Transition::opacity());
    if m.focus.is_none() && !queue::folded(s) {
        block = block.child(said(s, sentence(s), width));
    }
    block.child(offers)
}

const WRITE_PT: f32 = 24.;

/// The person's words, as large as Nova's own.
fn listening(s: &State, width: f32) -> El {
    let p = &s.palette;
    let m = &s.mission;
    let to = bar::address(s);
    let hint = match &to {
        Address::Nova => "Ask for anything",
        Address::Profile { .. } => "What should it get done?",
        Address::Task { .. } => "Say what to change",
    };
    let hits = if m.bar.input.focused {
        bar::at_matches(s)
    } else {
        Vec::new()
    };
    let line = crate::workspace::ui::plain_area_line(WRITE_PT);
    let field = crate::workspace::ui::grow_box(
        crate::workspace::ui::plain_area(&m.bar.input, WRITE_PT, hint, p)
            .key("mc-bar-input")
            .align(rune::Align::Center)
            .label("Message")
            .on_edit(|s: &mut State| &mut s.mission.bar.input)
            .on_input_change(|s: &mut State, _: &mut Tx| bar::input_changed(s))
            .on_key(bar::on_input_key)
            .on_submit(bar::submit),
        line,
        1,
        3,
    );
    let small = |w: String, ink| text(w).font(TextStyle::new(13., 450.)).color(ink);
    let name = to.label().trim_start_matches('@').to_string();
    let foot = if hits.is_empty() {
        row()
            .center()
            .child(action(s, "mc-bar-submit", "Send".into(), "↵").on_press(bar::submit))
            .child(action(s, "mc-nova-dismiss", "Back".into(), "esc").on_press(
                |s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    bar::dismiss(s);
                },
            ))
    } else {
        row()
            .key("mc-bar-pick")
            .center()
            .children(hits.into_iter().enumerate().map(|(i, (id, name))| {
                action(
                    s,
                    &format!("mc-pick-{id}"),
                    name,
                    if i == 0 { "↵" } else { "" },
                )
                .on_press(move |s: &mut State| bar::pick(s, &id))
            }))
    };
    col()
        .key("mc-listening")
        .preserve_focus_on_press(true)
        .w(width)
        .items_center()
        .gap(6.)
        .transition(Transition::opacity())
        .role("group")
        .label(format!("Message {}", to.label()))
        .child(
            row()
                .key("mc-bar-to")
                .gap(5.)
                .child(small("To".into(), p.text_faint))
                .child(small(name, p.text_muted)),
        )
        .child(field)
        .child(foot)
}

/// What settled or failed a moment ago, and the way back.
fn toast(s: &State, toast: &super::Toast) -> El {
    let p = &s.palette;
    let mut line = row()
        .key("mc-toast")
        .gap(4.)
        .center()
        .transition(crate::design::motion::pop(6.))
        .child(
            text(toast.text.clone())
                .font(TextStyle::new(13., 450.))
                .color(p.text_muted)
                .max_w(WIDTH * 0.8)
                .truncate(),
        );
    if toast.undo {
        line = line.child(
            action(
                s,
                "mc-toast-undo",
                "Undo".into(),
                zlo_client::mac_or!("⌘Z", "Ctrl+Z"),
            )
            .on_press(|s: &mut State, tx: &mut Tx| {
                super::undo_settle(s, tx);
            }),
        );
    }
    line
}

/// The colour a planet's name wears in Nova's words.
fn from(s: &State, signal: &Signal) -> El {
    let p = &s.palette;
    let broken = matches!(signal, Signal::Decision(stack)
        if stack.first().is_some_and(|a| a.kind == zlo_client::mission::AttentionKind::Broken));
    let ink = super::words::sign_ink(p, if broken { Sign::Broken } else { Sign::Asks });
    let (name, place) = queue::place(s, signal);
    row()
        .key("mc-ask-from")
        .gap(6.)
        .center()
        .child(text(name).font(TextStyle::new(13., 550.)).color(ink))
        .child(
            text(place)
                .font(TextStyle::new(13., 400.))
                .color(p.text_muted)
                .max_w(320.)
                .truncate(),
        )
}

fn asking(s: &State, signals: &[Signal], at: usize, width: f32) -> Option<El> {
    let signal = signals.get(at)?;
    let mut head = row().h(24.).gap(2.).center().child(from(s, signal));
    if signals.len() > 1 {
        head = head.child(el().w(8.)).child(
            action(
                s,
                "mc-ask-next",
                format!("{} of {}", at + 1, signals.len()),
                "→",
            )
            .h(24.)
            .help("The next thing that waits on you")
            .on_press(|s: &mut State, tx: &mut Tx| {
                queue::step(s, true, tx);
            }),
        );
    }
    Some(
        col()
            .key(format!("mc-asking-{}", signal.id()))
            .w(width)
            .items_center()
            .gap(6.)
            .transition(Transition::opacity())
            .child(head)
            .child(queue::decision(s, signal, width)),
    )
}

pub fn view(s: &State, _k: &Kit) -> Vec<El> {
    let m = &s.mission;
    let [left, right] = stage::edges(s);
    let width = WIDTH.min(right - left - 48.).max(200.);
    let signals = queue::signals(s);
    let folded = queue::folded(s);
    let words = if m.bar.commanding() {
        Some(listening(s, width))
    } else if folded {
        None
    } else {
        asking(s, &signals, queue::spot(s, &signals), width).or_else(|| Some(resting(s, width)))
    };
    vec![
        col()
            .key("mc-caption")
            .pin(Some(left), None, Some(m.size[0] - right), Some(0.))
            .pb(FOOT)
            .items_center()
            .gap(6.)
            .children(m.toast.as_ref().map(|t| toast(s, t)))
            .children(words),
    ]
}
