//! Thinking summaries. The CLI writes no thinking text unless asked
//! (`--thinking-display`, hidden from `--help`: `summarized`, `omitted`,
//! `highlights`); left alone, a thread's thoughts stream as empty deltas and
//! the person sees only "Thinking". t3code asks for summaries the same way.
//! An older CLI rejects the flag and the whole turn would fail, so each
//! runtime asks its binary once whether it accepts it.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

/// The argument that asks for thinking summaries.
pub(super) const SUMMARIES: &str = "--thinking-display=summarized";

/// How long the probe may take (a Node CLI starts in well under this).
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether `binary` accepts [`SUMMARIES`]: `--version` with the flag exits 0
/// where it is known and fails on an unknown option or value.
pub(super) async fn supported(binary: &Path) -> bool {
    let mut cmd = tokio::process::Command::new(binary);
    cmd.arg(SUMMARIES)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(PROBE_TIMEOUT, cmd.status()).await {
        Ok(Ok(status)) => status.success(),
        Ok(Err(error)) => {
            tracing::debug!(%error, "claude cli: thinking-summary probe did not start");
            false
        }
        Err(_) => {
            tracing::debug!("claude cli: thinking-summary probe timed out");
            false
        }
    }
}

impl super::ClaudeCliRuntime {
    /// Settle whether turns ask for thinking summaries instead of asking the
    /// binary (tests whose fake CLI logs every start set it).
    pub fn with_thinking_summaries(mut self, on: bool) -> Self {
        self.thinking_summaries = tokio::sync::OnceCell::new_with(Some(on));
        self
    }

    /// Whether turns ask for thinking summaries (see `thinking.rs`).
    pub(super) async fn thinking_summaries(&self) -> bool {
        *self
            .thinking_summaries
            .get_or_init(|| supported(&self.config.binary))
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn script(dir: &Path, body: &str) -> std::path::PathBuf {
        let path = dir.join("claude");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[tokio::test]
    async fn the_probe_follows_whether_the_cli_accepts_the_flag() {
        let dir = tempfile::tempdir().unwrap();
        let knows = script(
            dir.path(),
            r#"[ "$1" = "--thinking-display=summarized" ] && [ "$2" = "--version" ] && exit 0; exit 1"#,
        );
        assert!(supported(&knows).await);
        let older = script(
            dir.path(),
            "echo \"error: unknown option '$1'\" >&2; exit 1",
        );
        assert!(!supported(&older).await);
        assert!(!supported(&dir.path().join("missing")).await);
    }
}
