//! `job.rs`: Linux windows still running the window binary an install
//! replaced. A window with Rune's `relaunch.rs` reopens itself on the new
//! build within seconds; an older or hung one is reopened from here.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::Context as _;

use super::{process_exe, terminate};

/// How long a Linux window still running the replaced window binary gets
/// to reopen itself (a window with `relaunch.rs` takes ~6–8 s) before the
/// updater reopens it.
pub(super) const STALE_WINDOW_GRACE: Duration = Duration::from_secs(15);
pub(super) const STALE_WINDOW_POLL: Duration = Duration::from_millis(500);

/// Whether `exe` (as `/proc/<pid>/exe` names it) is `window` after an
/// install replaced that file: the kernel then appends ` (deleted)`.
pub(crate) fn runs_replaced(exe: &Path, window: &Path) -> bool {
    exe.to_str()
        .and_then(|exe| exe.strip_suffix(" (deleted)"))
        .is_some_and(|exe| Path::new(exe) == window)
}

/// Wait up to `grace` (looking every `poll`) for the windows `stale` names
/// to exit by themselves; `reopen` each one still running after that.
/// Answers the pids reopened. A window that exited in time is never
/// reopened, so it is never armed twice.
pub(crate) fn reopen_stale_windows_with(
    grace: Duration,
    poll: Duration,
    stale: &mut dyn FnMut() -> Vec<u32>,
    sleep: &mut dyn FnMut(Duration),
    reopen: &mut dyn FnMut(u32) -> anyhow::Result<()>,
) -> Vec<u32> {
    let mut waited = Duration::ZERO;
    let left = loop {
        let left = stale();
        if left.is_empty() || waited >= grace {
            break left;
        }
        let nap = poll.min(grace - waited);
        sleep(nap);
        waited += nap;
    };
    left.into_iter()
        .filter(|pid| match reopen(*pid) {
            Ok(()) => true,
            Err(error) => {
                tracing::debug!(pid, error = %format!("{error:#}"), "update: could not reopen a stale window");
                false
            }
        })
        .collect()
}

/// The processes (other than this one) still running `window` after the
/// install replaced it, from `/proc` (Linux only; elsewhere none).
pub(super) fn replaced_windows(window: &Path) -> Vec<u32> {
    if !cfg!(target_os = "linux") {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new(); // silent-ok: without /proc no window is known, and none is stopped
    };
    let me = std::process::id();
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| *pid != me)
        .filter(|pid| process_exe(*pid).is_some_and(|exe| runs_replaced(&exe, window)))
        .collect()
}

/// The command that waits for process `pid` to exit, then opens `exe`:
/// under `systemd-run --user` when the session has systemd (so it is part
/// of neither the window's scope nor this job's unit), else plain `sh`.
/// The same waiter the window arms itself (Rune's `relaunch.rs`).
pub(crate) fn relaunch_waiter(
    pid: u32,
    exe: &Path,
    systemd: bool,
    unit: &str,
) -> (String, Vec<String>) {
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

/// Arm the waiter that opens `window` once `pid` exits, then SIGTERM
/// `pid`. Never stops a window nothing would reopen.
pub(super) fn reopen_window(pid: u32, window: &Path) -> anyhow::Result<()> {
    let systemd =
        std::env::var_os("INVOCATION_ID").is_some() || Path::new("/run/systemd/system").is_dir();
    let unit = format!(
        "zlo-relaunch-{}-{pid}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    );
    let command = |systemd: bool| {
        let (program, args) = relaunch_waiter(pid, window, systemd, &unit);
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
        }
        command
    };
    // `systemd-run` returns once the unit runs: its status says whether
    // the waiter is armed. Without a user manager, plain `sh` instead.
    let armed = systemd
        && match command(true).status() {
            Ok(status) => status.success(),
            Err(error) => {
                tracing::debug!(%error, "update: systemd-run unavailable; arming with sh");
                false
            }
        };
    if !armed {
        command(false)
            .spawn()
            .with_context(|| format!("arm the reopen of the window (pid {pid})"))?;
    }
    terminate(pid)
}
