//! The provider sees no scripted keystrokes for trust, approvals or login.
//! The only text typed is a bracketed paste into a checked remote composer.
//! Never copy raw screens into history: they contain identity and context.
use super::config::Target;
use super::terminal::Terminal;
use super::{Duration, Path, PathBuf, Provider, RuntimeError, Uuid, reject};
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::{sleep, timeout};

const START: Duration = Duration::from_secs(60);
const UNKNOWN: &str = "Cloud result unverified. Check the provider before retrying.";
const APPROVAL: &str = "The provider needs your approval or sign-in. Open the provider to continue. ZLO did not answer.";
const LIMIT: &str = "usage_limit: Cloud subscription quota reached.";
const PROJECT: &str =
    "Nothing was sent. Antigravity did not confirm the configured remote project.";

fn command(worker: &Path, provider: Provider, cwd: &Path) -> Command {
    let mut cmd = Command::new(worker);
    cmd.args(["hosted", "worker", provider.worker_name()])
        .current_dir(cwd)
        .env("TERM", "xterm-256color")
        .kill_on_drop(true);
    cmd
}

#[derive(serde::Deserialize)]
pub(crate) struct SignIn {
    pub account: String,
    remote_plans: Vec<String>,
}

/// Who `provider`'s CLI is signed in as from `cwd`, on a subscription, or
/// the worker's words for why that will not do.
pub(crate) async fn signed_in(
    worker: &Path,
    provider: Provider,
    cwd: &Path,
) -> Result<SignIn, String> {
    let output = timeout(
        // A computer short of room is when the cloud is asked for.
        Duration::from_secs(30),
        command(worker, provider, cwd)
            .arg("--check")
            .stdin(Stdio::null())
            .output(),
    )
    .await
    .map_err(|_| "The subscription check did not answer in time.".to_string())?
    .map_err(|e| format!("The subscription could not be checked ({}).", e.kind()))?;
    if output.status.success()
        && output.stdout.len() < 512
        && let Ok(report) = serde_json::from_slice::<SignIn>(&output.stdout)
        && (matches!(provider, Provider::Claude) || !report.remote_plans.is_empty())
    {
        return Ok(report);
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let why = said.lines().find_map(|l| l.trim().strip_prefix("Error: "));
    Err(why.map_or_else(
        || "The subscription could not be confirmed.".to_string(),
        |why| why.chars().filter(|c| !c.is_control()).take(400).collect(),
    ))
}

pub(super) async fn check(
    worker: &Path,
    provider: Provider,
    cwd: &Path,
    account: &str,
) -> Result<Vec<String>, RuntimeError> {
    match signed_in(worker, provider, cwd).await {
        Ok(now) if now.account == account => Ok(now.remote_plans),
        Ok(_) => Err(reject(
            "the sign-in changed since the cloud was allowed; allow it again in the profile's settings",
        )),
        Err(why) => Err(RuntimeError::Rejected(why)),
    }
}

pub(super) struct Job {
    pub worker: PathBuf,
    pub provider: Provider,
    pub root: PathBuf,
    pub account: String,
    pub remote_plans: Vec<String>,
    pub target: Target,
    pub ticket: PathBuf,
    pub brief: String,
}

fn io_error(error: std::io::Error) -> String {
    format!("The hosted terminal failed ({}). {UNKNOWN}", error.kind())
}

impl Job {
    fn open(&self, cwd: &Path, option: &str, value: &str) -> Result<Screen, String> {
        let mut cmd = command(&self.worker, self.provider, cwd);
        cmd.args([
            option,
            value,
            "--account",
            &self.account,
            "--acknowledge-upload",
        ]);
        let terminal = Terminal::spawn(&mut cmd).map_err(io_error)?;
        Ok(Screen {
            terminal,
            parser: vt100::Parser::new(40, 120, 0),
        })
    }

    pub(super) async fn drive(
        &self,
        takeover: &mut String,
        notify: impl Fn(&str) + Send,
    ) -> Result<String, String> {
        if let Target::Claude { reader } = &self.target {
            super::reader::ensure(&self.root, reader)
                .await
                .map_err(|why| format!("Nothing was sent. {why}"))?;
        }
        // A durable, exclusive claim before starting either program. Even
        // after a crash a second process cannot resend the brief.
        let mut ticket = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&self.ticket)
            .await
            .map_err(io_error)?;
        ticket.sync_all().await.map_err(io_error)?;
        if let Some(dir) = self.ticket.parent() {
            tokio::fs::File::open(dir)
                .await
                .map_err(io_error)?
                .sync_all()
                .await
                .map_err(io_error)?;
        }
        let key = Uuid::new_v4().simple().to_string();
        let key = key.chars().take(16).collect::<String>();
        let prompt = format!(
            "{} {}",
            include_str!("../../prompts/hosted.md")
                .trim()
                .replace("{key}", &key),
            self.brief.replace("\r\n", "\n").replace('\r', "\n")
        );
        match &self.target {
            Target::Claude { reader } => {
                let mut start = self.open(&self.root, "--start", &prompt)?;
                let session = timeout(START, start.claude_id())
                    .await
                    .map_err(|_| UNKNOWN.to_owned())??;
                *takeover = format!("https://claude.ai/code/{session}");
                save(&mut ticket, takeover).await?;
                notify(takeover);
                // A snapshot only. Never type into the resumed local conversation.
                let lock = tokio::fs::OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .mode(0o600)
                    .open(reader.with_extension("lock"))
                    .await
                    .map_err(io_error)?
                    .into_std()
                    .await;
                for delay in [
                    8, 8, 15, 30, 60, 90, 120, 180, 240, 300, 300, 300, 300, 300, 300, 300, 300,
                ] {
                    sleep(Duration::from_secs(delay)).await;
                    match lock.try_lock() {
                        Ok(()) => {}
                        Err(std::fs::TryLockError::WouldBlock) => continue,
                        Err(std::fs::TryLockError::Error(e)) => return Err(io_error(e)),
                    }
                    let mut view = self.open(reader, "--teleport", &session)?;
                    let answer = timeout(START, view.snapshot(&key))
                        .await
                        .map_err(|_| UNKNOWN.to_owned())??;
                    drop(view);
                    lock.unlock().map_err(io_error)?;
                    if let Some(answer) = answer {
                        return Ok(answer);
                    }
                }
                Err(UNKNOWN.into())
            }
            Target::Antigravity { project } => {
                let mut view = self.open(&self.root, "--project", project)?;
                timeout(
                    START,
                    view.submit(project, &prompt, &key, &self.remote_plans),
                )
                .await
                .map_err(|_| UNKNOWN.to_owned())??;
                *takeover = "Check Antigravity Agent View for the remote conversation.".into();
                notify(takeover);
                let answer = view.response(&key).await?;
                // At idle the CLI's normal exit prints the provider-issued id.
                if let Ok(Ok(id)) = timeout(Duration::from_secs(6), view.close()).await {
                    *takeover = format!("Resume with agy --remote-agent --conversation {id}");
                    save(&mut ticket, takeover).await?;
                }
                Ok(answer)
            }
        }
    }
}

async fn save(file: &mut tokio::fs::File, text: &str) -> Result<(), String> {
    file.write_all(text.as_bytes()).await.map_err(io_error)?;
    file.sync_all().await.map_err(io_error)
}

struct Screen {
    terminal: Terminal,
    parser: vt100::Parser,
}

fn gate(frame: &str) -> Result<(), String> {
    let lower = frame.to_ascii_lowercase();
    if [
        "trust this folder",
        "do you trust",
        "upload this repository",
        "allow this",
        "needs your approval",
        "permission required",
        "requires your approval",
        "waiting for approval",
        "enter to confirm",
        "enter confirm",
        "do you want to proceed",
        "sign in to continue",
    ]
    .iter()
    .any(|s| lower.contains(s))
    {
        return Err(APPROVAL.into());
    }
    if [
        "usage limit reached",
        "quota exceeded",
        "rate limit reached",
        "out of credits",
        "you've hit your limit",
    ]
    .iter()
    .any(|s| lower.contains(s))
    {
        return Err(LIMIT.into());
    }
    Ok(())
}

fn answer(frame: &str, key: &str) -> Option<String> {
    let (_, tail) = frame.rsplit_once(&format!("BEGIN_{key}"))?;
    let (answer, _) = tail.split_once(&format!("END_{key}"))?;
    let answer = answer.trim();
    (!answer.is_empty() && answer.len() <= 4096).then(|| answer.to_owned())
}

fn session_id(frame: &str) -> Option<String> {
    let resume = frame
        .lines()
        .find_map(|s| s.trim().strip_prefix("Resume with: claude --teleport "))?;
    if !(resume.starts_with("session_") || resume.starts_with("cse_"))
        || resume.len() > 128
        || !resume
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return None;
    }
    let link = format!("View: https://claude.ai/code/{resume}");
    frame
        .lines()
        .any(|s| s.trim().split('?').next() == Some(&link))
        .then(|| resume.into())
}

impl Screen {
    async fn read(&mut self) -> Result<bool, String> {
        let mut buf = [0; 8192];
        let n = self.terminal.read(&mut buf).await.map_err(io_error)?;
        self.parser.process(&buf[..n]);
        Ok(n != 0)
    }

    async fn claude_id(&mut self) -> Result<String, String> {
        while self.read().await? {
            gate(&self.parser.screen().contents())?;
        }
        if !self.terminal.wait().await.map_err(io_error)?.success() {
            return Err(UNKNOWN.into());
        }
        session_id(&self.parser.screen().contents()).ok_or_else(|| UNKNOWN.into())
    }

    async fn snapshot(&mut self, key: &str) -> Result<Option<String>, String> {
        while self.read().await? {
            let frame = self.parser.screen().contents();
            gate(&frame)?;
            if frame
                .lines()
                .any(|line| line.trim().starts_with("∷ Session resumed"))
            {
                return Ok(answer(&frame, key));
            }
        }
        Err(UNKNOWN.into())
    }

    async fn submit(
        &mut self,
        project: &str,
        prompt: &str,
        key: &str,
        plans: &[String],
    ) -> Result<(), String> {
        let mut ready = false;
        loop {
            match timeout(Duration::from_millis(800), self.read()).await {
                Ok(Ok(false)) => return Err(PROJECT.into()),
                Ok(Err(e)) => return Err(e),
                Err(_) if ready => break,
                Err(_) => continue,
                Ok(Ok(true)) => {}
            }
            let screen = self.parser.screen();
            let frame = screen.contents();
            if frame.contains("Project Not Found") || frame.contains("default remote project") {
                return Err(PROJECT.into());
            }
            gate(&frame)?;
            ready = screen.bracketed_paste()
                && frame.contains("remote workspace")
                && plans
                    .iter()
                    .any(|plan| frame.contains(&format!("({plan})")))
                && frame.lines().any(|l| {
                    l.trim_start().starts_with("? for shortcuts")
                        && l.contains(&format!("remote · {project} · "))
                })
                && frame.lines().any(|l| l.trim() == ">");
        }
        self.terminal
            .write_all(format!("\x1b[200~{prompt}\x1b[201~").as_bytes())
            .await
            .map_err(io_error)?;
        // Let the paste render. Don't press Return on a new dialog.
        loop {
            match timeout(Duration::from_millis(300), self.read()).await {
                Ok(Ok(true)) => gate(&self.parser.screen().contents())?,
                Ok(Ok(false)) => return Err(UNKNOWN.into()),
                Ok(Err(e)) => return Err(e),
                Err(_) => break,
            }
        }
        let screen = self.parser.screen();
        // A stale footer behind a modal is insufficient. Require the
        // nonce from this paste or the CLI's collapsed paste indicator.
        let frame = screen.contents();
        if !screen.bracketed_paste()
            || !frame.contains(&format!("remote · {project} · "))
            || !(frame.contains(key) || frame.contains("[Pasted text"))
        {
            return Err(PROJECT.into());
        }
        self.terminal.write_all(b"\r").await.map_err(io_error)
    }

    async fn response(&mut self, key: &str) -> Result<String, String> {
        let mut busy = false;
        while self.read().await? {
            let frame = self.parser.screen().contents();
            gate(&frame)?;
            busy |= frame.contains("esc to cancel");
            if busy && frame.contains("? for shortcuts") && !frame.contains("esc to cancel") {
                return answer(&frame, key).ok_or_else(|| UNKNOWN.to_owned());
            }
        }
        Err(UNKNOWN.into())
    }

    async fn close(&mut self) -> Result<Uuid, String> {
        self.terminal
            .write_all(b"\x03\x03")
            .await
            .map_err(io_error)?;
        while self.read().await? {}
        let frame = self.parser.screen().contents();
        frame
            .lines()
            .find_map(|l| l.trim().strip_prefix("agy --remote-agent --conversation="))
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| UNKNOWN.into())
    }
}
