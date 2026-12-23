//! The chat's live stream from the app's side: which streams reopen when
//! the route changes, and what happens when a stream stops
//! for good.

use rune::{Env, Runtime};
use zlo_client::{StreamMessage, StreamStatus};

use crate::state::State;

fn offline_backend() -> zlo_client::Backend {
    let conn = zlo_client::Connection {
        base_url: "http://127.0.0.1:9".into(),
        token: zlo_client::Token::new("t").expect("token"),
        token_source: "test".into(),
    };
    zlo_client::Client::new(conn)
        .and_then(zlo_client::Backend::new)
        .expect("backend")
}

fn stream_gens(s: &State) -> (u64, u64) {
    let c = s.chat.as_ref().expect("chat");
    let side = c.side.chat.as_ref().expect("side chat");
    (c.stream_gen.0, side.state.stream_gen.0)
}

/// The same computer came back on another route: the thread in view is
/// already open, so reopening it does nothing, and both its streams must
/// move to the new backend instead of retrying the old route forever.
#[test]
fn a_route_refresh_moves_the_open_chats_streams() {
    let mut s = super::fixtures::test_state();
    super::fixtures::with_side_chat(&mut s, "side-1");
    s.rt.backend = Some(offline_backend());
    let before = stream_gens(&s);
    super::resubscribe_open(&mut s);
    let after = stream_gens(&s);
    assert_ne!(before.0, after.0, "the main chat resubscribed");
    assert_ne!(before.1, after.1, "the side chat resubscribed");
    let c = s.chat.as_ref().expect("chat");
    assert!(c.stream.is_some());
    assert!(
        c.side
            .chat
            .as_ref()
            .is_some_and(|side| side.state.stream.is_some())
    );
}

/// A stream that stops for good (401, a non-retryable error) shows its
/// error and drops the Reconnecting status (no retries are coming).
#[test]
fn a_terminal_close_ends_reconnecting() {
    let mut s = super::fixtures::test_state();
    s.page = crate::state::Page::Chat;
    s.conn = crate::state::Conn::Ready;
    s.chat = Some(super::ChatState::new("t1".into()));
    let generation = s.chat.as_ref().map(|c| c.stream_gen).expect("chat");
    let mut rt = Runtime::new(s, crate::view, (800., 600.), Env::new(true, 1.));
    let reconnecting = StreamStatus::Reconnecting {
        attempt: 7,
        delay_secs: 30,
    };
    rt.update_if(move |s, tx| {
        super::on_stream(
            s,
            "t1",
            generation,
            vec![StreamMessage::Status(reconnecting)],
            tx,
        )
    });
    assert_eq!(rt.state.chat.as_ref().map(|c| c.status), Some(reconnecting));
    // No band, ever: an idle CLI looks just like a lost connection.
    rt.frame(1. / 60.);
    assert!(rt.find("reconnect-banner").is_none(), "no reconnect band");
    rt.update_if(move |s, tx| {
        super::on_stream(
            s,
            "t1",
            generation,
            vec![StreamMessage::Closed {
                reason: "the gateway refused the stream (401 Unauthorized)".into(),
            }],
            tx,
        )
    });
    let c = rt.state.chat.as_ref().expect("chat");
    assert!(!matches!(c.status, StreamStatus::Reconnecting { .. }));
    assert!(
        c.error
            .as_deref()
            .is_some_and(|e| e.contains("Live updates stopped"))
    );
}
