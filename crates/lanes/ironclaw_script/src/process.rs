//! Runs a finished program: one JSON object a line, its calls out on stdout,
//! our answers in on stdin (`docs/internal/plans/2026-12-25-blood-scripts.md`).

use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ironclaw_host_api::script::{
    MAX_SCRIPT_CALLS, MAX_SCRIPT_LOG_BYTES, MAX_SCRIPT_OUTPUT_BYTES, MAX_SCRIPT_REPLY_BYTES,
    ScriptEnd, ScriptError, ScriptHost, ScriptOutcome,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStderr, ChildStdin};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::cache::internal;
use crate::calls;
use crate::compile::millis;
use crate::report;
use crate::sandbox::Sandbox;
use crate::wrap::LineMap;

/// How long to wait for the rest of an ended program's stderr.
const ERROR_TEXT_WAIT: Duration = Duration::from_secs(1);
const MAX_ERROR_TEXT: usize = 16 * 1024;

pub(crate) struct Run<'a> {
    pub(crate) program: &'a Path,
    /// Where its private folder is made.
    pub(crate) folders: &'a Path,
    pub(crate) input: &'a Value,
    pub(crate) timeout: Duration,
    pub(crate) lines: &'a LineMap,
    pub(crate) compile_ms: u64,
}

/// What a run has come to so far; kept when it is cut.
#[derive(Default)]
struct Progress {
    output: Option<Value>,
    log: Vec<String>,
    log_bytes: usize,
    calls: u32,
    /// The program said why it gives up.
    gave_up: Option<Stopped>,
}

/// Why a run failed.
struct Stopped {
    code: String,
    message: String,
}

impl Stopped {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

pub(crate) async fn run(
    run: Run<'_>,
    sandbox: &Sandbox,
    host: Arc<dyn ScriptHost>,
) -> Result<ScriptOutcome, ScriptError> {
    std::fs::create_dir_all(run.folders)
        .map_err(|error| internal("making the script's folder", &error))?;
    // Removed again when the run is over, however it ends.
    let folder = tempfile::Builder::new()
        .prefix("run-")
        .tempdir_in(run.folders)
        .map_err(|error| internal("making the script's folder", &error))?;
    let mut command = sandbox
        .command(run.program, folder.path(), run.timeout)
        .await
        .map_err(|error| internal("preparing the script's sandbox", &error))?;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    let deadline = started + run.timeout;
    let (mut child, mut group) = crate::spawn::spawn(command)
        .await
        .map_err(|error| internal("starting the script", &error))?;
    // Before it gets its input, which it waits for.
    #[cfg(windows)]
    group
        .limit(run.timeout)
        .map_err(|error| internal("limiting the script", &error))?;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(internal("starting the script", &"it has no pipes"));
    };
    let error_text = tokio::spawn(read_error_text(stderr));
    let mut progress = Progress::default();
    let first = format!("{}\n", json!({ "input": run.input }));
    let work = async {
        let (answers, queue) = mpsc::unbounded_channel();
        let reading = serve(
            BufReader::new(stdout),
            answers,
            &host,
            deadline,
            &mut progress,
        );
        // Beside the reading, not before it: a program may talk before it
        // reads, and neither side must wait for the other's pipe.
        tokio::select! {
            result = reading => result?,
            never = write_lines(stdin, first, queue) => match never {},
        }
        child
            .wait()
            .await
            .map_err(|error| Stopped::new("internal", format!("the script was lost: {error}")))
    };
    let result = tokio::time::timeout_at(deadline, work).await;
    group.kill();
    let run_ms = millis(started.elapsed());
    let end = match result {
        Err(_elapsed) => ScriptEnd::TimedOut,
        Ok(Err(stopped)) => failed(stopped),
        Ok(Ok(status)) => {
            let error_text = match tokio::time::timeout(ERROR_TEXT_WAIT, error_text).await {
                Ok(Ok(text)) => text,
                Ok(Err(error)) => {
                    tracing::debug!(%error, "a script's error text was lost");
                    String::new()
                }
                Err(error) => {
                    tracing::debug!(%error, "a script's error text did not end");
                    String::new()
                }
            };
            if !status.success() {
                tracing::debug!(%status, %error_text, "script ended badly");
            }
            match progress.gave_up.take() {
                Some(stopped) => failed(stopped),
                None if status.success() => ScriptEnd::Completed,
                None => failed(why_it_ended(status, &error_text, run.lines)),
            }
        }
    };
    Ok(ScriptOutcome {
        end,
        output: progress.output,
        log: progress.log,
        calls: progress.calls,
        compile_ms: run.compile_ms,
        run_ms,
    })
}

fn failed(stopped: Stopped) -> ScriptEnd {
    ScriptEnd::Failed {
        code: stopped.code,
        message: stopped.message,
    }
}

/// Reads the program's lines until it closes its output, and answers them.
async fn serve(
    mut from: impl AsyncBufRead + Unpin,
    answers: mpsc::UnboundedSender<String>,
    host: &Arc<dyn ScriptHost>,
    deadline: Instant,
    progress: &mut Progress,
) -> Result<(), Stopped> {
    while let Some(line) = read_line(&mut from).await? {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let mut message = match serde_json::from_slice::<Value>(&line) {
            Ok(Value::Object(message)) => message,
            Ok(_) => return Err(protocol("a line that is no object")),
            Err(error) => {
                tracing::debug!(%error, "a script wrote a line that is no JSON");
                return Err(protocol("a line that is no JSON"));
            }
        };
        if let Some(id) = message.remove("id") {
            let Some(Value::String(op)) = message.remove("op") else {
                return Err(protocol("a call without an operation"));
            };
            let args = message.remove("args").unwrap_or(Value::Null);
            let count = calls::count(&op, &args);
            progress.calls = progress.calls.saturating_add(count);
            if progress.calls > MAX_SCRIPT_CALLS {
                progress.calls = MAX_SCRIPT_CALLS;
                return Err(Stopped::new(
                    "too_many_calls",
                    format!("a run may make {MAX_SCRIPT_CALLS} calls at most"),
                ));
            }
            let answer = calls::answer(&id, &op, args, host, deadline).await;
            if answers.send(answer).is_err() {
                // Nobody writes any more: the program closed its input.
                tracing::debug!("a script's answer had no reader");
            }
        } else if let Some(output) = message.remove("out") {
            let size = output.to_string().len();
            if size > MAX_SCRIPT_OUTPUT_BYTES {
                return Err(Stopped::new(
                    "output_too_large",
                    format!(
                        "the answer has {size} bytes; {MAX_SCRIPT_OUTPUT_BYTES} is the most: hand back less"
                    ),
                ));
            }
            progress.output = Some(output);
        } else if let Some(text) = message.remove("log") {
            let text = match text {
                Value::String(text) => text,
                other => other.to_string(),
            };
            progress.log_bytes = progress.log_bytes.saturating_add(text.len());
            if progress.log_bytes > MAX_SCRIPT_LOG_BYTES {
                return Err(Stopped::new(
                    "log_too_large",
                    format!("a run may log {MAX_SCRIPT_LOG_BYTES} bytes at most"),
                ));
            }
            progress.log.push(text);
        } else if let Some(fail) = message.remove("fail") {
            let part = |name: &str| fail.get(name).and_then(Value::as_str).unwrap_or_default();
            let code = Some(part("code")).filter(|code| !code.is_empty());
            progress.gave_up = Some(Stopped::new(code.unwrap_or("failed"), part("message")));
        } else {
            return Err(protocol("a line ZLO does not know"));
        }
    }
    Ok(())
}

fn protocol(what: &str) -> Stopped {
    Stopped::new(
        "protocol",
        format!(
            "the script wrote {what} to its output, which belongs to ZLO: use `zlo.log` or `zlo.out`"
        ),
    )
}

/// The next line without its end; `None` at the end of the output.
async fn read_line(from: &mut (impl AsyncBufRead + Unpin)) -> Result<Option<Vec<u8>>, Stopped> {
    let mut line = Vec::new();
    loop {
        let (used, ended) = {
            let chunk = from.fill_buf().await.map_err(|error| {
                Stopped::new("internal", format!("the script was lost: {error}"))
            })?;
            if chunk.is_empty() {
                return Ok(Some(line).filter(|line| !line.is_empty()));
            }
            match chunk.iter().position(|byte| *byte == b'\n') {
                Some(end) => {
                    line.extend_from_slice(&chunk[..end]); // safety: bytes
                    (end + 1, true)
                }
                None => {
                    line.extend_from_slice(chunk);
                    (chunk.len(), false)
                }
            }
        };
        from.consume(used);
        if line.len() > MAX_SCRIPT_REPLY_BYTES {
            return Err(Stopped::new(
                "line_too_large",
                format!("the script sent more than {MAX_SCRIPT_REPLY_BYTES} bytes at once"),
            ));
        }
        if ended {
            return Ok(Some(line));
        }
    }
}

/// Writes the input and then every answer. It never ends by itself: whether
/// the run is over is told by the program's output, not by its input.
async fn write_lines(
    mut to: ChildStdin,
    first: String,
    mut queue: mpsc::UnboundedReceiver<String>,
) -> std::convert::Infallible {
    let mut next = Some(first);
    while let Some(line) = next {
        let written = async {
            to.write_all(line.as_bytes()).await?;
            to.flush().await
        };
        if let Err(error) = written.await {
            tracing::debug!(%error, "a script reads its input no more");
            break;
        }
        next = queue.recv().await;
    }
    // Keeps the pipe open: its end would look like ZLO going away.
    let _to = to;
    std::future::pending().await
}

async fn read_error_text(from: ChildStderr) -> String {
    let mut kept = Vec::new();
    if let Err(error) = read_some(from, &mut kept).await {
        tracing::debug!(%error, "a script's error text broke off");
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// Reads to the end so the program never blocks on it, keeping the start.
async fn read_some(mut from: impl AsyncRead + Unpin, kept: &mut Vec<u8>) -> std::io::Result<()> {
    let mut chunk = [0u8; 4096];
    loop {
        let count = from.read(&mut chunk).await?;
        if count == 0 {
            return Ok(());
        }
        let room = MAX_ERROR_TEXT.saturating_sub(kept.len());
        kept.extend_from_slice(&chunk[..count.min(room)]); // safety: bytes
    }
}

/// The program ended badly and said nothing on its output.
fn why_it_ended(status: ExitStatus, error_text: &str, lines: &LineMap) -> Stopped {
    if let Some((code, words)) = report::last_words(error_text, lines) {
        return Stopped::new(code, words);
    }
    if let Some(words) = error_text.trim().strip_prefix("bwrap: ") {
        tracing::debug!(words, "bwrap did not start a script");
        return Stopped::new("internal", "the script's sandbox did not start");
    }
    match signal(status) {
        #[cfg(unix)]
        Some(libc::SIGXCPU | libc::SIGKILL) => Stopped::new(
            "killed",
            "the script was ended: it used more processor time or memory than a run may",
        ),
        Some(signal) => Stopped::new(
            "crashed",
            format!("the script crashed (signal {signal}): it may have run out of memory"),
        ),
        None => Stopped::new(
            "failed",
            match status.code() {
                Some(code) => format!("the script ended with status {code} and gave no reason"),
                None => "the script ended without a reason".to_string(),
            },
        ),
    }
}

/// The signal that ended the program; `bwrap` tells it as 128 and more.
fn signal(status: ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return Some(signal);
        }
    }
    status
        .code()
        .filter(|code| *code > 128)
        .map(|code| code - 128)
}
