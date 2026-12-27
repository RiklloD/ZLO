//! Keeps this computer awake while `zlo serve` runs on mains power, so linked
//! machines, phone access, sync, and scheduled runs stay reachable with the
//! screen locked, and a long run is not cut off by a desktop that goes to
//! sleep by itself.
//!
//! On macOS it spawns `/usr/bin/caffeinate -is -w <pid>`:
//! - `-i` prevents idle sleep;
//! - `-s` prevents system sleep while on AC power (battery sleep stays intact);
//! - `-w <pid>` tells macOS to exit `caffeinate` automatically if `zlo serve`
//!   terminates (even on `SIGKILL`).
//!
//! On Linux it holds the desktop's own suspend inhibitor (GNOME's session
//! manager, else logind's idle lock) for as long as mains power is there.
//! Only the automatic sleep is held off: Suspend in the menu and closing the
//! lid do what they always did. The holder reads a pipe this process keeps
//! open, so it ends with it, even on `SIGKILL`.
//!
//! On Windows it tells the system the same while mains power is there. That
//! ends with this process by itself.
//!
//! Set `ZLO_DISABLE_SLEEP_INHIBITOR=1` to opt out (e.g. in tests or CI).

#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::process::{Child, Command, Stdio};

const DISABLE_ENV: &str = "ZLO_DISABLE_SLEEP_INHIBITOR";

/// RAII guard holding the platform's inhibitor for the lifetime of
/// `zlo serve`. No-op elsewhere or when disabled.
pub(crate) struct SleepInhibitorGuard {
    #[cfg(target_os = "macos")]
    child: Option<Child>,
    /// Dropped, it ends the thread that watches the power, and its holder.
    #[cfg(target_os = "linux")]
    _watch: Option<std::sync::mpsc::Sender<()>>,
    /// Dropped, it ends the thread that watches the power, and with it what
    /// that thread asked for.
    #[cfg(windows)]
    _watch: Option<std::sync::mpsc::Sender<()>>,
}

impl Drop for SleepInhibitorGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(child) = self.child.take() {
            end(child);
        }
    }
}

/// Stop a holder and collect it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn end(mut child: Child) {
    if let Err(error) = child.kill() {
        tracing::debug!(%error, "failed to stop sleep inhibitor child");
    }
    if let Err(error) = child.wait() {
        tracing::debug!(%error, "failed to reap sleep inhibitor child");
    }
}

fn is_disabled() -> bool {
    std::env::var(DISABLE_ENV)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Start inhibiting idle/AC-system sleep for the current `zlo serve` process.
/// Never fails startup: if there is nothing to hold sleep off with, it says so
/// in the log and returns an inert guard.
pub(crate) fn inhibit_system_sleep() -> SleepInhibitorGuard {
    if is_disabled() {
        return SleepInhibitorGuard {
            #[cfg(target_os = "macos")]
            child: None,
            #[cfg(any(target_os = "linux", windows))]
            _watch: None,
        };
    }

    #[cfg(target_os = "macos")]
    {
        let pid = std::process::id().to_string();
        match Command::new("/usr/bin/caffeinate")
            .args(["-is", "-w", &pid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => {
                tracing::info!(
                    target: "ironclaw::reborn::cli::serve",
                    caffeinate_pid = child.id(),
                    watched_pid = %pid,
                    "macOS sleep inhibitor active (caffeinate -is on AC power)"
                );
                SleepInhibitorGuard { child: Some(child) }
            }
            Err(error) => {
                tracing::warn!(
                    target: "ironclaw::reborn::cli::serve",
                    %error,
                    "could not start macOS caffeinate sleep inhibitor; continuing without it"
                );
                SleepInhibitorGuard { child: None }
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        linux::watch()
    }

    #[cfg(windows)]
    {
        let (watch, ended) = std::sync::mpsc::channel();
        let started = std::thread::Builder::new()
            .name("zlo-awake".into())
            .spawn(move || ironclaw_host_os::power::stay_awake_on_mains(&ended));
        match started {
            Ok(_) => SleepInhibitorGuard {
                _watch: Some(watch),
            },
            Err(error) => {
                tracing::debug!(%error, "no thread to keep this computer awake with");
                SleepInhibitorGuard { _watch: None }
            }
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        SleepInhibitorGuard {}
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::path::Path;
    use std::sync::mpsc::{RecvTimeoutError, channel};
    use std::time::Duration;

    use super::{Child, Command, SleepInhibitorGuard, Stdio, end};

    /// How often the power is looked at: a laptop is plugged in and out.
    const LOOK_EVERY: Duration = Duration::from_secs(30);
    const WHY: &str = "Agents and linked computers need this computer";

    /// Hold sleep off whenever mains power is there, on a thread of its own.
    pub(super) fn watch() -> SleepInhibitorGuard {
        let (guard, gone) = channel();
        let watching = std::thread::Builder::new()
            .name("zlo-awake".into())
            .spawn(move || {
                let mut held: Option<Child> = None;
                loop {
                    let plugged = on_mains(Path::new("/sys/class/power_supply"));
                    // One that ended (the session did) is begun anew.
                    if held
                        .as_mut()
                        .is_some_and(|c| !matches!(c.try_wait(), Ok(None)))
                    {
                        held = None;
                    }
                    match (plugged, held.is_some()) {
                        (true, false) => held = hold(),
                        (false, true) => {
                            if let Some(child) = held.take() {
                                end(child);
                            }
                        }
                        _ => {}
                    }
                    if gone.recv_timeout(LOOK_EVERY) != Err(RecvTimeoutError::Timeout) {
                        break;
                    }
                }
                if let Some(child) = held {
                    end(child);
                }
            });
        match watching {
            Ok(_) => SleepInhibitorGuard {
                _watch: Some(guard),
            },
            Err(error) => {
                tracing::debug!(%error, "nothing holds sleep off: no thread for it");
                SleepInhibitorGuard { _watch: None }
            }
        }
    }

    /// The first holder this computer has. GNOME's own first: it goes by its
    /// session manager alone when it decides to sleep by itself.
    fn hold() -> Option<Child> {
        let gnome: &[&str] = &["--app-id", "zlo", "--reason", WHY, "--inhibit", "suspend"];
        let why = format!("--why={WHY}");
        let logind: &[&str] = &["--what=idle", "--who=ZLO", &why, "--mode=block"];
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let mut holders = vec![("systemd-inhibit", logind)];
        if desktop.split(':').any(|name| name == "GNOME") {
            holders.insert(0, ("gnome-session-inhibit", gnome));
        }
        for (program, args) in holders {
            // `cat` holds it: it ends when this process's end of the pipe does.
            let started = Command::new(program)
                .args(args)
                .arg("cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            match started {
                Ok(child) => {
                    tracing::debug!(program, "sleep by itself is held off");
                    return Some(child);
                }
                Err(error) => tracing::debug!(program, %error, "cannot hold sleep off"),
            }
        }
        None
    }

    /// Whether mains power is there: a computer that lists no supply but
    /// batteries runs on them, one that lists nothing is always plugged in.
    fn on_mains(supplies: &Path) -> bool {
        let Ok(list) = std::fs::read_dir(supplies) else {
            return true;
        };
        let mut battery = false;
        for supply in list.flatten() {
            let read = |file: &str| {
                let text = std::fs::read_to_string(supply.path().join(file));
                text.unwrap_or_default().trim().to_string()
            };
            match read("type").as_str() {
                // A mouse has a battery too; the computer's own is "System".
                "Battery" => battery |= read("scope") != "Device",
                "Mains" | "USB" if read("online") == "1" => return true,
                _ => {}
            }
        }
        !battery
    }

    #[cfg(test)]
    mod tests {
        use super::on_mains;

        #[test]
        fn mains_power_is_told_from_batteries() {
            let dir = tempfile::tempdir().unwrap();
            let supply = |name: &str, files: &[(&str, &str)]| {
                let at = dir.path().join(name);
                std::fs::create_dir_all(&at).unwrap();
                for (file, text) in files {
                    std::fs::write(at.join(file), format!("{text}\n")).unwrap();
                }
            };
            assert!(on_mains(&dir.path().join("none")), "it lists nothing");
            assert!(on_mains(dir.path()), "a desktop");
            supply("mouse", &[("type", "Battery"), ("scope", "Device")]);
            assert!(on_mains(dir.path()), "a mouse's battery is not its own");
            supply("BAT0", &[("type", "Battery")]);
            assert!(!on_mains(dir.path()));
            supply("AC", &[("type", "Mains"), ("online", "0")]);
            assert!(!on_mains(dir.path()), "unplugged");
            supply("AC", &[("online", "1")]);
            assert!(on_mains(dir.path()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_starts_and_drops_cleanly() {
        let guard = inhibit_system_sleep();
        #[cfg(target_os = "macos")]
        if !is_disabled() {
            assert!(
                guard.child.is_some(),
                "caffeinate should spawn on macOS when not disabled"
            );
        }
        drop(guard);
    }
}
