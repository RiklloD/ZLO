//! What Nova says when nobody asked: one sentence about the day, its nouns
//! the way there, and at most three quiet things to do next.

use std::collections::HashSet;
use std::ops::Range;

use rune::{Align, El, Link, LinkPaint, Span, Transition, Tx, col, el, row, text};
use zlo_client::mission::{AttentionKind, MapProfile, MapProjectState, MapTask, MapTaskState};

use super::bar::{self, Address};
use super::model::NodeId;
use super::{nova, optics, phrase, queue, round, talk, words};
use crate::state::State;

/// An absence shorter than this is not one worth reporting on.
const ABSENCE_MS: i64 = 10 * 60_000;

/// What had already stopped or come in when the person left, so that what
/// happened since can be told apart.
#[derive(Default)]
pub struct Rest {
    left: Option<(i64, HashSet<String>)>,
    /// Back from an absence: what was known before it. The next look
    /// around the garden puts it away.
    pub(super) back: Option<HashSet<String>>,
    /// The pointer is on a word of the sentence: the planet that lights is
    /// the one it names, and the sentence stays.
    pub(super) read: bool,
}

impl Rest {
    /// Back from an absence with `known` already seen before it.
    pub fn after(known: impl IntoIterator<Item = String>) -> Self {
        Self {
            left: None,
            back: Some(known.into_iter().collect()),
            read: false,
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
            let known = stopped(s)
                .iter()
                .chain(&unread(s))
                .map(NodeId::key)
                .collect();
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

/// Everything that stopped on an error and waits for the person, the
/// nearest first. A helper's failure is its lead's to deal with.
fn stopped(s: &State) -> Vec<NodeId> {
    let (store, focus) = (&s.mission.store, s.mission.focus.as_deref());
    let mut items: Vec<_> = store
        .map
        .attention
        .iter()
        .filter(|a| a.kind == AttentionKind::Broken)
        .collect();
    items.sort_by_key(|a| Some(a.profile_id.as_str()) != focus);
    items
        .into_iter()
        .map(|a| match store.task(&a.thread_id) {
            Some(_) => NodeId::Task(a.thread_id.clone()),
            None => NodeId::Project(a.root_thread_id.clone()),
        })
        .collect()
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
    /// The list of what is going on, what broke in it.
    Everything,
    Talk,
    /// What runs by itself.
    Routines,
}

impl Way {
    fn key(&self) -> String {
        match self {
            Self::To(id) => format!("mc-said-{}", id.key()),
            Self::Next => "mc-said-unread".into(),
            Self::Everything => "mc-said-everything".into(),
            Self::Talk => "mc-said-talk".into(),
            Self::Routines => "mc-said-routines".into(),
        }
    }
}

/// A sentence being put together: its words, and which of them lead
/// somewhere.
#[derive(Default)]
struct Sentence {
    words: String,
    ways: Vec<(Range<usize>, Way)>,
    /// What broke, in the red its moon has.
    broke: Option<Range<usize>>,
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

    /// Without the space for a sentence that did not come.
    fn tidy(mut self) -> Self {
        self.words.truncate(self.words.trim_end().len());
        self
    }

    /// Whether what is said next begins a sentence.
    fn begins(&self) -> bool {
        self.words.is_empty() || self.words.ends_with(". ")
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
    /// No agent signed in, no provider: nothing can answer.
    Connect,
    /// Nothing can be done until the garden is known.
    Wait,
}

/// Whose something is, and what it is called.
fn named(s: &State, id: &NodeId) -> Option<(String, String, String)> {
    let store = &s.mission.store;
    let title = match id {
        NodeId::Project(id) => store.project(id)?.title.clone(),
        NodeId::Task(id) => store.task(id)?.title.clone(),
        _ => return None,
    };
    let at = talk::profile_of(s, id)?;
    Some((super::profile_name(s, &at)?, at, title))
}

/// A title past this many letters is not one to say in a sentence.
const SAYABLE: usize = 32;

/// Whether what `id` is called fits in a sentence.
fn sayable(s: &State, id: &NodeId) -> bool {
    named(s, id).is_none_or(|(_, _, title)| title.chars().count() <= SAYABLE)
}

/// "Thesis finished Chapter 3 draft": one result, named. "Thesis has a new
/// result" when its name is a sentence of its own.
fn finished(s: &State, into: Sentence, id: &NodeId) -> Sentence {
    match named(s, id) {
        Some((name, _, _)) if !sayable(s, id) => into
            .way(&name, Way::To(id.clone()))
            .plain(" has a new result"),
        Some((name, at, title)) => into
            .way(&name, Way::To(NodeId::Profile(at)))
            .plain(" finished ")
            .way(&title, Way::To(id.clone())),
        None => into.way("One result", Way::Next).plain(" came in"),
    }
}

/// "Thesis finished Chapter 3 draft.", or how many results there are.
fn news(s: &State, into: Sentence, ids: &[NodeId]) -> Sentence {
    // Two that are too long to name are told by where they are.
    if let [one, two] = ids
        && !(sayable(s, one) && sayable(s, two))
        && let (Some((a, at, _)), Some((b, other, _))) = (named(s, one), named(s, two))
        && at != other
    {
        let names = vec![(a, Way::To(one.clone())), (b, Way::To(two.clone()))];
        return into.list(names).plain(" have new results.");
    }
    match ids {
        [] => into,
        [one] => finished(s, into, one).plain("."),
        // Both by name, when they are all there is to say.
        [one, two] if !into.words.ends_with(". ") && sayable(s, one) && sayable(s, two) => {
            let into = finished(s, into, one).plain(", and ");
            finished(s, into, two).plain(".")
        }
        many => {
            let mut words = format!("{} results", phrase::count(many.len()));
            if into.begins() {
                words = phrase::capital(&words);
            }
            into.way(&words, Way::Next).plain(" are ready to read.")
        }
    }
}

/// "Reindex the vault stopped on an error.", or how many did, and where
/// when that is one place.
fn trouble(s: &State, into: Sentence, ids: &[NodeId]) -> Sentence {
    let from = into.words.len();
    let (mut out, place) = match ids {
        [] => return into,
        [one] => {
            let title = named(s, one).map_or_else(|| "One task".into(), |(_, _, title)| title);
            (into.way(&title, Way::To(one.clone())), None)
        }
        many => {
            let mut words = format!("{} tasks", phrase::count(many.len()));
            if into.begins() {
                words = phrase::capital(&words);
            }
            let at = talk::profile_of(s, &many[0]);
            let together = many.iter().all(|id| talk::profile_of(s, id) == at);
            (into.way(&words, Way::Everything), at.filter(|_| together))
        }
    };
    out.broke = Some(from..out.words.len());
    let out = out.plain(" stopped on an error");
    match place.and_then(|at| Some((super::profile_name(s, &at)?, at))) {
        Some((name, at)) => out
            .plain(" in ")
            .way(&name, Way::To(NodeId::Profile(at)))
            .plain("."),
        None => out.plain("."),
    }
}

/// "Thesis and Ops are working."
fn at_work(s: &State, into: Sentence) -> Sentence {
    let m = &s.mission;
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
    match busy.len() {
        0 => into,
        1 => into.list(busy).plain(" is working."),
        2 | 3 => into.list(busy).plain(" are working."),
        n => {
            let mut out = into;
            for (i, (words, way)) in busy.into_iter().take(2).enumerate() {
                out = out.plain(if i > 0 { ", " } else { "" }).way(&words, way);
            }
            out.plain(&format!(" and {} more are working.", phrase::count(n - 2)))
        }
    }
}

/// The planet under the pointer, in a line: what matters most there.
fn pointed(s: &State) -> Option<(String, Sentence)> {
    let m = &s.mission;
    let NodeId::Profile(at) = m.hover.as_ref().filter(|_| !m.rest.read)? else {
        return None;
    };
    let name = super::profile_name(s, at)?;
    let here = |ids: Vec<NodeId>| -> Vec<NodeId> {
        ids.into_iter()
            .filter(|id| talk::profile_of(s, id).as_ref() == Some(at))
            .collect()
    };
    let (broke, unread) = (here(stopped(s)), here(unread(s)));
    let say = Sentence::default();
    let line = if !broke.is_empty() {
        trouble(s, say, &broke)
    } else if let [one] = unread.as_slice() {
        finished(s, say, one).plain(".")
    } else if !unread.is_empty() {
        let n = phrase::capital(&phrase::count(unread.len()));
        say.plain(&format!("{n} results are ready to read in {name}."))
    } else {
        let profile = m.store.map.profiles.iter().find(|p| &p.profile_id == at)?;
        let projects = profile.projects.iter();
        let busy = projects.filter(|p| p.working_since.is_some() || p.tasks.iter().any(working));
        let busy: Vec<(&str, Option<String>)> = busy
            .map(|p| {
                (
                    p.title.as_str(),
                    words::live_verb(p).map(|v| words::doing(v)),
                )
            })
            .collect();
        say.plain(&match busy.as_slice() {
            [] if profile.projects.is_empty() && profile.settled_count == 0 => {
                format!("{name} has nothing to do yet.")
            }
            [] => match &profile.standing {
                Some(standing) => format!("{name}: {}", words::told(&standing.text).0),
                None => format!("Nothing is running in {name}."),
            },
            [(one, Some(doing))] => format!("{name} is working on {one}. {doing}."),
            [(one, None)] => format!("{name} is working on {one}."),
            [(one, _), rest @ ..] => {
                format!(
                    "{name} is working on {one} and {} more.",
                    phrase::count(rest.len())
                )
            }
        })
    };
    Some((at.clone(), line))
}

fn working(t: &MapTask) -> bool {
    t.state == MapTaskState::Working
}

/// "Zurich flats runs at 07:00.": what happens next by itself, or that
/// nothing is asked of the person.
fn coming(s: &State, into: Sentence) -> Sentence {
    // A day of the person's own, this week, comes before any routine.
    let ahead = super::ahead::all(s).into_iter().next();
    let near = |x: &super::ahead::Ahead| x.days < 7 && x.what.chars().count() <= SAYABLE;
    if let Some(date) = ahead.filter(near) {
        let to = Way::To(NodeId::Profile(date.profile_id.clone()));
        return into
            .way(&date.what, to)
            .plain(&format!(" is {}.", date.told()));
    }
    match super::desk::coming(s) {
        Some((name, when)) if name.chars().count() <= SAYABLE => into
            .way(&name, Way::Routines)
            .plain(&format!(" runs {when}.")),
        Some((_, when)) => into
            .way("The next routine", Way::Routines)
            .plain(&format!(" runs {when}.")),
        None => into.plain("Nothing needs you."),
    }
}

/// Nothing was ever asked of anybody here.
fn untouched(s: &State) -> bool {
    let mut profiles = s.mission.store.map.profiles.iter();
    profiles.all(|p| p.projects.is_empty() && p.parked_projects.is_empty() && p.settled_count == 0)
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
    if super::setup::here(s) {
        return (say().plain(super::setup::word(s)), Remedy::Wait);
    }
    if m.store.map.profiles.is_empty() {
        return (
            say().plain("No profiles yet. Make one and give it something to do."),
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
            // A model that hangs is waited for minutes: say how long it is.
            let now = m.now_ms();
            let long = m.talk.asked_at.filter(|at| now - at >= 60_000);
            let words = match long {
                Some(at) => format!(" has been thinking for {}.", words::span(at, now)),
                None => " is thinking it over.".to_string(),
            };
            return (say().way("Nova", Way::Talk).plain(&words), Remedy::None);
        }
        if let Some(answer) = talk::last_answer(s) {
            return (say().way(&answer, Way::Talk), Remedy::None);
        }
    }
    let (broke, unread) = (stopped(s), unread(s));
    if let Some(known) = &m.rest.back {
        let fresh = |ids: &[NodeId]| -> Vec<NodeId> {
            let new = ids.iter().filter(|id| !known.contains(&id.key()));
            new.cloned().collect()
        };
        let (broke, unread) = (fresh(&broke), fresh(&unread));
        if !broke.is_empty() || !unread.is_empty() {
            let lead = trouble(s, say().plain("While you were away, "), &broke);
            let lead = if broke.is_empty() {
                lead
            } else {
                lead.plain(" ")
            };
            return (news(s, lead, &unread).tidy(), Remedy::None);
        }
    }
    // What broke, else what runs; then what is there to read.
    let lead = if broke.is_empty() {
        at_work(s, say())
    } else {
        trouble(s, say(), &broke)
    };
    let quiet = lead.words.is_empty();
    let lead = if quiet { lead } else { lead.plain(" ") };
    let out = if !unread.is_empty() {
        news(s, lead, &unread)
    } else if !broke.is_empty() {
        at_work(s, lead)
    } else if quiet && crate::onboarding::mute(s) {
        let said = lead.plain("Your agents have nothing to think with yet.");
        return (said.tidy(), Remedy::Connect);
    } else if quiet && untouched(s) {
        lead.plain("All set. Ask Nova for the first thing.")
    } else if quiet {
        coming(s, lead.plain("All quiet. "))
    } else {
        lead.plain("Nothing needs you.")
    };
    (out.tidy(), Remedy::None)
}

fn follow(s: &mut State, way: &Way, tx: &mut Tx) {
    tx.animated();
    match way {
        Way::To(NodeId::Profile(id)) => super::focus_profile(s, id),
        Way::To(id) => super::open_node(s, id, tx),
        Way::Next => {
            round::next(s, tx);
        }
        Way::Everything => super::desk::show(s, super::desk::Place::Activity, tx),
        Way::Talk => talk::open(s, tx),
        Way::Routines => super::desk::show(s, super::desk::Place::Routines, tx),
    }
}

fn set(s: &State, said: Sentence, width: f32) -> El {
    let p = &s.palette;
    let font = optics::lead();
    let measure = phrase::balanced(&said.words, &font, width);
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
        let ink = if said.broke.as_ref() == Some(range) {
            optics::crimson(p)
        } else {
            p.text
        };
        spans.push(Span::new(range.start, range.end).color(ink));
        line = line.link(
            Link::new(range.clone(), way.key()).hover(LinkPaint::new().underline(ink.alpha(0.45))),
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
            s.mission.rest.read = key.is_some();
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
        Remedy::Connect => all.push(
            nova::action(s, "mc-nova-connect", "Connect an AI account".into(), "")
                .on_press(|s: &mut State| crate::workspace::show(s, crate::state::Page::Providers)),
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
    if m.focus.is_none() && m.talk.owed && nova::thinking(s) {
        all.push(nova::action(s, "mc-nova-stop", "Stop".into(), "").on_press(talk::stop));
    }
    let waiting = if m.focus.is_none() {
        round::waiting(s)
    } else {
        0
    };
    if waiting > 1 {
        // What came in is why the person looks: it goes first.
        all.insert(
            0,
            nova::action(s, "mc-nova-round", "Catch up".into(), "Space").on_press(
                |s: &mut State, tx: &mut Tx| {
                    round::next(s, tx);
                },
            ),
        );
    } else if !unread(s).is_empty() {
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
        let profiles = &m.store.map.profiles;
        let past = profiles.iter().find(|p| p.profile_id == profile_id);
        if past.is_some_and(|p| p.settled_count > 0) {
            let id = profile_id.clone();
            all.push(
                nova::action(s, "mc-nova-history", "History".into(), "L").on_press(
                    move |s: &mut State, tx: &mut Tx| super::ledger::open(s, Some(&id), tx),
                ),
            );
        }
        all.push(
            nova::action(s, "mc-nova-settings", "Settings".into(), "").on_press(
                move |s: &mut State| {
                    crate::workspace::show(s, crate::state::Page::Profiles);
                    crate::pages::profiles::edit(s, profile_id.clone());
                },
            ),
        );
        all.truncate(4);
    }
    if m.focus.is_none() {
        // With nothing new, what was done before is what there is to read.
        let past = m.store.map.profiles.iter().any(|p| p.settled_count > 0);
        if past && remedy == Remedy::None && waiting == 0 && unread(s).is_empty() {
            all.push(
                nova::action(s, "mc-nova-history", "History".into(), "L")
                    .on_press(|s: &mut State, tx: &mut Tx| super::ledger::open(s, None, tx)),
            );
        }
        all.truncate(3);
    }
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
    if let Some(stop) = said.words.find(". ")
        && phrase::lines(&said.words, &optics::lead(), width) > 1
    {
        // A space for a break: every way keeps its place.
        said.words.replace_range(stop + 1..stop + 2, "\n");
    }
    said
}

/// How tall the sentence stands, for the room the garden gives it.
pub(super) fn height(s: &State, width: f32) -> f32 {
    let font = optics::lead();
    let words = broken(sentence(s).0, width).words;
    phrase::lines(&words, &font, width) as f32 * font.line_height + could_come_height(s)
}

/// What is said of the profile the person stands before.
struct Intro {
    /// Where it stands, else what it is for.
    lead: Option<String>,
    under: String,
    /// What could come next: a press writes it on the line, to be sent.
    next: Vec<String>,
}

/// The profile the person stands before, in its own terms: where it stands
/// and what could come next, else what it is for, where it works and when it
/// last did.
fn introduction(s: &State) -> Option<Intro> {
    let at = s.mission.focus.as_deref()?;
    let mut profiles = s.mission.store.map.profiles.iter();
    let profile = profiles.find(|p| p.profile_id == at)?;
    let now = s.mission.now_ms();
    if let Some(standing) = &profile.standing {
        let most = if s.mission.size[1] < nova::LOW { 1 } else { 3 };
        let next = steps(s, profile);
        return Some(Intro {
            lead: Some(standing.text.clone()),
            under: {
                let written = words::while_ago(standing.written_at, now);
                let ahead = super::ahead::next_of(s, at);
                let ahead = ahead.map(|x| format!("{} is {}. ", x.what, x.told()));
                format!("{}Written {written}.", ahead.unwrap_or_default())
            },
            next: next.take(most).cloned().collect(),
        });
    }
    let about = profile.about.as_deref().map(str::trim);
    let about = about.filter(|line| !line.is_empty()).map(str::to_string);
    let mut under = Vec::new();
    if let Some(ahead) = super::ahead::next_of(s, at) {
        under.push(format!("{} is {}.", ahead.what, ahead.told()));
    }
    if let Some(folder) = profile.folder.as_deref().and_then(workplace) {
        under.push(match &profile.git_branch {
            Some(branch) => format!("Works in {folder}, on {branch}."),
            None => format!("Works in {folder}."),
        });
    }
    let busy = s
        .mission
        .sky
        .planet(at)
        .is_some_and(|p| p.tally.working > 0);
    if !busy {
        match profile.last_activity_at {
            Some(last) => under.push(format!("Last at work {}.", words::since_day(last, now))),
            // A computer that does not answer may know better.
            None if away(s) => {}
            None => under.push("Nothing was asked of it yet.".to_string()),
        }
    }
    let under = under.join(" ");
    (about.is_some() || !under.is_empty()).then_some(Intro {
        lead: about,
        under,
        next: Vec::new(),
    })
}

/// Whether a linked computer does not answer now.
fn away(s: &State) -> bool {
    if crate::remote::silence::state(s).is_some() {
        return true;
    }
    let mut linked = crate::remote::peers::list(s).into_iter();
    linked.any(|p| p.conn != crate::remote::peers::PeerConn::Ready)
}

/// A profile's folder as a person says it, unless it is only the one every
/// profile without a folder gets.
fn workplace(folder: &str) -> Option<String> {
    /// A longer path is said by its last folder.
    const PATH_MAX: usize = 40;
    let path = std::path::Path::new(folder);
    if path.parent().is_some_and(|p| p.ends_with("profiles")) {
        return None;
    }
    let short = crate::chat::side::short_path(path);
    if short.chars().count() <= PATH_MAX {
        return Some(short);
    }
    let last = path.file_name()?.to_string_lossy();
    Some(format!("the folder {last}"))
}

/// How tall [`introduce`]'s lines stand.
pub(super) fn introduction_height(s: &State, width: f32) -> f32 {
    let Some(intro) = introduction(s) else {
        return 0.;
    };
    let font = optics::lead();
    let lead = intro.lead.map_or(0., |line| {
        phrase::lines(&line, &font, width) as f32 * font.line_height + INTRO_GAP
    });
    let next = match intro.next.len() {
        0 => 0.,
        n => INTRO_GAP + n as f32 * STEP_H,
    };
    lead + optics::line().line_height + next
}

/// Between where a profile stands and what is under it.
const INTRO_GAP: f32 = 5.;
const STEP_H: f32 = 28.;

fn introduce(s: &State, width: f32) -> Option<El> {
    let p = &s.palette;
    let intro = introduction(s)?;
    let font = optics::lead();
    let steps = (!intro.next.is_empty()).then(|| {
        // One under the other from the same edge.
        col()
            .items_start()
            .max_w(width)
            .ml(NOT_THIS)
            .children(intro.next.into_iter().map(|step| next_step(s, None, step)))
    });
    Some(
        col()
            .key("mc-intro")
            .items_center()
            .gap(INTRO_GAP)
            .max_w(width)
            .children(intro.lead.map(|line| {
                let measure = phrase::balanced(&line, &font, width);
                text(line)
                    .key("mc-intro-about")
                    .font(font)
                    .color(p.text)
                    .max_w(measure)
                    .align(Align::Center)
                    .wrap()
            }))
            .child(
                text(intro.under)
                    .key("mc-intro-under")
                    .font(optics::line())
                    .color(p.text_muted)
                    .max_w(width)
                    .truncate(),
            )
            .children(steps)
            .transition(Transition::opacity()),
    )
}

/// One thing that could come next, in the profile the person stands before or
/// in `of`. A press writes it on the line, addressed there: `Enter` gives it,
/// and the person may say it better first. Turned down, it does not return.
fn next_step(s: &State, of: Option<(String, String)>, step: String) -> El {
    let p = &s.palette;
    let at = of
        .as_ref()
        .map(|(id, _)| id.clone())
        .or_else(|| s.mission.focus.clone())
        .unwrap_or_default();
    let (words, to) = (step.clone(), of.as_ref().map(|(id, _)| id.clone()));
    let gone = declined(&at, &step);
    let spoken = match &of {
        Some((_, name)) => format!("Give {name} this: {step}"),
        None => format!("Give it this: {step}"),
    };
    let sign = match &of {
        Some((id, _)) => super::pane::ball(s, id, 12.),
        None => rune::icon(&crate::icons::PLUS, 13.)
            .color(p.text_faint)
            .group_color(p.text),
    };
    row()
        .key(format!("mc-next-{at}-{step}"))
        .h(STEP_H)
        .pl(10.)
        .pr(4.)
        .gap(8.)
        .center_y()
        .radius(optics::CONTROL_RADIUS)
        .hover_group()
        .hover_fill(optics::wash(p))
        .press_scale(crate::design::motion::press())
        .role("button")
        .cursor(rune::Cursor::Pointer)
        .label(spoken)
        .child(sign)
        .children(of.map(|(_, name)| {
            el().max_w(180.)
                .child(text(name).font(optics::word()).color(p.text).truncate())
        }))
        .child(
            el().shrink().min_w(0.).child(
                text(step)
                    .font(optics::line())
                    .color(p.text_muted)
                    .group_color(p.text)
                    .truncate(),
            ),
        )
        .child(
            super::pane::sign_button(
                s,
                &format!("mc-next-not-{at}-{words}"),
                &crate::icons::CLOSE,
                "Not this",
            )
            .group_opacity(0., 1.)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.animated();
                let gone = gone.clone();
                super::desk::keep(s, move |prefs| {
                    prefs.mission_declined.push(gone);
                    let over = prefs.mission_declined.len().saturating_sub(DECLINED_KEPT);
                    prefs.mission_declined.drain(..over);
                });
            }),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            tx.animated();
            if let Some(id) = &to {
                bar::pick(s, id);
            }
            let line = &mut s.mission.bar.input;
            if line.text.trim().is_empty() {
                line.replace_text(&words);
                bar::focus(s, "");
            } else {
                // What is being written stays, with this after it.
                bar::focus(s, &format!("\n{words}"));
            }
        })
}

/// Steps turned down that are remembered.
const DECLINED_KEPT: usize = 200;

fn declined(profile_id: &str, step: &str) -> String {
    format!("{profile_id}: {step}")
}

/// What could come next in `profile`, without what is there already and what
/// the person turned down.
fn steps<'a>(s: &'a State, profile: &'a MapProfile) -> impl Iterator<Item = &'a String> {
    let known = |step: &str| {
        let mut all = profile.projects.iter();
        all.any(|p| p.title.eq_ignore_ascii_case(step))
            || s.prefs
                .mission_declined
                .contains(&declined(&profile.profile_id, step))
    };
    let next = profile.standing.iter().flat_map(|standing| &standing.next);
    next.filter(move |step| !known(step))
}

/// A note older than this says little about today.
const FRESH_MS: i64 = 14 * 24 * 3_600_000;

/// With nothing new and nobody asking: one thing that could come next in
/// each of a few profiles where nothing goes on, the latest used first.
fn could_come(s: &State) -> Vec<(String, String, String)> {
    let m = &s.mission;
    let quiet = m.focus.is_none()
        && m.loaded
        && !m.talk.owed
        && m.size[1] >= nova::LOW
        && m.live.trouble().is_none()
        && round::waiting(s) == 0
        && unread(s).is_empty();
    if !quiet {
        return Vec::new();
    }
    let now = m.now_ms();
    let idle = m.sky.planets.iter().filter(|p| p.tally.working == 0);
    let mut idle: Vec<&MapProfile> = idle
        .filter(|p| super::in_section(s, p.index))
        .filter_map(|p| m.store.map.profiles.get(p.index))
        .filter(|p| {
            let written = p.standing.as_ref().map(|x| x.written_at);
            written.is_some_and(|at| now - at < FRESH_MS)
        })
        .collect();
    idle.sort_by_key(|p| std::cmp::Reverse(p.last_activity_at));
    let first = |p: &MapProfile| {
        let step = steps(s, p).next()?.clone();
        Some((p.profile_id.clone(), p.display_name.clone(), step))
    };
    idle.into_iter().filter_map(first).take(3).collect()
}

/// What the hidden "Not this" at the end of each step takes: the words stand
/// in the middle without it.
const NOT_THIS: f32 = 24.;

/// Between the sentence and what could come next.
const OVER_STEPS: f32 = 8.;

fn could_come_height(s: &State) -> f32 {
    match could_come(s).len() {
        0 => 0.,
        n => OVER_STEPS + n as f32 * STEP_H,
    }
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
    let words = match (passing, pointed(s)) {
        (Some(passing), _) => Some(passing),
        _ if !overview => introduce(s, width).map(|e| nova::settling(e, 0)),
        // One line in the sentence's place, whose room does not change: the
        // garden never moves under the pointer.
        (None, Some((at, line))) if remedy == Remedy::None => Some(
            text(line.words)
                .key(format!("mc-said-of-{at}"))
                .font(optics::lead())
                .color(s.palette.text_muted)
                .max_w(width)
                .truncate()
                .transition(Transition::opacity()),
        ),
        _ => Some(nova::settling(set(s, broken(said, width), width), 0)),
    };
    let next = if overview { could_come(s) } else { Vec::new() };
    let next = (!next.is_empty()).then(|| {
        let each = next.into_iter();
        let rows = each.map(|(id, name, step)| next_step(s, Some((id, name)), step));
        let list = col().key("mc-could-come").items_start().max_w(width);
        let list = list.ml(NOT_THIS);
        nova::settling(list.mt(OVER_STEPS).children(rows), 1)
    });
    words
        .into_iter()
        .chain(next)
        .chain([nova::settling(offers(s, remedy).mt(8.), 2)])
        .collect()
}

/// The sentence as plain words (tests).
#[cfg(test)]
pub(super) fn words(s: &State) -> String {
    pointed(s).map_or_else(|| sentence(s).0.words, |(_, line)| line.words)
}
