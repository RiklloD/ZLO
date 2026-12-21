//! What Nova says when nobody asked: one sentence about the day, its nouns
//! the way there, and at most three quiet things to do next.

use std::collections::HashSet;

use rune::{Align, El, Link, LinkPaint, Span, Transition, Tx, row, text};
use zlo_client::mission::{MapProfile, MapProjectState, MapTaskState};

use super::bar::{self, Address};
use super::model::NodeId;
use super::{nova, phrase, queue, talk};
use crate::state::State;

/// The sentence's size and its line.
const SAID: f32 = 21.;
const LINE: f32 = 29.;
/// An absence shorter than this is not one worth reporting on.
const ABSENCE_MS: i64 = 10 * 60_000;

/// What was already waiting to be read when the person left, so that what
/// came since can be told apart.
#[derive(Default)]
pub struct Rest {
    left: Option<(i64, HashSet<String>)>,
    /// Back from an absence: what was known before it. The next look
    /// around the garden puts it away.
    pub(super) back: Option<HashSet<String>>,
}

impl Rest {
    /// Back from an absence with `known` already seen before it.
    pub fn after(known: impl IntoIterator<Item = String>) -> Self {
        Self {
            left: None,
            back: Some(known.into_iter().collect()),
        }
    }
}

/// Notice the person leaving and coming back. Called before every frame.
pub(super) fn watch(s: &mut State) -> bool {
    let here = crate::workspace::window_active(s);
    if here == s.mission.rest.left.is_none() {
        return false;
    }
    let now = s.mission.now_ms();
    match s.mission.rest.left.take() {
        None => {
            let known = unread(s).iter().map(NodeId::key).collect();
            s.mission.rest.left = Some((now, known));
            false
        }
        Some((since, known)) if now - since >= ABSENCE_MS => {
            s.mission.rest.back = Some(known);
            true
        }
        Some(_) => false,
    }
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

/// Where a press on a word of the sentence goes.
#[derive(Clone, Debug, PartialEq)]
enum Way {
    To(NodeId),
    Next,
    Talk,
}

impl Way {
    fn key(&self) -> String {
        match self {
            Self::To(id) => format!("mc-said-{}", id.key()),
            Self::Next => "mc-said-unread".into(),
            Self::Talk => "mc-said-talk".into(),
        }
    }
}

/// A sentence being put together: its words, and which of them lead
/// somewhere.
#[derive(Default)]
struct Sentence {
    words: String,
    ways: Vec<(std::ops::Range<usize>, Way)>,
}

impl Sentence {
    fn plain(mut self, words: &str) -> Self {
        self.words.push_str(words);
        self
    }

    fn way(mut self, words: &str, way: Way) -> Self {
        let from = self.words.len();
        self.words.push_str(words);
        self.ways.push((from..self.words.len(), way));
        self
    }

    /// `items` as "a", "a and b", "a, b and c".
    fn list(mut self, items: Vec<(String, Way)>) -> Self {
        let n = items.len();
        for (i, (words, way)) in items.into_iter().enumerate() {
            if i > 0 {
                self = self.plain(if i + 1 == n { " and " } else { ", " });
            }
            self = self.way(&words, way);
        }
        self
    }
}

/// What to do about the sentence, when it is not the usual.
#[derive(Clone, Copy, PartialEq)]
enum Remedy {
    None,
    Reread,
    NewProfile,
    /// Nothing can be done until the garden is known.
    Wait,
}

/// "Thesis finished Chapter 3 draft": one result, named.
fn finished(s: &State, into: Sentence, id: &NodeId) -> Sentence {
    let store = &s.mission.store;
    let title = match id {
        NodeId::Project(id) => store.project(id).map(|p| p.title.clone()),
        NodeId::Task(id) => store.task(id).map(|t| t.title.clone()),
        _ => None,
    };
    let who = talk::profile_of(s, id).and_then(|at| {
        let profile = store.map.profiles.iter().find(|p| p.profile_id == at)?;
        Some((profile.display_name.clone(), at))
    });
    match (who, title) {
        (Some((name, at)), Some(title)) => into
            .way(&name, Way::To(NodeId::Profile(at)))
            .plain(" finished ")
            .way(&title, Way::To(id.clone())),
        _ => into.way("One result", Way::Next).plain(" came in"),
    }
}

/// "Thesis finished Chapter 3 draft.", or how many results there are.
fn news(s: &State, into: Sentence, ids: &[NodeId]) -> Sentence {
    match ids {
        [] => into,
        [one] => finished(s, into, one).plain("."),
        [one, two] => {
            let into = finished(s, into, one).plain(", and ");
            finished(s, into, two).plain(".")
        }
        many => {
            let n = phrase::count(many.len());
            let mut words = format!("{n} results");
            if into.words.is_empty() || into.words.ends_with(". ") {
                words = phrase::capital(&words);
            }
            into.way(&words, Way::Next).plain(" are ready to read.")
        }
    }
}

/// The day in one sentence (two short ones when both matter).
fn sentence(s: &State) -> (Sentence, Remedy) {
    let m = &s.mission;
    let say = Sentence::default;
    if let Some(why) = m.live.trouble() {
        let lead = if m.store.map.profiles.is_empty() {
            "The garden is out of reach. "
        } else {
            "This is how things stood a moment ago. "
        };
        return (say().plain(lead).plain(why), Remedy::Reread);
    }
    if !m.loaded {
        return (say().plain("One moment."), Remedy::Wait);
    }
    if m.store.map.profiles.is_empty() {
        return (
            say().plain("Nothing grows here yet. Make a profile and give it something to do."),
            Remedy::NewProfile,
        );
    }
    // What the person last said to Nova comes before what it could tell.
    if m.talk.failed.is_some() && m.talk.waiting.is_some() {
        let s = say()
            .way("Your last words", Way::Talk)
            .plain(" didn't reach Nova.");
        return (s, Remedy::None);
    }
    if m.talk.owed {
        if nova::thinking(s) {
            let s = say().way("Nova", Way::Talk).plain(" is thinking it over.");
            return (s, Remedy::None);
        }
        if let Some(answer) = talk::last_answer(s) {
            return (say().way(&answer, Way::Talk), Remedy::None);
        }
    }
    let unread = unread(s);
    if let Some(known) = &m.rest.back {
        let fresh: Vec<NodeId> = unread
            .iter()
            .filter(|id| !known.contains(&id.key()))
            .cloned()
            .collect();
        if !fresh.is_empty() {
            let lead = say().plain("While you were away, ");
            return (news(s, lead, &fresh), Remedy::None);
        }
    }
    let busy: Vec<(String, Way)> = m
        .sky
        .planets
        .iter()
        .filter(|p| p.tally.working > 0 && super::in_section(s, p.index))
        .filter_map(|p| {
            let profile = m.store.map.profiles.get(p.index)?;
            Some((
                profile.display_name.clone(),
                Way::To(NodeId::Profile(p.profile_id.clone())),
            ))
        })
        .collect();
    let mut out = say();
    match busy.len() {
        0 => {}
        1 => out = out.list(busy).plain(" is working."),
        2 | 3 => out = out.list(busy).plain(" are working."),
        n => {
            let first = busy.into_iter().take(2).collect::<Vec<_>>();
            for (i, (words, way)) in first.into_iter().enumerate() {
                out = out.plain(if i > 0 { ", " } else { "" }).way(&words, way);
            }
            out = out.plain(&format!(" and {} more are working.", phrase::count(n - 2)));
        }
    }
    let quiet = out.words.is_empty();
    if !unread.is_empty() {
        let lead = if quiet { out } else { out.plain(" ") };
        return (news(s, lead, &unread), Remedy::None);
    }
    let out = if quiet {
        out.plain("All quiet. Nothing needs you.")
    } else {
        out.plain(" Nothing needs you.")
    };
    (out, Remedy::None)
}

fn follow(s: &mut State, way: &Way, tx: &mut Tx) {
    tx.animated();
    match way {
        Way::To(NodeId::Profile(id)) => super::focus_profile(s, id),
        Way::To(id) => super::open_node(s, id, tx),
        Way::Next => {
            read_next(s, tx);
        }
        Way::Talk => talk::open(s, tx),
    }
}

fn set(s: &State, said: Sentence, width: f32) -> El {
    let p = &s.palette;
    let font = crate::design::display(SAID).lh(LINE);
    let measure = phrase::balanced(&said.words, SAID, font.tracking, width);
    let mut line = text(said.words)
        .key("mc-said")
        .font(font)
        .color(p.text_muted)
        .max_w(measure)
        .align(Align::Center)
        .wrap()
        .link_menu(false);
    let mut spans = Vec::new();
    for (range, way) in &said.ways {
        spans.push(Span::new(range.start, range.end).color(p.text));
        line = line.link(
            Link::new(range.clone(), way.key())
                .hover(LinkPaint::new().underline(p.text.alpha(0.45))),
        );
    }
    let ways: Vec<Way> = said.ways.into_iter().map(|(_, way)| way).collect();
    let lit = ways.clone();
    line.spans(spans)
        .on_link(move |s: &mut State, key, tx: &mut Tx| {
            if let Some(way) = ways.iter().find(|w| w.key() == key) {
                follow(s, way, tx);
            }
        })
        .on_link_hover(move |s: &mut State, key, _, tx: &mut Tx| {
            s.mission.hover = key.and_then(|key| {
                lit.iter().find_map(|w| match w {
                    Way::To(id) if w.key() == key => Some(id.clone()),
                    _ => None,
                })
            });
            tx.wake_after(std::time::Duration::ZERO);
        })
}

/// The quiet things to do next, the likeliest first. Never more than three.
fn offers(s: &State, remedy: Remedy) -> El {
    let m = &s.mission;
    let mut all: Vec<El> = Vec::new();
    match remedy {
        Remedy::Wait => {}
        Remedy::Reread => all.push(
            nova::action(s, "mc-nova-reread", "Try again".into(), "").on_press(
                |s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    super::live::refetch(s, tx);
                },
            ),
        ),
        Remedy::NewProfile => all.push(
            nova::action(s, "mc-nova-profile", "Make a profile".into(), "").on_press(
                |s: &mut State| {
                    crate::workspace::show(s, crate::state::Page::Profiles);
                    crate::pages::profiles::new_profile(s);
                },
            ),
        ),
        Remedy::None => {}
    }
    if remedy == Remedy::None || remedy == Remedy::Reread {
        let (words, to_nova) = match bar::address(s) {
            Address::Profile { name, .. } => (format!("Give {name} a goal"), false),
            Address::Task { .. } => ("Reply".to_string(), false),
            _ => ("Ask Nova".to_string(), true),
        };
        all.push(nova::action(s, "mc-nova-write", words, "/").on_press(
            move |s: &mut State, tx: &mut Tx| {
                if to_nova {
                    talk::open(s, tx);
                } else {
                    tx.animated();
                    bar::focus(s, "");
                }
            },
        ));
    }
    if !unread(s).is_empty() {
        all.push(
            nova::action(s, "mc-nova-read", "Read next".into(), "R").on_press(
                |s: &mut State, tx: &mut Tx| {
                    read_next(s, tx);
                },
            ),
        );
    }
    if let Some(profile_id) = m.focus.clone()
        && !queue::folded(s)
    {
        let more = m.sky.planet(&profile_id).map_or(0, |p| p.more.len());
        if more > 0 {
            let id = profile_id.clone();
            all.push(
                nova::action(s, "mc-nova-more", format!("{more} more projects"), "").on_press(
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
            all.push(
                nova::action(s, "mc-nova-settle", format!("Settle {n} read"), "")
                    .on_press(move |s: &mut State, tx: &mut Tx| super::settle_all_read(s, &id, tx)),
            );
        }
        all.push(
            nova::action(s, "mc-nova-history", "History".into(), "L").on_press(
                move |s: &mut State, tx: &mut Tx| super::ledger::open(s, &profile_id, tx),
            ),
        );
    }
    all.truncate(3);
    row()
        .key("mc-rest-offers")
        .gap(2.)
        .center()
        .transition(Transition::opacity())
        .children(all)
}

/// `said` with its second sentence on a line of its own, when the two do
/// not fit on one.
fn broken(mut said: Sentence, width: f32) -> Sentence {
    let tracking = crate::design::display(SAID).tracking;
    if let Some(stop) = said.words.find(". ")
        && phrase::lines(&said.words, SAID, tracking, width) > 1
    {
        // A space for a break: every way keeps its place.
        said.words.replace_range(stop + 1..stop + 2, "\n");
    }
    said
}

/// How tall the sentence stands, for the room the garden gives it.
pub(super) fn height(s: &State, width: f32) -> f32 {
    let font = crate::design::display(SAID);
    let words = broken(sentence(s).0, width).words;
    phrase::lines(&words, SAID, font.tracking, width) as f32 * LINE
}

/// The resting caption, top line first. `passing` is a line that takes the
/// sentence's place for a moment.
pub(super) fn view(s: &State, width: f32, passing: Option<El>) -> Vec<El> {
    let overview = s.mission.focus.is_none() && !queue::folded(s);
    let (said, remedy) = if overview {
        sentence(s)
    } else {
        (Sentence::default(), Remedy::None)
    };
    let words = match passing {
        Some(passing) => Some(passing),
        None => overview.then(|| nova::settling(set(s, broken(said, width), width), 0)),
    };
    words
        .into_iter()
        .chain([nova::settling(offers(s, remedy).mt(8.), 1)])
        .collect()
}

/// The sentence as plain words (tests).
#[cfg(test)]
pub(super) fn words(s: &State) -> String {
    sentence(s).0.words
}
