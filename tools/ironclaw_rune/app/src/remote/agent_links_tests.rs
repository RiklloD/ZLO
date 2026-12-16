use std::time::Instant;

use zlo_client::environments::THIS_MAC;
use zlo_client::peer_link_pair::{Blocker, BothWays, LinkState};

use super::*;
use crate::onboarding::gateway::Computer;
use crate::remote::peers::{Peer, PeerConn};

fn state() -> State {
    let mut s = crate::chat::fixtures::test_state();
    s.fixture = true;
    s.remote.peers.insert_fixture(Peer::fixture(
        Computer::remote("env-b", "Fedora"),
        PeerConn::Ready,
    ));
    s
}

fn running(s: &mut State, run: u64) {
    let row = s.remote.agent_links.rows.entry("env-b".into()).or_default();
    row.running = Some(run);
}

fn both(out: LinkState, back: LinkState) -> BothWays {
    BothWays {
        here_to_there: out,
        there_to_here: back,
    }
}

fn text(s: &State) -> Line {
    line(s, "env-b", "Fedora").expect("a line")
}

#[test]
fn both_directions_linked_reads_as_two_checks() {
    let mut s = state();
    running(&mut s, 1);
    assert_eq!(text(&s).text, "Linking agents with Fedora…");
    assert!(finished(
        &mut s,
        "env-b",
        1,
        Ok(both(LinkState::Linked, LinkState::Kept))
    ));
    let l = text(&s);
    assert_eq!(l.tone, Tone::Good);
    assert!(l.text.contains("→ Fedora ✓"), "{}", l.text);
    assert!(l.text.contains("Fedora →"), "{}", l.text);
    assert!(!l.can_link);
    assert_eq!(s.remote.agent_links.rows["env-b"].retry_at, None);
}

/// A blocked direction is said in words, with the fix, and the other
/// computer's reach to this one names Tailscale access here.
#[test]
fn a_blocked_direction_says_why_and_offers_link_both_ways() {
    let mut s = state();
    running(&mut s, 1);
    finished(
        &mut s,
        "env-b",
        1,
        Ok(both(
            LinkState::Kept,
            LinkState::Blocked(Blocker::TargetUnreachableAddress),
        )),
    );
    let l = text(&s);
    assert_eq!(l.tone, Tone::Warn);
    assert!(l.can_link);
    let here = zlo_client::os_words::THIS_COMPUTER;
    assert!(
        l.text.contains(&format!(
            "Fedora can't reach {here} yet: turn on Tailscale access on {here}"
        )),
        "{}",
        l.text
    );
    assert!(l.text.contains("--operator=$USER"), "{}", l.text);

    // The other way round names the other computer; an older side says
    // which one to update.
    running(&mut s, 2);
    finished(
        &mut s,
        "env-b",
        2,
        Ok(both(
            LinkState::Blocked(Blocker::TargetNeedsUpdate),
            LinkState::Blocked(Blocker::HolderNeedsUpdate),
        )),
    );
    let l = text(&s).text;
    assert!(l.contains("update IronClaw on Fedora"), "{l}");
    assert_eq!(l.matches("update IronClaw on Fedora").count(), 2, "{l}");
}

/// A blocked computer is tried again only after a wait that doubles; a
/// reply from a pass that is no longer current is dropped.
#[test]
fn blocked_computers_retry_with_a_growing_wait() {
    let mut s = state();
    running(&mut s, 1);
    let blocked = || {
        Ok(both(
            LinkState::Blocked(Blocker::Failed("refused".into())),
            LinkState::Kept,
        ))
    };
    assert!(
        !finished(&mut s, "env-b", 7, blocked()),
        "not the pass in flight"
    );
    assert!(finished(&mut s, "env-b", 1, blocked()));
    let first = s.remote.agent_links.rows["env-b"].retry_at.expect("a wait");
    window_active(&mut s);
    assert!(
        !s.remote.agent_links.rows["env-b"].due,
        "the wait is not over"
    );

    s.remote.agent_links.rows.get_mut("env-b").unwrap().retry_at = Some(Instant::now());
    window_active(&mut s);
    assert!(s.remote.agent_links.rows["env-b"].due);

    running(&mut s, 2);
    finished(&mut s, "env-b", 2, blocked());
    let second = s.remote.agent_links.rows["env-b"].retry_at.expect("a wait");
    assert!(second - Instant::now() > first - Instant::now() + RETRY_FIRST / 2);

    // "Link both ways" tries at once.
    link_now(&mut s, "env-b");
    let row = &s.remote.agent_links.rows["env-b"];
    assert!(row.due && row.retry_at.is_none());
}

#[test]
fn nothing_is_said_for_this_mac_a_light_install_or_a_computer_not_connected() {
    let mut s = state();
    assert!(line(&s, THIS_MAC, "This Mac").is_none());
    assert!(line(&s, "env-unknown", "Box").is_none());
    s.remote.app_only = true;
    assert!(line(&s, "env-b", "Fedora").is_none());
    s.remote.app_only = false;
    let pending = text(&s);
    assert!(pending.can_link);
    assert_eq!(pending.text, "Agents not linked with Fedora yet");
}
