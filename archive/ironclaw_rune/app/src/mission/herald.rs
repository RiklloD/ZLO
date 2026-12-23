//! What this computer says while ZLO is in the back: what waits on the
//! person and what came in, in the words the garden has for it, and a
//! question with its answers as buttons. Most of catching up is then a
//! glance at the corner of the screen.
//!
//! It hears every map as it is read (`live.rs`) and tells what was not in
//! the one before. In front of the person the garden itself shows it, so
//! nothing is said. A result waits a moment for its line, which is written
//! after the run has ended; more than a few at once are told as one.
//!
//! An answer is offered only where the whole question and every answer fit
//! on a notification, and never on an approval, a sign-in, a secret or a
//! link: what they would let happen is read in full first. A result that
//! hands over a document has a button that opens it.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use rune::Tx;
use zlo_client::mission::{
    AttentionItem, AttentionKind, CodeChange, MadeFile, MapProject, MapProjectState, MapTaskState,
    MissionMap, MissionPresenceMode,
};
use zlo_client::notification_inbox::{ProductNotification, ProductNotificationKind};

use super::live::{self, Who};
use super::model::NodeId;
use super::{ahead, changes, desk, made, phrase, queue, words};
use crate::alerts::{Button, Post};
use crate::state::{Page, State};

/// How long a result waits for its line to be written.
const WRITTEN: Duration = Duration::from_secs(12);
/// How long the gateway's own notice waits for the map to list its thread.
const HELD: Duration = Duration::from_secs(8);
/// More than this at once are told as one.
const APART: usize = 3;
/// Notifications have room for three answers, and for this much of each.
const ANSWERS: usize = 3;
const LABEL_MAX: usize = 26;
/// A title past this many letters is not one to say in a sentence.
const SAYABLE: usize = 40;
/// Notifications that can still be pressed.
const KEPT: usize = 64;
/// What came in this shortly before the person turned away was not taken in.
const GLIMPSED: Duration = Duration::from_secs(4);
/// The button that opens a document, or shows what changed in the code.
const OPEN: &str = "open";
/// What every tag of this file starts with.
const TAG: &str = "garden:";

/// Thread, title, line, time, first document and change of a result.
type Newest<'a> = (
    &'a str,
    &'a str,
    Option<&'a str>,
    i64,
    Option<&'a MadeFile>,
    Option<CodeChange>,
);

/// One thing to tell.
#[derive(Clone, Debug)]
struct News {
    who: Who,
    /// The profile it is in, by name.
    name: String,
    thread: String,
    title: String,
    body: String,
    /// What asks, or stopped; `None` is a result.
    item: Option<AttentionItem>,
    /// The ids of the answers on its buttons.
    answers: Vec<(String, String)>,
    /// The first document a result hands over: a button opens it.
    made: Option<MadeFile>,
    /// Else what it changed in the code: the button shows that.
    changed: Option<CodeChange>,
}

/// A result whose line is not written yet.
struct Unwritten {
    /// The computer whose map lists it.
    whose: String,
    id: String,
    until: Instant,
}

/// The gateway's own notice of something the garden may tell better.
struct Notice {
    who: Who,
    item: ProductNotification,
    until: Instant,
}

/// Where pressing a notification leads.
#[derive(Clone)]
enum Target {
    One(Box<News>),
    /// Several at once: the walk through all of them.
    Walk,
    /// The conversation with Nova.
    Nova,
    /// The days ahead.
    Calendar,
}

#[derive(Default)]
pub struct Herald {
    /// What each computer's maps have listed, by its key. One not in here
    /// yet is told nothing of: what it lists first was there before.
    known: HashMap<String, HashSet<String>>,
    /// The line each thread last had while it was at work: one that still
    /// stands when it is done is about the run before.
    before: HashMap<String, Option<String>>,
    unwritten: Vec<Unwritten>,
    /// What came in before the person's eyes, and when.
    glimpsed: Vec<(Instant, String, News)>,
    notices: Vec<Notice>,
    targets: Vec<(String, Target)>,
    count: u64,
    /// Every notification, in order.
    #[cfg(test)]
    pub posted: Vec<Post>,
}

/// The key of the computer `who` is.
fn key_of(s: &State, who: &Who) -> String {
    who.clone().unwrap_or_else(|| s.onboarding.computer.key())
}

/// The line was closed for a while: what happened meanwhile is no news.
pub(super) fn rested(s: &mut State) {
    let h = &mut s.mission.herald;
    h.known.clear();
    h.unwritten.clear();
    h.glimpsed.clear();
}

/// A name and what follows it, or the name alone when that is too long.
fn finished(name: &str, title: &str) -> String {
    if title.chars().count() <= SAYABLE && !title.trim().is_empty() {
        format!("{name} finished {title}")
    } else {
        format!("{name} has a new result")
    }
}

/// What `item` asks, as a notification's first line.
fn asks(name: &str, item: &AttentionItem) -> String {
    match item.kind {
        AttentionKind::Question => format!("{name} asks"),
        AttentionKind::Approval | AttentionKind::CliApproval => format!("{name} needs your OK"),
        AttentionKind::SignIn => format!("{name} needs you to sign in"),
        AttentionKind::Secret => format!("{name} needs a key or password"),
        AttentionKind::LinkComputer => format!("{name} wants to link a computer"),
        AttentionKind::CheckFailed => format!("A check failed in {name}"),
        AttentionKind::Broken => format!("{name} stopped on an error"),
    }
}

/// The answers that fit on `item`'s notification: all of them or none.
fn answers(item: &AttentionItem, whole: bool) -> Vec<(String, String)> {
    if item.kind.forbids_preselect() || !whole {
        return Vec::new();
    }
    let sends = |id: &str| matches!(queue::act(item, id), queue::Act::Send(_));
    let asked = item.kind == AttentionKind::Question;
    if asked && !item.choices.iter().all(|c| sends(&c.id)) {
        return Vec::new();
    }
    let all: Vec<_> = item
        .choices
        .iter()
        .filter(|c| sends(&c.id))
        .map(|c| (c.id.clone(), c.label.trim().to_string()))
        .collect();
    let fits = |label: &str| !label.is_empty() && label.chars().count() <= LABEL_MAX;
    if all.len() > ANSWERS || !all.iter().all(|(_, label)| fits(label)) {
        return Vec::new();
    }
    all
}

fn ask(who: &Who, name: &str, item: &AttentionItem) -> News {
    let question = words::gist(&item.question);
    let whole = !question.ends_with('…');
    let why = item.why.as_deref().map(words::gist).unwrap_or_default();
    let stopped = item.kind == AttentionKind::Broken;
    let about = item.task_title.as_deref().unwrap_or(&item.project_title);
    let body = if stopped {
        // What stopped, then why.
        [about, why.as_str()].join("\n")
    } else {
        [question.as_str(), why.as_str()].join("\n")
    };
    News {
        who: who.clone(),
        name: name.to_string(),
        thread: item.thread_id.clone(),
        title: asks(name, item),
        body: body.trim().to_string(),
        answers: answers(item, whole),
        item: Some(item.clone()),
        made: None,
        changed: None,
    }
}

/// The newest result of a finished project: its lead's, or that of a task
/// that ended after it. Its thread, title, line, time, first document and
/// what it changed in the code.
fn newest(project: &MapProject) -> Newest<'_> {
    let ended = project.last_ended_at.unwrap_or(0);
    let late = project
        .tasks
        .iter()
        .filter(|t| t.state == MapTaskState::NewResult && t.last_activity_at > ended)
        .max_by_key(|t| t.last_activity_at);
    match late {
        Some(t) => (
            &t.thread_id,
            &t.title,
            t.outcome.as_deref(),
            t.last_activity_at,
            t.made.first(),
            t.changed,
        ),
        None => (
            &project.lead_thread_id,
            &project.title,
            project.outcome.as_deref(),
            ended,
            project.made.first(),
            project.changed,
        ),
    }
}

/// Everything `map` has to tell, each with an id of its own.
fn all(who: &Who, map: &MissionMap) -> Vec<(String, News)> {
    let name_of = |profile_id: &str| {
        let mut profiles = map.profiles.iter();
        let profile = profiles.find(|p| p.profile_id == profile_id);
        profile.map_or_else(|| "ZLO".to_string(), |p| p.display_name.clone())
    };
    let asked = map.attention.iter().map(|item| {
        let id = format!("{}@{}", item.source_ref, item.raised_at);
        (id, ask(who, &name_of(&item.profile_id), item))
    });
    let done = map.profiles.iter().flat_map(|profile| {
        let new = |p: &&MapProject| p.state == MapProjectState::CompleteUnread;
        profile.projects.iter().filter(new).map(|project| {
            let (thread, title, line, at, made, changed) = newest(project);
            let news = News {
                who: who.clone(),
                name: profile.display_name.clone(),
                thread: thread.to_string(),
                title: finished(&profile.display_name, title),
                body: line.map(words::gist).unwrap_or_default(),
                item: None,
                answers: Vec::new(),
                made: made.cloned(),
                changed,
            };
            (format!("{thread}@{at}"), news)
        })
    });
    asked.chain(done).collect()
}

/// The line each thread of `map` has now, for those still at work.
fn at_work(map: &MissionMap) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for project in map.profiles.iter().flat_map(|p| &p.projects) {
        if project.state != MapProjectState::CompleteUnread {
            out.push((project.lead_thread_id.clone(), project.outcome.clone()));
        }
        for task in &project.tasks {
            if task.state != MapTaskState::NewResult {
                out.push((task.thread_id.clone(), task.outcome.clone()));
            }
        }
    }
    out
}

/// Whether the person sees the garden itself.
fn in_front(s: &State) -> bool {
    s.workspace.window_active && s.page == Page::Mission
}

/// `who`'s map was read: tell what it did not list before.
pub(super) fn heard(s: &mut State, who: &Who, tx: &mut Tx) {
    let whose = key_of(s, who);
    let Some(map) = live::map_of(s, who) else {
        return;
    };
    let (found, working) = (all(who, map), at_work(map));
    let front = in_front(s);
    let h = &mut s.mission.herald;
    let Some(known) = h.known.get_mut(&whose) else {
        let ids = found.into_iter().map(|(id, _)| id).collect();
        h.known.insert(whose, ids);
        h.before.extend(working);
        return;
    };
    let waited = |h: &[Unwritten], id: &str| h.iter().any(|u| u.whose == whose && u.id == id);
    let mut ready = Vec::new();
    let mut unwritten = Vec::new();
    h.glimpsed.retain(|(at, ..)| at.elapsed() < GLIMPSED);
    for (id, news) in found {
        let fresh = known.insert(id.clone());
        let was_waiting = waited(&h.unwritten, &id);
        if front && fresh {
            h.glimpsed.push((Instant::now(), id, news));
            continue;
        }
        if front || !(fresh || was_waiting) {
            continue;
        }
        if news.item.is_none() && !written(&h.before, &news) {
            let mut standing = h.unwritten.iter();
            let until = standing
                .find(|u| u.whose == whose && u.id == id)
                .map_or_else(|| Instant::now() + WRITTEN, |u| u.until);
            tx.wake_after(until.saturating_duration_since(Instant::now()));
            unwritten.push(Unwritten {
                whose: whose.clone(),
                id,
                until,
            });
            continue;
        }
        ready.push(news);
    }
    // What this map does not list any more was read, or goes on.
    h.unwritten.retain(|u| u.whose != whose);
    h.unwritten.append(&mut unwritten);
    h.before.extend(working);
    tell(s, ready);
}

/// The person turned away: what came in the moment before, and still stands,
/// is told as if they had been gone already.
pub(crate) fn turned_away(s: &mut State) {
    let glimpsed = std::mem::take(&mut s.mission.herald.glimpsed);
    let mut ready = Vec::new();
    for (at, id, news) in glimpsed {
        let Some(map) = live::map_of(s, &news.who) else {
            continue;
        };
        // As the map has it now: a result's line may be written meanwhile.
        let now = all(&news.who, map).into_iter().find(|(i, _)| *i == id);
        if let Some((_, news)) = now
            && at.elapsed() < GLIMPSED
            && stands(s, &news)
        {
            ready.push(news);
        }
    }
    tell(s, ready);
}

/// Whether the person has neither answered nor read it.
fn stands(s: &State, news: &News) -> bool {
    let store = &s.mission.store;
    match &news.item {
        Some(item) => {
            let mut all = store.map.attention.iter();
            all.any(|a| a.source_ref == item.source_ref)
        }
        None => store
            .locate(&news.thread)
            .is_some_and(|(_, project)| project.state == MapProjectState::CompleteUnread),
    }
}

/// Whether a result's line is there, and about this run.
fn written(before: &HashMap<String, Option<String>>, news: &News) -> bool {
    if news.body.is_empty() {
        return false;
    }
    let last = before.get(&news.thread).and_then(|line| line.as_deref());
    last.is_none_or(|line| words::gist(line) != news.body)
}

/// Runs before every frame: what waited long enough is told as it is.
pub(super) fn poll(s: &mut State) {
    let now = Instant::now();
    let h = &mut s.mission.herald;
    if h.unwritten.iter().any(|u| u.until <= now) {
        let (due, still): (Vec<Unwritten>, _) = std::mem::take(&mut h.unwritten)
            .into_iter()
            .partition(|u| u.until <= now);
        h.unwritten = still;
        let mut ready = Vec::new();
        for who in live::sources(s) {
            let whose = key_of(s, &who);
            let Some(map) = live::map_of(s, &who) else {
                continue;
            };
            let mine = |id: &str| due.iter().any(|u| u.whose == whose && u.id == id);
            for (id, mut news) in all(&who, map) {
                if mine(&id) {
                    if !written(&s.mission.herald.before, &news) {
                        // No line, or the last run's: its title says more.
                        news.body = title_in(map, &news.thread);
                    }
                    ready.push(news);
                }
            }
        }
        if !in_front(s) {
            tell(s, ready);
        }
    }
    let h = &mut s.mission.herald;
    if h.notices.iter().any(|n| n.until <= now) {
        let (due, still): (Vec<Notice>, _) = std::mem::take(&mut h.notices)
            .into_iter()
            .partition(|n| n.until <= now);
        h.notices = still;
        for notice in due {
            let thread = crate::alerts::thread_of(&notice.item);
            if thread.is_some_and(|t| lists(s, &notice.who, t)) {
                continue;
            }
            crate::workspace::post_notice(s, notice.who.as_deref(), notice.item);
        }
    }
}

/// What `thread` is called on `map`.
fn title_in(map: &MissionMap, thread: &str) -> String {
    let mut projects = map.profiles.iter().flat_map(|p| &p.projects);
    projects
        .find_map(|project| {
            if project.lead_thread_id == thread {
                return Some(project.title.clone());
            }
            let task = project.tasks.iter().find(|t| t.thread_id == thread)?;
            Some(task.title.clone())
        })
        .unwrap_or_default()
}

/// Whether `who`'s map lists `thread`: the garden then tells of it.
fn lists(s: &State, who: &Who, thread: &str) -> bool {
    let Some(map) = live::map_of(s, who) else {
        return false;
    };
    let asks = |a: &AttentionItem| a.thread_id == thread || a.root_thread_id == thread;
    map.attention.iter().any(asks)
        || map
            .profiles
            .iter()
            .flat_map(|p| &p.projects)
            .any(|p| p.lead_thread_id == thread || p.tasks.iter().any(|t| t.thread_id == thread))
}

/// Whether the garden tells of the end of a run in `thread` itself.
pub(crate) fn tells_of(s: &State, thread: &str) -> bool {
    live::hears(s, &None) && lists(s, &None, thread)
}

/// Take the gateway's notice of something the garden may have better words
/// for; it is posted as it is if the garden turns out to have none.
/// `who` is a linked computer's key.
pub(crate) fn takes(s: &mut State, who: Option<&str>, item: &ProductNotification) -> bool {
    use ProductNotificationKind as K;
    let who: Who = who.map(str::to_string);
    let told_here = matches!(
        item.kind,
        K::ApprovalRequired | K::AuthenticationRequired | K::RunFailed | K::RunCompleted
    );
    if !told_here || crate::alerts::thread_of(item).is_none() || !live::hears(s, &who) {
        return false;
    }
    s.mission.herald.notices.push(Notice {
        who,
        item: item.clone(),
        until: Instant::now() + HELD,
    });
    s.rt.deliver(|_, tx| {
        tx.wake_after(HELD);
        false
    });
    true
}

/// "Thesis, Techclub and 2 more".
fn places(news: &[News]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for one in news {
        if !names.contains(&one.name.as_str()) {
            names.push(&one.name);
        }
    }
    match names.as_slice() {
        [] => String::new(),
        [one] => (*one).to_string(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} more", rest.len()),
    }
}

/// "Two things wait on you, and four came in".
fn count(news: &[News]) -> String {
    let asks = news.iter().filter(|n| n.item.is_some()).count();
    let came = news.len() - asks;
    let things = |n: usize| match n {
        1 => "one thing".to_string(),
        n => format!("{} things", phrase::count(n)),
    };
    let waits = |n: usize| if n == 1 { "waits" } else { "wait" };
    phrase::capital(&match (asks, came) {
        (0, n) => format!("{} came in", things(n)),
        (n, 0) => format!("{} {} on you", things(n), waits(n)),
        (a, n) => format!(
            "{} {} on you, and {} came in",
            things(a),
            waits(a),
            phrase::count(n)
        ),
    })
}

fn tell(s: &mut State, news: Vec<News>) {
    if news.is_empty() || s.prefs.mission_presence == MissionPresenceMode::Quiet {
        return;
    }
    if news.len() > APART {
        let (title, body) = (count(&news), places(&news));
        post(s, title, body, Vec::new(), Target::Walk);
        return;
    }
    for one in news {
        let buttons = one.answers.iter().enumerate();
        let buttons = buttons.map(|(n, (_, label))| Button {
            id: n.to_string(),
            label: label.clone(),
        });
        let shows = match (&one.made, one.changed) {
            (Some(file), _) => Some(format!("Open {}", made::short(&file.name))),
            (None, Some(_)) => Some("See what changed".into()),
            (None, None) => None,
        };
        let file = shows.map(|label| Button {
            id: OPEN.into(),
            label,
        });
        let buttons = buttons.chain(file).collect();
        let (title, body) = (one.title.clone(), one.body.clone());
        post(s, title, body, buttons, Target::One(Box::new(one)));
    }
}

fn post(s: &mut State, title: String, body: String, buttons: Vec<Button>, target: Target) {
    let h = &mut s.mission.herald;
    h.count += 1;
    let tag = format!("{TAG}{}", h.count);
    if h.targets.len() >= KEPT {
        h.targets.remove(0);
    }
    h.targets.push((tag.clone(), target));
    let post = Post {
        tag,
        title,
        body,
        buttons,
    };
    #[cfg(test)]
    h.posted.push(post.clone());
    if !s.fixture {
        crate::alerts::notify(&post);
    }
}

fn target(s: &State, tag: &str) -> Option<Target> {
    let mut all = s.mission.herald.targets.iter();
    all.find(|(t, _)| t == tag)
        .map(|(_, target)| target.clone())
}

/// Whether `tag` is one of the garden's notifications.
pub(crate) fn owns(tag: &str) -> bool {
    tag.starts_with(TAG)
}

/// A notification was pressed: the garden, at what it told of.
pub(crate) fn pressed(s: &mut State, tag: &str, tx: &mut Tx) {
    let Some(target) = target(s, tag) else {
        return;
    };
    tx.animated();
    if s.page != Page::Mission {
        super::open(s);
    }
    match target {
        Target::Walk => super::round::set_out(s, tx),
        Target::Nova => super::talk::open(s, tx),
        Target::Calendar => desk::show(s, desk::Place::Routines, tx),
        Target::One(news) => {
            if !go(s, news.item.as_ref(), &news.thread, tx) {
                // Settled, or on no map any more: its thread has it.
                let key = key_of(s, &news.who);
                crate::remote::peers::focus_thread(s, &key, news.thread);
            }
        }
    }
}

/// Go to `thread` in the garden, and to what it asks if it still does.
fn go(s: &mut State, item: Option<&AttentionItem>, thread: &str, tx: &mut Tx) -> bool {
    let store = &s.mission.store;
    let asks = item.filter(|item| {
        let mut all = store.map.attention.iter();
        all.any(|a| a.source_ref == item.source_ref)
    });
    if let Some(item) = asks {
        super::stage::go_to_attention(s, item, tx);
        return true;
    }
    let id = if store.task(thread).is_some() {
        NodeId::Task(thread.to_string())
    } else if let Some((_, project)) = store.locate(thread) {
        NodeId::Project(project.project_id.clone())
    } else {
        return false;
    };
    super::open_node(s, &id, tx);
    true
}

/// The gateway's own notification of `thread` was pressed, and the garden is
/// the person's home: go there when it is on the map.
pub(crate) fn finds(s: &mut State, thread: &str, tx: &mut Tx) -> bool {
    if !s.prefs.mission_home {
        return false;
    }
    let store = &s.mission.store;
    if store.task(thread).is_none() && store.locate(thread).is_none() {
        return false;
    }
    if s.page != Page::Mission {
        super::open(s);
    }
    let mut all = s.mission.store.map.attention.iter();
    let item = all.find(|a| a.thread_id == thread).cloned();
    go(s, item.as_ref(), thread, tx)
}

/// A button was pressed on a notification. An answer is given from here, and
/// the window stays where it is, as it does for a document that another app
/// shows. `true` when ZLO shows it itself: the window is to come forward.
pub(crate) fn answered(s: &mut State, tag: &str, button: &str, tx: &mut Tx) -> bool {
    let Some(Target::One(news)) = target(s, tag) else {
        return false;
    };
    if button == OPEN
        && news.made.is_none()
        && let Some(change) = news.changed
    {
        if s.page != Page::Mission {
            super::open(s);
        }
        changes::open(s, &news.thread, change, tx);
        return true;
    }
    if let Some(file) = news.made.as_ref().filter(|_| button == OPEN) {
        let here = made::shown_here(file);
        if here && s.page != Page::Mission {
            super::open(s);
        }
        made::open(s, &news.thread, file, tx);
        return here;
    }
    if let Some(item) = news.item.clone() {
        answer(s, news, &item, button, tx);
    }
    false
}

fn answer(s: &mut State, news: Box<News>, item: &AttentionItem, button: &str, tx: &mut Tx) {
    let n = button.parse::<usize>().ok();
    let Some((choice, _)) = n.and_then(|n| news.answers.get(n)) else {
        return;
    };
    let here = |s: &State| {
        let mut all = s.mission.store.map.attention.iter();
        all.any(|a| a.source_ref == item.source_ref)
    };
    if here(s) {
        queue::answer(s, &item.source_ref, choice, tx);
        return;
    }
    if live::hears(s, &news.who) {
        // The map is read as it changes and does not list it: it is over.
        let title = "That was answered already".to_string();
        post(s, title, news.title.clone(), Vec::new(), Target::One(news));
        return;
    }
    if let queue::Act::Send(request) = queue::act(item, choice) {
        live::remember(s, &news.who, vec![item.thread_id.clone()]);
        live::send(s, request);
    }
}

/// Nobody is told of a day before this hour.
const MORNING: u32 = 8;
/// How many days the person was reminded of are remembered.
const REMINDED: usize = 64;

/// Now and then, while the person is elsewhere: what is tomorrow, once, and
/// what is today when there was no telling it before.
pub(crate) fn remind(s: &mut State) {
    if in_front(s) || s.prefs.mission_presence == MissionPresenceMode::Quiet {
        return;
    }
    let now = chrono::DateTime::from_timestamp_millis(s.mission.now_ms()).unwrap_or_default();
    if chrono::Timelike::hour(&now.with_timezone(&chrono::Local)) < MORNING {
        return;
    }
    let id = |of: &ahead::Ahead| format!("{}: {}", of.ids[0], of.day);
    let mut due = ahead::all(s);
    due.retain(|x| x.days <= 1 && !s.prefs.mission_reminded.contains(&id(x)));
    let Some(first) = due.first() else {
        return;
    };
    let said: Vec<String> = due
        .iter()
        .map(|x| format!("{}, {}", x.what, x.profile))
        .collect();
    let (title, body) = match due.as_slice() {
        [one] => (format!("{}: {}", one.when(), one.what), one.profile.clone()),
        all if all.iter().all(|x| x.days == first.days) => {
            let things = phrase::capital(&phrase::count(all.len()));
            (format!("{things} things {}", first.told()), said.join("\n"))
        }
        _ => ("Today and tomorrow".to_string(), said.join("\n")),
    };
    let told: Vec<String> = due.iter().map(id).collect();
    desk::keep(s, |prefs| {
        prefs.mission_reminded.extend(told);
        let over = prefs.mission_reminded.len().saturating_sub(REMINDED);
        prefs.mission_reminded.drain(..over);
    });
    post(s, title, body, Vec::new(), Target::Calendar);
}

/// Nova's answer in `thread` came in while the person was elsewhere. `false`
/// when that is not Nova's thread.
pub(crate) fn nova_answered(s: &mut State, thread: &str, failed: bool, said: Option<&str>) -> bool {
    if !s.prefs.mission_home || s.mission.store.map.nova_thread_id.as_deref() != Some(thread) {
        return false;
    }
    let title = if failed {
        "Nova could not finish the answer"
    } else {
        "Nova answered"
    };
    let body = said.map(words::gist).unwrap_or_default();
    post(s, title.into(), body, Vec::new(), Target::Nova);
    true
}

/// Something the person asked for did not happen, and they are not looking.
pub(super) fn undone(s: &mut State, said: &str) {
    if s.workspace.window_active {
        return;
    }
    let (title, more) = words::told(said);
    post(s, title, more.unwrap_or_default(), Vec::new(), Target::Walk);
}

/// Tests: everything that waits has waited long enough.
#[cfg(test)]
pub(super) fn hurry(s: &mut State) {
    let now = Instant::now();
    let h = &mut s.mission.herald;
    h.unwritten.iter_mut().for_each(|u| u.until = now);
    h.notices.iter_mut().for_each(|n| n.until = now);
}
