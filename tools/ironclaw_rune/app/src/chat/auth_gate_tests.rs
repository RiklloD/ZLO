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
    for gate in ["g-oauth", "g-token", "g-pair"] {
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
