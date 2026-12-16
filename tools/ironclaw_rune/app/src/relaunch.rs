//! Linux: after This computer's install, open the new window.
//!
//! An install there replaces both binaries of the desktop install
//! (`~/.local/share/zlo/app/{zlo,zlo-backend}`) and restarts the backend,
//! but the window that asked for it keeps running its old binary: macOS
//! quits and reopens ZLO.app (`install_app.sh`), Linux had nothing that
//! did. The window then ran the old build until someone quit it, and
//! "Update all" counted the install as failed ("ZLO did not restart").
//!
//! So once the install is done and this window's own file was replaced,
//! a detached waiter is started that opens the installed binary as soon as
//! this process has exited, and the window quits the way ⌘Q does (the
//! single-instance lock would hand a second window straight back to this
//! one while it still runs).
//!
//! An install this window did not ask for (another computer's "Update
//! all", `zlo update` in a terminal, `install-linux.sh`) replaces the same
//! files and restarts the backend, and this window would run its deleted
//! binary forever. So every updates poll also asks whether this window's
//! file was replaced ([`offer`]): if so a notice says "ZLO was updated ·
//! reopening in 5 s" with "Later", and the window then reopens the same
//! way.
//!
//! The updates poll ticks only while frames are pumped: a resting,
//! unfocused Linux window (battery saver on, a live inbox stream open) can
//! go minutes without one. So a background watcher ([`watch`]) also checks
//! every [`CHECK_EVERY`] and wakes the window the moment its file is
//! replaced.

#[cfg(any(target_os = "linux", test))]
use std::path::Path;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rune::Tx;

use crate::state::State;

/// How long the notice waits before the window reopens.
pub const REOPEN_IN: Duration = Duration::from_secs(5);
/// After "Later", how long before the notice comes back.
pub const ASK_AGAIN_AFTER: Duration = Duration::from_secs(30 * 60);

/// How often `offer_throttled` re-checks `/proc/self/exe` outside the
/// regular updates poll (for example when `Conn::Failed` / `UpdateApp`
/// gates off the normal poll).
pub const CHECK_EVERY: Duration = Duration::from_secs(5);

/// After the watcher saw the replacement (the notice is up, or "Later"
/// was pressed), how often it wakes the window again: the notice itself
/// decides whether to show, so this only needs to outlast "Later" rarely.
#[cfg(any(target_os = "linux", test))]
pub const WATCH_BACKOFF: Duration = Duration::from_secs(30);

/// How long the background watcher sleeps before its next look: every
/// [`CHECK_EVERY`] until it has seen this window's file replaced, then
/// [`WATCH_BACKOFF`].
#[cfg(any(target_os = "linux", test))]
pub fn watch_interval(seen_replaced: bool) -> Duration {
    if seen_replaced {
        WATCH_BACKOFF
    } else {
        CHECK_EVERY
    }
}

/// Linux: watch this window's binary off the UI thread, and the moment an
/// install replaced it, wake the window to offer the reopen ([`offer`]).
/// Never in fixtures or headless runs (the caller checks).
#[cfg(target_os = "linux")]
pub fn watch(handle: rune::AppHandle<State>) {
    let spawned = std::thread::Builder::new()
        .name("zlo-relaunch-watch".into())
        .spawn(move || {
            let mut seen = false;
            loop {
                std::thread::sleep(watch_interval(seen));
                seen = replacement().is_some();
                if seen {
                    handle.update_if(|s, _| offer(s));
                }
            }
        });
    if let Err(error) = spawned {
        tracing::debug!(%error, "could not start the binary-replacement watcher");
    }
}

#[cfg(not(target_os = "linux"))]
pub fn watch(_handle: rune::AppHandle<State>) {}

/// The "reopening on the new build" notice, kept in `State`.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct ReopenNotice {
    /// The notice shows; the window reopens at this moment.
    pub at: Option<Instant>,
    /// "Later" was pressed: no notice before this moment.
    pub later_until: Option<Instant>,
    /// Last time `offer_throttled` checked the binary on disk.
    pub last_checked: Option<Instant>,
    /// Bumped by each notice and each "Later": a timer from an older one
    /// does nothing.
    pub generation: u64,
}

impl ReopenNotice {
    /// Whether a notice should start now: this window's file was replaced,
    /// none shows, no update run of this window's own is going (it reopens
    /// the window itself), and "Later" has run out.
    pub fn due(&self, replaced: bool, own_run: bool, now: Instant) -> bool {
        replaced && !own_run && self.at.is_none() && self.later_until.is_none_or(|t| now >= t)
    }

    /// Show the notice: reopen at `now + REOPEN_IN`. Answers its generation.
    pub fn start(&mut self, now: Instant) -> u64 {
        self.generation += 1;
        self.at = Some(now + REOPEN_IN);
        self.later_until = None;
        self.generation
    }

    /// "Later": hide it, and ask again after [`ASK_AGAIN_AFTER`].
    pub fn later(&mut self, now: Instant) {
        self.generation += 1;
        self.at = None;
        self.later_until = Some(now + ASK_AGAIN_AFTER);
    }

    /// The timer of notice `generation` ran out and it still shows.
    pub fn fires(&self, generation: u64) -> bool {
        self.at.is_some() && self.generation == generation
    }
}

/// What `/proc/self/exe` names, for a process whose file was replaced
/// (renamed over) since it started: the path with ` (deleted)`.
#[cfg(any(target_os = "linux", test))]
const DELETED: &str = " (deleted)";

/// The installed binary to open instead of this one, when this process's
/// file (`exe`, as `/proc/self/exe` names it) was replaced and a binary
/// is in its place again; `None` when it still runs what is installed.
#[cfg(any(target_os = "linux", test))]
pub fn replaced_by(exe: &Path, is_file: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let installed = PathBuf::from(exe.to_str()?.strip_suffix(DELETED)?);
    is_file(&installed).then_some(installed)
}

/// The command that waits for process `pid` to exit, then opens `exe`:
/// under `systemd-run --user` when the session has systemd (so it is no
/// part of this window's scope, which ends with it), else plain `sh`.
#[cfg(any(target_os = "linux", test))]
pub fn waiter(pid: u32, exe: &Path, systemd: bool, unit: &str) -> (String, Vec<String>) {
    let script = r#"while kill -0 "$1" 2>/dev/null; do sleep 0.2; done; exec "$2""#;
    let mut args = vec![
        "-c".to_string(),
        script.to_string(),
        "zlo-relaunch".to_string(),
        pid.to_string(),
        exe.to_string_lossy().into_owned(),
    ];
    if !systemd {
        return ("/bin/sh".into(), args);
    }
    let mut wrapped = vec![
        "--user".to_string(),
        "--collect".to_string(),
        "--quiet".to_string(),
        format!("--unit={unit}"),
        "/bin/sh".to_string(),
    ];
    wrapped.append(&mut args);
    ("systemd-run".into(), wrapped)
}

/// True when `installed` sits inside the desktop install directory
/// (`$XDG_DATA_HOME/zlo/app` or `$HOME/.local/share/zlo/app`), so a dev
/// `cargo build` window never self-quits when recompiled.
#[cfg(target_os = "linux")]
fn in_installed_app_dir(installed: &Path) -> bool {
    let data_dir = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    let Some(app_dir) = data_dir.map(|d| d.join("zlo/app")) else {
        return false;
    };
    installed.starts_with(&app_dir)
}

/// The installed binary that replaced this window's own, when one did.
#[cfg(target_os = "linux")]
fn replacement() -> Option<PathBuf> {
    let exe = std::fs::read_link("/proc/self/exe").ok()?;
    let installed = replaced_by(&exe, Path::is_file)?;
    in_installed_app_dir(&installed).then_some(installed)
}

#[cfg(not(target_os = "linux"))]
fn replacement() -> Option<PathBuf> {
    None
}

/// Throttled check called from `polling::poll` ahead of the `Conn::Ready`
/// gate, so a foreign install that bumps the protocol version (or happens
/// while disconnected) still prompts the Linux window to reopen.
pub fn offer_throttled(s: &mut State) {
    let now = Instant::now();
    if s.remote
        .updates
        .reopen
        .last_checked
        .is_some_and(|last| now.saturating_duration_since(last) < CHECK_EVERY)
    {
        return;
    }
    s.remote.updates.reopen.last_checked = Some(now);
    offer(s);
}

/// Every updates poll: when an install replaced this window's binary
/// behind its back, show the notice and reopen on the new build once it
/// runs out. Never during an update run of this window's own: that one
/// reopens the window itself (`updates::run_update`, `everything.rs`).
/// Returns `true` when a new notice was started (so callers using
/// `update_if` avoid redundant redraws while "Later" holds).
pub fn offer(s: &mut State) -> bool {
    let now = Instant::now();
    let own_run =
        s.remote.updates.updating || s.remote.updates.downloading || s.remote.updates.fleet_run;
    if s.fixture
        || !s
            .remote
            .updates
            .reopen
            .due(replacement().is_some(), own_run, now)
    {
        return false;
    }
    tracing::debug!("this window's binary was replaced; offering to reopen");
    let generation = s.remote.updates.reopen.start(now);
    crate::jobs::after(s, REOPEN_IN, move |s, tx| {
        if s.remote.updates.reopen.fires(generation) {
            reopen_now(s, tx);
        }
    });
    tick(s, generation);
    true
}

/// Redraw the notice's seconds while it shows.
fn tick(s: &State, generation: u64) {
    crate::jobs::after_if(s, Duration::from_secs(1), move |s, _| {
        let showing = s.remote.updates.reopen.fires(generation);
        if showing {
            tick(s, generation);
        }
        showing
    });
}

/// "Reopen now", or the notice ran out: quit into the new build.
pub fn reopen_now(s: &mut State, tx: &mut Tx) {
    s.remote.updates.reopen.at = None;
    if arm() {
        tracing::debug!("reopening ZLO on the new build");
        crate::workspace::keys::quit(s, tx);
    } else {
        // Don't loop the 5 s notice on every poll if spawning the waiter failed.
        s.remote.updates.reopen.later(Instant::now());
    }
}

/// "Later" on the notice.
pub fn later(s: &mut State) {
    s.remote.updates.reopen.later(Instant::now());
}

/// Start the waiter for the binary that replaced this one. `false` when
/// nothing replaced it (or not on Linux): the window keeps running.
#[cfg(target_os = "linux")]
pub fn arm() -> bool {
    use std::process::{Command, Stdio};
    let Some(installed) = replacement() else {
        return false;
    };
    let systemd =
        std::env::var_os("INVOCATION_ID").is_some() || Path::new("/run/systemd/system").is_dir();
    let unit = format!(
        "zlo-relaunch-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    );
    let (program, args) = waiter(std::process::id(), &installed, systemd, &unit);
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    match command.spawn() {
        Ok(_) => true,
        Err(error) => {
            tracing::warn!(%error, "could not arm the window's relaunch after the update");
            false
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn arm() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_replaced_window_relaunches_and_into_the_installed_file() {
        let app = Path::new("/home/me/.local/share/zlo/app/zlo");
        let there = |p: &Path| p == app;
        assert_eq!(
            replaced_by(
                Path::new("/home/me/.local/share/zlo/app/zlo (deleted)"),
                there
            ),
            Some(app.to_path_buf())
        );
        // Still the installed file: nothing to do.
        assert_eq!(replaced_by(app, there), None);
        // Gone and not put back (an uninstall): nothing to open.
        assert_eq!(
            replaced_by(
                Path::new("/home/me/.local/share/zlo/app/zlo (deleted)"),
                |_| false
            ),
            None
        );
    }

    /// A replaced window offers to reopen once per notice, never during
    /// its own update run (that one reopens itself), and "Later" holds it
    /// off for a while, then it asks again.
    #[test]
    fn the_reopen_notice_shows_once_and_later_holds_it_off() {
        let now = Instant::now();
        let mut n = ReopenNotice::default();
        assert!(!n.due(false, false, now), "nothing replaced");
        assert!(
            !n.due(true, true, now),
            "this window's own run reopens itself"
        );
        assert!(n.due(true, false, now));
        let first = n.start(now);
        assert_eq!(n.at, Some(now + REOPEN_IN));
        assert!(!n.due(true, false, now), "one notice at a time");
        assert!(n.fires(first));
        n.later(now);
        assert!(!n.fires(first), "Later stops its timer");
        assert!(!n.due(true, false, now + Duration::from_secs(60)));
        assert!(n.due(true, false, now + ASK_AGAIN_AFTER));
        let second = n.start(now + ASK_AGAIN_AFTER);
        assert!(!n.fires(first) && n.fires(second));
    }

    /// The watcher looks every 5 s until it sees the replacement, then
    /// only every 30 s (the notice, or "Later", is in charge by then).
    #[test]
    fn the_watcher_checks_often_until_it_sees_the_replacement() {
        assert_eq!(watch_interval(false), CHECK_EVERY);
        assert_eq!(watch_interval(true), WATCH_BACKOFF);
        assert!(WATCH_BACKOFF > CHECK_EVERY);
        // Its wake-up is idempotent: a notice already showing is not
        // restarted, and "Later" still holds it off.
        let now = Instant::now();
        let mut n = ReopenNotice::default();
        assert!(n.due(true, false, now));
        n.start(now);
        assert!(!n.due(true, false, now + WATCH_BACKOFF));
        n.later(now);
        assert!(!n.due(true, false, now + WATCH_BACKOFF));
    }

    #[test]
    fn the_waiter_outlives_the_window_and_takes_no_shell_input() {
        let exe = Path::new("/home/me/my apps/zlo");
        let (program, args) = waiter(42, exe, true, "zlo-relaunch-1");
        assert_eq!(program, "systemd-run");
        assert_eq!(
            &args[..4],
            ["--user", "--collect", "--quiet", "--unit=zlo-relaunch-1"]
        );
        // The pid and the path are arguments, never spliced into the script.
        assert_eq!(&args[args.len() - 2..], ["42", "/home/me/my apps/zlo"]);
        assert!(!args[6].contains("my apps"));
        let (program, args) = waiter(42, exe, false, "u");
        assert_eq!(program, "/bin/sh");
        assert_eq!(args[0], "-c");
    }

    /// The waiter really waits for the pid, then runs the binary.
    #[cfg(unix)]
    #[test]
    fn the_waiter_opens_the_binary_once_the_window_is_gone() {
        use std::process::Command;
        let dir = tempfile::tempdir().expect("dir");
        let marker = dir.path().join("opened");
        let fake = dir.path().join("zlo");
        std::fs::write(&fake, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).expect("fake");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("mode");
        }
        let mut window = Command::new("sleep").arg("1").spawn().expect("window");
        let (program, args) = waiter(window.id(), &fake, false, "u");
        let mut waiter = Command::new(program).args(args).spawn().expect("waiter");
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(!marker.exists(), "nothing opens while the window runs");
        window.wait().expect("window exits");
        waiter.wait().expect("waiter ran");
        assert!(marker.exists(), "the new binary was opened");
    }
}
