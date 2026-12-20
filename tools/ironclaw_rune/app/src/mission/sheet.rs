//! Getting sucked in: the sheet that opens over the map on a project, a
//! task or Nova. It is not another chat: it hosts the thread's own
//! `ChatState` (the one the classic view shows) in a **brief** presentation.
//!
//! 1. Where it sits: the node's own mark, its profile and project, then
//!    the title, and one quiet line of state, time and place.
//! 2. If it needs the person: the question (`queue::card`), which then
//!    leads the sheet and the title steps back.
//! 3. One column: what the person asked, the outcome, the latest answer.
//!    No captions over the obvious, no boxes. No reasoning, no tool rows.
//! 4. The subagents, one line each.
//! 5. "Show the work" swaps the brief for the whole transcript in place;
//!    "Open full thread" leaves the map for the classic chat pane.
//!
//! The sheet is the node it came from: it unrolls from the node's side,
//! a thin tether runs from the node to its header's mark and follows the
//! camera ([`tether`]); on `Esc` the tether draws back into the node as
//! the sheet leaves. The ledger
//! opens the same way from its profile's core. `Esc` touches nothing about
//! the run. The camera moves the focused profile into what the sheet leaves
//! free (`mission::insets`).

use rune::{
    Color, Edge, Effect, El, LineCap, Path, Reveal, ScrollSpec, Shape, TextStyle, Transition, Tx,
    Vec2, col, el, row, text,
};
use rune_kit::Kit;
use zlo_client::mission::{MapEnvironment, MapProjectState, MapTaskState};
use zlo_client::orchestration::TaskStatus;
use zlo_client::transcript::Row;

use super::camera::HALF;
use super::model::NodeId;
use super::near::{elapsed, project_state_label, task_state_label};
use super::optics;
use super::queue::{self, Weight};
use crate::state::{Page, State};

pub const SHEET_W: f32 = 520.;

/// Type sizes in points for panels, index and titlebar. The decision
/// question is shared with Nova and sized in `queue`.
pub(super) mod scale {
    /// A sheet's or the ledger's title.
    pub const TITLE: f32 = 23.;
    /// A profile's name where it is the subject.
    pub const PROFILE: f32 = 18.;
    /// A profile's name in a list.
    pub const PROFILE_LIST: f32 = 16.;
    pub const PROJECT: f32 = 13.5;
    /// Task names and body text.
    pub const BODY: f32 = 12.5;
    /// Secondary lines and captions, always dim.
    pub const SECONDARY: f32 = 11.5;
}

/// The panels' side margin: the column the type hangs from.
pub(super) const GUTTER: f32 = 24.;
/// The header's first line (the mark, the place, the actions).
pub(super) const HEAD_TOP: f32 = 16.;
pub(super) const HEAD_ROW: f32 = 28.;
/// The highest the tether lands on the panel's edge: level with the
/// header's mark.
const MARK_Y: f32 = HEAD_TOP + HEAD_ROW / 2.;
const MARK_D: f32 = 12.;

/// The open sheet. The map node it stands on is `MissionState::selected`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sheet {
    /// The thread it shows; `None` while Nova's is being made.
    pub thread: Option<String>,
    pub title: String,
    pub nova: bool,
    /// "Show the work": the whole transcript instead of the brief.
    pub work: bool,
}

/// The sheet's width: beside the map, or all of it in a narrow window.
pub fn width(s: &State) -> f32 {
    let w = s.mission.camera.viewport[0];
    if covers(s) { w } else { SHEET_W.min(w * 0.46) }
}

/// A narrow window: the sheet covers the map and the bar stays.
pub fn covers(s: &State) -> bool {
    s.mission.camera.viewport[0] < super::INDEX_MIN_W
}

/// The room a side panel (sheet or ledger) takes from the map's right.
pub fn room(s: &State) -> f32 {
    let open = s.mission.sheet.is_some() || s.mission.ledger.is_some();
    if open && !covers(s) {
        width(s) + 12.
    } else {
        0.
    }
}

/// Make the thread's chat the open one without leaving the map.
fn host(s: &mut State, thread_id: &str) {
    if s.chat.as_ref().is_none_or(|c| c.thread_id != thread_id) {
        crate::workspace::open_thread(s, thread_id.to_string());
    }
    s.page = Page::Mission;
    if let Some(c) = s.chat.as_mut() {
        // The bar is the composer here.
        c.composer.focused = false;
    }
}

/// Open a thread's sheet. `remote`: it runs on a linked computer, whose
/// transcript this gateway does not hold, so the brief shows what the map
/// knows.
pub fn open(s: &mut State, thread_id: &str, title: String, remote: bool, tx: &mut Tx) {
    tx.animated();
    s.mission.ledger = None;
    s.mission.drawer = None;
    s.mission.sheet = Some(Sheet {
        thread: Some(thread_id.to_string()),
        title,
        nova: false,
        work: false,
    });
    if !remote {
        host(s, thread_id);
    }
}

/// Open Nova's thread in the sheet (`mod+n`, a press on its glyph). The
/// thread is made on first use; closing the sheet never stops Nova.
pub fn open_nova(s: &mut State, tx: &mut Tx) {
    tx.animated();
    let thread = s.mission.store.map.nova_thread_id.clone();
    s.mission.ledger = None;
    s.mission.drawer = None;
    s.mission.selected = None;
    s.mission.sheet = Some(Sheet {
        thread: thread.clone(),
        title: "Nova".into(),
        nova: true,
        work: true,
    });
    match thread {
        Some(thread_id) => host(s, &thread_id),
        None => super::live::send(s, super::live::Request::NovaThread),
    }
    super::refit(s, false);
}

/// Close the sheet. The run it showed is untouched.
pub fn close(s: &mut State) -> bool {
    if s.mission.sheet.take().is_none() {
        return false;
    }
    s.mission.selected = None;
    true
}

/// Leave the map for the thread's full chat: steer, queue, goal, files.
pub fn open_full(s: &mut State) {
    let Some(thread) = s.mission.sheet.as_ref().and_then(|x| x.thread.clone()) else {
        return;
    };
    close(s);
    super::open_thread(s, &thread);
}

/// Editorial heading for a list in the brief.
fn caption(s: &State, name: &str) -> El {
    text(name.to_string())
        .font(crate::design::display(15.))
        .color(s.palette.text_faint)
}

/// The ink a node wears on the map: amber while it needs the person, ice
/// while it works, mint for a result nobody has read, else plain.
pub(super) fn node_ink(s: &State, id: &NodeId) -> Color {
    let p = &s.palette;
    let store = &s.mission.store;
    match id {
        NodeId::Task(thread) => match store.task(thread).map(|t| t.state) {
            Some(MapTaskState::NeedsYou) => p.warning,
            Some(MapTaskState::Working) => optics::ice(p),
            Some(MapTaskState::NewResult) => optics::mint(p),
            Some(MapTaskState::Broken) => optics::coral(p),
            _ => p.text_muted,
        },
        NodeId::Project(project_id) => match store.project(project_id) {
            Some(x) if x.tasks.iter().any(|t| t.state == MapTaskState::NeedsYou) => p.warning,
            Some(x) => match x.state {
                MapProjectState::Open => optics::ice(p),
                MapProjectState::CompleteUnread => optics::mint(p),
                _ => p.text_muted,
            },
            None => p.text_muted,
        },
        NodeId::Profile(profile_id) => {
            match s
                .mission
                .placed
                .profiles
                .iter()
                .find(|pp| &pp.profile_id == profile_id)
            {
                Some(pp) if pp.needs > 0 => p.warning,
                Some(pp) if pp.working > 0 => optics::ice(p),
                Some(pp) if pp.fresh > 0 => optics::mint(p),
                _ => p.text_muted,
            }
        }
        _ => p.text_muted,
    }
}

/// The node's own mark, small: a task's bead, a project's ring, a
/// profile's core in its dial. The header of a panel wears the mark of the
/// node it came from, so the eye knows they are one object.
pub(super) fn node_mark(s: &State, id: &NodeId, d: f32) -> El {
    let p = &s.palette;
    let ink = node_ink(s, id);
    let disc = || el().size(d, d).radius(d / 2.);
    let mark = match id {
        NodeId::Task(thread) => match s.mission.store.task(thread).map(|t| t.state) {
            Some(MapTaskState::NeedsYou) => {
                optics::jewel(disc(), d, p, optics::Jewel::Saffron).outline(1., 1.5, ink)
            }
            Some(MapTaskState::NewResult) => optics::jewel(disc(), d, p, optics::Jewel::Jade),
            _ => optics::pin(disc(), d, ink),
        },
        NodeId::Project(project_id) => {
            let done = s.mission.store.project(project_id).is_some_and(|x| {
                matches!(
                    x.state,
                    MapProjectState::CompleteUnread | MapProjectState::CompleteRead
                )
            });
            let ring = disc()
                .fill(optics::ground(p))
                .gradient(ink.alpha(0.3), ink.alpha(0.04))
                .border(2., ink)
                .center();
            if done {
                let c = d * 0.4;
                ring.child(el().size(c, c).radius(c / 2.).fill(ink))
            } else {
                ring
            }
        }
        NodeId::Profile(profile_id) => {
            let c = d * 0.36;
            dial_mark(s, profile_id, d, ink.alpha(0.75))
                .center()
                .child(optics::pin(el().size(c, c).radius(c / 2.), c * 0.6, ink))
        }
        _ => disc().border(1., ink.alpha(0.6)),
    };
    el().size(d, d).center().a11y_hidden().inert().child(mark)
}

/// A profile's own dial (`shapes`), small, in a `d`-point box: the
/// silhouette it wears on the map, so a list or a panel names it the way
/// the map draws it.
pub(super) fn dial_mark(s: &State, profile_id: &str, d: f32, ink: Color) -> El {
    let dial = s
        .mission
        .placed
        .profiles
        .iter()
        .find(|pp| pp.profile_id == profile_id)
        .map(|pp| pp.dial)
        .unwrap_or(super::shapes::Dial::Halo);
    // Inner edge so that the widest dial's corners stay inside the box.
    let r = d / 2. / super::shapes::REACH - 0.5;
    el().size(d, d).shape(super::shapes::paint(
        Shape::new(),
        dial,
        [d / 2., d / 2.],
        r,
        ink,
        false,
    ))
}

/// The world point a panel is tied to: the open node (a sheet), or the
/// profile's core (the ledger). `None` for Nova's sheet, a hidden node, or
/// a narrow window, where the panel covers the map.
fn anchor(s: &State) -> Option<(NodeId, [f32; 2])> {
    if covers(s) {
        return None;
    }
    let m = &s.mission;
    let id = match (&m.sheet, &m.ledger) {
        (Some(sheet), _) if sheet.nova => return None,
        (Some(_), _) => m.selected.clone()?,
        (None, Some(ledger)) => NodeId::Profile(ledger.profile_id.clone()),
        (None, None) => return None,
    };
    let at = match &id {
        NodeId::Profile(profile_id) => m
            .placed
            .profiles
            .iter()
            .find(|pp| &pp.profile_id == profile_id)
            .map(|pp| pp.center)?,
        other => m
            .placed
            .profiles
            .iter()
            .find_map(|pp| super::card::position(pp, other))?,
    };
    Some((id, at))
}

/// How far from its node the tether starts: clear of the node's own ring.
fn clearance(id: &NodeId) -> f32 {
    match id {
        NodeId::Task(_) => super::near::TASK_D / 2. + 6.,
        NodeId::Project(_) => super::near::PROJECT_D / 2. + 7.,
        _ => 18.,
    }
}

const TETHER_EYE: &str = "mc-tether-eye";

/// The panel's tether to its node, as page-level siblings of the panel:
/// the canvas and the eye (an unseen element the camera moves exactly as it
/// moves the map, so its middle is always the node's place on screen; the
/// way Nova's sightline finds its node). It draws itself on from the node
/// as the panel unrolls, follows every pan and zoom with no commit, and
/// draws itself back in on `Esc`.
pub fn tether(s: &State) -> Vec<El> {
    let Some((id, world)) = anchor(s) else {
        return Vec::new();
    };
    let panel_key = panel_key(s);
    // A sheet's tether wears its node's ink; the ledger's is history, not
    // a call to act, so it is plain whatever the profile's state.
    let ink = match id {
        NodeId::Profile(_) => optics::brass(&s.palette),
        _ => node_ink(s, &id),
    };
    let start = clearance(&id);
    let eye = s.mission.camera.bind_twin(
        el().key(TETHER_EYE)
            .pin(Some(0.), Some(0.), None, None)
            .size(2. * (HALF + world[0]), 2. * (HALF + world[1]))
            .origin(0., 0.)
            .inert()
            .a11y_hidden(),
    );
    let canvas = el()
        .key("mc-tether")
        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
        .inert()
        .a11y_hidden()
        .transition(
            Transition::draw().springs(rune::SpringPair::with_exit_ratio(
                crate::design::motion::pop_spring(),
                0.7,
            )),
        )
        .shape_between([panel_key, TETHER_EYE.to_string()], move |frames, shape| {
            let Some([panel, eye]) = frames else {
                return shape;
            };
            let at = [eye[0] + eye[2] / 2., eye[1] + eye[3] / 2.];
            tether_shape(shape, at, panel, start, ink)
        });
    vec![canvas, eye]
}

/// The tether from the node at `at` to the panel's edge: it leaves the
/// node flat, bows once if it must and lands flat.
fn tether_shape(mut shape: Shape, at: [f32; 2], panel: [f32; 4], start: f32, ink: Color) -> Shape {
    // It lands on the panel's edge level with its node, so it reads as
    // one short line out of the node; never above the header's mark.
    let end = [
        panel[0],
        at[1].clamp(
            panel[1] + MARK_Y,
            (panel[1] + panel[3] - 28.).max(panel[1] + MARK_Y),
        ),
    ];
    let [dx, dy] = [end[0] - at[0], end[1] - at[1]];
    let len = (dx * dx + dy * dy).sqrt();
    if dx < start + 12. || len < 1. {
        // The node is under the panel, or right at its edge.
        return shape;
    }
    let from = [at[0] + dx / len * start, at[1] + dy / len * start];
    let run = end[0] - from[0];
    let c1 = [from[0] + run * 0.5, from[1]];
    let c2 = [end[0] - run * 0.5, end[1]];
    const STEPS: usize = 28;
    let mut last = from;
    for i in 1..=STEPS {
        let t = i as f32 / STEPS as f32;
        let next = bezier(from, c1, c2, end, t);
        // It comes up from a breath at the node to a line at the panel.
        let alpha = 0.16 + 0.46 * t;
        shape = shape.segment(last, next, 1., LineCap::Butt, ink.alpha(alpha));
        last = next;
    }
    // Where it lands, a socket on the panel's edge.
    shape.stroke_path(
        &Path::arc(end, 2.5, 0., std::f32::consts::TAU),
        1.5,
        LineCap::Round,
        ink.alpha(0.8),
    )
}

fn bezier(a: [f32; 2], c1: [f32; 2], c2: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    let u = 1. - t;
    let (w0, w1, w2, w3) = (u * u * u, 3. * u * u * t, 3. * u * t * t, t * t * t);
    [
        w0 * a[0] + w1 * c1[0] + w2 * c2[0] + w3 * b[0],
        w0 * a[1] + w1 * c1[1] + w2 * c2[1] + w3 * b[1],
    ]
}

/// The key of the open panel's frame.
fn panel_key(s: &State) -> String {
    match s.mission.sheet.as_ref() {
        Some(sheet) => match &sheet.thread {
            Some(thread) => format!("mc-sheet-{thread}"),
            None => "mc-sheet-nova".to_string(),
        },
        None => LEDGER_KEY.to_string(),
    }
}

pub(super) const LEDGER_KEY: &str = "mc-ledger-panel";

/// What the header and the brief read off the map for the open node.
struct Facts {
    project_id: Option<String>,
    place: String,
    state: String,
    state_ink: rune::Color,
    since: Option<i64>,
    branch: Option<String>,
    runs_on: Option<MapEnvironment>,
    outcome: Option<String>,
    goal: Option<String>,
    keep: bool,
    unread: bool,
    subagents: (u32, u32),
}

/// A result as the sheet's headline: what it states, in plain words. The
/// document itself is the thread below.
fn said(outcome: Option<&str>) -> Option<String> {
    outcome
        .map(super::words::gist)
        .filter(|found| !found.is_empty())
}

fn facts(s: &State, sheet: &Sheet) -> Facts {
    let p = &s.palette;
    let store = &s.mission.store;
    let thread = sheet.thread.as_deref().unwrap_or_default();
    let located = store.locate(thread);
    let task = store.task(thread);
    let mut f = Facts {
        project_id: located.map(|(_, project)| project.project_id.clone()),
        place: sheet.title.clone(),
        state: String::new(),
        state_ink: p.text_muted,
        since: None,
        branch: None,
        runs_on: None,
        outcome: None,
        goal: None,
        keep: false,
        unread: false,
        subagents: (0, 0),
    };
    let Some((profile, project)) = located else {
        return f;
    };
    f.keep = project.keep;
    f.goal = project.goal.as_ref().map(|g| g.objective.clone());
    f.unread = project.state == MapProjectState::CompleteUnread
        || project
            .tasks
            .iter()
            .any(|t| t.state == MapTaskState::NewResult);
    match task {
        Some(task) => {
            f.place = format!("{} › {}", profile.display_name, project.title);
            f.state = task_state_label(task.state).into();
            if task.state == MapTaskState::NeedsYou {
                f.state_ink = p.warning;
            }
            f.since = task.working_since;
            f.branch = task.worktree_branch.clone();
            f.runs_on = task.runs_on.clone();
            f.outcome = said(task.outcome.as_deref());
            f.subagents = (task.live_subagents, task.total_subagents);
        }
        None => {
            f.place = profile.display_name.clone();
            f.state = project_state_label(project.state).into();
            f.since = project.working_since;
            f.branch = project.worktree_branch.clone();
            f.runs_on = project.runs_on.clone();
            f.outcome = said(project.outcome.as_deref());
            f.subagents = (project.live_subagents, project.total_subagents);
        }
    }
    f
}

/// The header's first line: the node's mark, where it sits, and the few
/// actions. Shared by the sheet and the ledger, so both hang from one
/// column and land the tether on the same mark.
pub(super) fn head_row(s: &State, mark: Option<El>, place: String, actions: El) -> El {
    let p = &s.palette;
    let mut line = row().w_full().h(HEAD_ROW).gap(10.).center_y();
    if let Some(mark) = mark {
        line = line.child(mark);
    }
    line.child(
        el().grow(1.).min_w(0.).child(
            text(place)
                .font(TextStyle::new(11., 500.).mono())
                .color(p.text_faint)
                .truncate(),
        ),
    )
    .child(actions)
}

fn header(s: &State, sheet: &Sheet, f: &Facts, deciding: bool) -> El {
    let p = &s.palette;
    let mut actions = row().gap(2.).center_y();
    if let Some(project_id) = &f.project_id {
        let (keep, read, settle) = (project_id.clone(), project_id.clone(), project_id.clone());
        actions = actions.child(
            queue::button(
                s,
                "mc-sheet-keep".into(),
                if f.keep { "Kept" } else { "Keep" },
                Weight::Quiet,
            )
            .help("Keep on the map: it never settles or parks by itself")
            .on_press(move |s: &mut State| super::toggle_keep(s, &keep)),
        );
        if f.unread {
            actions = actions.child(
                queue::button(s, "mc-sheet-read".into(), "Mark read", Weight::Quiet)
                    .on_press(move |s: &mut State| super::mark_read(s, &read)),
            );
        }
        if s.mission.store.can_settle(project_id) {
            actions = actions.child(
                queue::button(s, "mc-sheet-settle".into(), "Settle", Weight::Quiet)
                    .help("Fold it into the profile's core  E")
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        tx.animated();
                        super::settle(s, &settle, tx);
                    }),
            );
        }
    }
    actions = actions.child(
        queue::button(s, "mc-sheet-close".into(), "Close", Weight::Quiet)
            .help("Close  Esc")
            .on_press(|s: &mut State, tx: &mut Tx| {
                tx.animated();
                super::back(s);
            }),
    );
    // On a decision the question leads; the title steps back to a name.
    let title = text(sheet.title.clone())
        .font(if deciding {
            crate::design::display(scale::PROFILE)
        } else {
            crate::design::display(scale::TITLE).tracking(-0.3)
        })
        .color(if deciding { p.text_muted } else { p.text })
        .wrap()
        .max_lines(2);
    let (mark, place) = if sheet.nova {
        (
            Some(super::nova::optic_mark(s, MARK_D + 4.)),
            "Across all profiles".to_string(),
        )
    } else {
        (
            s.mission
                .selected
                .as_ref()
                .map(|id| node_mark(s, id, MARK_D).key("mc-sheet-mark")),
            f.place.clone(),
        )
    };
    let mut head = col()
        .key("mc-sheet-head")
        .w_full()
        .pl(GUTTER)
        .pr(12.)
        .pt(HEAD_TOP)
        .pb(if deciding { 4. } else { 22. })
        .gap(8.)
        .child(head_row(s, mark, place, actions))
        .child(el().w_full().pr(GUTTER - 12.).child(title));
    if sheet.nova {
        head = head.pb(10.).child(
            el().w_full()
                .pr(GUTTER - 12.)
                .pt(6.)
                .child(el().w_full().h(1.).fill(optics::brass(p).alpha(0.24))),
        );
    } else if let Some(meta) = meta_line(s, f, deciding) {
        head = head.child(meta);
    }
    head
}

/// One quiet line under the title: state, how long, branch, where it runs.
/// Words, not chips; only "needs you" is amber.
fn meta_line(s: &State, f: &Facts, deciding: bool) -> Option<El> {
    let p = &s.palette;
    let mut words: Vec<(String, Color)> = Vec::new();
    // While the question shows, it says what the state would.
    if !f.state.is_empty() && !deciding {
        words.push((f.state.clone(), f.state_ink));
    }
    if let Some(since) = f.since {
        words.push((elapsed(since, s.mission.now_ms()), p.text_faint));
    }
    if let Some(branch) = &f.branch {
        words.push((branch.clone(), p.text_faint));
    }
    if let Some(env) = &f.runs_on {
        let line = if env.reachable {
            format!("on {}", env.label)
        } else {
            format!("on {}, unreachable", env.label)
        };
        words.push((line, p.text_faint));
    }
    if words.is_empty() {
        return None;
    }
    let mut line = row().key("mc-sheet-state").gap(6.).center_y();
    for (i, (word, ink)) in words.into_iter().enumerate() {
        if i > 0 {
            line = line.child(
                text("·")
                    .font(TextStyle::new(scale::SECONDARY, 400.))
                    .color(p.text_faint.alpha(0.6)),
            );
        }
        line = line.child(
            text(word)
                .font(TextStyle::new(scale::SECONDARY, 400.).mono())
                .color(ink)
                .truncate(),
        );
    }
    Some(line)
}

/// The subagents of the open thread, one line each: the Agents lanes' data
/// when the chat has it, else the counts the map carries.
fn subagents(s: &State, thread: &str, f: &Facts) -> Option<El> {
    let p = &s.palette;
    let tasks = crate::chat::chat_ref(s, thread)
        .map(|c| c.orchestration.tasks.as_slice())
        .unwrap_or_default();
    if tasks.is_empty() && f.subagents.1 == 0 {
        return None;
    }
    let mut strip = col()
        .key("mc-sheet-subs")
        .w_full()
        .gap(8.)
        .child(caption(s, "Subagents"));
    if tasks.is_empty() {
        let (live, total) = f.subagents;
        return Some(
            strip.child(
                text(format!(
                    "{live} working, {} finished",
                    total.saturating_sub(live)
                ))
                .font(TextStyle::new(scale::BODY, 400.))
                .color(p.text_muted),
            ),
        );
    }
    for task in tasks.iter().take(8) {
        let (word, ink) = match task.status {
            TaskStatus::Starting | TaskStatus::Running => ("working", optics::ice(p)),
            TaskStatus::Waiting | TaskStatus::WaitingChildren => ("waiting", p.warning),
            TaskStatus::Completed => ("done", p.text_faint),
            TaskStatus::Failed | TaskStatus::Interrupted => ("stopped", optics::coral(p)),
            TaskStatus::Cancelled | TaskStatus::Unknown => ("cancelled", p.text_faint),
        };
        strip = strip.child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .child(el().size(5., 5.).radius(2.5).fill(ink))
                .child(
                    el().grow(1.).min_w(0.).child(
                        text(task.title.clone())
                            .font(TextStyle::new(scale::BODY, 400.))
                            .color(p.text)
                            .truncate(),
                    ),
                )
                .child(
                    text(word)
                        .font(TextStyle::new(scale::SECONDARY, 400.))
                        .color(p.text_faint),
                ),
        );
    }
    if tasks.len() > 8 {
        strip = strip.child(
            text(format!("+ {} more", tasks.len() - 8))
                .font(TextStyle::new(scale::SECONDARY, 400.))
                .color(p.text_faint),
        );
    }
    Some(strip)
}

/// The brief: what needs the person, then one well-set column of what was
/// asked, what came of it and the latest answer.
fn brief(s: &State, sheet: &Sheet, f: &Facts, k: &Kit, inner: f32) -> El {
    let p = &s.palette;
    let thread = sheet.thread.as_deref().unwrap_or_default();
    let chat = crate::chat::chat_ref(s, thread);
    let rows = chat.map(|c| c.rows.as_slice()).unwrap_or_default();
    let asked = rows
        .iter()
        .rev()
        .find_map(|r| match r.as_ref() {
            Row::User { text, .. } => Some(text.clone()),
            _ => None,
        })
        .or_else(|| f.goal.clone());
    let answer = rows.iter().rev().find_map(|r| match r.as_ref() {
        Row::Assistant { key, text, .. } if !text.trim().is_empty() => Some((key, text)),
        _ => None,
    });
    let mut body = col().w_full().px(GUTTER).pb(28.).gap(28.);

    // What needs the person comes first, with room round it: the question
    // is the one thing on the sheet that asks for something.
    let waiting = waiting(s, thread);
    for stack in &waiting {
        body = body.child(
            el().key(format!(
                "mc-sheet-ask-{}",
                stack.first().map(|a| a.source_ref.as_str()).unwrap_or("")
            ))
            .w_full()
            .pt(10.)
            .pb(20.)
            .border_sides([0., 0., 1., 0.], optics::brass(p).alpha(0.23))
            .child(queue::card(s, stack, inner)),
        );
    }
    // What was asked, what came of it, the answer: one column, set as text.
    let mut story = col().key("mc-sheet-story").w_full().gap(14.);
    if let Some(asked) = asked {
        story = story.child(
            col()
                .key("mc-sheet-asked")
                .w_full()
                .pl(14.)
                .border_sides([0., 0., 0., 2.], optics::brass(p).alpha(0.92))
                .label("You asked")
                .child(
                    text(asked)
                        .font(TextStyle::new(13.5, 400.).lh(20.))
                        .color(p.text_muted)
                        .wrap()
                        .max_lines(5),
                ),
        );
    }
    if let Some(outcome) = &f.outcome {
        story = story.child(
            el().key("mc-sheet-outcome").w_full().child(
                text(outcome.clone())
                    .font(crate::design::display(17.).lh(21.))
                    .color(p.text)
                    .w_full()
                    .wrap()
                    .max_lines(6),
            ),
        );
    }
    match answer {
        Some((key, words)) => {
            story = story.child(
                el().key("mc-sheet-answer")
                    .w_full()
                    .child(crate::chat::answer_view(s, thread, key, words, k)),
            );
        }
        None if f.outcome.is_none() && waiting.is_empty() => {
            let line = match f.runs_on.as_ref() {
                Some(env) => format!("This runs on {}. Its transcript is there.", env.label),
                None if f.since.is_some() => "Working. Nothing to read yet.".to_string(),
                None => "Nothing to read yet.".to_string(),
            };
            story = story.child(
                text(line)
                    .font(TextStyle::new(scale::BODY, 400.))
                    .color(p.text_muted)
                    .wrap(),
            );
        }
        None => {}
    }
    body = body.child(story);
    if let Some(strip) = subagents(s, thread, f) {
        body = body.child(strip);
    }
    let mut foot = row().gap(6.).center_y();
    if chat.is_some() {
        foot = foot.child(
            queue::button(s, "mc-sheet-work".into(), "Show the work", Weight::Plain)
                .help("Every step and tool call, here")
                .on_press(|s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    if let Some(sheet) = s.mission.sheet.as_mut() {
                        sheet.work = true;
                    }
                }),
        );
    }
    // Idle work goes on when the person says so: it was never put away.
    let idle = s
        .mission
        .store
        .project(thread)
        .is_some_and(|p| p.state == MapProjectState::Parked);
    if idle {
        let lead = thread.to_string();
        foot = foot.child(
            queue::button(s, "mc-sheet-resume".into(), "Resume", Weight::Plain)
                .help("Tell it to go on")
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    super::live::send(
                        s,
                        super::live::Request::Continue {
                            thread_id: lead.clone(),
                            run_id: None,
                        },
                    );
                }),
        );
    }
    foot = foot.child(
        queue::button(s, "mc-sheet-full".into(), "Open full thread", Weight::Quiet)
            .help("The classic chat: steer, queue, goal, files, outputs")
            .on_press(open_full),
    );
    body.child(foot)
}

/// What needs the person on this thread, one stack per question.
fn waiting(s: &State, thread: &str) -> Vec<Vec<zlo_client::mission::AttentionItem>> {
    queue::stacks(s)
        .into_iter()
        .filter(|stack| {
            stack
                .iter()
                .any(|a| a.thread_id == thread || a.root_thread_id == thread)
        })
        .collect()
}

/// The quiet line at the foot of Nova's sheet: how to write to it.
fn nova_cue(s: &State) -> El {
    let p = &s.palette;
    let words = |w: &str| {
        text(w.to_string())
            .font(TextStyle::new(scale::SECONDARY, 400.))
            .color(p.text_faint)
    };
    let (key, action) = if s.mission.bar.input.focused {
        ("esc", "to close the editor")
    } else {
        ("/", "to write to Nova")
    };
    row()
        .key("mc-sheet-nova-cue")
        .w_full()
        .h(38.)
        .gap(6.)
        .center()
        .border_sides([1., 0., 0., 0.], optics::brass(p).alpha(0.24))
        .inert()
        .child(words("Press"))
        .child(super::nova::keycap(s, key))
        .child(words(action))
}

/// The frame both side panels (the sheet, the ledger) sit in: on the right
/// of the map, or over all of it in a narrow window (the bar stays).
///
/// Beside the map it unrolls from the edge nearest its node (or core),
/// nudged out of the node's direction, opaque all the way: a mask, not a
/// fade, so the map's names never show through its text while the stage
/// is still making room. It leaves opaque off the window's edge while its
/// tether draws back into the node.
pub fn panel(s: &State, key: &str, content: El) -> El {
    let p = &s.palette;
    let cover = covers(s);
    let springs = rune::SpringPair::with_exit_ratio(crate::design::motion::pop_spring(), 0.7);
    let transition = if cover {
        // Over the whole map the node is hidden: it comes up from the
        // window's right edge, all of it, and goes back there.
        Transition::offset(width(s) + 24., 0.)
    } else {
        // Where its node is on screen, once the camera rests.
        let left = s.mission.camera.viewport[0] - 10. - width(s);
        let pull = anchor(s)
            .map(|(_, world)| s.mission.camera.screen_of(world)[0] - left)
            .unwrap_or(-48.)
            .clamp(-56., -16.);
        let from = Effect {
            offset: Vec2::new(pull, 0.),
            reveal: Some(Reveal {
                // The masked side is the far one: it opens from the node's.
                edge: Edge::Leading,
                feather: 32.,
            }),
            ..Effect::IDENTITY
        };
        Transition {
            insertion: from,
            // Rune crossfades a masked removal in place (the map would show
            // through the text), so it leaves as it always has: opaque, off
            // the window's edge. The tether draws itself back into the node.
            removal: Effect {
                offset: Vec2::new(width(s) + 24., 0.),
                ..Effect::IDENTITY
            },
            ..Transition::identity()
        }
    }
    .springs(springs)
    // Every removal fades as it travels unless told not to: this one keeps
    // its ink until it is all but gone.
    .fade_last(0.01);
    let frame = super::optics::glass(col(), p)
        .key(key.to_string())
        .radius(if cover { 0. } else { 18. })
        .clip_rounded(if cover { 0. } else { 18. })
        .transition(transition)
        .role("group")
        .child(content);
    if cover {
        // Keep the folded mark and any open command above a full-width sheet.
        frame.pin(Some(0.), Some(super::nova::room(s, 0.)), Some(0.), Some(0.))
    } else {
        frame.pin(None, Some(10.), Some(10.), Some(10.)).w(width(s))
    }
}

pub fn view(s: &State, k: &Kit) -> Option<El> {
    let p = &s.palette;
    let sheet = s.mission.sheet.as_ref()?;
    let f = facts(s, sheet);
    let inner = width(s) - 2. * GUTTER;
    let chat = sheet
        .thread
        .as_deref()
        .and_then(|thread| crate::chat::chat_ref(s, thread));
    let deciding = !sheet.work
        && !sheet.nova
        && !waiting(s, sheet.thread.as_deref().unwrap_or_default()).is_empty();
    let body = match (sheet.work, chat) {
        // The whole transcript. The bar below is its composer.
        (true, Some(chat)) => {
            let mut whole = col().w_full().grow(1.).min_h(0.);
            if !sheet.nova {
                whole = whole.child(
                    row()
                        .px(GUTTER)
                        .pb(8.)
                        .gap(6.)
                        .child(
                            queue::button(
                                s,
                                "mc-sheet-brief".into(),
                                "Back to the brief",
                                Weight::Plain,
                            )
                            .on_press(|s: &mut State, tx: &mut Tx| {
                                tx.animated();
                                if let Some(sheet) = s.mission.sheet.as_mut() {
                                    sheet.work = false;
                                }
                            }),
                        )
                        .child(
                            queue::button(
                                s,
                                "mc-sheet-full".into(),
                                "Open full thread",
                                Weight::Quiet,
                            )
                            .on_press(open_full),
                        ),
                );
            }
            let whole = whole.child(
                el().key("mc-sheet-chat")
                    // The transcript brings sixteen points of its own.
                    .px(GUTTER - 16.)
                    .w_full()
                    .grow(1.)
                    .min_h(0.)
                    .child(crate::chat::transcript_view(s, chat, k)),
            );
            if sheet.nova {
                whole.child(nova_cue(s))
            } else {
                whole
            }
        }
        (true, None) if sheet.nova => col()
            .w_full()
            .grow(1.)
            .child(
                el().w_full().grow(1.).px(GUTTER).child(
                    text("Nova watches every profile and starts work where it belongs.")
                        .font(TextStyle::new(scale::BODY, 400.))
                        .color(p.text_muted)
                        .wrap(),
                ),
            )
            .child(nova_cue(s)),
        _ => col()
            .key("mc-sheet-scroll")
            .w_full()
            .grow(1.)
            .min_h(0.)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(brief(s, sheet, &f, k, inner)),
    };
    let content = col()
        .key("mc-sheet")
        .w_full()
        .h_full()
        .label(format!("Sheet: {}", sheet.title))
        .child(header(s, sheet, &f, deciding))
        .child(body);
    Some(panel(s, &panel_key(s), content))
}
