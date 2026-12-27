//! `job.rs`: Linux windows still running the window binary an install
//! replaced. A window with the app's `relaunch.blood` reopens itself on the new
//! build within seconds; an older or hung one is reopened from here.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::Context as _;

use super::{process_exe, same_program, terminate};

/// How long a Linux window still running the replaced window binary gets
/// to reopen itself (a window with `relaunch.blood` takes ~6–8 s) before the
/// updater reopens it.
pub(super) const STALE_WINDOW_GRACE: Duration = Duration::from_secs(15);
pub(super) const STALE_WINDOW_POLL: Duration = Duration::from_millis(500);

/// Whether `exe` (as `/proc/<pid>/exe` names it) is `window` after an
/// install replaced that file: Linux then appends ` (deleted)`, and on
/// Windows the install had to rename it.
pub(crate) fn runs_replaced(exe: &Path, window: &Path) -> bool {
    if let Some(was) = ironclaw_host_os::file::before_replaced(exe) {
        return same_program(&was, window);
    }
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

/// GUI session variables copied from `/proc/<pid>/environ` of the stale
/// window so the reopened window can connect to Wayland/X11 even when
/// `zlo update` ran over SSH without a GUI environment.
#[cfg(any(target_os = "linux", test))]
const GUI_ENV_KEYS: &[&str] = &[
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "XAUTHORITY",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
];

/// Extract only [`GUI_ENV_KEYS`] from a NUL-separated `/proc/<pid>/environ`
/// buffer. Returns `None` when neither `WAYLAND_DISPLAY` nor `DISPLAY` is
/// present (nothing could reopen a window without a display).
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_gui_env(raw: &[u8]) -> Option<Vec<(String, String)>> {
    let mut vars = Vec::new();
    let mut has_display = false;
    for entry in raw.split(|b| *b == 0) {
        let Ok(s) = std::str::from_utf8(entry) else {
            continue;
        };
        let Some((k, v)) = s.split_once('=') else {
            continue;
        };
        if v.is_empty() || !GUI_ENV_KEYS.contains(&k) {
            continue;
        }
        if k == "WAYLAND_DISPLAY" || k == "DISPLAY" {
            has_display = true;
        }
        vars.push((k.to_string(), v.to_string()));
    }
    has_display.then_some(vars)
}

#[cfg(target_os = "linux")]
fn gui_env_of(pid: u32) -> anyhow::Result<Vec<(String, String)>> {
    let raw = std::fs::read(format!("/proc/{pid}/environ"))
        .with_context(|| format!("read /proc/{pid}/environ"))?;
    parse_gui_env(&raw).ok_or_else(|| {
        anyhow::anyhow!("pid {pid} has neither WAYLAND_DISPLAY nor DISPLAY; refusing to stop it")
    })
}

#[cfg(not(target_os = "linux"))]
fn gui_env_of(pid: u32) -> anyhow::Result<Vec<(String, String)>> {
    Err(anyhow::anyhow!(
        "no Linux /proc/{pid}/environ on this platform"
    ))
}

/// The command that waits up to 15 s for process `pid` to exit (escalating
/// to `SIGKILL` if hung), then opens `exe`: under `systemd-run --user` when
/// the session has systemd (so it is part of neither the window's scope nor
/// this job's unit), else plain `sh`.
pub(crate) fn relaunch_waiter(
    pid: u32,
    exe: &Path,
    systemd: bool,
    unit: &str,
) -> (String, Vec<String>) {
    let script = r#"i=0; while kill -0 "$1" 2>/dev/null && [ "$i" -lt 75 ]; do sleep 0.2; i=$((i+1)); done; kill -KILL "$1" 2>/dev/null; exec "$2""#;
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
/// `pid`. Never stops a window nothing would reopen (requires a display
/// variable in `/proc/<pid>/environ`).
pub(super) fn reopen_window(pid: u32, window: &Path) -> anyhow::Result<()> {
    let gui_env = gui_env_of(pid)?;
    let systemd =
        std::env::var_os("INVOCATION_ID").is_some() || Path::new("/run/systemd/system").is_dir();
    let unit = format!(
        "zlo-relaunch-{}-{pid}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    );
    let command = |systemd: bool| {
        let (program, mut args) = relaunch_waiter(pid, window, systemd, &unit);
        if systemd {
            // Insert `--setenv=K=V` before `/bin/sh` so the transient unit
            // inherits the stale window's display session even over SSH.
            if let Some(pos) = args.iter().position(|a| a == "/bin/sh") {
                let setenvs: Vec<String> = gui_env
                    .iter()
                    .map(|(k, v)| format!("--setenv={k}={v}"))
                    .collect();
                args.splice(pos..pos, setenvs);
            }
        }
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if !systemd {
            for (k, v) in &gui_env {
                command.env(k, v);
            }
        }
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
