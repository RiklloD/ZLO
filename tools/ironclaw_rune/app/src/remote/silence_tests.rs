use std::time::Duration;

use rune::{Env, Runtime};
use zlo_client::environment_access::ENVIRONMENT_PROTOCOL_VERSION;
use zlo_client::environments::{Active, Route, SavedEnvironment};

use super::*;
use crate::jobs::harness::Pump;
use crate::onboarding::gateway::Computer;
use crate::remote::{connect, state_of};
use crate::state::Page;
use crate::test_gateway::{Answer, Gateway};

const WHO: &str = "/.well-known/ironclaw/environment";
const LONG: Duration = Duration::from_secs(8);

fn inbox() -> Answer {
    Answer::ok(r#"{"rows":[],"profiles":[],"last_used_profile_id":null}"#)
}

fn descriptor(id: &str, label: &str) -> Answer {
    Answer::ok(
        serde_json::json!({
            "environment_id": id, "label": label, "server_version": "0.41.0",
            "protocol_version": ENVIRONMENT_PROTOCOL_VERSION,
            "pairing": ["one_time_code"], "tailnet_url": null,
            "addresses": [], "peer_links": false
        })
        .to_string(),
    )
}

/// A gateway that serves "Studio" as a working ZLO does.
fn studio() -> Gateway {
    let gw = Gateway::start(vec![Answer::fail()]);
    gw.route(WHO, descriptor("env-studio", "Studio"));
    gw.route("/session", Answer::ok(r#"{"tenant_id":"t","user_id":"u"}"#));
    gw.route("/inbox", inbox());
    gw
}

/// Everything asked of `gw` from now on gets no answer.
fn gone(gw: &Gateway) {
    for path in [WHO, "/session", "/inbox"] {
        gw.route(path, Answer::drop_connection());
    }
}

/// Working on Studio, reachable at each of `at`, over the first.
fn on_studio(at: &[&Gateway]) -> (State, Pump) {
    let mut s = crate::chat::fixtures::test_state();
    s.fixture = false;
    s.workspace.window_active = true;
    let pump = Pump::install(&mut s);
    s.remote.registry.run_local_backend = false;
    s.remote.registry.upsert(SavedEnvironment {
        environment_id: "env-studio".into(),
        label: "Studio".into(),
        routes: at.iter().map(|g| Route::for_origin(&g.base_url)).collect(),
        legacy_token: false,
    });
    s.remote.tokens.set("env-studio", "tok").expect("token");
    s.remote.registry.active = Active::Environment("env-studio".into());
    connect::adopt(&mut s, Computer::remote("env-studio", "Studio"), None);
    s.rt.backend = Some(at[0].backend());
    s.session = serde_json::from_str(r#"{"tenant_id":"t","user_id":"u"}"#).ok();
    s.conn = Conn::Ready;
    (s, pump)
}

fn how(s: &State) -> EnvState {
    state_of(s, "env-studio")
}

#[test]
fn a_computer_that_drops_out_is_said_and_picked_up_again() {
    let gw = studio();
    let (mut s, mut pump) = on_studio(&[&gw]);
    crate::workspace::refresh_inbox(&mut s);
    pump.run_for(&mut s, Duration::from_millis(300));
    assert_eq!(how(&s), EnvState::Connected);
    assert_eq!(s.remote.silence, None);

    gone(&gw);
    crate::workspace::refresh_inbox(&mut s);
    assert!(pump.until(&mut s, LONG, |s| how(s) == EnvState::Silent));
    assert!(matches!(s.conn, Conn::Ready), "nothing is taken off screen");
    assert_eq!(
        short(&s).as_deref(),
        Some("Studio isn't answering, trying again")
    );

    // It is back: found without anyone asking, and its list is read.
    let read = gw.requests_to("/inbox");
    gw.route("/session", Answer::ok(r#"{"tenant_id":"t","user_id":"u"}"#));
    gw.route("/inbox", inbox());
    gw.route(WHO, descriptor("env-studio", "Studio"));
    assert!(pump.until(&mut s, LONG, |s| how(s) == EnvState::Connected));
    assert_eq!(s.remote.silence, None);
    pump.run_for(&mut s, Duration::from_millis(400));
    assert!(gw.requests_to("/inbox") > read, "what was missed is read");
}

#[test]
fn one_lost_request_is_never_said() {
    let gw = studio();
    let (mut s, mut pump) = on_studio(&[&gw]);
    gw.route("/inbox", Answer::drop_connection());
    crate::workspace::refresh_inbox(&mut s);
    assert!(pump.until(&mut s, LONG, |s| s.remote.silence.is_some()));
    assert_eq!(how(&s), EnvState::Connected, "only a doubt so far");
    // It says who it is: the doubt is over, and was never on screen.
    assert!(pump.until(&mut s, LONG, |s| s.remote.silence.is_none()));
    assert_eq!(gw.requests_to("/session"), 0, "no new connection was made");
}

#[test]
fn it_goes_on_over_another_route() {
    let (near, far) = (studio(), studio());
    let (mut s, mut pump) = on_studio(&[&near, &far]);
    s.page = Page::Computers;
    gone(&near);
    crate::workspace::refresh_inbox(&mut s);
    assert!(pump.until(&mut s, LONG, |s| {
        s.rt.backend
            .as_ref()
            .is_some_and(|b| b.client().connection().base_url == far.base_url)
    }));
    assert_eq!(how(&s), EnvState::Connected);
    assert_eq!(s.page, Page::Computers, "the page in view stays");
}

#[test]
fn a_computer_that_turns_this_app_away_says_why() {
    let gw = studio();
    let (mut s, mut pump) = on_studio(&[&gw]);
    s.remote.silence = Some(Silence {
        sure: true,
        ..Silence::default()
    });
    no_route(
        &mut s,
        &Problem::Blocked("Studio turned this computer's token down.\n\nPair it again.".into()),
    );
    assert_eq!(
        how(&s),
        EnvState::Blocked("Studio turned this computer's token down.".into())
    );
    assert_eq!(short(&s).as_deref(), Some("Studio is not connected"));
    // An answer to anything ends that too.
    crate::workspace::refresh_inbox(&mut s);
    assert!(pump.until(&mut s, LONG, |s| how(s) == EnvState::Connected));
}

#[test]
fn the_window_in_the_back_does_not_keep_looking() {
    let gw = studio();
    let (mut s, mut pump) = on_studio(&[&gw]);
    gone(&gw);
    s.workspace.window_active = false;
    s.look.battery.set_active(false);
    doubt(&mut s);
    pump.run_for(&mut s, FIRST_LOOK + Duration::from_millis(400));
    assert_eq!(gw.requests_to(WHO), 0);
    s.workspace.window_active = true;
    s.look.battery.set_active(true);
    look_now(&mut s);
    assert!(pump.until(&mut s, LONG, |s| how(s) == EnvState::Silent));
}

/// The open thread says once that its computer is out of reach, in place of
/// what failed because of it, and the words go when it is back.
#[test]
fn an_open_thread_says_it_once() {
    let mut s = crate::chat::fixtures::test_state();
    s.conn = Conn::Ready;
    s.page = Page::Chat;
    s.onboarding.computer = Computer::remote("env-studio", "Studio");
    s.chat = Some(crate::chat::ChatState::new("t1".into()));
    fixture(&mut s, None);
    crate::chat::set_error(&mut s, "t1", "ZLO's engine isn't answering");
    assert_eq!(
        s.chat.as_ref().and_then(|c| c.error.as_deref()),
        Some("Studio isn't answering.")
    );
    let mut rt = Runtime::new(s, crate::view, (900., 700.), Env::new(true, 1.));
    rt.frame(1. / 60.);
    assert!(rt.find("chat-silent-text").is_some());
    assert!(rt.find("chat-error-text").is_none(), "said once");
    rt.update(|s, _| {
        crate::chat::set_error(
            s,
            "t1",
            "ZLO's engine isn't answering. Your message was not sent.",
        );
    });
    rt.frame(1. / 60.);
    assert!(rt.find("chat-error-text").is_some(), "this is news");
    // The next read fails as well: what became of the message stays said.
    rt.update(|s, _| crate::chat::set_error(s, "t1", "ZLO's engine isn't answering"));
    rt.frame(1. / 60.);
    assert!(rt.find("chat-error-text").is_some(), "still there");
    rt.update(|s, _| {
        heard(s);
    });
    for _ in 0..90 {
        rt.frame(1. / 60.);
    }
    assert!(rt.find("chat-silent-text").is_none());
    assert_eq!(rt.state.chat.as_ref().and_then(|c| c.error.clone()), None);
}

/// This computer's own ZLO goes by what it is, not by the computer's name.
#[test]
fn here_it_is_the_engine_that_does_not_answer() {
    let mut s = crate::chat::fixtures::test_state();
    s.conn = Conn::Ready;
    fixture(&mut s, None);
    assert_eq!(
        sentence(&s).as_deref(),
        Some("ZLO's engine isn't answering. This goes on as soon as it is back.")
    );
}
