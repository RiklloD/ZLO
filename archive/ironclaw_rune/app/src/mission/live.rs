//! The map's line to the gateway: the first read, the hint stream, every
//! change the person makes here, and the merge of linked computers.
//!
//! - **Read.** `mission.map` is fetched when the page opens on a ready
//!   connection, and again whenever a hint says structure, attention or an
//!   outcome changed, or a revision was skipped. Fetches are coalesced: at
//!   most one per source per [`gap`].
//! - **Stream.** One held subscription per connected computer while the page
//!   shows. An activity hint lands in place (the verb, the pulse) with no
//!   read at all. A dropped stream retries by itself and says nothing: the
//!   map keeps what it last knew.
//! - **Write.** Every change goes through [`send`] as a [`Request`]; a thread
//!   that runs on a linked computer is asked there. The store has already
//!   changed locally, so a reply only triggers the read that confirms it.
//! - **Peers.** Each linked computer's map is merged into this one
//!   (`model::merge`): the same profile is one seat, remote work carries its
//!   `runs_on`, and a computer that went away keeps its last nodes, dimmed.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use ironclaw_host_api::agent_plan::{QuestionAnswer, QuestionValue};
use rune::Tx;
use zlo_client::mission::{
    AttentionItem, MapEnvironment, MissionAttentionMarkRequest, MissionHintEvent, MissionHintKind,
    MissionKeepRequest, MissionLedgerPage, MissionLedgerRequest, MissionMap,
    MissionMarkReadRequest, MissionPresentAction, MissionPresentDirective, MissionSettleRequest,
    MissionStartRequest,
};
use zlo_client::{Backend, Client, ClientError, MissionEventStream, MissionStreamMessage};

use super::model::{self, NodeId};
use super::{phrase, talk};
use crate::state::{Conn, Page, State};

const FETCH_GAP: Duration = Duration::from_millis(250);
const FETCH_GAP_RESTING: Duration = Duration::from_secs(2);

/// How long a failed read waits for its next try, the first time and after.
const READ_AGAIN: Duration = Duration::from_secs(2);
const READ_AGAIN_LATER: Duration = Duration::from_secs(20);

/// What a gate is answered with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Approve { always: bool },
    Decline,
}

/// One thing asked of a gateway. Everything the map changes is one of these.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    MarkAttention(MissionAttentionMarkRequest),
    MarkRead(MissionMarkReadRequest),
    Settle(MissionSettleRequest),
    /// Something kept for the person, or no longer, on the computer `on`.
    Kept {
        on: Who,
        change: MissionKeepRequest,
    },
    /// A new project, on the computer `on`.
    Start {
        on: Who,
        start: MissionStartRequest,
    },
    /// Make sure Nova's thread exists, and show it.
    NovaThread,
    /// A message to Nova (its thread is made first if need be).
    NovaMessage(String),
    /// A page of the settled work one computer holds; `asked` numbers the
    /// query.
    Ledger {
        on: Who,
        request: MissionLedgerRequest,
        asked: u64,
    },
    /// An approval (native or CLI) or a sign-in, through the gate's command.
    ResolveGate {
        thread_id: String,
        run_id: String,
        gate_ref: String,
        decision: Decision,
    },
    /// A question, answered with one of its options (by its label) or in the
    /// person's own words; the form's field id is the attention item's.
    AnswerQuestion {
        thread_id: String,
        run_id: String,
        call_id: String,
        field_id: String,
        value: QuestionValue,
    },
    /// "Keep": pin a project to the map, or let it go.
    Keep {
        thread_id: String,
        keep: bool,
    },
    /// A secret or link request, declined (its value is typed in the sheet).
    DeclineAgentAsk {
        request_id: String,
    },
    /// "Retry check" on a failed goal check.
    RunGoalCheck {
        thread_id: String,
        revision: u64,
    },
    /// Continue or retry a broken turn.
    Continue {
        thread_id: String,
        run_id: Option<String>,
    },
    /// A message into a thread from the bar.
    Message {
        /// The gateway takes one id once, however often it is sent.
        id: String,
        thread_id: String,
        text: String,
    },
}

impl Request {
    /// The thread the request is about, which decides the computer asked.
    fn thread(&self) -> Option<&str> {
        match self {
            Self::MarkRead(r) => Some(&r.thread_id),
            Self::Settle(r) => r.thread_ids.first().map(String::as_str),
            Self::ResolveGate { thread_id, .. }
            | Self::AnswerQuestion { thread_id, .. }
            | Self::Keep { thread_id, .. }
            | Self::RunGoalCheck { thread_id, .. }
            | Self::Continue { thread_id, .. }
            | Self::Message { thread_id, .. } => Some(thread_id),
            _ => None,
        }
    }

    /// The thing that waits on the person (its source ref) this answers.
    pub(super) fn answers(&self) -> Option<&str> {
        match self {
            Self::MarkAttention(mark) => Some(&mark.source_ref),
            Self::ResolveGate { gate_ref, .. } => Some(gate_ref),
            Self::AnswerQuestion { call_id, .. } => Some(call_id),
            Self::DeclineAgentAsk { request_id } => Some(request_id),
            _ => None,
        }
    }
}

/// One computer's stream and reads.
#[derive(Default)]
struct Source {
    /// Dropping it ends the subscription.
    stream: Option<MissionEventStream>,
    /// The connection the stream was opened on.
    generation: u64,
    /// The gateway has no mission routes: not asked again on this connection.
    unsupported: bool,
    fetching: bool,
    /// A hint arrived while a read was out: read once more when it lands.
    stale: bool,
    fetched: Option<Instant>,
    /// A coalesced read waits until then.
    due: Option<Instant>,
    /// Reads, numbered as asked, and the newest one taken.
    asked: u64,
    taken: u64,
    map: Option<MissionMap>,
    label: String,
    /// The last hint's revision, to notice a skipped one.
    revision: u64,
    /// A linked computer that is not connected now: its nodes draw dimmed.
    gone: bool,
    /// When its map was last put down (`kept`).
    kept: Option<Instant>,
    /// Reads that failed in a row.
    failed: u32,
}

impl Source {
    /// A new connection starts over: a read still out on the old one never
    /// lands. What a linked computer last showed stays; the one in use may
    /// be another one now, and says so itself.
    fn renew(&mut self, generation: u64, linked: bool) {
        *self = Self {
            generation,
            label: std::mem::take(&mut self.label),
            map: self.map.take().filter(|_| linked),
            ..Self::default()
        };
    }
}

/// `None` is the computer in use; `Some(key)` a linked one.
pub(super) type Who = Option<String>;

#[derive(Default)]
pub struct Live {
    sources: BTreeMap<Who, Source>,
    /// Why this computer's map cannot be read, in plain words, once a second
    /// try has failed too.
    pub(super) trouble: Option<String>,
    /// Threads seen on a linked computer that the map does not list (settled
    /// ones), and which computer that is.
    elsewhere: HashMap<String, String>,
    /// Read marks for a computer that was away, sent once its map is read
    /// again.
    owed: Vec<(Who, Request)>,
    /// What the sources were last reconciled against.
    synced: Option<u64>,
    /// Every request, in order (tests read it; a fixture sends nothing).
    #[cfg(test)]
    pub sent: Vec<Request>,
}

impl Live {
    pub(super) fn trouble(&self) -> Option<&str> {
        self.trouble.as_deref()
    }
}

fn source_of<'a>(s: &'a mut State, who: &Who) -> &'a mut Source {
    s.mission.live.sources.entry(who.clone()).or_default()
}

/// Whether the streams should be open: the page shows on a ready connection.
/// Beside another window, or watched with the hands off, it is as live as
/// under them: that is what it is for, and Nova may be about to show a place.
/// With the whole window in the back it listens from any page, to tell of
/// what happens (`herald.rs`).
fn listening(s: &State) -> bool {
    let told = s.prefs.mission_home && !crate::workspace::window_active(s);
    // Words that wait for a computer need to hear it come back.
    let holds = !s.prefs.mission_held.is_empty();
    (s.page == Page::Mission || told || holds)
        && !s.fixture
        && matches!(s.conn, Conn::Ready)
        && s.rt.backend.is_some()
}

/// What `who`'s own map last said.
pub(super) fn map_of<'a>(s: &'a State, who: &Who) -> Option<&'a MissionMap> {
    s.mission.live.sources.get(who)?.map.as_ref()
}

/// Every computer there is a map of.
pub(super) fn sources(s: &State) -> Vec<Who> {
    s.mission.live.sources.keys().cloned().collect()
}

/// Whether `who`'s map is read as it changes.
pub(super) fn hears(s: &State, who: &Who) -> bool {
    let source = s.mission.live.sources.get(who);
    source.is_some_and(|x| x.stream.is_some() && x.map.is_some() && !x.gone)
}

/// The least time between two reads of one computer's map, longer while
/// nobody has a hand on it.
fn gap(s: &State) -> Duration {
    if crate::workspace::window_active(s) && !crate::design::look::saving(s) {
        FETCH_GAP
    } else {
        FETCH_GAP_RESTING
    }
}

fn fingerprint(s: &State, on: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    on.hash(&mut h);
    if on {
        s.remote.tag.environment.hash(&mut h);
        s.remote.tag.generation.0.hash(&mut h);
        for (key, generation, _) in crate::remote::peers::stream_targets(s) {
            (key, generation.0).hash(&mut h);
        }
        // One that joins the list while it is away has a kept map to show.
        crate::remote::peers::list(s).len().hash(&mut h);
    }
    h.finish()
}

/// Open the streams that should be open and close the rest. Called from the
/// map's poll before every frame; with nothing moved it is one hash.
pub fn sync(s: &mut State, tx: &mut Tx) -> bool {
    if s.fixture {
        return false;
    }
    let on = listening(s);
    let seen = fingerprint(s, on);
    if s.mission.live.synced == Some(seen) {
        return run_due(s, tx);
    }
    s.mission.live.synced = Some(seen);
    if !on {
        // Another page, or no connection: nothing is held. What was read
        // stays.
        for source in s.mission.live.sources.values_mut() {
            source.stream = None;
            source.due = None;
        }
        super::herald::rested(s);
        return false;
    }
    let mut wanted: Vec<(Who, u64, Backend, String)> = Vec::new();
    if let Some(backend) = s.rt.backend.as_ref() {
        let label = s.onboarding.computer.label();
        wanted.push((None, s.remote.tag.generation.0, backend.clone(), label));
    }
    for (key, generation, backend) in crate::remote::peers::stream_targets(s) {
        let label = crate::remote::peers::get(s, &key)
            .map(|p| p.computer.label())
            .unwrap_or_else(|| key.clone());
        wanted.push((Some(key), generation.0, backend, label));
    }
    // One that is linked no more, or is now the one in use, is no source of
    // its own: its work would stand in the garden twice.
    let known: Vec<Who> = s.mission.live.sources.keys().cloned().collect();
    let before = known.len();
    for who in known {
        if who
            .as_deref()
            .is_some_and(|key| crate::remote::peers::get(s, key).is_none())
        {
            s.mission.live.sources.remove(&who);
        }
    }
    let mut changed = s.mission.live.sources.len() != before;
    // One that is away as ZLO starts shows what it last did.
    let linked: Vec<(String, String)> = crate::remote::peers::list(s)
        .into_iter()
        .map(|p| (p.computer.key(), p.computer.label()))
        .collect();
    for (key, label) in linked {
        let who = Some(key);
        if s.mission.live.sources.contains_key(&who) {
            continue;
        }
        if let Some(map) = who.as_deref().and_then(super::kept::last) {
            let source = source_of(s, &who);
            source.label = label;
            source.map = Some(map);
            source.gone = true;
            changed = true;
        }
    }
    // A linked computer that went away keeps its map (drawn dimmed) and
    // loses its stream.
    for (who, source) in &mut s.mission.live.sources {
        let gone = !wanted.iter().any(|(w, ..)| w == who);
        if gone {
            source.stream = None;
            if let (false, Some(key), Some(map)) = (source.gone, who, &source.map) {
                super::kept::keep(key, map);
            }
        }
        changed |= std::mem::replace(&mut source.gone, gone) != gone;
    }
    for (who, generation, backend, label) in wanted {
        let source = source_of(s, &who);
        source.label = label;
        if source.generation != generation {
            source.renew(generation, who.is_some());
        }
        if source.stream.is_none() && !source.unsupported {
            open(s, who.clone(), generation, &backend);
            fetch(s, &who);
        }
    }
    if changed {
        remerge(s);
    }
    changed
}

fn open(s: &mut State, who: Who, generation: u64, backend: &Backend) {
    let (stream, mut messages) = backend.subscribe_mission();
    let delivery = s.rt.delivery();
    let asked = who.clone();
    // The forwarder ends with the stream and holds no backend.
    backend.spawn(move |_| async move {
        while let Some(message) = messages.recv().await {
            let who = asked.clone();
            delivery.deliver(move |s, tx| on_message(s, &who, generation, message, tx));
        }
    });
    source_of(s, &who).stream = Some(stream);
}

/// A stream message, on the UI thread. Returns whether the view changed.
fn on_message(
    s: &mut State,
    who: &Who,
    generation: u64,
    message: MissionStreamMessage,
    tx: &mut Tx,
) -> bool {
    if s.fixture {
        return false;
    }
    let source = source_of(s, who);
    // A replaced connection's last words.
    if source.generation != generation || source.stream.is_none() {
        return false;
    }
    match message {
        MissionStreamMessage::Hint(hint) => on_hint(s, who, &hint, tx),
        // Open (again): whatever changed while it was down is read now.
        // A drop in between shows nothing.
        MissionStreamMessage::Status(zlo_client::StreamStatus::Live) => {
            // A gateway that was restarted counts from the start again.
            source.revision = 0;
            schedule(s, who, tx);
            false
        }
        MissionStreamMessage::Status(_) => false,
        MissionStreamMessage::Unsupported => {
            tracing::debug!("this backend has no mission stream");
            source.stream = None;
            source.unsupported = true;
            false
        }
        MissionStreamMessage::Closed { reason } => {
            tracing::debug!(%reason, "mission stream refused");
            source.stream = None;
            source.unsupported = true;
            false
        }
    }
}

/// Take a hint from `who`. Activity lands in place; a presentation is
/// carried out; anything else, or a skipped revision, asks for a read.
pub fn on_hint(s: &mut State, who: &Who, hint: &MissionHintEvent, tx: &mut Tx) -> bool {
    let source = source_of(s, who);
    let gap = source.revision != 0 && hint.revision > source.revision.saturating_add(1);
    source.revision = source.revision.max(hint.revision);
    let mut changed = false;
    let mut refetch = gap;
    if who.is_none() {
        talk::overhear(s, hint);
        refetch |= super::apply_hint(s, hint);
    } else {
        // A linked computer's revisions are its own: only its verbs land.
        match hint.kind {
            MissionHintKind::Activity => {
                if let Some(verb) = &hint.live_verb {
                    s.mission.store.set_live_verb(verb);
                    super::pulse_for(s, &verb.thread_id);
                }
            }
            MissionHintKind::Present => {}
            _ => refetch = true,
        }
    }
    if hint.kind == MissionHintKind::Activity {
        changed |= hint.live_verb.is_some();
    }
    if hint.kind == MissionHintKind::Present
        && let Some(directive) = &hint.present
    {
        match directive.action {
            // Nova of the computer in use, not of every linked one: each
            // keeps what she was asked to leave herself.
            MissionPresentAction::HoldWords if who.is_none() => {
                super::held::leave(s, hint.revision, directive);
            }
            MissionPresentAction::HoldStart if who.is_none() => {
                super::held::leave_start(s, hint.revision, directive, tx);
            }
            _ => {
                let mut directive = directive.clone();
                // What another computer's Nova proposes is to start there.
                if let (Some(there), Some(start)) = (who, &mut directive.pending_start) {
                    start.computer.get_or_insert_with(|| there.clone());
                }
                present(s, &directive, tx);
            }
        }
        changed = true;
    }
    if refetch {
        schedule(s, who, tx);
    }
    changed
}

/// Carry out what Nova asked the screen to show. Navigation only: nothing
/// here answers anything, and a suggestion is kept for `Question` cards alone.
pub fn present(s: &mut State, directive: &MissionPresentDirective, tx: &mut Tx) {
    tx.animated();
    let node_for = |s: &State, thread_id: &str| {
        if s.mission.store.task(thread_id).is_some() {
            Some(NodeId::Task(thread_id.to_string()))
        } else {
            s.mission
                .store
                .locate(thread_id)
                .map(|(_, project)| NodeId::Project(project.project_id.clone()))
        }
    };
    let answers = talk::answers(s);
    match directive.action {
        MissionPresentAction::FlyToProfile => {
            if let Some(profile_id) = &directive.profile_id {
                if answers {
                    talk::led(s, Some(profile_id.clone()));
                }
                super::close_panels(s);
                super::focus_profile(s, profile_id);
            }
        }
        MissionPresentAction::FlyToProject => {
            let profile = directive.thread_id.as_ref().and_then(|thread_id| {
                s.mission.store.locate(thread_id).map(|(profile, project)| {
                    (profile.profile_id.clone(), project.project_id.clone())
                })
            });
            if let Some((profile_id, project_id)) = profile {
                if answers {
                    talk::led(s, Some(profile_id.clone()));
                }
                super::close_panels(s);
                super::focus_profile(s, &profile_id);
                s.mission.cursor = Some(NodeId::Project(project_id));
            }
        }
        MissionPresentAction::OpenSheet => {
            if let Some(id) = directive.thread_id.as_ref().and_then(|t| node_for(s, t)) {
                super::open_node(s, &id, tx);
            }
        }
        MissionPresentAction::SurfaceDecision => {
            let item = directive.attention_ref.as_ref().and_then(|source_ref| {
                s.mission
                    .store
                    .map
                    .attention
                    .iter()
                    .find(|a| &a.source_ref == source_ref)
                    .cloned()
            });
            if let Some(item) = item {
                // Nova's word on a question sits beside the agent's own; on
                // an approval, sign-in, secret or link it is dropped here.
                match &directive.nova_suggestion {
                    Some(choice) if !item.kind.forbids_preselect() => {
                        s.mission
                            .queue
                            .suggested
                            .insert(item.source_ref.clone(), choice.clone());
                    }
                    _ => {
                        s.mission.queue.suggested.remove(&item.source_ref);
                    }
                }
                s.mission.walked = Some(item.source_ref.clone());
                s.mission.queue.spot = None;
                s.mission.queue.surfaced = Some(item.source_ref);
            }
        }
        MissionPresentAction::OpenHistory => {
            let whose = directive.profile_id.as_deref();
            match directive.thread_id.as_deref() {
                Some(thread) => super::ledger::open_on(s, whose, thread, tx),
                None => super::ledger::open(s, whose, tx),
            }
        }
        MissionPresentAction::CatchUp => {
            super::round::set_out(s, tx);
        }
        MissionPresentAction::OpenPlace => {
            let place = directive.place.and_then(super::desk::Place::named);
            if let Some(place) = place {
                super::desk::show(s, place, tx);
            }
        }
        MissionPresentAction::OpenFile => {
            let (Some(thread), Some(path)) = (&directive.thread_id, &directive.file) else {
                return;
            };
            // Only what the garden itself says was made there; of work put
            // away, the history shows it.
            let made = node_for(s, thread).and_then(|id| super::made::of(s, &id));
            let file = made.and_then(|(_, made)| made.iter().find(|f| &f.path == path).cloned());
            match file {
                Some(file) => super::made::open(s, thread, &file, tx),
                None => {
                    let whose = directive.profile_id.as_deref();
                    super::ledger::open_on(s, whose, thread, tx);
                }
            }
        }
        MissionPresentAction::OpenChange => {
            let Some(thread) = &directive.thread_id else {
                return;
            };
            let id = node_for(s, thread);
            let changed = id.as_ref().and_then(|id| super::changes::of(s, id));
            match changed.map(|(thread, change)| (thread.to_string(), change)) {
                Some((thread, change)) => super::changes::open(s, &thread, change, tx),
                None => {
                    let whose = directive.profile_id.as_deref();
                    super::ledger::open_on(s, whose, thread, tx);
                }
            }
        }
        // What a newer gateway asks for and this app cannot do changes
        // nothing.
        MissionPresentAction::Unknown
        | MissionPresentAction::HoldWords
        | MissionPresentAction::HoldStart => {}
        MissionPresentAction::ConfirmStart => {
            if let Some(start) = &directive.pending_start {
                s.mission.queue.confirm = Some(super::queue::Confirm {
                    start: start.clone(),
                    message: directive.message.clone(),
                });
                super::queue::spot_on_start(s);
            }
        }
    }
    // A page Nova opened takes the talk's place: what it goes on to say
    // about it is read under the garden.
    let page = matches!(
        directive.action,
        MissionPresentAction::OpenSheet
            | MissionPresentAction::OpenFile
            | MissionPresentAction::OpenChange
            | MissionPresentAction::OpenHistory
    );
    if page && answers && super::queue::folded(s) {
        talk::led(s, s.mission.focus.clone());
    }
}

/// Ask for a read of `who`'s map, at most one per [`gap`].
fn schedule(s: &mut State, who: &Who, tx: &mut Tx) {
    let (now, gap) = (Instant::now(), gap(s));
    let source = source_of(s, who);
    if source.fetching {
        source.stale = true;
        return;
    }
    match source.fetched {
        Some(at) if now.saturating_duration_since(at) < gap => {
            let due = at + gap;
            if source.due.is_none() {
                source.due = Some(due);
                tx.wake_after(due.saturating_duration_since(now));
            }
        }
        _ => fetch(s, who),
    }
}

/// Run the reads whose wait is over.
fn run_due(s: &mut State, tx: &mut Tx) -> bool {
    let now = Instant::now();
    let due: Vec<Who> = s
        .mission
        .live
        .sources
        .iter()
        .filter(|(_, source)| source.due.is_some_and(|at| at <= now))
        .map(|(who, _)| who.clone())
        .collect();
    for who in due {
        source_of(s, &who).due = None;
        fetch(s, &who);
    }
    let _ = tx;
    false
}

/// Read the whole map again now (the page opened, a change was sent).
pub fn refetch(s: &mut State, tx: &mut Tx) {
    if s.fixture {
        return;
    }
    let whos: Vec<Who> = if s.mission.live.sources.is_empty() {
        vec![None]
    } else {
        s.mission.live.sources.keys().cloned().collect()
    };
    for who in whos {
        if source_of(s, &who).stream.is_some() || who.is_none() {
            schedule(s, &who, tx);
        }
    }
}

fn fetch(s: &mut State, who: &Who) {
    if s.fixture {
        return;
    }
    let source = source_of(s, who);
    if source.fetching {
        source.stale = true;
        return;
    }
    source.fetching = true;
    source.stale = false;
    source.fetched = Some(Instant::now());
    source.asked += 1;
    let asked = source.asked;
    let from = who.clone();
    let done = move |s: &mut State, result: Result<MissionMap, ClientError>, tx: &mut Tx| {
        let source = source_of(s, &from);
        source.fetching = false;
        let again = std::mem::take(&mut source.stale);
        source.failed = match &result {
            Ok(_) => 0,
            Err(_) => source.failed.saturating_add(1),
        };
        if result.is_ok() && from.is_none() && s.mission.live.trouble.take().is_some() {
            tx.animated();
        }
        let source = source_of(s, &from);
        match result {
            // An older read overtaken by a newer one changes nothing.
            Ok(map) if asked > source.taken => {
                source.taken = asked;
                source.revision = source.revision.max(map.revision);
                if let Some(key) = &from
                    && source
                        .kept
                        .is_none_or(|at| at.elapsed() > super::kept::EVERY)
                {
                    source.kept = Some(Instant::now());
                    super::kept::keep(key, &map);
                }
                source.map = Some(map);
                read_owed(s, &from);
                super::herald::heard(s, &from, tx);
                remerge(s);
                pay(s, &from);
                super::held::go_out(s, &from);
                if from.is_some() {
                    super::afar::read(s);
                }
            }
            Ok(_) => {}
            // The map keeps what it last knew and tries again by itself.
            // Nova says so only once that has failed too.
            Err(e) => {
                tracing::debug!(error = %e, "mission map not read");
                let wait = if source.failed == 1 {
                    READ_AGAIN
                } else {
                    READ_AGAIN_LATER
                };
                source.due = Some(Instant::now() + wait);
                let twice = source.failed > 1;
                tx.wake_after(wait);
                if twice && from.is_none() {
                    tx.animated();
                    s.mission.live.trouble = Some(phrase::unreadable(&e));
                }
            }
        }
        if again {
            schedule(s, &from, tx);
        }
    };
    match who {
        None => crate::jobs::run(s, "mission", |c| async move { c.mission_map().await }, done),
        Some(key) => crate::remote::peers::run(
            s,
            key,
            "mission",
            |c| async move { c.mission_map().await },
            done,
        ),
    }
}

/// Keep a read mark for `who`, which is away: the garden shows it read, and
/// its gateway hears of it later.
fn owe(s: &mut State, who: Who, mark: Request) {
    s.mission.live.owed.push((who.clone(), mark));
    read_owed(s, &who);
}

/// `who`'s map with what was read since it was last told.
fn read_owed(s: &mut State, who: &Who) {
    let now = s.mission.now_ms();
    let live = &mut s.mission.live;
    let Some(map) = live.sources.get_mut(who).and_then(|x| x.map.as_mut()) else {
        return;
    };
    for (_, mark) in live.owed.iter().filter(|(to, _)| to == who) {
        if let Request::MarkRead(mark) = mark {
            model::read_there(map, &mark.thread_id, now);
        }
    }
}

/// `who` answers again: the read marks made while it was away go out.
fn pay(s: &mut State, who: &Who) {
    let owed = std::mem::take(&mut s.mission.live.owed);
    let (due, later): (Vec<_>, Vec<_>) = owed.into_iter().partition(|(to, _)| to == who);
    s.mission.live.owed = later;
    for (_, request) in due {
        send(s, request);
    }
}

/// Put every computer's map together and hand it to the page.
fn remerge(s: &mut State) {
    let live = &s.mission.live;
    let Some(local) = live.sources.get(&None).and_then(|x| x.map.as_ref()) else {
        return;
    };
    let peers: Vec<(MapEnvironment, &MissionMap)> = live
        .sources
        .iter()
        .filter_map(|(who, source)| {
            let key = who.as_ref()?;
            Some((
                MapEnvironment {
                    environment_id: key.clone(),
                    label: source.label.clone(),
                    reachable: !source.gone,
                },
                source.map.as_ref()?,
            ))
        })
        .collect();
    let mut merged = model::merge(local, &peers);
    // The hints taken since it was read are in the count.
    let counted = live.sources.get(&None).map_or(0, |x| x.revision);
    merged.revision = merged.revision.max(counted);
    super::set_map(s, merged);
}

/// The linked computer a thread runs on, when it is not this one.
pub(super) fn runs_on(s: &State, thread_id: &str) -> Who {
    let store = &s.mission.store;
    let sources = &s.mission.live.sources;
    let known = |key: &String| {
        sources
            .contains_key(&Some(key.clone()))
            .then(|| key.clone())
    };
    if let Some(task) = store.task(thread_id) {
        return known(&task.runs_on.as_ref()?.environment_id);
    }
    if let Some((_, project)) = store.locate(thread_id) {
        return known(&project.runs_on.as_ref()?.environment_id);
    }
    known(s.mission.live.elsewhere.get(thread_id)?)
}

/// The computer that keeps the day `date_id`.
pub(super) fn of_date(s: &State, date_id: &str) -> Who {
    let has = |source: &Source| {
        let profiles = source.map.iter().flat_map(|map| &map.profiles);
        let mut dates = profiles.flat_map(|p| &p.dates);
        dates.any(|d| d.date_id == date_id)
    };
    let mut sources = s.mission.live.sources.iter();
    let found = sources.find(|(_, source)| has(source));
    found.and_then(|(who, _)| who.clone())
}

/// `who` keeps the word `id` no longer: it is off its map before that is read
/// again.
pub(super) fn forget_word(s: &mut State, who: &Who, id: &str) {
    let source = s.mission.live.sources.get_mut(who);
    let map = source.and_then(|source| source.map.as_mut());
    for profile in map.into_iter().flat_map(|map| &mut map.profiles) {
        profile.holds.retain(|w| w.id != id);
    }
}

/// Threads read from `who`'s history: what is asked of them goes there.
pub(super) fn remember(s: &mut State, who: &Who, threads: Vec<String>) {
    let elsewhere = &mut s.mission.live.elsewhere;
    for thread in threads {
        match who {
            Some(key) => elsewhere.insert(thread, key.clone()),
            None => elsewhere.remove(&thread),
        };
    }
}

/// What the linked computer `key` is called.
pub(super) fn label(s: &State, key: &str) -> Option<String> {
    let source = s.mission.live.sources.get(&Some(key.to_string()))?;
    Some(source.label.clone())
}

/// A computer a new project can go to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Place {
    pub who: Who,
    pub label: String,
    /// It does not answer now: the start waits for it.
    pub away: bool,
}

/// Where a project of `profile_id` can start: the computers that have that
/// profile, the one in use first. Empty while there is nothing to choose.
pub(super) fn places(s: &State, profile_id: &str) -> Vec<Place> {
    let sources = &s.mission.live.sources;
    let has = |x: &Source| {
        let map = x.map.as_ref();
        map.is_some_and(|m| m.profiles.iter().any(|p| p.profile_id == profile_id))
    };
    let mut linked: Vec<Place> = sources
        .iter()
        .filter(|(who, x)| who.is_some() && !x.unsupported && !x.label.is_empty() && has(x))
        .map(|(who, x)| Place {
            who: who.clone(),
            label: x.label.clone(),
            away: x.gone,
        })
        .collect();
    linked.sort_by(|a, b| a.label.cmp(&b.label));
    if !linked.is_empty() && sources.get(&None).is_none_or(has) {
        linked.insert(
            0,
            Place {
                who: None,
                label: s.onboarding.computer.label(),
                away: false,
            },
        );
    }
    linked
}

/// The computers to ask for something every one of them has a part of.
pub(super) fn answering(s: &State) -> Vec<Who> {
    let linked = s.mission.live.sources.iter();
    std::iter::once(None)
        .chain(
            linked
                .filter(|(who, x)| who.is_some() && !x.gone && !x.unsupported)
                .map(|(who, _)| who.clone()),
        )
        .collect()
}

/// The linked computers that do not answer now, by name: "fedora and Studio".
pub(super) fn missing(s: &State) -> Option<String> {
    let linked = s.mission.live.sources.iter();
    let names: Vec<&str> = linked
        .filter(|(who, x)| who.is_some() && x.gone && !x.label.is_empty())
        .map(|(_, x)| x.label.as_str())
        .collect();
    (!names.is_empty()).then(|| names.join(" and "))
}

/// Whether the linked computer `key` answers now.
pub(super) fn answers(s: &State, key: &str) -> bool {
    let source = s.mission.live.sources.get(&Some(key.to_string()));
    source.is_some_and(|x| !x.gone && x.map.is_some())
}

/// Whether `thread_id` runs on a linked computer that answers now.
pub(super) fn reaches(s: &State, thread_id: &str) -> bool {
    let who = runs_on(s, thread_id);
    who.is_some() && s.mission.live.sources.get(&who).is_some_and(|x| !x.gone)
}

/// Read the last turns of a thread on a linked computer, for its sheet.
pub(super) fn read_thread(s: &State, thread_id: String, asked: u64) {
    let who = runs_on(s, &thread_id);
    let id = thread_id.clone();
    ask(
        s,
        &who,
        move |c| async move { c.timeline(&id, LAST_TURNS).await },
        move |s, result, tx| {
            if super::afar::landed(s, &thread_id, asked, result) {
                tx.animated();
            }
        },
    );
}

/// Look `query` up in every computer's history, for the command menu.
pub(super) fn search_history(s: &State, query: String, asked: u64) {
    for who in answering(s) {
        let request = MissionLedgerRequest {
            profile_id: None,
            query: Some(query.clone()),
            cursor: None,
            limit: Some(12),
        };
        let from = who.clone();
        ask(
            s,
            &who,
            move |c| async move { c.mission_ledger(&request).await },
            move |s, result, _| match result {
                Ok(page) => {
                    let threads = page.rows.iter().map(|r| r.thread_id.clone()).collect();
                    remember(s, &from, threads);
                    super::command::found_there(s, asked, page.rows);
                }
                Err(e) => tracing::debug!(error = %e, "history not searched"),
            },
        );
    }
}

/// How many messages of a linked computer's thread its sheet reads.
const LAST_TURNS: u32 = 200;

/// The computer `request` goes to. What is asked may come from a helper's
/// thread, which the map does not list, or name no thread: its project says.
pub(super) fn asked_of(s: &State, request: &Request) -> Who {
    let store = &s.mission.store;
    let of = |is: &dyn Fn(&AttentionItem) -> bool| {
        let item = store.map.attention.iter().find(|a| is(a))?;
        runs_on(s, &item.root_thread_id)
    };
    match request {
        Request::Ledger { on, .. } | Request::Start { on, .. } | Request::Kept { on, .. } => {
            on.clone()
        }
        Request::DeclineAgentAsk { request_id } => of(&|a| &a.source_ref == request_id),
        Request::MarkAttention(mark) => of(&|a| a.source_ref == mark.source_ref),
        other => {
            let thread = other.thread()?;
            match runs_on(s, thread) {
                None if store.locate(thread).is_none() => of(&|a| a.thread_id == thread),
                on => on,
            }
        }
    }
}

/// Run `f` on the computer `who` names; `done` lands on the UI thread and is
/// dropped if that connection changed meanwhile.
pub(super) fn ask<F, Fut, T>(
    s: &State,
    who: &Who,
    f: F,
    done: impl FnOnce(&mut State, Result<T, ClientError>, &mut Tx) + Send + 'static,
) where
    F: FnOnce(Client) -> Fut,
    Fut: std::future::Future<Output = Result<T, ClientError>> + Send + 'static,
    T: Send + 'static,
{
    match who {
        None => crate::jobs::run(s, "mission", f, |s, result, tx| {
            let result = result.map_err(|e| {
                if crate::remote::backend_is_remote(s) {
                    e.from_computer(&s.onboarding.computer.label())
                } else {
                    e
                }
            });
            done(s, result, tx);
        }),
        Some(key) => {
            let there = who.clone();
            crate::remote::peers::run(s, key, "mission", f, move |s, result, tx| {
                let name = there.and_then(|key| label(s, &key));
                let result = result.map_err(|e| match name {
                    Some(name) => e.from_computer(&name),
                    None => e,
                });
                done(s, result, tx);
            });
        }
    }
}

/// What did not happen, when `request` is refused.
fn undone(request: &Request) -> &'static str {
    match request {
        Request::Start { .. } => "That didn't start.",
        Request::Settle(_) => "That didn't settle.",
        Request::ResolveGate { .. }
        | Request::AnswerQuestion { .. }
        | Request::DeclineAgentAsk { .. } => "Your answer didn't get through.",
        Request::Message { .. } => "Your words didn't get through.",
        _ => "That didn't go through.",
    }
}

/// A change went through (or did not): read what the gateway holds now. A
/// refusal is said once, in plain words, with the way to try again.
pub(super) fn settled<T>(
    s: &mut State,
    asked: Request,
    result: Result<T, ClientError>,
    tx: &mut Tx,
) -> Option<T> {
    let value = match result {
        Ok(value) => Some(value),
        // Read here while its computer is away: told when it is back.
        Err(e) if e.is_unanswered() && matches!(asked, Request::MarkRead(_)) => {
            tracing::debug!(error = %e, "read mark kept for later");
            let who = asked_of(s, &asked);
            owe(s, who, asked);
            return None;
        }
        Err(e) => {
            tracing::debug!(error = %e, "mission change refused");
            let words = format!("{} {}", undone(&asked), phrase::refusal(&e));
            let again = phrase::worth_retrying(&e).then_some(asked);
            super::refused(s, words, again, tx);
            None
        }
    };
    refetch(s, tx);
    value
}

/// Send one change to its gateway. In a fixture nothing leaves; tests read
/// what would have.
pub fn send(s: &mut State, request: Request) {
    #[cfg(test)]
    s.mission.live.sent.push(request.clone());
    if s.fixture {
        return;
    }
    let who = asked_of(s, &request);
    let asked = request.clone();
    let session = match &who {
        None => s.session.as_ref(),
        Some(key) => crate::remote::peers::get(s, key).and_then(|p| p.session.as_ref()),
    };
    let channel = session
        .and_then(|x| x.session_channel_extension_id.clone())
        .unwrap_or_default();
    match request {
        Request::MarkAttention(req) => ask(
            s,
            &who,
            move |c| async move { c.mission_mark_attention(&req).await },
            // A mark changes nothing the map has not already drawn.
            |_, result, _| {
                if let Err(e) = result {
                    tracing::debug!(error = %e, "attention mark not stored");
                }
            },
        ),
        Request::MarkRead(req) => ask(
            s,
            &who,
            move |c| async move { c.mission_mark_read(&req).await },
            move |s, result, tx| {
                settled(s, asked, result, tx);
            },
        ),
        Request::Settle(req) => ask(
            s,
            &who,
            move |c| async move { c.mission_settle(&req).await },
            move |s, result, tx| {
                settled(s, asked, result, tx);
            },
        ),
        Request::Kept { change, .. } => ask(
            s,
            &who,
            move |c| async move { c.mission_keep(&change).await },
            move |s, result, tx| {
                settled(s, asked, result, tx);
            },
        ),
        Request::Start { start: req, .. } => {
            let start = req.clone();
            let there = who.clone();
            ask(
                s,
                &who,
                move |c| async move { c.mission_start(&req).await },
                move |s, result, tx| {
                    let id = start.client_action_id.clone().unwrap_or_default();
                    let unanswered = result.as_ref().is_err_and(ClientError::is_unanswered);
                    if unanswered && let Some(computer) = &there {
                        // Its computer went away: the start waits for it.
                        tx.animated();
                        super::held::keep_start(s, computer.clone(), &start);
                        super::held::went(s, &there, &id, None);
                        return;
                    }
                    super::held::went(s, &there, &id, Some(result.is_ok()));
                    // The gateway wants the person's word first (a start
                    // Nova asked for): the card above the bar asks.
                    if let Some(reply) = settled(s, asked, result, tx)
                        && reply.needs_confirmation
                    {
                        tx.animated();
                        s.mission.queue.confirm = Some(super::queue::Confirm {
                            start: zlo_client::mission::MissionPendingStart {
                                profile_id: start.profile_id,
                                prompt: start.prompt,
                                goal: start.goal,
                                computer: there,
                            },
                            message: reply.confirmation_reason,
                        });
                        super::queue::spot_on_start(s);
                    }
                },
            );
        }
        Request::NovaThread => ask(
            s,
            &None,
            |c| async move { c.mission_nova_thread().await },
            |s, result, tx| match result {
                Ok(nova) => talk::arrived(s, nova.thread_id, tx),
                Err(e) => talk::unreachable(s, phrase::refusal(&e), tx),
            },
        ),
        Request::NovaMessage(text) => {
            let words = text.clone();
            ask(
                s,
                &None,
                move |c| async move {
                    let nova = c.mission_nova_thread().await?;
                    c.send_message(&channel, &nova.thread_id, &text, Vec::new())
                        .await
                        .map(|_| ())
                },
                move |s, result, tx| {
                    if let Err(e) = result {
                        talk::unsaid(s, words, phrase::refusal(&e), tx);
                    }
                },
            );
        }
        Request::Ledger {
            on,
            request,
            asked: number,
        } => {
            let more = request.cursor.is_some();
            ask(
                s,
                &who,
                move |c| async move { c.mission_ledger(&request).await },
                move |s, result: Result<MissionLedgerPage, ClientError>, tx| {
                    super::ledger::landed(s, &on, number, more, result);
                    super::ledger::bring(s, tx);
                },
            );
        }
        Request::ResolveGate {
            thread_id,
            run_id,
            gate_ref,
            decision,
        } => {
            let decision = match decision {
                Decision::Approve { always } => zlo_client::GateDecision::Approve { always },
                Decision::Decline => zlo_client::GateDecision::Decline,
            };
            ask(
                s,
                &who,
                move |c| async move {
                    c.resolve_gate(&thread_id, &run_id, &gate_ref, decision)
                        .await
                },
                move |s, result, tx| {
                    settled(s, asked, result, tx);
                },
            );
        }
        Request::Keep { thread_id, keep } => {
            let action = if keep {
                zlo_client::inbox::InboxAction::Pin
            } else {
                zlo_client::inbox::InboxAction::Unpin
            };
            ask(
                s,
                &who,
                move |c| async move { c.inbox_mutate(&thread_id, action, None).await },
                move |s, result, tx| {
                    settled(s, asked, result, tx);
                },
            );
        }
        Request::AnswerQuestion {
            thread_id,
            run_id,
            call_id,
            field_id,
            value,
        } => {
            let open = thread_id.clone();
            let gate_ref = question_gate_ref(&call_id);
            let answer = QuestionAnswer {
                values: [(field_id, value)].into(),
            };
            ask(
                s,
                &who,
                move |c| async move {
                    c.answer_question(&thread_id, &run_id, &gate_ref, Some(answer))
                        .await
                },
                move |s, result, tx| {
                    // The gate refused (the form changed, or was answered
                    // elsewhere): its sheet has the whole form.
                    if settled(s, asked, result, tx).is_none() {
                        let id = NodeId::Task(open.clone());
                        if s.mission.store.task(&open).is_some() {
                            super::open_node(s, &id, tx);
                        }
                    }
                },
            );
        }
        Request::DeclineAgentAsk { request_id } => ask(
            s,
            &who,
            move |c| async move {
                c.answer_agent_request(&request_id, &zlo_client::peer::AgentRequestAnswer::Decline)
                    .await
            },
            move |s, result, tx| {
                settled(s, asked, result, tx);
            },
        ),
        Request::RunGoalCheck {
            thread_id,
            revision,
        } => ask(
            s,
            &who,
            move |c| async move {
                c.goal_check_action(
                    &thread_id,
                    zlo_client::inbox::GoalCheckAction::RunNow,
                    revision,
                )
                .await
            },
            move |s, result, tx| {
                settled(s, asked, result, tx);
            },
        ),
        Request::Continue { thread_id, run_id } => ask(
            s,
            &who,
            move |c| async move {
                match run_id {
                    Some(run) => c.retry_run(&thread_id, &run).await.map(|_| ()),
                    // No run to retry (a restart cut it): the thread goes on
                    // from where it stopped.
                    None => c
                        .send_message(&channel, &thread_id, CONTINUE, Vec::new())
                        .await
                        .map(|_| ()),
                }
            },
            move |s, result, tx| {
                settled(s, asked, result, tx);
            },
        ),
        Request::Message {
            id,
            thread_id,
            text,
        } => {
            let there = who.clone();
            let (sent_as, words) = (id.clone(), text.clone());
            ask(
                s,
                &who,
                move |c| async move { c.send_words(&channel, &thread_id, &text, id).await },
                move |s, result, tx| {
                    let thread = asked.thread().unwrap_or_default().to_string();
                    super::afar::sent(s, &thread, result.as_ref().ok());
                    let unanswered = result.as_ref().is_err_and(ClientError::is_unanswered);
                    let arrived = (!unanswered).then_some(result.is_ok());
                    if unanswered && there.is_some() {
                        // Its computer went away: the words wait for it.
                        tx.animated();
                        super::held::keep(s, sent_as.clone(), &thread, words);
                        super::held::went(s, &there, &sent_as, None);
                        return;
                    }
                    super::held::went(s, &there, &sent_as, arrived);
                    settled(s, asked, result, tx);
                },
            );
        }
    }
}

/// What a thread cut by a restart is told.
const CONTINUE: &str = "Continue from where you stopped.";

/// The gate a question's attention item stands for. The item names the
/// parked `ask_user` call; a CLI's question is listed by its gate ref already.
fn question_gate_ref(call_id: &str) -> String {
    if call_id.starts_with("gate:") {
        call_id.to_string()
    } else {
        format!("gate:external_tool-{call_id}")
    }
}

/// A linked computer in a scene, as it was last seen.
pub(super) fn stand_in(s: &mut State, key: &str, label: &str, gone: bool, map: MissionMap) {
    let source = source_of(s, &Some(key.to_string()));
    source.label = label.to_string();
    source.map = Some(map);
    source.gone = gone;
    remerge(s);
}

/// Scenes: `map` is this computer's.
pub fn lay_out(s: &mut State, map: MissionMap) {
    source_of(s, &None).map = Some(map);
}

/// Tests: hand the page a map as a read of `who` would.
#[cfg(test)]
pub fn take(s: &mut State, who: Who, label: &str, reachable: bool, map: MissionMap) {
    let source = source_of(s, &who);
    source.label = label.to_string();
    source.map = Some(map);
    source.gone = !reachable;
    read_owed(s, &who);
    super::herald::heard(s, &who, &mut Tx::default());
    remerge(s);
    if reachable {
        pay(s, &who);
        super::held::go_out(s, &who);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Watched with the hands off, or from another window, the garden still
    /// hears what happens. On another page it does only while the whole
    /// window is in the back, to tell of it.
    #[test]
    fn the_line_is_open_while_the_page_shows() {
        let gateway =
            crate::test_gateway::Gateway::start(vec![crate::test_gateway::Answer::fail()]);
        let mut s = crate::chat::fixtures::test_state();
        s.fixture = false;
        s.conn = Conn::Ready;
        s.rt.backend = Some(gateway.backend());
        s.page = Page::Mission;
        crate::design::look::on_focus(&mut s, false, &mut Tx::default());
        s.workspace.window_active = false;
        sync(&mut s, &mut Tx::default());
        assert!(source_of(&mut s, &None).stream.is_some());
        assert_eq!(gap(&s), FETCH_GAP_RESTING);
        s.page = Page::Chat;
        sync(&mut s, &mut Tx::default());
        assert!(source_of(&mut s, &None).stream.is_some());
        s.workspace.window_active = true;
        sync(&mut s, &mut Tx::default());
        assert!(source_of(&mut s, &None).stream.is_none());
        s.workspace.window_active = false;
        s.prefs.mission_home = false;
        sync(&mut s, &mut Tx::default());
        assert!(source_of(&mut s, &None).stream.is_none(), "not their home");
    }

    /// The gateway's own notice of a run waits for the garden's words, and
    /// is posted as it is when the garden does not list the thread.
    #[test]
    fn a_notice_of_the_gateways_gives_way_to_the_gardens() {
        let gateway =
            crate::test_gateway::Gateway::start(vec![crate::test_gateway::Answer::fail()]);
        let mut s = crate::chat::fixtures::test_state();
        s.fixture = false;
        s.conn = Conn::Ready;
        s.rt.backend = Some(gateway.backend());
        s.workspace.window_active = false;
        let notice = |id: &str, thread: &str, kind: &str| {
            serde_json::from_value(serde_json::json!({
                "id": id, "kind": kind, "severity": "info",
                "action": { "kind": "open_thread", "thread_id": thread },
                "thread_id": thread, "turn_run_id": null,
                "created_at": "2026-12-22T00:00:00Z", "updated_at": "2026-12-22T00:00:00Z",
                "read_at": null, "resolved_at": null
            }))
            .expect("a notice")
        };
        let ours = notice("n1", "zlo-map", "run_completed");
        assert!(
            !super::super::herald::takes(&mut s, None, &ours),
            "nothing is heard yet"
        );
        sync(&mut s, &mut Tx::default());
        take(&mut s, None, "Mac", true, super::super::fixtures::day());
        s.workspace.titles.remember("elsewhere", "Weekly digest");
        for item in [&ours, &notice("n2", "elsewhere", "run_completed")] {
            assert!(super::super::herald::takes(&mut s, None, item));
        }
        let failed = notice("n3", "elsewhere", "delivery_failed");
        assert!(!super::super::herald::takes(&mut s, None, &failed));
        super::super::herald::hurry(&mut s);
        let mut pump = crate::jobs::harness::Pump::install(&mut s);
        super::super::herald::poll(&mut s);
        let key = s.onboarding.computer.key();
        let posted = |s: &State, id: &str| {
            let tag = crate::alerts::notification_tag(&key, id);
            s.workspace.alerts.target_for(&tag).is_some()
        };
        let soon = Duration::from_secs(5);
        assert!(pump.until(&mut s, soon, |s| posted(s, "n2")));
        assert!(!posted(&s, "n1"), "the garden lists it");
    }

    #[test]
    fn a_new_connection_asks_again_and_keeps_only_a_linked_computers_map() {
        for linked in [true, false] {
            let mut source = Source {
                generation: 1,
                fetching: true,
                unsupported: true,
                revision: 900,
                label: "Fedora".into(),
                map: Some(MissionMap::default()),
                ..Source::default()
            };
            source.renew(2, linked);
            assert!(!source.fetching && !source.unsupported);
            assert_eq!((source.generation, source.revision), (2, 0));
            assert_eq!(source.label, "Fedora");
            assert_eq!(source.map.is_some(), linked);
        }
    }
}
