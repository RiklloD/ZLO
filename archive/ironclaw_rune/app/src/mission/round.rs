//! Catching up: one way through everything that happened, a press at a time.
//!
//! `Space` sets out. The camera goes to each thing that waits, stopped or
//! came in, and the foot of the garden says it in a sentence or two, large
//! enough to read at a glance. A decision is answered where it stands and
//! the round goes on by itself; a result is read as the person moves on. Any
//! of them opens whole, and closing it comes back here. At the end the
//! person is out in the garden again, and everything read on the way can be
//! put away in one press. Many results of one profile are one stop
//! (`together.rs`): after a week away the way is as short as after a day.
//!
//! What asks is drawn by `asking.rs` as always (only its place in line is
//! the round's); what came in, and the end, are drawn here.

use rune::{Align, El, TextStyle, Tx, row, text};
use zlo_client::mission::{
    AttentionKind, MAX_OUTCOME_CHARS, MadeFile, MapProfile, MapProject, MapProjectState,
    MapTaskState,
};

use super::asking::{self, PLATE_H, Weight};
use super::model::NodeId;
use super::{
    bar, changes, made, moves, nova, optics, phrase, pictures, queue, sheet, stage, talk, together,
    words,
};
use crate::chat::side::browser;
use crate::state::State;

/// New tasks of one project past this many are told as one.
const APART: usize = 3;
/// This many new results of one profile are one stop.
const MANY: usize = 5;
const FROM_H: f32 = 26.;
const OVER_PLATES: f32 = 16.;
const OVER_MORE: f32 = 5.;
const OVER_MOVES: f32 = 8.;

/// One place the round goes.
#[derive(Clone, Debug, PartialEq)]
enum Stop {
    /// A decision or a stopped turn, by its first item's source ref.
    Ask(String),
    /// A result nobody has read.
    News(NodeId),
    /// Many of one profile, told as one, the latest first.
    Many(String, Vec<NodeId>),
}

impl Stop {
    /// Whether this one tells the result of `id`.
    fn tells(&self, id: &NodeId) -> bool {
        match self {
            Stop::Ask(_) => false,
            Stop::News(at) => at == id,
            Stop::Many(_, ids) => ids.contains(id),
        }
    }
}

#[derive(Debug)]
pub struct Round {
    stops: Vec<Stop>,
    at: usize,
    /// Every stop was seen: the person is told so.
    over: bool,
    /// The projects read on the way.
    read: Vec<String>,
}

/// The new results of one project: itself once it is finished, else each
/// task that has one, or the project when they are many.
fn news_of(project: &MapProject) -> Vec<NodeId> {
    let whole = NodeId::Project(project.project_id.clone());
    if project.state == MapProjectState::CompleteUnread {
        return vec![whole];
    }
    let tasks: Vec<NodeId> = project
        .tasks
        .iter()
        .filter(|t| t.state == MapTaskState::NewResult)
        .map(|t| NodeId::Task(t.thread_id.clone()))
        .collect();
    if tasks.len() > APART {
        vec![whole]
    } else {
        tasks
    }
}

/// Where a round would go now: what waits on the person, then what stopped,
/// then what is new, planet by planet from the one they face.
fn stops(s: &State) -> Vec<Stop> {
    let m = &s.mission;
    let shown = |profile_id: &str| {
        let planet = m.sky.planet(profile_id);
        planet.is_some_and(|p| super::in_section(s, p.index))
    };
    let mut asks: Vec<_> = queue::stacks(s)
        .into_iter()
        .filter_map(|stack| stack.into_iter().next())
        .filter(|a| shown(&a.profile_id))
        .collect();
    asks.sort_by_key(|a| a.kind == AttentionKind::Broken);

    let mut ring: Vec<_> = m.sky.planets.iter().collect();
    ring.sort_by(|a, b| a.angle.total_cmp(&b.angle));
    let facing = m.focus.as_deref().or_else(|| m.rig.front());
    if let Some(at) = ring
        .iter()
        .position(|p| Some(p.profile_id.as_str()) == facing)
    {
        ring.rotate_left(at);
    }
    let news = ring
        .into_iter()
        .filter(|p| super::in_section(s, p.index))
        .filter_map(|p| m.store.map.profiles.get(p.index))
        .flat_map(|profile| {
            let mut projects: Vec<&MapProject> = profile.projects.iter().collect();
            projects.sort_by_key(|p| std::cmp::Reverse(p.last_activity_at));
            let ids: Vec<NodeId> = projects.into_iter().flat_map(news_of).collect();
            if ids.len() >= MANY {
                vec![Stop::Many(profile.profile_id.clone(), ids)]
            } else {
                ids.into_iter().map(Stop::News).collect()
            }
        });
    asks.into_iter()
        .map(|a| Stop::Ask(a.source_ref))
        .chain(news)
        .collect()
}

/// How many things a round would tell of.
pub(super) fn waiting(s: &State) -> usize {
    let each = |stop: &Stop| match stop {
        Stop::Many(_, ids) => ids.len(),
        _ => 1,
    };
    stops(s).iter().map(each).sum()
}

/// The round's line with what came in since: at its end, or with the many of
/// its profile while those are still ahead.
fn joined(s: &State, round: &Round) -> Vec<Stop> {
    let mut line = round.stops.clone();
    for stop in stops(s) {
        let (profile, ids) = match stop {
            Stop::Ask(_) if line.contains(&stop) => continue,
            Stop::News(id) if line.iter().any(|x| x.tells(&id)) => continue,
            Stop::Ask(_) | Stop::News(_) => {
                line.push(stop);
                continue;
            }
            Stop::Many(profile, ids) => (profile, ids),
        };
        let told = |id: &NodeId| line.iter().any(|x| x.tells(id));
        let new: Vec<NodeId> = ids.into_iter().filter(|id| !told(id)).collect();
        let ahead = line.iter_mut().skip(round.at + 1).find_map(|x| match x {
            Stop::Many(of, ids) if *of == profile => Some(ids),
            _ => None,
        });
        match ahead {
            Some(ids) => drop(ids.splice(0..0, new)),
            None if new.len() >= MANY => line.push(Stop::Many(profile, new)),
            None => line.extend(new.into_iter().map(Stop::News)),
        }
    }
    line
}

/// Whether a stop is still there to go to.
fn stands(s: &State, stop: &Stop) -> bool {
    let store = &s.mission.store;
    match stop {
        Stop::Ask(source_ref) => {
            let mut all = store.map.attention.iter();
            all.any(|a| &a.source_ref == source_ref)
        }
        Stop::News(NodeId::Project(id)) => store.project(id).is_some(),
        Stop::News(NodeId::Task(id)) => store.task(id).is_some(),
        Stop::News(_) => false,
        Stop::Many(_, ids) => ids.iter().any(|id| project_of(s, id).is_some()),
    }
}

fn here(s: &State) -> Option<&Stop> {
    let round = s.mission.round.as_ref().filter(|r| !r.over)?;
    round.stops.get(round.at)
}

/// The result the round is telling, while nothing covers it.
fn telling(s: &State) -> Option<&NodeId> {
    match here(s)? {
        Stop::News(id) => Some(id),
        Stop::Ask(_) | Stop::Many(..) => None,
    }
}

/// The many the round is telling as one: whose they are, and those still on
/// the map.
pub(super) fn gathered(s: &State) -> Option<(&str, Vec<&NodeId>)> {
    let Stop::Many(profile, ids) = here(s)? else {
        return None;
    };
    let there = ids.iter().filter(|id| project_of(s, id).is_some());
    Some((profile, there.collect()))
}

/// The same, for who asks what the person is looking at.
pub(super) fn told_of(s: &State) -> Option<NodeId> {
    telling(s).cloned()
}

/// Whether the foot of the garden is the round's own: a result, or its end.
pub(super) fn speaks(s: &State) -> bool {
    telling(s).is_some()
        || matches!(here(s), Some(Stop::Many(..)))
        || s.mission.round.as_ref().is_some_and(|r| r.over)
}

pub(super) fn going(s: &State) -> bool {
    s.mission.round.is_some()
}

/// Where the round is in what it still has to show: "3 of 9".
pub(super) fn place(s: &State) -> Option<(usize, usize)> {
    let round = s.mission.round.as_ref().filter(|r| !r.over)?;
    let there = |x: &&Stop| stands(s, x);
    // What came in meanwhile stands at the end of the line already.
    let n = joined(s, round).iter().filter(there).count();
    let before = round.stops.iter().take(round.at).filter(there).count();
    Some((before, n.max(before + 1)))
}

/// Set out, when they are not on the way already.
pub(super) fn set_out(s: &mut State, tx: &mut Tx) {
    if !going(s) || s.mission.round.as_ref().is_some_and(|r| r.over) {
        s.mission.round = None;
        next(s, tx);
    }
}

/// Set out, or go on to the next (`Space`).
pub fn next(s: &mut State, tx: &mut Tx) -> bool {
    if s.mission.round.as_ref().is_some_and(|r| r.over) {
        return end(s, tx);
    }
    if going(s) {
        // Reading one of them whole: that one is done with.
        let whole = sheet::close(s);
        if whole && gathered(s).is_some() {
            // The others are still to be looked at.
            stand(s, tx);
            return true;
        }
        return step(s, true, tx);
    }
    let stops = stops(s);
    if stops.is_empty() {
        super::say(s, "You are up to date.".into(), tx);
        return true;
    }
    talk::close(s);
    super::close_panels(s);
    s.mission.round = Some(Round {
        stops,
        at: 0,
        over: false,
        read: Vec::new(),
    });
    stand(s, tx);
    true
}

/// Go on to the next stop, or back to the one before. `false`: no round.
pub(super) fn step(s: &mut State, forward: bool, tx: &mut Tx) -> bool {
    let Some(round) = s.mission.round.as_ref() else {
        return false;
    };
    tx.animated();
    let (at, over, len) = (round.at, round.over, round.stops.len());
    if forward {
        match here(s).cloned() {
            Some(Stop::News(id)) => read(s, &id),
            Some(Stop::Many(_, ids)) => ids.iter().for_each(|id| read(s, id)),
            Some(Stop::Ask(_)) | None => {}
        }
        // What came in meanwhile goes to the end of the line.
        gather(s);
    }
    let Some(round) = s.mission.round.as_ref() else {
        return false;
    };
    let ahead = |i: &usize| stands(s, &round.stops[*i]);
    let to = match (forward, over) {
        (true, true) => return end(s, tx),
        (true, false) => (at + 1..round.stops.len()).find(ahead),
        (false, true) => (0..len).rev().find(ahead),
        (false, false) => (0..at).rev().find(ahead),
    };
    let Some(round) = s.mission.round.as_mut() else {
        return false;
    };
    match to {
        Some(to) => {
            round.at = to;
            round.over = false;
        }
        // Before the first there is nothing.
        None if !forward => return true,
        None => round.over = true,
    }
    stand(s, tx);
    true
}

/// Add what is new since the round set out.
fn gather(s: &mut State) {
    let line = s.mission.round.as_ref().map(|round| joined(s, round));
    if let (Some(round), Some(line)) = (s.mission.round.as_mut(), line) {
        round.stops = line;
    }
}

/// The person has seen the result of `id`.
fn read(s: &mut State, id: &NodeId) {
    let Some(project) = project_of(s, id).map(|(_, p)| p.project_id.clone()) else {
        return;
    };
    // Its other tasks may still be ahead: they are read one by one here, and
    // the project counts as read after its last.
    let Some(round) = s.mission.round.as_ref() else {
        return;
    };
    let its = |id: &NodeId| project_of(s, id).is_some_and(|(_, p)| p.project_id == project);
    let more = round.stops.iter().skip(round.at + 1).any(|x| match x {
        Stop::News(other) => its(other),
        Stop::Many(_, others) => others.iter().any(its),
        Stop::Ask(_) => false,
    });
    if more {
        return;
    }
    super::mark_read(s, &project);
    if let Some(round) = s.mission.round.as_mut()
        && !round.read.contains(&project)
    {
        round.read.push(project);
    }
}

fn project_of<'a>(s: &'a State, id: &NodeId) -> Option<(&'a MapProfile, &'a MapProject)> {
    let store = &s.mission.store;
    match id {
        NodeId::Project(id) => {
            let mut all = store.map.profiles.iter();
            all.find_map(|x| {
                let mut projects = x.projects.iter();
                Some((x, projects.find(|p| &p.project_id == id)?))
            })
        }
        NodeId::Task(id) => store.locate(id),
        _ => None,
    }
}

/// Take the camera to where the round is.
fn stand(s: &mut State, tx: &mut Tx) {
    tx.animated();
    let stop = here(s).cloned();
    let id = match &stop {
        Some(Stop::News(id)) => id.clone(),
        Some(Stop::Ask(source_ref)) => {
            let items = &s.mission.store.map.attention;
            let Some(item) = items.iter().find(|a| &a.source_ref == source_ref).cloned() else {
                return;
            };
            // `Enter` may take its recommendation, where the rules allow one.
            s.mission.walked = Some(item.source_ref.clone());
            queue::spot_on(s, &item.source_ref);
            let now = s.mission.now_ms();
            super::see(s, &item.source_ref, now);
            match s.mission.store.task(&item.thread_id) {
                Some(_) => NodeId::Task(item.thread_id),
                None => NodeId::Project(item.root_thread_id),
            }
        }
        Some(Stop::Many(profile_id, _)) => {
            go_to(s, profile_id);
            s.mission.cursor = None;
            s.mission.selected = None;
            return;
        }
        None => {
            let round = s.mission.round.take();
            super::overview(s);
            s.mission.round = round;
            return;
        }
    };
    let Some(profile_id) = project_of(s, &id).map(|(x, _)| x.profile_id.clone()) else {
        return;
    };
    go_to(s, &profile_id);
    s.mission.cursor = Some(id.clone());
    s.mission.selected = Some(id);
}

/// Stand before a profile with nothing over it.
fn go_to(s: &mut State, profile_id: &str) {
    super::reader::close(s);
    sheet::close(s);
    s.mission.ledger = None;
    s.mission.drawer = None;
    super::stand_at(s, profile_id);
    s.mission.hover = None;
}

/// A sheet opened from the round was closed: be where the round is.
pub(super) fn resume(s: &mut State, tx: &mut Tx) {
    if going(s) && s.mission.sheet.is_none() && s.mission.ledger.is_none() {
        stand(s, tx);
    }
}

/// What the round is at was answered, here or elsewhere, or is gone: go on.
pub(super) fn tidy(s: &mut State, tx: &mut Tx) -> bool {
    let gone = here(s).is_some_and(|stop| !stands(s, stop));
    // An answer just given stays up for its moment, and a sheet being read
    // is not pulled away.
    let reads = s.mission.sheet.is_some() || s.mission.reading.is_some();
    if !gone || s.mission.queue.held.is_some() || reads {
        return false;
    }
    step(s, true, tx)
}

/// Leave the round where it is, for the garden.
pub(super) fn end(s: &mut State, tx: &mut Tx) -> bool {
    if s.mission.round.take().is_none() {
        return false;
    }
    tx.animated();
    super::overview(s);
    true
}

/// Open what is being told, whole (`Enter`).
pub(super) fn open(s: &mut State, tx: &mut Tx) -> bool {
    if s.mission.round.as_ref().is_some_and(|r| r.over) {
        return finish(s, tx);
    }
    if gathered(s).is_some() {
        return one_by_one(s, tx);
    }
    let Some(id) = telling(s).cloned() else {
        return false;
    };
    super::open_node(s, &id, tx);
    true
}

/// Stop at each of the many after all.
pub(super) fn one_by_one(s: &mut State, tx: &mut Tx) -> bool {
    let Some(round) = s.mission.round.as_mut().filter(|r| !r.over) else {
        return false;
    };
    let Some(Stop::Many(_, ids)) = round.stops.get(round.at) else {
        return false;
    };
    let each: Vec<Stop> = ids.iter().cloned().map(Stop::News).collect();
    round.stops.splice(round.at..=round.at, each);
    stand(s, tx);
    // The first of them may be gone from the map by now.
    tidy(s, tx);
    true
}

/// A number key while many are told as one: that one, whole.
pub(super) fn take_number(s: &mut State, n: usize, tx: &mut Tx) -> bool {
    let Some((_, ids)) = gathered(s).filter(|_| s.mission.sheet.is_none()) else {
        return false;
    };
    let id = ids
        .get(n.wrapping_sub(1))
        .filter(|_| n <= together::rows(s, ids.len()));
    if let Some(id) = id.map(|id| (*id).clone()) {
        super::open_node(s, &id, tx);
    }
    true
}

/// Open it with the caret in its field (`/`).
pub(super) fn reply(s: &mut State, tx: &mut Tx) -> bool {
    telling(s).is_some() && open(s, tx) && sheet::write(s, "")
}

/// Put what is being told away and go on; at the end, everything read (`E`).
pub(super) fn put_away(s: &mut State, tx: &mut Tx) -> bool {
    if s.mission.round.as_ref().is_some_and(|r| r.over) {
        return finish(s, tx);
    }
    if let Some((_, ids)) = gathered(s) {
        let of = |id: &&NodeId| Some(project_of(s, id)?.1.project_id.clone());
        let mut projects: Vec<String> = ids.iter().filter_map(of).collect();
        projects.dedup();
        step(s, true, tx);
        projects.retain(|id| may_go(s, id));
        if !projects.is_empty() {
            super::settling::settle_these(s, &projects, tx);
        }
        return true;
    }
    let Some(id) = telling(s).cloned() else {
        return false;
    };
    let project = project_of(s, &id).map(|(_, p)| p.project_id.clone());
    step(s, true, tx);
    if let Some(project) = project.filter(|id| s.mission.store.can_settle(id)) {
        super::settle(s, &project, tx);
    }
    true
}

/// The projects read on the way that may be put away.
fn done_with(s: &State) -> Vec<String> {
    let Some(round) = s.mission.round.as_ref() else {
        return Vec::new();
    };
    let free = round.read.iter().filter(|id| may_go(s, id));
    free.cloned().collect()
}

/// Whether nothing holds a project on the map.
fn may_go(s: &State, project_id: &str) -> bool {
    let store = &s.mission.store;
    store.can_settle(project_id) && store.project(project_id).is_some_and(|p| !p.keep)
}

/// Put everything read away, and be done.
fn finish(s: &mut State, tx: &mut Tx) -> bool {
    let ids = done_with(s);
    end(s, tx);
    if !ids.is_empty() {
        super::settling::settle_these(s, &ids, tx);
    }
    true
}

// ---- Setting it -------------------------------------------------------------

/// What a stop says: whose it is and what it is called, the one thing to
/// know, and the rest of it.
struct Told {
    who: String,
    about: String,
    lead: String,
    /// There is no word of what came of it.
    silent: bool,
    more: Option<String>,
}

fn told(s: &State, id: &NodeId) -> Option<Told> {
    let (profile, project) = project_of(s, id)?;
    let now = s.mission.now_ms();
    let task = match id {
        NodeId::Task(id) => project.tasks.iter().find(|t| &t.thread_id == id),
        _ => None,
    };
    let (title, outcome, at) = match task {
        Some(t) => (&t.title, &t.outcome, t.last_activity_at),
        None => (&project.title, &project.outcome, project.last_activity_at),
    };
    let new = project
        .tasks
        .iter()
        .filter(|t| t.state == MapTaskState::NewResult)
        .count();
    // Several of its tasks told as one: how many comes first.
    let many = task.is_none() && project.state != MapProjectState::CompleteUnread && new > APART;
    let said = outcome.as_deref().map(words::told).unwrap_or_default();
    let (lead, more) = match said {
        _ if many => {
            let n = phrase::capital(&phrase::count(new));
            let names: Vec<&str> = project
                .tasks
                .iter()
                .filter(|t| t.state == MapTaskState::NewResult)
                .take(3)
                .map(|t| t.title.as_str())
                .collect();
            let rest = match new - names.len() {
                0 => String::new(),
                n => format!(" and {} more", phrase::count(n)),
            };
            (
                format!("{n} of its tasks are done."),
                Some(format!("{}{rest}.", names.join(", "))),
            )
        }
        (lead, more) if !lead.is_empty() => (lead, more),
        _ => (
            format!(
                "Finished {} ago, without a word on what came of it.",
                words::span(at, now)
            ),
            None,
        ),
    };
    let silent = !many
        && outcome
            .as_deref()
            .is_none_or(|x| words::told(x).0.is_empty());
    let on = match task {
        Some(t) => t.runs_on.as_ref(),
        None => project.runs_on.as_ref(),
    };
    let about = match on {
        Some(on) => format!("{title}, on {}", on.label),
        None => title.clone(),
    };
    Some(Told {
        who: profile.display_name.clone(),
        about,
        lead,
        silent,
        more,
    })
}

/// The first page a result points at, and what to call it: the thing itself
/// is one press away.
fn page(s: &State, id: &NodeId) -> Option<(String, String)> {
    let (_, project) = project_of(s, id)?;
    let (outcome, on) = match id {
        NodeId::Task(id) => {
            let task = project.tasks.iter().find(|t| &t.thread_id == id)?;
            (&task.outcome, &task.runs_on)
        }
        _ => (&project.outcome, &project.runs_on),
    };
    let text = outcome.as_deref()?;
    let url = browser::extract_urls(text).into_iter().find(|url| {
        // One that the end of a shortened outcome cut in two leads nowhere,
        // and another computer's own address is not this one's.
        let cut = text.ends_with(url.as_str()) && text.chars().count() + 4 >= MAX_OUTCOME_CHARS;
        !cut && (on.is_none() || !(url.contains("://localhost") || url.contains("://127.0.0.1")))
    })?;
    let (host, path) = browser::short_url_parts(&url);
    let parts: Vec<&str> = path.split('/').filter(|x| !x.is_empty()).collect();
    let name = match parts.as_slice() {
        [_, _, "pull", n, ..] if host == "github.com" => format!("PR {n}"),
        [_, _, "issues", n, ..] if host == "github.com" => format!("issue {n}"),
        [_, _, "commit", ..] if host == "github.com" => "the commit".into(),
        _ if host.chars().count() > 26 => "the page".into(),
        _ => host,
    };
    Some((name, url))
}

/// What there is to look at itself: the first document the result hands
/// over, else the first page it points at, else what it changed in the code.
fn shown(s: &State, id: &NodeId) -> Option<String> {
    let file = made::of(s, id).and_then(|(_, made)| made.first());
    file.map(|f| made::short(&f.name))
        .or_else(|| page(s, id).map(|(name, _)| name))
        .map(|name| format!("Open {name}"))
        .or_else(|| changes::of(s, id).map(|_| "See what changed".into()))
}

/// Open that (`O`).
pub(super) fn look(s: &mut State, tx: &mut Tx) -> bool {
    let made = telling(s).and_then(|id| made::of(s, id));
    if let Some((thread, file)) = made.and_then(|(t, made)| Some((t.to_string(), made.first()?))) {
        let file = file.clone();
        made::open(s, &thread, &file, tx);
        return true;
    }
    if let Some((_, url)) = telling(s).and_then(|id| page(s, id)) {
        super::desk::open_page(s, url, tx);
        return true;
    }
    let change = telling(s).and_then(|id| changes::of(s, id));
    let Some((thread, change)) = change.map(|(t, c)| (t.to_string(), c)) else {
        return false;
    };
    changes::open(s, &thread, change, tx);
    true
}

/// "Nothing else waits on you. Verpin and ZLO are still working."
fn closing(s: &State) -> Told {
    let m = &s.mission;
    let busy: Vec<&str> = m
        .sky
        .planets
        .iter()
        .filter(|p| p.tally.working > 0)
        .filter_map(|p| m.store.map.profiles.get(p.index))
        .map(|p| p.display_name.as_str())
        .collect();
    let working = match busy.as_slice() {
        [] => "Nothing is running.".to_string(),
        [one] => format!("{one} is still working."),
        [a, b] => format!("{a} and {b} are still working."),
        [a, b, rest @ ..] => {
            let n = phrase::count(rest.len());
            format!("{a}, {b} and {n} more are still working.")
        }
    };
    let asks = queue::stacks(s).len();
    let left = match asks {
        0 => "Nothing waits on you.".to_string(),
        1 => "One thing still waits on you.".to_string(),
        n => format!(
            "{} things still wait on you.",
            phrase::capital(&phrase::count(n))
        ),
    };
    Told {
        who: String::new(),
        about: String::new(),
        lead: "That's everything.".into(),
        silent: false,
        more: Some(format!("{left} {working}")),
    }
}

fn say(s: &State) -> Option<Told> {
    if let Some((profile_id, ids)) = gathered(s) {
        return all_told(s, profile_id, &ids);
    }
    match telling(s) {
        Some(id) => told(s, id),
        None => Some(closing(s)),
    }
}

/// Many of one profile: where it stands now, if that was written knowing of
/// them, else how many they are.
fn all_told(s: &State, profile_id: &str, ids: &[&NodeId]) -> Option<Told> {
    let mut profiles = s.mission.store.map.profiles.iter();
    let profile = profiles.find(|p| p.profile_id == profile_id)?;
    let last = ids.iter().filter_map(|id| Some(together::one(s, id)?.at));
    let last = last.max()?;
    let n = phrase::count(ids.len());
    let standing = profile.standing.as_ref().filter(|x| x.written_at >= last);
    let (about, lead) = match standing {
        Some(standing) => (format!("{n} results"), standing.text.clone()),
        None => (
            String::new(),
            format!("{} things are done.", phrase::capital(&n)),
        ),
    };
    Some(Told {
        who: profile.display_name.clone(),
        about,
        lead,
        silent: false,
        more: None,
    })
}

/// The line in large, for tests.
#[cfg(test)]
pub(super) fn lead(s: &State) -> Option<String> {
    say(s).map(|told| told.lead)
}

/// The lead's face: large, and smaller when it is long or the window low.
fn face(s: &State, words: &str, width: f32) -> TextStyle {
    let low = s.mission.size[1] < nova::LOW;
    if !low && phrase::lines(words, &optics::title(), width) <= 2 {
        optics::title()
    } else {
        optics::lead()
    }
}

const LEAD_LINES: usize = 3;
const MORE_LINES: usize = 3;

/// How much a picture of what was made may take of the caption, and what
/// stands between it and the words.
const PICTURE: [f32; 2] = [340., 200.];
const UNDER_PICTURE: f32 = 16.;
/// A window lower than this keeps its garden instead.
const ROOM_FOR_ONE: f32 = 700.;

/// The result being told and the next one: their pictures are read ahead.
pub(super) fn ahead(s: &State) -> Vec<NodeId> {
    let Some(round) = s.mission.round.as_ref().filter(|r| !r.over) else {
        return Vec::new();
    };
    let stops = round.stops.iter().skip(round.at);
    let news = stops.filter_map(|stop| match stop {
        Stop::News(id) => Some(id.clone()),
        Stop::Ask(_) | Stop::Many(..) => None,
    });
    news.take(2).collect()
}

/// What the result being told made, if its picture has room here.
fn pictured(s: &State) -> Option<(&str, &[MadeFile])> {
    if s.mission.size[1] < ROOM_FOR_ONE {
        return None;
    }
    made::of(s, telling(s)?)
}

/// How tall the caption stands.
pub(super) fn height(s: &State, width: f32) -> f32 {
    let Some(told) = say(s) else { return 0. };
    let picture = pictured(s).map_or(0., |(by, made)| pictures::height(s, by, made, PICTURE));
    let picture = if picture > 0. {
        picture + UNDER_PICTURE
    } else {
        0.
    };
    let font = face(s, &told.lead, width);
    let lead = phrase::lines(&told.lead, &font, width).min(LEAD_LINES) as f32 * font.line_height;
    let reading = optics::reading();
    let more = told.more.as_ref().map_or(0., |more| {
        let n = phrase::lines(more, &reading, width * 0.9).min(MORE_LINES);
        OVER_MORE + n as f32 * reading.line_height
    });
    let from = if told.who.is_empty() { 0. } else { FROM_H };
    let foot = asking::foot_height(s, place(s));
    let moves = telling(s).map_or(0., |id| moves::height(s, id));
    let moves = if moves > 0. { moves + OVER_MOVES } else { 0. };
    let each = gathered(s).map_or(0., |(_, ids)| OVER_MOVES + together::height(s, ids.len()));
    picture + from + lead + more + moves + each + OVER_PLATES + PLATE_H + foot
}

/// One thing to do about it: a plate, and the key that does the same.
fn act(
    s: &State,
    key: &str,
    label: String,
    hint: &str,
    weight: Weight,
    does: fn(&mut State, &mut Tx) -> bool,
) -> El {
    let p = &s.palette;
    let ink = match weight {
        Weight::Primary => p.bg.alpha(0.55),
        _ => p.text_faint,
    };
    let plate = asking::plate(s, key.to_string(), None, &label, None, weight);
    plate
        .child(text(hint.to_string()).font(optics::small()).color(ink))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            does(s, tx);
        })
}

/// The caption, top line first.
pub(super) fn view(s: &State, width: f32) -> Vec<El> {
    let p = &s.palette;
    let Some(told) = say(s) else {
        return Vec::new();
    };
    let many = gathered(s);
    let at = match (&many, telling(s)) {
        (Some((profile_id, _)), _) => format!("many-{profile_id}"),
        (None, Some(id)) => id.key(),
        (None, None) => "end".to_string(),
    };
    let mut out = Vec::new();
    if let Some((by, made)) = pictured(s) {
        let key = format!("mc-round-picture-{at}");
        let picture = pictures::view(s, &key, by, made, PICTURE);
        out.extend(picture.map(|x| nova::settling(x.mb(UNDER_PICTURE), 0)));
    }
    if !told.who.is_empty() {
        let line = asking::heading(s, told.who, told.about, width);
        out.push(nova::settling(line.key(format!("mc-round-from-{at}")), 0));
    }
    let font = face(s, &told.lead, width);
    let measure = phrase::balanced(&told.lead, &font, width);
    out.push(nova::settling(
        text(told.lead)
            .key(format!("mc-round-{at}"))
            .font(font)
            .color(if told.silent { p.text_muted } else { p.text })
            .max_w(measure)
            .align(Align::Center)
            .wrap_anywhere()
            .max_lines(LEAD_LINES),
        1,
    ));
    if let Some(more) = told.more {
        let font = optics::reading();
        let measure = phrase::balanced(&more, &font, width * 0.9);
        out.push(nova::settling(
            text(more)
                .key(format!("mc-round-more-{at}"))
                .mt(OVER_MORE)
                .font(font)
                .color(p.text_muted)
                .max_w(measure)
                .align(Align::Center)
                .wrap_anywhere()
                .max_lines(MORE_LINES),
            2,
        ));
    }
    if let Some(moves) = telling(s).and_then(|id| moves::view(s, id)) {
        out.push(nova::settling(moves.mt(OVER_MOVES).max_w(width), 2));
    }
    if let Some((_, ids)) = &many {
        let each = together::view(s, ids, width);
        out.push(nova::settling(each.mt(OVER_MOVES), 2));
    }
    let mut plates = row()
        .key(if at == "end" {
            "mc-round-end"
        } else {
            "mc-round-acts"
        })
        .mt(OVER_PLATES)
        .gap(8.)
        .center();
    let on = || {
        let label = "Next".into();
        act(s, "mc-round-next", label, "Space", Weight::Primary, next)
    };
    if many.is_some() {
        plates = plates
            .child(on())
            .child(act(
                s,
                "mc-round-open",
                "One by one".into(),
                "Enter",
                Weight::Plain,
                open,
            ))
            .child(act(
                s,
                "mc-round-away",
                "Put them away".into(),
                "E",
                Weight::Quiet,
                put_away,
            ));
    } else if let Some(id) = telling(s) {
        plates = plates.child(on());
        if let Some(label) = shown(s, id) {
            plates = plates.child(act(s, "mc-round-look", label, "O", Weight::Plain, look));
        }
        plates = plates
            .child(act(
                s,
                "mc-round-open",
                "Read it all".into(),
                "Enter",
                Weight::Plain,
                open,
            ))
            .child(act(
                s,
                "mc-round-reply",
                "Reply".into(),
                "/",
                Weight::Quiet,
                reply,
            ));
        if telling(s).is_some_and(|id| may_put_away(s, id)) {
            let label = "Put away".into();
            plates = plates.child(act(s, "mc-round-away", label, "E", Weight::Quiet, put_away));
        }
    } else {
        let n = done_with(s).len();
        if n > 0 {
            let label = match n {
                1 => "Put away the one you read".to_string(),
                n => format!("Put away the {} you read", phrase::count(n)),
            };
            plates = plates.child(act(
                s,
                "mc-round-away",
                label,
                "E",
                Weight::Primary,
                put_away,
            ));
        }
        let weight = if n > 0 { Weight::Quiet } else { Weight::Plain };
        plates = plates.child(act(
            s,
            "mc-round-done",
            "Done".into(),
            "Space",
            weight,
            next,
        ));
    }
    out.push(nova::settling(plates, 3));
    out.extend(asking::foot(s, place(s)).map(|foot| nova::settling(foot, 5)));
    out
}

/// Whether reading `id` leaves its project with nothing open: then it can go.
fn may_put_away(s: &State, id: &NodeId) -> bool {
    project_of(s, id).is_some_and(|(_, p)| {
        p.state == MapProjectState::CompleteUnread
            && p.tasks.iter().all(|t| {
                matches!(
                    t.state,
                    MapTaskState::Done | MapTaskState::Broken | MapTaskState::NewResult
                )
            })
    })
}

/// Whether the round has the keys: nothing lies over it.
pub(super) fn hears(s: &State) -> bool {
    going(s) && !queue::folded(s) && !talk::showing(s) && !s.mission.bar.commanding()
}

/// The person went somewhere by hand: the round is not dragged along.
pub(super) fn dropped(s: &mut State) {
    s.mission.round = None;
    stage::hand_over(s);
    bar::put_answer_away(s);
}
