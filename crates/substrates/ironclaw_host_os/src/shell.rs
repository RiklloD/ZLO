//! The POSIX shell that runs a script line, on Windows too.
//!
//! What ZLO runs through a shell is written for `sh`: what the model types,
//! what the read-only classifier judges, how a folder's path is quoted into
//! a command. `cmd` reads the same text as something else (`'a & del b'` is
//! one quoted word to `sh` and two commands to `cmd`), so on Windows the
//! `sh` of Git for Windows runs it, and without that nothing does.

use std::ffi::OsStr;
use std::io;
use std::path::PathBuf;

/// Carries the script to the shell on Windows. As an argument it would
/// change: the shell there undoes quoting by rules of its own, halving
/// backslashes, before it reads the script.
#[cfg(windows)]
const SCRIPT: &str = "ZLO_SHELL_SCRIPT";

/// Runs what [`SCRIPT`] holds, without passing the variable on.
#[cfg(windows)]
const RUN: &str = r#"__zlo_script=$ZLO_SHELL_SCRIPT;unset ZLO_SHELL_SCRIPT;eval "$__zlo_script""#;

/// The shell to start. An error says what to install.
pub fn program() -> io::Result<PathBuf> {
    #[cfg(unix)]
    {
        Ok(PathBuf::from("sh"))
    }
    #[cfg(windows)]
    {
        imp::find().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "no POSIX shell: install Git for Windows (https://git-scm.com/download/win), \
                 which brings one, and start ZLO again",
            )
        })
    }
}

/// A Windows path as the shell there writes it, `/c/Users/x`: the one spelling
/// that is absolute wherever paths are Unix ones. `None` for anything that
/// does not start at a drive.
pub fn spelling(path: &str) -> Option<String> {
    let (drive, rest) = path.split_once(':')?;
    let letter = drive.len() == 1 && drive.starts_with(|c: char| c.is_ascii_alphabetic());
    if !letter || !rest.starts_with(['/', '\\']) {
        return None;
    }
    let rest = rest.replace('\\', "/");
    Some(format!("/{}{rest}", drive.to_ascii_lowercase()))
}

/// A command for [`program`] whose script is given with [`Script::script`].
pub trait Script {
    /// Have the shell run `script`. On Windows it is passed in the
    /// environment, so clear the environment before this, not after.
    fn script(&mut self, script: impl AsRef<OsStr>) -> &mut Self;
}

impl Script for std::process::Command {
    fn script(&mut self, script: impl AsRef<OsStr>) -> &mut Self {
        #[cfg(unix)]
        {
            self.arg("-c").arg(script)
        }
        #[cfg(windows)]
        {
            self.arg("-c").arg(RUN).env(SCRIPT, script)
        }
    }
}

impl Script for tokio::process::Command {
    fn script(&mut self, script: impl AsRef<OsStr>) -> &mut Self {
        self.as_std_mut().script(script);
        self
    }
}

#[cfg(windows)]
mod imp {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    /// Found once: it does not move while ZLO runs. Not finding it is not
    /// kept, so installing Git is enough.
    static FOUND: Mutex<Option<PathBuf>> = Mutex::new(None);

    pub(super) fn find() -> Option<PathBuf> {
        let mut found = FOUND
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if found.as_ref().is_none_or(|path| !path.is_file()) {
            *found = search();
        }
        found.clone()
    }

    fn search() -> Option<PathBuf> {
        let path = std::env::var_os("PATH");
        let beside_git = crate::program::on_path(path.as_deref(), "git")
            .and_then(|git| Some(git.parent()?.parent()?.to_path_buf()));
        let env = |key: &str| std::env::var_os(key).map(PathBuf::from);
        let roots = [
            beside_git,
            env("ProgramFiles").map(|dir| dir.join("Git")),
            env("ProgramW6432").map(|dir| dir.join("Git")),
            env("LOCALAPPDATA").map(|dir| dir.join(r"Programs\Git")),
            env("USERPROFILE").map(|dir| dir.join(r"scoop\apps\git\current")),
        ];
        roots.into_iter().flatten().find_map(|root| in_git(&root))
    }

    /// `bin\sh.exe` of a Git for Windows folder, which puts Git's own tools
    /// (`ls`, `grep`) on the script's `PATH`.
    pub(super) fn in_git(root: &Path) -> Option<PathBuf> {
        // `<root>\mingw64\bin\git.exe` is one level deeper than `cmd\git.exe`.
        [root, root.parent().unwrap_or(root)]
            .iter()
            .map(|root| root.join(r"bin\sh.exe"))
            .find(|sh| sh.is_file())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(script: &str) -> String {
        let out = std::process::Command::new(program().unwrap())
            .script(script)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    #[test]
    fn a_windows_path_is_spelled_as_the_shell_there_does() {
        for (path, spelled) in [
            (r"C:\Users\ana", Some("/c/Users/ana")),
            ("d:/a b/c", Some("/d/a b/c")),
            // On a drive, but not at its root: relative to who knows what.
            (r"C:notes", None),
            ("https://zlo.app/a", None),
            ("/home/ana", None),
            ("", None),
        ] {
            assert_eq!(spelling(path).as_deref(), spelled, "{path}");
        }
    }

    #[test]
    fn a_script_is_read_by_a_posix_shell_as_it_is_written() {
        assert_eq!(output("printf '%s' 'a & b' | cat"), "a & b");
        assert_eq!(
            output(r#"printf '%s' '\\ "x" %PATH% \n ü'"#),
            r#"\\ "x" %PATH% \n ü"#
        );
        assert_eq!(output("if true\nthen printf yes\nfi"), "yes");
        assert_eq!(output("printf '%s' \"$ZLO_SHELL_SCRIPT\""), "");
    }

    #[test]
    fn a_scripts_exit_code_is_the_shells() {
        let status = std::process::Command::new(program().unwrap())
            .script("(exit 3)\nexit 7")
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(7));
    }
}
