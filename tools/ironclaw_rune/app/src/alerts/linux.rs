//! System notifications on Linux desktops through libnotify's `notify-send`
//! (Rune's notifications are macOS and Windows only), and the click on one.
//!
//! Each notification is posted from its own short-lived thread so the UI
//! thread never waits on `notify-send`. libnotify 0.8 and later take
//! `--action=default=Open --wait`: `notify-send` then stays until the
//! notification closes and prints `default` when it was clicked, which
//! brings ZLO to the front and routes through
//! [`crate::workspace::alert_clicked`] as the macOS click does. An older
//! `notify-send` refuses those options; the notification is then posted
//! plainly, without a click. No `notify-send` on the login PATH: skipped.
//!
//! The helpers are plain std code and build on every platform, so the tests
//! run on macOS too; only Linux posts through them.
#![cfg_attr(target_os = "macos", allow(dead_code))]

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune::AppHandle;

use crate::state::State;

/// The app, for routing a click back to its state.
static APP: OnceLock<AppHandle<State>> = OnceLock::new();

/// Clickable notifications whose `notify-send` is still waiting for them to
/// close. Some notification servers keep one in a tray until it is
/// dismissed, so past this many the rest are posted without a click rather
/// than holding a thread each.
const MAX_WAITING: usize = 32;
static WAITING: AtomicUsize = AtomicUsize::new(0);

/// The action `notify-send` prints when the notification's body is clicked.
const CLICK_ACTION: &str = "default";

pub(super) fn install(handle: AppHandle<State>) {
    let _ = APP.set(handle);
}

pub(super) fn post(tag: &str, title: &str, body: &str) {
    let Some(program) = crate::system::find_on_path("notify-send", &crate::system::search_path())
    else {
        tracing::debug!(tag, "no notify-send; notification skipped");
        return;
    };
    let (tag, title, body) = (tag.to_string(), title.to_string(), body.to_string());
    let spawned = std::thread::Builder::new()
        .name("zlo-notify".into())
        .spawn(move || show(&program, &tag, &title, &body));
    if let Err(e) = spawned {
        tracing::debug!(error = %e, "notification thread not started");
    }
}

/// How one posted notification ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    /// Clicked: ZLO comes to the front on its target.
    Clicked,
    /// Shown clickable, then closed or expired without a click.
    Closed,
    /// Shown without a click (an older `notify-send`, or no slot free).
    Plain,
    /// Not shown (logged).
    Failed,
}

/// Post one notification off the UI thread and route a click on it.
fn show(program: &Path, tag: &str, title: &str, body: &str) {
    let clickable = APP.get().is_some() && reserve_waiter();
    let shown = post_and_wait(program, tag, title, body, clickable);
    if clickable {
        WAITING.fetch_sub(1, Ordering::AcqRel);
    }
    if shown == Shown::Clicked {
        open(tag);
    }
}

/// Post one notification and, when `clickable`, wait for it to close.
/// Every child is waited on (`Command::output`), so none is left a zombie.
fn post_and_wait(program: &Path, tag: &str, title: &str, body: &str, clickable: bool) -> Shown {
    let plain = || match run(program, &args(title, body, false), tag) {
        Some(out) if out.status.success() => Shown::Plain,
        Some(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            tracing::debug!(tag, status = %out.status, stderr = %stderr.trim(), "notification not posted");
            Shown::Failed
        }
        None => Shown::Failed,
    };
    if !clickable {
        return plain();
    }
    let Some(out) = run(program, &args(title, body, true), tag) else {
        return Shown::Failed;
    };
    if out.status.success() {
        return if clicked(&String::from_utf8_lossy(&out.stdout)) {
            Shown::Clicked
        } else {
            Shown::Closed
        };
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if lacks_actions(&stderr) {
        tracing::debug!(
            tag,
            "notify-send predates --action/--wait; posting without a click"
        );
        return plain();
    }
    tracing::debug!(tag, status = %out.status, stderr = %stderr.trim(), "notification not posted");
    Shown::Failed
}

/// Take one of the [`MAX_WAITING`] slots, if one is free.
fn reserve_waiter() -> bool {
    WAITING
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < MAX_WAITING).then_some(n + 1)
        })
        .is_ok()
}

/// Run `notify-send` to completion, its output captured; `None` (logged)
/// when it could not start.
fn run(program: &Path, args: &[String], tag: &str) -> Option<Output> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    match out {
        Ok(out) => Some(out),
        Err(e) => {
            tracing::debug!(error = %e, tag, "notification not posted");
            None
        }
    }
}

/// Bring ZLO to the front on the notification's target.
fn open(tag: &str) {
    let Some(app) = APP.get() else { return };
    let tag = tag.to_string();
    app.open();
    app.update(move |s, _| crate::workspace::alert_clicked(s, &tag));
}

/// `notify-send`'s arguments: a clickable one names the default action and
/// waits for the notification to close. Options end at `--`, so a title or
/// body that starts with `-` is still text.
fn args(title: &str, body: &str, clickable: bool) -> Vec<String> {
    let mut args = vec!["--app-name=ZLO".to_string()];
    if clickable {
        args.push(format!("--action={CLICK_ACTION}=Open"));
        args.push("--wait".to_string());
    }
    args.extend(["--".to_string(), title.to_string(), body.to_string()]);
    args
}

/// Whether `notify-send --wait` reported a click on the notification: it
/// prints the invoked action's name on a line of its own.
fn clicked(stdout: &str) -> bool {
    stdout.lines().any(|l| l.trim() == CLICK_ACTION)
}

/// Whether a failed `notify-send` refused the click options because it is
/// older than libnotify 0.8 (GLib's "Unknown option --action=…"), rather
/// than failing for a reason a plain post would hit too.
fn lacks_actions(stderr: &str) -> bool {
    let e = stderr.to_ascii_lowercase();
    (e.contains("unknown option") || e.contains("unrecognized option"))
        && (e.contains("--action") || e.contains("--wait"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clickable_post_names_the_default_action_and_waits() {
        assert_eq!(
            args("Run finished", "Port the frontend", true),
            [
                "--app-name=ZLO",
                "--action=default=Open",
                "--wait",
                "--",
                "Run finished",
                "Port the frontend",
            ]
        );
    }

    #[test]
    fn a_plain_post_keeps_options_before_the_text() {
        assert_eq!(
            args("-rf", "--wait", false),
            ["--app-name=ZLO", "--", "-rf", "--wait"]
        );
    }

    #[test]
    fn only_the_default_action_counts_as_a_click() {
        assert!(clicked("default\n"));
        assert!(clicked("  default  \r\n"));
        assert!(!clicked(""), "closed or expired: nothing printed");
        assert!(!clicked("\n"));
        assert!(!clicked("defaults\n"));
        assert!(!clicked("open\n"));
    }

    #[test]
    fn an_old_notify_send_falls_back_and_other_failures_do_not() {
        // libnotify 0.7's GOption error.
        assert!(lacks_actions("Unknown option --action=default=Open\n"));
        assert!(lacks_actions("Unknown option --wait"));
        assert!(lacks_actions("notify-send: unrecognized option '--wait'"));
        assert!(!lacks_actions(
            "GDBus.Error:org.freedesktop.DBus.Error.ServiceUnknown: The name org.freedesktop.Notifications was not provided"
        ));
        assert!(!lacks_actions("Unknown option --frobnicate"));
        assert!(!lacks_actions(""));
    }

    #[test]
    fn waiting_slots_run_out_and_come_back() {
        let before = WAITING.load(Ordering::Acquire);
        let mut taken = 0;
        while reserve_waiter() {
            taken += 1;
        }
        assert_eq!(before + taken, MAX_WAITING);
        assert!(!reserve_waiter(), "full: posted without a click");
        WAITING.fetch_sub(taken, Ordering::AcqRel);
        assert!(reserve_waiter());
        WAITING.fetch_sub(1, Ordering::AcqRel);
    }

    /// A stand-in `notify-send` in a fresh folder: `script` is its shell
    /// body, and every call appends its arguments to `calls`.
    #[cfg(unix)]
    fn fake(script: &str) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let calls = dir.path().join("calls");
        let program = dir.path().join("notify-send");
        let body = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\n{script}\n",
            calls.display()
        );
        std::fs::write(&program, body).expect("write");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        (dir, program, calls)
    }

    #[cfg(unix)]
    fn calls(path: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// libnotify 0.8: the click is read off `--wait`'s output; a close
    /// without one is not a click.
    #[cfg(unix)]
    #[test]
    fn a_new_notify_send_reports_the_click() {
        let (_dir, program, log) = fake("echo default");
        let shown = post_and_wait(&program, "run:mac:t1", "Run finished", "Port", true);
        assert_eq!(shown, Shown::Clicked);
        assert_eq!(
            calls(&log),
            ["--app-name=ZLO --action=default=Open --wait -- Run finished Port"]
        );
        let (_dir, program, _) = fake("exit 0");
        assert_eq!(
            post_and_wait(&program, "t", "Run finished", "Port", true),
            Shown::Closed
        );
    }

    /// libnotify 0.7 refuses `--action`: the same notification is posted
    /// again without it, once.
    #[cfg(unix)]
    #[test]
    fn an_old_notify_send_still_shows_the_notification() {
        let (_dir, program, log) = fake(
            r#"case "$*" in *--action*) echo "Unknown option --action=default=Open" >&2; exit 1;; esac"#,
        );
        let shown = post_and_wait(&program, "t", "Approval needed", "Deploy", true);
        assert_eq!(shown, Shown::Plain);
        assert_eq!(
            calls(&log),
            [
                "--app-name=ZLO --action=default=Open --wait -- Approval needed Deploy",
                "--app-name=ZLO -- Approval needed Deploy",
            ]
        );
    }

    /// No notification server is no reason to post twice.
    #[cfg(unix)]
    #[test]
    fn other_failures_are_not_retried() {
        let (_dir, program, log) =
            fake("echo 'GDBus.Error:org.freedesktop.DBus.Error.ServiceUnknown' >&2; exit 1");
        assert_eq!(
            post_and_wait(&program, "t", "Run failed", "Port", true),
            Shown::Failed
        );
        assert_eq!(calls(&log).len(), 1);
        let (_dir, program, log) = fake("exit 0");
        assert_eq!(
            post_and_wait(&program, "t", "Run failed", "Port", false),
            Shown::Plain
        );
        assert_eq!(calls(&log), ["--app-name=ZLO -- Run failed Port"]);
        let missing = std::path::Path::new("/nonexistent/notify-send");
        assert_eq!(
            post_and_wait(missing, "t", "Run failed", "Port", true),
            Shown::Failed
        );
    }
}
