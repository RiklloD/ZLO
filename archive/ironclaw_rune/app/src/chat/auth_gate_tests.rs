//! Sign-in cards and fix-it lines in the real view, driven through
//! `rune::Runtime` over the `chat-sign-in` fixture scene: each card offers
//! its challenge's own action and Cancel (never Approve), Cancel declines
//! the gate, and a fix-it line opens its plugin's setup.

use rune::{Env, Key, KeyEvent, Runtime};
use zlo_client::GateDecision;
use zlo_client::transcript::{GateState, Row};

use super::fixtures::{self, test_state};
use crate::state::{Page, State};

const DT: f64 = 1. / 60.;
/// The fixture's run (`fixtures::sign_in`).
const RUN: &str = "6f1c1c0e-0000-4000-8000-0000000000a2";

/// One projection frame into the open chat, as the stream delivers it.
fn apply_items(rt: &mut Runtime<State>, items: serde_json::Value) {
    apply_batch(rt, vec![items]);
}

/// Several projection frames landing in one batch: each reaches the
/// transcript, and the rows are rebuilt once, after the last.
fn apply_batch(rt: &mut Runtime<State>, frames: Vec<serde_json::Value>) {
    rt.update(move |s, tx| {
        for items in frames {
            let frame = serde_json::json!({ "cursor": "c9", "type": "projection_update",
                "state": { "thread_id": "t1", "items": items } });
            if let Some(c) = s.chat.as_mut()
                && let Ok(frame) = serde_json::from_value::<zlo_client::wire::StreamFrame>(frame)
            {
                c.transcript.apply(frame.event);
            }
        }
        super::refresh_rows(s, "t1", tx);
    });
    rt.frame(DT);
}

fn runtime() -> Runtime<State> {
    let mut s = test_state();
    fixtures::sign_in(&mut s);
    let mut rt = Runtime::new(s, crate::view, (1280., 1400.), Env::new(true, 1.));
    rt.frame(0.);
    for _ in 0..90 {
        rt.frame(DT);
    }
    rt
}

fn drawn(rt: &Runtime<State>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn click(rt: &mut Runtime<State>, key: &str) {
    let (r, _) = rt
        .presented(key)
        .unwrap_or_else(|| panic!("{key} is drawn"));
    let (x, y) = (r[0] + r[2] / 2., r[1] + r[3] / 2.);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    for _ in 0..30 {
        rt.frame(DT);
    }
}

fn gate_state(rt: &Runtime<State>, gate: &str) -> Option<GateState> {
    rt.state
        .chat
        .as_ref()?
        .rows
        .iter()
        .find_map(|r| match &**r {
            Row::Gate {
                gate_ref, state, ..
            } if gate_ref == gate => Some(*state),
            _ => None,
        })
}

#[test]
fn sign_in_cards_offer_their_challenge_and_cancel_not_approve() {
    let rt = runtime();
    assert!(
        drawn(&rt, "gate:g-oauth-signin"),
        "the browser sign-in link"
    );
    assert!(drawn(&rt, "gate:g-token-token"), "the paste field");
    assert!(drawn(&rt, "gate:g-token-token-send"));
    assert!(drawn(&rt, "gate:g-pair-code"), "the pairing code");
    assert!(
        drawn(&rt, "gate:g-link-browser"),
        "a device link with no code to show hands off to the browser"
    );
    for gate in ["g-oauth", "g-token", "g-pair", "g-link"] {
        assert!(
            drawn(&rt, &format!("gate:{gate}-cancel")),
            "{gate} has Cancel"
        );
        assert!(
            !drawn(&rt, &format!("gate:{gate}-approve")),
            "{gate} is a sign-in, not an approval"
        );
    }
}

#[test]
fn cancel_declines_the_sign_in() {
    let mut rt = runtime();
    assert_eq!(gate_state(&rt, "g-oauth"), Some(GateState::Open));
    click(&mut rt, "gate:g-oauth-cancel");
    assert_eq!(
        gate_state(&rt, "g-oauth"),
        Some(GateState::Resolving(GateDecision::Decline))
    );
    assert_eq!(
        gate_state(&rt, "g-token"),
        Some(GateState::Open),
        "only that card"
    );
}

/// Typing opens the field for its card; Cancel drops what was typed with
/// the gate, so no pasted text outlives the card.
#[test]
fn a_typed_token_leaves_with_its_card() {
    let mut rt = runtime();
    click(&mut rt, "gate:g-token-token");
    rt.key(KeyEvent {
        key: Key::Text("ghp_typed".into()),
        mods: Default::default(),
    });
    rt.frame(DT);
    let typed = rt
        .state
        .chat
        .as_ref()
        .and_then(|c| c.auth_token.as_ref())
        .map(|e| (e.gate_ref.clone(), e.input.text.clone()));
    assert_eq!(typed, Some(("g-token".into(), "ghp_typed".into())));
    click(&mut rt, "gate:g-token-cancel");
    assert!(
        rt.state
            .chat
            .as_ref()
            .is_some_and(|c| c.auth_token.is_none())
    );
    assert_eq!(
        gate_state(&rt, "g-token"),
        Some(GateState::Resolving(GateDecision::Decline))
    );
}

#[test]
fn the_fix_it_line_opens_its_plugins_setup() {
    let mut rt = runtime();
    assert!(drawn(&rt, "fix:m3-fix"), "the fix-it line shows");
    click(&mut rt, "fix:m3-settings");
    assert_eq!(rt.state.page, Page::Extensions);
    assert_eq!(
        rt.state
            .pages
            .extensions
            .setup
            .as_ref()
            .map(|x| x.id.as_str()),
        Some("gmail")
    );
}

fn type_token(rt: &mut Runtime<State>) {
    click(rt, "gate:g-token-token");
    rt.key(KeyEvent {
        key: Key::Text("ghp_typed".into()),
        mods: Default::default(),
    });
    rt.frame(DT);
    assert!(
        rt.state
            .chat
            .as_ref()
            .is_some_and(|c| c.auth_token.is_some())
    );
}

/// The run moved on elsewhere (another client signed in, or it stopped):
/// the card closes and the typed token goes with it, not kept in memory.
#[test]
fn a_typed_token_is_dropped_when_its_gate_closes_elsewhere() {
    let mut rt = runtime();
    type_token(&mut rt);
    apply_items(
        &mut rt,
        serde_json::json!([{ "run_status": { "run_id": RUN, "status": "running" } }]),
    );
    assert_eq!(gate_state(&rt, "g-token"), Some(GateState::Closed(None)));
    assert!(
        rt.state
            .chat
            .as_ref()
            .is_some_and(|c| c.auth_token.is_none()),
        "the plaintext left with the card"
    );
}

/// A submit aimed at a gate that is no longer the open one sends nothing.
#[test]
fn a_token_for_a_closed_gate_is_not_sent() {
    let mut rt = runtime();
    type_token(&mut rt);
    rt.update(|s, tx| {
        if let Some(c) = s.chat.as_mut() {
            c.transcript
                .mark_gate_resolving("g-token", GateDecision::Decline);
        }
        super::refresh_rows(s, "t1", tx);
        // The editor survives only for an open gate; put one back to
        // exercise the submit guard itself.
        if let Some(c) = s.chat.as_mut() {
            let mut input = rune::TextEdit::new("").secure();
            input.text.push_str("ghp_typed");
            c.auth_token = Some(super::auth_gate::TokenEditor {
                run_id: RUN.into(),
                gate_ref: "g-token".into(),
                park: 0,
                input,
            });
        }
        super::auth_gate::submit(
            s,
            zlo_client::auth_calls::TokenGate {
                thread_id: "t1".into(),
                run_id: RUN.into(),
                gate_ref: "g-token".into(),
                provider: "github".into(),
                account_label: None,
            },
            tx,
        );
    });
    rt.frame(DT);
    let c = rt.state.chat.as_ref().expect("chat");
    assert!(c.auth_token.is_none(), "the typed token is dropped");
    assert_eq!(
        gate_state(&rt, "g-token"),
        Some(GateState::Resolving(GateDecision::Decline)),
        "not marked as connecting"
    );
}

/// The gateway reuses the gate ref when the same run parks again on the
/// same sign-in: the fresh park opens the card and its token is sent.
#[test]
fn a_fresh_park_of_the_same_sign_in_takes_a_token() {
    let mut rt = runtime();
    apply_items(
        &mut rt,
        serde_json::json!([{ "run_status": { "run_id": RUN, "status": "blocked_auth" } }]),
    );
    apply_items(
        &mut rt,
        serde_json::json!([{ "run_status": { "run_id": RUN, "status": "running" } }]),
    );
    assert_eq!(gate_state(&rt, "g-token"), Some(GateState::Closed(None)));
    apply_items(
        &mut rt,
        serde_json::json!([
            { "run_status": { "run_id": RUN, "status": "blocked_auth" } },
            { "gate": { "run_id": RUN, "gate_kind": "auth", "gate_ref": "g-token",
                        "headline": "Paste a GitHub token",
                        "auth_context": { "challenge_kind": "manual_token",
                                          "provider": "github" } } },
        ]),
    );
    assert_eq!(gate_state(&rt, "g-token"), Some(GateState::Open));
    type_token(&mut rt);
    click(&mut rt, "gate:g-token-token-send");
    assert_eq!(
        gate_state(&rt, "g-token"),
        Some(GateState::Resolving(GateDecision::Approve {
            always: false
        })),
        "sent: the card waits for the gateway"
    );
    assert!(
        rt.state
            .chat
            .as_ref()
            .is_some_and(|c| c.auth_token.is_none())
    );
}

/// Another surface answers the sign-in and the run parks again on the same
/// ref, both inside one batch: the card Rune sees is open with the same run
/// and ref, but it is a new park, so the text pasted into the old one is
/// dropped, never sent to the new one.
#[test]
fn a_re_park_in_one_batch_drops_the_old_parks_token() {
    let mut rt = runtime();
    type_token(&mut rt);
    apply_batch(
        &mut rt,
        vec![
            serde_json::json!([{ "run_status": { "run_id": RUN, "status": "running" } }]),
            serde_json::json!([
                { "run_status": { "run_id": RUN, "status": "blocked_auth" } },
                { "gate": { "run_id": RUN, "gate_kind": "auth", "gate_ref": "g-token",
                            "headline": "Paste a GitHub token",
                            "auth_context": { "challenge_kind": "manual_token",
                                              "provider": "github" } } },
            ]),
        ],
    );
    assert_eq!(gate_state(&rt, "g-token"), Some(GateState::Open));
    // The focused field may open again for the new park, empty.
    let left = rt.state.chat.as_ref().and_then(|c| {
        c.auth_token
            .as_ref()
            .map(|e| (e.park, e.input.text.clone()))
    });
    let new_park = rt
        .state
        .chat
        .as_ref()
        .and_then(|c| c.transcript.gate_park(RUN, "g-token"));
    assert!(
        left.as_ref()
            .is_none_or(|(park, text)| Some(*park) == new_park && text.is_empty()),
        "the old park's text is gone: {left:?}"
    );
    // Send on the new card: nothing typed into it, nothing goes.
    click(&mut rt, "gate:g-token-token-send");
    assert_eq!(
        gate_state(&rt, "g-token"),
        Some(GateState::Open),
        "no send happened"
    );
}

/// "Sign in" pressed in Mission Control used to end at this card, to be
/// pressed again. The page is given once, for that sign-in only.
#[test]
fn a_sign_in_pressed_in_mission_control_goes_on_to_its_page() {
    let mut rt = runtime();
    let pressed = |s: &mut State, gate: &str, ago: u64| {
        let since = std::time::Instant::now() - std::time::Duration::from_secs(ago);
        s.mission.signing_in = Some((gate.to_string(), since));
        super::auth_gate::pressed_page(s, "t1")
    };
    let s = &mut rt.state;
    let page = pressed(s, "g-oauth", 1).expect("its page");
    assert!(page.starts_with("https://accounts.example/"), "{page}");
    assert_eq!(super::auth_gate::pressed_page(s, "t1"), None, "once");
    assert_eq!(
        pressed(s, "g-token", 1),
        None,
        "a token is typed, not opened"
    );
    assert!(s.mission.signing_in.is_some(), "its link may still come");
    assert_eq!(pressed(s, "g-oauth", 60), None, "long given up");
    assert!(s.mission.signing_in.is_none());
}

/// A sign-in the gateway says nothing about names the account it needs.
#[test]
fn a_bare_sign_in_names_its_service() {
    let mut rt = runtime();
    apply_items(
        &mut rt,
        serde_json::json!([{ "gate": { "run_id": RUN, "gate_ref": "g-bare",
            "gate_kind": "auth", "headline": "Authentication required",
            "body": "Authenticate to continue this run.", "allow_always": false,
            "auth_context": { "challenge_kind": "oauth_url", "provider": "notion" } } }]),
    );
    let rows = &rt.state.chat.as_ref().expect("chat").rows;
    let told = rows.iter().find_map(|r| match &**r {
        Row::Gate {
            gate_ref,
            headline,
            body,
            ..
        } if gate_ref == "g-bare" => Some((headline.clone(), body.clone())),
        _ => None,
    });
    assert_eq!(told, Some(("Sign in to Notion".to_string(), None)));
}

/// The sheet reads the thread before "Sign in" is pressed there: nothing
/// new comes in afterwards to set the page going.
#[test]
fn a_sign_in_goes_on_from_a_thread_that_is_read_already() {
    let mut rt = runtime();
    assert!(rt.state.fixture, "opens no browser");
    let mut item = crate::mission::fixtures::day().attention.remove(0);
    item.kind = zlo_client::mission::AttentionKind::SignIn;
    item.source_ref = "g-oauth".into();
    item.thread_id = "t1".into();
    rt.update(move |s, tx| {
        s.mission.store.map.attention = vec![item];
        crate::mission::queue::answer(s, "g-oauth", "open_sign_in", tx);
    });
    assert!(rt.state.mission.signing_in.is_none(), "its page was opened");
}

/// A card left standing past its link's end used to send the person to log
/// in for nothing.
#[test]
fn a_link_that_ran_out_is_not_followed() {
    let mut rt = runtime();
    let gate = |ends: &str| {
        serde_json::json!([{ "gate": { "run_id": RUN, "gate_ref": "g-old",
            "gate_kind": "auth", "headline": "Authentication required",
            "body": "Authenticate to continue.", "allow_always": false,
            "auth_context": { "challenge_kind": "oauth_url", "provider": "notion",
                "authorization_url": "https://accounts.example/authorize",
                "expires_at": ends } } }])
    };
    let pressed = |rt: &mut Runtime<State>, asked: &str| {
        rt.state.mission.signing_in = Some((asked.into(), std::time::Instant::now()));
        super::auth_gate::pressed_page(&mut rt.state, "t1").is_some()
    };
    apply_items(&mut rt, gate("2020-01-01T00:00:00Z"));
    assert_eq!(gate_state(&rt, "g-old"), Some(GateState::Open));
    assert!(!pressed(&mut rt, "g-old"));
    // A new one comes, and the press goes on; the run names it as well.
    apply_items(&mut rt, gate("2999-01-01T00:00:00Z"));
    assert!(pressed(&mut rt, "g-old"));
    assert!(pressed(&mut rt, RUN));
}
