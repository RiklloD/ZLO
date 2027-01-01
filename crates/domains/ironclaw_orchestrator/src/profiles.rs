//! Profile records (stage 3): the unit a thread belongs to for its whole
//! life. One `orch_profiles` row per (tenant, user, profile id) holds the
//! editable settings as JSON in their wire shape; last use and thread count
//! are derived from `orch_threads`, so a turn never writes a profile row.
//!
//! Threads without a `profile_id` (everything created before profiles, and
//! clients that do not pick one) belong to [`DEFAULT_PROFILE_ID`]. Deleting a
//! profile archives it: it leaves the list, its threads keep resolving it.

use ironclaw_host_api::ids::{CapabilityId, TenantId, ThreadId, UserId};
use ironclaw_product_contracts::profiles::{
    ApprovalMode, DEFAULT_PROFILE_ID, MAX_ABOUT_CHARS, NOVA_PROFILE_ID, ProfileSettings,
};

/// System instructions for the built-in Nova overseeing profile.
pub const NOVA_SYSTEM_PROMPT: &str = include_str!("../prompts/nova.md");

/// Capability allowlist for Nova: look at the work, hand it out, steer it,
/// stop it, tidy it, schedule it, keep its dates and her promises, show it, make or delete
/// the profiles it is in, and manage ZLO itself. Never approvals, shell, files,
/// or connectors.
pub const NOVA_ALLOWED_CAPABILITIES: [&str; 12] = [
    "builtin.mission_read",
    "builtin.mission_start",
    "builtin.mission_tell",
    "builtin.mission_stop",
    "builtin.mission_tidy",
    "builtin.mission_schedule",
    "builtin.mission_keep",
    "builtin.mission_promise",
    "builtin.mission_profile",
    "builtin.mission_present",
    "builtin.mission_settings",
    "builtin.mission_app",
];

use crate::error::OrchestratorError;
use crate::model::{Millis, ProfileId, ThreadScope, now_ms};
use crate::store::{Cols, Store, s};

type Result<T> = std::result::Result<T, OrchestratorError>;

/// Nova's settings as this version of ZLO ships them.
fn nova_settings() -> ProfileSettings {
    ProfileSettings {
        display_name: "Nova".to_string(),
        soul: NOVA_SYSTEM_PROMPT.to_string(),
        allowed_capabilities: Some(
            NOVA_ALLOWED_CAPABILITIES
                .iter()
                .map(|c| (*c).to_string())
                .collect(),
        ),
        enabled_mcp_servers: Some(Vec::new()),
        approval_mode: Some(ApprovalMode::AskFirst),
        ..ProfileSettings::default()
    }
}

pub(crate) const PROFILES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_profiles (
  tenant_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  settings TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  archived_at INTEGER,
  PRIMARY KEY (tenant_id, user_id, profile_id)
);
CREATE INDEX IF NOT EXISTS orch_threads_profile ON orch_threads(tenant_id, user_id, profile_id);
"#;

const MAX_SLUG_CHARS: usize = 64;
const MAX_DISPLAY_NAME_CHARS: usize = 80;
/// A section name is a short tab label ("Work", "School").
const MAX_SECTION_CHARS: usize = 40;
/// The identity budget is 8,000 tokens (~32 KiB) shared with SYSTEM.md
/// (~5 KiB); a larger SOUL.md would be dropped from the prompt whole.
const MAX_SOUL_BYTES: usize = 24 * 1024;
// Nova's prompt travels between linked computers as a soul: a longer one is
// refused there, and with it the whole sync.
const _: () = assert!(NOVA_SYSTEM_PROMPT.len() <= MAX_SOUL_BYTES); // safety: checked by the compiler, never at run time
const MAX_LIST_ENTRIES: usize = 500;
const MAX_ENTRY_BYTES: usize = 200;
const MAX_TEXT_BYTES: usize = 4096;

/// Profiles belong to a user, across that user's agents and projects.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProfileOwner {
    pub tenant_id: TenantId,
    pub user_id: UserId,
}

impl From<&ThreadScope> for ProfileOwner {
    fn from(scope: &ThreadScope) -> Self {
        Self {
            tenant_id: scope.tenant_id.clone(),
            user_id: scope.user_id.clone(),
        }
    }
}

/// The global auto-approve switch (`agent.auto_approve_tools`), read for a
/// profile that sets no approval mode. Composition sets it on the store
/// ([`Store::set_global_auto_approve`]); without one it reads off.
#[async_trait::async_trait]
pub trait GlobalAutoApprove: Send + Sync {
    async fn enabled(&self, owner: &ProfileOwner) -> bool;
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProfileRecord {
    pub profile_id: ProfileId,
    pub settings: ProfileSettings,
    pub created_at: Millis,
    pub updated_at: Millis,
    /// Latest user activity (or creation) of one of its threads.
    pub last_used_at: Option<Millis>,
    pub thread_count: u64,
}

impl ProfileRecord {
    pub fn is_default(&self) -> bool {
        self.profile_id.as_str() == DEFAULT_PROFILE_ID
    }
}

pub fn default_profile_id() -> Result<ProfileId> {
    ProfileId::new(DEFAULT_PROFILE_ID)
}

/// Profile ids double as folder names: lowercase ASCII letters, digits, `-`
/// and `_`, starting with a letter or digit, at most 64 characters.
pub fn parse_profile_slug(raw: &str) -> Result<ProfileId> {
    let valid = !raw.is_empty()
        && raw.len() <= MAX_SLUG_CHARS
        && raw
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && raw
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if !valid {
        return Err(OrchestratorError::invalid(
            "profile_id must be 1-64 lowercase letters, digits, '-' or '_'",
        ));
    }
    ProfileId::new(raw)
}

fn check_list(name: &str, list: &[String]) -> Result<()> {
    if list.len() > MAX_LIST_ENTRIES
        || list
            .iter()
            .any(|v| v.trim().is_empty() || v.len() > MAX_ENTRY_BYTES)
    {
        return Err(OrchestratorError::invalid(format!(
            "{name} takes at most {MAX_LIST_ENTRIES} non-empty entries of {MAX_ENTRY_BYTES} bytes"
        )));
    }
    Ok(())
}

fn check_text(name: &str, value: Option<&str>) -> Result<()> {
    match value {
        Some(v) if v.trim().is_empty() || v.len() > MAX_TEXT_BYTES => Err(
            OrchestratorError::invalid(format!("{name} must be non-empty and at most 4 KiB")),
        ),
        _ => Ok(()),
    }
}

/// Bound every field before it is stored or reaches a prompt.
pub fn validate_settings(settings: &ProfileSettings) -> Result<()> {
    let name = settings.display_name.trim();
    if name.is_empty() || name.chars().count() > MAX_DISPLAY_NAME_CHARS {
        return Err(OrchestratorError::invalid(
            "display_name must be 1-80 characters",
        ));
    }
    if let Some(section) = settings.section.as_deref()
        && (section.trim().is_empty()
            || section.trim() != section
            || section.chars().count() > MAX_SECTION_CHARS)
    {
        return Err(OrchestratorError::invalid(
            "section must be 1-40 characters with no outer spaces",
        ));
    }
    if let Some(about) = settings.about.as_deref()
        && (about.trim().is_empty()
            || about.trim() != about
            || about.contains(['\n', '\r'])
            || about.chars().count() > MAX_ABOUT_CHARS)
    {
        return Err(OrchestratorError::invalid(
            "about must be one line of 1-160 characters with no outer spaces",
        ));
    }
    if settings.soul.len() > MAX_SOUL_BYTES {
        return Err(OrchestratorError::invalid("soul is limited to 24 KiB"));
    }
    if let Some(list) = &settings.allowed_capabilities {
        check_list("allowed_capabilities", list)?;
        for id in list {
            CapabilityId::new(id.as_str()).map_err(|reason| {
                OrchestratorError::invalid(format!("allowed_capabilities: {reason}"))
            })?;
        }
    }
    check_list("hidden_skills", &settings.hidden_skills)?;
    if let Some(list) = &settings.enabled_mcp_servers {
        check_list("enabled_mcp_servers", list)?;
    }
    check_text("default_provider", settings.default_provider.as_deref())?;
    check_text("default_model", settings.default_model.as_deref())?;
    check_text("working_folder", settings.working_folder.as_deref())?;
    if let Some(folder) = settings.working_folder.as_deref()
        && !(std::path::Path::new(folder).has_root() || folder.starts_with("~/"))
    {
        return Err(OrchestratorError::invalid(
            "working_folder must be an absolute path or start with ~/",
        ));
    }
    if let Some(memory) = &settings.supermemory {
        check_text("supermemory.container", Some(&memory.container))?;
        check_list("supermemory.read_containers", &memory.read_containers)?;
        if memory
            .instructions
            .as_deref()
            .is_some_and(|v| v.len() > MAX_TEXT_BYTES)
        {
            return Err(OrchestratorError::invalid(
                "supermemory.instructions is limited to 4 KiB",
            ));
        }
    }
    Ok(())
}

/// The profiles of an owner (`?1`, `?2`), or only profile `?3`, with the last
/// use and number of their threads. The threads are walked once and grouped,
/// not once more for every profile: this runs on each read of the app.
pub(crate) fn profile_select(only_one: bool) -> String {
    let (threads_of, profile) = if only_one {
        (
            " AND COALESCE(profile_id, 'default') = ?3",
            " AND p.profile_id = ?3",
        )
    } else {
        ("", "")
    };
    format!(
        "SELECT p.profile_id, p.settings, p.created_at, p.updated_at, \
         t.last_used_at, COALESCE(t.threads, 0) \
         FROM orch_profiles p LEFT JOIN ( \
           SELECT COALESCE(profile_id, 'default') AS profile_id, \
             MAX(COALESCE(last_user_at, created_at)) AS last_used_at, COUNT(*) AS threads \
           FROM orch_threads WHERE tenant_id = ?1 AND user_id = ?2{threads_of} GROUP BY 1 \
         ) t ON t.profile_id = p.profile_id \
         WHERE p.tenant_id = ?1 AND p.user_id = ?2{profile}"
    )
}

fn profile_row(row: &libsql::Row) -> Result<ProfileRecord> {
    let mut c = Cols::new(row);
    Ok(ProfileRecord {
        profile_id: ProfileId::new(c.text()?)?,
        settings: serde_json::from_str(&c.text()?)?,
        created_at: c.int()?,
        updated_at: c.int()?,
        last_used_at: c.oint()?,
        thread_count: c.int()?.max(0) as u64,
    })
}

/// Most recently used first; never-used profiles after, by name.
fn sort_by_last_use(list: &mut [ProfileRecord]) {
    list.sort_by(|a, b| {
        b.last_used_at.cmp(&a.last_used_at).then_with(|| {
            a.settings
                .display_name
                .to_lowercase()
                .cmp(&b.settings.display_name.to_lowercase())
        })
    });
}

fn owner_params(owner: &ProfileOwner) -> Vec<libsql::Value> {
    vec![s(owner.tenant_id.as_str()), s(owner.user_id.as_str())]
}

impl Store {
    /// Active profiles of `owner`, most recently used first. Creates the
    /// default profile on first read.
    pub async fn profiles(&self, owner: &ProfileOwner) -> Result<Vec<ProfileRecord>> {
        self.ensure_default_profile(owner).await?;
        let mut params = owner_params(owner);
        params.push(s(NOVA_PROFILE_ID));
        let mut list = self
            .rows(
                &format!(
                    "{} AND p.archived_at IS NULL AND p.profile_id != ?3",
                    profile_select(false)
                ),
                params,
                profile_row,
            )
            .await?;
        sort_by_last_use(&mut list);
        Ok(list)
    }

    /// One profile, archived ones included when `include_archived`. Read-only:
    /// the default row appears after [`Self::ensure_default_profile`].
    pub async fn profile(
        &self,
        owner: &ProfileOwner,
        id: &ProfileId,
        include_archived: bool,
    ) -> Result<Option<ProfileRecord>> {
        let mut params = owner_params(owner);
        params.push(s(id.as_str()));
        let archived = if include_archived {
            ""
        } else {
            " AND p.archived_at IS NULL"
        };
        self.row(
            &format!("{}{archived}", profile_select(true)),
            params,
            profile_row,
        )
        .await
    }

    /// Every read of the profiles comes through here, so it takes the one
    /// writer only when the row is missing.
    pub async fn ensure_default_profile(&self, owner: &ProfileOwner) -> Result<()> {
        let mut params = owner_params(owner);
        params.push(s(DEFAULT_PROFILE_ID));
        let present = self
            .row(
                "SELECT 1 FROM orch_profiles \
                 WHERE tenant_id = ?1 AND user_id = ?2 AND profile_id = ?3",
                params,
                |r| Cols::new(r).int(),
            )
            .await?;
        if present.is_some() {
            return Ok(());
        }
        let settings = ProfileSettings {
            display_name: "Default".to_string(),
            ..ProfileSettings::default()
        };
        self.insert_built_in(owner, DEFAULT_PROFILE_ID, &settings)
            .await
    }

    /// Ensure the hidden built-in `nova` profile exists for `owner` with its
    /// locked-down capability allowlist and AskFirst approval mode.
    pub async fn ensure_nova_profile(&self, owner: &ProfileOwner) -> Result<ProfileRecord> {
        let id = ProfileId::new(NOVA_PROFILE_ID)?;
        if let Some(nova) = self.profile(owner, &id, false).await? {
            return Ok(nova);
        }
        self.insert_built_in(owner, NOVA_PROFILE_ID, &nova_settings())
            .await?;
        self.require_profile(owner, &id).await
    }

    /// Callers that find the row missing at the same time may all come here:
    /// the first one's row stays.
    async fn insert_built_in(
        &self,
        owner: &ProfileOwner,
        id: &str,
        settings: &ProfileSettings,
    ) -> Result<()> {
        let now = now_ms();
        let mut params = owner_params(owner);
        params.extend([
            s(id),
            s(serde_json::to_string(settings)?),
            now.into(),
            now.into(),
        ]);
        self.exec(
            "INSERT OR IGNORE INTO orch_profiles \
             (tenant_id, user_id, profile_id, settings, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params,
        )
        .await?;
        Ok(())
    }

    /// Put every Nova made by an earlier version on this one's settings:
    /// nobody edits that profile, so its prompt and tools are the app's.
    pub(crate) async fn refresh_nova_profiles(&self) -> Result<()> {
        self.exec(
            "UPDATE orch_profiles SET settings = ?2, updated_at = ?3 \
             WHERE profile_id = ?1 AND settings <> ?2",
            vec![
                s(NOVA_PROFILE_ID),
                s(serde_json::to_string(&nova_settings())?),
                now_ms().into(),
            ],
        )
        .await?;
        Ok(())
    }

    /// Create a profile. An archived profile with the same id comes back
    /// with the new settings; an active one is a conflict.
    pub async fn create_profile(
        &self,
        owner: &ProfileOwner,
        id: &ProfileId,
        settings: &ProfileSettings,
    ) -> Result<ProfileRecord> {
        self.insert_profile(owner, id, settings, true).await
    }

    /// Create a profile whose id no profile has ever had: an archived one
    /// is a conflict too, so it never comes back with these settings.
    pub async fn create_new_profile(
        &self,
        owner: &ProfileOwner,
        id: &ProfileId,
        settings: &ProfileSettings,
    ) -> Result<ProfileRecord> {
        self.insert_profile(owner, id, settings, false).await
    }

    async fn insert_profile(
        &self,
        owner: &ProfileOwner,
        id: &ProfileId,
        settings: &ProfileSettings,
        revive_archived: bool,
    ) -> Result<ProfileRecord> {
        validate_settings(settings)?;
        let now = now_ms();
        let mut params = owner_params(owner);
        params.extend([
            s(id.as_str()),
            s(serde_json::to_string(settings)?),
            now.into(),
        ]);
        let sql = if revive_archived {
            "INSERT INTO orch_profiles \
             (tenant_id, user_id, profile_id, settings, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?5) \
             ON CONFLICT (tenant_id, user_id, profile_id) DO UPDATE SET \
             settings = excluded.settings, updated_at = excluded.updated_at, archived_at = NULL \
             WHERE orch_profiles.archived_at IS NOT NULL"
        } else {
            "INSERT INTO orch_profiles \
             (tenant_id, user_id, profile_id, settings, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?5) \
             ON CONFLICT (tenant_id, user_id, profile_id) DO NOTHING"
        };
        let written = self.exec(sql, params).await?;
        if written == 0 {
            return Err(OrchestratorError::request(
                "profile_exists",
                format!("A profile with id '{id}' already exists."),
            ));
        }
        self.require_profile(owner, id).await
    }

    pub async fn update_profile(
        &self,
        owner: &ProfileOwner,
        id: &ProfileId,
        settings: &ProfileSettings,
    ) -> Result<ProfileRecord> {
        validate_settings(settings)?;
        self.ensure_default_profile(owner).await?;
        let mut params = owner_params(owner);
        params.extend([
            s(id.as_str()),
            s(serde_json::to_string(settings)?),
            now_ms().into(),
        ]);
        let written = self
            .exec(
                "UPDATE orch_profiles SET settings = ?4, updated_at = ?5 \
                 WHERE tenant_id = ?1 AND user_id = ?2 AND profile_id = ?3 AND archived_at IS NULL",
                params,
            )
            .await?;
        if written == 0 {
            return Err(profile_not_found(id));
        }
        self.require_profile(owner, id).await
    }

    /// Archive a profile. The default and built-in Nova profiles stay.
    pub async fn archive_profile(&self, owner: &ProfileOwner, id: &ProfileId) -> Result<()> {
        if id.as_str() == DEFAULT_PROFILE_ID || id.as_str() == NOVA_PROFILE_ID {
            return Err(OrchestratorError::request(
                "profile_protected",
                "This built-in profile cannot be deleted.",
            ));
        }
        let mut params = owner_params(owner);
        params.extend([s(id.as_str()), now_ms().into()]);
        let written = self
            .exec(
                "UPDATE orch_profiles SET archived_at = ?4, updated_at = ?4 \
                 WHERE tenant_id = ?1 AND user_id = ?2 AND profile_id = ?3 AND archived_at IS NULL",
                params,
            )
            .await?;
        if written == 0 {
            return Err(profile_not_found(id));
        }
        Ok(())
    }

    /// Assign a profile to a thread that has none yet. A thread keeps its
    /// profile for life, so an assigned thread is left alone (`false`).
    pub async fn set_thread_profile(&self, thread: &ThreadId, id: &ProfileId) -> Result<bool> {
        let written = self
            .exec(
                "UPDATE orch_threads SET profile_id = ?2, updated_at = ?3 \
                 WHERE thread_id = ?1 AND profile_id IS NULL",
                vec![s(thread.as_str()), s(id.as_str()), now_ms().into()],
            )
            .await?;
        Ok(written > 0)
    }

    /// Whether `thread` runs on "Full access", as the composer pill shows
    /// it: its profile's approval mode, or the global auto-approve switch
    /// for a profile that follows it. Unregistered threads and unreadable
    /// rows ask. Read per call, so a switch reaches the next tool call.
    pub async fn thread_full_access(&self, thread: &ThreadId) -> bool {
        match self.full_access_lookup(thread).await {
            Ok(full) => full,
            Err(error) => {
                tracing::debug!(%error, "profile approval mode unreadable; asking");
                false
            }
        }
    }

    async fn full_access_lookup(&self, thread: &ThreadId) -> Result<bool> {
        let Some(record) = self.thread(thread).await? else {
            return Ok(false);
        };
        // Read-only peer links never run unasked; `Operate` and `Full` links
        // follow the thread's profile rules directly (e.g. Default = Full access).
        if let Some(origin) = self.link_origin(thread).await?
            && origin.access
                < ironclaw_product_contracts::environment_access::PeerLinkAccess::Operate
        {
            return Ok(false);
        }
        // Projects Nova started before it acted at the person's own access
        // keep asking. A project it starts now runs on the person's word, at
        // its profile's mode, like one they start themselves.
        if self.is_nova_origin(thread).await? {
            return Ok(false);
        }
        let mode = self
            .thread_profile(thread)
            .await?
            .and_then(|profile| profile.settings.approval_mode);
        if mode.is_some() {
            return Ok(ApprovalMode::resolve_auto_approve(mode, false));
        }
        Ok(match self.global_auto_approve.get() {
            Some(global) => global.enabled(&ProfileOwner::from(&record.scope)).await,
            None => false,
        })
    }

    /// Wire the global auto-approve reader (first call wins).
    pub fn set_global_auto_approve(&self, reader: std::sync::Arc<dyn GlobalAutoApprove>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "first call wins: composition wires one reader per process"
        )]
        let _ = self.global_auto_approve.set(reader);
    }

    /// The profile a thread runs as: its own (even when archived), else the
    /// owner's default. `None` when the thread is not registered.
    pub async fn thread_profile(&self, thread: &ThreadId) -> Result<Option<ProfileRecord>> {
        let Some(record) = self.thread(thread).await? else {
            return Ok(None);
        };
        let owner = ProfileOwner::from(&record.scope);
        let id = match record.profile_id {
            Some(id) => id,
            None => default_profile_id()?,
        };
        let mut profile = self.profile(&owner, &id, true).await?;
        // Read-only peer links never run unasked; `Operate` and `Full` links
        // honor the profile's own approval_mode directly.
        if let Some(origin) = self.link_origin(thread).await?
            && origin.access
                < ironclaw_product_contracts::environment_access::PeerLinkAccess::Operate
            && let Some(p) = profile.as_mut()
        {
            p.settings.approval_mode =
                Some(ironclaw_product_contracts::profiles::ApprovalMode::AskFirst);
        }
        Ok(profile)
    }

    async fn require_profile(&self, owner: &ProfileOwner, id: &ProfileId) -> Result<ProfileRecord> {
        self.profile(owner, id, false)
            .await?
            .ok_or_else(|| OrchestratorError::Store("profile row vanished after write".into()))
    }

    /// All profiles of `owner` (active and archived) in canonical `profile_id`
    /// order, for configuration sync export. Ensures the default profile row
    /// exists first.
    pub async fn list_profiles_for_sync(
        &self,
        owner: &ProfileOwner,
    ) -> Result<Vec<ProfileSyncRecord>> {
        self.ensure_default_profile(owner).await?;
        self.rows(
            "SELECT profile_id, settings, created_at, updated_at, archived_at \
             FROM orch_profiles \
             WHERE tenant_id = ?1 AND user_id = ?2 \
             ORDER BY profile_id ASC",
            owner_params(owner),
            profile_sync_row,
        )
        .await
    }

    /// Atomically upsert a batch of synced profiles for `owner` inside one
    /// database transaction.
    ///
    /// Rules:
    /// - Validates every incoming record before starting the transaction.
    /// - Existing profiles whose `settings` and archived state already match
    ///   are left untouched (`skipped_unchanged`).
    /// - Conflicts are resolved with incoming (source) winning.
    /// - Profiles that exist only on the target are preserved untouched.
    /// - Archiving `default` is rejected.
    pub async fn apply_profiles_sync(
        &self,
        owner: &ProfileOwner,
        incoming: &[ProfileSyncRecord],
    ) -> Result<ProfileSyncApplyCounts> {
        let mut seen = std::collections::HashSet::with_capacity(incoming.len());
        for item in incoming {
            parse_profile_slug(item.profile_id.as_str())?;
            if !seen.insert(item.profile_id.as_str()) {
                return Err(OrchestratorError::invalid(format!(
                    "duplicate profile_id '{}' in sync payload",
                    item.profile_id
                )));
            }
            if item.profile_id.as_str() == DEFAULT_PROFILE_ID && item.archived_at.is_some() {
                return Err(OrchestratorError::request(
                    "profile_protected",
                    "The default profile cannot be archived.",
                ));
            }
            validate_settings(&item.settings)?;
        }

        self.ensure_default_profile(owner).await?;
        let existing_rows = self.list_profiles_for_sync(owner).await?;
        let existing_by_id: std::collections::HashMap<&str, &ProfileSyncRecord> = existing_rows
            .iter()
            .map(|row| (row.profile_id.as_str(), row))
            .collect();

        let now = now_ms();
        let mut statements = Vec::new();
        let mut counts = ProfileSyncApplyCounts::default();

        for item in incoming {
            if let Some(current) = existing_by_id.get(item.profile_id.as_str())
                && current.settings == item.settings
                && current.archived_at.is_some() == item.archived_at.is_some()
            {
                counts.skipped_unchanged += 1;
                continue;
            }
            let encoded = serde_json::to_string(&item.settings)?;
            let created_at = if item.created_at > 0 {
                item.created_at
            } else {
                now
            };
            let updated_at = if item.updated_at > 0 {
                item.updated_at
            } else {
                now
            };
            let archived_val: libsql::Value = match item.archived_at {
                Some(ts) => ts.into(),
                None => libsql::Value::Null,
            };
            let mut params = owner_params(owner);
            params.extend([
                s(item.profile_id.as_str()),
                s(encoded),
                created_at.into(),
                updated_at.into(),
                archived_val,
            ]);
            statements.push((
                "INSERT INTO orch_profiles \
                 (tenant_id, user_id, profile_id, settings, created_at, updated_at, archived_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT (tenant_id, user_id, profile_id) DO UPDATE SET \
                 settings = excluded.settings, \
                 updated_at = excluded.updated_at, \
                 archived_at = excluded.archived_at"
                    .to_string(),
                params,
            ));
            counts.applied += 1;
        }

        if !statements.is_empty() {
            self.tx(statements).await?;
        }
        Ok(counts)
    }
}

/// Raw profile row used by configuration sync (includes archived profiles and
/// omits derived `last_used_at` / `thread_count`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileSyncRecord {
    pub profile_id: ProfileId,
    pub settings: ProfileSettings,
    pub created_at: Millis,
    pub updated_at: Millis,
    pub archived_at: Option<Millis>,
}

/// Counts returned by [`Store::apply_profiles_sync`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProfileSyncApplyCounts {
    pub applied: u64,
    pub skipped_unchanged: u64,
}

fn profile_sync_row(row: &libsql::Row) -> Result<ProfileSyncRecord> {
    let mut c = Cols::new(row);
    Ok(ProfileSyncRecord {
        profile_id: ProfileId::new(c.text()?)?,
        settings: serde_json::from_str(&c.text()?)?,
        created_at: c.int()?,
        updated_at: c.int()?,
        archived_at: c.oint()?,
    })
}

pub fn profile_not_found(id: &ProfileId) -> OrchestratorError {
    OrchestratorError::not_found("profile_not_found", format!("No profile {id}."))
}
