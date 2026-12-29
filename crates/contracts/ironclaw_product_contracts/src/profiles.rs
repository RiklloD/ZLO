//! Profile operation descriptors and wire DTOs (stage 3 profiles).
//!
//! A profile is the unit a thread belongs to for its whole life: its own
//! SOUL.md, capability allowlist, default provider and model, working folder
//! and Supermemory container. Skills, secrets, MCP server definitions and CLI
//! logins stay shared; a profile only hides or enables a subset of them.
//!
//! Declared here so the WebUI routes and the desktop client share one shape;
//! records live in `ironclaw_orchestrator`, behavior in `ironclaw_assistant`'s
//! orchestration decorator.

use serde::{Deserialize, Serialize};

use crate::descriptors::{EmptyProductCommandInput, ProductSurfaceCommandDescriptor, ProductView};

/// Id of the profile every thread without one belongs to.
pub const DEFAULT_PROFILE_ID: &str = "default";

/// Built-in profile for Nova (Mission Control overseeing chief-of-staff
/// assistant). Hidden from map profile seats.
pub const NOVA_PROFILE_ID: &str = "nova";

/// Longest [`ProfileSettings::about`], in characters.
pub const MAX_ABOUT_CHARS: usize = 160;

/// Supermemory settings carried by a profile. Stored only; the Supermemory
/// integration reads them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileSupermemory {
    /// Primary container: recalled every turn, new facts are stored here.
    pub container: String,
    /// Other containers this profile may search.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_containers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// The editable part of a profile.
/// Flattened into the request bodies, so it cannot `deny_unknown_fields`
/// (serde does not support the pair); unknown keys are ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileSettings {
    pub display_name: String,
    /// The section the pickers group this profile under ("Work",
    /// "School"…): free text the person names, no presets. `None` is
    /// unsectioned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// What this profile is for, in one line of the person's words (at most
    /// [`MAX_ABOUT_CHARS`]). Nova routes work by it and Mission Control
    /// shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// SOUL.md text, added to the system prompt of every turn on the
    /// profile's threads. Empty means none.
    #[serde(default)]
    pub soul: String,
    /// Capability ids loaded at turn start; `None` loads all. Plugins left out
    /// stay on demand (the `plugins` tool); builtins left out stay off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_capabilities: Option<Vec<String>>,
    /// Shared skills this profile hides. Empty shows all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_skills: Vec<String>,
    /// MCP servers loaded at turn start; `None` loads all, the rest on demand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_mcp_servers: Option<Vec<String>>,
    /// Provider new threads start on. Saving rejects one the catalog does
    /// not list (`unknown_provider`), and a model it lists none of
    /// (`unknown_model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_provider: Option<String>,
    /// Model for turns on threads that did not pick one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// Absolute working folder. `None` uses `~/.ironclaw/profiles/<id>/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supermemory: Option<ProfileSupermemory>,
    /// Whether gated tool calls on this profile's threads run without asking.
    /// `None` follows the global auto-approve setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_mode: Option<ApprovalMode>,
    /// When true, the profile stays visible on the Mission Control map but
    /// its outcomes and answers are never sent to Nova's model.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private_to_nova: bool,
    /// The person sees projects of this profile through themselves. Else Nova
    /// looks after each one they start until it is finished.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub managed_by_hand: bool,
    /// Its planet stands in the Games view instead of the main garden. All
    /// else about it stays as it is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_games: bool,
}

/// Per-profile approval mode. Hard safety floors (actions the policy always
/// gates or denies) apply in both modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    /// Approval-eligible tool calls run without an approval card.
    FullAccess,
    /// Tool calls that need approval open an approval card.
    AskFirst,
}

impl ApprovalMode {
    /// Whether eligible tool calls are auto-approved: the profile's mode when
    /// set, otherwise the global setting.
    pub fn resolve_auto_approve(mode: Option<Self>, global_auto_approve: bool) -> bool {
        match mode {
            Some(Self::FullAccess) => true,
            Some(Self::AskFirst) => false,
            None => global_auto_approve,
        }
    }
}

impl ProfileSettings {
    /// [`ApprovalMode::resolve_auto_approve`] for this profile.
    pub fn auto_approve(&self, global_auto_approve: bool) -> bool {
        ApprovalMode::resolve_auto_approve(self.approval_mode, global_auto_approve)
    }
}

/// One profile as the picker and the Profiles page see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileInfo {
    pub profile_id: String,
    #[serde(flatten)]
    pub settings: ProfileSettings,
    pub is_default: bool,
    /// The folder CLI agents run in (configured or the default one).
    pub effective_folder: String,
    /// Current branch when the folder is a git repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    pub thread_count: u64,
    /// Unix ms of the latest user activity on one of its threads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Profiles ordered by last use (most recent first, never-used last by name).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileListResponse {
    pub profiles: Vec<ProfileInfo>,
    /// The profile the picker highlights.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_profile_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileRequest {
    pub profile_id: String,
}

/// A profile folder's own logo, as `profiles.icon` serves it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileIcon {
    /// `image/png`, `image/svg+xml`, `image/x-icon`, `image/icns`, …
    pub mime: String,
    /// The file's bytes, base64 (standard alphabet, padded).
    pub data_base64: String,
    /// The same token as `InboxProfile::icon_revision`.
    pub revision: String,
}

/// Whether work of a profile may run in its provider's cloud when this
/// computer is short of room, and what stands in the way. The permission is
/// the person's and this computer's: it is no profile setting, so it never
/// syncs, and no agent has a tool for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileCloud {
    pub profile_id: String,
    /// The cloud of the profile's own provider. `None`: it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud: Option<ProfileCloudRoute>,
    /// The repository it is about. `None` while no folder is chosen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// The person allowed it, for this folder and this cloud.
    pub allowed: bool,
    /// Why nothing goes there now, and what to do about it. With `allowed`
    /// it is paused, without it cannot be allowed yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<String>,
    /// What allowing it means, a sentence each: shown before the person
    /// agrees.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terms: Vec<String>,
    /// Where in that cloud, when only the person can say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<ProfileCloudDestination>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileCloudRoute {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileCloudDestination {
    pub label: String,
    /// The one in use, or a guess to start from.
    #[serde(default)]
    pub value: String,
    pub hint: String,
}

/// Every active profile's [`ProfileCloud`], in the order of the profile list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileCloudListResponse {
    pub profiles: Vec<ProfileCloud>,
}

/// The person's answer. Allowing names the cloud and folder they were shown:
/// when either is another one by now, nothing is allowed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileCloudSetRequest {
    pub profile_id: String,
    pub allow: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
}

/// Create (new id) or update (existing id) one profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileWriteRequest {
    pub profile_id: String,
    #[serde(flatten)]
    pub settings: ProfileSettings,
    /// Create only a new profile: an archived profile's id is taken too,
    /// instead of coming back with these settings (the pickers' "Add
    /// profile", which names ids itself). Ignored on update; servers from
    /// before it ignore it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fresh: bool,
}

/// Create a thread that belongs to `profile_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileThreadCreateRequest {
    pub profile_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_action_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileThreadCreateResponse {
    pub thread_id: String,
    pub profile_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileImportSkipped {
    pub source: String,
    pub reason: String,
}

/// Result of the one-time Hermes import. Re-running it imports nothing new.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HermesImportResponse {
    pub imported: Vec<String>,
    pub skipped: Vec<ProfileImportSkipped>,
}

// Outputs are JSON documents: the success shape named on each descriptor, or
// the orchestrator's correctable error document `{"ok": false, "error",
// "message"}` (HTTP 200), like `crate::orchestration`.

/// Output: [`ProfileListResponse`].
pub const PROFILES_VIEW: ProductView<serde_json::Value, serde_json::Value> =
    ProductView::unpaginated("profiles.list");
/// Output: [`ProfileInfo`].
pub const PROFILE_VIEW: ProductView<ProfileRequest, serde_json::Value> =
    ProductView::unpaginated("profiles.get");
/// Output: [`ProfileIcon`], or the error document `no_profile_icon` when
/// the profile's folder has no logo.
pub const PROFILE_ICON_VIEW: ProductView<ProfileRequest, serde_json::Value> =
    ProductView::unpaginated("profiles.icon");

/// Output: [`ProfileCloudListResponse`].
pub const PROFILES_CLOUD_VIEW: ProductView<serde_json::Value, serde_json::Value> =
    ProductView::unpaginated("profiles.cloud");
/// Allow or stop cloud runs of one profile. Output: its [`ProfileCloud`].
pub const PROFILE_CLOUD_SET_COMMAND_ID: &str = "profiles.cloud_set";
pub const PROFILE_CLOUD_SET_COMMAND: ProductSurfaceCommandDescriptor<
    ProfileCloudSetRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(PROFILE_CLOUD_SET_COMMAND_ID);

/// Output: [`ProfileInfo`].
pub const PROFILE_CREATE_COMMAND_ID: &str = "profiles.create";
pub const PROFILE_CREATE_COMMAND: ProductSurfaceCommandDescriptor<
    ProfileWriteRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(PROFILE_CREATE_COMMAND_ID);

/// Output: [`ProfileInfo`].
pub const PROFILE_UPDATE_COMMAND_ID: &str = "profiles.update";
pub const PROFILE_UPDATE_COMMAND: ProductSurfaceCommandDescriptor<
    ProfileWriteRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(PROFILE_UPDATE_COMMAND_ID);

/// Archive a profile: it leaves the list, its threads keep their profile.
/// Output: `{"ok": true}`.
pub const PROFILE_DELETE_COMMAND_ID: &str = "profiles.delete";
pub const PROFILE_DELETE_COMMAND: ProductSurfaceCommandDescriptor<
    ProfileRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(PROFILE_DELETE_COMMAND_ID);

/// Output: [`ProfileThreadCreateResponse`].
pub const PROFILE_THREAD_CREATE_COMMAND_ID: &str = "profiles.thread_create";
pub const PROFILE_THREAD_CREATE_COMMAND: ProductSurfaceCommandDescriptor<
    ProfileThreadCreateRequest,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(PROFILE_THREAD_CREATE_COMMAND_ID);

/// Output: [`HermesImportResponse`].
pub const PROFILE_IMPORT_HERMES_COMMAND_ID: &str = "profiles.import_hermes";
pub const PROFILE_IMPORT_HERMES_COMMAND: ProductSurfaceCommandDescriptor<
    EmptyProductCommandInput,
    serde_json::Value,
> = ProductSurfaceCommandDescriptor::new(PROFILE_IMPORT_HERMES_COMMAND_ID);
