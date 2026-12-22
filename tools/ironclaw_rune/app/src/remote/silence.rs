//! The computer in use stops answering while its threads are on screen: it
//! went to sleep, left the network, or its ZLO is restarting. Nothing is
//! taken away for that. The screen says so, ZLO keeps looking for it over
//! every route it has, and what is open goes on when it is back.
//!
//! One request that got no answer is only a doubt (a cut connection, a busy
//! moment): ZLO asks the computer who it is, and only when that gets no
//! answer either is it said. Anything it does answer ends the doubt.
//!
//! The other computers follow the same rules in `peers_io.rs`; the launch,
//! where there is nothing to keep on screen yet, in `workspace::connection`.

use std::time::Duration;

use zlo_client::ClientError;
use zlo_client::environment_calls::fetch_descriptor;

use super::EnvState;
use super::connect::Problem;
use crate::jobs::{self, Generation};
use crate::state::{Conn, State};

/// From the first request without an answer to the first look: an engine
/// that only restarts is often back by then.
const FIRST_LOOK: Duration = Duration::from_millis(900);
/// Between two looks after that, in seconds.
const LOOKS: [u64; 6] = [2, 3, 5, 10, 15, 30];

/// The computer in use has not answered lately.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Silence {
    /// It was asked who it is and did not answer: worth telling.
    sure: bool,
    /// It answers and turns this app away, in words for the person.
    refused: Option<String>,
    /// How often it was looked for in vain.
    looks: usize,
    /// Names the next look: a later one replaces it.
    next: Generation,
}

/// What a request to the computer in use says about it. True when that
/// changed what the screen says.
pub(crate) fn listen<T>(s: &mut State, result: &Result<T, ClientError>) -> bool {
    match result {
        Err(ClientError::Network(_)) => {
            doubt(s);
            false
        }
        // Never sent.
        Err(ClientError::Config(_) | ClientError::NoToken(_) | ClientError::Away(_)) => false,
        // It answered, whatever it said.
        Ok(_) | Err(_) => heard(s),
    }
}

/// A request to it got no answer: look for it soon.
pub(crate) fn doubt(s: &mut State) {
    if s.fixture || !matches!(s.conn, Conn::Ready) || s.remote.silence.is_some() {
        return;
    }
    s.remote.silence = Some(Silence::default());
    look_after(s, FIRST_LOOK);
}

/// It answers again. True when it was said that it does not.
pub(crate) fn heard(s: &mut State) -> bool {
    let Some(was) = s.remote.silence.take() else {
        return false;
    };
    if !was.sure {
        return false;
    }
    tracing::debug!("the computer in use answers again");
    // What was missed meanwhile, now rather than at the next poll.
    back(s);
    crate::workspace::catch_up(s);
    true
}

/// The app is on a new connection: what the old one did is over.
pub(super) fn over(s: &mut State) {
    if s.remote.silence.take().is_some_and(|was| was.sure) {
        back(s);
    }
}

/// What failed or is still waiting because of the silence starts afresh.
fn back(s: &mut State) {
    s.workspace.computer.reset_for_switch();
    crate::chat::back_in_touch(s);
}

/// Someone is here to use it (the window came to the front, "Look again"):
/// look now instead of at the next turn.
pub(crate) fn look_now(s: &mut State) {
    if let Some(silence) = s.remote.silence.as_mut() {
        silence.looks = 0;
        look_after(s, Duration::ZERO);
    }
}

fn look_after(s: &mut State, delay: Duration) {
    let Some(silence) = s.remote.silence.as_mut() else {
        return;
    };
    let next = silence.next.bump();
    let due = move |s: &State| s.remote.silence.as_ref().is_some_and(|q| q.next == next);
    jobs::after_if(s, delay, move |s, _| {
        if due(s) {
            // Nobody at the window: it waits for them, no timer meanwhile.
            jobs::when_awake(s, move |s| {
                if due(s) {
                    look(s);
                }
            });
        }
        false
    });
}

/// The next look, a little later each time.
fn look_later(s: &mut State) {
    let Some(silence) = s.remote.silence.as_mut() else {
        return;
    };
    let secs = LOOKS[silence.looks.min(LOOKS.len() - 1)];
    silence.looks += 1;
    look_after(s, Duration::from_secs(secs));
}

/// Ask it who it is, where it last answered.
fn look(s: &mut State) {
    if s.remote.switching.is_some() {
        // On the way to another computer: if that fails, this goes on.
        return look_later(s);
    }
    let (Some(net), Some(backend)) = (super::net(), s.rt.backend.as_ref()) else {
        return look_later(s);
    };
    let origin = backend.client().connection().base_url.clone();
    let tag = s.remote.tag.clone();
    let delivery = s.rt.delivery();
    net.spawn(async move {
        let answer = fetch_descriptor(&origin, super::DESCRIPTOR_TIMEOUT).await;
        delivery.deliver(move |s, _| {
            if s.remote.tag != tag {
                return false;
            }
            match answer {
                Err(ClientError::Network(_)) => unanswered(s),
                // Any answer is one: an older ZLO has no such route.
                _ => heard(s),
            }
        });
    });
}

/// Nothing at its last address. True when that is news on screen.
fn unanswered(s: &mut State) -> bool {
    let Some(silence) = s.remote.silence.as_mut() else {
        return false;
    };
    let news = !std::mem::replace(&mut silence.sure, true);
    if news {
        tracing::debug!("the computer in use does not answer");
    }
    if super::backend_is_remote(s) && s.remote.switching.is_none() {
        // It may answer over another of its routes, or need its tunnel
        // opened again: `refused` or `connect::adopt` follows.
        super::connect::refresh(s);
    } else {
        look_later(s);
    }
    news
}

/// No route got through (`connect::failed`).
pub(super) fn no_route(s: &mut State, problem: &Problem) {
    let Some(silence) = s.remote.silence.as_mut() else {
        return;
    };
    silence.refused = match problem {
        Problem::Blocked(why) => Some(super::first_line(why)),
        Problem::Unreachable(_) => None,
    };
    look_later(s);
}

/// How the computer in use is when it does not answer; `None` while it does.
pub(crate) fn state(s: &State) -> Option<EnvState> {
    let silence = s.remote.silence.as_ref().filter(|q| q.sure)?;
    Some(match &silence.refused {
        Some(why) => EnvState::Blocked(why.clone()),
        None if super::asleep(s, &s.onboarding.computer.key()) => EnvState::Asleep,
        None => EnvState::Silent,
    })
}

/// Who does not answer, as a sentence begins: "Studio", or this computer's
/// own ZLO.
pub(crate) fn who(s: &State) -> String {
    if super::backend_is_remote(s) {
        s.onboarding.computer.label()
    } else {
        "ZLO's engine".into()
    }
}

/// One line for the status bar.
pub(crate) fn short(s: &State) -> Option<String> {
    let who = who(s);
    Some(match state(s)? {
        EnvState::Asleep => format!("{who} is asleep"),
        EnvState::Blocked(_) => format!("{who} is not connected"),
        _ => format!("{who} isn't answering, trying again"),
    })
}

/// What to know about it under an open thread.
pub(crate) fn sentence(s: &State) -> Option<String> {
    let who = who(s);
    Some(match state(s)? {
        EnvState::Asleep => {
            format!("{who} is asleep. This goes on as soon as it wakes.")
        }
        EnvState::Blocked(why) => why,
        _ => format!("{who} isn't answering. This goes on as soon as it is back."),
    })
}

#[cfg(test)]
pub(crate) fn fixture(s: &mut State, refused: Option<&str>) {
    s.remote.silence = Some(Silence {
        sure: true,
        refused: refused.map(str::to_string),
        ..Silence::default()
    });
}

#[cfg(test)]
#[path = "silence_tests.rs"]
mod tests;
