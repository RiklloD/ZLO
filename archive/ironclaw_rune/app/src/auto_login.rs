//! "Sign in automatically": GDM's automatic login for this user, so a
//! computer left on as a server comes back after a reboot or power cut with
//! a desktop session, and with it ZLO (through "Open at login").
//!
//! The switch is GDM's own: `AutomaticLoginEnable` and `AutomaticLogin` in
//! the `[daemon]` section of its config (`/etc/gdm/custom.conf` on Fedora,
//! `/etc/gdm3/custom.conf` or `daemon.conf` on Debian and Ubuntu). That file
//! is root's, so the edited text is written by `tee` as root: through
//! `sudo -n` when this user may run it without a password, else through
//! `pkexec`, which asks for the password in the desktop's own dialog. The
//! write runs on a worker thread so the dialog never blocks the window.
//!
//! Linux only, and only with GDM: macOS keeps automatic login in System
//! Settings, and other login screens have their own files.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::jobs;
use crate::state::State;

/// GDM's config files, the first that exists is the one GDM reads.
#[cfg(target_os = "linux")]
const GDM_CONFIGS: [&str; 3] = [
    "/etc/gdm/custom.conf",
    "/etc/gdm3/custom.conf",
    "/etc/gdm3/daemon.conf",
];

/// The GDM config on this computer, if it has GDM.
pub fn config_path() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        GDM_CONFIGS.iter().map(PathBuf::from).find(|p| p.is_file())
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// The login name automatic login signs in.
fn user() -> Option<String> {
    ["USER", "LOGNAME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|u| {
            !u.is_empty()
                && u.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        })
}

/// Whether GDM signs this user in by itself.
pub fn is_enabled() -> bool {
    let (Some(path), Some(user)) = (config_path(), user()) else {
        return false;
    };
    std::fs::read_to_string(path).is_ok_and(|text| signs_in(&text, &user))
}

/// Whether `text`'s `[daemon]` section turns automatic login on for `user`.
fn signs_in(text: &str, user: &str) -> bool {
    let mut in_daemon = false;
    let mut enabled = false;
    let mut who = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_daemon = line == "[daemon]";
            continue;
        }
        if !in_daemon || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "AutomaticLoginEnable" => enabled = v.trim().eq_ignore_ascii_case("true"),
                "AutomaticLogin" => who = Some(v.trim().to_string()),
                _ => {}
            }
        }
    }
    enabled && who.as_deref() == Some(user)
}

/// `text` with automatic login for `user` turned on or off: the two keys
/// are dropped from `[daemon]` and, when on, written back at its top. Every
/// other line is kept as it was; a file with no `[daemon]` gets one.
fn with_auto_login(text: &str, user: &str, on: bool) -> String {
    let wanted = [
        format!("AutomaticLoginEnable={}", if on { "True" } else { "False" }),
        format!("AutomaticLogin={user}"),
    ];
    let mut out: Vec<String> = Vec::new();
    let mut in_daemon = false;
    let mut found = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_daemon = trimmed == "[daemon]";
            out.push(line.to_string());
            if in_daemon && !found {
                found = true;
                if on {
                    out.extend(wanted.iter().cloned());
                }
            }
            continue;
        }
        let key = trimmed.split_once('=').map(|(k, _)| k.trim());
        if in_daemon && matches!(key, Some("AutomaticLoginEnable" | "AutomaticLogin")) {
            continue;
        }
        out.push(line.to_string());
    }
    if !found && on {
        if out.last().is_some_and(|l| !l.trim().is_empty()) {
            out.push(String::new());
        }
        out.push("[daemon]".to_string());
        out.extend(wanted.iter().cloned());
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

/// Write `text` to the root-owned `path`: `sudo -n` when it needs no
/// password, else `pkexec` and the desktop's password dialog.
fn write_as_root(path: &Path, text: &str) -> Result<(), String> {
    let passwordless = Command::new("sudo")
        .args(["-n", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let mut cmd = if passwordless {
        let mut c = Command::new("sudo");
        c.arg("-n");
        c
    } else {
        Command::new("pkexec")
    };
    let mut child = cmd
        .arg("tee")
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot ask for admin rights: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    match out.status.code() {
        Some(0) => Ok(()),
        // pkexec: the dialog was dismissed, or the password was wrong.
        Some(126 | 127) if !passwordless => {
            Err("Admin password not given; nothing changed.".into())
        }
        _ => Err(format!(
            "cannot write {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// Turn automatic login on or off for this user (in the background). On
/// also turns on "Open at login", so a reboot brings ZLO back by itself.
pub fn set_enabled(s: &mut State, on: bool) {
    let settings = &mut s.pages.settings;
    if settings.auto_login_busy {
        return;
    }
    let (Some(path), Some(user)) = (config_path(), user()) else {
        settings.error = Some("Automatic login needs GDM, GNOME's login screen.".into());
        return;
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            settings.error = Some(format!("cannot read {}: {e}", path.display()));
            return;
        }
    };
    settings.auto_login_busy = true;
    settings.error = None;
    if s.fixture {
        return;
    }
    let ui = jobs::ui_queue(s);
    std::thread::spawn(move || {
        let result = write_as_root(&path, &with_auto_login(&text, &user, on));
        ui.deliver(move |s, tx| {
            tx.animated();
            let settings = &mut s.pages.settings;
            settings.auto_login_busy = false;
            match result {
                Ok(()) => {
                    settings.error = None;
                    if on
                        && crate::login_item::bundle_path().is_some()
                        && !crate::login_item::is_enabled()
                        && let Err(e) = crate::login_item::set_enabled(true)
                    {
                        settings.error = Some(e);
                    }
                }
                Err(e) => settings.error = Some(e),
            }
            true
        });
    });
}

#[cfg(test)]
mod tests {
    use super::{signs_in, with_auto_login};

    const FEDORA: &str =
        "# GDM configuration storage\n\n[daemon]\n\n[security]\n\n[debug]\n#Enable=true\n";

    #[test]
    fn turning_on_writes_both_keys_into_daemon() {
        let text = with_auto_login(FEDORA, "rikllo", true);
        assert!(
            text.contains("[daemon]\nAutomaticLoginEnable=True\nAutomaticLogin=rikllo\n"),
            "{text}"
        );
        assert!(text.contains("[debug]\n#Enable=true\n"), "{text}");
        assert!(signs_in(&text, "rikllo"));
        assert!(!signs_in(&text, "someone"));
    }

    #[test]
    fn turning_off_drops_the_keys_and_keeps_the_rest() {
        let on = with_auto_login(FEDORA, "rikllo", true);
        let off = with_auto_login(&on, "rikllo", false);
        assert!(!off.contains("AutomaticLogin"), "{off}");
        assert!(!signs_in(&off, "rikllo"));
        assert_eq!(off, FEDORA);
    }

    #[test]
    fn turning_on_twice_keeps_one_pair() {
        let twice = with_auto_login(&with_auto_login(FEDORA, "a", true), "a", true);
        assert_eq!(twice.matches("AutomaticLogin=").count(), 1, "{twice}");
    }

    #[test]
    fn a_file_without_daemon_gets_one() {
        let text = with_auto_login("[security]\n", "a", true);
        assert_eq!(
            text,
            "[security]\n\n[daemon]\nAutomaticLoginEnable=True\nAutomaticLogin=a\n"
        );
    }

    #[test]
    fn keys_outside_daemon_do_not_count() {
        assert!(!signs_in(
            "[other]\nAutomaticLoginEnable=true\nAutomaticLogin=a\n",
            "a"
        ));
        assert!(!signs_in(
            "[daemon]\n#AutomaticLoginEnable=true\nAutomaticLogin=a\n",
            "a"
        ));
        assert!(signs_in(
            "[daemon]\nAutomaticLoginEnable = true\nAutomaticLogin = a\n",
            "a"
        ));
    }
}
