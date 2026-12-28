//! Continuous configuration sync wire DTOs and `ProductSurface` descriptors.
//!
//! Declared here so `ironclaw_assistant` (`ConfigSyncService` +
//! `ConfigSyncSurface`), `ironclaw_webui` (`/api/webchat/v2/operator/config-sync/*`),
//! and the desktop client share one typed contract without coupling transport
//! to product implementation.
//!
//! Every domain is written on both computers; each side keeps when each
//! item last changed (`stamps`) and a difference goes to the later change.
//! When the person names a main computer ([`SyncPrimary`]), the others
//! mirror it: they sync only with it, and where it and another computer
//! both changed the same item since they last agreed, the main computer's
//! version wins (the other's is kept as a copy).
//!
//! Later phases extend [`ConfigSyncDomain`] and
//! [`ConfigSyncDomainPayload`] with additional variants without changing the
//! envelope or route shapes.

use std::collections::BTreeMap;
use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::descriptors::ProductSurfaceCommandDescriptor;
use crate::device_roles::DeviceRoles;
use crate::profiles::ProfileSettings;

/// Current snapshot schema version understood by this backend.
pub const CONFIG_SYNC_SCHEMA_VERSION: u32 = 1;

/// Maximum serialized snapshot size accepted by `apply` (4 MiB for Phase 1).
pub const CONFIG_SYNC_MAX_SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;

/// Manifest feature: this backend sends and takes a skill larger than one
/// page in parts ([`ConfigSyncItem::part`]). A carrier asks for parts
/// (`ConfigSyncExportRequest::parts`) only when both ends list it.
pub const CONFIG_SYNC_FEATURE_SKILL_PARTS: &str = "skills.parts";

/// Maximum `SYSTEM.md` payload size accepted by `prompts` (64 KiB).
pub const CONFIG_SYNC_MAX_SYSTEM_PROMPT_BYTES: usize = 64 * 1024;

/// Strongly typed sync domain identifier.
///
/// Serialized in `snake_case`. Unknown domain names are rejected at the
/// boundary before any domain writes occur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigSyncDomain {
    /// Portable sections of `config.toml` (never `[boot]`, `[identity]`,
    /// `[storage]`, `[webui]`, `[remote]`, `[update]`).
    Config,
    /// Orchestrator settings (`orch_settings`).
    OrchestratorSettings,
    /// User-editable `SYSTEM.md` prompt.
    Prompts,
    /// Global auto-approve toggle and per-tool permission overrides
    /// (never `orch_cli_approvals`).
    Approvals,
    /// Agent profiles (`orch_profiles`, with `$HOME`/`$ZLO_HOME` path
    /// normalization).
    Profiles,
    /// The person's own skills, whole bundles (never system skills).
    Skills,
    /// Skill pins and the usage ledger. Two-way: uses merge, pins follow
    /// the source.
    SkillUsage,
    /// Local memory documents. Two-way: a document changed on one side
    /// moves to the other; one changed on both is kept twice.
    Memory,
    /// The person's own rules and skills files in the homes of the coding
    /// agent CLIs (never their logins or settings).
    CliHome,
    /// The custom LLM provider catalog (provider definitions; never a key).
    Providers,
    /// Provider and service API keys, as values: decrypted for the trip and
    /// stored again under the receiver's own master key. Never a peer-link
    /// token, a lease, a device or identity secret, or a CLI sign-in.
    Keys,
    /// Schedules and routines, as definitions. Whether one runs is each
    /// computer's own switch, never carried: a copy arrives paused.
    Automations,
    /// The hosted MCP servers the person registered (name, address, how it
    /// signs in), registered on the other computer. Never a token.
    McpServers,
    /// Which catalog extensions are installed (never a channel), installed
    /// on the other computer without a sign-in.
    Extensions,
    /// The files of a profile's folder, once, to a computer the profile has
    /// just arrived on and that has nothing there. Nothing after that.
    ProfileFiles,
}

impl ConfigSyncDomain {
    /// Every domain in canonical (apply) order.
    pub const ALL: &'static [Self] = &[
        Self::Config,
        Self::OrchestratorSettings,
        Self::Prompts,
        Self::Approvals,
        Self::Profiles,
        Self::Skills,
        Self::SkillUsage,
        Self::Memory,
        Self::CliHome,
        Self::Providers,
        Self::Keys,
        Self::Automations,
        Self::McpServers,
        Self::Extensions,
        Self::ProfileFiles,
    ];

    /// Sent in pages of items ([`ItemizedDomainPayload`]), one domain per
    /// export, so a large domain never needs one oversized snapshot.
    pub const fn itemized(self) -> bool {
        matches!(
            self,
            Self::Skills | Self::Memory | Self::CliHome | Self::ProfileFiles
        )
    }

    /// Keeps, per other computer, what the two last agreed on, and brings
    /// that record up to date on a pass over matching content: gone over
    /// once per session even when the two match.
    pub const fn keeps_peer_base(self) -> bool {
        matches!(self, Self::Memory)
    }

    /// Canonical wire name for this domain.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::OrchestratorSettings => "orchestrator_settings",
            Self::Prompts => "prompts",
            Self::Approvals => "approvals",
            Self::Profiles => "profiles",
            Self::Skills => "skills",
            Self::SkillUsage => "skill_usage",
            Self::Memory => "memory",
            Self::CliHome => "cli_home",
            Self::Providers => "providers",
            Self::Keys => "keys",
            Self::Automations => "automations",
            Self::McpServers => "mcp_servers",
            Self::Extensions => "extensions",
            Self::ProfileFiles => "profile_files",
        }
    }

    /// Parse a canonical wire domain name.
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw {
            "config" => Some(Self::Config),
            "orchestrator_settings" => Some(Self::OrchestratorSettings),
            "prompts" => Some(Self::Prompts),
            "approvals" => Some(Self::Approvals),
            "profiles" => Some(Self::Profiles),
            "skills" => Some(Self::Skills),
            "skill_usage" => Some(Self::SkillUsage),
            "memory" => Some(Self::Memory),
            "cli_home" => Some(Self::CliHome),
            "providers" => Some(Self::Providers),
            "keys" => Some(Self::Keys),
            "automations" => Some(Self::Automations),
            "mcp_servers" => Some(Self::McpServers),
            "extensions" => Some(Self::Extensions),
            "profile_files" => Some(Self::ProfileFiles),
            _ => None,
        }
    }
}

impl fmt::Display for ConfigSyncDomain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Longest environment id accepted as a main computer.
pub const CONFIG_SYNC_MAX_ENVIRONMENT_ID_BYTES: usize = 128;

/// Which computer is the main one (the "source of truth" the others
/// mirror), shared by every computer that syncs. `environment_id: None`:
/// there is none, and every pair settles a difference by the later change.
///
/// Each installation keeps its own copy; a pass hands the newer one
/// ([`Self::supersedes`]) to the side holding the older, so choosing it on
/// any computer reaches them all.
// Read leniently (no `deny_unknown_fields`): a newer backend's manifest
// may say more about it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPrimary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<String>,
    /// When it was chosen (ms since the epoch); 0 when never.
    #[serde(default)]
    pub set_at: i64,
}

impl SyncPrimary {
    /// Chosen later than `other` (equal times: the larger id, the same on
    /// every computer).
    pub fn supersedes(&self, other: &Self) -> bool {
        (self.set_at, &self.environment_id) > (other.set_at, &other.environment_id)
    }

    /// The main computer's id, when there is one.
    pub fn id(&self) -> Option<&str> {
        self.environment_id.as_deref()
    }

    /// What `environment_id` is, as far as sync goes.
    pub fn role_of(&self, environment_id: &str) -> SyncRole {
        match self.id() {
            None => SyncRole::Equal,
            Some(main) if main == environment_id => SyncRole::Main,
            Some(_) => SyncRole::Mirror,
        }
    }

    /// Fit to keep: an id of sensible length with no control characters.
    pub fn validate(&self) -> Result<(), String> {
        match self.id() {
            None => Ok(()),
            Some(id)
                if id.is_empty()
                    || id.len() > CONFIG_SYNC_MAX_ENVIRONMENT_ID_BYTES
                    || id.chars().any(char::is_control) =>
            {
                Err("not an environment id".into())
            }
            Some(_) => Ok(()),
        }
    }
}

/// One computer's part in sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncRole {
    /// No main computer: the later change wins.
    Equal,
    /// The main computer: its version wins where both changed.
    Main,
    /// Mirrors the main computer.
    Mirror,
}

/// Lightweight per-domain digest returned by `manifest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSyncDomainDigest {
    /// Canonical content hash formatted as `sha256:<64 lowercase hex chars>`.
    pub hash: String,
    /// Latest known update timestamp for the domain, if tracked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
    /// Number of logical items in this domain.
    pub item_count: u64,
}

/// Response for `GET /api/webchat/v2/operator/config-sync/manifest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSyncManifest {
    pub schema_version: u32,
    pub environment_id: String,
    pub os: String,
    pub domains: BTreeMap<ConfigSyncDomain, ConfigSyncDomainDigest>,
    /// The main computer as this installation knows it. Always sent, so a
    /// carrier can tell a backend that understands it (an older one has
    /// no `primary` and is never sent one).
    #[serde(default)]
    pub primary: SyncPrimary,
    /// Which computer is Nova's and which the person works from, as this
    /// installation knows it. A backend without it is never sent one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roles: Option<DeviceRoles>,
    /// What this backend can do beyond the schema version
    /// ([`CONFIG_SYNC_FEATURE_SKILL_PARTS`]). Absent from an older one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
}

/// Request body for `POST /api/webchat/v2/operator/config-sync/export`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigSyncExportRequest {
    /// Domains to export. Empty means all supported domains on this backend.
    #[serde(default)]
    pub domains: Vec<ConfigSyncDomain>,
    /// Itemized domains: answer with item keys and hashes only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub index_only: bool,
    /// Itemized domains: what the other side already holds (item key to
    /// hash). A matching item is exported without its content.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub have: BTreeMap<String, String>,
    /// Itemized domains: continue after this item key (the last page's
    /// [`ItemizedDomainPayload::next`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    /// Itemized domains: `have` is complete only up to this item key, so
    /// the page stops there (its `next` is then this key).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// Itemized two-way domains: the installation the page is for, so each
    /// item can say what the sender last agreed on with it
    /// ([`ConfigSyncItem::base`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    /// Skills: an item larger than one page may be sent in parts, one page
    /// each ([`ConfigSyncItem::part`]). Asked for only when both ends list
    /// [`CONFIG_SYNC_FEATURE_SKILL_PARTS`]; without it such an item is left
    /// out as too large.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parts: bool,
}

/// Portable `config.toml` sections (paths normalized with `$HOME`/`$ZLO_HOME`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigDomainPayload {
    pub hash: String,
    /// Portable sections keyed by top-level TOML section name; never a
    /// machine-local one (boot, identity, storage, listeners, remote access,
    /// update).
    #[serde(default)]
    pub sections: BTreeMap<String, serde_json::Value>,
    /// When each item last changed on the sender (ms since the epoch), by
    /// item key. A key here with no item is one the sender removed. Both
    /// computers write every domain: on a difference the later change wins.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stamps: BTreeMap<String, i64>,
}

/// Payload for [`ConfigSyncDomain::OrchestratorSettings`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrchestratorSettingsDomainPayload {
    pub hash: String,
    /// The orchestrator's own settings document, as it stores it. Opaque
    /// here: the orchestrator owns its shape and validates it on apply.
    pub settings: serde_json::Value,
    /// As [`ConfigDomainPayload::stamps`], keyed by top-level setting.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stamps: BTreeMap<String, i64>,
}

/// Payload for [`ConfigSyncDomain::Prompts`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptsDomainPayload {
    pub hash: String,
    /// User-editable `SYSTEM.md` contents (`None` when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_md: Option<String>,
    /// As [`ConfigDomainPayload::stamps`] (key `system_md`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stamps: BTreeMap<String, i64>,
}

/// Synced per-tool approval override state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolApprovalSyncState {
    AlwaysAllow,
    AskEachTime,
    Disabled,
}

impl ToolApprovalSyncState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AlwaysAllow => "always_allow",
            Self::AskEachTime => "ask_each_time",
            Self::Disabled => "disabled",
        }
    }
}

/// One per-tool approval override entry in [`ApprovalsDomainPayload`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolApprovalOverrideEntry {
    pub capability_id: String,
    pub state: ToolApprovalSyncState,
}

/// Payload for [`ConfigSyncDomain::Approvals`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalsDomainPayload {
    pub hash: String,
    pub global_auto_approve: bool,
    #[serde(default)]
    pub tool_overrides: Vec<ToolApprovalOverrideEntry>,
    /// As [`ConfigDomainPayload::stamps`]: `auto_approve`, and `tool/<id>`
    /// per override (a removed one is a reset).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stamps: BTreeMap<String, i64>,
}

/// One profile row in [`ProfilesDomainPayload`].
///
/// `settings.working_folder` is normalized with `$HOME`/`$ZLO_HOME` on export
/// (a Windows `C:\Users\<name>\…` folder becomes `$HOME/…`) and expanded to
/// the target's home/data folder on apply, where a missing folder is made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileSyncItem {
    pub profile_id: String,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<i64>,
    pub settings: ProfileSettings,
    /// The folder's git `origin` on the sender: a receiver without the
    /// folder clones it there. Not part of the profile's hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_remote: Option<String>,
}

/// Payload for [`ConfigSyncDomain::Profiles`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfilesDomainPayload {
    pub hash: String,
    #[serde(default)]
    pub items: Vec<ProfileSyncItem>,
    /// As [`ConfigDomainPayload::stamps`], by profile id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stamps: BTreeMap<String, i64>,
}

/// One file of an item: a skill bundle's file, or a memory document's text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigSyncItemFile {
    /// Path inside the item (`SKILL.md`, `scripts/run.sh`); empty for an
    /// item that is one document. For `cli_home`, whose items are single
    /// host files, it is the file's mode note: empty, or `executable`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// Standard base64 of the file's bytes.
    pub data_b64: String,
    /// In a part ([`ConfigSyncItem::part`]): where these bytes start in
    /// the file, for a file too large for one part and sent in pieces, in
    /// order. Absent: the file's start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
}

/// One item of an itemized domain: a skill (key: its name) or a memory
/// document (key: its path).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigSyncItem {
    pub key: String,
    /// Content digest; equal on two computers exactly when the item is.
    pub hash: String,
    /// `None`: the receiver already holds this content (or only an index
    /// was asked for).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<ConfigSyncItemFile>>,
    /// Two-way domains: the hash the sender last agreed on with the
    /// receiver for this item. A receiver still holding exactly that knows
    /// the sender's content came from its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// When the item last changed on the sender (ms since the epoch): on a
    /// difference the later change wins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stamp: Option<i64>,
    /// Skills only: this is one part of an item too large for one page.
    /// Every part carries the whole item's `hash`; the receiver joins the
    /// parts, in order, and takes the item only when the last arrives and
    /// the joined bundle has that hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<ConfigSyncItemPart>,
}

/// Which part of an item one [`ConfigSyncItem`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigSyncItemPart {
    /// From 0.
    pub index: u32,
    /// How many parts the item was cut into.
    pub count: u32,
}

/// A page of an itemized domain (`skills`, `memory`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemizedDomainPayload {
    /// The whole domain's digest when this page was made.
    pub hash: String,
    #[serde(default)]
    pub items: Vec<ConfigSyncItem>,
    /// More items follow: export again with `after` set to this key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    /// Items that could not be carried, each with why ("key (too large,
    /// 3000 KiB)", "key (changed while syncing)"). They stay where they
    /// are; the receiver reports them and the pass counts as unfinished.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_carried: Vec<String>,
}

/// Payload for the `skill_usage` domain: the usage document's pins and
/// per-source ledgers, opaque here (its owner validates it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillUsageDomainPayload {
    pub hash: String,
    pub document: serde_json::Value,
    /// As [`ConfigDomainPayload::stamps`], for pins (`pin/<skill>`; a
    /// removed one is an unpin). Uses merge and need none.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stamps: BTreeMap<String, i64>,
}

/// Payload for [`ConfigSyncDomain::Providers`]: custom provider
/// definitions by id, each as the catalog stores it (opaque here; the
/// receiver validates).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvidersDomainPayload {
    pub hash: String,
    #[serde(default)]
    pub providers: BTreeMap<String, serde_json::Value>,
    /// As [`ConfigDomainPayload::stamps`], by provider id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stamps: BTreeMap<String, i64>,
}

/// Payload for [`ConfigSyncDomain::Keys`]: key values by secret handle. A
/// value is the stored text: a password-manager reference travels as its
/// reference. `Debug` names the handles only.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeysDomainPayload {
    pub hash: String,
    #[serde(default)]
    pub keys: BTreeMap<String, String>,
    /// As [`ConfigDomainPayload::stamps`], by handle.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stamps: BTreeMap<String, i64>,
}

impl fmt::Debug for KeysDomainPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeysDomainPayload")
            .field("hash", &self.hash)
            .field("keys", &self.keys.keys().collect::<Vec<_>>())
            .field("stamps", &self.stamps)
            .finish()
    }
}

/// Payload for the definition domains ([`ConfigSyncDomain::Automations`],
/// [`ConfigSyncDomain::McpServers`], [`ConfigSyncDomain::Extensions`]):
/// items by key, each as its owner describes it (opaque here; the receiver
/// validates through the owning service).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefinitionsDomainPayload {
    pub hash: String,
    #[serde(default)]
    pub items: BTreeMap<String, serde_json::Value>,
    /// As [`ConfigDomainPayload::stamps`], by item key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stamps: BTreeMap<String, i64>,
}

/// Tagged per-domain payload carried inside [`ConfigSnapshotV1`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConfigSyncDomainPayload {
    Config(ConfigDomainPayload),
    OrchestratorSettings(OrchestratorSettingsDomainPayload),
    Prompts(PromptsDomainPayload),
    Approvals(ApprovalsDomainPayload),
    Profiles(ProfilesDomainPayload),
    Skills(ItemizedDomainPayload),
    SkillUsage(SkillUsageDomainPayload),
    Memory(ItemizedDomainPayload),
    CliHome(ItemizedDomainPayload),
    Providers(ProvidersDomainPayload),
    Keys(KeysDomainPayload),
    Automations(DefinitionsDomainPayload),
    McpServers(DefinitionsDomainPayload),
    Extensions(DefinitionsDomainPayload),
    ProfileFiles(ItemizedDomainPayload),
}

impl ConfigSyncDomainPayload {
    /// The domain this payload variant belongs to.
    pub const fn domain(&self) -> ConfigSyncDomain {
        match self {
            Self::Config(_) => ConfigSyncDomain::Config,
            Self::OrchestratorSettings(_) => ConfigSyncDomain::OrchestratorSettings,
            Self::Prompts(_) => ConfigSyncDomain::Prompts,
            Self::Approvals(_) => ConfigSyncDomain::Approvals,
            Self::Profiles(_) => ConfigSyncDomain::Profiles,
            Self::Skills(_) => ConfigSyncDomain::Skills,
            Self::SkillUsage(_) => ConfigSyncDomain::SkillUsage,
            Self::Memory(_) => ConfigSyncDomain::Memory,
            Self::CliHome(_) => ConfigSyncDomain::CliHome,
            Self::Providers(_) => ConfigSyncDomain::Providers,
            Self::Keys(_) => ConfigSyncDomain::Keys,
            Self::Automations(_) => ConfigSyncDomain::Automations,
            Self::McpServers(_) => ConfigSyncDomain::McpServers,
            Self::Extensions(_) => ConfigSyncDomain::Extensions,
            Self::ProfileFiles(_) => ConfigSyncDomain::ProfileFiles,
        }
    }

    /// Canonical `sha256:...` digest recorded on the payload.
    pub fn hash(&self) -> &str {
        match self {
            Self::Config(p) => &p.hash,
            Self::OrchestratorSettings(p) => &p.hash,
            Self::Prompts(p) => &p.hash,
            Self::Approvals(p) => &p.hash,
            Self::Profiles(p) => &p.hash,
            Self::Skills(p) | Self::Memory(p) | Self::CliHome(p) | Self::ProfileFiles(p) => &p.hash,
            Self::SkillUsage(p) => &p.hash,
            Self::Providers(p) => &p.hash,
            Self::Keys(p) => &p.hash,
            Self::Automations(p) | Self::McpServers(p) | Self::Extensions(p) => &p.hash,
        }
    }
}

/// Versioned configuration snapshot produced by `export` and consumed by `apply`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigSnapshotV1 {
    pub schema_version: u32,
    pub source_environment_id: String,
    pub source_os: String,
    pub generated_at: DateTime<Utc>,
    #[serde(default)]
    pub domains: BTreeMap<ConfigSyncDomain, ConfigSyncDomainPayload>,
}

/// Request body for `POST /api/webchat/v2/operator/config-sync/apply`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigSyncApplyRequest {
    pub snapshot: ConfigSnapshotV1,
    /// Optional subset of domains from `snapshot.domains` to apply. When empty
    /// or omitted, every domain present in `snapshot.domains` is applied.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domains: Vec<ConfigSyncDomain>,
    /// The second leg of a pass (the other computer's changes coming
    /// back). Only `memory` reads it: there it takes only documents the
    /// receiver did not change. Every other domain settles both legs the
    /// same way, by the later change.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merge_back: bool,
    /// A main computer to keep, applied first, when it
    /// [`SyncPrimary::supersedes`] the receiver's (a later choice made on
    /// another computer, or here by the person). Sent with an empty
    /// snapshot to change only this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<SyncPrimary>,
    /// As `primary`: roles of the computers to keep when they
    /// [`DeviceRoles::supersedes`] the receiver's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roles: Option<DeviceRoles>,
}

/// Per-domain outcome status in [`ConfigSyncApplyReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainApplyStatus {
    Applied,
    SkippedUnchanged,
    SkippedWithReason,
}

impl DomainApplyStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::SkippedUnchanged => "skipped_unchanged",
            Self::SkippedWithReason => "skipped_with_reason",
        }
    }
}

/// Per-domain apply result. Never carries secret values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainApplyOutcome {
    pub status: DomainApplyStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub applied_count: u64,
    pub skipped_count: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Response for `POST /api/webchat/v2/operator/config-sync/apply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSyncApplyReport {
    pub schema_version: u32,
    pub target_environment_id: String,
    pub domains: BTreeMap<ConfigSyncDomain, DomainApplyOutcome>,
    /// Config sections whose on-disk values changed and require a backend
    /// restart to take effect (never secret values).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restart_required: Vec<String>,
}

/// Result of `operator.config_sync.export` across the `ProductSurface` boundary,
/// distinguishing a valid snapshot from a user-visible validation rejection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ConfigSyncExportOutcome {
    Exported(ConfigSnapshotV1),
    Rejected { field: String, reason: String },
}

/// Result of `operator.config_sync.apply` across the `ProductSurface` boundary,
/// distinguishing a completed apply report from a pre-write validation
/// rejection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ConfigSyncApplyOutcome {
    Completed(ConfigSyncApplyReport),
    Rejected { field: String, reason: String },
}

/// Reads the per-domain content digests of this backend
/// (nothing in, [`ConfigSyncManifest`] out).
pub const CONFIG_SYNC_MANIFEST_VIEW_ID: &str = "operator.config_sync.manifest";

/// Exports configuration domains as a [`ConfigSnapshotV1`]. Takes raw JSON,
/// so an unknown domain name is a [`ConfigSyncExportOutcome::Rejected`].
pub const CONFIG_SYNC_EXPORT_VIEW_ID: &str = "operator.config_sync.export";

pub const CONFIG_SYNC_APPLY_COMMAND_ID: &str = "operator.config_sync.apply";
/// Validate and atomically apply a [`ConfigSnapshotV1`] subset.
///
/// Accepts raw JSON at the surface boundary so bad schema versions, oversized
/// snapshots, and unknown domain names produce a structured
/// [`ConfigSyncApplyOutcome::Rejected`] reason before anything is written.
pub const CONFIG_SYNC_APPLY_COMMAND: ProductSurfaceCommandDescriptor<
    serde_json::Value,
    ConfigSyncApplyOutcome,
> = ProductSurfaceCommandDescriptor::new(CONFIG_SYNC_APPLY_COMMAND_ID);
