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
/// The first GNOME Shell the helper refuses to run on: `winrects@cua`
/// disables itself on GNOME 50 and newer for session safety, so installing
/// or enabling it there never helps.
pub(crate) const HELPER_REFUSED_FROM_GNOME: u32 = 50;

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

    /// What an engine sees when each thread gets a virtual screen for want
    /// of a session: that screen, an X11 one.
    pub(crate) fn or_virtual_screen(self, available: bool) -> Self {
        let display_server = match self.display_server {
            ComputerUseDisplayServer::None if available => ComputerUseDisplayServer::X11,
            shown => shown,
        };
        Self {
            display_server,
            ..self
        }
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

/// Validate the helper installer script before executing it with `sh`.
///
/// SAND-06: refuses to run an installer that could be tampered with:
/// - must be a regular file, not a symlink
/// - on Unix: must not be group-writable or world-writable (`mode & 0o022 == 0`)
/// - on Unix: must be owned by the current user or root
/// - the resolved path must stay inside the canonicalized `engine_root`
#[cfg(unix)]
fn validate_installer_script(engine_root: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;

    let installer = engine_root.join(HELPER_INSTALLER);
    let metadata = std::fs::symlink_metadata(&installer)
        .map_err(|e| format!("cannot stat installer script: {e}"))?;

    if !metadata.file_type().is_file() {
        return Err("installer script is not a regular file (symlink or special file)".to_string());
    }

    let mode = metadata.mode();
    if mode & 0o022 != 0 {
        return Err(format!(
            "installer script is group-writable or world-writable (mode {mode:o})"
        ));
    }

    let uid = metadata.uid();
    let euid = rustix::process::geteuid().as_raw();
    if uid != euid && uid != 0 {
        return Err(format!(
            "installer script is owned by uid {uid}, expected {euid} or 0"
        ));
    }

    // The resolved path must stay inside the canonicalized engine root.
    let canonical_root = engine_root
        .canonicalize()
        .map_err(|e| format!("cannot canonicalize engine root: {e}"))?;
    let canonical_installer = installer
        .canonicalize()
        .map_err(|e| format!("cannot canonicalize installer script: {e}"))?;
    if !canonical_installer.starts_with(&canonical_root) {
        return Err("installer script resolves outside the engine root".to_string());
    }

    Ok(())
}

/// Validate the helper installer script before executing it with `sh`.
/// Non-Unix platforms only check that it is a regular file inside the root.
#[cfg(not(unix))]
fn validate_installer_script(engine_root: &Path) -> Result<(), String> {
    let installer = engine_root.join(HELPER_INSTALLER);
    let metadata = std::fs::symlink_metadata(&installer)
        .map_err(|e| format!("cannot stat installer script: {e}"))?;
    if !metadata.file_type().is_file() {
        return Err("installer script is not a regular file (symlink or special file)".to_string());
    }
    let canonical_root = engine_root
        .canonicalize()
        .map_err(|e| format!("cannot canonicalize engine root: {e}"))?;
    let canonical_installer = installer
        .canonicalize()
        .map_err(|e| format!("cannot canonicalize installer script: {e}"))?;
    if !canonical_installer.starts_with(&canonical_root) {
        return Err("installer script resolves outside the engine root".to_string());
    }
    Ok(())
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

/// GNOME Shell's major version from `gnome-shell --version` output
/// (`GNOME Shell 51.1` → `51`); `None` when it does not say.
fn parse_gnome_shell_major(output: &str) -> Option<u32> {
    let version = output.trim().strip_prefix("GNOME Shell")?.trim_start();
    let digits: String = version.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The running GNOME Shell's major version, or `None` when it cannot be
/// asked (then the helper is judged as before).
fn gnome_shell_major(run: &Runner<'_>) -> Option<u32> {
    run(Command::new("gnome-shell").arg("--version"), QUERY_TIMEOUT)
        .as_deref()
        .and_then(parse_gnome_shell_major)
}

/// GNOME Shell is new enough that the helper refuses to run on it.
fn helper_refused(run: &Runner<'_>) -> bool {
    gnome_shell_major(run).is_some_and(|major| major >= HELPER_REFUSED_FROM_GNOME)
}

/// The engine at `engine_root` cannot drive this session: GNOME on Wayland
/// needs its helper and this GNOME Shell (50 or newer) refuses the helper.
/// No login or reinstall changes that; another engine does.
pub(crate) fn engine_helper_refused(
    session: Session,
    engine_root: &Path,
    run: &Runner<'_>,
) -> bool {
    session.gnome_wayland() && ships_helper(engine_root) && helper_refused(run)
}

/// `/etc/os-release` (its text) names Fedora: `ID=fedora`, quoted or not.
pub(crate) fn os_release_is_fedora(os_release: &str) -> bool {
    os_release.lines().any(|line| {
        line.trim()
            .strip_prefix("ID=")
            .is_some_and(|id| id.trim().trim_matches(['"', '\'']) == "fedora")
    })
}

/// This computer runs Fedora.
pub(crate) fn host_is_fedora() -> bool {
    std::fs::read_to_string("/etc/os-release").is_ok_and(|text| os_release_is_fedora(&text))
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
        _ if helper_refused(run) => ComputerUseWaylandHelper::Unsupported,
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
    /// GNOME Shell 50 or newer: the helper refuses to run there, so it is
    /// neither installed nor enabled.
    UnsupportedGnomeVersion,
    Failed,
}

/// After an engine at `engine_root` is installed: on GNOME Wayland, run
/// its helper installer unless the helper is already there or GNOME Shell
/// is one the helper refuses (50 and newer). Never prompts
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
    if helper_refused(run) {
        return HelperInstall::UnsupportedGnomeVersion;
    }
    if helper_dir(home).is_dir() {
        return HelperInstall::AlreadyInstalled;
    }
    // SAND-06: validate the installer script before executing it.
    if let Err(reason) = validate_installer_script(engine_root) {
        tracing::debug!(%reason, "refusing to run untrusted helper installer script");
        return HelperInstall::Failed;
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
    fn a_virtual_screen_stands_in_only_for_no_session() {
        let none = env(&[("XDG_SESSION_TYPE", "tty")]);
        let shown = |session: Session, available| {
            linux_desktop(session.or_virtual_screen(available), None, None, &|_, _| {
                None
            })
            .display_server
        };
        assert_eq!(shown(none, true), ComputerUseDisplayServer::X11);
        assert_eq!(shown(none, false), ComputerUseDisplayServer::None);
        assert_eq!(
            shown(gnome_wayland(), true),
            ComputerUseDisplayServer::Wayland
        );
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

    /// SAND-06: a valid installer script (regular file, not group/world-writable,
    /// owned by the current user) passes validation.
    #[cfg(unix)]
    #[test]
    fn valid_installer_script_passes_validation() {
        use std::os::unix::fs::PermissionsExt;
        let engine = tempfile::tempdir().expect("engine");
        package_with_helper(engine.path());
        // Ensure the script is not group/world-writable (tempdir default is 0600).
        let installer = engine.path().join(HELPER_INSTALLER);
        let mut perms = std::fs::metadata(&installer).expect("meta").permissions();
        perms.set_mode(0o644);
        std::fs::set_permissions(&installer, perms).expect("chmod");
        assert!(
            validate_installer_script(engine.path()).is_ok(),
            "valid installer should pass"
        );
    }

    /// SAND-06: a symlinked installer script is rejected.
    #[cfg(unix)]
    #[test]
    fn symlinked_installer_script_is_rejected() {
        let engine = tempfile::tempdir().expect("engine");
        std::fs::create_dir_all(engine.path().join("wayland-helper")).expect("dir");
        // Create a real script elsewhere and symlink to it.
        let real_script = engine.path().join("real_script.sh");
        std::fs::write(&real_script, "#!/bin/sh\n").expect("script");
        std::os::unix::fs::symlink(&real_script, engine.path().join(HELPER_INSTALLER))
            .expect("symlink");
        let result = validate_installer_script(engine.path());
        assert!(result.is_err(), "symlinked installer should be rejected");
        let err = result.expect_err("should be rejected");
        assert!(
            err.contains("not a regular file"),
            "expected 'not a regular file' error, got: {err}"
        );
    }

    /// SAND-06: a group-writable or world-writable installer script is rejected.
    #[cfg(unix)]
    #[test]
    fn world_writable_installer_script_is_rejected() {
        use std::os::unix::fs::PermissionsExt;
        let engine = tempfile::tempdir().expect("engine");
        package_with_helper(engine.path());
        let installer = engine.path().join(HELPER_INSTALLER);
        let mut perms = std::fs::metadata(&installer).expect("meta").permissions();
        perms.set_mode(0o666); // world-writable
        std::fs::set_permissions(&installer, perms).expect("chmod");
        let result = validate_installer_script(engine.path());
        assert!(
            result.is_err(),
            "world-writable installer should be rejected"
        );
        let err = result.expect_err("should be rejected");
        assert!(
            err.contains("group-writable or world-writable"),
            "expected writable error, got: {err}"
        );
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
            if is_shell_version(command) {
                return Some("GNOME Shell 49.2\n".to_string());
            }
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

    fn is_shell_version(command: &Command) -> bool {
        command.get_program() == "gnome-shell"
    }

    /// A runner on GNOME Shell `version`: answers `gnome-shell --version`,
    /// lists `active` for `gnome-extensions`, and records every other
    /// command (an installer run) after creating the helper in `home`.
    fn shell<'a>(
        version: &'a str,
        active: &'a str,
        home: &'a Path,
        installs: &'a Mutex<usize>,
    ) -> impl Fn(&mut Command, Duration) -> Option<String> + 'a {
        move |command, _| {
            if is_shell_version(command) {
                return Some(format!("GNOME Shell {version}\n"));
            }
            if command.get_program() == "gnome-extensions" {
                return Some(active.to_string());
            }
            *installs.lock().expect("installs") += 1;
            std::fs::create_dir_all(helper_dir(home)).ok()?;
            Some(String::new())
        }
    }

    #[test]
    fn the_gnome_shell_major_version_is_parsed() {
        assert_eq!(parse_gnome_shell_major("GNOME Shell 51.1\n"), Some(51));
        assert_eq!(parse_gnome_shell_major("GNOME Shell 49.2"), Some(49));
        assert_eq!(parse_gnome_shell_major("GNOME Shell 50.rc"), Some(50));
        assert_eq!(parse_gnome_shell_major("GNOME Shell 50~beta"), Some(50));
        assert_eq!(parse_gnome_shell_major(""), None);
        assert_eq!(parse_gnome_shell_major("winrects@cua"), None);
        assert_eq!(parse_gnome_shell_major("GNOME Shell"), None);
    }

    /// GNOME 49 gets the helper installed and, until the next login,
    /// reported not loaded; GNOME 50 and 51 (which `winrects@cua` refuses
    /// for session safety) never get it installed or enabled, and readiness
    /// says it is unsupported there, installed or not.
    #[test]
    fn the_helper_is_never_installed_on_gnome_50_or_newer() {
        let engine = tempfile::tempdir().expect("engine");
        package_with_helper(engine.path());

        let home = tempfile::tempdir().expect("home");
        let installs = Mutex::new(0);
        let gnome49 = shell("49.2", "other@ext\n", home.path(), &installs);
        assert_eq!(
            install_helper(gnome_wayland(), home.path(), engine.path(), &gnome49),
            HelperInstall::InstalledLoginNeeded
        );
        assert_eq!(*installs.lock().expect("installs"), 1);
        assert_eq!(
            linux_desktop(
                gnome_wayland(),
                Some(home.path()),
                Some(engine.path()),
                &gnome49
            )
            .wayland_helper,
            ComputerUseWaylandHelper::NotLoaded
        );

        for version in ["50.0", "51.1"] {
            let home = tempfile::tempdir().expect("home");
            let installs = Mutex::new(0);
            let modern = shell(version, "", home.path(), &installs);
            let state = || {
                linux_desktop(
                    gnome_wayland(),
                    Some(home.path()),
                    Some(engine.path()),
                    &modern,
                )
                .wayland_helper
            };
            assert_eq!(state(), ComputerUseWaylandHelper::Unsupported, "{version}");
            assert_eq!(
                install_helper(gnome_wayland(), home.path(), engine.path(), &modern),
                HelperInstall::UnsupportedGnomeVersion,
                "{version}"
            );
            assert_eq!(*installs.lock().expect("installs"), 0, "{version}");
            assert!(!helper_dir(home.path()).exists(), "{version}");
            // Installed by an older ZLO: still unsupported, never "log in".
            std::fs::create_dir_all(helper_dir(home.path())).expect("installed");
            assert_eq!(state(), ComputerUseWaylandHelper::Unsupported, "{version}");
            // Refused for good: the plugin replaces this engine.
            assert!(
                engine_helper_refused(gnome_wayland(), engine.path(), &modern),
                "{version}"
            );
        }
        assert!(!engine_helper_refused(
            gnome_wayland(),
            engine.path(),
            &gnome49
        ));

        // X11 on a new GNOME, or an engine without a helper, needs none.
        let home = tempfile::tempdir().expect("home");
        let installs = Mutex::new(0);
        let modern = shell("51.1", "", home.path(), &installs);
        let x11 = env(&[("DISPLAY", ":0"), ("XDG_CURRENT_DESKTOP", "GNOME")]);
        assert_eq!(
            linux_desktop(x11, Some(home.path()), Some(engine.path()), &modern).wayland_helper,
            ComputerUseWaylandHelper::NotNeeded
        );
        let plain = tempfile::tempdir().expect("plain engine");
        assert_eq!(
            install_helper(gnome_wayland(), home.path(), plain.path(), &modern),
            HelperInstall::NotNeeded
        );
        assert!(!engine_helper_refused(x11, engine.path(), &modern));
        assert!(!engine_helper_refused(
            gnome_wayland(),
            plain.path(),
            &modern
        ));
    }

    #[test]
    fn fedora_is_read_from_os_release() {
        assert!(os_release_is_fedora("NAME=\"Fedora Linux\"\nID=fedora\n"));
        assert!(os_release_is_fedora("ID=\"fedora\"\n"));
        assert!(!os_release_is_fedora("ID=ubuntu\nID_LIKE=debian\n"));
        assert!(!os_release_is_fedora("ID_LIKE=fedora\nID=nobara\n"));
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
