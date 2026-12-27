//! Programs as files: whether one can be run, and how a bare name is found.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// What Windows runs when `PATHEXT` is not set. Files other than these two
/// kinds (`.js`, `.vbs`) need another program to run them.
#[cfg(windows)]
const RUNNABLE: &[&str] = &["exe", "com", "cmd", "bat"];

/// Variables a Windows program needs to run at all: where its libraries,
/// data folders and shell are. Passed on when the rest of the environment
/// is withheld from a child; none of them holds a secret. Empty elsewhere.
pub const SYSTEM_ENV: &[&str] = if cfg!(windows) {
    &[
        "SystemRoot",
        "SystemDrive",
        "ComSpec",
        "PATHEXT",
        "USERPROFILE",
        "USERNAME",
        "USERDOMAIN",
        "APPDATA",
        "LOCALAPPDATA",
        "ProgramData",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "TEMP",
        "TMP",
    ]
} else {
    &[]
};

/// The [`SYSTEM_ENV`] variables this process has.
pub fn system_env() -> impl Iterator<Item = (&'static str, OsString)> {
    SYSTEM_ENV
        .iter()
        .filter_map(|key| Some((*key, std::env::var_os(key)?)))
}

/// A program that succeeds and does nothing, for a `BROWSER` that must open
/// none.
pub const NO_BROWSER: &str = if cfg!(windows) {
    r"C:\Windows\System32\whoami.exe"
} else {
    "/usr/bin/true"
};

/// Whether `path` is a file that can be started as it is.
pub fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(windows)]
    {
        let runs = path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| RUNNABLE.iter().any(|known| known.eq_ignore_ascii_case(ext)));
        runs && std::fs::metadata(path).is_ok_and(|m| m.is_file())
    }
}

/// The program `name` in `dir`. On Windows a bare name also means
/// `name.exe` and the `name.cmd` npm writes; when that only forwards to an
/// `.exe`, the `.exe` is returned, since a batch file cannot be given an
/// argument that spans lines.
pub fn in_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    let plain = dir.join(name);
    #[cfg(unix)]
    {
        is_executable(&plain).then_some(plain)
    }
    #[cfg(windows)]
    {
        if is_executable(&plain) {
            return Some(forwarded(&plain).unwrap_or(plain));
        }
        RUNNABLE.iter().find_map(|ext| {
            let path = dir.join(format!("{name}.{ext}"));
            is_executable(&path).then(|| forwarded(&path).unwrap_or(path))
        })
    }
}

/// The program `name` on `path` (a `PATH` value). Relative entries are
/// skipped: they would mean another program in every folder.
pub fn on_path(path: Option<&OsStr>, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| in_dir(&dir, name))
}

/// The folders Windows installers put command-line tools in for one user,
/// for a process whose `PATH` predates the install: the CLIs' own
/// installers first, then the JavaScript package managers, WinGet and Scoop.
/// Empty elsewhere.
pub fn windows_tool_dirs(home: &Path) -> Vec<PathBuf> {
    if !cfg!(windows) {
        return Vec::new();
    }
    let local = home.join("AppData").join("Local");
    vec![
        home.join(".local").join("bin"),
        local
            .join("Programs")
            .join("OpenAI")
            .join("Codex")
            .join("bin"),
        local.join("agy").join("bin"),
        local.join("cursor-agent"),
        home.join("AppData").join("Roaming").join("npm"),
        local.join("pnpm"),
        local.join("Volta").join("bin"),
        home.join(".bun").join("bin"),
        local.join("Microsoft").join("WinGet").join("Links"),
        home.join("scoop").join("shims"),
        home.join(".cargo").join("bin"),
        PathBuf::from(r"C:\Program Files\nodejs"),
        PathBuf::from(r"C:\Program Files\Git\cmd"),
    ]
}

/// `name` as a file name of this system: `git` is `git.exe` on Windows.
pub fn file_name(name: &str) -> OsString {
    if cfg!(windows) {
        OsString::from(format!("{name}.exe"))
    } else {
        OsString::from(name)
    }
}

/// The `.exe` an npm launcher (`cmd-shim`) hands everything to, if that is
/// all it does: its last line then reads `"%dp0%\path\to\tool.exe"   %*`.
#[cfg(windows)]
fn forwarded(shim: &Path) -> Option<PathBuf> {
    /// npm's own are a few hundred bytes.
    const LONGEST: u64 = 8 * 1024;
    let kind = shim.extension()?;
    if !kind.eq_ignore_ascii_case("cmd") || std::fs::metadata(shim).ok()?.len() > LONGEST {
        return None; // silent-ok: not an npm launcher; it is run as it is
    }
    let text = std::fs::read_to_string(shim).ok()?; // silent-ok: as above
    let target = forward_target(&text)?;
    let path = shim.parent()?.join(target);
    is_executable(&path).then_some(path)
}

/// The `.exe` named in an npm launcher's text, relative to its folder.
#[cfg(any(windows, test))]
fn forward_target(text: &str) -> Option<&str> {
    let call = text
        .lines()
        .rev()
        .find(|line| line.trim_end().ends_with("%*"))?;
    let mut quoted = call.split('"').skip(1).step_by(2);
    let only = quoted.next()?;
    let target = only
        .strip_prefix("%dp0%\\")
        .or_else(|| only.strip_prefix("%~dp0\\"))?;
    // A second path is a script for the first one to run.
    let alone = quoted.next().is_none();
    (alone && target.to_ascii_lowercase().ends_with(".exe")).then_some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Makes `path` a file this system would run.
    fn tool(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn a_bare_name_is_found_under_the_name_this_system_gives_it() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(in_dir(dir.path(), "claude"), None);
        std::fs::write(dir.path().join("claude"), "a shell script for Git Bash").unwrap();
        assert_eq!(in_dir(dir.path(), "claude"), None, "not runnable as it is");
        let program = dir.path().join(file_name("claude"));
        tool(&program);
        assert_eq!(in_dir(dir.path(), "claude"), Some(program.clone()));
        assert_eq!(
            on_path(Some(dir.path().as_os_str()), "claude"),
            Some(program)
        );
        assert_eq!(on_path(None, "claude"), None);
    }

    #[test]
    fn a_folder_with_a_program_s_name_is_not_the_program() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(file_name("codex"))).unwrap();
        assert_eq!(in_dir(dir.path(), "codex"), None);
    }

    const TO_EXE: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe\"   %*\r\n";
    const TO_SCRIPT: &str = "@ECHO off\r\nSETLOCAL\r\nCALL :find_dp0\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n)\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n";

    #[test]
    fn an_npm_launcher_is_followed_only_to_a_program() {
        assert_eq!(
            forward_target(TO_EXE),
            Some("node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe")
        );
        assert_eq!(forward_target(TO_SCRIPT), None);
        assert_eq!(forward_target("@echo hello"), None);
    }

    #[cfg(windows)]
    #[test]
    fn an_npm_install_is_started_without_its_batch_file() {
        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join("claude.cmd");
        std::fs::write(&shim, TO_EXE).unwrap();
        assert_eq!(
            in_dir(dir.path(), "claude"),
            Some(shim),
            "its target is gone"
        );
        let target = dir
            .path()
            .join("node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe");
        tool(&target);
        assert_eq!(in_dir(dir.path(), "claude"), Some(target));
        let script = dir.path().join("codex.cmd");
        std::fs::write(&script, TO_SCRIPT).unwrap();
        assert_eq!(in_dir(dir.path(), "codex"), Some(script));
    }
}
