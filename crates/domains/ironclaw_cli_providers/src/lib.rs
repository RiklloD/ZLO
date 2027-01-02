//! Coding-agent CLIs as `ironclaw_orchestrator` turn runtimes.
//!
//! The Claude CLI (`claude-cli` on the default account, plus `claude-cli-2`
//! on `~/.claude-account2` when a different account is signed in there), the Antigravity ACP agent
//! (`antigravity`), Meta's Muse Code (`muse-code`) and OpenAI's Codex CLI
//! (`codex`), and the agents that speak ACP (OpenCode, Cursor, Copilot and
//! others, [`acp::agents`]). Unix hosts can also enable Claude, Antigravity
//! and Codex cloud sessions. Every tool call any local one
//! of them asks to make waits for an IronClaw approval in
//! [`bridge::CliBridge`]; without a bridge, it is denied.
#![deny(clippy::let_underscore_must_use)]

pub mod acp;
pub mod approval_reason;
mod attachments;
mod binaries;
pub mod bridge;
pub mod bridge_tools;
pub mod claude;
pub mod cli_updates;
#[cfg(unix)]
mod cloud_setup;
mod context_meter;
mod desktop_cli;

pub mod antigravity;
pub mod codex;
#[cfg(unix)]
pub mod codex_cloud;
mod decision_ledger;
mod hook_approval;
#[cfg(unix)]
mod hosted;
pub mod interaction;
mod journal;
mod last_effort;
pub mod muse;
mod open_code;
pub mod outside_agent;
pub mod permissions;
mod rpc;
mod script_approval;
pub mod session_import;
pub mod skill_listing;
mod slot;
mod steer_door;
pub mod task_completion;
pub mod user_rules;
mod workspace;

use std::path::PathBuf;
use std::sync::{Arc, Weak};

use ironclaw_host_api::ids::ThreadId;
use ironclaw_host_api::reply_visuals::REPLY_VISUALS_PROMPT;
use ironclaw_host_api::tool_failures::TOOL_FAILURE_PROMPT;
use ironclaw_orchestrator::engine::{DiscoveryReport, Engine};
use ironclaw_orchestrator::model::ThreadRecord;
use ironclaw_orchestrator::runtime::{TurnEventSink, TurnInput, TurnProfile};
use ironclaw_orchestrator::tools::DELEGATION_PROMPT;

use crate::context_meter::Notes;

/// How a thread's goal reaches a CLI agent: added to the system prompt, or
/// put ahead of the prompt where the protocol has no system prompt.
pub(crate) fn goal_note(goal: &str) -> String {
    format!("The user set this goal for the thread; keep working toward it: {goal}")
}

/// The CLI agents' own subagent and agent-team tools. They are switched
/// off (launch flags, and denied by the approval hook as a backstop): every
/// subagent is an orchestrator thread (`t3_delegate`) the person can see.
/// `Task` is the Claude CLI's older name for `Agent`; `SendMessage` and
/// `ListAgents` drive the CLI's own agents and teams; `TaskStop` stops its
/// background tasks, which ZLO's own Stop covers.
pub const BUILTIN_SUBAGENT_TOOLS: [&str; 6] = [
    "Agent",
    "Task",
    "Workflow",
    "SendMessage",
    "ListAgents",
    "TaskStop",
];

/// Whether `tool` is one of [`BUILTIN_SUBAGENT_TOOLS`].
pub fn is_builtin_subagent_tool(tool: &str) -> bool {
    BUILTIN_SUBAGENT_TOOLS.contains(&tool)
}

/// The Claude CLI's flag for ZLO's system note: beside its own system
/// prompt, or instead of it for an agent with only ZLO's tools, which is no
/// coding agent.
pub(crate) fn system_note_flag(closed: bool) -> &'static str {
    if closed {
        "--system-prompt"
    } else {
        "--append-system-prompt"
    }
}

/// The host-authored note of `thread`'s turn: the state of things for an
/// agent with only ZLO's tools, else [`turn_guidance`].
pub(crate) fn thread_guidance(thread: &ThreadRecord, input: &TurnInput) -> Option<String> {
    if thread.host_tools_only() {
        return input.briefing.clone();
    }
    turn_guidance(input)
}

/// What a CLI agent with a system prompt flag gets there: the profile's
/// SOUL.md, the delegation and visuals notes, then the thread goal.
pub(crate) fn system_note(
    profile: Option<&TurnProfile>,
    goal: Option<&str>,
    memory: Option<&str>,
) -> Notes {
    Notes::default()
        .system_prompt(soul(profile))
        .then(common_notes())
        .then(turn_notes(goal, memory))
}

/// [`system_note`] for an agent with only the tools ZLO offers it
/// (`ThreadRecord::host_tools_only`): who it is and the state of things for
/// this turn (`TurnInput::briefing`), and nothing about tools, memories or
/// computers it cannot use.
pub(crate) fn closed_note(profile: Option<&TurnProfile>, briefing: Option<&str>) -> Notes {
    Notes::default()
        .system_prompt(soul(profile))
        .instructions(briefing.map(str::to_string))
}

/// [`closed_note`]'s standing half for an agent without a system prompt
/// flag, sent once a session: who it is, and where its tools are
/// (`server`, ZLO's MCP server as the agent knows it).
pub(crate) fn closed_session(profile: Option<&TurnProfile>, server: &str) -> Notes {
    Notes::default()
        .system_prompt(soul(profile))
        .instructions(Some(format!(
            "Your only tools are those of the `{server}` MCP server. Their names may start with \
             that server's name. You have no shell, files or web of your own."
        )))
}

/// A turn's own notes: [`input_notes`], or for an agent with only ZLO's
/// tools the state of things and nothing else.
pub(crate) fn thread_notes(thread: &ThreadRecord, input: &TurnInput) -> Notes {
    if thread.host_tools_only() {
        return Notes::default().instructions(input.briefing.clone());
    }
    input_notes(input)
}

/// The profile's SOUL.md, when it has one.
fn soul(profile: Option<&TurnProfile>) -> Option<String> {
    profile
        .map(|p| p.soul.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// When and how to ask the person something (`ask_user` on ZLO's route).
const ASKING_PROMPT: &str = include_str!("../prompts/asking.md");

/// What every session gets: subagents go through the orchestrator only,
/// how the person is asked, how to put a chart, table or stat tiles in a reply (ZLO draws them), and
/// what to do when a tool fails (the same text a native turn gets).
fn common_notes() -> Notes {
    Notes::default()
        .instructions(Some(DELEGATION_PROMPT.trim().to_string()))
        .instructions(Some(ASKING_PROMPT.trim().to_string()))
        .instructions(Some(REPLY_VISUALS_PROMPT.trim().to_string()))
        .instructions(Some(TOOL_FAILURE_PROMPT.trim().to_string()))
}

/// The thread goal's note, when the thread has an active goal.
pub(crate) fn goal_notes(goal: Option<&str>) -> Notes {
    Notes::default().instructions(goal.map(goal_note))
}

/// [`turn_notes`] for a turn's input: the goal and the memory's guidance.
pub(crate) fn input_notes(input: &TurnInput) -> Notes {
    turn_notes(input.goal.as_deref(), turn_guidance(input).as_deref())
}

/// The host-authored notes beside a turn's goal: the memory's guidance,
/// then the linked computers (`TurnInput::linked_machines`, read per turn
/// so a link made or dropped mid-session shows on the next turn), and what
/// the person said holds here.
pub(crate) fn turn_guidance(input: &TurnInput) -> Option<String> {
    join_notes([
        memory_guidance(input).map(str::to_string),
        input.linked_machines.clone(),
        input.holds.clone(),
    ])
}

/// The host-authored half of a turn's memory (a note beside the goal).
pub(crate) fn memory_guidance(input: &TurnInput) -> Option<&str> {
    input.memory.as_ref().map(|memory| memory.guidance.as_str())
}

/// What an agent without a system prompt gets ahead of its prompt: the
/// session notes (first turn), this turn's notes, then the recalled memory.
pub(crate) fn prompt_context(
    session: Option<&Notes>,
    turn: &Notes,
    input: &ironclaw_orchestrator::runtime::TurnInput,
) -> Option<String> {
    join_notes([
        session
            .cloned()
            .unwrap_or_default()
            .then(turn.clone())
            .text(),
        recalled_block(input),
    ])
}

/// Opens the block of recalled memories a prompt carries; transcripts drop
/// it, so the person's message reads as they typed it.
pub(crate) const RECALLED_MEMORY_OPEN: &str = "<zlo-recalled-memory>";
const RECALLED_MEMORY_CLOSE: &str = "</zlo-recalled-memory>";

/// The recalled half of a turn's memory, fenced, for the user channel only
/// (it is retrieved data: never a system prompt).
pub(crate) fn recalled_block(input: &ironclaw_orchestrator::runtime::TurnInput) -> Option<String> {
    let recalled = input.memory.as_ref()?.recalled.as_deref()?.trim();
    (!recalled.is_empty())
        .then(|| format!("{RECALLED_MEMORY_OPEN}\n{recalled}\n{RECALLED_MEMORY_CLOSE}"))
}

/// What every turn carries beside its prompt: the goal, then the long-term
/// memory's guidance (`TurnInput::memory`; the recalled text itself rides
/// the prompt, [`recalled_block`]).
pub(crate) fn turn_notes(goal: Option<&str>, memory: Option<&str>) -> Notes {
    goal_notes(goal).instructions(
        memory
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string),
    )
}

/// The profile context for agents without a system prompt or a skill
/// system, sent ahead of a session's first prompt: SOUL.md plus the index
/// of the profile's skills (as the turn's listing rendered it).
pub(crate) fn session_preamble(profile: &TurnProfile) -> Notes {
    let skills = profile
        .skills
        .as_ref()
        .filter(|s| !s.index.trim().is_empty())
        .map(|s| {
            format!(
                "Skills available on this profile. Before a task one of them covers, read its SKILL.md and follow it:\n{}",
                s.index.trim()
            )
        });
    Notes::default()
        .system_prompt(soul(Some(profile)))
        .then(common_notes())
        .instructions(skills)
}

/// [`session_preamble`] for a turn with or without a profile: without
/// one, still the delegation and visuals notes every session needs.
pub(crate) fn session_context(profile: Option<&TurnProfile>) -> Notes {
    match profile {
        Some(profile) => session_preamble(profile),
        None => common_notes(),
    }
}

pub(crate) fn join_notes(parts: impl IntoIterator<Item = Option<String>>) -> Option<String> {
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// The prompt as sent on the wire, with its context ahead of it.
pub(crate) fn with_context(text: &str, context: Option<&str>) -> String {
    match context {
        Some(context) => format!("{context}\n\n{text}"),
        None => text.to_string(),
    }
}

/// Threads whose session already got the profile preamble in this process.
/// A backend restart sends it once more, which also refreshes it.
#[derive(Debug, Default)]
pub(crate) struct Primed(std::sync::Mutex<std::collections::HashSet<ThreadId>>);

impl Primed {
    /// The preamble to send now: `Some` only the first time per thread.
    pub(crate) fn take(&self, thread: &ThreadId, profile: Option<&TurnProfile>) -> Option<Notes> {
        let preamble = session_preamble(profile?);
        self.first(thread).then_some(preamble)
    }

    fn first(&self, thread: &ThreadId) -> bool {
        self.0
            .lock()
            .is_ok_and(|mut primed| primed.insert(thread.clone())) // silent-ok: a poisoned set only follows a panic elsewhere
    }
}

/// Register every installed coding-agent CLI on `engine`, all with their
/// tools behind `bridge`'s approvals, which are recorded in the engine's
/// store, and their skills listed from `skills` (the shared skill usage
/// ledger), and wire a [`CliRuntimeDiscovery`] that finds the ones
/// installed later. Returns how many runtimes were registered.
pub async fn register_cli_runtimes(
    engine: &Arc<Engine>,
    bridge: &Arc<bridge::CliBridge>,
    skills: &skill_listing::CliSkillUsage,
) -> usize {
    bridge.record_to(engine.store().clone());
    // Boot and every later rescan (the desktop app's Install) take the
    // same path, so the discovery remembers what boot found.
    let discovery = Arc::new(CliRuntimeDiscovery::new(Arc::clone(bridge), skills.clone()));
    let registered = discovery.run(engine).await.added;
    engine.set_runtime_discovery(discovery);
    // Keeping the CLIs current goes with finding them.
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        engine.set_cli_maintenance(Arc::new(cli_updates::CliUpdates::for_host(&home)));
        #[cfg(unix)]
        match std::env::current_exe() {
            Ok(zlo) => {
                engine.set_cloud_access(Arc::new(cloud_setup::CloudSetup::new(&home, zlo)));
            }
            Err(error) => tracing::debug!(%error, "no clouds: this program is not found"),
        }
    }
    registered
}

/// Finds coding-agent CLIs installed after the backend started (the
/// desktop app's Install button, or the person's own terminal), wired on the
/// engine with [`Engine::set_runtime_discovery`]. One look runs at a time,
/// however many clients ask.
pub struct CliRuntimeDiscovery {
    bridge: Arc<bridge::CliBridge>,
    skills: skill_listing::CliSkillUsage,
    memo: tokio::sync::Mutex<DiscoveryMemo>,
}

/// What earlier looks learned about Antigravity.
#[derive(Default)]
struct DiscoveryMemo {
    /// The registered `antigravity` runtime is the legacy one: an `agy`
    /// installed since is reported as needing a backend restart.
    antigravity_legacy: bool,
    /// An `agy` whose `agy --version` ruled it out (too old, not a
    /// version), by path and modification time: not asked again until the
    /// binary changes.
    agy_rejected: Option<AgyKey>,
    /// An `agy` that did not answer, and when: asked again after
    /// [`AGY_RETRY`].
    agy_unanswered: Option<(AgyKey, std::time::Instant)>,
}

type AgyKey = (PathBuf, std::time::SystemTime);

/// How long an `agy` that did not answer `--version` waits for another try.
const AGY_RETRY: std::time::Duration = std::time::Duration::from_secs(30);

impl CliRuntimeDiscovery {
    pub fn new(bridge: Arc<bridge::CliBridge>, skills: skill_listing::CliSkillUsage) -> Self {
        Self {
            bridge,
            skills,
            memo: tokio::sync::Mutex::new(DiscoveryMemo::default()),
        }
    }

    async fn run(&self, engine: &Arc<Engine>) -> DiscoveryReport {
        let mut memo = self.memo.lock().await;
        // A kind already running is skipped before its binary is even looked
        // for: a client watching for installs asks every few seconds.
        let has = |id: &str| {
            ironclaw_orchestrator::model::RuntimeId::new(id).is_ok_and(|id| engine.has_runtime(&id))
        };
        let bridge = || Some(Arc::clone(&self.bridge));
        let skills = &self.skills;
        let mut added = 0;
        if !has("claude-cli")
            || (!has("claude-cli-2")
                && std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .is_some_and(|home| home.join(claude::SECOND_ACCOUNT_DIR).exists()))
        {
            added += register_claude_runtimes(engine, bridge(), skills);
        }
        let mut restart_needed = Vec::new();
        if !has("antigravity") || memo.antigravity_legacy {
            match self.discover_antigravity(engine, &mut memo).await {
                Antigravity::Added => added += 1,
                Antigravity::Nothing => {}
                Antigravity::RestartNeeded => restart_needed.push("antigravity".to_string()),
            }
        }
        if !has("muse-code") {
            added += register_muse_runtime(engine, bridge(), skills);
        }
        if !has("codex") {
            added += register_codex_runtime(engine, bridge(), skills);
        }
        for agent in acp::agents::AGENTS {
            if !has(agent.id) {
                added += register_acp_runtime(engine, bridge(), skills, agent);
            }
        }
        DiscoveryReport {
            added,
            restart_needed,
        }
    }

    /// Antigravity: its native `agy` when it answers, else the legacy
    /// runtime. A registered legacy runtime is never replaced live (its
    /// turns and their Stop belong to it): an `agy` installed since is
    /// reported, for a backend restart to pick up.
    async fn discover_antigravity(
        &self,
        engine: &Arc<Engine>,
        memo: &mut DiscoveryMemo,
    ) -> Antigravity {
        use antigravity::launch::{AgentLaunch, CliProbe};
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return Antigravity::Nothing;
        };
        let native = match binaries::find(&home, "agy") {
            Some(agy) => {
                let key = std::fs::metadata(&agy)
                    .and_then(|m| m.modified())
                    .ok()
                    .map(|modified| (agy.clone(), modified));
                let rejected = key.is_some() && key == memo.agy_rejected;
                let waiting = memo
                    .agy_unanswered
                    .as_ref()
                    .is_some_and(|(k, at)| Some(k) == key.as_ref() && at.elapsed() < AGY_RETRY);
                if rejected || waiting {
                    None
                } else {
                    match antigravity::launch::probe_cli(&agy).await {
                        CliProbe::Usable => {
                            memo.agy_unanswered = None;
                            Some(agy)
                        }
                        CliProbe::Rejected => {
                            memo.agy_rejected = key;
                            None
                        }
                        CliProbe::Unanswered => {
                            memo.agy_unanswered = key.map(|k| (k, std::time::Instant::now()));
                            None
                        }
                    }
                }
            }
            None => None,
        };
        let launch = match native {
            // Running on the legacy runtime: the CLI takes over at restart.
            Some(_) if memo.antigravity_legacy => return Antigravity::RestartNeeded,
            Some(agy) => AgentLaunch::Cli { agy },
            None if memo.antigravity_legacy => return Antigravity::Nothing,
            None => match antigravity::launch::find_runtime(&home) {
                Some(launch) => launch,
                None => {
                    tracing::debug!(
                        "antigravity agent (agy acp or the ACP runtime) not found; antigravity runtime not registered"
                    );
                    return Antigravity::Nothing;
                }
            },
        };
        let legacy = matches!(launch, AgentLaunch::Runtime { .. });
        let sink: Weak<dyn TurnEventSink> = Arc::downgrade(engine) as Weak<dyn TurnEventSink>;
        let config = antigravity::config_for(&home, launch);
        let runtime = match antigravity::AntigravityRuntime::new(
            config,
            sink,
            Some(Arc::clone(&self.bridge)),
        ) {
            Ok(runtime) => Arc::new(runtime.with_skill_usage(self.skills.clone())),
            Err(error) => {
                tracing::debug!(%error, "antigravity runtime id rejected");
                return Antigravity::Nothing;
            }
        };
        if !engine.register_runtime_if_absent(runtime) {
            return Antigravity::Nothing;
        }
        #[cfg(unix)]
        if !legacy {
            hosted::register(
                engine,
                &home,
                hosted::Provider::Antigravity,
                Some(Arc::clone(&self.bridge)),
            );
        }
        memo.antigravity_legacy = legacy;
        Antigravity::Added
    }
}

/// What one look found for Antigravity.
enum Antigravity {
    Added,
    Nothing,
    /// Its CLI is installed over the registered legacy runtime.
    RestartNeeded,
}

#[async_trait::async_trait]
impl ironclaw_orchestrator::engine::RuntimeDiscovery for CliRuntimeDiscovery {
    async fn discover(&self, engine: &Arc<Engine>) -> DiscoveryReport {
        let report = self.run(engine).await;
        tracing::debug!(?report, "looked again for coding-agent CLIs");
        report
    }
}

/// Register the Codex CLI runtime when a `codex` binary is installed. With
/// `bridge`, it writes in its workspace sandbox and every approval it asks
/// for is an IronClaw approval; without, the sandbox is read-only. Returns
/// how many were registered (0 or 1). The same binary's Cloud lane is
/// registered with it (`codex_cloud`); it is no agent to pick, so it is not
/// counted, and it takes nothing until the person allows it.
pub fn register_codex_runtime(
    engine: &Arc<Engine>,
    bridge: Option<Arc<bridge::CliBridge>>,
    skills: &skill_listing::CliSkillUsage,
) -> usize {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return 0;
    };
    let Some(binary) = codex::find_binary(&home) else {
        tracing::debug!("codex cli not found; codex runtime not registered");
        return 0;
    };
    #[cfg(unix)]
    register_codex_cloud_runtime(engine, &home, &binary, bridge.clone());
    let sink: Weak<dyn TurnEventSink> = Arc::downgrade(engine) as Weak<dyn TurnEventSink>;
    match codex::CodexRuntime::new(codex::default_config(&home, &binary), sink, bridge) {
        Ok(runtime) => usize::from(
            engine.register_runtime_if_absent(Arc::new(runtime.with_skill_usage(skills.clone()))),
        ),
        Err(error) => {
            tracing::debug!(%error, "codex runtime id rejected");
            0
        }
    }
}

/// Register the Codex Cloud lane beside the local one. It takes nothing
/// until the host's own record allows it.
#[cfg(unix)]
fn register_codex_cloud_runtime(
    engine: &Arc<Engine>,
    home: &std::path::Path,
    binary: &std::path::Path,
    bridge: Option<Arc<bridge::CliBridge>>,
) {
    let sink: Weak<dyn TurnEventSink> = Arc::downgrade(engine) as Weak<dyn TurnEventSink>;
    let config = codex_cloud::default_config(home, binary);
    match codex_cloud::CodexCloudRuntime::new(config, sink, bridge) {
        Ok(runtime) => {
            let added = engine.register_runtime_if_absent(Arc::new(runtime));
            tracing::debug!(added, "codex cloud lane registered");
        }
        Err(error) => tracing::debug!(%error, "codex cloud runtime id rejected"),
    }
}

/// Register the Claude CLI runtimes on `engine` when a `claude` binary is
/// installed. With `bridge`, their tools run behind IronClaw approvals;
/// without, tools are off. Returns how many were registered.
pub fn register_claude_runtimes(
    engine: &Arc<Engine>,
    bridge: Option<Arc<bridge::CliBridge>>,
    skills: &skill_listing::CliSkillUsage,
) -> usize {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return 0;
    };
    let Some(binary) = claude::find_binary(&home) else {
        tracing::debug!("claude cli not found; claude runtimes not registered");
        return 0;
    };
    let sink: Weak<dyn TurnEventSink> = Arc::downgrade(engine) as Weak<dyn TurnEventSink>;
    let mut registered = 0;
    #[cfg(unix)]
    hosted::register(engine, &home, hosted::Provider::Claude, bridge.clone());
    let mut added_primary = false;
    for config in claude::default_accounts(&home, &binary, skills) {
        let is_primary = config.runtime_id == "claude-cli";
        match claude::ClaudeCliRuntime::new(config, sink.clone(), bridge.clone()) {
            Ok(runtime) => {
                let runtime = Arc::new(runtime);
                if engine.register_runtime_if_absent(Arc::clone(&runtime) as _) {
                    // Only a runtime that will run turns asks its binary.
                    runtime.start_thinking_probe();
                    registered += 1;
                    added_primary |= is_primary;
                }
            }
            Err(error) => tracing::debug!(%error, "claude runtime id rejected"),
        }
    }
    if added_primary {
        spawn_version_check(binary);
    }
    registered
}

/// Note a CLI newer or older than the one the wire handling was checked on.
fn spawn_version_check(binary: PathBuf) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(async move {
        let out = tokio::process::Command::new(&binary)
            .arg("--version")
            .output()
            .await;
        let version = out
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()) // silent-ok: version check is advisory
            .unwrap_or_default();
        if !version.starts_with(claude::EXPECTED_CLI_VERSION) {
            tracing::debug!(
                found = %version,
                expected = claude::EXPECTED_CLI_VERSION,
                "claude cli version differs from the one the driver was checked against"
            );
        }
    });
}

/// Register the Muse Code runtime when a `muse` binary is installed. With
/// `bridge`, shell and writes are on and every approval Muse asks for is an
/// IronClaw approval; without, both stay off and approvals are denied.
/// Returns how many were registered (0 or 1).
pub fn register_muse_runtime(
    engine: &Arc<Engine>,
    bridge: Option<Arc<bridge::CliBridge>>,
    skills: &skill_listing::CliSkillUsage,
) -> usize {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return 0;
    };
    let Some(binary) = muse::find_binary(&home) else {
        tracing::debug!("muse cli not found; muse runtime not registered");
        return 0;
    };
    let sink: Weak<dyn TurnEventSink> = Arc::downgrade(engine) as Weak<dyn TurnEventSink>;
    match muse::MuseRuntime::new(muse::default_config(&home, &binary), sink, bridge) {
        Ok(runtime) => usize::from(
            engine.register_runtime_if_absent(Arc::new(runtime.with_skill_usage(skills.clone()))),
        ),
        Err(error) => {
            tracing::debug!(%error, "muse runtime id rejected");
            0
        }
    }
}

/// Register an ACP agent's runtime when its program is installed. Every
/// permission it asks for is an IronClaw approval with `bridge`, a denial
/// without. Returns how many were registered (0 or 1).
pub fn register_acp_runtime(
    engine: &Arc<Engine>,
    bridge: Option<Arc<bridge::CliBridge>>,
    skills: &skill_listing::CliSkillUsage,
    agent: acp::agents::AcpAgent,
) -> usize {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return 0;
    };
    let Some(binary) = crate::binaries::find(&home, agent.binary) else {
        return 0;
    };
    let sink: Weak<dyn TurnEventSink> = Arc::downgrade(engine) as Weak<dyn TurnEventSink>;
    let config = acp::AcpConfig::new(&home, agent, binary);
    match acp::AcpRuntime::new(config, sink, bridge, skills) {
        Ok(runtime) => usize::from(engine.register_runtime_if_absent(Arc::new(runtime))),
        Err(error) => {
            tracing::debug!(%error, agent = agent.id, "acp runtime id rejected");
            0
        }
    }
}
