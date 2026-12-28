//! `profiles` domain handler (`orch_profiles`).
//!
//! - Export normalizes `working_folder` to `$ZLO_HOME` / `$HOME` tokens (a
//!   Windows `C:\Users\<name>\…` folder too), and names the folder's git
//!   `origin`.
//! - Apply expands `$ZLO_HOME` / `$HOME` tokens to the target's folders,
//!   upserts by `profile_id` (source wins on conflict), preserves target-only
//!   profiles, and propagates archive (`archived_at`).
//! - The folder travels once, with the profile's arrival. From then on it is
//!   each computer's own, like a checkout's place: a later change to it stays
//!   where it was made, and no change to the profile moves it.
//! - A folder the target has nothing of is filled there: the checkout of the
//!   same repository that is already on it, else a clone from the origin,
//!   else (no origin, or it could not be cloned) a copy of the files
//!   (`profile_files`). A folder on a synced drive is found where that
//!   drive is (`places`).
//! - Canonical hash excludes the folder, volatile timestamps (`updated_at` / `created_at`)
//!   and derived fields (`last_used_at` / `thread_count`) so identical profile
//!   sets hash identically across macOS and Linux.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::ThreadScope;
use ironclaw_orchestrator::profiles::{
    ProfileOwner, ProfileSyncRecord, parse_profile_slug, validate_settings,
};
use ironclaw_product_contracts::config_sync::{
    ConfigSyncDomain, ConfigSyncDomainDigest, ConfigSyncDomainPayload, ProfileSyncItem,
    ProfilesDomainPayload,
};
use ironclaw_product_contracts::profiles::{DEFAULT_PROFILE_ID, ProfileSettings};

use std::collections::BTreeMap;

use super::places::{self, Place, is_bare, origin_url};
use super::stamps::{self, Ledger};
use super::{
    ConfigSyncContext, ConfigSyncDomainHandler, ConfigSyncError, DomainApplyResult,
    canonical_json_sha256,
};

const DOMAIN: ConfigSyncDomain = ConfigSyncDomain::Profiles;

pub struct ProfilesDomainHandler {
    engine: Arc<Engine>,
}

impl ProfilesDomainHandler {
    pub fn new(engine: Arc<Engine>) -> Self {
        Self { engine }
    }

    fn scope(ctx: &ConfigSyncContext) -> ThreadScope {
        ThreadScope {
            tenant_id: ctx.caller.tenant_id.clone(),
            user_id: ctx.caller.user_id.clone(),
            agent_id: ctx.caller.agent_id.clone(),
            project_id: ctx.caller.project_id.clone(),
        }
    }

    fn normalize_items(
        records: Vec<ProfileSyncRecord>,
        ctx: &ConfigSyncContext,
    ) -> (Vec<ProfileSyncItem>, Option<DateTime<Utc>>) {
        let rewrite = ctx.to_tokens_rewrite();
        let mut latest_ms: Option<i64> = None;
        let mut items: Vec<ProfileSyncItem> = records
            .into_iter()
            .map(|rec| {
                latest_ms = Some(latest_ms.map_or(rec.updated_at, |m| m.max(rec.updated_at)));
                let mut settings = rec.settings;
                if let Some(folder) = settings.working_folder.as_deref() {
                    settings.working_folder = Some(
                        windows_home_token(folder)
                            .unwrap_or_else(|| rewrite.rewrite_or_keep(folder)),
                    );
                }
                ProfileSyncItem {
                    profile_id: rec.profile_id.as_str().to_string(),
                    updated_at: rec.updated_at,
                    archived_at: rec.archived_at,
                    settings,
                    git_remote: None,
                }
            })
            .collect();
        items.sort_by(|a, b| a.profile_id.cmp(&b.profile_id));
        let updated_at = latest_ms.and_then(DateTime::<Utc>::from_timestamp_millis);
        (items, updated_at)
    }

    /// Each profile as an item (its settings and whether it is archived),
    /// and when the store says it last changed.
    fn as_items(
        items: &[ProfileSyncItem],
    ) -> (BTreeMap<String, serde_json::Value>, BTreeMap<String, i64>) {
        let values: BTreeMap<String, serde_json::Value> = items
            .iter()
            .map(|item| {
                let value = shared(item);
                (item.profile_id.clone(), value)
            })
            .collect();
        // The default profile as a new installation makes it.
        let stock = serde_json::json!({
            "archived": false,
            "settings": ProfileSettings {
                display_name: "Default".to_string(),
                ..ProfileSettings::default()
            },
        });
        let hints = items
            .iter()
            .map(|item| {
                let untouched = item.profile_id == DEFAULT_PROFILE_ID
                    && values.get(&item.profile_id) == Some(&stock);
                let at = if untouched {
                    stamps::STOCK
                } else {
                    item.updated_at
                };
                (item.profile_id.clone(), at)
            })
            .collect();
        (values, hints)
    }

    async fn local(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<
        (
            Vec<ProfileSyncItem>,
            BTreeMap<String, serde_json::Value>,
            Ledger,
        ),
        ConfigSyncError,
    > {
        let records = records_of(&self.engine, ctx).await?;
        let (items, _) = Self::normalize_items(records, ctx);
        let (values, hints) = Self::as_items(&items);
        let held = stamps::hashes(DOMAIN, &values)?;
        let ledger = Ledger::observed(ctx, DOMAIN, &held, &hints, false).await?;
        Ok((items, values, ledger))
    }

    fn hash_items(items: &[ProfileSyncItem]) -> Result<String, ConfigSyncError> {
        let canonical_rows: Vec<serde_json::Value> = items
            .iter()
            .map(|item| {
                let mut row = shared(item);
                row["profile_id"] = item.profile_id.clone().into();
                row
            })
            .collect();
        canonical_json_sha256(
            ConfigSyncDomain::Profiles,
            &serde_json::Value::Array(canonical_rows),
        )
    }
}

fn owner(ctx: &ConfigSyncContext) -> ProfileOwner {
    ProfileOwner {
        tenant_id: ctx.caller.tenant_id.clone(),
        user_id: ctx.caller.user_id.clone(),
    }
}

/// Every profile of the caller, archived ones too.
pub(super) async fn records_of(
    engine: &Engine,
    ctx: &ConfigSyncContext,
) -> Result<Vec<ProfileSyncRecord>, ConfigSyncError> {
    engine
        .store()
        .list_profiles_for_sync(&owner(ctx))
        .await
        .map_err(|error| ConfigSyncError::Store {
            domain: DOMAIN,
            reason: error.to_string(),
        })
}

/// Where a profile works on this computer.
pub(super) fn folder_of(ctx: &ConfigSyncContext, record: &ProfileSyncRecord) -> PathBuf {
    match record.settings.working_folder.as_deref() {
        Some(folder) => on_disk(ctx, folder),
        None => own_folder(ctx, record.profile_id.as_str()),
    }
}

/// The folder of a profile without a chosen one.
fn own_folder(ctx: &ConfigSyncContext, id: &str) -> PathBuf {
    Path::new(&ctx.home_dir).join(".ironclaw/profiles").join(id)
}

/// What the computers keep alike of a profile: all but its folder.
fn shared(item: &ProfileSyncItem) -> serde_json::Value {
    let settings = ProfileSettings {
        working_folder: None,
        ..item.settings.clone()
    };
    serde_json::json!({
        "archived": item.archived_at.is_some(),
        "settings": settings,
    })
}

#[async_trait]
impl ConfigSyncDomainHandler for ProfilesDomainHandler {
    fn domain(&self) -> ConfigSyncDomain {
        ConfigSyncDomain::Profiles
    }

    async fn manifest(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainDigest, ConfigSyncError> {
        let records = records_of(&self.engine, ctx).await?;
        let (items, updated_at) = Self::normalize_items(records, ctx);
        let hash = Self::hash_items(&items)?;
        Ok(ConfigSyncDomainDigest {
            hash,
            updated_at,
            item_count: items.len() as u64,
        })
    }

    async fn export(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainPayload, ConfigSyncError> {
        let (mut items, _, mut ledger) = self.local(ctx).await?;
        ledger.save(ctx).await?;
        for item in &mut items {
            if let Some(folder) = item.settings.working_folder.as_deref() {
                item.git_remote = origin_url(&on_disk(ctx, folder));
            }
        }
        let hash = Self::hash_items(&items)?;
        Ok(ConfigSyncDomainPayload::Profiles(ProfilesDomainPayload {
            hash,
            items,
            stamps: ledger.stamps(),
        }))
    }

    fn validate(&self, payload: &ConfigSyncDomainPayload) -> Result<(), ConfigSyncError> {
        let ConfigSyncDomainPayload::Profiles(p) = payload else {
            return Err(ConfigSyncError::validation(
                "profiles",
                "expected profiles payload",
            ));
        };
        let mut seen = std::collections::HashSet::with_capacity(p.items.len());
        for item in &p.items {
            parse_profile_slug(&item.profile_id).map_err(|error| {
                ConfigSyncError::validation("profiles.items", error.to_string())
            })?;
            if !seen.insert(item.profile_id.as_str()) {
                return Err(ConfigSyncError::validation(
                    "profiles.items",
                    format!("duplicate profile_id `{}`", item.profile_id),
                ));
            }
            if item.profile_id == DEFAULT_PROFILE_ID && item.archived_at.is_some() {
                return Err(ConfigSyncError::validation(
                    "profiles.items",
                    "the default profile cannot be archived",
                ));
            }
            // Temporarily expand `$HOME`/`$ZLO_HOME` to a dummy absolute prefix
            // so `validate_settings`'s path check validates normalized tokens.
            let mut probe_settings = item.settings.clone();
            if let Some(folder) = probe_settings.working_folder.as_deref() {
                let probe_rewrite =
                    ironclaw_config::HomePathRewrite::from_tokens("/zlo-home", "/home-dir");
                probe_settings.working_folder = expanded(&probe_rewrite, folder);
            }
            validate_settings(&probe_settings).map_err(|error| {
                ConfigSyncError::validation(
                    format!("profiles.items.{}", item.profile_id),
                    error.to_string(),
                )
            })?;
        }
        Ok(())
    }

    async fn apply(
        &self,
        ctx: &ConfigSyncContext,
        payload: &ConfigSyncDomainPayload,
    ) -> Result<DomainApplyResult, ConfigSyncError> {
        let ConfigSyncDomainPayload::Profiles(p) = payload else {
            return Err(ConfigSyncError::validation(
                "profiles",
                "expected profiles payload",
            ));
        };
        let owner = owner(ctx);
        let (held, local, mut ledger) = self.local(ctx).await?;
        let (incoming, _) = Self::as_items(&p.items);
        let merge = stamps::merge(&mut ledger, &local, &incoming, &p.stamps)?;
        if merge.changes.is_empty() {
            ledger.save(ctx).await?;
            return Ok(DomainApplyResult::unchanged(p.items.len() as u64));
        }
        stamps::keep_replaced(ctx, DOMAIN, &merge.replaced).await?;
        let mut records = Vec::with_capacity(merge.changes.len());
        // One entry per folder: two profiles on one repo fill it once.
        let mut folders = BTreeMap::<PathBuf, (String, Option<String>)>::new();
        let mut warnings = Vec::new();
        for item in p
            .items
            .iter()
            .filter(|item| merge.changes.contains_key(&item.profile_id))
        {
            let profile_id = parse_profile_slug(&item.profile_id).map_err(|error| {
                ConfigSyncError::validation("profiles.items", error.to_string())
            })?;
            let here = held
                .iter()
                .find(|h| h.profile_id == item.profile_id && h.archived_at.is_none());
            let own = here.and_then(|h| h.settings.working_folder.as_deref());
            let mut settings = item.settings.clone();
            if let Some(own) = own {
                settings.working_folder = Some(ctx.from_tokens_rewrite().rewrite_or_keep(own));
            } else if item.archived_at.is_none()
                && let Some(folder) = settings.working_folder.as_deref()
            {
                let arrival = arrive(ctx, folder, item.git_remote.clone()).await?;
                if arrival.drive == Some(false) {
                    warnings.push(format!(
                        "{} works in a synced drive that is not on {}: set the drive up there, or choose another folder for the profile",
                        settings.display_name, ctx.here
                    ));
                }
                if let Some(folder) = arrival.folder.as_deref()
                    && arrival.drive.is_none()
                {
                    folders
                        .entry(on_disk(ctx, folder))
                        .or_insert_with(|| (item.profile_id.clone(), None))
                        .1 = item.git_remote.clone();
                }
                settings.working_folder = arrival.folder;
            }
            if here.is_none() && item.archived_at.is_none() && settings.working_folder.is_none() {
                folders.insert(
                    own_folder(ctx, &item.profile_id),
                    (item.profile_id.clone(), None),
                );
            }
            records.push(ProfileSyncRecord {
                profile_id,
                settings,
                created_at: item.updated_at,
                updated_at: item.updated_at,
                archived_at: item.archived_at,
            });
        }

        let counts = self
            .engine
            .store()
            .apply_profiles_sync(&owner, &records)
            .await
            .map_err(|error| ConfigSyncError::Store {
                domain: ConfigSyncDomain::Profiles,
                reason: error.to_string(),
            })?;

        ledger.save(ctx).await?;
        for (path, (id, remote)) in folders {
            prepare_folder(ctx, id, path, remote).await?;
        }
        if counts.applied == 0 {
            return Ok(DomainApplyResult::unchanged(counts.skipped_unchanged));
        }
        let mut result = DomainApplyResult::applied(counts.applied, counts.skipped_unchanged);
        result.outcome.warnings = warnings;
        // The default model that arrived is used here only once its
        // provider is signed in; until then threads take this computer's.
        if let Some(default) = records
            .iter()
            .find(|record| record.profile_id.as_str() == DEFAULT_PROFILE_ID)
            && let Some(provider) = self
                .engine
                .signed_out_provider(&default.settings, &Self::scope(ctx))
                .await
        {
            result.outcome.warnings.push(format!(
                "the default model runs on {provider}, which is not signed in on {}: sign in there to use it (until then threads there keep their own default)",
                ctx.here
            ));
        }
        Ok(result)
    }
}

/// Where an arriving profile works here.
struct Arrival {
    folder: Option<String>,
    drive: Option<bool>,
}

/// The place on this computer of the folder a profile arrived with; the
/// checkout of its repository that is already here when that place is empty.
async fn arrive(
    ctx: &ConfigSyncContext,
    folder: &str,
    remote: Option<String>,
) -> Result<Arrival, ConfigSyncError> {
    let ctx = ctx.clone();
    let folder = windows_home_token(folder).unwrap_or_else(|| folder.to_string());
    tokio::task::spawn_blocking(move || {
        let home = Path::new(&ctx.home_dir);
        if let Some(Place { folder, drive }) =
            places::here(&folder, home, cfg!(target_os = "macos"))
        {
            return Arrival {
                folder: Some(folder),
                drive,
            };
        }
        let folder = expanded(&ctx.from_tokens_rewrite(), &folder);
        let there = folder
            .as_deref()
            .is_some_and(|f| !is_bare(&on_disk(&ctx, f)));
        let checkout = remote
            .filter(|_| !there)
            .and_then(|remote| places::checkout_of(&remote, home))
            .map(|path| path.display().to_string());
        Arrival {
            folder: checkout.or(folder),
            drive: None,
        }
    })
    .await
    .map_err(|error| ConfigSyncError::Unavailable {
        reason: error.to_string(),
    })
}

/// `folder` on this computer: tokens expanded, and a Windows home folder
/// taken as the same folder under this computer's home. A Windows folder
/// outside the home has no place here: the profile arrives without one
/// (its default folder) instead of failing the whole snapshot.
fn expanded(expand: &ironclaw_config::HomePathRewrite, folder: &str) -> Option<String> {
    match windows_home_token(folder) {
        Some(portable) => Some(expand.rewrite_or_keep(&portable)),
        None if is_windows_path(folder) => None,
        None => Some(expand.rewrite_or_keep(folder)),
    }
}

fn is_windows_path(folder: &str) -> bool {
    let bytes = folder.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// How long a profile folder's clone may take before it is given up.
const CLONE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// A folder under a Windows user's home (`C:\Users\<name>\Dev\x`) as the
/// same folder under `$HOME` (`$HOME/Dev/x`).
fn windows_home_token(folder: &str) -> Option<String> {
    let bytes = folder.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || !matches!(bytes[2], b'\\' | b'/')
    {
        return None;
    }
    let mut parts = folder
        .get(3..)?
        .split(['\\', '/'])
        .filter(|p| !p.is_empty());
    if !parts.next()?.eq_ignore_ascii_case("users") {
        return None;
    }
    parts.next()?;
    let rest: Vec<&str> = parts.collect();
    let home = ironclaw_config::USER_HOME_TOKEN;
    Some(if rest.is_empty() {
        home.to_string()
    } else {
        format!("{home}/{}", rest.join("/"))
    })
}

/// Where a stored folder (absolute, `~/…`, or tokens) is on this computer.
fn on_disk(ctx: &ConfigSyncContext, folder: &str) -> PathBuf {
    let folder = ctx.from_tokens_rewrite().rewrite_or_keep(folder);
    match folder.strip_prefix("~/") {
        Some(rest) => Path::new(&ctx.home_dir).join(rest),
        None => PathBuf::from(folder),
    }
}

/// Remotes git clones without running anything of the sender's choosing
/// (never `ext::` and its kind).
fn cloneable(remote: &str) -> bool {
    ["https://", "ssh://", "file://"]
        .iter()
        .any(|scheme| remote.starts_with(scheme))
        || (remote.starts_with("git@") && remote.contains(':'))
}

/// Fill a profile's folder this computer has nothing in: a clone of
/// `remote`, in the background (nothing waits on it), and where there is
/// none or it cannot be cloned (a private repository, not signed in here
/// yet) the files as the other computer has them, with the next pass.
async fn prepare_folder(
    ctx: &ConfigSyncContext,
    id: String,
    path: PathBuf,
    remote: Option<String>,
) -> Result<(), ConfigSyncError> {
    if !is_bare(&path) {
        return Ok(());
    }
    let Some(remote) = remote.filter(|r| cloneable(r)) else {
        return copy_later(ctx, &id, &path).await;
    };
    let ctx = ctx.clone();
    // Cloned aside, so one cut short is never taken for the folder.
    let aside = super::profile_files::cloning(&ctx, &id).await?;
    tokio::spawn(async move {
        if clone(&remote, &aside).await {
            match super::profile_files::cloned(&ctx, &id, aside, path.clone()).await {
                Ok(()) => return,
                Err(error) => tracing::debug!(%error, "config sync: clone not moved to its folder"),
            }
        }
        if let Err(error) = copy_later(&ctx, &id, &path).await {
            tracing::debug!(%error, "config sync: profile folder not asked for");
        }
    });
    Ok(())
}

async fn copy_later(ctx: &ConfigSyncContext, id: &str, path: &Path) -> Result<(), ConfigSyncError> {
    if let Err(error) = tokio::fs::create_dir_all(path).await {
        tracing::debug!(%error, path = %path.display(), "config sync: profile folder not made");
        return Ok(());
    }
    super::profile_files::wait_for(ctx, id).await
}

/// Clone `remote` to `path`; whether it is there now.
async fn clone(remote: &str, path: &Path) -> bool {
    if let Some(parent) = path.parent()
        && let Err(error) = tokio::fs::create_dir_all(parent).await
    {
        tracing::debug!(%error, path = %path.display(), "config sync: profile folder not made");
        return false;
    }
    // Nothing may prompt: no terminal, no askpass, ssh in batch mode
    // (a fresh computer has not accepted the host key yet).
    let mut clone = tokio::process::Command::new("git");
    clone
        .args(["clone", "--quiet", "--"])
        .arg(remote)
        .arg(path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env(
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o ConnectTimeout=15 -o StrictHostKeyChecking=accept-new",
        )
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(CLONE_TIMEOUT, clone.status()).await {
        Ok(Ok(status)) if status.success() => return true,
        Ok(Ok(status)) => tracing::debug!(%status, "config sync: profile folder not cloned"),
        Ok(Err(error)) => tracing::debug!(%error, "config sync: profile folder not cloned"),
        Err(_) => tracing::debug!("config sync: profile folder clone timed out"),
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_windows_home_folder_is_the_same_folder_under_home() {
        assert_eq!(
            windows_home_token(r"C:\Users\ana\Dev\CyberZen").as_deref(),
            Some("$HOME/Dev/CyberZen")
        );
        assert_eq!(
            windows_home_token(r"d:/users/Ana/").as_deref(),
            Some("$HOME")
        );
        assert_eq!(windows_home_token(r"C:\dev\CyberZen"), None);
        assert_eq!(windows_home_token("/Users/ana/Dev"), None);
        let expand = ironclaw_config::HomePathRewrite::from_tokens("/home/b/.zlo", "/home/b");
        assert_eq!(
            expanded(&expand, r"C:\Users\ana\Dev\x y").as_deref(),
            Some("/home/b/Dev/x y")
        );
        // A Windows folder outside the home arrives as no folder, so the
        // profile still validates and the rest of the snapshot lands.
        assert_eq!(expanded(&expand, r"C:\dev\CyberZen"), None);
        assert_eq!(
            expanded(&expand, "$HOME/Dev/x").as_deref(),
            Some("/home/b/Dev/x")
        );
    }

    #[test]
    fn only_plain_remotes_are_cloned() {
        assert!(cloneable("https://github.com/a/b.git"));
        assert!(cloneable("git@github.com:a/b.git"));
        assert!(!cloneable("ext::sh -c touch% /tmp/x"));
        assert!(!cloneable("-uhttps://x"));
    }
}
