//! `zlo hosted`: hand work to a cloud session of Claude Code or Antigravity,
//! on the operator's own subscription.
//!
//! - `claude start <prompt>` runs `claude --cloud <prompt>` in this terminal.
//! - `claude send <session> <message>` runs `claude -p --cloud <session>
//!   --output-format json` with the message on stdin.
//! - `antigravity --project|--conversation <id>` runs `agy --remote-agent …`
//!   in this terminal.
//! - `worker …` (`worker.rs`, hidden) is the same for ZLO's own runtimes.
//!
//! ZLO starts the vendor's own CLI and nothing else: no API call, no fallback
//! to one, no answers typed into an interactive session, no permission flag
//! added. Before anything starts it needs `--acknowledge-upload` and a
//! subscription sign-in as reported by the CLI itself, and the CLI gets an
//! allowlisted environment, so API keys and third-party providers do not
//! reach it. Every check refuses when it cannot tell.
//!
//! ZLO sees the CLI's exit code, never the hosted run's result, and says so.

use std::ffi::{OsStr, OsString};
use std::io::{IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use clap::{Args, Subcommand};
use serde_json::Value;

mod worker;

use worker::{AccountHash, WorkerCommand};

use crate::commands::triage::{
    FoundAgent, child_path, executable_extensions, home_agent_dirs, locate_agent,
};

/// How long the CLI's local sign-in check may take.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(30);

/// Set in the shells coding agents start. A handoff is the operator's own
/// act, and Claude Code itself refuses to let one session drive a cloud
/// session; clearing the environment must not hide that from it.
const AGENT_MARKERS: [&str; 3] = [
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "ANTIGRAVITY_CONVERSATION_ID",
];

/// All the CLI inherits, with `LC_*` and `XDG_*`: the terminal, the desktop
/// session (keyring, browser), the network, and which profile of the CLI to
/// use. Nothing here chooses a provider, an endpoint or a key.
const KEPT_ENV: &[&str] = &[
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "TZ",
    "TMPDIR",
    "TERM",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "COLORTERM",
    "NO_COLOR",
    "TMUX",
    "EDITOR",
    "VISUAL",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "DBUS_SESSION_BUS_ADDRESS",
    "BROWSER",
    "SSH_AUTH_SOCK",
    "SSH_CONNECTION",
    "SSH_TTY",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "CLAUDE_CONFIG_DIR",
    "GEMINI_HOME",
    // Windows.
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "COMSPEC",
    "PATHEXT",
    "TEMP",
    "TMP",
];

#[derive(Debug, Args)]
pub(crate) struct CloudCommand {
    #[command(subcommand)]
    provider: CloudProvider,
}

#[derive(Debug, Subcommand)]
enum CloudProvider {
    /// Claude Code cloud sessions (`claude --cloud`), on a Claude plan.
    Claude(ClaudeCommand),
    /// Open an Antigravity remote agent in this terminal
    /// (`agy --remote-agent`), on a Google account sign-in.
    Antigravity(AntigravityCommand),
    /// For ZLO's own runtimes: machine-readable, and tied to one account.
    #[command(hide = true)]
    Worker(WorkerCommand),
}

#[derive(Debug, Args)]
struct ClaudeCommand {
    #[command(subcommand)]
    action: ClaudeAction,
}

#[derive(Debug, Subcommand)]
enum ClaudeAction {
    /// Start a new cloud session from this folder, in this terminal.
    Start {
        /// The task for the new session.
        prompt: String,
        #[command(flatten)]
        consent: Consent,
    },
    /// Send one message to an existing cloud session; prints Claude Code's
    /// JSON answer.
    Send {
        /// Session id (`session_…` or `cse_…`) or its claude.ai/code URL.
        session: String,
        /// The message to send.
        message: String,
        #[command(flatten)]
        consent: Consent,
    },
}

#[derive(Debug, Args)]
struct AntigravityCommand {
    #[command(flatten)]
    target: AntigravityTarget,
    #[command(flatten)]
    consent: Consent,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
struct AntigravityTarget {
    /// Remote project to open, by id or name.
    #[arg(long)]
    project: Option<String>,
    /// Remote conversation to resume, by id.
    #[arg(long)]
    conversation: Option<String>,
}

#[derive(Debug, Args)]
struct Consent {
    /// Confirm that this folder's code and your message may be uploaded to
    /// the provider. Without it, nothing starts.
    #[arg(long)]
    acknowledge_upload: bool,
}

/// A parsed command line, with valid values.
enum Request {
    /// Report the signed-in account; start nothing.
    Check(&'static Cli),
    Start {
        handoff: Handoff,
        consent: Consent,
        /// The only account it may run on. `None` is whoever is signed in.
        account: Option<AccountHash>,
    },
}

impl CloudCommand {
    pub(crate) fn execute(self) -> anyhow::Result<()> {
        let host = Host::current()?;
        let code = match self.into_request(&mut std::io::stdin().lock())? {
            Request::Check(cli) => {
                let account = cli.check(&host)?;
                println!(
                    "{}",
                    serde_json::json!({
                        "account": account.as_str(), "remote_plans": cli.remote_plans,
                    })
                );
                return Ok(());
            }
            Request::Start {
                handoff,
                consent,
                account,
            } => handoff.run(consent.acknowledge_upload, account.as_ref(), &host)?,
        };
        if code == 0 {
            return Ok(());
        }
        // The CLI's own exit code, as `zlo hosted`'s.
        std::process::exit(code);
    }

    fn into_request(self, stdin: &mut dyn std::io::Read) -> anyhow::Result<Request> {
        let (handoff, consent) = match self.provider {
            CloudProvider::Claude(ClaudeCommand { action }) => match action {
                ClaudeAction::Start { prompt, consent } => {
                    (Handoff::claude_start(prompt)?, consent)
                }
                ClaudeAction::Send {
                    session,
                    message,
                    consent,
                } => (Handoff::claude_send(session, message)?, consent),
            },
            CloudProvider::Antigravity(AntigravityCommand { target, consent }) => {
                let (flag, value) = match (target.project, target.conversation) {
                    (Some(project), None) => ("--project", project),
                    (None, Some(conversation)) => ("--conversation", conversation),
                    _ => anyhow::bail!("Pass one of --project or --conversation."),
                };
                (Handoff::antigravity(flag, value)?, consent)
            }
            CloudProvider::Worker(command) => return command.into_request(stdin),
        };
        Ok(Request::Start {
            handoff,
            consent,
            account: None,
        })
    }
}

/// One checked handoff: what to run, with valid values.
#[derive(Debug, PartialEq, Eq)]
enum Handoff {
    ClaudeStart { prompt: String },
    ClaudeSend { session: String, message: String },
    ClaudeTeleport { session: String },
    Antigravity { flag: &'static str, value: String },
}

/// The one shape of value that could turn into another option of the CLI.
fn plain_value(what: &str, value: &str) -> anyhow::Result<()> {
    if value.trim().is_empty() {
        anyhow::bail!("The {what} is empty.");
    }
    if value.starts_with('-') {
        anyhow::bail!("The {what} cannot start with `-`: it would be read as an option.");
    }
    Ok(())
}

/// A session id or its claude.ai/code URL.
fn is_claude_session(value: &str) -> bool {
    is_session_id(
        value
            .strip_prefix("https://claude.ai/code/")
            .unwrap_or(value),
    )
}

fn is_session_id(id: &str) -> bool {
    id.strip_prefix("session_")
        .or_else(|| id.strip_prefix("cse_"))
        .is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
}

impl Handoff {
    fn claude_start(prompt: String) -> anyhow::Result<Self> {
        plain_value("task", &prompt)?;
        // `claude --cloud <id or URL>` opens that session instead.
        let task = prompt.trim();
        if is_claude_session(task)
            || (task.starts_with("https://claude.ai/code") && !task.contains(char::is_whitespace))
        {
            anyhow::bail!(
                "That is a cloud session, not a task. To send it a message, use \
                 `zlo hosted claude send <session> <message>`."
            );
        }
        Ok(Self::ClaudeStart { prompt })
    }

    fn claude_send(session: String, message: String) -> anyhow::Result<Self> {
        if !is_claude_session(&session) {
            anyhow::bail!(
                "`{}` is not a Claude Code cloud session: pass its id (session_… or cse_…) or \
                 its https://claude.ai/code/ URL.",
                session.escape_debug()
            );
        }
        if message.trim().is_empty() {
            anyhow::bail!("The message is empty.");
        }
        Ok(Self::ClaudeSend { session, message })
    }

    fn antigravity(flag: &'static str, value: String) -> anyhow::Result<Self> {
        plain_value(&format!("{flag} value"), &value)?;
        Ok(Self::Antigravity { flag, value })
    }

    fn cli(&self) -> &'static Cli {
        match self {
            Self::ClaudeStart { .. } | Self::ClaudeSend { .. } | Self::ClaudeTeleport { .. } => {
                &CLAUDE
            }
            Self::Antigravity { .. } => &ANTIGRAVITY,
        }
    }

    fn argv(&self) -> Vec<&str> {
        match self {
            Self::ClaudeStart { prompt } => vec!["--cloud", prompt],
            Self::ClaudeSend { session, .. } => {
                vec!["-p", "--cloud", session, "--output-format", "json"]
            }
            Self::ClaudeTeleport { session } => vec!["--teleport", session],
            Self::Antigravity { flag, value } => vec!["--remote-agent", flag, value],
        }
    }

    /// The message of a one-shot send, which goes on stdin: not shown in the
    /// process list, never read as an option. `None` runs in this terminal.
    fn piped_message(&self) -> Option<&str> {
        match self {
            Self::ClaudeSend { message, .. } => Some(message),
            Self::ClaudeStart { .. } | Self::ClaudeTeleport { .. } | Self::Antigravity { .. } => {
                None
            }
        }
    }

    /// Checks everything, then starts the CLI. Returns its exit code.
    /// `account` is the only one it may run on, when there is one.
    fn run(
        &self,
        acknowledged: bool,
        account: Option<&AccountHash>,
        host: &Host,
    ) -> anyhow::Result<i32> {
        let cli = self.cli();
        host.refuse_agents()?;
        if !acknowledged {
            anyhow::bail!(
                "Nothing was started. This hands work to {vendor}'s cloud:\n\
                 - {label} may upload the code in {cwd} and what you wrote to {vendor}, where the \
                 agent works on it.\n\
                 - It uses your plan's limits. {paid_extra}\n\
                 To go ahead, run it again with --acknowledge-upload.",
                vendor = cli.vendor,
                label = cli.label,
                cwd = host.cwd.display(),
                paid_extra = cli.paid_extra,
            );
        }
        if self.piped_message().is_none() && !host.on_terminal {
            anyhow::bail!(
                "This {} session is interactive and needs a terminal: ZLO does not answer its \
                 questions for you.",
                cli.label
            );
        }
        let (found, sign_in) = cli.signed_in(host)?;
        if account.is_some() && sign_in.account.as_ref() != account {
            anyhow::bail!(
                "{} is not signed in with the account this was agreed for. Nothing was started.",
                cli.label
            );
        }

        eprintln!(
            "{} is signed in with {}. Starting it.",
            cli.label, sign_in.plan
        );
        let mut child = host.command(&found);
        child.args(self.argv());
        if account.is_some() && matches!(self, Self::ClaudeStart { .. }) {
            // The person agreed to this upload in ZLO, for this repository
            // and account. Claude Code's own switch says so; without it, it
            // asks in a terminal nobody sits at.
            child.env("CLAUDE_CODE_ASK_BEFORE_CLOUD_UPLOAD", "0");
        }
        let status = match self.piped_message() {
            Some(message) => run_with_stdin(child, message),
            None => child.status(),
        }
        .map_err(|error| anyhow::anyhow!("Could not run `{}`: {error}", cli.command))?;
        let code = status
            .code()
            .unwrap_or(if status.success() { 0 } else { 1 });
        eprintln!(
            "\n{} exited with code {code}. That is this command's exit, not the hosted result: \
             ZLO does not know whether the hosted work finished. Check it {}.",
            cli.label, cli.where_to_look
        );
        Ok(code)
    }
}

/// What differs between the two vendors' CLIs.
struct Cli {
    command: &'static str,
    label: &'static str,
    vendor: &'static str,
    /// Plan labels the interactive remote workspace must display when
    /// sign-in status alone cannot confirm the plan.
    remote_plans: &'static [&'static str],
    /// What the vendor may bill beyond the plan, which ZLO cannot rule out.
    paid_extra: &'static str,
    where_to_look: &'static str,
    sign_in_args: &'static [&'static str],
    /// The sign-in check never replaces the CLI under the operator.
    no_update: (&'static str, &'static str),
    check_settings: fn(&Host) -> anyhow::Result<()>,
    /// Who is signed in, or why this sign-in will not do.
    read_sign_in: fn(&Output) -> anyhow::Result<SignIn>,
}

/// A sign-in that will do.
#[derive(Debug)]
struct SignIn {
    /// What it is, in words.
    plan: String,
    /// `None` when the CLI did not say enough to tell two accounts apart.
    account: Option<AccountHash>,
}

impl Cli {
    /// Finds the CLI and checks its settings and sign-in. Starts no session.
    fn signed_in(&self, host: &Host) -> anyhow::Result<(FoundAgent, SignIn)> {
        let found = host.locate(self)?;
        (self.check_settings)(host)?;
        let mut check = host.command(&found);
        check
            .args(self.sign_in_args)
            .env(self.no_update.0, self.no_update.1);
        let sign_in = (self.read_sign_in)(&run_sign_in_check(check, self)?)?;
        Ok((found, sign_in))
    }

    /// The account a launch from here would run on.
    fn check(&self, host: &Host) -> anyhow::Result<AccountHash> {
        host.refuse_agents()?;
        self.signed_in(host)?.1.account.ok_or_else(|| {
            anyhow::anyhow!(
                "{} did not say which account is signed in, so a launch cannot be tied to it.",
                self.label
            )
        })
    }
}

static CLAUDE: Cli = Cli {
    command: "claude",
    label: "Claude Code",
    vendor: "Anthropic",
    remote_plans: &[],
    paid_extra: "If extra usage is on for your account, Anthropic may bill you past them; ZLO \
                 cannot see or change that, so turn it off in your Claude account first if you \
                 do not want it.",
    where_to_look: "at https://claude.ai/code",
    sign_in_args: &["auth", "status", "--json"],
    no_update: ("DISABLE_AUTOUPDATER", "1"),
    check_settings: check_claude_settings,
    read_sign_in: claude_plan,
};

static ANTIGRAVITY: Cli = Cli {
    command: "agy",
    label: "Antigravity",
    vendor: "Google",
    remote_plans: &["Google AI Pro", "Google AI Ultra"],
    paid_extra: "If AI credits are on for your account, Google may spend them past the limits; \
                 ZLO refuses when Antigravity's settings file says so but cannot see your \
                 account, so turn them off there first if you do not want that.",
    where_to_look: "in Antigravity",
    sign_in_args: &["login", "--status"],
    no_update: ("AGY_CLI_DISABLE_AUTO_UPDATE", "true"),
    check_settings: check_antigravity_settings,
    read_sign_in: antigravity_sign_in,
};

/// The process this runs in, as a value so tests need not change it.
struct Host {
    env: Vec<(OsString, OsString)>,
    cwd: PathBuf,
    on_terminal: bool,
}

impl Host {
    fn current() -> anyhow::Result<Self> {
        Ok(Self {
            env: std::env::vars_os().collect(),
            cwd: std::env::current_dir()?,
            on_terminal: std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        })
    }

    fn refuse_agents(&self) -> anyhow::Result<()> {
        if let Some(marker) = AGENT_MARKERS.iter().find(|name| self.var(name).is_some()) {
            anyhow::bail!(
                "`zlo hosted` is for you to run, not for a coding agent ({marker} is set here). \
                 Run it from a terminal you opened yourself."
            );
        }
        Ok(())
    }

    /// A set, non-empty variable.
    fn var(&self, name: &str) -> Option<&OsStr> {
        self.env
            .iter()
            .find(|(key, value)| key == name && !value.is_empty())
            .map(|(_, value)| value.as_os_str())
    }

    fn user_home(&self) -> anyhow::Result<PathBuf> {
        self.var("HOME")
            .or_else(|| self.var("USERPROFILE"))
            .map(|home| self.cwd.join(home))
            .ok_or_else(|| anyhow::anyhow!("HOME is not set, so the sign-in cannot be checked."))
    }

    /// The CLI's own folder: `$env`, else `~/<default>`.
    fn state_dir(&self, env: &str, default: &str) -> anyhow::Result<PathBuf> {
        match self.var(env) {
            Some(dir) => Ok(self.cwd.join(dir)),
            None => Ok(self.user_home()?.join(default)),
        }
    }

    fn path(&self) -> &OsStr {
        self.var("PATH").unwrap_or_default()
    }

    fn locate(&self, cli: &Cli) -> anyhow::Result<FoundAgent> {
        locate_agent(
            cli.command,
            self.path(),
            &self.cwd,
            &executable_extensions(self.var("PATHEXT")),
            &home_agent_dirs(&self.user_home()?),
        )
        .ok_or_else(|| {
            anyhow::anyhow!(
                "`{}` ({}) is not installed or was not found on PATH.",
                cli.command,
                cli.label
            )
        })
    }

    /// `found` in this folder, with only the allowlisted environment.
    fn command(&self, found: &FoundAgent) -> Command {
        let mut command = Command::new(&found.path);
        command.current_dir(&self.cwd).env_clear().envs(
            self.env
                .iter()
                .filter(|(name, _)| is_kept_env(name))
                .map(|(name, value)| (name, value)),
        );
        if let Some(path) = child_path(found, self.path()) {
            command.env("PATH", path);
        }
        command
    }
}

/// Any case: Windows' names have none, and the proxies are also lowercase.
fn is_kept_env(name: &OsStr) -> bool {
    name.to_str().is_some_and(|name| {
        name.starts_with("LC_")
            || name.starts_with("XDG_")
            || KEPT_ENV.iter().any(|kept| kept.eq_ignore_ascii_case(name))
    })
}

/// The CLI's own sign-in report. It reads local state and starts no session.
fn run_sign_in_check(command: Command, cli: &Cli) -> anyhow::Result<Output> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let mut command = tokio::process::Command::from(command);
        command.stdin(Stdio::null()).kill_on_drop(true);
        match tokio::time::timeout(SIGN_IN_TIMEOUT, command.output()).await {
            Ok(output) => output.map_err(|error| {
                anyhow::anyhow!(
                    "Could not run `{}` to check its sign-in: {error}",
                    cli.command
                )
            }),
            Err(_) => anyhow::bail!(
                "`{} {}` did not answer within {} seconds, so nothing was started.",
                cli.command,
                cli.sign_in_args.join(" "),
                SIGN_IN_TIMEOUT.as_secs()
            ),
        }
    })
}

fn run_with_stdin(mut command: Command, text: &str) -> std::io::Result<std::process::ExitStatus> {
    let mut child = command.stdin(Stdio::piped()).spawn()?;
    let written = match child.stdin.take() {
        Some(mut stdin) => stdin.write_all(text.as_bytes()),
        None => Ok(()),
    };
    let status = child.wait()?;
    match written {
        // It stopped reading early; if that was a failure, its exit code says so.
        Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => Err(error),
        _ => Ok(status),
    }
}

/// `claude auth status --json`: only a personal or team plan's claude.ai
/// login passes. Enterprise is refused because it can be billed by usage.
fn claude_plan(output: &Output) -> anyhow::Result<SignIn> {
    let status: Value = serde_json::from_slice(&output.stdout).map_err(|error| {
        anyhow::anyhow!(
            "Claude Code's sign-in status was unreadable ({error}); nothing was started."
        )
    })?;
    let text = |key: &str| status[key].as_str().unwrap_or_default();
    let subscription = output.status.success()
        && status["loggedIn"] == true
        && text("authMethod") == "claude.ai"
        && text("apiProvider") == "firstParty"
        && status["apiKeySource"].is_null();
    match text("subscriptionType") {
        plan @ ("pro" | "max" | "team") if subscription => {
            // Both: one address can be in several organizations, each with
            // its own plan.
            let (email, org) = (text("email"), text("orgId"));
            Ok(SignIn {
                plan: format!("a Claude {plan} plan"),
                account: (!email.is_empty() && !org.is_empty())
                    .then(|| AccountHash::of("claude", &[email, org])),
            })
        }
        plan => anyhow::bail!(
            "Claude Code is not signed in with a Claude Pro, Max or Team plan (sign-in: {}, \
             provider: {}, plan: {}). Hosted sessions never run on an API key or another \
             provider here. Sign in with `claude auth login`.",
            shown(text("authMethod")),
            shown(text("apiProvider")),
            shown(plan)
        ),
    }
}

fn shown(value: &str) -> String {
    if value.is_empty() {
        "none".to_string()
    } else {
        value.escape_debug().to_string()
    }
}

/// `agy login --status`. Its other answers name a Gemini API key or an
/// enterprise gateway. The line holds the account's address: never repeated.
fn antigravity_sign_in(output: &Output) -> anyhow::Result<SignIn> {
    let text = String::from_utf8_lossy(&output.stdout);
    let google = text.lines().find_map(|line| {
        line.trim()
            .strip_prefix("Signed in as ")?
            .strip_suffix(" (Google OAuth).")
    });
    if let Some(who) = google.filter(|_| output.status.success()) {
        return Ok(SignIn {
            plan: "a Google account".to_string(),
            // Anything but an address could be the same words for everyone.
            account: who
                .contains('@')
                .then(|| AccountHash::of("antigravity", &[who])),
        });
    }
    anyhow::bail!(
        "Antigravity is not signed in with a Google account. Hosted agents never run on an API \
         key or a gateway here. Sign in with `agy login`."
    )
}

/// A JSON settings file. `None` when there is none; an unreadable one is an
/// error, as it may hold what is looked for.
fn read_settings(path: &Path) -> anyhow::Result<Option<Value>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(error) => anyhow::bail!("Could not check {}: {error}", path.display()),
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|error| anyhow::anyhow!("Could not check {}: {error}", path.display()))
}

/// Claude Code applies the `env` of its settings files on top of the
/// environment it is given, and `auth status` does not report a changed base
/// URL. So those files are read here: the user's, the machine's, and any
/// `.claude` from this folder up.
fn check_claude_settings(host: &Host) -> anyhow::Result<()> {
    let mut files = vec![
        host.state_dir("CLAUDE_CONFIG_DIR", ".claude")?
            .join("settings.json"),
        PathBuf::from(if cfg!(target_os = "macos") {
            "/Library/Application Support/ClaudeCode/managed-settings.json"
        } else {
            "/etc/claude-code/managed-settings.json"
        }),
    ];
    for dir in host.cwd.ancestors() {
        files.push(dir.join(".claude").join("settings.json"));
        files.push(dir.join(".claude").join("settings.local.json"));
    }
    for file in files {
        let Some(settings) = read_settings(&file)? else {
            continue;
        };
        let override_name = if settings["apiKeyHelper"].is_null() {
            settings["env"]
                .as_object()
                .and_then(|env| env.keys().find(|name| overrides_claude_provider(name)))
                .map(String::as_str)
        } else {
            Some("apiKeyHelper")
        };
        if let Some(name) = override_name {
            anyhow::bail!(
                "{} sets `{name}`, which can move Claude Code off your plan. Nothing was \
                 started; remove it for hosted sessions.",
                file.display()
            );
        }
    }
    Ok(())
}

/// Chooses a provider, endpoint or credential. Model names do not.
fn overrides_claude_provider(name: &str) -> bool {
    const PREFIXES: [&str; 10] = [
        "CLAUDE_CODE_OAUTH_",
        "CLAUDE_CODE_API_",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
        "CLAUDE_CODE_USE_GATEWAY",
        "CLAUDE_CODE_USE_MANTLE",
        "CLAUDE_CODE_USE_ANTHROPIC_",
        "CLAUDE_CODE_HOST_",
        "AWS_BEARER_TOKEN_",
    ];
    (name.starts_with("ANTHROPIC_") && !name.contains("MODEL"))
        || PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// `modelProvider` switches agy to an API key; `useG1Credits` lets it spend
/// paid AI credits once the plan's limits are used up.
fn check_antigravity_settings(host: &Host) -> anyhow::Result<()> {
    let file = host
        .state_dir("GEMINI_HOME", ".gemini")?
        .join("antigravity-cli")
        .join("settings.json");
    let Some(settings) = read_settings(&file)? else {
        return Ok(());
    };
    for name in ["modelProvider", "useG1Credits"] {
        let off = match &settings[name] {
            Value::Null | Value::Bool(false) => true,
            Value::String(value) => value.is_empty(),
            _ => false,
        };
        if !off {
            anyhow::bail!(
                "{} sets `{name}`, which can bill you outside your plan. Nothing was started; \
                 remove it for hosted agents.",
                file.display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
