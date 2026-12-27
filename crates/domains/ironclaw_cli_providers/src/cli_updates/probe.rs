//! `<cli> --version`, bounded, and version comparison.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use ironclaw_host_os::process::GroupCommand as _;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::CliAgent;

/// How long `--version` may take, output included.
const TIMEOUT: Duration = Duration::from_secs(10);
/// The most of its output read.
const CAP: u64 = 4096;

/// A release number, compared numerically (`2.1.10` above `2.1.9`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Version(pub u64, pub u64, pub u64);

impl Version {
    /// The first `x.y.z` in `text` (`codex-cli 0.177.4`, `2.1.346 (Claude
    /// Code)`, `rust-v0.177.4`).
    pub(crate) fn find(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        let mut start = 0;
        while start < bytes.len() {
            // `start` is an ASCII digit's byte: always a char boundary.
            if bytes[start].is_ascii_digit()
                && (start == 0 || !bytes[start - 1].is_ascii_digit())
                && let Some(version) = Self::at(&text[start..])
            {
                return Some(version);
            }
            start += 1;
        }
        None
    }

    fn at(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, '.');
        let number = |s: &str| -> Option<u64> {
            let digits: String = s.chars().take_while(char::is_ascii_digit).collect();
            if digits.is_empty() {
                None
            } else {
                digits.parse().ok()
            }
        };
        let major = parts.next().and_then(|s| s.parse::<u64>().ok())?;
        let minor = parts.next().and_then(|s| s.parse::<u64>().ok())?;
        let patch = number(parts.next()?)?;
        Some(Self(major, minor, patch))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// Ask the CLI at `path` its version. `None`: it did not start, did not
/// answer in time, failed, or said something that is not a version. Its
/// whole process group is killed afterwards, so a descendant holding the
/// pipe neither blocks this nor outlives it.
pub(crate) async fn installed_version(agent: CliAgent, path: &Path) -> Option<Version> {
    let mut command = Command::new(path);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .lead_group()
        .kill_on_drop(true);
    // Asking the version must never set an update going.
    match agent {
        CliAgent::ClaudeCode => {
            command.env("DISABLE_AUTOUPDATER", "1");
        }
        CliAgent::Antigravity => {
            command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
        }
        CliAgent::Codex => {}
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            tracing::debug!(%error, agent = agent.as_str(), "cli updates: --version did not start");
            return None;
        }
    };
    let group = crate::rpc::group_of(&child);
    let stdout = child.stdout.take()?;
    let probe = async {
        let mut out = String::new();
        let read = stdout.take(CAP).read_to_string(&mut out).await;
        let exited = child.wait().await;
        (read, exited, out)
    };
    let outcome = tokio::time::timeout(TIMEOUT, probe).await;
    if let Some(pgid) = group {
        crate::rpc::kill_group(pgid, "cli updates: --version group");
    }
    match outcome {
        Ok((Ok(_), Ok(status), out)) if status.success() => Version::find(&out),
        Ok(_) => None,
        Err(_elapsed) => {
            tracing::debug!(agent = agent.as_str(), "cli updates: --version timed out");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_read_from_what_each_cli_prints() {
        assert_eq!(
            Version::find("2.1.346 (Claude Code)"),
            Some(Version(2, 1, 346))
        );
        assert_eq!(Version::find("codex-cli 0.177.4"), Some(Version(0, 177, 4)));
        assert_eq!(Version::find("rust-v0.177.4"), Some(Version(0, 177, 4)));
        assert_eq!(Version::find("1.5.30\n"), Some(Version(1, 5, 30)));
        assert_eq!(Version::find("v22.3.0-beta"), Some(Version(22, 3, 0)));
        assert_eq!(Version::find("no version here 1.2"), None);
        assert!(Version(2, 1, 10) > Version(2, 1, 9));
        assert_eq!(Version(1, 5, 30).to_string(), "1.5.30");
    }
}
