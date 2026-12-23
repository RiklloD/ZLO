//! Mission control driven as the window drives it: the app's real view, poll
//! and keys over a fixture map. This file is what the tests share; each of
//! the others covers one thing a person does on the page.
//!
//! | File | What it covers |
//! |---|---|
//! | `rules.rs` | the store's own rules: reading, settling, stacking, hints |
//! | `travel.rs` | going places by press, key and `Space`, and coming back |
//! | `pulling.rs` | scroll, pinch and drag: the hand on the camera |
//! | `answering.rs` | decisions, and what may never be answered by a key |
//! | `speaking.rs` | the person's words: to Nova, a profile, a task |
//! | `desk.rs` | the left column: its five places and its foot |
//! | `panels.rs` | the sheet, the ledger, the drawer, one `Esc` at a time |
//! | `catching_up.rs` | `Space`, through everything that happened |
//! | `settling.rs` | work leaving the garden, and the way back |
//! | `keys.rs` | the sheet of keys, and that each of them works |
//! | `gateway.rs` | hints, Nova's hand on the screen, linked computers |
//! | `finding.rs` | sections, the keyboard's walk, the command menu |
//! | `first_day.rs` | setting ZLO up in the garden, and a garden nothing can answer in |
//! | `opening.rs` | the app opens: the lantern, the planets, then the words |
//! | `telling.rs` | system notifications while the window is in the back |
//! | `resting.rs` | no frames at rest, no view built in flight |
//! | `sizes.rs` | none to sixty profiles, small to very large windows |

mod afar;
mod ahead;
mod answering;
mod catching_up;
mod desk;
mod finding;
mod first_day;
mod gateway;
mod holding;
mod keys;
mod making;
mod opening;
mod panels;
mod pulling;
mod resting;
mod rules;
mod settling;
mod sizes;
mod speaking;
mod telling;
mod together;
mod travel;

use rune::{App, AppSpec, Env, Key, KeyEvent, Mods, Runtime};
use zlo_client::mission::{AttentionChoice, AttentionItem, AttentionKind, MissionMap};

use super::fixtures;
use super::live::Request;
use super::model::NodeId;
use crate::state::State;

const SIZE: (f32, f32) = (1280., 820.);
/// One frame of a 60 Hz screen.
const TICK: f64 = 1. / 60.;

/// The app's own headless runtime over a fixture: it lands commits no input
/// caused and captures keys, as the window does.
fn runtime(fill: impl FnOnce(&mut State)) -> Runtime<State> {
    sized(SIZE, fill)
}

fn sized(size: (f32, f32), fill: impl FnOnce(&mut State)) -> Runtime<State> {
    let app = App::new(AppSpec::new(
        "ZLO test",
        size,
        || unreachable!("tests build the state themselves"),
        crate::view,
    ))
    .on_key_capture(super::on_key_capture);
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    fill(&mut s);
    let mut rt = app
        .init(move || s)
        .headless_runtime(size, Env::new(true, 1.));
    rt.poll = Some(crate::poll);
    rt.on_key = Some(crate::on_key);
    rt.frame(0.);
    land(&mut rt);
    rt
}

/// Run frames until every spring has landed.
fn land(rt: &mut Runtime<State>) {
    frames(rt, 150);
}

fn frames(rt: &mut Runtime<State>, n: usize) {
    for _ in 0..n {
        rt.frame(TICK);
    }
}

fn key(rt: &mut Runtime<State>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(TICK);
}

fn typed(rt: &mut Runtime<State>, text: &str) {
    key(rt, Key::Text(text.into()));
}

fn command(rt: &mut Runtime<State>, c: char) {
    rt.key(KeyEvent {
        key: Key::Command(c),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(TICK);
}

fn shown(rt: &Runtime<State>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn rect(rt: &Runtime<State>, key: &str) -> [f32; 4] {
    rt.elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("{key} is on the page"))
        .rect
}

/// The middle of the element keyed `key`, in window points.
fn middle(rt: &Runtime<State>, key: &str) -> (f32, f32) {
    let [x, y, w, h] = rect(rt, key);
    (x + w / 2., y + h / 2.)
}

fn sent(rt: &Runtime<State>) -> &[Request] {
    &rt.state.mission.live.sent
}

fn focus(rt: &Runtime<State>) -> Option<&str> {
    rt.state.mission.focus.as_deref()
}

fn task(id: &str) -> NodeId {
    NodeId::Task(id.into())
}

fn project(id: &str) -> NodeId {
    NodeId::Project(id.into())
}

/// Change the map the page has and hand it back as the gateway's next one.
fn remap(rt: &mut Runtime<State>, change: impl FnOnce(&mut MissionMap) + 'static) {
    rt.update(|s, tx| {
        tx.animated();
        let mut map = s.mission.store.map.clone();
        map.revision += 1;
        change(&mut map);
        super::set_map(s, map);
    });
    rt.frame(TICK);
}

/// An approval on ZLO Mobile's push task, as the gateway lists one.
fn approval(source: &str) -> AttentionItem {
    let choice = |id: &str, label: &str| AttentionChoice {
        id: id.into(),
        label: label.into(),
        description: None,
        recommended: false,
    };
    AttentionItem {
        kind: AttentionKind::Approval,
        source_ref: source.into(),
        thread_id: "mob-push".into(),
        root_thread_id: "mob-rel".into(),
        profile_id: "mobile".into(),
        project_title: "Android 0.7 release".into(),
        task_title: Some("Push notifications".into()),
        subagent_title: None,
        tool_name: Some("shell".into()),
        question: "Run git push --force".into(),
        why: None,
        choices: vec![
            choice("approve_once", "Approve"),
            choice("always_allow", "Always allow"),
            choice("deny", "Decline"),
        ],
        nova_suggestion: None,
        raised_at: fixtures::NOW - 60_000,
        blocks: 0,
        seen_at: None,
        nudged_at: None,
        run_id: Some("run-push".into()),
        question_field_id: None,
        question_open: false,
        approval: Some(zlo_client::approval_prompt::ApprovalAsk {
            question: "Run this command?".into(),
            exactly: Some("git push --force".into()),
            change: None,
        }),
    }
}

/// The working day with `items` as all that waits on the person.
fn waiting(items: Vec<AttentionItem>) -> impl FnOnce(&mut State) {
    move |s| {
        let mut map = fixtures::day();
        map.attention = items;
        fixtures::scene(s, map);
    }
}

/// The working day with nothing waiting on the person.
fn calm(s: &mut State) {
    waiting(Vec::new())(s);
}
