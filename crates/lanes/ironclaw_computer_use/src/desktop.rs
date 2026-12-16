//! The Linux desktop session an engine runs in: Wayland or X11, GNOME or
//! not, and the GNOME Shell helper an engine may ship for Wayland.
//!
//! GNOME Shell on Wayland hides window geometry from other programs. An
//! engine that needs it ships a Shell extension under
//! [`HELPER_INSTALLER`] in its package; installing the engine runs that
//! installer once (GNOME Shell loads a new extension at the next login),
//! and readiness reports whether the helper is installed and loaded. Cua
//! Driver also only drives a Wayland session when told to
//! ([`CUA_DRIVER_WAYLAND_ENV`]), which the launch adds.
//!
//! Everything here reads its inputs through parameters (an environment
//! lookup, a home folder, a command runner) so tests never depend on the
//! session they run in.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ironclaw_product_contracts::computer_use::{
    ComputerUseDisplayServer, ComputerUseLinuxDesktop, ComputerUseWaylandHelper,
};

/// The engine id whose Linux build needs the Wayland switch.
const CUA_DRIVER: &str = "cua-driver";
/// Cua Driver's switch for driving a Wayland session.
pub(crate) const CUA_DRIVER_WAYLAND_ENV: &str = "CUA_DRIVER_RS_ENABLE_WAYLAND";
/// The helper's installer, relative to an engine package's root.
pub(crate) const HELPER_INSTALLER: &str = "wayland-helper/install.sh";
/// The helper's GNOME Shell extension id.
pub(crate) const HELPER_UUID: &str = "winrects@cua";
/// How long the helper's installer may run.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(60);
/// How long asking GNOME Shell for its active extensions may take.
const QUERY_TIMEOUT: Duration = Duration::from_secs(2);

/// The session, from the backend's environment variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Session {
    pub(crate) display_server: ComputerUseDisplayServer,
    pub(crate) gnome: bool,
}

impl Session {
    /// From `var` (an environment lookup).
    pub(crate) fn from_env(var: impl Fn(&str) -> Option<String>) -> Self {
        let set = |name: &str| var(name).is_some_and(|value| !value.trim().is_empty());
        let kind = var("XDG_SESSION_TYPE").map(|value| value.trim().to_ascii_lowercase());
        let display_server = if kind.as_deref() == Some("wayland") || set("WAYLAND_DISPLAY") {
            ComputerUseDisplayServer::Wayland
        } else if kind.as_deref() == Some("x11") || set("DISPLAY") {
            ComputerUseDisplayServer::X11
        } else {
            ComputerUseDisplayServer::None
        };
        let gnome = var("XDG_CURRENT_DESKTOP").is_some_and(|desktop| {
            desktop
                .split(':')
                .any(|part| part.trim().eq_ignore_ascii_case("gnome"))
        });
        Self {
            display_server,
            gnome,
        }
    }

    /// This process's session.
    pub(crate) fn current() -> Self {
        Self::from_env(|name| std::env::var(name).ok())
    }

    pub(crate) fn gnome_wayland(self) -> bool {
        self.gnome && self.display_server == ComputerUseDisplayServer::Wayland
    }
}

/// The variable to add to `engine`'s launch on a Wayland session: Cua
/// Driver's switch, unless its package already sets it.
pub(crate) fn wayland_env(
    engine_id: &str,
    package_env: &[(String, String)],
    session: Session,
) -> Option<(String, String)> {
    (engine_id == CUA_DRIVER
        && session.display_server == ComputerUseDisplayServer::Wayland
        && !package_env
            .iter()
            .any(|(name, _)| name == CUA_DRIVER_WAYLAND_ENV))
    .then(|| (CUA_DRIVER_WAYLAND_ENV.to_string(), "1".to_string()))
}

/// Where GNOME Shell keeps the person's extensions.
fn helper_dir(home: &Path) -> PathBuf {
    home.join(".local/share/gnome-shell/extensions")
        .join(HELPER_UUID)
}

/// The engine at `engine_root` ships the helper.
pub(crate) fn ships_helper(engine_root: &Path) -> bool {
    engine_root.join(HELPER_INSTALLER).is_file()
}

/// Runs a command to its end within a time limit: its standard output, or
/// `None` when it could not run, failed or took too long.
pub(crate) type Runner<'a> = dyn Fn(&mut Command, Duration) -> Option<String> + 'a;

/// How long the output readers get after the command ends: a grandchild
/// still holding a pipe open never stalls the caller.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
/// The most of a failed command's error output kept for the log.
const STDERR_LOG_CHARS: usize = 2_000;

/// Reads a child's pipe to its end on its own thread, so a command that
/// writes more than a pipe holds never blocks while we wait for it.
fn drain<R: std::io::Read + Send + 'static>(pipe: Option<R>) -> std::sync::mpsc::Receiver<String> {
    let (send, receive) = std::sync::mpsc::channel();
    if let Some(mut pipe) = pipe {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Err(error) = pipe.read_to_end(&mut bytes) {
                tracing::debug!(%error, "desktop command output unreadable");
            }
            if send
                .send(String::from_utf8_lossy(&bytes).into_owned())
                .is_err()
            {
                // The caller stopped listening (the command timed out).
                tracing::debug!("desktop command output read after the wait ended");
            }
        });
    }
    receive
}

/// The host's runner. Standard output and error are read while the
/// command runs; a failure logs the start of its error output.
pub(crate) fn run_bounded(command: &mut Command, limit: Duration) -> Option<String> {
    let spawned = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            tracing::debug!(%error, "desktop command did not start");
            return None;
        }
    };
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = stdout.recv_timeout(DRAIN_TIMEOUT).unwrap_or_default(); // silent-ok: no output read in time counts as none
                if !status.success() {
                    let err = stderr.recv_timeout(DRAIN_TIMEOUT).unwrap_or_default(); // silent-ok: error output is only for the log
                    let err: String = err.trim().chars().take(STDERR_LOG_CHARS).collect();
                    tracing::debug!(%status, stderr = %err, "desktop command failed");
                    return None;
                }
                return Some(out);
            }
            Ok(None) if started.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                tracing::debug!("desktop command timed out");
                if let Err(error) = child.kill() {
                    tracing::debug!(%error, "desktop command not killed");
                }
                if let Err(error) = child.wait() {
                    tracing::debug!(%error, "desktop command not reaped");
                }
                return None;
            }
            Err(error) => {
                tracing::debug!(%error, "desktop command not waited for");
                return None;
            }
        }
    }
}

/// The variables the helper installer inherits: enough to find its tools,
/// reach the session bus and GNOME Shell, and pick a language. Nothing
/// else from the backend's environment (provider keys, tokens) reaches it.
const INSTALLER_ENV: &[&str] = &[
    "PATH",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TMPDIR",
    "XDG_RUNTIME_DIR",
    "XDG_DATA_HOME",
    "XDG_DATA_DIRS",
    "XDG_CONFIG_HOME",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "XDG_SESSION_DESKTOP",
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "DBUS_SESSION_BUS_ADDRESS",
];

/// The command that runs an engine's helper installer, with a cleared
/// environment plus [`INSTALLER_ENV`] read through `var`.
fn installer_command(
    engine_root: &Path,
    home: &Path,
    var: &dyn Fn(&str) -> Option<String>,
) -> Command {
    let mut command = Command::new("sh");
    command
        .arg(engine_root.join(HELPER_INSTALLER))
        .current_dir(engine_root)
        .env_clear()
        .env("HOME", home);
    for name in INSTALLER_ENV {
        if let Some(value) = var(name) {
            command.env(name, value);
        }
    }
    command
}

/// The desktop as readiness reports it, for an engine at `engine_root`
/// (none attached: the helper is judged by whether it is installed).
pub(crate) fn linux_desktop(
    session: Session,
    home: Option<&Path>,
    engine_root: Option<&Path>,
    run: &Runner<'_>,
) -> ComputerUseLinuxDesktop {
    let needs_helper = session.gnome_wayland() && engine_root.is_none_or(ships_helper);
    let wayland_helper = match home {
        _ if !needs_helper => ComputerUseWaylandHelper::NotNeeded,
        None => ComputerUseWaylandHelper::Missing,
        Some(home) if !helper_dir(home).is_dir() => ComputerUseWaylandHelper::Missing,
        Some(_) => {
            let active = run(
                Command::new("gnome-extensions").args(["list", "--active"]),
                QUERY_TIMEOUT,
            );
            match active {
                Some(list) if !list.lines().any(|line| line.trim() == HELPER_UUID) => {
                    ComputerUseWaylandHelper::NotLoaded
                }
                // Listed, or GNOME Shell could not be asked: trust the install.
                _ => ComputerUseWaylandHelper::Active,
            }
        }
    };
    ComputerUseLinuxDesktop {
        display_server: session.display_server,
        gnome: session.gnome,
        wayland_helper,
    }
}

/// What installing the helper did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HelperInstall {
    /// Not GNOME on Wayland, or the engine ships no helper.
    NotNeeded,
    AlreadyInstalled,
    /// Installed now: GNOME Shell loads it at the next login.
    InstalledLoginNeeded,
    Failed,
}

/// After an engine at `engine_root` is installed: on GNOME Wayland, run
/// its helper installer unless the helper is already there. Never prompts
/// (no terminal, stdin closed); a failure is logged and reported, never
/// fatal to the engine install.
pub(crate) fn install_helper(
    session: Session,
    home: &Path,
    engine_root: &Path,
    run: &Runner<'_>,
) -> HelperInstall {
    if !session.gnome_wayland() || !ships_helper(engine_root) {
        return HelperInstall::NotNeeded;
    }
    if helper_dir(home).is_dir() {
        return HelperInstall::AlreadyInstalled;
    }
    let mut command = installer_command(engine_root, home, &|name| std::env::var(name).ok());
    match run(&mut command, INSTALL_TIMEOUT) {
        Some(_) if helper_dir(home).is_dir() => HelperInstall::InstalledLoginNeeded,
        Some(_) => {
            tracing::debug!("GNOME Wayland helper installer ran but left no extension");
            HelperInstall::Failed
        }
        None => HelperInstall::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    fn env(pairs: &[(&str, &str)]) -> Session {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Session::from_env(|name| map.get(name).cloned())
    }

    fn gnome_wayland() -> Session {
        env(&[
            ("XDG_SESSION_TYPE", "wayland"),
            ("XDG_CURRENT_DESKTOP", "ubuntu:GNOME"),
        ])
    }

    #[test]
    fn the_session_is_read_from_the_environment() {
        assert_eq!(
            gnome_wayland().display_server,
            ComputerUseDisplayServer::Wayland
        );
        assert!(gnome_wayland().gnome_wayland());
        let x11 = env(&[("DISPLAY", ":0"), ("XDG_CURRENT_DESKTOP", "KDE")]);
        assert_eq!(x11.display_server, ComputerUseDisplayServer::X11);
        assert!(!x11.gnome);
        // A Wayland socket alone is a Wayland session (XWayland sets DISPLAY too).
        let socket = env(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")]);
        assert_eq!(socket.display_server, ComputerUseDisplayServer::Wayland);
        let headless = env(&[("XDG_SESSION_TYPE", "tty")]);
        assert_eq!(headless.display_server, ComputerUseDisplayServer::None);
    }

    #[test]
    fn cua_driver_gets_the_wayland_switch_on_wayland_unless_its_package_sets_it() {
        let wayland = gnome_wayland();
        assert_eq!(
            wayland_env("cua-driver", &[], wayland),
            Some((CUA_DRIVER_WAYLAND_ENV.to_string(), "1".to_string()))
        );
        let own = [(CUA_DRIVER_WAYLAND_ENV.to_string(), "0".to_string())];
        assert_eq!(wayland_env("cua-driver", &own, wayland), None);
        assert_eq!(wayland_env("open-computer-use", &[], wayland), None);
        let x11 = env(&[("DISPLAY", ":0")]);
        assert_eq!(wayland_env("cua-driver", &[], x11), None);
    }

    fn package_with_helper(root: &Path) {
        std::fs::create_dir_all(root.join("wayland-helper")).expect("dir");
        std::fs::write(root.join(HELPER_INSTALLER), "#!/bin/sh\n").expect("script");
    }

    #[test]
    fn readiness_reports_the_helper_missing_installed_and_loaded() {
        let home = tempfile::tempdir().expect("home");
        let engine = tempfile::tempdir().expect("engine");
        package_with_helper(engine.path());
        let listed = |out: &'static str| {
            move |_: &mut Command, _: Duration| -> Option<String> { Some(out.to_string()) }
        };
        let state = |run: &Runner<'_>| {
            linux_desktop(gnome_wayland(), Some(home.path()), Some(engine.path()), run)
                .wayland_helper
        };
        assert_eq!(state(&listed("")), ComputerUseWaylandHelper::Missing);
        std::fs::create_dir_all(helper_dir(home.path())).expect("installed");
        assert_eq!(
            state(&listed("other@ext\n")),
            ComputerUseWaylandHelper::NotLoaded
        );
        assert_eq!(
            state(&listed("other@ext\nwinrects@cua\n")),
            ComputerUseWaylandHelper::Active
        );
        assert_eq!(state(&|_, _| None), ComputerUseWaylandHelper::Active);

        // X11, or an engine without a helper: nothing to install.
        let x11 = env(&[("DISPLAY", ":0"), ("XDG_CURRENT_DESKTOP", "GNOME")]);
        let none = tempfile::tempdir().expect("plain engine");
        assert_eq!(
            linux_desktop(x11, Some(home.path()), Some(engine.path()), &listed("")).wayland_helper,
            ComputerUseWaylandHelper::NotNeeded
        );
        assert_eq!(
            linux_desktop(
                gnome_wayland(),
                Some(home.path()),
                Some(none.path()),
                &listed("")
            )
            .wayland_helper,
            ComputerUseWaylandHelper::NotNeeded
        );
    }

    #[test]
    fn installing_runs_the_helper_installer_once_and_asks_for_a_login() {
        let home = tempfile::tempdir().expect("home");
        let engine = tempfile::tempdir().expect("engine");
        package_with_helper(engine.path());
        let calls = Mutex::new(Vec::new());
        let installs = |command: &mut Command, _: Duration| -> Option<String> {
            let args: Vec<String> = command
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            calls.lock().expect("calls").push(args);
            std::fs::create_dir_all(helper_dir(home.path())).ok()?;
            Some(String::new())
        };
        assert_eq!(
            install_helper(gnome_wayland(), home.path(), engine.path(), &installs),
            HelperInstall::InstalledLoginNeeded
        );
        assert_eq!(
            install_helper(gnome_wayland(), home.path(), engine.path(), &installs),
            HelperInstall::AlreadyInstalled
        );
        let calls = calls.into_inner().expect("calls");
        assert_eq!(calls.len(), 1);
        assert!(calls[0][0].ends_with(HELPER_INSTALLER), "{calls:?}");

        let fresh = tempfile::tempdir().expect("home");
        assert_eq!(
            install_helper(gnome_wayland(), fresh.path(), engine.path(), &|_, _| None),
            HelperInstall::Failed
        );
        let x11 = env(&[("DISPLAY", ":0"), ("XDG_CURRENT_DESKTOP", "GNOME")]);
        assert_eq!(
            install_helper(x11, fresh.path(), engine.path(), &|_, _| None),
            HelperInstall::NotNeeded
        );
    }

    /// The installer is a package's script: it gets a cleared environment
    /// with only the session's basics, never the backend's keys.
    #[test]
    fn the_helper_installer_never_inherits_the_backends_keys() {
        let parent: HashMap<&str, &str> = [
            ("PATH", "/usr/bin"),
            ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
            ("WAYLAND_DISPLAY", "wayland-0"),
            ("ANTHROPIC_API_KEY", "sk-ant-secret"),
            ("OPENAI_API_KEY", "sk-secret"),
            ("IRONCLAW_WEBUI_TOKEN", "token"),
        ]
        .into_iter()
        .collect();
        let command = installer_command(Path::new("/engine"), Path::new("/home/me"), &|name| {
            parent.get(name).map(|v| (*v).to_string())
        });
        let envs: HashMap<String, Option<String>> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(envs.get("HOME"), Some(&Some("/home/me".to_string())));
        assert_eq!(envs.get("PATH"), Some(&Some("/usr/bin".to_string())));
        assert!(envs.contains_key("DBUS_SESSION_BUS_ADDRESS"));
        for key in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "IRONCLAW_WEBUI_TOKEN",
        ] {
            assert!(!envs.contains_key(key), "{key} leaked");
        }
        for key in envs.keys() {
            assert!(
                key == "HOME" || INSTALLER_ENV.contains(&key.as_str()),
                "{key}"
            );
        }
    }

    /// A command that writes more than a pipe holds, to both streams,
    /// finishes instead of deadlocking, and its output comes back.
    #[cfg(unix)]
    #[test]
    fn a_chatty_command_does_not_stall_the_runner() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "i=0; while [ $i -lt 4000 ]; do echo 0123456789012345678901234567890123456789; \
             echo 0123456789012345678901234567890123456789 >&2; i=$((i+1)); done",
        ]);
        let out = run_bounded(&mut command, Duration::from_secs(20)).expect("finished");
        assert_eq!(out.lines().count(), 4000);
        let mut failing = Command::new("sh");
        failing.args(["-c", "echo oops >&2; exit 3"]);
        assert_eq!(run_bounded(&mut failing, Duration::from_secs(5)), None);
    }
}
