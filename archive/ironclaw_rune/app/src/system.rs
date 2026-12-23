//! What differs between macOS and Linux when ZLO hands something to the
//! system: opening a file or link in its app, revealing it, the shell that
//! runs a command line, the computer's name, and finding a system tool.
//! Callers stay platform-neutral; each answer here has one macOS and one
//! Linux (any other Unix) branch.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// What runs a command line on this computer: a login shell that knows
/// `pipefail` (zsh on macOS, as Terminal does; bash elsewhere, whose
/// availability on Linux is near-universal, else `sh`).
pub struct ScriptShell {
    pub program: &'static str,
    /// Prefix making a pipe fail when any of its commands does.
    pub pipefail: &'static str,
}

pub fn script_shell() -> ScriptShell {
    if cfg!(target_os = "macos") {
        return ScriptShell {
            program: "/bin/zsh",
            pipefail: "setopt pipefail; ",
        };
    }
    if Path::new("/bin/bash").is_file() {
        ScriptShell {
            program: "/bin/bash",
            pipefail: "set -o pipefail; ",
        }
    } else {
        ScriptShell {
            program: "/bin/sh",
            pipefail: "",
        }
    }
}

/// The person's login shell (`$SHELL`), else the system's default one.
pub fn login_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|s| s.starts_with('/'))
        .unwrap_or_else(|| script_shell().program.to_string())
}

/// The system's openers, the usual one first: `open(1)` on macOS; elsewhere
/// `xdg-open`, or GNOME's own where that is not installed.
const OPENERS: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
    &[("/usr/bin/open", &[])]
} else {
    &[("xdg-open", &[]), ("gio", &["open"])]
};

/// Start the first of `openers` this computer has on `args`.
fn start(openers: &[(&str, &[&str])], args: &[&OsStr]) -> io::Result<Child> {
    let mut missing = io::Error::from(io::ErrorKind::NotFound);
    for (program, first) in openers {
        let mut cmd = quiet(Command::new(program));
        match cmd.args(*first).args(args).spawn() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => missing = e,
            started => return started,
        }
    }
    Err(missing)
}

fn quiet(mut cmd: Command) -> Command {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

/// Open a file, folder or link in the app the system picks for it. The
/// opener returns at once; waiting on it on a thread reaps the child.
pub fn open(target: impl AsRef<OsStr>) -> io::Result<()> {
    let mut child = start(OPENERS, &[target.as_ref()])?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// [`open`], and whether the system had an app for it. Blocks for as long
/// as the opener takes to say no; one that stays (it became the app) opened.
pub fn open_told(target: impl AsRef<OsStr>) -> Result<(), String> {
    const SAYS_NO_WITHIN: Duration = Duration::from_secs(3);
    let mut child = start(OPENERS, &[target.as_ref()])
        .map_err(|e| format!("this computer has nothing to open it with ({e})"))?;
    let asked = Instant::now();
    while asked.elapsed() < SAYS_NO_WITHIN {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err("no app on this computer opens it".into()),
            Ok(None) => std::thread::sleep(Duration::from_millis(40)),
            Err(e) => return Err(e.to_string()),
        }
    }
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Show `path` in the file manager: selected in Finder on macOS; on Linux,
/// the folder holding it (file managers have no common "select" call).
pub fn reveal(path: &Path) -> io::Result<()> {
    if cfg!(target_os = "macos") {
        let mut child = start(OPENERS, &[OsStr::new("-R"), path.as_os_str()])?;
        std::thread::spawn(move || child.wait());
        return Ok(());
    }
    let folder = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    open(folder)
}

/// This computer's name as people know it: the Sharing name on macOS, the
/// host name elsewhere.
pub fn computer_name() -> Option<String> {
    let out = if cfg!(target_os = "macos") {
        Command::new("/usr/sbin/scutil")
            .args(["--get", "ComputerName"])
            .output()
    } else {
        return std::fs::read_to_string("/etc/hostname")
            .ok()
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .or_else(|| std::env::var("HOSTNAME").ok().filter(|n| !n.is_empty()));
    };
    out.ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|n| !n.is_empty())
}

static COMPUTER_NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Ask [`computer_name`] once, off the UI thread (it spawns `scutil` on
/// macOS), for [`computer_name_ready`]. Called at startup.
pub fn warm_computer_name() {
    std::thread::spawn(|| {
        COMPUTER_NAME.get_or_init(|| computer_name().unwrap_or_else(|| FALLBACK_NAME.to_string()));
    });
}

/// This computer's name once [`warm_computer_name`] has it; never blocks,
/// so views that draw it every frame fall back until it lands.
pub fn computer_name_ready() -> Option<&'static str> {
    COMPUTER_NAME.get().map(String::as_str)
}

/// The name this computer's own backend reports (its environment label:
/// the host name, unless the owner renamed it in setup), once known.
static THIS_COMPUTER: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// Remember the name this computer's own backend reports or just saved.
/// Only ever this computer's backend: another computer's name (a peer, a
/// synced setup) never lands here.
pub fn set_this_computer_label(label: &str) {
    if let Ok(mut saved) = THIS_COMPUTER.write() {
        *saved = Some(label.trim().to_string()).filter(|l| !l.is_empty());
    }
}

/// What ZLO calls the computer it runs on: the name its backend reports,
/// else the host name, else a word that names no platform.
pub fn this_computer_label() -> String {
    let saved = THIS_COMPUTER.read().ok().and_then(|saved| saved.clone());
    label_for_this_computer(saved.as_deref(), computer_name_ready())
}

/// The platform-neutral word for this computer when no name is known.
pub const THIS_COMPUTER_WORD: &str = "This computer";

fn label_for_this_computer(backend: Option<&str>, host: Option<&str>) -> String {
    [backend, host]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|name| !name.is_empty())
        .unwrap_or(THIS_COMPUTER_WORD)
        .to_string()
}

/// What this computer is called when nothing better is known.
pub const FALLBACK_NAME: &str = if cfg!(target_os = "macos") {
    "Mac"
} else {
    "Linux"
};

/// The operating system's name, for pairing records.
pub const OS_NAME: &str = if cfg!(target_os = "macos") {
    "macOS"
} else {
    "Linux"
};

/// A system tool by name: the first of the usual system folders that has
/// it (`/usr/sbin/lsof` on macOS, `/usr/bin/lsof` on most Linux), else the
/// bare name for `PATH` to resolve.
pub fn system_tool(name: &str) -> PathBuf {
    ["/usr/bin", "/usr/sbin", "/bin", "/sbin"]
        .into_iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Control held as a modifier of its own, besides the shortcut key: ⌃ on
/// macOS. On Linux Ctrl *is* the shortcut key (Rune sets `cmd` with it), so
/// it never counts as an extra there.
pub fn extra_ctrl(m: rune::Mods) -> bool {
    cfg!(target_os = "macos") && m.ctrl
}

/// The shortcut key (⌘ on macOS, Ctrl on Linux) with no other modifier.
pub fn primary_alone(m: rune::Mods) -> bool {
    m.cmd && !extra_ctrl(m) && !m.alt && !m.shift
}

/// Where to look for programs: the login shell's PATH (`login_path`), which
/// a desktop-launched app does not inherit. Tests use this process's own
/// PATH and never start a login shell.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn search_path() -> String {
    if cfg!(test) {
        return std::env::var("PATH").unwrap_or_default(); // silent-ok: no PATH finds nothing
    }
    crate::login_path::path().to_string()
}

/// A program on `path` (colon-separated, the login PATH), if any.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn find_on_path(name: &str, path: &str) -> Option<PathBuf> {
    path.split(':')
        .filter(|d| !d.is_empty())
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A computer without the usual opener uses the next one it has.
    #[cfg(unix)]
    #[test]
    fn a_missing_opener_leaves_it_to_the_next() {
        let openers: &[(&str, &[&str])] = &[("zlo-no-such-opener", &[]), ("sh", &["-c"])];
        let mut child = start(openers, &[OsStr::new("exit 3")]).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(3));
        let none = start(&openers[..1], &[]).map(|_| ()).unwrap_err();
        assert_eq!(none.kind(), io::ErrorKind::NotFound);
    }

    /// Setup on a Linux PC said "This Mac" and offered no way to rename
    /// it: the name is the backend's, else the host's, never a Mac.
    #[test]
    fn this_computer_is_named_by_its_backend_then_its_host_never_mac() {
        assert_eq!(label_for_this_computer(None, Some("fedora")), "fedora");
        assert_eq!(
            label_for_this_computer(Some("Fedora desk"), Some("fedora")),
            "Fedora desk",
            "the name the owner saved wins over the host name"
        );
        assert_eq!(
            label_for_this_computer(Some("  "), Some("fedora")),
            "fedora"
        );
        assert_eq!(label_for_this_computer(None, None), THIS_COMPUTER_WORD);
        assert!(!THIS_COMPUTER_WORD.contains("Mac"));
    }

    #[test]
    fn the_script_shell_has_pipefail_where_it_can() {
        let shell = script_shell();
        assert!(Path::new(shell.program).is_file(), "{}", shell.program);
        if shell.program != "/bin/sh" {
            let ok = Command::new(shell.program)
                .args(["-fc", &format!("{}false | cat", shell.pipefail)])
                .status()
                .unwrap();
            assert!(!ok.success(), "pipefail makes the pipe fail");
        }
    }

    #[test]
    fn programs_are_found_on_a_given_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tool"), "").unwrap();
        let path = format!("/nonexistent:{}", dir.path().display());
        assert_eq!(find_on_path("tool", &path), Some(dir.path().join("tool")));
        assert_eq!(find_on_path("missing", &path), None);
    }
}
