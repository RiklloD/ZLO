//! What is going on, everywhere: the right panel while nothing is selected.
//! One calm list in the order it matters: what waits on the person, what
//! broke, what has something new to read, what is running. A press flies to
//! where it is.

use rune::{Cursor, El, Tx, col, el, row, text};
use zlo_client::mission::{AttentionItem, AttentionKind, MapProjectState, MapTaskState};

use super::model::NodeId;
use super::pane::{self, Face, GUTTER, WORD_PAD};
use super::sky::Sign;
use super::{optics, queue, words};
use crate::state::State;

/// The planet at a row's start.
const BALL: f32 = 14.;

/// One thing going on.
pub(super) struct Thing {
    profile_id: String,
    profile: String,
    pub id: NodeId,
    pub title: String,
    said: Option<String>,
    since: Option<i64>,
    /// The question it stands for: a press goes to that one.
    ask: Option<AttentionItem>,
}

/// Everything going on, strongest first; a group with nothing in it is not
/// there.
pub(super) fn groups(s: &State) -> Vec<(Sign, Vec<Thing>)> {
    let map = &s.mission.store.map;
    let now = s.mission.now_ms();
    let (mut asks, mut broken) = (Vec::new(), Vec::new());
    for stack in queue::stacks(s) {
        let Some(first) = stack.first() else { continue };
        let stopped = first.kind == AttentionKind::Broken;
        let id = match s.mission.store.task(&first.thread_id) {
            Some(_) => NodeId::Task(first.thread_id.clone()),
            None => NodeId::Project(first.root_thread_id.clone()),
        };
        let thing = Thing {
            profile_id: first.profile_id.clone(),
            profile: super::profile_name(s, &first.profile_id).unwrap_or_default(),
            id,
            title: first
                .task_title
                .clone()
                .unwrap_or_else(|| first.project_title.clone()),
            said: Some(queue::headline(s, &stack)),
            since: stack.iter().map(|a| a.raised_at).min(),
            ask: Some(first.clone()),
        };
        if stopped { &mut broken } else { &mut asks }.push(thing);
    }
    let (mut news, mut busy) = (Vec::new(), Vec::new());
    for profile in &map.profiles {
        for project in &profile.projects {
            let thing = |id: NodeId, title: &str, said: Option<String>, since: Option<i64>| Thing {
                profile_id: profile.profile_id.clone(),
                profile: profile.display_name.clone(),
                id,
                title: title.to_string(),
                said,
                since,
                ask: None,
            };
            // A finished project speaks for its tasks.
            let finished = project.state == MapProjectState::CompleteUnread;
            if finished {
                news.push(thing(
                    NodeId::Project(project.project_id.clone()),
                    &project.title,
                    project.outcome.as_deref().map(words::brief),
                    Some(project.last_activity_at),
                ));
            }
            let working = project
                .tasks
                .iter()
                .any(|t| t.state == MapTaskState::Working);
            if !working
                && (project.working_since.is_some() || project.state == MapProjectState::Planning)
            {
                busy.push(thing(
                    NodeId::Project(project.project_id.clone()),
                    &project.title,
                    words::project_line(map, project, Sign::Working, now),
                    project.working_since,
                ));
            }
            for task in &project.tasks {
                let since = match task.state {
                    MapTaskState::Working => task.working_since,
                    _ => Some(task.last_activity_at),
                };
                let one = |said| {
                    thing(
                        NodeId::Task(task.thread_id.clone()),
                        &task.title,
                        said,
                        since,
                    )
                };
                let known = |list: &[Thing]| {
                    list.iter()
                        .any(|x| x.id == NodeId::Task(task.thread_id.clone()))
                };
                match task.state {
                    MapTaskState::NeedsYou if !known(&asks) => asks.push(one(None)),
                    MapTaskState::Broken if !known(&broken) => broken.push(one(None)),
                    MapTaskState::NewResult if !finished => {
                        news.push(one(words::task_line(map, task, now)));
                    }
                    MapTaskState::Working if !known(&asks) && !known(&broken) => {
                        busy.push(one(words::task_line(map, task, now)))
                    }
                    _ => {}
                }
            }
        }
    }
    // What has waited longest, what is freshest to read, what has run longest.
    asks.sort_by_key(|x| x.since);
    broken.sort_by_key(|x| std::cmp::Reverse(x.since));
    news.sort_by_key(|x| std::cmp::Reverse(x.since));
    busy.sort_by_key(|x| x.since.unwrap_or(i64::MAX));
    let all = [
        (Sign::Asks, asks),
        (Sign::Broken, broken),
        (Sign::News, news),
        (Sign::Working, busy),
    ];
    all.into_iter()
        .filter(|(_, list)| !list.is_empty())
        .collect()
}

fn heading(sign: Sign) -> &'static str {
    match sign {
        Sign::Asks => "Waiting on you",
        Sign::Broken => "Stopped",
        Sign::News => "New to read",
        Sign::Working | Sign::Still => "Working",
    }
}

fn line(s: &State, thing: Thing) -> El {
    let p = &s.palette;
    let since = thing.since.map(|x| words::span(x, s.mission.now_ms()));
    let spoken = [
        Some(&thing.title),
        Some(&thing.profile),
        thing.said.as_ref(),
    ]
    .into_iter()
    .flatten()
    .cloned()
    .collect::<Vec<_>>()
    .join(", ");
    let mut under = row()
        .w_full()
        .gap(7.)
        .child(text(thing.profile).font(optics::word()).color(p.text_muted));
    if let Some(said) = thing.said {
        under = under.child(
            el().shrink().min_w(0.).child(
                text(said)
                    .font(optics::line())
                    .color(p.text_muted)
                    .truncate(),
            ),
        );
    }
    let (id, ask) = (thing.id.clone(), thing.ask);
    row()
        .key(format!("mc-now-{}", thing.id.key()))
        .w_full()
        .px(WORD_PAD)
        .py(8.)
        .gap(12.)
        .items_start()
        .radius(optics::CONTROL_RADIUS + 2.)
        .hover_fill(optics::wash(p))
        .press_scale(crate::design::motion::press_card())
        .role("button")
        .cursor(Cursor::Pointer)
        .label(spoken)
        .on_press(move |s: &mut State, tx: &mut Tx| match &ask {
            Some(item) => super::go_to_attention(s, item, tx),
            None => super::open_node(s, &id, tx),
        })
        .child(
            el().pt((19. - BALL) / 2.)
                .child(pane::ball(s, &thing.profile_id, BALL)),
        )
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(2.)
                .child(
                    row()
                        .w_full()
                        .gap(12.)
                        .child(
                            el().grow(1.).min_w(0.).child(
                                text(thing.title)
                                    .font(optics::name())
                                    .color(p.text)
                                    .truncate(),
                            ),
                        )
                        .children(
                            since
                                .map(|x| text(x).font(optics::small().lh(19.)).color(p.text_faint)),
                        ),
                )
                .child(under),
        )
}

pub(super) fn view(s: &State) -> Face {
    let p = &s.palette;
    let groups = groups(s);
    let mut list = col()
        .key("mc-now-list")
        .w_full()
        .px(GUTTER - WORD_PAD)
        .pt(18.)
        .pb(20.)
        .gap(22.);
    if groups.is_empty() {
        list = list.child(
            text("Nothing waits on you, and nothing is running.")
                .font(optics::reading())
                .color(p.text_muted)
                .px(WORD_PAD)
                .wrap(),
        );
    }
    for (sign, things) in groups {
        list = list.child(
            col()
                .key(format!("mc-now-{sign:?}"))
                .w_full()
                .gap(4.)
                .role("group")
                .label(heading(sign))
                .child(
                    text(heading(sign))
                        .font(optics::word())
                        .color(match sign {
                            Sign::News => p.text_muted,
                            other => words::sign_ink(p, other),
                        })
                        .px(WORD_PAD),
                )
                .children(things.into_iter().map(|x| line(s, x))),
        );
    }
    let tall = pane::covers(s);
    let scroll = pane::scroll("mc-now-scroll", list);
    let body = col()
        .key("mc-now")
        .w_full()
        .shrink()
        .min_h(0.)
        .child(
            col().w_full().pl(GUTTER).pr(GUTTER - 8.).pt(16.).child(
                pane::head(
                    text("Now").font(optics::title()).color(p.text),
                    pane::close(s, "mc-now-close"),
                )
                .h(30.),
            ),
        )
        .child(scroll);
    Face {
        key: "now".into(),
        tall,
        body,
    }
}
