//! One-shot task completions (thread titles) on a coding-agent CLI: one
//! call on the person's CLI sign-in, no tools, no saved session, the
//! answer read back as plain text.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;

/// A CLI a task can run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliTaskRuntime {
    Claude,
    Codex,
}

impl CliTaskRuntime {
    /// From an orchestrator runtime id; `None` for every other provider.
    /// The app offers the same ids (`pages/providers.rs` `CLI_TASK_RUNTIMES`).
    pub fn from_runtime_id(id: &str) -> Option<Self> {
        match id {
            "claude-cli" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }
}

/// What to ask.
#[derive(Debug, Clone, Copy)]
pub struct CliTaskRequest<'a> {
    pub model: &'a str,
    /// `None`: the CLI's default effort.
    pub effort: Option<&'a str>,
    pub system: &'a str,
    pub prompt: &'a str,
}

#[derive(Debug, thiserror::Error)]
pub enum CliTaskError {
    #[error("the CLI is not installed")]
    NotInstalled,
    #[error("not a model or effort name")]
    InvalidName,
    #[error("the CLI could not be run: {0}")]
    Io(#[from] std::io::Error),
    #[error("the CLI did not answer in time")]
    TimedOut,
    #[error("the CLI failed ({status}): {detail}")]
    Failed { status: String, detail: String },
}

/// Bytes of the CLI's error output kept for the log.
const DETAIL_CHARS: usize = 300;

/// Run `request` on `runtime`'s CLI, found from `home`, within `timeout`.
pub async fn complete(
    runtime: CliTaskRuntime,
    home: &Path,
    request: CliTaskRequest<'_>,
    timeout: Duration,
) -> Result<String, CliTaskError> {
    let binary = match runtime {
        CliTaskRuntime::Claude => crate::claude::find_binary(home),
        CliTaskRuntime::Codex => crate::codex::find_binary(home),
    }
    .ok_or(CliTaskError::NotInstalled)?;
    complete_with(runtime, &binary, request, timeout).await
}

async fn complete_with(
    runtime: CliTaskRuntime,
    binary: &Path,
    request: CliTaskRequest<'_>,
    timeout: Duration,
) -> Result<String, CliTaskError> {
    if !is_name(request.model) || request.effort.is_some_and(|e| !is_name(e)) {
        return Err(CliTaskError::InvalidName);
    }
    // An empty folder of its own: no project instructions or repo around.
    let dir = std::env::temp_dir().join("zlo-cli-tasks");
    tokio::fs::create_dir_all(&dir).await?;
    match runtime {
        CliTaskRuntime::Claude => {
            let mut command = tokio::process::Command::new(binary);
            command.args(["-p", "--model", request.model]);
            if let Some(effort) = request.effort {
                command.args(["--effort", effort]);
            }
            command.args([
                "--no-session-persistence",
                "--tools",
                "",
                "--setting-sources",
                "",
                "--output-format",
                "text",
                "--system-prompt",
                request.system,
            ]);
            let stdout = run(command, &dir, request.prompt, timeout).await?;
            Ok(stdout.trim().to_string())
        }
        CliTaskRuntime::Codex => {
            // Codex has no system prompt flag: the instructions lead.
            let answer = dir.join(format!("{}.txt", uuid::Uuid::new_v4()));
            let mut command = tokio::process::Command::new(binary);
            command.args(["exec", "--ephemeral", "--skip-git-repo-check"]);
            command.args(["--sandbox", "read-only", "-m", request.model]);
            if let Some(effort) = request.effort {
                command.args(["-c", &format!("model_reasoning_effort=\"{effort}\"")]);
            }
            command.arg("--output-last-message").arg(&answer).arg("-");
            let prompt = format!("{}\n\n{}", request.system, request.prompt);
            let ran = run(command, &dir, &prompt, timeout).await;
            let read = tokio::fs::read_to_string(&answer).await;
            if let Err(error) = tokio::fs::remove_file(&answer).await {
                // A leftover answer file in the temp folder is harmless.
                tracing::debug!(%error, "cli task: answer file not removed");
            }
            ran?;
            Ok(read?.trim().to_string())
        }
    }
}

/// Model and effort names go to the CLI as arguments: letters, digits and
/// `-._/:` only, so none reads as a flag or breaks the Codex config value.
fn is_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && !value.starts_with('-')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '/' | ':'))
}

/// Run `command` in `dir` with `input` on stdin; its stdout when it exits 0.
async fn run(
    mut command: tokio::process::Command,
    dir: &Path,
    input: &str,
    timeout: Duration,
) -> Result<String, CliTaskError> {
    command
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn()?;
    let work = async {
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(input.as_bytes()).await?;
        }
        child.wait_with_output().await
    };
    // On timeout the child is dropped, which kills it.
    let output = tokio::time::timeout(timeout, work)
        .await
        .map_err(|_elapsed| CliTaskError::TimedOut)??;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail: String = stderr
            .trim()
            .chars()
            .rev()
            .take(DETAIL_CHARS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        return Err(CliTaskError::Failed {
            status: output.status.to_string(),
            detail,
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    // The fake CLIs are shell scripts.
    #![cfg(unix)]

    use super::*;

    /// A stand-in CLI: logs its arguments and stdin, then answers like the
    /// real one (Codex into its `--output-last-message` file).
    fn fake_cli(dir: &Path, name: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let log = dir.join("log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{log}.args'\ncat > '{log}.stdin'\n\
             prev=''\nfor a in \"$@\"; do\n  if [ \"$prev\" = --output-last-message ]; then printf '  Codex title\\n' > \"$a\"; fi\n  prev=\"$a\"\ndone\n\
             printf '  Claude title\\n'\n",
            log = log.display()
        );
        let path = dir.join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn logged(dir: &Path) -> (Vec<String>, String) {
        let args = std::fs::read_to_string(dir.join("log.args")).unwrap();
        let stdin = std::fs::read_to_string(dir.join("log.stdin")).unwrap();
        (args.lines().map(str::to_string).collect(), stdin)
    }

    const ASK: CliTaskRequest<'static> = CliTaskRequest {
        model: "claude-sonnet-5-5",
        effort: Some("low"),
        system: "Name the thread.",
        prompt: "User:\nHarden fedora",
    };

    #[tokio::test]
    async fn claude_runs_print_mode_without_tools_or_a_saved_session() {
        let dir = tempfile::tempdir().unwrap();
        let cli = fake_cli(dir.path(), "claude");
        let title = complete_with(CliTaskRuntime::Claude, &cli, ASK, Duration::from_secs(20))
            .await
            .unwrap();
        assert_eq!(title, "Claude title");
        let (args, stdin) = logged(dir.path());
        let expected = [
            "-p",
            "--model",
            "claude-sonnet-5-5",
            "--effort",
            "low",
            "--no-session-persistence",
            "--tools",
            "",
            "--setting-sources",
            "",
            "--output-format",
            "text",
            "--system-prompt",
            "Name the thread.",
        ];
        assert_eq!(args, expected);
        assert_eq!(stdin, "User:\nHarden fedora");
    }

    #[tokio::test]
    async fn codex_runs_ephemeral_read_only_and_answers_from_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let cli = fake_cli(dir.path(), "codex");
        let ask = CliTaskRequest {
            model: "gpt-6.1-sol",
            ..ASK
        };
        let title = complete_with(CliTaskRuntime::Codex, &cli, ask, Duration::from_secs(20))
            .await
            .unwrap();
        assert_eq!(title, "Codex title");
        let (args, stdin) = logged(dir.path());
        assert_eq!(
            args.iter().take(9).map(String::as_str).collect::<Vec<_>>(),
            [
                "exec",
                "--ephemeral",
                "--skip-git-repo-check",
                "--sandbox",
                "read-only",
                "-m",
                "gpt-6.1-sol",
                "-c",
                "model_reasoning_effort=\"low\"",
            ]
        );
        assert_eq!(args[9], "--output-last-message");
        assert_eq!(args[11], "-");
        assert!(!Path::new(&args[10]).exists(), "the answer file is removed");
        assert_eq!(stdin, "Name the thread.\n\nUser:\nHarden fedora");
    }

    #[tokio::test]
    async fn a_failing_or_flag_shaped_call_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let cli = fake_cli(dir.path(), "claude");
        let flag = CliTaskRequest {
            effort: Some("--dangerously-skip-permissions"),
            ..ASK
        };
        let refused =
            complete_with(CliTaskRuntime::Claude, &cli, flag, Duration::from_secs(20)).await;
        assert!(matches!(refused, Err(CliTaskError::InvalidName)));
        assert!(!dir.path().join("log.args").exists(), "never started");
        let failing = dir.path().join("failing");
        std::fs::write(&failing, "#!/bin/sh\necho 'not signed in' >&2\nexit 1\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o755)).unwrap();
        let failed = complete_with(
            CliTaskRuntime::Claude,
            &failing,
            ASK,
            Duration::from_secs(20),
        )
        .await;
        assert!(
            matches!(&failed, Err(CliTaskError::Failed { detail, .. }) if detail == "not signed in"),
            "{failed:?}"
        );
    }

    #[test]
    fn runtime_ids_and_names_are_checked() {
        assert_eq!(
            CliTaskRuntime::from_runtime_id("claude-cli"),
            Some(CliTaskRuntime::Claude)
        );
        assert_eq!(
            CliTaskRuntime::from_runtime_id("codex"),
            Some(CliTaskRuntime::Codex)
        );
        assert_eq!(CliTaskRuntime::from_runtime_id("inception"), None);
        assert!(is_name("claude-sonnet-5-5"));
        assert!(is_name("gpt-6.1-sol"));
        assert!(!is_name("--dangerously-skip-permissions"));
        assert!(!is_name("low\" ; x=\"1"));
        assert!(!is_name(""));
    }
}
