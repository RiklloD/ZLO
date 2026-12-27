//! `zlo hosted worker`: the same handoffs for ZLO's own runtimes, which start
//! this command as a child process. Hidden from help; not for people.
//!
//! It is stricter than the operator's commands, never looser: every check of
//! those applies, and a launch also names the account it was agreed for
//! (`--account`, from an earlier `--check`), so a sign-in changed in between
//! stops it. What the runtime owes in return: the operator's own consent
//! behind `--acknowledge-upload`, a real terminal for the interactive modes,
//! and ending this command's whole process group to stop it.

use std::io::Read;
use std::str::FromStr;

use clap::{Args, Subcommand};
use sha2::{Digest as _, Sha256};

use super::{ANTIGRAVITY, CLAUDE, Consent, Handoff, Request, is_session_id};
use crate::setup_bundle::sha256_hex;

/// The most a `--session` prompt on stdin may hold.
const MAX_PROMPT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Args)]
pub(super) struct WorkerCommand {
    #[command(subcommand)]
    provider: WorkerProvider,
}

#[derive(Debug, Subcommand)]
enum WorkerProvider {
    Claude(ClaudeWorker),
    Antigravity(AntigravityWorker),
}

#[derive(Debug, Args)]
struct ClaudeWorker {
    #[command(flatten)]
    mode: ClaudeMode,
    #[command(flatten)]
    terms: WorkerTerms,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
struct ClaudeMode {
    /// Print the signed-in account as JSON; start nothing.
    #[arg(long)]
    check: bool,
    /// Send the prompt on stdin to this session (`claude -p --cloud`).
    #[arg(long, value_name = "ID")]
    session: Option<String>,
    /// Start a cloud session for this brief, in this terminal
    /// (`claude --cloud`).
    #[arg(long, value_name = "BRIEF")]
    start: Option<String>,
    /// Open this cloud session here, in this terminal (`claude --teleport`).
    #[arg(long, value_name = "ID")]
    teleport: Option<String>,
}

#[derive(Debug, Args)]
struct AntigravityWorker {
    #[command(flatten)]
    mode: AntigravityMode,
    #[command(flatten)]
    terms: WorkerTerms,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
struct AntigravityMode {
    /// Print the signed-in account as JSON; start nothing.
    #[arg(long)]
    check: bool,
    /// Open this remote project, in this terminal.
    #[arg(long, value_name = "ID")]
    project: Option<String>,
    /// Resume this remote conversation, in this terminal.
    #[arg(long, value_name = "ID")]
    conversation: Option<String>,
}

#[derive(Debug, Args)]
struct WorkerTerms {
    #[command(flatten)]
    consent: Consent,
    /// The account this was agreed for, as `--check` printed it.
    #[arg(
        long,
        value_name = "HASH",
        required_unless_present = "check",
        conflicts_with = "check"
    )]
    account: Option<AccountHash>,
}

impl WorkerCommand {
    /// `stdin` is read for `--session` only.
    pub(super) fn into_request(self, stdin: &mut dyn Read) -> anyhow::Result<Request> {
        let (handoff, terms) = match self.provider {
            WorkerProvider::Claude(ClaudeWorker { mode, terms }) => {
                let handoff = match mode {
                    ClaudeMode { check: true, .. } => return Ok(Request::Check(&CLAUDE)),
                    ClaudeMode {
                        session: Some(session),
                        ..
                    } => {
                        require_session_id(&session)?;
                        Handoff::claude_send(session, read_prompt(stdin)?)?
                    }
                    ClaudeMode {
                        start: Some(brief), ..
                    } => Handoff::claude_start(brief)?,
                    ClaudeMode {
                        teleport: Some(session),
                        ..
                    } => {
                        require_session_id(&session)?;
                        Handoff::ClaudeTeleport { session }
                    }
                    _ => anyhow::bail!("Pass one of --check, --session, --start or --teleport."),
                };
                (handoff, terms)
            }
            WorkerProvider::Antigravity(AntigravityWorker { mode, terms }) => {
                let handoff = match mode {
                    AntigravityMode { check: true, .. } => {
                        return Ok(Request::Check(&ANTIGRAVITY));
                    }
                    AntigravityMode {
                        project: Some(project),
                        ..
                    } => Handoff::antigravity("--project", project)?,
                    AntigravityMode {
                        conversation: Some(conversation),
                        ..
                    } => Handoff::antigravity("--conversation", conversation)?,
                    _ => anyhow::bail!("Pass one of --check, --project or --conversation."),
                };
                (handoff, terms)
            }
        };
        let Some(account) = terms.account else {
            anyhow::bail!("--account is required.");
        };
        Ok(Request::Start {
            handoff,
            consent: terms.consent,
            account: Some(account),
        })
    }
}

/// An id only: the URL a person may paste is not a worker's to pass.
fn require_session_id(session: &str) -> anyhow::Result<()> {
    if is_session_id(session) {
        return Ok(());
    }
    anyhow::bail!("Not a Claude Code cloud session id (session_… or cse_…).")
}

fn read_prompt(stdin: &mut dyn Read) -> anyhow::Result<String> {
    let mut bytes = Vec::new();
    stdin
        .take(MAX_PROMPT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| anyhow::anyhow!("Could not read the prompt on stdin: {error}"))?;
    if bytes.len() > MAX_PROMPT_BYTES {
        anyhow::bail!("The prompt on stdin is over {MAX_PROMPT_BYTES} bytes.");
    }
    String::from_utf8(bytes)
        .map_err(|error| anyhow::anyhow!("The prompt on stdin is not UTF-8: {error}"))
}

/// Who a CLI is signed in as, as 64 lowercase hex digits: the same for the
/// same account, and without its address. Not a secret and not anonymous:
/// whoever knows an address (and organization) can compute it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AccountHash(String);

impl AccountHash {
    /// `parts` tell two accounts of `provider` apart. An address has no case.
    pub(super) fn of(provider: &str, parts: &[&str]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"zlo-hosted-account-v1");
        for part in std::iter::once(&provider).chain(parts) {
            hasher.update(b"\n");
            hasher.update(part.to_lowercase());
        }
        Self(sha256_hex(hasher.finalize()))
    }

    pub(super) fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for AccountHash {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> anyhow::Result<Self> {
        let hex = value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if value.len() != 64 || !hex {
            anyhow::bail!("not an account as `--check` prints it");
        }
        Ok(Self(value.to_string()))
    }
}
