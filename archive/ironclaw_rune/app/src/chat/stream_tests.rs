//! The reserve while an answer streams: the prompt must not creep while the
//! answer below it grows.

use std::rc::Rc;

use rune::{App, AppSpec, Env, Runtime};
use zlo_client::transcript::Row;

use super::{Reserve, sync_items};
use crate::state::State;

fn no_init() -> State {
    unreachable!("tests build the state themselves")
}

/// The `chat-running` scene with its last prompt just sent: the reserve
/// held and the list pinned so that prompt sits at the top.
fn sent(s: &mut State) {
    super::fixtures::running(s);
    if let Some(c) = s.chat.as_mut() {
        c.reserve = Some(Reserve { held: true });
        c.pin_next = true;
        c.rise = None;
    }
}

/// Grow the streaming reply by `words` words, as a stream delta would.
fn stream(rt: &mut Runtime<State>, words: usize) {
    rt.update(move |s, tx| {
        let Some(c) = s.chat.as_mut() else { return };
        let mut rows = (*c.rows).clone();
        if let Some(Row::Assistant { text, .. }) = rows
            .iter_mut()
            .rev()
            .find(|r| {
                matches!(
                    ***r,
                    Row::Assistant {
                        streaming: true,
                        ..
                    }
                )
            })
            .map(Rc::make_mut)
        {
            for i in 0..words {
                text.push_str(if i % 9 == 8 {
                    " wraps the line.\n\n"
                } else {
                    " more"
                });
            }
        }
        c.rows = Rc::new(rows);
        c.rows_gen += 1;
        sync_items(s, "t1", tx);
    });
}

#[test]
fn the_sent_prompt_holds_its_place_while_the_answer_streams() {
    let app = App::new(AppSpec::new(
        "ZLO test",
        (1000., 760.),
        no_init,
        crate::view,
    ));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    sent(&mut s);
    let mut rt = Runtime::new(s, crate::view, (1000., 760.), Env::new(true, 1.));
    let dt = 1. / 60.;
    rt.frame(0.);
    rt.update(|s, tx| {
        sync_items(s, "t1", tx);
    });
    let mut t = 0.;
    // Let the send's climb and the reserve settle.
    for _ in 0..90 {
        t += dt;
        rt.frame(t);
    }
    let top = |rt: &Runtime<State>| rt.presented("row:msg:5").map(|(r, _)| r[1]);
    let Some(rest) = top(&rt) else {
        panic!("the prompt row is drawn");
    };
    // The prompt is on screen, so no chip stands in for it.
    assert!(
        rt.presented("prompt-pin-chip").is_none(),
        "the pinned chip shows over a prompt that is in view"
    );
    let mut worst: f32 = 0.;
    for frame in 0..150 {
        if frame % 4 == 0 && frame < 110 {
            stream(&mut rt, 6);
        }
        t += dt;
        rt.frame(t);
        if let Some(y) = top(&rt) {
            worst = worst.max((y - rest).abs());
        }
    }
    eprintln!("prompt drift while streaming: {worst:.1} pt");
    assert!(
        worst <= 1.5,
        "the prompt crept {worst:.1} pt while its answer streamed"
    );
}

#[test]
fn an_answer_longer_than_the_room_is_followed_to_its_end() {
    let app = App::new(AppSpec::new(
        "ZLO test",
        (1000., 760.),
        no_init,
        crate::view,
    ));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    sent(&mut s);
    let mut rt = Runtime::new(s, crate::view, (1000., 760.), Env::new(true, 1.));
    let dt = 1. / 60.;
    rt.frame(0.);
    rt.update(|s, tx| {
        sync_items(s, "t1", tx);
    });
    let mut t = 0.;
    for frame in 0..600 {
        if frame % 4 == 0 && frame < 400 {
            stream(&mut rt, 12);
        }
        t += dt;
        rt.frame(t);
    }
    let Some((list, _)) = rt.presented("transcript:t1") else {
        panic!("the transcript is drawn");
    };
    let Some((reply, _)) = rt.presented("row:text:live") else {
        panic!("the reply is drawn");
    };
    let (list_end, reply_end) = (list[1] + list[3], reply[1] + reply[3]);
    eprintln!("list end {list_end:.1}, reply end {reply_end:.1}");
    // Under the reply: the working line and the last row's padding.
    assert!(
        reply_end <= list_end && list_end - reply_end < 120.,
        "the list follows the answer's end: reply ends at {reply_end:.1}, list at {list_end:.1}"
    );
}

/// A short conversation from the timeline, as `load_timeline` sets it,
/// plus `extra` user messages after it.
fn page(extra: &[&str]) -> zlo_client::wire::TimelinePage {
    // Earlier turns: enough that the list scrolls, as in the recording.
    let mut messages: Vec<serde_json::Value> = (0..12)
        .map(|i| {
            let (kind, status) = if i % 2 == 0 {
                ("user", "accepted")
            } else {
                ("assistant", "finalized")
            };
            serde_json::json!({"message_id": format!("e{i}"), "sequence": i + 1,
                "kind": kind, "status": status, "turn_run_id": format!("e{}", i / 2),
                "content": format!("earlier message number {i}, long enough to take a line or two of the column")})
        })
        .collect();
    messages.extend([
        serde_json::json!({"message_id": "m1", "sequence": 21, "kind": "user",
            "status": "accepted", "turn_run_id": "r1", "content": "heho"}),
        serde_json::json!({"message_id": "m2", "sequence": 22, "kind": "assistant",
            "status": "finalized", "turn_run_id": "r1",
            "content": "Heho back. Want to start on something, or just saying hi?"}),
        serde_json::json!({"message_id": "m3", "sequence": 23, "kind": "user",
            "status": "accepted", "turn_run_id": "r2", "content": "im only testing stuff here"}),
        serde_json::json!({"message_id": "m4", "sequence": 24, "kind": "assistant",
            "status": "finalized", "turn_run_id": "r2",
            "content": "Fair enough, test away. If it helps, you could also try a chart or table, which render in the reply, or a small HTML page, which opens in the side panel."}),
    ]);
    for (i, text) in extra.iter().enumerate() {
        let (kind, id, status) = match text.strip_prefix("> ") {
            Some(_) => ("assistant", format!("a{i}"), "finalized"),
            None => ("user", format!("u{i}"), "accepted"),
        };
        let content = text.strip_prefix("> ").unwrap_or(text);
        messages.push(serde_json::json!({"message_id": id,
            "sequence": 25 + i, "kind": kind, "status": status,
            "turn_run_id": format!("x{}", i / 2), "content": content}));
    }
    serde_json::from_value(serde_json::json!({
        "thread": { "thread_id": "t1" }, "messages": messages
    }))
    .expect("timeline decodes")
}

/// A transcript-backed chat, as a real thread is (not fixture rows).
fn real_chat() -> State {
    let app = App::new(AppSpec::new(
        "ZLO test",
        (1000., 760.),
        no_init,
        crate::view,
    ));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    super::fixtures::running(&mut s);
    // The recording's prefs.
    s.prefs.ui_font_size = 17.;
    s.prefs.conversation_width = 800.;
    let c = s.chat.as_mut().expect("chat");
    c.fixture_run = None;
    c.composer.clear();
    c.transcript = Default::default();
    c.transcript.set_timeline(page(&[]));
    s
}

/// What `actions::send` does to the view, without the network.
fn send_like(s: &mut State, text: &str, tx: &mut rune::Tx) -> u64 {
    let c = s.chat.as_mut().expect("chat");
    let pending = c.transcript.push_pending_user(text, &[]);
    c.turn_heights.clear();
    c.reserve = Some(Reserve { held: true });
    c.pin_next = true;
    c.far_from_bottom = false;
    tx.motion(super::view::PROMPT_RISE_SPRING);
    super::refresh_rows(s, "t1", tx);
    pending
}

/// The bug in the 2026-11-17 recording: after a send, the prompt never
/// climbed to the top, and when its server copy replaced the optimistic
/// bubble the whole conversation jumped. Every row must move only on the
/// send's climb, then hold still through the ack.
#[test]
fn a_send_climbs_once_and_the_ack_moves_nothing() {
    let s = real_chat();
    let mut rt = Runtime::new(s, crate::view, (1352., 878.), Env::new(true, 2.));
    let dt = 1. / 60.;
    let mut t = 0.;
    rt.frame(t);
    rt.update(|s, tx| {
        super::refresh_rows(s, "t1", tx);
    });
    for _ in 0..30 {
        t += dt;
        rt.frame(t);
    }
    let mut first = 0;
    rt.update(|s, tx| {
        first = send_like(s, "yo testing", tx);
    });
    for _ in 0..90 {
        t += dt;
        rt.frame(t);
    }
    let key = format!("row:pending:{first}");
    let (list, _) = rt.presented("transcript:t1").expect("list drawn");
    let (row, _) = rt.presented(&key).expect("prompt drawn");
    eprintln!("list top {:.1}, prompt top {:.1}", list[1], row[1]);
    // Not acked yet, it already wears its sent look: no faded "waiting"
    // pill, so a send never feels like it is waiting on anything.
    let (_, pill) = rt
        .presented(&format!("pending:{first}-pill"))
        .expect("the pill is drawn");
    assert!(
        pill >= 0.999,
        "the unacked prompt is drawn faded ({pill:.2}), not in its sent style"
    );
    assert!(
        row[1] - list[1] < 60.,
        "the sent prompt climbs to the top of the list: list {:.1}, prompt {:.1}",
        list[1],
        row[1]
    );
    // The climb's window is wall-clock time; let it pass.
    std::thread::sleep(super::view::CLIMB);
    let rest = row[1];
    let other = rt.presented("row:msg:m4").map(|(r, _)| r[1]);
    // The gateway accepts, the timeline has the server copy.
    rt.update(move |s, tx| {
        let c = s.chat.as_mut().expect("chat");
        c.transcript.ack_pending_user(first);
        c.transcript.set_timeline(page(&["yo testing"]));
        super::refresh_rows(s, "t1", tx);
    });
    let mut worst: f32 = 0.;
    let mut copies = 0;
    for _ in 0..90 {
        t += dt;
        rt.frame(t);
        if let Some((r, _)) = rt.presented(&key) {
            worst = worst.max((r[1] - rest).abs());
        }
        if rt.presented("row:msg:u0").is_some() {
            copies += 1;
        }
        if let (Some(before), Some((r, _))) = (other, rt.presented("row:msg:m4")) {
            worst = worst.max((r[1] - before).abs());
        }
    }
    eprintln!("drift after the ack: {worst:.1} pt");
    assert_eq!(copies, 0, "the server copy reuses the bubble's element");
    assert!(worst <= 1.5, "the ack moved the conversation {worst:.1} pt");
}

/// A whole turn after the send, as in the recording: the run starts (the
/// working line), the answer lands, the run ends; then a second send. The
/// prompt climbs to the top once per send and holds there; the transcript
/// never jumps on a frame.
#[test]
fn a_whole_turn_holds_the_prompt_and_never_jumps() {
    let s = real_chat();
    let mut rt = Runtime::new(s, crate::view, (1352., 878.), Env::new(true, 2.));
    let dt = 1. / 60.;
    let mut t = 0.;
    rt.frame(t);
    rt.update(|s, tx| {
        super::refresh_rows(s, "t1", tx);
    });
    for _ in 0..30 {
        t += dt;
        rt.frame(t);
    }
    let run = |rt: &mut Runtime<State>, t: &mut f64, frames: usize, key: &str| -> (f32, f32) {
        // (where the prompt ends, the largest one-frame step of any frame
        // after the first 40, by which the climb has landed).
        let mut last: Option<f32> = None;
        let mut step: f32 = 0.;
        for f in 0..frames {
            *t += dt;
            rt.frame(*t);
            let y = rt.presented(key).map(|(r, _)| r[1]);
            if let (Some(a), Some(b)) = (last, y)
                && f > 40
            {
                step = step.max((a - b).abs());
            }
            last = y.or(last);
        }
        (last.unwrap_or(f32::NAN), step)
    };
    let mut first = 0;
    rt.update(|s, tx| first = send_like(s, "yo testing", tx));
    let key = format!("row:pending:{first}");
    let (landed, _) = run(&mut rt, &mut t, 60, &key);
    let top = rt.presented("transcript:t1").expect("list").0[1];
    assert!(
        landed - top < 60.,
        "the prompt climbs to the top: {landed} vs {top}"
    );
    std::thread::sleep(super::view::CLIMB);
    let mut worst: f32 = 0.;
    let mut steps = Vec::new();
    // Accepted; the run starts.
    rt.update(move |s, tx| {
        let c = s.chat.as_mut().expect("chat");
        c.transcript.ack_pending_user(first);
        c.transcript.set_timeline(page(&["yo testing"]));
        c.fixture_run = Some("x0".into());
        super::refresh_rows(s, "t1", tx);
    });
    let (y, step) = run(&mut rt, &mut t, 60, &key);
    steps.push(("ack + run starts", y, step));
    // The answer lands and the run ends.
    rt.update(move |s, tx| {
        let c = s.chat.as_mut().expect("chat");
        c.transcript.set_timeline(page(&[
            "yo testing",
            "> Got it, I'm getting your messages.",
        ]));
        c.fixture_run = None;
        super::refresh_rows(s, "t1", tx);
    });
    let (y, step) = run(&mut rt, &mut t, 60, &key);
    steps.push(("answer + run ends", y, step));
    for (what, y, step) in &steps {
        eprintln!("{what}: prompt at {y:.1} (landed {landed:.1}), worst frame step {step:.1}");
        worst = worst.max((y - landed).abs()).max(*step);
    }
    assert!(
        worst <= 1.5,
        "the turn moved its prompt {worst:.1} pt: {steps:?}"
    );

    // The second send climbs again, from the held reserve of the first.
    let mut second = 0;
    rt.update(|s, tx| second = send_like(s, "nice thats cool", tx));
    let key2 = format!("row:pending:{second}");
    let (landed2, _) = run(&mut rt, &mut t, 60, &key2);
    eprintln!("second prompt lands at {landed2:.1}, list top {top:.1}");
    assert!(
        landed2 - top < 60.,
        "the second prompt climbs to the top: {landed2} vs {top}"
    );
}

/// The live timing: the run starts and the gateway acks a few frames into
/// the send's climb. The climb still lands the prompt at the top.
#[test]
fn updates_during_the_climb_do_not_stop_it() {
    for delay in [1usize, 3, 6, 12, 20] {
        let s = real_chat();
        let mut rt = Runtime::new(s, crate::view, (1352., 878.), Env::new(true, 2.));
        let dt = 1. / 60.;
        let mut t = 0.;
        rt.frame(t);
        rt.update(|s, tx| {
            super::refresh_rows(s, "t1", tx);
        });
        for _ in 0..30 {
            t += dt;
            rt.frame(t);
        }
        let mut first = 0;
        rt.update(|s, tx| first = send_like(s, "yo testing", tx));
        for _ in 0..delay {
            t += dt;
            rt.frame(t);
        }
        rt.update(|s, tx| {
            let c = s.chat.as_mut().expect("chat");
            c.fixture_run = Some("x0".into());
            super::refresh_rows(s, "t1", tx);
        });
        for _ in 0..3 {
            t += dt;
            rt.frame(t);
        }
        rt.update(move |s, tx| {
            let c = s.chat.as_mut().expect("chat");
            c.transcript.ack_pending_user(first);
            c.transcript.set_timeline(page(&["yo testing"]));
            super::refresh_rows(s, "t1", tx);
        });
        for _ in 0..90 {
            t += dt;
            rt.frame(t);
        }
        let top = rt.presented("transcript:t1").expect("list").0[1];
        let y = rt
            .presented(&format!("row:pending:{first}"))
            .expect("prompt")
            .0[1];
        eprintln!("delay {delay}: prompt {y:.1}, list top {top:.1}");
        assert!(
            y - top < 60.,
            "updates {delay} frames in stopped the climb at {y}"
        );
    }
}

/// An answer that lands whole after the climb and outgrows the room is
/// followed to its end (holding the prompt across that commit must not
/// leave the list off its end).
#[test]
fn a_late_answer_longer_than_the_room_is_followed() {
    let s = real_chat();
    let mut rt = Runtime::new(s, crate::view, (1352., 878.), Env::new(true, 2.));
    let dt = 1. / 60.;
    let mut t = 0.;
    rt.frame(t);
    rt.update(|s, tx| {
        super::refresh_rows(s, "t1", tx);
    });
    for _ in 0..30 {
        t += dt;
        rt.frame(t);
    }
    let mut first = 0;
    rt.update(|s, tx| first = send_like(s, "write a lot", tx));
    for _ in 0..60 {
        t += dt;
        rt.frame(t);
    }
    std::thread::sleep(super::view::CLIMB);
    let long = format!(
        "> {}",
        "A long paragraph of the answer that wraps. ".repeat(160)
    );
    rt.update(move |s, tx| {
        let c = s.chat.as_mut().expect("chat");
        c.transcript.ack_pending_user(first);
        c.transcript.set_timeline(page(&["write a lot", &long]));
        super::refresh_rows(s, "t1", tx);
    });
    for _ in 0..240 {
        t += dt;
        rt.frame(t);
    }
    let (list, _) = rt.presented("transcript:t1").expect("list");
    let (reply, _) = rt
        .presented("row:msg:a1")
        .expect("the reply's end is drawn");
    let (list_end, reply_end) = (list[1] + list[3], reply[1] + reply[3]);
    eprintln!("list end {list_end:.1}, reply end {reply_end:.1}");
    assert!(
        reply_end <= list_end + 1. && list_end - reply_end < 120.,
        "the list follows the answer's end: reply ends at {reply_end:.1}, list at {list_end:.1}"
    );
}

/// The 2026-11-29 recording: a send after a long answer jumped the whole
/// list to the prompt in one frame, and the prompt then faded in late, see-
/// through. Rune lands any commit no input caused at once, and the climb's
/// own layout commits (the reserve resized from measured rows) and the
/// send's ack are such commits. Under the app's real runtime rules the climb
/// must move a little on every frame, ack included, and the prompt must be
/// solid well before it lands.
#[test]
fn a_send_after_a_long_answer_climbs_without_a_jump() {
    let app = App::new(AppSpec::new(
        "ZLO test",
        (1352., 878.),
        no_init,
        crate::view,
    ));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    super::fixtures::running(&mut s);
    s.prefs.ui_font_size = 17.;
    s.prefs.conversation_width = 800.;
    let long = format!(
        "> {}",
        "A long answer paragraph that wraps across the reading column several times over. "
            .repeat(60)
    );
    {
        let c = s.chat.as_mut().expect("chat");
        c.fixture_run = None;
        c.composer.clear();
        c.transcript = Default::default();
        c.transcript.set_timeline(page(&["first question", &long]));
    }
    // The app's own headless runtime: unlike `Runtime::new`, it lands
    // commits no input caused, as the window does.
    let mut rt = app
        .init(move || s)
        .headless_runtime((1352., 878.), Env::new(true, 2.));
    let dt = 1. / 120.;
    rt.frame(0.);
    rt.update(|s, tx| {
        super::refresh_rows(s, "t1", tx);
    });
    for _ in 0..60 {
        rt.frame(dt);
    }
    let mut first = 0;
    // The Enter press: input, so it animates.
    rt.update(|s, tx| {
        tx.animated();
        first = send_like(s, "what does err.txt do?", tx);
    });
    let key = format!("row:pending:{first}");
    let mut last: Option<f32> = None;
    let mut start: Option<f32> = None;
    let mut worst: f32 = 0.;
    let mut solid_at = None;
    for f in 0..90 {
        if f == 6 {
            // The gateway's ack lands mid-climb: a job reply, no input.
            let long = long.clone();
            rt.update(move |s, tx| {
                let c = s.chat.as_mut().expect("chat");
                c.transcript.ack_pending_user(first);
                c.transcript.set_timeline(page(&[
                    "first question",
                    &long,
                    "what does err.txt do?",
                ]));
                super::refresh_rows(s, "t1", tx);
            });
        }
        rt.frame(dt);
        let (r, opacity) = rt.presented(&key).expect("the prompt is drawn");
        if let Some(y) = last {
            worst = worst.max((r[1] - y).abs());
        }
        start.get_or_insert(r[1]);
        last = Some(r[1]);
        if opacity >= 0.99 && solid_at.is_none() {
            solid_at = Some(f);
        }
    }
    eprintln!("largest per-frame step {worst:.1} pt, solid at frame {solid_at:?}");
    let landed = last.expect("drawn");
    // It starts low, by the composer: landing on the first frame is the bug.
    assert!(
        start.is_some_and(|y| y > 400.),
        "the prompt starts by the composer: {start:?}"
    );
    assert!(landed < 120., "the prompt climbs to the top: {landed}");
    // A 700 pt climb over ~0.6 s moves at most ~40 pt per 120 Hz frame.
    assert!(worst < 60., "the climb jumped {worst:.1} pt in one frame");
    assert!(
        solid_at.is_some_and(|f| f > 0 && f < 40),
        "the prompt is solid well before the climb lands: {solid_at:?}"
    );
}

/// Opening a finished tool group in a live turn (the reserve holding the
/// prompt at the top, so the list sits on its end): the group opens below
/// its header and nothing above it moves. Before Rune a1c12585 (#3097) the
/// whole page rode up ~55 pt and sank back.
#[test]
fn opening_a_tool_group_in_a_live_turn_moves_nothing_above_it() {
    let app = App::new(AppSpec::new(
        "ZLO test",
        (1000., 760.),
        no_init,
        crate::view,
    ));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    super::fixtures::running_with_group(&mut s);
    if let Some(c) = s.chat.as_mut() {
        c.reserve = Some(Reserve { held: true });
        c.pin_next = true;
        c.rise = None;
    }
    let mut rt = Runtime::new(s, crate::view, (1000., 760.), Env::new(true, 1.));
    let dt = 1. / 60.;
    rt.frame(0.);
    rt.update(|s, tx| {
        sync_items(s, "t1", tx);
    });
    for _ in 0..120 {
        rt.frame(dt);
    }
    // The send's climb is wall-clock time; the person clicks after it.
    std::thread::sleep(super::view::CLIMB);
    rt.frame(dt);
    let head = "act-t:g1-head";
    let top = |rt: &Runtime<State>, key: &str| rt.presented(key).map(|(r, _)| r[1]);
    let (Some(prompt), Some((r, _))) = (top(&rt, "row:msg:5"), rt.presented(head)) else {
        panic!("the prompt and the group's header are drawn");
    };
    let at = r[1];
    let (x, y) = (r[0] + r[2] / 2., r[1] + r[3] / 2.);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    let mut worst: f32 = 0.;
    for _ in 0..60 {
        rt.frame(dt);
        for (key, rest) in [("row:msg:5", prompt), (head, at)] {
            if let Some(now) = top(&rt, key) {
                worst = worst.max((now - rest).abs());
            }
        }
    }
    assert!(
        rt.presented("t:g2-leaf").is_some(),
        "the group opened to its steps"
    );
    assert!(
        worst <= 1.,
        "the prompt or the header moved {worst:.1} pt while the group opened"
    );
}

/// Where a send left things, for [`send_from`].
struct Landing {
    /// The list's and the sent prompt's drawn rects once it settled.
    list: [f32; 4],
    prompt: Option<[f32; 4]>,
    /// The largest one-frame move of the prompt after the first frame (a
    /// send from far up cuts to two viewports from the end on its first
    /// frame, by design; the glide from there moves up to ~170 pt a frame
    /// at 120 Hz).
    worst_step: f32,
}

/// A send of `lines` lines after the reader wheeled `scrolled` pt up the
/// thread, under the app's real runtime rules. The gateway acks (and the run
/// starts) `ack_at` frames in; the reader wheels `wheel_at` = (frame, dy)
/// into the climb.
fn send_from(
    lines: usize,
    scrolled: f32,
    ack_at: Option<usize>,
    wheel_at: Option<(usize, f32)>,
    answer_at: Option<usize>,
) -> Landing {
    let long = format!(
        "> {}",
        "A long answer paragraph that wraps across the reading column several times over. "
            .repeat(60)
    );
    let app = App::new(AppSpec::new(
        "ZLO test",
        (1352., 878.),
        no_init,
        crate::view,
    ));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    super::fixtures::running(&mut s);
    s.prefs.ui_font_size = 17.;
    s.prefs.conversation_width = 800.;
    {
        let c = s.chat.as_mut().expect("chat");
        c.fixture_run = None;
        c.composer.clear();
        c.transcript = Default::default();
        c.transcript.set_timeline(page(&["first question", &long]));
    }
    let mut rt = app
        .init(move || s)
        .headless_runtime((1352., 878.), Env::new(true, 2.));
    let dt = 1. / 120.;
    rt.frame(0.);
    rt.update(|s, tx| {
        super::refresh_rows(s, "t1", tx);
    });
    for _ in 0..60 {
        rt.frame(dt);
    }
    if scrolled > 0. {
        rt.wheel(600., 400., scrolled);
        for _ in 0..60 {
            rt.frame(dt);
        }
    }
    let text = vec!["a line of the message that is sent"; lines].join("\n");
    let mut first = 0;
    rt.update(|s, tx| {
        tx.animated();
        first = send_like(s, &text, tx);
    });
    let key = format!("row:pending:{first}");
    let (mut last, mut worst_step) = (None::<f32>, 0f32);
    for f in 0..150 {
        if Some(f) == ack_at {
            let (long, text) = (long.clone(), text.clone());
            rt.update(move |s, tx| {
                let c = s.chat.as_mut().expect("chat");
                c.transcript.ack_pending_user(first);
                c.transcript
                    .set_timeline(page(&["first question", &long, &text]));
                c.fixture_run = Some("x1".into());
                super::refresh_rows(s, "t1", tx);
            });
        }
        if Some(f) == answer_at {
            // The answer lands whole and outgrows the room.
            let (long, text) = (long.clone(), text.clone());
            let answer = format!("> {}", "The answer, wrapping over many lines. ".repeat(150));
            rt.update(move |s, tx| {
                let c = s.chat.as_mut().expect("chat");
                c.transcript
                    .set_timeline(page(&["first question", &long, &text, &answer]));
                super::refresh_rows(s, "t1", tx);
            });
        }
        if let Some((at, dy)) = wheel_at
            && at == f
        {
            rt.wheel(600., 400., dy);
        }
        rt.frame(dt);
        let y = rt.presented(&key).map(|(r, _)| r[1]);
        if let (Some(a), Some(b)) = (last, y)
            && f > 0
        {
            worst_step = worst_step.max((a - b).abs());
        }
        last = y.or(last);
    }
    Landing {
        list: rt.presented("transcript:t1").expect("list").0,
        prompt: rt.presented(&key).map(|(r, _)| r),
        worst_step,
    }
}

/// Every send lands its prompt at the top of the list, whatever the
/// message's length, wherever the reader was (at the end, a little up, far
/// up the thread) and whenever the gateway answers. The send's own glide
/// reads "far from the end" on its way down whenever the prompt and its room
/// are taller than what was left below the reader; that used to stop the
/// climb and hold the prompt below the fold. A prompt taller than the list
/// can't sit whole at the top: the list shows its end, the answer below it.
/// The run starting mid-climb mounts two rows at once; each used to ask for
/// the end again, and Rune landed the second ask at once: an ~800 pt jump.
#[test]
fn every_send_climbs_to_the_top() {
    let mut failures = Vec::new();
    for lines in [1usize, 4, 12, 30] {
        for scrolled in [0f32, 400., 4000.] {
            for ack_at in [None, Some(4usize), Some(20)] {
                let l = send_from(lines, scrolled, ack_at, None, None);
                let (top, bottom) = (l.list[1], l.list[1] + l.list[3]);
                eprintln!(
                    "lines {lines} scrolled {scrolled} ack {ack_at:?}: prompt {:?}, list {top}..{bottom}, step {:.1}",
                    l.prompt, l.worst_step
                );
                let landed = l.prompt.is_some_and(|p| {
                    if p[3] < l.list[3] - 120. {
                        (p[1] - top).abs() < 60.
                    } else {
                        p[1] < top && p[1] + p[3] > top && p[1] + p[3] < bottom
                    }
                });
                if !landed || l.worst_step > 200. {
                    failures.push((lines, scrolled, ack_at, l.prompt, l.worst_step));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "sends that did not climb: {failures:?}"
    );
}

/// The reader's own scroll during the climb wins: the list stays where they
/// took it instead of being dragged back to the prompt.
#[test]
fn the_readers_scroll_stops_the_climb() {
    let l = send_from(1, 0., Some(4), Some((10, 600.)), None);
    let p = l.prompt.expect("the prompt is drawn");
    eprintln!("prompt {p:?}, list {:?}", l.list);
    assert!(
        p[1] - l.list[1] > 200.,
        "the climb dragged the reader back to the prompt: {p:?}"
    );
    // And an answer that lands later and outgrows the room leaves them
    // where they are: the list does not follow it down.
    // Sent from a little up the thread, the glide already reads "far" when
    // the reader takes over: the flag must still say so.
    let l = send_from(1, 400., Some(4), Some((10, 300.)), Some(100));
    let p = l.prompt.expect("the prompt is drawn");
    eprintln!("after the answer: prompt {p:?}, list {:?}", l.list);
    assert!(
        p[1] - l.list[1] > 200.,
        "the answer pulled the reader away from where they scrolled: {p:?}"
    );
}

/// A message sent while the agent works (a steer) joins the running turn as
/// the person's row. It climbs to the top like any send, wherever the reader
/// was: it used to be appended with no scroll at all, and the reserve then
/// held it wherever it was drawn, out of view when the reader had scrolled
/// up a little.
#[test]
fn a_steer_climbs_to_the_top() {
    for scrolled in [0f32, 400.] {
        let s = real_chat();
        let mut rt = Runtime::new(s, crate::view, (1352., 878.), Env::new(true, 2.));
        let dt = 1. / 60.;
        let mut t = 0.;
        rt.frame(t);
        rt.update(|s, tx| {
            super::refresh_rows(s, "t1", tx);
        });
        for _ in 0..30 {
            t += dt;
            rt.frame(t);
        }
        let mut first = 0;
        rt.update(|s, tx| first = send_like(s, "write a lot", tx));
        for _ in 0..60 {
            t += dt;
            rt.frame(t);
        }
        std::thread::sleep(super::view::CLIMB);
        let answer = format!("> {}", "The answer so far, wrapping. ".repeat(40));
        rt.update(move |s, tx| {
            let c = s.chat.as_mut().expect("chat");
            c.transcript.ack_pending_user(first);
            c.transcript.set_timeline(page(&["write a lot", &answer]));
            c.fixture_run = Some("x0".into());
            super::refresh_rows(s, "t1", tx);
        });
        for _ in 0..60 {
            t += dt;
            rt.frame(t);
        }
        if scrolled > 0. {
            rt.wheel(600., 400., scrolled);
            for _ in 0..60 {
                t += dt;
                rt.frame(t);
            }
        }
        let mut steer = 0;
        rt.update(|s, tx| {
            tx.animated();
            let c = s.chat.as_mut().expect("chat");
            // What `steer::deliver` does before the network.
            steer = super::steer::show_sent(c, "also check clippy", &[], true, tx);
            super::refresh_rows(s, "t1", tx);
        });
        for _ in 0..90 {
            t += dt;
            rt.frame(t);
        }
        let top = rt.presented("transcript:t1").expect("list").0[1];
        let y = rt
            .presented(&format!("row:pending:{steer}"))
            .map(|(r, _)| r[1]);
        eprintln!("scrolled {scrolled}: steer {y:?}, list top {top}");
        assert!(
            y.is_some_and(|y| (y - top).abs() < 60.),
            "scrolled {scrolled}: the steer did not climb to the top: {y:?} vs {top}"
        );
    }
}

/// A steer joins the running turn above the reply still streaming. With
/// that reply already taller than the list there is no room to keep, and
/// the list's end is the reply's: the steer must still land at the top.
#[test]
fn a_steer_over_a_long_live_reply_climbs_to_the_top() {
    let s = real_chat();
    let mut rt = Runtime::new(s, crate::view, (1352., 878.), Env::new(true, 2.));
    let dt = 1. / 60.;
    let mut t = 0.;
    rt.frame(t);
    rt.update(|s, tx| {
        super::refresh_rows(s, "t1", tx);
    });
    for _ in 0..30 {
        t += dt;
        rt.frame(t);
    }
    let mut first = 0;
    rt.update(|s, tx| first = send_like(s, "write a lot", tx));
    for _ in 0..60 {
        t += dt;
        rt.frame(t);
    }
    std::thread::sleep(super::view::CLIMB);
    let body = "The answer so far, streaming and wrapping. ".repeat(200);
    rt.update(move |s, tx| {
        let c = s.chat.as_mut().expect("chat");
        c.transcript.ack_pending_user(first);
        c.transcript.set_timeline(page(&["write a lot"]));
        let run = "6f1c1c0e-0000-4000-8000-000000000001";
        c.fixture_run = Some(run.into());
        let event = serde_json::from_value::<zlo_client::wire::StreamFrame>(serde_json::json!({
            "cursor": "c1", "type": "projection_update",
            "state": { "thread_id": "t1", "items": [
                { "text": { "id": format!("text:{run}:1"), "run_id": run, "body": body, "narration": false } }
            ]}
        }))
        .expect("frame decodes")
        .event;
        c.transcript.apply(event);
        super::refresh_rows(s, "t1", tx);
    });
    for _ in 0..120 {
        t += dt;
        rt.frame(t);
    }
    let mut steer = 0;
    rt.update(|s, tx| {
        tx.animated();
        let c = s.chat.as_mut().expect("chat");
        steer = super::steer::show_sent(c, "also check clippy", &[], true, tx);
        super::refresh_rows(s, "t1", tx);
    });
    let key = format!("row:pending:{steer}");
    let (mut last, mut worst) = (None::<f32>, 0f32);
    for f in 0..120 {
        t += dt;
        rt.frame(t);
        let y = rt.presented(&key).map(|(r, _)| r[1]);
        if let (Some(a), Some(b)) = (last, y)
            && f > 0
        {
            worst = worst.max((a - b).abs());
        }
        last = y.or(last);
    }
    let top = rt.presented("transcript:t1").expect("list").0[1];
    let y = rt.presented(&key).map(|(r, _)| r[1]);
    eprintln!("steer {y:?}, list top {top}, worst step {worst:.1}");
    assert!(
        y.is_some_and(|y| (y - top).abs() < 60.),
        "the steer did not climb to the top: {y:?} vs {top}"
    );
    assert!(
        worst < 200.,
        "the steer's climb jumped {worst:.1} pt in a frame"
    );
}

/// A flick still coasting when the person pressed Enter: the trackpad's
/// momentum ends the send's glide. Once it is still the climb goes on, and
/// the message lands at the top.
#[test]
fn momentum_that_cuts_the_climb_resumes_it() {
    let app = App::new(AppSpec::new(
        "ZLO test",
        (1352., 878.),
        no_init,
        crate::view,
    ));
    let mut s = State::new(crate::jobs::Rt::new(app.handle()));
    super::fixtures::running(&mut s);
    s.prefs.ui_font_size = 17.;
    s.prefs.conversation_width = 800.;
    let long = format!("> {}", "A long answer paragraph that wraps. ".repeat(120));
    {
        let c = s.chat.as_mut().expect("chat");
        c.fixture_run = None;
        c.composer.clear();
        c.transcript = Default::default();
        c.transcript.set_timeline(page(&["first question", &long]));
    }
    let mut rt = app
        .init(move || s)
        .headless_runtime((1352., 878.), Env::new(true, 2.));
    let dt = 1. / 120.;
    rt.frame(0.);
    rt.update(|s, tx| {
        super::refresh_rows(s, "t1", tx);
    });
    for _ in 0..60 {
        rt.frame(dt);
    }
    // A flick up the thread: the fingers' deltas, then they lift.
    rt.wheel_began();
    for _ in 0..3 {
        rt.wheel(600., 400., 40.);
    }
    rt.wheel_ended();
    rt.frame(dt);
    let mut first = 0;
    rt.update(|s, tx| {
        tx.animated();
        first = send_like(s, "hello", tx);
    });
    let key = format!("row:pending:{first}");
    // The trackpad's momentum coasts on after Enter.
    let mut cut = None;
    for f in 0..24 {
        rt.wheel_event(rune::WheelEvent::new(0., 12.).at(600., 400.).momentum(true));
        rt.frame(dt);
        if f == 23 {
            cut = rt.presented(&key).map(|(r, _)| r[1]);
        }
    }
    // The coast ends; the frame's poll picks the climb up again (the test
    // app has no poll of its own: run the chat's, as the window does).
    std::thread::sleep(std::time::Duration::from_millis(100));
    rt.update(|s, tx| {
        super::poll(s, tx);
    });
    for _ in 0..150 {
        rt.frame(dt);
    }
    let top = rt.presented("transcript:t1").expect("list").0[1];
    let y = rt.presented(&key).map(|(r, _)| r[1]);
    eprintln!("cut at {cut:?}, landed {y:?}, list top {top}");
    assert!(
        cut.is_some_and(|c| c - top > 100.),
        "the stop cut the climb short: {cut:?}"
    );
    assert!(
        y.is_some_and(|y| (y - top).abs() < 60.),
        "the climb did not resume: {y:?} vs {top}"
    );
}
