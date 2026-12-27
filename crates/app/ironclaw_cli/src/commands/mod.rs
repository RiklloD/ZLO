use clap::Subcommand;

pub(crate) mod completion;
pub(crate) mod config;
pub(crate) mod devices;
pub(crate) mod doctor;
pub(crate) mod environment;
pub(crate) mod export;
pub(crate) mod extension;
pub(crate) mod hosted;
pub(crate) mod import;
pub(crate) mod ironhub;
pub(crate) mod mcp;
pub(crate) mod memory;
pub(crate) mod models;
pub(crate) mod onboard;
pub(crate) mod pair;
pub(crate) mod profile;
pub(crate) mod remote;
pub(crate) mod repl;
pub(crate) mod run;
pub(crate) mod serve;
pub(crate) mod serve_reload;
pub(crate) mod serve_remote;
pub(crate) mod serve_sso;
pub(crate) mod service;
pub(crate) mod skills;
pub(crate) mod sleep_inhibitor;
pub(crate) mod status;
pub(crate) mod traces;
pub(crate) mod transfer;
pub(crate) mod triage;
pub(crate) mod update;
pub(crate) mod user_directory;
pub(crate) mod webui_auth;

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Generate shell completion scripts.
    Completion(completion::CompletionCommand),
    /// Show where ZLO's settings are, and what is set.
    Config(config::ConfigCommand),
    /// List or revoke devices paired with the running backend.
    Devices(devices::DevicesCommand),
    /// Check this installation without changing anything.
    Doctor(doctor::DoctorCommand),
    /// Link your other machines so agents here can work there.
    Environment(environment::EnvironmentCommand),
    /// Write this computer's ZLO setup to one encrypted file for another computer.
    Export(export::ExportCommand),
    /// Search, install and remove local plugins.
    Extension(extension::ExtensionCommand),
    /// Hand work to a Claude Code or Antigravity cloud session on your own
    /// subscription.
    Hosted(hosted::CloudCommand),
    /// Restore a setup written by `zlo export` on this computer.
    Import(import::ImportCommand),
    /// Search and install signed registry packages from IronHub.
    #[command(name = "ironhub", visible_alias = "iron-hub", visible_alias = "hub")]
    IronHub(ironhub::IronHubCommand),
    /// Connect Claude Code, Codex or any stdio MCP client to the running
    /// backend (`zlo mcp`), and register it with `zlo mcp install`.
    Mcp(mcp::McpCommand),
    /// Maintain native memory (re-embed chunks for the configured embedding model).
    Memory(memory::MemoryCommand),
    /// List model providers and choose the default model.
    Models(models::ModelsCommand),
    /// Set up ZLO's folder for the first run.
    Onboard(onboard::OnboardCommand),
    /// Issue a one-time code to pair another device with this backend.
    Pair(pair::PairCommand),
    /// List the boot profiles this build supports.
    Profile(profile::ProfileCommand),
    /// Reach this backend from your other machines over your tailnet.
    Remote(remote::RemoteCommand),
    /// Talk to the agent in this terminal.
    Repl(repl::ReplCommand),
    /// Start the runtime once, or send one message with `--message`.
    Run(run::RunCommand),
    /// Start the backend the app and the browser talk to.
    Serve(serve::ServeCommand),
    /// Keep the backend running as a service of this computer (launchd on
    /// macOS, systemd on Linux): install, start, stop, status, uninstall.
    Service(service::ServiceCommand),
    /// List the skills agents have.
    Skills(skills::SkillsCommand),
    /// Show whether ZLO is ready, and with what.
    Status(status::StatusCommand),
    /// Manage trace contributions to TraceCommons.
    Traces(Box<traces::TracesCommand>),
    /// Move this computer's ZLO setup to another computer over SSH.
    Transfer(transfer::TransferCommand),
    /// Investigate a ZLO problem on this machine with Claude Code, Codex, or
    /// Antigravity, and help file a good issue.
    Triage(triage::TriageCommand),
    /// Update this installation from its source checkout (`[update]`).
    /// `zlo upgrade` is the same command.
    #[command(visible_alias = "upgrade")]
    Update(update::UpdateCommand),
}

impl Command {
    pub(crate) fn execute(self) -> anyhow::Result<()> {
        match self {
            Self::Completion(command) => command.execute(),
            Self::Config(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::Devices(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::Doctor(command) => {
                // `doctor --bundle` is read-only: it must not move a legacy
                // home to `~/.zlo` before collecting from it.
                let context = if command.writes_bundle() {
                    crate::context::RebornCliContext::resolve_from_env_without_migrating()?
                } else {
                    crate::context::RebornCliContext::resolve_from_env()?
                };
                command.execute(context)
            }
            Self::Environment(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::Export(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::Extension(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            // Runs the vendors' own CLIs only: needs no ZLO home.
            Self::Hosted(command) => command.execute(),
            Self::Import(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::IronHub(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            // Resolves the home lazily: `install`/`uninstall` and a remote
            // `--url --token` bridge need no ZLO home.
            Self::Mcp(command) => command.execute(),
            Self::Memory(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::Models(command) => command.execute(),
            Self::Onboard(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::Pair(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::Profile(command) => command.execute(),
            Self::Remote(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::Repl(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::Run(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::Serve(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::Service(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::Skills(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::Status(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::Traces(command) => {
                // Resolving the context binds Trace Commons' local state to
                // the ZLO home, so these commands read and write the same
                // folder `serve` does.
                let _context = crate::context::RebornCliContext::resolve_from_env()?;
                command.execute()
            }
            Self::Transfer(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
            Self::Triage(command) => {
                // Its own lenient resolution: no legacy-home move, no config
                // file, and a broken `ZLO_PROFILE` is reported in the session
                // instead of stopping it, so triage starts on a broken install.
                command.execute_from_env()
            }
            Self::Update(command) => {
                command.execute(crate::context::RebornCliContext::resolve_from_env()?)
            }
        }
    }
}
