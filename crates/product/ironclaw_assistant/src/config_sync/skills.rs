//! `skills` domain handler: the person's own skills, whole bundles
//! (`SKILL.md`, scripts, references), through the skill management port.
//!
//! Both ways: a skill that differs is replaced as a whole by the side whose
//! copy changed last (`stamps`), the replaced bundle kept in the sync notes;
//! one the receiver lacks is created. A skill removed on one computer comes
//! back from the other (removal does not travel). System skills ship with
//! the build and are never carried.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_product_contracts::config_sync::{
    ConfigSyncDomain, ConfigSyncDomainDigest, ConfigSyncDomainPayload,
};
use ironclaw_skills::{ManagedSkillSource, ScopedSkillManagementError, ScopedSkillManagementPort};

use super::stamps::{Decision, Ledger};
use super::{
    ConfigSyncContext, ConfigSyncDomainHandler, ConfigSyncError, DomainApplyResult, items,
};
use crate::skills_product_service::caller_skill_scope;

const DOMAIN: ConfigSyncDomain = ConfigSyncDomain::Skills;

/// Skill names to bundle digests, and the skills held back.
type Index = (BTreeMap<String, String>, Vec<String>);

pub struct SkillsDomainHandler {
    skills: Arc<ScopedSkillManagementPort>,
    /// Where a skill's bundle is copied before a pass replaces it.
    notes: Arc<dyn super::notes::SyncNotes>,
    index_ttl: Duration,
    /// The last index per caller (tenant, user), while it is fresh: a
    /// manifest check answers from it instead of reading every bundle.
    /// Export and apply always read afresh (and refresh it).
    cached: Mutex<Option<(Instant, String, Index)>>,
}

impl SkillsDomainHandler {
    pub fn new(
        skills: Arc<ScopedSkillManagementPort>,
        notes: Arc<dyn super::notes::SyncNotes>,
    ) -> Self {
        Self {
            skills,
            notes,
            index_ttl: super::memory::INDEX_TTL,
            cached: Mutex::new(None),
        }
    }

    /// Tests: read bundles on every manifest.
    pub fn with_index_ttl(mut self, ttl: Duration) -> Self {
        self.index_ttl = ttl;
        self
    }

    fn who(ctx: &ConfigSyncContext) -> String {
        format!(
            "{}/{}",
            ctx.caller.tenant_id.as_str(),
            ctx.caller.user_id.as_str()
        )
    }

    /// [`Self::index`] for `ctx`'s caller; `fresh: false` answers from a
    /// recent read.
    async fn index_for(
        &self,
        ctx: &ConfigSyncContext,
        fresh: bool,
    ) -> Result<Index, ConfigSyncError> {
        let who = Self::who(ctx);
        if !fresh
            && let Some((at, whose, index)) = self
                .cached
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
            && *whose == who
            && at.elapsed() < self.index_ttl
        {
            return Ok(index.clone());
        }
        let index = self.index(&caller_skill_scope(ctx.caller.clone())).await?;
        *self.cached.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((Instant::now(), who, index.clone()));
        Ok(index)
    }

    /// The person's skills here: name to bundle digest, and the skills
    /// held back because a file in them is a key or holds a secret.
    async fn index(
        &self,
        scope: &ResourceScope,
    ) -> Result<(BTreeMap<String, String>, Vec<String>), ConfigSyncError> {
        let mut out = BTreeMap::new();
        let mut held_back = Vec::new();
        for skill in self
            .skills
            .list_for_scope(scope.clone())
            .await
            .map_err(store_error)?
        {
            if skill.source == ManagedSkillSource::System {
                continue;
            }
            // A skill that cannot be read whole (its folder and its
            // manifest disagree on its name, or it went away) is left out;
            // the others still sync.
            let files = match self
                .skills
                .export_bundle_for_scope(scope.clone(), &skill.name)
                .await
            {
                Ok(files) => files,
                Err(error) => {
                    tracing::debug!(skill = %skill.name, %error, "config sync: skill not read");
                    continue;
                }
            };
            if let Some(path) = keeps_a_secret(&files) {
                held_back.push(format!(
                    "{} (`{path}` is a key or holds a secret)",
                    skill.name
                ));
                continue;
            }
            out.insert(skill.name, items::files_hash(&files));
        }
        Ok((out, held_back))
    }
}

/// Copies a skill's bundle to the sync records just before it is replaced:
/// the source's bundle takes its place whole, files only this one had
/// included. Create-only, named by the bundle's own digest, so the same
/// bundle is kept once.
struct KeepInNotes<'a> {
    notes: &'a dyn super::notes::SyncNotes,
    ctx: &'a ConfigSyncContext,
}

#[async_trait]
impl ironclaw_skills::ReplacedBundleKeeper for KeepInNotes<'_> {
    async fn keep(&self, skill_name: &str, files: &[(String, Vec<u8>)]) -> Result<(), String> {
        let short: String = items::files_hash(files)
            .trim_start_matches("sha256:")
            .chars()
            .take(16)
            .collect();
        let copy = serde_json::to_vec(&items::encode(files.to_vec()))
            .map_err(|error| error.to_string())?;
        let path = [
            "skill-backups",
            self.ctx.caller.tenant_id.as_str(),
            self.ctx.caller.user_id.as_str(),
            skill_name,
            short.as_str(),
        ];
        // `false`: this very bundle was kept before.
        self.notes
            .create(&path, &copy)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

/// The first file of a bundle that is a key file by name or holds a
/// secret: such a bundle is carried neither out nor in, whole (taking only
/// its other files would delete the key's copy on the receiver).
fn keeps_a_secret(files: &[(String, Vec<u8>)]) -> Option<&str> {
    files
        .iter()
        .find(|(path, bytes)| {
            let name = path.rsplit('/').next().unwrap_or(path);
            items::key_file_name(name) || items::secret_bytes(bytes)
        })
        .map(|(path, _)| path.as_str())
}

fn store_error(error: ScopedSkillManagementError) -> ConfigSyncError {
    ConfigSyncError::Store {
        domain: DOMAIN,
        reason: error.to_string(),
    }
}

#[async_trait]
impl ConfigSyncDomainHandler for SkillsDomainHandler {
    fn domain(&self) -> ConfigSyncDomain {
        DOMAIN
    }

    async fn manifest(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainDigest, ConfigSyncError> {
        let (index, held_back) = self.index_for(ctx, ctx.fresh).await?;
        Ok(ConfigSyncDomainDigest {
            hash: items::domain_hash_with_notes(&index, &held_back),
            updated_at: None,
            item_count: index.len() as u64,
        })
    }

    async fn export(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainPayload, ConfigSyncError> {
        let scope = caller_skill_scope(ctx.caller.clone());
        let (index, held_back) = self.index_for(ctx, ctx.page.after.is_none()).await?;
        let mut page = items::page(&index, &ctx.page, |name| {
            let skills = Arc::clone(&self.skills);
            let scope = scope.clone();
            async move {
                skills
                    .export_bundle_for_scope(scope, &name)
                    .await
                    .map(Some)
                    .map_err(store_error)
            }
        })
        .await?;
        let mut ledger = Ledger::observed(ctx, DOMAIN, &index, &BTreeMap::new(), false).await?;
        ledger.save(ctx).await?;
        for item in &mut page.items {
            item.stamp = ledger.stamp(&item.key);
        }
        // Said once, with the first page.
        if ctx.page.after.is_none() {
            let room = items::PAGE_NOTES.saturating_sub(page.not_carried.len());
            page.not_carried.extend(held_back.into_iter().take(room));
        }
        Ok(ConfigSyncDomainPayload::Skills(page))
    }

    fn validate(&self, payload: &ConfigSyncDomainPayload) -> Result<(), ConfigSyncError> {
        let ConfigSyncDomainPayload::Skills(page) = payload else {
            return Err(ConfigSyncError::validation(
                "skills",
                "expected skills payload",
            ));
        };
        items::validate(DOMAIN, page)
    }

    async fn apply(
        &self,
        ctx: &ConfigSyncContext,
        payload: &ConfigSyncDomainPayload,
    ) -> Result<DomainApplyResult, ConfigSyncError> {
        let ConfigSyncDomainPayload::Skills(page) = payload else {
            return Err(ConfigSyncError::validation(
                "skills",
                "expected skills payload",
            ));
        };
        let scope = caller_skill_scope(ctx.caller.clone());
        let (held, kept_here) = self.index_for(ctx, true).await?;
        let mut ledger = Ledger::observed(ctx, DOMAIN, &held, &BTreeMap::new(), false).await?;
        let (mut applied, mut skipped) = (0u64, 0u64);
        let mut warnings: Vec<String> = page
            .not_carried
            .iter()
            .map(|item| format!("skill {item} was not carried"))
            .collect();
        for item in &page.items {
            let at = item.stamp.unwrap_or(0);
            let local = held.get(&item.key).map(String::as_str);
            // Taken only when the other side's copy is the later one (the
            // bundle it replaces is kept either way, by the store's keeper).
            if !matches!(
                ledger.decide(&item.key, local, Some(&item.hash), at),
                Decision::Take { .. }
            ) {
                skipped += 1;
                continue;
            }
            let Some(files) = items::decode(DOMAIN, item)? else {
                skipped += 1;
                continue;
            };
            let hash = items::files_hash(&files);
            if let Some(path) = keeps_a_secret(&files) {
                warnings.push(format!(
                    "skill {} was not synced: `{path}` is a key or holds a secret",
                    item.key
                ));
                skipped += 1;
                continue;
            }
            // This computer's skill of that name holds a secret of its
            // own: replacing the bundle would delete it.
            let prefix = format!("{} (", item.key);
            if kept_here.iter().any(|note| note.starts_with(&prefix)) {
                warnings.push(format!(
                    "skill {} was not synced: the one here holds a key or a secret",
                    item.key
                ));
                skipped += 1;
                continue;
            }
            let keeper = KeepInNotes {
                notes: self.notes.as_ref(),
                ctx,
            };
            match self
                .skills
                .replace_bundle_keeping_for_scope(scope.clone(), &item.key, files, Some(&keeper))
                .await
            {
                Ok(()) => {
                    ledger.took(&item.key, Some(&hash), at);
                    applied += 1;
                }
                Err(error) => {
                    tracing::debug!(skill = %item.key, %error, "config sync: skill not applied");
                    warnings.push(format!("skill {} was not synced: {error}", item.key));
                    skipped += 1;
                }
            }
        }
        ledger.save(ctx).await?;
        if applied > 0 {
            *self.cached.lock().unwrap_or_else(PoisonError::into_inner) = None;
        }
        let mut result = if applied == 0 {
            DomainApplyResult::unchanged(skipped)
        } else {
            DomainApplyResult::applied(applied, skipped)
        };
        result.outcome.warnings = warnings;
        Ok(result)
    }
}
