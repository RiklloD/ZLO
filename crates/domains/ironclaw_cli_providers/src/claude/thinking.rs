//! Thinking summaries. The CLI writes no thinking text unless asked
//! (`--thinking-display`, hidden from `--help`: `summarized`, `omitted`,
//! `highlights`); left alone, a thread's thoughts stream as empty deltas and
//! the person sees only "Thinking". t3code asks for summaries the same way.
//!
//! An older CLI rejects the flag at turn time and the whole turn would fail,
//! and some (2.1.70) still exit 0 for `--version` with a flag they do not
//! know, so support needs positive evidence: given an invalid value, a CLI
//! that knows the flag refuses it and names its choices. The probe runs in
//! the background, never on a turn's path; until it answers, turns run
//! without the flag. A probe that could not finish is not remembered.

use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::io::AsyncReadExt;

/// The argument that asks for thinking summaries.
pub(super) const SUMMARIES: &str = "--thinking-display=summarized";

/// A value no CLI accepts: one that knows the flag names its choices.
const PROBE_ARG: &str = "--thinking-display=zlo-probe";

/// How long the probe may take (a Node CLI starts in well under this).
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// How much of the probe's error output is read (the refusal is one line).
const PROBE_STDERR_MAX: u64 = 8 * 1024;

/// Whether one account's CLI takes [`SUMMARIES`].
pub(super) struct ThinkingSupport {
    /// Settled without asking the binary (tests, compaction).
    settled: Option<bool>,
    state: Mutex<Probe>,
}

#[derive(Default)]
struct Probe {
    known: Option<bool>,
    running: bool,
}

impl ThinkingSupport {
    /// Asks the binary (in the background) whether it knows the flag.
    pub(super) fn probing() -> Arc<Self> {
        Arc::new(Self {
            settled: None,
            state: Mutex::default(),
        })
    }

    /// Never asks: turns pass the flag when `on`.
    pub(super) fn settled(on: bool) -> Arc<Self> {
        Arc::new(Self {
            settled: Some(on),
            state: Mutex::default(),
        })
    }

    /// Whether a turn starting now passes [`SUMMARIES`]. Never waits: with
    /// no answer yet, a probe starts in the background (one
    /// at a time) and this turn runs without the flag.
    pub(super) fn for_turn(self: &Arc<Self>, binary: &Path, config_dir: Option<&Path>) -> bool {
        if let Some(on) = self.settled {
            return on;
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(on) = state.known {
            return on;
        }
        if state.running {
            return false;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return false;
        };
        state.running = true;
        drop(state);
        let me = Arc::clone(self);
        let binary = binary.to_path_buf();
        let config_dir = config_dir.map(Path::to_path_buf);
        runtime.spawn(async move {
            let answer = supported(&binary, config_dir.as_deref()).await;
            let mut state = me.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.running = false;
            if answer.is_some() {
                state.known = answer;
            }
        });
        false
    }
}

/// Whether `binary` knows [`SUMMARIES`], run as a turn would be for the
/// account (`CLAUDE_CONFIG_DIR` set or cleared the same way). `Some(true)`:
/// it refused the invalid value naming the choices. `Some(false)`: it
/// answered without knowing the flag (exit 0 for `--version`, or an
/// unknown-option error naming it). `None`: no recognisable answer (it could
/// not start, timed out, crashed, or said something else), so nothing is
/// known and a later turn asks again.
pub(super) async fn supported(binary: &Path, config_dir: Option<&Path>) -> Option<bool> {
    let mut cmd = tokio::process::Command::new(binary);
    cmd.arg(PROBE_ARG)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    match config_dir {
        Some(dir) => cmd.env("CLAUDE_CONFIG_DIR", dir),
        None => cmd.env_remove("CLAUDE_CONFIG_DIR"),
    };
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) => {
            tracing::debug!(%error, "claude cli: thinking-summary probe did not start");
            return None;
        }
    };
    let stderr = child.stderr.take();
    let answer = async {
        let mut said = Vec::new();
        if let Some(stderr) = stderr
            && let Err(error) = stderr.take(PROBE_STDERR_MAX).read_to_end(&mut said).await
        {
            tracing::debug!(%error, "claude cli: thinking-summary probe output unreadable");
        }
        (child.wait().await, said)
    };
    let (status, said) = match tokio::time::timeout(PROBE_TIMEOUT, answer).await {
        Ok((Ok(status), said)) => (status, said),
        Ok((Err(error), _)) => {
            tracing::debug!(%error, "claude cli: thinking-summary probe lost");
            return None;
        }
        Err(_) => {
            tracing::debug!("claude cli: thinking-summary probe timed out");
            return None;
        }
    };
    let said = String::from_utf8_lossy(&said).to_ascii_lowercase();
    let names_flag = said.contains("--thinking-display");
    if status.success() {
        Some(false)
    } else if names_flag && said.contains("summarized") {
        Some(true)
    } else if names_flag && said.contains("unknown option") {
        Some(false)
    } else {
        None
    }
}

impl super::ClaudeCliRuntime {
    /// Settle whether turns ask for thinking summaries instead of asking the
    /// binary (tests whose fake CLI logs every start set it).
    pub fn with_thinking_summaries(mut self, on: bool) -> Self {
        self.thinking_summaries = ThinkingSupport::settled(on);
        self
    }

    /// Ask the binary now whether it takes the flag, in the background, so
    /// the first turn need not run without it.
    pub fn start_thinking_probe(&self) {
        self.thinking_summaries();
    }

    /// Whether a turn starting now asks for thinking summaries.
    pub(super) fn thinking_summaries(&self) -> bool {
        self.thinking_summaries
            .for_turn(&self.config.binary, self.config.config_dir.as_deref())
    }
}

// The agent here is a shell script, which Windows starts as no program.
#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use super::*;

    /// A fake CLI: `knows` refuses an invalid `--thinking-display` value the
    /// way 2.1.328 does; otherwise `--version` exits 0 whatever else it is
    /// given (2.1.70). It notes the `CLAUDE_CONFIG_DIR` it ran with.
    fn script(dir: &Path, knows: bool) -> PathBuf {
        let path = dir.join("claude");
        let refuse = if knows {
            r#"case "$1" in --thinking-display=summarized|--thinking-display=omitted|--thinking-display=highlights) ;; --thinking-display=*) echo "error: option '--thinking-display <display>' argument '${1#*=}' is invalid. Allowed choices are summarized, omitted, highlights." >&2; exit 1;; esac"#
        } else {
            ""
        };
        let body = format!(
            "#!/bin/sh\necho \"${{CLAUDE_CONFIG_DIR:-unset}}\" >> {log}\n{refuse}\nexit 0\n",
            log = dir.join("env.log").display()
        );
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn crashing(dir: &Path) -> PathBuf {
        let path = dir.join("claude-crash");
        std::fs::write(&path, "#!/bin/sh\necho 'segfault' >&2\nexit 139\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// Until the background probe has settled (one is not running).
    async fn settled(support: &ThinkingSupport) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            if !support.state.lock().unwrap().running {
                return;
            }
            assert!(tokio::time::Instant::now() < deadline, "the probe settled");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn only_a_cli_that_names_the_flags_choices_counts_as_knowing_it() {
        let dir = tempfile::tempdir().unwrap();
        let knows = script(dir.path(), true);
        assert_eq!(supported(&knows, None).await, Some(true));
        let older = script(dir.path(), false);
        assert_eq!(
            supported(&older, None).await,
            Some(false),
            "exit 0 is not evidence"
        );
        assert_eq!(supported(&dir.path().join("missing"), None).await, None);
        assert_eq!(
            supported(&crashing(dir.path()), None).await,
            None,
            "a crash is no answer"
        );
    }

    #[tokio::test]
    async fn the_probe_runs_with_the_accounts_config_dir() {
        let dir = tempfile::tempdir().unwrap();
        let cli = script(dir.path(), true);
        supported(&cli, Some(Path::new("/acct/two"))).await;
        supported(&cli, None).await;
        let log = std::fs::read_to_string(dir.path().join("env.log")).unwrap();
        assert_eq!(log.lines().collect::<Vec<_>>(), ["/acct/two", "unset"]);
    }

    /// A turn never waits for the probe: while it runs, turns go without the
    /// flag; once settled, they follow the answer.
    #[tokio::test]
    async fn turns_follow_the_answer_without_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let cli = script(dir.path(), true);
        let support = ThinkingSupport::probing();
        assert!(!support.for_turn(&cli, None), "pending: no flag, no wait");
        settled(&support).await;
        assert!(support.for_turn(&cli, None), "settled: the flag");
        let asked = std::fs::read_to_string(dir.path().join("env.log")).unwrap();
        assert_eq!(asked.lines().count(), 1, "asked once: {asked}");
    }

    /// A probe that gave no recognisable answer is not remembered: the next
    /// turn asks again.
    #[tokio::test]
    async fn no_answer_is_not_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let cli = crashing(dir.path());
        let support = ThinkingSupport::probing();
        assert!(!support.for_turn(&cli, None));
        settled(&support).await;
        assert!(support.state.lock().unwrap().known.is_none());
    }
}
