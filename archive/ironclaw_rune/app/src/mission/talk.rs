//! Talking with Nova. The lower half of the page becomes a place to read:
//! one column on the bare floor, the newest words at its foot, over the
//! writing line that never moves (`listen.rs`). The garden stays above it
//! and shows what is said: a profile, project or task an answer names is a
//! way there, and Nova turns to the one being read.
//!
//! The words are Nova's own thread, hosted as the page's chat like any other
//! thread's: nothing is stored or sent here in a way of its own.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use rune::{El, GrowthSpec, ScrollSpec, TextStyle, Tx, col, el, memo, row, text};
use rune_kit::{Kit, Markdown, TextLink};
use zlo_client::mission::{MissionHintEvent, MissionHintKind};
use zlo_client::transcript::Row;
use zlo_client::wire::{MessageKind, TimelineMessage};

use super::live::{self, Request};
use super::model::NodeId;
use super::{bar, nova, optics, phrase, sheet};
use crate::chat::{ChatState, Item, flow};
use crate::state::State;

/// What a name in an answer links to, as its address.
const SCHEME: &str = "garden:";
/// A name shorter than this is a word like any other.
const NAME_MIN: usize = 3;
/// How far the words fade out at the column's top.
const TOP_FADE: f32 = 56.;

/// One of the page's settings at the size the person reads chats in.
fn set_in(s: &State, font: TextStyle) -> TextStyle {
    flow::type_at(s, font.size, font.line_height, font.weight)
}

/// The last remark the camera left the conversation for, kept as a caption.
#[derive(Clone, Debug, PartialEq)]
pub struct Fold {
    /// The planet it is about: it shows while the camera is there. Over the
    /// whole garden, beside the page it opened.
    pub at: Option<String>,
    /// Empty while Nova is still saying it: then its newest words.
    pub words: String,
    /// The answer goes on after them.
    pub more: bool,
}

#[derive(Default)]
pub struct Talk {
    pub open: bool,
    /// Words on their way to Nova before its chat shows them.
    pub waiting: Option<String>,
    /// The connection Nova's thread is being asked for on.
    finding: Option<u64>,
    /// Why the last words did not reach Nova.
    pub failed: Option<String>,
    pub fold: Option<Fold>,
    /// The person closed the conversation before the answer came.
    pub owed: bool,
    /// When the person last said something to Nova.
    pub asked_at: Option<i64>,
    /// How tall the last words said and each line after them are, until they
    /// fill the view: [`filled`].
    turn: HashMap<usize, f32>,
    /// They have: the view stays with the question from there on.
    held: bool,
    /// The view is at the conversation's end.
    ended: bool,
    /// The name Nova last said, worked out once per piece of answer.
    reading: RefCell<Option<(u64, Option<NodeId>)>>,
}

/// Whether the conversation is what the page's lower half shows.
pub fn showing(s: &State) -> bool {
    let m = &s.mission;
    m.talk.open && m.focus.is_none() && m.sheet.is_none() && m.ledger.is_none()
}

/// Nova's thread, while the page hosts it.
pub(super) fn chat(s: &State) -> Option<&ChatState> {
    let id = s.mission.store.map.nova_thread_id.as_deref()?;
    crate::chat::chat_ref(s, id)
}

/// Whether there is anything to read back: words said, on their way, or
/// still being fetched.
pub(super) fn has_words(s: &State) -> bool {
    let t = &s.mission.talk;
    t.waiting.is_some()
        || t.failed.is_some()
        || chat(s).is_some_and(|c| !c.items.is_empty() || c.error.is_some())
}

/// Open the conversation (the lantern, `/`, "Ask Nova", mod+N). The camera
/// comes back out, for Nova speaks about the whole garden.
pub fn open(s: &mut State, tx: &mut Tx) {
    tx.animated();
    bar::put_answer_away(s);
    super::overview(s);
    let t = &mut s.mission.talk;
    t.open = true;
    t.owed = false;
    s.mission.bar.picked = None;
    bar::focus(s, "");
    match s.mission.store.map.nova_thread_id.clone() {
        Some(id) => host(s, &id),
        None => find(s),
    }
    // A long answer is read from the question down, not from its end.
    let asked = lines(s).iter().rev().find_map(|line| match line {
        Line::Said { .. } => Some(line.key()),
        _ => None,
    });
    if let Some(key) = asked {
        tx.scroll_key_to(key, TOP_FADE);
    }
}

/// Ask for Nova's thread, once at a time: asked for twice at once it could
/// be made twice.
fn find(s: &mut State) {
    let on = s.remote.tag.generation.0;
    if s.mission.talk.finding.replace(on) != Some(on) {
        live::send(s, Request::NovaThread);
    }
}

/// The titlebar's word for it: there and back.
pub fn toggle(s: &mut State, tx: &mut Tx) {
    if showing(s) {
        tx.animated();
        bar::dismiss(s);
    } else {
        open(s, tx);
    }
}

/// Close it. Nova goes on with whatever it was asked.
pub fn close(s: &mut State) -> bool {
    let was = showing(s);
    let owed = was && nova::thinking(s);
    let t = &mut s.mission.talk;
    t.open = false;
    t.owed |= owed;
    was
}

/// Make Nova's thread the page's chat, leaving the keys in the writing line.
fn host(s: &mut State, thread_id: &str) {
    let writing = s.mission.bar.input.focused;
    sheet::host(s, thread_id);
    s.mission.bar.input.focused = writing;
}

/// Nova's thread is known (or was just made): show it, and pass on any
/// words that were waiting for it.
pub(super) fn arrived(s: &mut State, thread_id: String, tx: &mut Tx) {
    s.mission.store.map.nova_thread_id = Some(thread_id.clone());
    s.mission.talk.finding = None;
    if !showing(s) && s.mission.talk.waiting.is_none() {
        return;
    }
    tx.animated();
    // A task the person opened meanwhile keeps the page's chat, and the
    // words go without one.
    if s.mission.sheet.is_none() {
        host(s, &thread_id);
        deliver(s, tx);
    } else if let Some(words) = s.mission.talk.waiting.take() {
        live::send(s, Request::NovaMessage(words));
    }
}

/// `words` sent without the chat did not reach Nova: they wait again, ahead
/// of any said since.
pub(super) fn unsaid(s: &mut State, words: String, why: String, tx: &mut Tx) {
    let t = &mut s.mission.talk;
    t.waiting = Some(match t.waiting.take() {
        Some(since) => format!("{words}\n\n{since}"),
        None => words,
    });
    unreachable(s, why, tx);
}

/// Nova could not be reached. The words stay, with the way to send them.
pub(super) fn unreachable(s: &mut State, why: String, tx: &mut Tx) {
    tx.animated();
    s.mission.talk.finding = None;
    if s.mission.talk.waiting.is_some() || showing(s) {
        s.mission.talk.failed = Some(why);
    } else {
        super::notice(s, why, tx);
    }
}

/// Say `words` to Nova.
pub fn say(s: &mut State, words: String, tx: &mut Tx) {
    tx.scroll_to_bottom("mc-talk-scroll");
    let now = s.mission.now_ms();
    let t = &mut s.mission.talk;
    t.asked_at = Some(now);
    t.turn.clear();
    t.held = false;
    t.ended = true;
    t.open = true;
    t.owed = false;
    t.failed = None;
    // Words that did not get through go with the new ones.
    t.waiting = Some(match t.waiting.take() {
        Some(before) => format!("{before}\n\n{words}"),
        None => words,
    });
    pass_on(s, tx);
}

/// Line `nth` of the newest turn is `height` tall now. An answer is followed
/// as it is written until its question is at the top: from there it is read
/// from its beginning, and the view does not run on to its end.
fn filled(s: &mut State, asked: &str, (nth, height): (usize, f32), tall: f32, tx: &mut Tx) {
    let t = &mut s.mission.talk;
    if t.held {
        return;
    }
    t.turn.insert(nth, height);
    if t.turn.values().sum::<f32>() > tall - TOP_FADE {
        t.held = true;
        // Whoever is reading further up is left there.
        if t.ended {
            tx.scroll_key_to(asked, TOP_FADE);
        }
    }
}

/// Stop Nova in the middle of an answer.
pub(super) fn stop(s: &mut State, tx: &mut Tx) {
    tx.animated();
    if let Some(id) = s.mission.store.map.nova_thread_id.clone() {
        crate::chat::actions::stop(s, &id, tx);
    }
}

fn pass_on(s: &mut State, tx: &mut Tx) {
    let Some(words) = s.mission.talk.waiting.clone() else {
        return;
    };
    match s.mission.store.map.nova_thread_id.clone() {
        Some(_) if s.fixture => live::send(s, Request::NovaMessage(words)),
        Some(id) => {
            host(s, &id);
            deliver(s, tx);
        }
        None => find(s),
    }
}

/// Hand the waiting words to the hosted chat: its own path steers a running
/// turn, queues, or starts one.
fn deliver(s: &mut State, tx: &mut Tx) {
    let Some(words) = s.mission.talk.waiting.take() else {
        return;
    };
    #[cfg(test)]
    s.mission
        .live
        .sent
        .push(Request::NovaMessage(words.clone()));
    // A send the gateway refused left its words in the chat's composer.
    let left = s
        .chat
        .as_ref()
        .filter(|c| c.error.is_some())
        .map(|c| c.composer.text.trim().to_string())
        .filter(|left| !left.is_empty());
    let words = match left {
        Some(left) => format!("{left}\n\n{words}"),
        None => words,
    };
    if let Some(c) = s.chat.as_mut() {
        c.error = None;
    }
    crate::chat::send_text(s, words, Vec::new(), Vec::new(), None, tx);
}

/// What "Try again" does under words that got no answer.
#[derive(Clone)]
enum Retry {
    /// They never left: hand them over again.
    Send,
    /// The run stopped where it can go on.
    Run(String),
    /// The run is over: ask the same once more.
    Ask(String),
}

fn again(s: &mut State, retry: &Retry, tx: &mut Tx) {
    tx.animated();
    if s.mission.talk.failed.take().is_some() {
        if s.mission.talk.waiting.is_some() {
            pass_on(s, tx);
        } else {
            find(s);
        }
        return;
    }
    let Some(id) = s.mission.store.map.nova_thread_id.clone() else {
        return;
    };
    match retry {
        Retry::Run(run) => crate::chat::actions::retry(s, &id, run.clone()),
        Retry::Ask(words) => say(s, words.clone(), tx),
        Retry::Send => {
            if let Some(c) = crate::chat::chat_for(s, &id) {
                c.error = None;
            }
            crate::chat::actions::send(s, &id, tx);
        }
    }
}

/// Fly to something Nova named. The conversation folds to the line that
/// named it, and is one press away.
fn go(s: &mut State, id: &NodeId, words: String, tx: &mut Tx) {
    let Some(at) = profile_of(s, id) else { return };
    tx.animated();
    close(s);
    bar::dismiss(s);
    match id {
        NodeId::Profile(profile_id) => super::focus_profile(s, profile_id),
        other => super::open_node(s, other, tx),
    }
    let at = Some(at);
    s.mission.talk.fold = (!words.is_empty()).then_some(Fold {
        at,
        words,
        more: false,
    });
}

/// `messages` of Nova's thread, read while another has the page's chat.
#[cfg(test)]
pub(super) fn probe_overheard(s: &mut State, messages: &[TimelineMessage]) {
    if let Some(said) = answer_in(messages) {
        overheard(s, said);
    }
}

/// A press on `id` where `answer` names it (scenes and tests).
pub(super) fn probe_go(s: &mut State, answer: &str, id: &NodeId) {
    let words = line_naming(s, answer, id);
    go(s, id, words, &mut Tx::default());
}

/// Whether what Nova shows now is part of an answer the person waits for.
pub(super) fn answers(s: &State) -> bool {
    showing(s) || s.mission.talk.owed
}

/// Nova shows something itself, mid-answer: on the planet `at`, or a page
/// over the whole garden. The conversation folds to what it is saying.
pub(super) fn led(s: &mut State, at: Option<String>) {
    bar::dismiss(s);
    let t = &mut s.mission.talk;
    t.owed = false;
    t.fold = Some(Fold {
        at,
        words: String::new(),
        more: false,
    });
}

/// Something of Nova's changed. While a page she opened has another thread's
/// chat, hers is not followed: her answer is read once it is there.
pub(super) fn overhear(s: &mut State, hint: &MissionHintEvent) {
    let Some(id) = s.mission.store.map.nova_thread_id.clone() else {
        return;
    };
    let waits = fold(s).is_some_and(|f| f.words.is_empty()) && chat(s).is_none();
    let hers = hint.thread_ids.is_empty() || hint.thread_ids.contains(&id);
    if !waits || !hers || hint.kind == MissionHintKind::Activity {
        return;
    }
    live::ask(
        s,
        &None,
        move |c| async move { c.timeline(&id, 12).await },
        |s, page, tx| match page {
            Ok(page) => {
                if let Some(said) = answer_in(&page.messages) {
                    tx.animated();
                    overheard(s, said);
                }
            }
            Err(e) => tracing::debug!(error = %e, "Nova's answer could not be read"),
        },
    );
}

/// The answer to the last words said, if it is there.
fn answer_in(messages: &[TimelineMessage]) -> Option<&str> {
    let since = messages.iter().rev();
    let since = since.take_while(|m| m.kind != MessageKind::User);
    let mut answers = since.filter(|m| m.kind == MessageKind::Assistant && !m.commentary);
    let said = answers.find_map(|m| m.content.as_deref())?.trim();
    (!said.is_empty()).then_some(said)
}

fn overheard(s: &mut State, said: &str) {
    if let Some(fold) = s.mission.talk.fold.as_mut().filter(|f| f.words.is_empty()) {
        fold.words = super::words::brief(said);
        fold.more = super::words::gist(said).chars().count() > fold.words.chars().count();
    }
}

/// The caption the conversation folded to, while what it points at is there.
pub(super) fn fold(s: &State) -> Option<&Fold> {
    let m = &s.mission;
    let page = super::queue::folded(s);
    let fold = m.talk.fold.as_ref();
    fold.filter(|f| m.focus == f.at && (f.at.is_some() || page))
}

/// The planet a named thing belongs to.
pub(super) fn profile_of(s: &State, id: &NodeId) -> Option<String> {
    let store = &s.mission.store;
    match id {
        NodeId::Profile(id) => Some(id.clone()),
        NodeId::Project(id) => {
            let lead = &store.project(id)?.lead_thread_id;
            Some(store.locate(lead)?.0.profile_id.clone())
        }
        NodeId::Task(id) => Some(store.locate(id)?.0.profile_id.clone()),
        _ => None,
    }
}

// ---- Names ----------------------------------------------------------------

/// Everything in the garden an answer could name, the longest name first so
/// a project wins over a profile whose name starts it.
struct Names(Vec<(String, NodeId)>);

impl Names {
    fn of(s: &State) -> Self {
        let mut out: Vec<(String, NodeId)> = Vec::new();
        for profile in &s.mission.store.map.profiles {
            out.push((
                profile.display_name.clone(),
                NodeId::Profile(profile.profile_id.clone()),
            ));
            for project in &profile.projects {
                out.push((
                    project.title.clone(),
                    NodeId::Project(project.project_id.clone()),
                ));
                out.extend(
                    project
                        .tasks
                        .iter()
                        .map(|t| (t.title.clone(), NodeId::Task(t.thread_id.clone()))),
                );
            }
        }
        out.retain(|(name, _)| name.chars().count() >= NAME_MIN);
        out.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
        Self(out)
    }

    fn print(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for (name, id) in &self.0 {
            (name, id.key()).hash(&mut h);
        }
        h.finish()
    }

    /// Where `words` names something, as whole words, first to last.
    fn found(&self, words: &str) -> Vec<(Range<usize>, &NodeId)> {
        let mut out: Vec<(Range<usize>, &NodeId)> = Vec::new();
        for (name, id) in &self.0 {
            for (at, _) in words.match_indices(name.as_str()) {
                let here = at..at + name.len();
                let whole = !words[..here.start] // safety: `match_indices` gives character boundaries
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric)
                    && !words[here.end..]
                        .chars()
                        .next()
                        .is_some_and(char::is_alphanumeric);
                let taken = out
                    .iter()
                    .any(|(r, _)| r.start < here.end && here.start < r.end);
                if whole && !taken {
                    out.push((here, id));
                }
            }
        }
        out.sort_by_key(|(r, _)| r.start);
        out
    }
}

fn address(id: &NodeId) -> String {
    match id {
        NodeId::Profile(id) => format!("{SCHEME}profile/{id}"),
        NodeId::Project(id) => format!("{SCHEME}project/{id}"),
        NodeId::Task(id) => format!("{SCHEME}task/{id}"),
        other => format!("{SCHEME}{}", other.key()),
    }
}

fn node(href: &str) -> Option<NodeId> {
    let (kind, id) = href.strip_prefix(SCHEME)?.split_once('/')?;
    let id = id.to_string();
    match kind {
        "profile" => Some(NodeId::Profile(id)),
        "project" => Some(NodeId::Project(id)),
        "task" => Some(NodeId::Task(id)),
        _ => None,
    }
}

/// The planet the newest answer is about: the last thing it named so far.
/// Asked on every frame, so it is worked out once per piece of answer.
pub(super) fn reading(s: &State) -> Option<String> {
    let chat = chat(s)?;
    let (key, words) = chat.items.iter().rev().find_map(|i| match i.row() {
        Some(Row::Assistant { key, text, .. }) => Some((key, text)),
        _ => None,
    })?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (key, words.len(), s.mission.store.map.revision).hash(&mut h);
    let stamp = h.finish();
    let mut held = s.mission.talk.reading.borrow_mut();
    if held.as_ref().is_none_or(|(of, _)| *of != stamp) {
        let last = Names::of(s)
            .found(words)
            .last()
            .map(|(_, id)| (*id).clone());
        *held = Some((stamp, last));
    }
    let id = held.as_ref()?.1.clone()?;
    drop(held);
    profile_of(s, &id)
}

/// The newest answer in one line, for the person who left before it came.
pub(super) fn last_answer(s: &State) -> Option<String> {
    chat(s)?
        .items
        .iter()
        .rev()
        .find_map(|i| match i.row() {
            Some(Row::Assistant { text, .. }) => Some(super::words::brief(text)),
            _ => None,
        })
        .filter(|words| !words.is_empty())
}

/// Whether Nova's newest answer goes on after `words`.
pub(super) fn says_more(s: &State, words: &str) -> bool {
    let newest = chat(s).and_then(|c| {
        c.items.iter().rev().find_map(|i| match i.row() {
            Some(Row::Assistant { text, .. }) => Some(super::words::gist(text)),
            _ => None,
        })
    });
    newest.is_some_and(|all| all.chars().count() > words.chars().count() && !words.is_empty())
}

/// The line of `answer` that names `id`, as plain words.
fn line_naming(s: &State, answer: &str, id: &NodeId) -> String {
    let names = Names::of(s);
    answer
        .lines()
        .find(|line| names.found(line).iter().any(|(_, x)| *x == id))
        .map(super::words::brief)
        .unwrap_or_default()
}

// ---- The column -------------------------------------------------------------

/// One stretch of the conversation.
enum Line {
    /// The person's words.
    Said {
        key: String,
        words: String,
        /// The automation that asked, by name; its prompt is in the thread.
        by: Option<String>,
    },
    /// Nova's.
    Told(Rc<Row>),
    /// A form, a card or a command's output: the chat draws those.
    Card(Rc<Row>),
    /// At work, nothing to read yet.
    Busy(&'static str),
    /// Did not get through, or stopped.
    Failed {
        key: String,
        words: String,
        /// How to go on; none once the conversation did.
        retry: Option<Retry>,
        /// No AI account could answer: the way to them.
        accounts: bool,
    },
}

impl Line {
    fn key(&self) -> String {
        match self {
            Self::Said { key, .. } | Self::Failed { key, .. } => format!("mc-talk-{key}"),
            Self::Told(row) | Self::Card(row) => format!("mc-talk-{}", row.key()),
            Self::Busy(_) => "mc-talk-busy".into(),
        }
    }
}

/// The whole conversation, first to last. What Nova did on the way (its
/// steps, its reasoning) stays in the thread: here it only speaks.
fn lines(s: &State) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    let mut busy = false;
    let mut steps = false;
    if let Some(chat) = chat(s) {
        for item in chat.items.iter() {
            match item {
                Item::Row(row) => match &**row {
                    Row::User {
                        key,
                        text,
                        attachments,
                        scheduled,
                        ..
                    } => {
                        steps = false;
                        out.push(Line::Said {
                            key: key.clone(),
                            words: zlo_client::transcript::readable(text, attachments),
                            by: scheduled.clone(),
                        });
                    }
                    Row::Assistant { text, .. } if text.trim().is_empty() => {}
                    Row::Assistant { .. } => out.push(Line::Told(row.clone())),
                    Row::RunNotice {
                        run_id,
                        text,
                        failed: true,
                        retryable,
                        ..
                    } => {
                        let asked = out.iter().rev().find_map(|line| match line {
                            Line::Said { words, .. } => Some(Retry::Ask(words.clone())),
                            _ => None,
                        });
                        let accounts = zlo_client::transcript::needs_account(text);
                        out.push(Line::Failed {
                            key: format!("failed-{run_id}"),
                            words: phrase::stopped(text),
                            // A run goes on with the account it had: with that
                            // one signed out, only asking anew finds another.
                            retry: if *retryable && !accounts {
                                Some(Retry::Run(run_id.clone()))
                            } else {
                                asked
                            },
                            accounts,
                        });
                    }
                    Row::Gate { .. }
                    | Row::Question { .. }
                    | Row::FixIt { .. }
                    | Row::Command { .. } => out.push(Line::Card(row.clone())),
                    _ => {}
                },
                Item::Activity { live, .. } => steps |= live,
                _ => {}
            }
        }
        busy = chat.running_run().is_some();
        if let Some(error) = &chat.error {
            out.push(Line::Failed {
                key: "failed-send".into(),
                words: phrase::plain(error),
                retry: Some(Retry::Send),
                accounts: false,
            });
        }
    }
    let t = &s.mission.talk;
    if let Some(words) = &t.waiting {
        out.push(Line::Said {
            key: "waiting".into(),
            words: words.clone(),
            by: None,
        });
        busy = t.failed.is_none();
    }
    if let Some(why) = &t.failed {
        out.push(Line::Failed {
            key: "failed-nova".into(),
            words: why.clone(),
            retry: Some(Retry::Send),
            accounts: false,
        });
    }
    // What the conversation went on from is over: only the last can be
    // tried again.
    let last = out.len().saturating_sub(1);
    for (ix, line) in out.iter_mut().enumerate() {
        if let Line::Failed {
            retry, accounts, ..
        } = line
            && (ix != last || busy)
        {
            (*retry, *accounts) = (None, false);
        }
    }
    // Quiet once the answer itself is coming.
    if busy && !matches!(out.last(), Some(Line::Told(_) | Line::Card(_))) {
        out.push(Line::Busy(if steps {
            "Looking into it"
        } else {
            "Thinking"
        }));
    }
    out
}

struct Column {
    lines: Vec<Line>,
    /// Where the newest turn starts, and how tall the view of it is.
    asked: Option<usize>,
    tall: f32,
    names: Rc<Names>,
    print: u64,
    width: f32,
    look: u64,
    kit: Kit,
}

impl Column {
    fn build(&self, s: &State, ix: usize) -> El {
        let p = &s.palette;
        let Some(line) = self.lines.get(ix) else {
            return el();
        };
        let above = match (ix, line) {
            // The first words start under the fade.
            (0, _) => TOP_FADE * 0.6,
            (_, Line::Said { .. }) => 34.,
            _ => 10.,
        };
        let body = match line {
            Line::Said { words, by, .. } => text(by.as_ref().unwrap_or(words).clone())
                .font(set_in(s, optics::name()))
                .color(p.text_muted)
                .wrap_anywhere()
                .selectable(true),
            Line::Told(row) => self.told(s, row),
            Line::Card(row) => match chat(s) {
                Some(chat) => crate::chat::card_view(s, chat, row, &self.kit),
                None => el(),
            },
            Line::Busy(words) => text(*words)
                .font(set_in(s, optics::reading()))
                .color(p.text_faint),
            Line::Failed {
                words,
                retry,
                accounts,
                ..
            } => self.failed(s, words, retry.clone(), *accounts),
        };
        let whole = col()
            .key(line.key())
            .w_full()
            .pt(above)
            .transition(flow::rise(8.))
            .child(body);
        let Some(asked) = self.asked.filter(|asked| ix >= *asked) else {
            return whole;
        };
        let (key, tall) = (self.lines[asked].key(), self.tall);
        whole.on_layout_tx(move |s: &mut State, r: [f32; 4], tx: &mut Tx| {
            filled(s, &key, (ix - asked, r[3]), tall, tx);
        })
    }

    fn told(&self, s: &State, row: &Rc<Row>) -> El {
        let Row::Assistant {
            key,
            text: words,
            streaming,
        } = &**row
        else {
            return el();
        };
        let version = (words.as_str(), *streaming, self.print, self.look);
        memo(format!("mc-told-{key}"), version, || {
            let p = &s.palette;
            let names = self.names.clone();
            let thread = s
                .mission
                .store
                .map
                .nova_thread_id
                .clone()
                .unwrap_or_default();
            if !*streaming && crate::chat::holds_blocks(words) {
                return crate::chat::answer_view(s, &thread, key, words, &self.kit);
            }
            let answer = words.clone();
            let (style, fade) = crate::chat::reply_setting(s, *streaming, &self.kit);
            let mut style = style
                .body_font(flow::reading_type(
                    s,
                    optics::reading().size,
                    optics::reading().line_height,
                ))
                .text(p.text)
                .link(p.text)
                .link_underline(p.text.alpha(0.3))
                .strong_weight(650.)
                .text_width(self.width);
            for level in 1..=4 {
                let font = if level < 3 {
                    set_in(s, optics::lead())
                } else {
                    TextStyle {
                        weight: 600.,
                        ..set_in(s, optics::reading())
                    }
                };
                style = style.heading_font(level, font);
            }
            Markdown::new(words.clone())
                .style(style)
                .scroll_wide(true)
                .wrap_code(true)
                .streaming(*streaming)
                .reveal(fade)
                .selectable(true)
                .text_links(self.print, move |run: &str| {
                    names
                        .found(run)
                        .into_iter()
                        .map(|(range, id)| TextLink::new(range, address(id)))
                        .collect()
                })
                .on_link_hover(|s: &mut State, href, _, tx: &mut Tx| {
                    // The garden lights what the pointer reads.
                    s.mission.hover = href.and_then(node);
                    tx.wake_after(std::time::Duration::ZERO);
                })
                .on_link_tx(
                    move |s: &mut State, href: &str, tx: &mut Tx| match node(href) {
                        Some(id) => {
                            let words = line_naming(s, &answer, &id);
                            go(s, &id, words, tx);
                        }
                        None => {
                            let external = tx.mods().cmd;
                            crate::chat::actions::open_link(s, &thread, href, external, tx);
                        }
                    },
                )
                .build(&self.kit)
        })
    }

    /// The words, and under them what can be done about it, on their
    /// margin: the words keep the whole line, however long they are.
    fn failed(&self, s: &State, words: &str, retry: Option<Retry>, accounts: bool) -> El {
        let p = &s.palette;
        let font = set_in(s, optics::reading());
        let said = text(words.to_string())
            .font(font)
            .color(if retry.is_some() || accounts {
                p.text
            } else {
                p.text_muted
            })
            .wrap()
            .selectable(true);
        if retry.is_none() && !accounts {
            return said;
        }
        col().w_full().gap(6.).child(said).child(
            row()
                .ml(-nova::ACTION_PAD)
                .gap(2.)
                .children(accounts.then(|| {
                    nova::action(s, "mc-talk-accounts", "Open Providers".into(), "").on_press(
                        |s: &mut State, tx: &mut Tx| {
                            tx.animated();
                            crate::workspace::show(s, crate::state::Page::Providers);
                        },
                    )
                }))
                .children(retry.map(|retry| {
                    nova::action(s, "mc-talk-again", "Try again".into(), "")
                        .on_press(move |s: &mut State, tx: &mut Tx| again(s, &retry, tx))
                })),
        )
    }
}

/// The conversation's column, at most `tall`, its foot on the writing line.
pub(super) fn view(s: &State, k: &Kit, width: f32, tall: f32) -> El {
    let names = Names::of(s);
    let look = {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        s.palette_rev.hash(&mut h);
        s.prefs.ui_font_size.to_bits().hash(&mut h);
        width.to_bits().hash(&mut h);
        h.finish()
    };
    let lines = lines(s);
    let column = Rc::new(Column {
        asked: lines.iter().rposition(|l| matches!(l, Line::Said { .. })),
        tall,
        lines,
        print: names.print(),
        names: Rc::new(names),
        width,
        look,
        kit: k.clone(),
    });
    let keys = column.clone();
    let count = column.lines.len();
    col()
        .key("mc-talk")
        .w(width)
        .h(tall)
        .justify_end()
        .role("log")
        .label("Conversation with Nova")
        .child(
            col()
                .key("mc-talk-scroll")
                .w_full()
                .max_h(tall)
                .min_h(0.)
                .scroll(ScrollSpec { stick_bottom: true })
                .scroll_edge_fade(TOP_FADE)
                .on_at_bottom_if(|s: &mut State, at| {
                    s.mission.talk.ended = at;
                    false
                })
                .child(
                    col()
                        .key("mc-talk-lines")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .whole_rows()
                        .virtual_rows(
                            count,
                            96.,
                            move |_: &State, ix| {
                                Cow::Owned(keys.lines.get(ix).map_or_else(String::new, Line::key))
                            },
                            move |s: &State, ix| column.build(s, ix),
                        ),
                ),
        )
}

#[cfg(test)]
pub(super) mod probe {
    //! What the tests ask of the conversation without drawing it.
    use super::*;

    pub fn named(s: &State, words: &str) -> Vec<NodeId> {
        Names::of(s)
            .found(words)
            .into_iter()
            .map(|(_, id)| id.clone())
            .collect()
    }

    /// The conversation as it reads: who, and the words.
    pub fn read(s: &State) -> Vec<String> {
        lines(s)
            .iter()
            .map(|line| match line {
                Line::Said { words, .. } => format!("said: {words}"),
                Line::Told(row) => match &**row {
                    Row::Assistant { text, .. } => format!("told: {text}"),
                    _ => "told".into(),
                },
                Line::Card(_) => "card".into(),
                Line::Busy(words) => format!("busy: {words}"),
                Line::Failed { words, .. } => format!("failed: {words}"),
            })
            .collect()
    }
}
