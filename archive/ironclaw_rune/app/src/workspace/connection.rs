//! Connection lifecycle, reconnect handling, and local-gateway triage.

use super::polling::{session_import_tick, start_polling};
use super::*;
use zlo_client::os_words::THIS_COMPUTER;

pub(super) fn connect(s: &mut State) {
    crate::remote::connect(s);
}

/// What shows once a computer answered.
pub(crate) enum Landing {
    /// The same computer over another route: whatever is on screen stays.
    Stay,
    /// This thread when it is still there, else its first one.
    Reopen(Option<String>),
}

/// The computer answered (`remote::connect`): show its threads, landing on
/// `landing`.
pub(crate) fn connected(
    s: &mut State,
    session: zlo_client::wire::SessionInfo,
    list: zlo_client::inbox::InboxListResponse,
    landing: Landing,
    tx: &mut Tx,
) {
    // The launch (or failure) screen giving way to the app is what the
    // person is waiting on: this one reply crossfades (`shell::view`). A
    // route refresh, already on the app, lands as replies do.
    let first = !matches!(s.conn, Conn::Ready);
    if first {
        tx.animated();
    }
    s.workspace.connect_attempt = 0;
    if !crate::remote::backend_is_remote(s) {
        // This Mac's backend answers: its last startup error is history.
        crate::service::clear_startup_failure();
    }
    s.session = Some(session);
    inbox::apply(s, list);
    s.conn = Conn::Ready;
    // The launch's tailnet scan: own computers to offer or pair back with.
    crate::remote::tailnet_offer::connected(s);
    // First-run setup decides before the launch import.
    crate::onboarding::decide(s);
    start_polling(s);
    status::start(s);
    // Plugins' slots: read once per connection, again on lifecycle changes.
    crate::plugins::refresh_slots(s);
    // An explicit `(computer, thread)` intent (`peers::focus_thread`) takes
    // precedence over the draft default computer and `last_thread`, and opens
    // the thread even when it is absent from the inbox list.
    // Every landing ends it: a stale one (another computer, an older
    // attempt) is dropped here and can never fire later.
    if let Some(pending) = s
        .remote
        .pending_thread
        .take()
        .filter(|p| p.computer == s.onboarding.computer.key() && p.live(s))
    {
        s.workspace.carried_draft = None;
        open_thread(s, pending.thread_id);
        return;
    }
    let Landing::Reopen(reopen) = landing else {
        return;
    };
    // An unsent triage draft follows the computer it now talks to, and
    // stays on screen instead of the last thread opened there.
    let triage_draft = triage::connected(s);
    if triage_draft || draft::runs_on::connected(s) {
        return;
    }
    // Mission Control stays: a thread opens there when the person opens it.
    if s.page == Page::Mission {
        if first {
            crate::mission::open(s);
        }
        return;
    }
    let reopen = reopen.filter(|id| {
        let row = s.workspace.inbox.row(id);
        row.is_some_and(|r| r.profile_id != crate::mission::bar::NOVA)
    });
    match reopen.or_else(|| inbox::first_open(s)) {
        Some(first) => open_thread(s, first),
        // Nothing open: a fresh draft in the default profile.
        None => {
            draft::start_on_default_computer(s, zlo_client::profiles::DEFAULT_PROFILE_ID.into())
        }
    }
}

/// The app is leaving its computer: an unsent triage draft is kept for the
/// next one (`remote::connect::reset_for_switch`, before the draft goes).
pub(crate) fn carry_triage(s: &mut State) {
    triage::carry(s);
}

/// ⌘K "Triage an issue", and its reply landing (tests drive the switch).
/// Connect again, to the computer setup switched to.
pub fn reconnect(s: &mut State) {
    s.workspace.connect_attempt = 0;
    // A switch needs a launch's grace: this Mac's gateway may be starting.
    s.launched = Instant::now();
    connect(s);
}

/// Setup is over: the launch-time session import it held back runs now
/// (the backend runs it only when due).
pub fn release_session_import(s: &mut State) {
    session_import_tick(s, zlo_client::session_import::ImportTrigger::Launch);
}

/// A coding-agent CLI turned up since launch (an install, the live
/// rescan): the backend imports its terminal sessions when they were never
/// read.
pub fn cli_found(s: &mut State) {
    session_import_tick(s, zlo_client::session_import::ImportTrigger::Launch);
}

/// Read the inbox again (after setup imported threads).
/// A prompt went out in `thread_id`: its sidebar card shows Working now.
pub fn prompt_sent(s: &mut State, thread_id: &str) {
    inbox::note_sent(s, thread_id);
}

/// The send to `thread_id` failed: its card stops showing Working.
pub fn send_failed(s: &mut State, thread_id: &str) {
    inbox::forget_sent(s, thread_id);
}

/// The computer in use answers again after a silence: read what the window
/// shows of it now instead of at the next poll.
pub(crate) fn catch_up(s: &mut State) {
    refresh_inbox(s);
    refresh_unread(s);
    status::refresh_status(s);
}

pub fn refresh_inbox(s: &mut State) {
    inbox::refresh(s);
    crate::remote::peers::refresh(s);
}

/// The connection screen's "Try again": also brings this Mac's gateway
/// back after a Stop from the Operator page, when ZLO runs it
/// (`remote::sync_local_backend`, called by every connect).
pub fn retry_connect(s: &mut State) {
    s.workspace.connect_attempt = 0;
    connect(s);
}

/// Show the problem, and retry on a schedule when the computer is simply
/// not reachable yet (this Mac's gateway starts after the app at login, or
/// is restarting; a remote may be waking up).
pub(crate) fn connect_failed(s: &mut State, problem: crate::remote::connect::Problem) {
    use crate::remote::connect::Problem;
    let generation = s.workspace.connect_gen;
    let (network, message) = match problem {
        Problem::Unreachable(m) => (true, m),
        Problem::Blocked(m) => (false, m),
    };
    let local = !crate::remote::backend_is_remote(s);
    // This app's backend already stopped with its own error: show that now
    // rather than waiting out the grace and then a vaguer symptom.
    let crashed = (network && local && crate::remote::runs_local_backend(s))
        .then(crate::service::startup_failure)
        .flatten();
    if network
        && local
        && crashed.is_none()
        && crate::remote::runs_local_backend(s)
        && s.launched.elapsed() < STARTUP_GRACE
    {
        // Still booting: stay on the loading screen and knock again soon,
        // probing quickly right after launch (localhost ECONNREFUSED is <1 ms)
        // so the UI connects within ~15 ms of the backend binding its port,
        // then backing off to `STARTUP_POLL`.
        s.conn = Conn::Connecting;
        let elapsed = s.launched.elapsed();
        let delay = if elapsed < Duration::from_millis(500) {
            Duration::from_millis(30)
        } else if elapsed < Duration::from_millis(1500) {
            Duration::from_millis(60)
        } else {
            STARTUP_POLL
        };
        jobs::after(s, delay, move |s, _| {
            if s.workspace.connect_gen == generation && matches!(s.conn, Conn::Connecting) {
                connect(s);
            }
        });
        return;
    }
    tracing::warn!(error = %message, attempt = s.workspace.connect_attempt, "gateway connection failed");
    let attempt = s.workspace.connect_attempt;
    let retry_in = network.then(|| CONNECT_RETRY[attempt.min(CONNECT_RETRY.len() - 1)]);
    s.conn = Conn::Failed {
        message: match crashed {
            Some(error) => format!(
                "ZLO's engine on {THIS_COMPUTER} stopped while starting:\n\n{error}\n\n\
                 ZLO keeps trying. Triage looks into it for you."
            ),
            None if network && local => {
                friendly_unreachable(&message, crate::remote::runs_local_backend(s))
            }
            None => message,
        },
        retry_in,
    };
    let Some(secs) = retry_in else { return };
    s.workspace.connect_attempt += 1;
    jobs::after(s, Duration::from_secs(secs), move |s, _| {
        if s.workspace.connect_gen == generation && matches!(s.conn, Conn::Failed { .. }) {
            connect(s);
        }
    });
}

/// The failure screen's "Triage": `zlo triage` in Terminal, by the full
/// path of this Mac's backend binary, so it works with the backend down
/// and without `zlo` on the PATH (triage reads no config and starts no
/// runtime). Runs with the app's data folder when the app was given one.
pub(crate) fn triage_in_terminal(s: &mut State) {
    let Some(backend) = crate::service::backend_binary() else {
        note_on_failure(
            s,
            "ZLO could not find its command-line tool. Reinstall ZLO, then try again.",
        );
        return;
    };
    // The data folder the app's backend runs on (also under the legacy
    // `IRONCLAW_REBORN_HOME` or the pre-ZLO folder), so Terminal's triage
    // reads that backend's logs whatever its own environment says.
    let home = zlo_client::reborn_home().ok();
    let command = triage_command(&backend, home.as_deref().map(std::path::Path::as_os_str));
    if s.fixture {
        return;
    }
    let shown = command.clone();
    jobs::blocking(
        s,
        move || crate::terminal::run(&command),
        move |s, result, _| {
            if let Err(e) = result {
                tracing::warn!(error = %e, "Terminal did not open for triage");
                note_on_failure(s, &terminal_failed_note(&shown));
            }
        },
    );
}

/// Terminal would not open: say exactly what to run, rather than "copy the
/// command" with no command on screen.
pub(super) fn terminal_failed_note(command: &str) -> String {
    format!(
        "{} did not open. In a terminal, run:\n{command}",
        zlo_client::mac_or!("Terminal", "The terminal")
    )
}

/// The shell line for [`triage_in_terminal`].
pub(super) fn triage_command(
    backend: &std::path::Path,
    zlo_home: Option<&std::ffi::OsStr>,
) -> String {
    use crate::terminal::shell_quote;
    let run = format!("{} triage", shell_quote(&backend.display().to_string()));
    match zlo_home.filter(|h| !h.is_empty()) {
        Some(home) => format!(
            "ZLO_HOME={} {run}",
            shell_quote(&std::path::Path::new(home).display().to_string())
        ),
        None => run,
    }
}

/// Add `line` under the failure screen's message, once.
fn note_on_failure(s: &mut State, line: &str) {
    if let Conn::Failed { message, .. } = &mut s.conn
        && !message.contains(line)
    {
        message.push_str("\n\n");
        message.push_str(line);
    }
}

/// This Mac's gateway is not answering: say what to do.
pub(super) fn friendly_unreachable(message: &str, runs_local: bool) -> String {
    if runs_local {
        format!(
            "{message}\n\nZLO starts its engine when the app opens; the first start can take \
             a minute. If this keeps happening, Triage looks into it for you."
        )
    } else {
        format!(
            "{message}\n\n\"Run ZLO on {THIS_COMPUTER}\" is off in Settings → Computers, so ZLO does not start it. \
             Start `zlo serve` yourself, turn the switch on, or pick another computer."
        )
    }
}

#[cfg(test)]
pub(crate) mod triage_test {
    use super::*;

    /// The app connected again (or to a new computer).
    pub(crate) fn connected(s: &mut State) -> bool {
        triage::connected(s)
    }

    pub(crate) fn start(s: &mut State) {
        triage::start(s);
    }

    /// The prepare reply for the open draft, as asked of `computer` (the
    /// one in use when `None`).
    pub(crate) fn land(
        s: &mut State,
        computer: Option<&str>,
        result: Result<zlo_client::triage_calls::PrepareTriageResponse, zlo_client::ClientError>,
    ) {
        let Some(generation) = s.workspace.draft.as_ref().map(|d| d.generation) else {
            return;
        };
        let computer = computer.map_or_else(|| s.onboarding.computer.key(), str::to_string);
        triage::prepared(s, generation, &computer, result);
    }

    pub(crate) fn send_block(s: &State) -> Option<String> {
        triage::send_block(s)
    }

    pub(crate) fn is_ready(s: &State) -> bool {
        matches!(triage::link(s), Some(triage::Link::Ready { .. }))
    }
}
