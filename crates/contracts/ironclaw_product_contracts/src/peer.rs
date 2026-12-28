//! Several environments working together: peer links (one environment's
//! agents acting on another), the requests an agent raises for the person
//! (a secret, a machine to link), and the resource reading load balancing
//! picks a machine by.
//!
//! A peer link is a device grant on the *other* environment
//! ([`crate::environment_access::PairingCodeRequest::peer_link`]): the
//! linking side redeems a pairing code from there and keeps the token in its
//! own secret store. Calls go to that environment's [`PEER_TOOL_PATH`] with
//! the token; the receiving side runs its own orchestrator tool there,
//! fenced by the link's access and the calling agent's mode.
//!
//! Declared here because the callers (the WebUI transport, the orchestrator
//! tools, the desktop client) and the implementors (the orchestrator engine,
//! the WebUI peer client, the identity records) are different crates.

use std::collections::BTreeMap;
use std::fmt;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::environment_access::{DeviceId, EnvironmentId, PeerLinkAccess};

/// Receiving side: one orchestrator tool call from a linked environment.
/// `{tool}` is the tool name (`t3_delegate`, `t3_task`, ...).
pub const PEER_TOOL_PATH: &str = "/api/peer/v1/tools/{tool}";
/// Receiving side: CPU and memory headroom, for load balancing.
pub const PEER_RESOURCES_PATH: &str = "/api/peer/v1/resources";
/// `DELETE`, peer-link grant only: the linking environment forgot this
/// link, so its own grant here is revoked (answers `204`).
pub const PEER_SELF_PATH: &str = "/api/peer/v1/link";
/// Answer header on peer routes: the calling link's grant expiry after
/// this use (RFC 3339), so the linking side keeps its record in step
/// with the sliding renewal.
pub const PEER_LINK_EXPIRES_HEADER: &str = "x-zlo-peer-link-expires-at";
/// Linking side: the environments this one links to.
pub const PEER_LINKS_PATH: &str = "/api/peer-links";
/// Linking side: `/{environment_id}` forgets one.
pub const PEER_LINK_PATH: &str = "/api/peer-links/{environment_id}";
/// Linking side: `/{environment_id}/preference` sets its balance preference.
pub const PEER_LINK_PREFERENCE_PATH: &str = "/api/peer-links/{environment_id}/preference";
/// Linking side: `/{environment_id}/tasks` lists what runs on a linked
/// environment for this one (its tasks and the machines it keeps for them),
/// and ends one.
pub const PEER_LINK_TASKS_PATH: &str = "/api/peer-links/{environment_id}/tasks";
/// Requests agents raised for the person (secrets, machines to link).
pub const AGENT_REQUESTS_PATH: &str = "/api/agent-requests";
/// `/{request_id}` answers one.
pub const AGENT_REQUEST_PATH: &str = "/api/agent-requests/{request_id}";

/// The concrete path of one peer tool call.
pub fn peer_tool_path(tool: &str) -> String {
    PEER_TOOL_PATH.replace("{tool}", tool)
}

/// Body of a [`PEER_TOOL_PATH`] call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerToolRequest {
    /// The tool's arguments, as the model wrote them (minus `environment`).
    #[serde(default)]
    pub input: Value,
    /// The calling agent's own access on the linking side.
    pub mode_limit: PeerLinkAccess,
    /// Namespace of the calling thread on the linking side. Every caller on
    /// one side shares the link's single grant, so retry keys are hashed
    /// with this before they leave.
    pub caller_key: String,
    /// The linking environment's display name, shown as "From <label>".
    pub origin_label: String,
    /// Whether the calling run was started with nobody present (a
    /// schedule, a trigger fire, an automation, or what one of those
    /// started), so what the call starts here runs unattended too. Missing
    /// reads as unattended ([`Self::reads_unattended`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattended: Option<bool>,
    /// Who sends it and the roles held there, on a request of Nova's
    /// ([`crate::device_roles`]). An older ZLO says nothing and reads past it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devices: Option<crate::device_roles::MapDevices>,
}

impl PeerToolRequest {
    /// What the receiving side marks the call as: unattended unless the
    /// sender said it was attended (an older peer that states nothing
    /// counts as unattended).
    pub fn reads_unattended(&self) -> bool {
        self.unattended.unwrap_or(true)
    }
}

/// Who is calling a peer tool, as the receiving transport established it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerCaller {
    /// The link's device grant here.
    pub device_id: DeviceId,
    /// The linking environment's name (the grant's label).
    pub label: String,
    /// `min(link access, the agent's mode limit)`.
    pub access: PeerLinkAccess,
    pub caller_key: String,
    /// The calling run on the other side was unattended, or did not say
    /// ([`PeerToolRequest::reads_unattended`]).
    pub unattended: bool,
    /// [`PeerToolRequest::devices`], as the sender says it.
    pub devices: Option<crate::device_roles::MapDevices>,
}

/// Runs a linked environment's tool calls here. Implemented by the
/// orchestrator engine; the WebUI transport authenticates the link and
/// narrows its access before calling.
#[async_trait]
pub trait PeerToolHandler: Send + Sync {
    /// Run `tool` for `caller`. Never fails: correctable problems are the
    /// tool's `{ok: false, error, message}` document.
    async fn call_peer_tool(&self, caller: PeerCaller, tool: &str, input: Value) -> Value;

    /// This machine's current headroom.
    async fn resources(&self) -> EnvironmentResources;

    /// The tools a linked environment or outside agent may call here.
    fn tool_catalog(&self) -> Vec<PeerToolSpec>;
}

/// One callable tool, as MCP's `tools/list` describes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerToolSpec {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

/// Outside agents (Claude Code in a terminal, other MCP clients) reach this
/// environment's orchestrator tools here, with a paired device token whose
/// scopes set what they may do.
pub const OUTSIDE_MCP_PATH: &str = "/api/mcp";

/// The MCP session header: minted on `initialize`, sent back by the client
/// on every later request of that session.
pub const OUTSIDE_MCP_SESSION_HEADER: &str = "mcp-session-id";

/// One MCP session of an outside agent: 32 lowercase hex digits, minted by
/// the transport on `initialize`. Work, approvals and bridge tools of the
/// session run as one thread of its own (per device).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OutsideSessionId(String);

impl OutsideSessionId {
    /// A fresh id.
    pub fn mint() -> Self {
        Self(uuid::Uuid::new_v4().simple().to_string())
    }

    /// `None` unless `raw` is an id [`Self::mint`] could have made.
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        (raw.len() == 32
            && raw
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        .then(|| Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for OutsideSessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Who is calling on [`OUTSIDE_MCP_PATH`], as the transport established it
/// from the bearer and the session header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutsideAgentCaller {
    /// The paired device (the operator's all-zero id for the master token).
    pub device_id: DeviceId,
    /// The device's name, shown on what the agent starts.
    pub label: String,
    /// From the device's scopes: `ReadOnly`, `Operate` (fenced to its own
    /// threads) or `Full` (this machine's own agents).
    pub access: PeerLinkAccess,
    /// The MCP session, when the client keeps one; without it the device's
    /// calls share one thread.
    pub session: Option<OutsideSessionId>,
}

/// Everything this environment offers an outside agent: the orchestrator
/// tools (fenced like a peer link below `Full`; with `environment` and
/// every tool at `Full`) and the host's bridge tools (memory, history,
/// plugins, computer use, ...), each under its own approval rule. Never
/// auto-approves a call that would ask the thread's owner. Implemented
/// beside the CLI bridge (`ironclaw_cli_providers`); served by the WebUI
/// transport.
#[async_trait]
pub trait OutsideAgentTools: Send + Sync {
    /// The `initialize` instructions for `caller`.
    async fn instructions(&self, caller: &OutsideAgentCaller) -> String;

    /// What `tools/list` answers `caller`.
    async fn tools(&self, caller: &OutsideAgentCaller) -> Vec<PeerToolSpec>;

    /// The MCP tool result (`{content, isError, structuredContent?}`) of
    /// one call, or `None` when `caller` has no tool called `name`.
    async fn call(
        &self,
        caller: &OutsideAgentCaller,
        name: &str,
        arguments: Value,
    ) -> Option<Value>;
}

/// CPU and memory headroom of one machine.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentResources {
    pub cpu_count: u32,
    /// 1-minute load average (0 where the platform reports none).
    pub load_1m: f64,
    pub memory_total_bytes: u64,
    pub memory_available_bytes: u64,
    /// Turns running on this machine right now.
    pub active_turns: u32,
    /// Share of CPU time in use across every core since the reading before
    /// (0.0..=1.0). `None` where the platform reports none, and from a
    /// backend that predates the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_usage: Option<f64>,
    /// The volume that holds the home folder (0 when it could not be read).
    #[serde(default)]
    pub disk_total_bytes: u64,
    #[serde(default)]
    pub disk_available_bytes: u64,
    /// The hottest CPU die sensor, in °C. `None` where the platform
    /// reports none, and from a backend that predates the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_temperature_c: Option<f64>,
}

impl EnvironmentResources {
    /// 0.0 (idle) .. 1.0+ (saturated): the busier of CPU and memory.
    pub fn pressure(&self) -> f64 {
        let cpu = if self.cpu_count == 0 {
            0.0
        } else {
            self.load_1m / f64::from(self.cpu_count)
        };
        let memory = if self.memory_total_bytes == 0 {
            0.0
        } else {
            1.0 - self.memory_available_bytes as f64 / self.memory_total_bytes as f64
        };
        cpu.max(memory)
    }

    /// Too busy to take new work automatically.
    pub fn is_full(&self) -> bool {
        self.pressure() >= 0.95
    }
}

/// How much automatic selection should favor a machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BalancePreference {
    /// Favor it while it has headroom.
    Prefer,
    #[default]
    Normal,
    /// Reduce its share.
    LessOften,
    /// Never pick it automatically.
    ManualOnly,
}

impl BalancePreference {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "prefer" => Some(Self::Prefer),
            "normal" => Some(Self::Normal),
            "less_often" | "less-often" => Some(Self::LessOften),
            "manual_only" | "manual-only" | "manual" => Some(Self::ManualOnly),
            _ => None,
        }
    }

    /// Multiplier on pressure when ranking machines (lower wins).
    pub fn weight(self) -> Option<f64> {
        match self {
            Self::Prefer => Some(0.6),
            Self::Normal => Some(1.0),
            Self::LessOften => Some(1.6),
            Self::ManualOnly => None,
        }
    }
}

/// What kind of computer an environment runs on, so agents know a Mac
/// from a Linux box. Every field may be missing (older builds send none).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceFacts {
    /// `std::env::consts::OS`: `macos`, `linux`, ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    /// `std::env::consts::ARCH`: `aarch64`, `x86_64`, ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
}

impl DeviceFacts {
    /// This build's OS and architecture, with `hostname`.
    pub fn this_build(hostname: Option<String>) -> Self {
        Self {
            os: Some(std::env::consts::OS.to_string()),
            arch: Some(std::env::consts::ARCH.to_string()),
            hostname,
        }
    }
}

/// One environment this one links to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerLinkSummary {
    pub environment_id: String,
    pub label: String,
    /// Addresses to reach it, tried in order.
    pub urls: Vec<String>,
    pub access: PeerLinkAccess,
    pub linked_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    #[serde(default)]
    pub preference: BalancePreference,
    /// The last call failed with a revoked or expired link.
    #[serde(default)]
    pub revoked: bool,
    /// What it runs on, as its descriptor said when it was linked.
    #[serde(default, flatten)]
    pub device: DeviceFacts,
}

/// One thing running on (or kept by) a linked environment for this one: a
/// task under way, or a machine it keeps between tasks (a session). The
/// other environment writes these; every field but the id may be missing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerLinkTask {
    pub task_id: String,
    /// `task` or `session`.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    /// What it is doing, in the other environment's words.
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub machine_label: Option<String>,
    /// Why it got that size ("picked by the agent", "capped at large…").
    #[serde(default)]
    pub machine_why: Option<String>,
    /// What it has cost so far, and per minute right now (0 when nothing
    /// is billed, e.g. a sleeping session).
    #[serde(default, rename = "costUSD", alias = "costUsd")]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub usd_per_minute: Option<f64>,
    #[serde(default)]
    pub live: bool,
}

/// `GET /api/peer-links/{environment_id}/tasks` response.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerLinkTaskList {
    #[serde(default)]
    pub items: Vec<PeerLinkTask>,
    /// What this link's work cost in the environment's own window, when it
    /// says so.
    #[serde(default, rename = "spentUSD", alias = "spentUsd")]
    pub spent_usd: Option<f64>,
}

/// `GET /api/peer/v1/config-sync/manifest` (peer-to-peer config sync, Full link).
pub const PEER_CONFIG_SYNC_MANIFEST_PATH: &str = "/api/peer/v1/config-sync/manifest";
/// `POST /api/peer/v1/config-sync/export` (peer-to-peer config sync, Full link).
pub const PEER_CONFIG_SYNC_EXPORT_PATH: &str = "/api/peer/v1/config-sync/export";
/// `POST /api/peer/v1/config-sync/apply` (peer-to-peer config sync, Full link).
pub const PEER_CONFIG_SYNC_APPLY_PATH: &str = "/api/peer/v1/config-sync/apply";
/// `POST /api/peer/v1/thread-arrivals` (peer-to-peer thread move arrival, Operate+ link).
pub const PEER_THREAD_ARRIVALS_PATH: &str = "/api/peer/v1/thread-arrivals";
/// `POST /api/webchat/v2/threads/{thread_id}/move` (one-shot backend-carried move).
pub const WEBUI_V2_THREAD_MOVE_TO_PEER_PATH: &str = "/api/webchat/v2/threads/{thread_id}/move";

/// `GET` / `POST /api/peer-links/{environment_id}/limits`: what a linked
/// environment lets this one's work use (its largest machine and spend cap),
/// read and set by the person at this machine. An environment without
/// limits answers a refusal.
pub const PEER_LINK_LIMITS_PATH: &str = "/api/peer-links/{environment_id}/limits";

/// The limits as the other environment reports them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerLinkLimits {
    /// The largest machine its tasks may get; none: any size.
    #[serde(default)]
    pub max_machine: Option<String>,
    #[serde(default)]
    pub max_machine_label: Option<String>,
    /// Most its tasks may cost per window (30 days on Verpin); none: no cap.
    #[serde(default, rename = "capUSD", alias = "capUsd")]
    pub cap_usd: Option<f64>,
    #[serde(default, rename = "spentUSD", alias = "spentUsd")]
    pub spent_usd: Option<f64>,
    /// The sizes there are, smallest first.
    #[serde(default)]
    pub machines: Vec<String>,
}

/// `POST /api/peer-links/{environment_id}/limits` body: what to change.
/// `max_machine = "any"` and `cap_usd = 0` lift a limit; absent: unchanged.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerLinkLimitsChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_usd: Option<f64>,
}

/// `POST /api/peer-links/{environment_id}/tasks` body: end one of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerLinkTaskEnd {
    pub task_id: String,
}

/// `GET /api/peer-links` response.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PeerLinkList {
    pub links: Vec<PeerLinkSummary>,
}

/// `POST /api/peer-links` body: redeem a pairing code from the other
/// environment as a peer link.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkEnvironmentRequest {
    /// https, Tailscale, or loopback address of the other environment.
    pub url: String,
    pub pairing_code: String,
    /// Must match what the code was issued for.
    pub access: PeerLinkAccess,
}

impl fmt::Debug for LinkEnvironmentRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkEnvironmentRequest")
            .field("url", &self.url)
            .field("pairing_code", &"<redacted>")
            .field("access", &self.access)
            .finish()
    }
}

/// `POST /api/peer-links/{environment_id}/preference` body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerLinkPreferenceRequest {
    pub preference: BalancePreference,
}

/// Why a peer-link call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PeerLinkError {
    /// No link to that environment (or it was forgotten here).
    #[error("no link to environment {0}")]
    NotLinked(String),
    /// The other environment revoked the link, or it expired.
    #[error("the link to {0} was revoked or has expired")]
    Revoked(String),
    /// The other side refused this call (fence, access, or beta off there).
    #[error("{0}")]
    Refused(String),
    /// None of its addresses answered; retry later.
    #[error("environment {0} is unreachable")]
    Unreachable(String),
    /// Bad input (address, code) from the caller.
    #[error("{0}")]
    Invalid(String),
    /// A local store failed; the cause was logged.
    #[error("peer link store unavailable")]
    Unavailable,
}

impl PeerLinkError {
    /// Worth retrying later without the person doing anything.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Unreachable(_) | Self::Unavailable)
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::NotLinked(_) => "not_linked",
            Self::Revoked(_) => "link_revoked",
            Self::Refused(_) => "peer_refused",
            Self::Unreachable(_) => "peer_unreachable",
            Self::Invalid(_) => "invalid_request",
            Self::Unavailable => "unavailable",
        }
    }
}

/// The linking side of peer links: stored links, and calls through them.
/// Implemented by the WebUI peer client over the identity records and the
/// operator secret store (the token never leaves it).
#[async_trait]
pub trait PeerLinkService: Send + Sync {
    /// This environment's own id and label (for `t3_capabilities`).
    async fn local_environment(&self) -> Result<(EnvironmentId, String), PeerLinkError>;

    /// What this environment runs on.
    fn local_device(&self) -> DeviceFacts {
        DeviceFacts::this_build(None)
    }

    async fn links(&self) -> Result<Vec<PeerLinkSummary>, PeerLinkError>;

    /// Redeem `request.pairing_code` at `request.url` and store the link.
    /// Linking an environment again replaces (renews) its link.
    async fn link(&self, request: LinkEnvironmentRequest)
    -> Result<PeerLinkSummary, PeerLinkError>;

    /// Forget a link here. The other side keeps its grant until it is
    /// revoked there.
    async fn forget(&self, environment_id: &str) -> Result<bool, PeerLinkError>;

    async fn set_preference(
        &self,
        environment_id: &str,
        preference: BalancePreference,
    ) -> Result<PeerLinkSummary, PeerLinkError>;

    /// Run `tool` on the linked environment.
    async fn call_tool(
        &self,
        environment_id: &str,
        tool: &str,
        request: PeerToolRequest,
    ) -> Result<Value, PeerLinkError>;

    /// The linked environment's headroom.
    async fn resources(&self, environment_id: &str) -> Result<EnvironmentResources, PeerLinkError>;

    /// Carry `thread_id` directly from this backend to the linked `environment`
    /// (by id or label), running export -> peer arrival -> done server-side.
    async fn carry_thread(
        &self,
        _thread_id: &str,
        _environment: &str,
    ) -> Result<Value, PeerLinkError> {
        Err(PeerLinkError::Unavailable)
    }
}

/// Records of the links this environment holds (no tokens: those live in
/// the operator secret store under [`peer_link_token_handle`]).
#[async_trait]
pub trait PeerLinkRecords: Send + Sync {
    async fn list(&self) -> Result<Vec<PeerLinkSummary>, PeerLinkError>;
    async fn get(&self, environment_id: &str) -> Result<Option<PeerLinkSummary>, PeerLinkError>;
    async fn put(&self, link: &PeerLinkSummary) -> Result<(), PeerLinkError>;
    async fn remove(&self, environment_id: &str) -> Result<bool, PeerLinkError>;
}

/// Name of the operator secret holding one link's device token.
pub fn peer_link_token_handle(environment_id: &str) -> String {
    format!("peer_link_token_{}", environment_id.replace('-', "_"))
}

// ── agent requests ──────────────────────────────────────────────────────

/// How an answered secret reaches the agent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretDelivery {
    /// A one-use `secretRef` the agent passes to a tool that accepts one;
    /// the agent never sees the value.
    #[default]
    SecretRef,
    /// An owner-only file the agent's commands read; deleted after 24 hours.
    File,
}

impl SecretDelivery {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "secretRef" | "secret_ref" | "ref" => Some(Self::SecretRef),
            "file" => Some(Self::File),
            _ => None,
        }
    }
}

/// What an agent is waiting for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentRequestKind {
    /// A secret, typed into a private card instead of the chat.
    Secret {
        label: String,
        reason: String,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        placeholder: Option<String>,
        delivery: SecretDelivery,
        /// Several values that belong together (an email and a password),
        /// one input each. Empty: one value, labelled by `label`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fields: Vec<SecretField>,
    },
    /// Link another machine ("delegate this to my vps").
    EnvironmentLink {
        /// The person's words for the machine.
        #[serde(default)]
        hint: Option<String>,
        /// A known machine's id, when the agent named one.
        #[serde(default)]
        environment_id: Option<String>,
        /// An address the person gave the agent. Needs a pasted code.
        #[serde(default)]
        url: Option<String>,
        /// The access the agent asked for; the person may lower it.
        #[serde(default)]
        access: Option<PeerLinkAccess>,
    },
}

/// One input of a several-value secret request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretField {
    /// Key of the value in the answer and the delivery (`[A-Za-z0-9_-]`).
    pub name: String,
    pub label: String,
    #[serde(default)]
    pub placeholder: Option<String>,
    /// Masked while typed; `false` shows the value (an email, a username).
    #[serde(default = "masked")]
    pub secret: bool,
}

fn masked() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRequestStatus {
    Pending,
    Answered,
    Declined,
    Cancelled,
    TimedOut,
}

impl AgentRequestStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Answered => "answered",
            Self::Declined => "declined",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pending" => Some(Self::Pending),
            "answered" => Some(Self::Answered),
            "declined" => Some(Self::Declined),
            "cancelled" => Some(Self::Cancelled),
            "timed_out" => Some(Self::TimedOut),
            _ => None,
        }
    }
}

/// One request, as clients list it. Never carries a secret value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentRequestView {
    pub request_id: String,
    pub thread_id: String,
    #[serde(default)]
    pub thread_title: Option<String>,
    pub status: AgentRequestStatus,
    pub created_at: i64,
    pub expires_at: i64,
    #[serde(flatten)]
    pub kind: AgentRequestKind,
}

/// `GET /api/agent-requests` response.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentRequestList {
    pub requests: Vec<AgentRequestView>,
}

/// `POST /api/agent-requests/{request_id}` body.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AgentRequestAnswer {
    /// Answer a secret request with the value itself, or with a secret
    /// reference (`op://vault/item/field`) read once now. A request with
    /// `fields` is answered with `values`, one per field name, instead.
    Secret {
        #[serde(default)]
        value: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        values: BTreeMap<String, String>,
    },
    /// Answer a link request: an already-linked machine by id, or a new
    /// link from a pairing code at `url`.
    Link {
        #[serde(default)]
        environment_id: Option<String>,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        pairing_code: Option<String>,
        access: PeerLinkAccess,
    },
    Decline,
}

impl fmt::Debug for AgentRequestAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Secret { values, .. } => f
                .debug_struct("Secret")
                .field("value", &"<redacted>")
                .field("values", &values.keys().collect::<Vec<_>>())
                .finish(),
            Self::Link {
                environment_id,
                url,
                access,
                ..
            } => f
                .debug_struct("Link")
                .field("environment_id", environment_id)
                .field("url", url)
                .field("pairing_code", &"<redacted>")
                .field("access", access)
                .finish(),
            Self::Decline => f.write_str("Decline"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentRequestError {
    #[error("no such request")]
    NotFound,
    #[error("the request is no longer open")]
    Closed,
    /// The answer cannot be used (wrong kind, unreadable reference, link
    /// failed). The request stays open.
    #[error("{0}")]
    Invalid(String),
    #[error("agent requests unavailable")]
    Unavailable,
}

/// Requests agents raise for the person. Implemented by the orchestrator
/// engine; the WebUI transport serves them to every client of this
/// environment, so any device can answer.
#[async_trait]
pub trait AgentRequestService: Send + Sync {
    async fn pending_requests(&self) -> Result<AgentRequestList, AgentRequestError>;

    async fn answer_request(
        &self,
        request_id: &str,
        answer: AgentRequestAnswer,
    ) -> Result<AgentRequestView, AgentRequestError>;
}

/// Reads a secret reference (`op://vault/item/field`) on this machine.
#[async_trait]
pub trait SecretReferenceReader: Send + Sync {
    /// Whether `raw` is a reference this reader understands.
    fn is_reference(&self, raw: &str) -> bool;

    /// The value it names, or why it could not be read (1Password locked,
    /// `op` missing). The message never contains the value.
    async fn read(&self, reference: &str) -> Result<secrecy::SecretString, String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_facts_are_additive_on_a_link() {
        let mut raw = serde_json::json!({
            "environment_id": "e", "label": "vps", "urls": [], "access": "operate",
            "linked_at": "2026-12-01T00:00:00Z", "expires_at": "2099-01-01T00:00:00Z",
        });
        let old: PeerLinkSummary = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(old.device, DeviceFacts::default(), "an older record reads");
        raw["os"] = "linux".into();
        raw["arch"] = "x86_64".into();
        let new: PeerLinkSummary = serde_json::from_value(raw).unwrap();
        assert_eq!(new.device.os.as_deref(), Some("linux"));
        let wire = serde_json::to_value(&new).unwrap();
        assert_eq!(wire["arch"], "x86_64", "flattened on the wire");
    }

    #[test]
    fn outside_session_ids_are_only_ones_mint_could_make() {
        let minted = OutsideSessionId::mint();
        assert_eq!(OutsideSessionId::parse(minted.as_str()), Some(minted));
        for bad in ["", "default", "../../etc", &"A".repeat(32), &"a".repeat(33)] {
            assert_eq!(OutsideSessionId::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn pressure_takes_the_busier_resource() {
        let r = EnvironmentResources {
            cpu_count: 8,
            load_1m: 2.0,
            memory_total_bytes: 100,
            memory_available_bytes: 20,
            active_turns: 1,
            ..EnvironmentResources::default()
        };
        assert!((r.pressure() - 0.8).abs() < 1e-9);
        assert!(!r.is_full());
    }

    #[test]
    fn resources_from_an_older_backend_still_read() {
        let old = r#"{"cpu_count":8,"load_1m":2.0,"memory_total_bytes":100,"memory_available_bytes":20,"active_turns":1}"#;
        let r: EnvironmentResources = serde_json::from_str(old).expect("older shape");
        assert_eq!(r.cpu_usage, None);
        assert_eq!((r.disk_total_bytes, r.disk_available_bytes), (0, 0));
        assert_eq!(r.cpu_temperature_c, None);
    }

    #[test]
    fn answers_never_print_their_secrets() {
        let secret = AgentRequestAnswer::Secret {
            value: "hunter2".into(),
            values: BTreeMap::from([("password".into(), "hunter2".into())]),
        };
        let link = AgentRequestAnswer::Link {
            environment_id: None,
            url: Some("https://vps.tail.ts.net".into()),
            pairing_code: Some("7KQ2-M9XD-4TRA".into()),
            access: PeerLinkAccess::Operate,
        };
        for rendered in [format!("{secret:?}"), format!("{link:?}")] {
            assert!(!rendered.contains("hunter2") && !rendered.contains("7KQ2"));
        }
    }

    #[test]
    fn request_views_flatten_their_kind() {
        let view = AgentRequestView {
            request_id: "r1".into(),
            thread_id: "t1".into(),
            thread_title: None,
            status: AgentRequestStatus::Pending,
            created_at: 1,
            expires_at: 2,
            kind: AgentRequestKind::Secret {
                label: "GitHub token".into(),
                reason: "push".into(),
                url: None,
                placeholder: None,
                delivery: SecretDelivery::File,
                fields: vec![],
            },
        };
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["kind"], "secret");
        assert_eq!(json["delivery"], "file");
        assert!(
            json.get("fields").is_none(),
            "one value stays the old shape"
        );
        let back: AgentRequestView = serde_json::from_value(json).unwrap();
        assert_eq!(back, view);
    }

    #[test]
    fn secret_fields_default_to_masked_and_old_answers_still_read() {
        let field: SecretField =
            serde_json::from_value(serde_json::json!({"name": "pw", "label": "Password"})).unwrap();
        assert!(field.secret);
        let old: AgentRequestAnswer =
            serde_json::from_value(serde_json::json!({"action": "secret", "value": "x"})).unwrap();
        assert_eq!(
            old,
            AgentRequestAnswer::Secret {
                value: "x".into(),
                values: BTreeMap::new()
            }
        );
    }
}
