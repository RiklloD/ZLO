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

use std::path::{Path, PathBuf};

/// What `/proc/self/exe` names, for a process whose file was replaced
/// (renamed over) since it started: the path with ` (deleted)`.
const DELETED: &str = " (deleted)";

/// The installed binary to open instead of this one, when this process's
/// file (`exe`, as `/proc/self/exe` names it) was replaced and a binary
/// is in its place again; `None` when it still runs what is installed.
pub fn replaced_by(exe: &Path, is_file: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let installed = PathBuf::from(exe.to_str()?.strip_suffix(DELETED)?);
    is_file(&installed).then_some(installed)
}

/// The command that waits for process `pid` to exit, then opens `exe`:
/// under `systemd-run --user` when the session has systemd (so it is no
/// part of this window's scope, which ends with it), else plain `sh`.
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

/// Start the waiter for the binary that replaced this one. `false` when
/// nothing replaced it (or not on Linux): the window keeps running.
#[cfg(target_os = "linux")]
pub fn arm() -> bool {
    use std::process::{Command, Stdio};
    let Ok(exe) = std::fs::read_link("/proc/self/exe") else {
        return false;
    };
    let Some(installed) = replaced_by(&exe, Path::is_file) else {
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
