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

/// Whether one question can be put to the provider `id` outside a thread:
/// not to a coding agent other than [`CliTaskRuntime`]'s.
pub fn answers(id: &str) -> bool {
    let agent = id == "antigravity"
        || id == "muse"
        || crate::acp::agents::AGENTS
            .iter()
            .any(|agent| agent.id == id);
    CliTaskRuntime::from_runtime_id(id).is_some() || !agent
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
    // An empty folder of its own (no project instructions or repo around),
    // in the person's home: on Linux the temp folder is shared with every
    // user, who could plant the answer file.
    let dir = home.join(".cache").join("zlo-cli-tasks");
    complete_with(runtime, &binary, &dir, request, timeout).await
}

async fn complete_with(
    runtime: CliTaskRuntime,
    binary: &Path,
    dir: &Path,
    request: CliTaskRequest<'_>,
    timeout: Duration,
) -> Result<String, CliTaskError> {
    if !is_name(request.model) || request.effort.is_some_and(|e| !is_name(e)) {
        return Err(CliTaskError::InvalidName);
    }
    tokio::fs::create_dir_all(dir).await?;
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
            let stdout = run(command, dir, request.prompt, timeout).await?;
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
            let ran = run(command, dir, &prompt, timeout).await;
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
    let mut child = crate::rpc::start(&mut command)?;
    let work = async {
        if let Some(mut stdin) = child.stdin.take()
            && let Err(error) = stdin.write_all(input.as_bytes()).await
            // One that quit before it read says why with its exit.
            && error.kind() != std::io::ErrorKind::BrokenPipe
        {
            return Err(error);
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

// The fake CLIs are shell scripts.
#[cfg(all(test, unix))]
#[path = "task_completion_tests.rs"]
mod tests;
