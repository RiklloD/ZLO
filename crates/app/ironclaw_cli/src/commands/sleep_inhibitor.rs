//! Keeps macOS awake while `zlo serve` runs on AC power so linked machines,
//! phone access, sync, and scheduled runs stay reachable with the screen
//! locked.
//!
//! Spawns `/usr/bin/caffeinate -is -w <pid>`:
//! - `-i` prevents idle sleep;
//! - `-s` prevents system sleep while on AC power (battery sleep stays intact);
//! - `-w <pid>` tells macOS to exit `caffeinate` automatically if `zlo serve`
//!   terminates (even on `SIGKILL`).
//!
//! Set `ZLO_DISABLE_SLEEP_INHIBITOR=1` to opt out (e.g. in tests or CI).

#[cfg(target_os = "macos")]
use std::process::{Child, Command, Stdio};

const DISABLE_ENV: &str = "ZLO_DISABLE_SLEEP_INHIBITOR";

/// RAII guard holding the macOS `caffeinate` child process for the lifetime of
/// `zlo serve`. No-op on non-macOS platforms or when disabled.
pub(crate) struct SleepInhibitorGuard {
    #[cfg(target_os = "macos")]
    child: Option<Child>,
}

impl Drop for SleepInhibitorGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(mut child) = self.child.take() {
            if let Err(error) = child.kill() {
                tracing::debug!(%error, "failed to stop sleep inhibitor child");
            }
            if let Err(error) = child.wait() {
                tracing::debug!(%error, "failed to reap sleep inhibitor child");
            }
        }
    }
}

fn is_disabled() -> bool {
    std::env::var(DISABLE_ENV)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Start inhibiting idle/AC-system sleep for the current `zlo serve` process.
/// Never fails startup: if `/usr/bin/caffeinate` is absent or cannot spawn,
/// logs a warning and returns an inert guard.
pub(crate) fn inhibit_system_sleep() -> SleepInhibitorGuard {
    if is_disabled() {
        return SleepInhibitorGuard {
            #[cfg(target_os = "macos")]
            child: None,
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

    #[cfg(not(target_os = "macos"))]
    {
        SleepInhibitorGuard {}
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
