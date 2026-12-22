//! `skills` domain handler: the person's own skills, whole bundles
//! (`SKILL.md`, scripts, references), through the skill management port.
//!
//! Both ways: a skill that differs is replaced as a whole by the side whose
//! copy changed last (`stamps`), the replaced bundle kept in the sync notes;
//! one the receiver lacks is created. A skill removed on one computer is
//! removed on the other too, its bundle kept there the same way, as long as
//! the other still holds that very version: an edited one stays, and comes
//! back. Only a skill whose folder is gone counts as removed, never one that
//! could not be read. System skills ship with the build and are never
//! carried.
//!
//! A skill too large for one page travels in parts, one page each, when
//! both ends can (`skills.parts` in their manifests): the parts are held
//! here, in memory, until the last arrives, and the joined bundle is taken
//! like any other only when it has the digest every part carried.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_product_contracts::config_sync::{
    ConfigSyncDomain, ConfigSyncDomainDigest, ConfigSyncDomainPayload, ConfigSyncItem,
    ConfigSyncItemPart,
};
use ironclaw_skills::{ManagedSkillSource, ScopedSkillManagementError, ScopedSkillManagementPort};

use super::stamps::{Decision, Ledger, Missing};
use super::{
    ConfigSyncContext, ConfigSyncDomainHandler, ConfigSyncError, DomainApplyResult, items,
};
use crate::skills_product_service::caller_skill_scope;

const DOMAIN: ConfigSyncDomain = ConfigSyncDomain::Skills;

/// Skill names to bundle digests, and the skills held back.
type Index = (BTreeMap<String, String>, Vec<String>);

/// A large bundle being sent in parts: when it was read, whose, its name,
/// and its files.
type Sending = (Instant, String, String, Arc<items::Files>);

/// How long a skill arriving in parts waits for its next part.
const ARRIVING_TTL: Duration = Duration::from_secs(15 * 60);
/// Bytes of skills arriving in parts held at once, for every caller.
const ARRIVING_BYTES: usize = 512 * 1024 * 1024;

/// Skills arriving in parts, by caller and name, each with when its last
/// part came; and those just joined, so a part sent twice (two carriers at
/// once) is not taken for one missing the parts before it.
#[derive(Default)]
struct Arriving {
    joining: BTreeMap<(String, String), (Instant, items::Joining)>,
    joined: BTreeMap<(String, String), (Instant, String)>,
}

impl Arriving {
    fn add(
        &mut self,
        who: &str,
        item: &ConfigSyncItem,
        part: ConfigSyncItemPart,
        now: Instant,
    ) -> Result<items::Joined, String> {
        let fresh = |at: &Instant| now.saturating_duration_since(*at) < ARRIVING_TTL;
        self.joining.retain(|_, (at, _)| fresh(at));
        self.joined.retain(|_, (at, _)| fresh(at));
        let slot = (who.to_string(), item.key.clone());
        let mut joining = match self.joining.remove(&slot) {
            Some((_, joining)) if joining.same_item(item, part) => joining,
            _ if part.index == 0 => items::Joining::new(item, part),
            _ if self
                .joined
                .get(&slot)
                .is_some_and(|(_, hash)| *hash == item.hash) =>
            {
                return Ok(items::Joined::Again);
            }
            _ => {
                return Err(format!(
                    "part {} of {} came without the ones before it",
                    part.index + 1,
                    part.count
                ));
            }
        };
        // An error drops what was joined: the item comes again whole.
        let joined = joining.add(item, part)?;
        if matches!(joined, items::Joined::Whole(_)) {
            self.joined.insert(slot, (now, item.hash.clone()));
            return Ok(joined);
        }
        if joining.bytes > ARRIVING_BYTES {
            return Err("it is too large to hold while its parts arrive".into());
        }
        // Room for it: the items whose parts stopped coming longest ago go.
        while self.joining.values().map(|(_, j)| j.bytes).sum::<usize>() + joining.bytes
            > ARRIVING_BYTES
        {
            let Some(oldest) = self
                .joining
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(slot, _)| slot.clone())
            else {
                break;
            };
            self.joining.remove(&oldest);
        }
        self.joining.insert(slot, (now, joining));
        Ok(joined)
    }
}

/// An index, and what it was made from.
struct Cached {
    at: Instant,
    /// Whose skills (tenant, user).
    who: String,
    /// The store's change mark from just before the bundles were read. With
    /// one, the index holds until the mark moves, however long that takes;
    /// without one it holds for [`super::memory::INDEX_TTL`].
    mark: Option<String>,
    index: Index,
}

impl Cached {
    fn holds(&self, who: &str, mark: Option<&str>, ttl: Duration) -> bool {
        self.who == who
            && match (mark, self.mark.as_deref()) {
                (Some(now), Some(then)) => now == then,
                _ => self.at.elapsed() < ttl,
            }
    }
}

pub struct SkillsDomainHandler {
    skills: Arc<ScopedSkillManagementPort>,
    /// Where a skill's bundle is copied before a pass replaces it.
    notes: Arc<dyn super::notes::SyncNotes>,
    index_ttl: Duration,
    /// The last index made: a manifest check answers from it instead of
    /// reading every bundle. Export and apply always read afresh (and
    /// refresh it).
    cached: Mutex<Option<Cached>>,
    /// Held while the record of the skills (`stamps`) is read and written,
    /// for a whole page: a look at the skills in the middle of a pass would
    /// take what the pass wrote for the person's own edits.
    recording: tokio::sync::Mutex<()>,
    /// Skills arriving here in parts.
    arriving: Mutex<Arriving>,
    /// The large bundle being sent in parts (when read, caller, name), so
    /// each later page cuts its part from one reading.
    sending: Mutex<Option<Sending>>,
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
            recording: tokio::sync::Mutex::new(()),
            arriving: Mutex::new(Arriving::default()),
            sending: Mutex::new(None),
        }
    }

    /// How long an index holds where the store gives no change mark.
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

    fn forget_index(&self) {
        *self.cached.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The record brought up to date with `held`. The caller holds
    /// `recording`.
    async fn observed(
        &self,
        ctx: &ConfigSyncContext,
        held: &BTreeMap<String, String>,
    ) -> Result<Ledger, ConfigSyncError> {
        let scope = caller_skill_scope(ctx.caller.clone());
        let folders = match self.skills.folder_names_for_scope(scope).await {
            Ok(folders) => Some(folders),
            Err(error) => {
                tracing::debug!(%error, "config sync: cannot tell which skills are gone");
                None
            }
        };
        let mut ledger = Ledger::load(ctx, DOMAIN).await?;
        ledger.observe_each(held, &BTreeMap::new(), |name| match &folders {
            Some(folders) if !folders.contains(name) => Missing::Removed,
            _ => Missing::Unlisted,
        });
        Ok(ledger)
    }

    async fn note(
        &self,
        ctx: &ConfigSyncContext,
        held: &BTreeMap<String, String>,
    ) -> Result<(), ConfigSyncError> {
        self.observed(ctx, held).await?.save(ctx).await
    }

    /// [`Self::index`] for `ctx`'s caller, and whether the skills were read
    /// for it; `fresh: false` answers from the last read while no skill
    /// changed.
    async fn index_for(
        &self,
        ctx: &ConfigSyncContext,
        fresh: bool,
    ) -> Result<(Index, bool), ConfigSyncError> {
        let who = Self::who(ctx);
        let scope = caller_skill_scope(ctx.caller.clone());
        // Taken before the bundles are read: a skill written meanwhile
        // moves it, and the next check reads again.
        let mark = match self.skills.change_mark_for_scope(scope.clone()).await {
            Ok(mark) => mark,
            Err(error) => {
                tracing::debug!(%error, "config sync: no change mark for skills");
                None
            }
        };
        if !fresh
            && let Some(cached) = self
                .cached
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
            && cached.holds(&who, mark.as_deref(), self.index_ttl)
        {
            return Ok((cached.index.clone(), false));
        }
        let index = self.index(&scope).await?;
        *self.cached.lock().unwrap_or_else(PoisonError::into_inner) = Some(Cached {
            at: Instant::now(),
            who,
            mark,
            index: index.clone(),
        });
        Ok((index, true))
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

/// Copies a skill's bundle to the sync records just before it is replaced
/// or removed: the source's bundle takes its place whole, files only this
/// one had included. Create-only, named by the bundle's own digest, so the same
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
        let recording = self.recording.try_lock().ok();
        let ((index, held_back), read) = self.index_for(ctx, ctx.fresh).await?;
        // The skills changed: said in the record now, so a skill removed
        // before the next pass is known to have been here. While a pass is
        // at work the next check looks again.
        if read {
            let noted = recording.is_some()
                && match self.note(ctx, &index).await {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::debug!(%error, "config sync: skills not noted");
                        false
                    }
                };
            if !noted {
                self.forget_index();
            }
        }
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
        let _recording = self.recording.lock().await;
        let ((index, held_back), _) = self.index_for(ctx, ctx.page.after.is_none()).await?;
        let mut ledger = self.observed(ctx, &index).await?;
        ledger.save(ctx).await?;
        // What was removed here is listed too, by name only.
        let mut listed = index.clone();
        for name in ledger.removed() {
            listed
                .entry(name.to_string())
                .or_insert_with(|| items::REMOVED.to_string());
        }
        let who = Self::who(ctx);
        let (who, sending) = (&who, &self.sending);
        let mut page = items::page(&listed, &ctx.page, |name| {
            let skills = Arc::clone(&self.skills);
            let scope = scope.clone();
            // A later page of a skill sent in parts cuts from the reading
            // the first page made.
            let read = ctx.page.parts && ctx.page.after.is_some();
            async move {
                if read
                    && let Some((at, whose, held, files)) = sending
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .as_ref()
                    && whose == who
                    && *held == name
                    && at.elapsed() < super::memory::INDEX_TTL
                {
                    return Ok(Some(files.as_ref().clone()));
                }
                let files = skills
                    .export_bundle_for_scope(scope, &name)
                    .await
                    .map_err(store_error)?;
                let bytes: usize = files.iter().map(|(_, b)| b.len()).sum();
                if bytes > items::ITEM_CONTENT_BYTES {
                    *sending.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some((Instant::now(), who.clone(), name, Arc::new(files.clone())));
                }
                Ok(Some(files))
            }
        })
        .await?;
        page.hash = items::domain_hash(&index);
        for item in &mut page.items {
            item.stamp = ledger.stamp(&item.key);
            if item.hash == items::REMOVED {
                item.base = ledger.removed_content(&item.key).map(str::to_string);
            }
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
        let mut warnings: Vec<String> = page
            .not_carried
            .iter()
            .map(|item| format!("skill {item} was not carried"))
            .collect();
        // Parts first: held until their skill's last part, which is then
        // taken like a whole skill.
        let who = Self::who(ctx);
        let mut arrivals: Vec<Option<Result<items::Joined, String>>> = {
            let mut arriving = self.arriving.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            page.items
                .iter()
                .map(|item| item.part.map(|part| arriving.add(&who, item, part, now)))
                .collect()
        };
        let mut skipped = 0u64;
        for (item, arrival) in page.items.iter().zip(&mut arrivals) {
            if let Some(Err(why)) = arrival {
                warnings.push(format!(
                    "skill {} was not synced: {why}; it is sent again next time",
                    item.key
                ));
                skipped += 1;
            }
        }
        let whole = |arrival: &Option<Result<items::Joined, String>>| {
            !matches!(
                arrival,
                Some(Ok(items::Joined::Pending | items::Joined::Again) | Err(_))
            )
        };
        // Only parts that are not a skill's last: nothing to decide yet, so
        // the skills here are not read.
        if !arrivals.iter().any(whole) {
            let mut result = DomainApplyResult::unchanged(skipped);
            result.outcome.warnings = warnings;
            return Ok(result);
        }
        let _recording = self.recording.lock().await;
        let ((held, kept_here), _) = self.index_for(ctx, true).await?;
        let mut ledger = self.observed(ctx, &held).await?;
        // This computer's skill of that name holds a secret of its own:
        // replacing or removing the bundle would delete it.
        let holds_a_secret = |name: &str| {
            let prefix = format!("{name} (");
            kept_here.iter().any(|note| note.starts_with(&prefix))
        };
        let mut applied = 0u64;
        for (item, arrival) in page.items.iter().zip(arrivals) {
            if !whole(&arrival) {
                continue;
            }
            let joined = match arrival {
                Some(Ok(items::Joined::Whole(files))) => Some(files),
                _ => None,
            };
            let at = item.stamp.unwrap_or(0);
            let local = held.get(&item.key).map(String::as_str);
            if item.hash == items::REMOVED {
                if holds_a_secret(&item.key) {
                    skipped += 1;
                    continue;
                }
                let was = item.base.as_deref();
                let (Decision::Take { .. }, Some(local)) =
                    (ledger.decide_removal(&item.key, local, was, at), local)
                else {
                    skipped += 1;
                    continue;
                };
                let keeper = KeepInNotes {
                    notes: self.notes.as_ref(),
                    ctx,
                };
                match self
                    .skills
                    .remove_keeping_for_scope(scope.clone(), &item.key, &keeper)
                    .await
                {
                    Ok(_) => {
                        ledger.took_removal(&item.key, local, at);
                        applied += 1;
                    }
                    Err(error) => {
                        tracing::debug!(skill = %item.key, %error, "config sync: skill not removed");
                        warnings.push(format!(
                            "skill {} was not removed: {error}; it was removed on the other computer",
                            item.key
                        ));
                        skipped += 1;
                    }
                }
                continue;
            }
            // Taken only when the other side's copy is the later one (the
            // bundle it replaces is kept either way, by the store's keeper).
            if !matches!(
                ledger.decide(&item.key, local, Some(&item.hash), at),
                Decision::Take { .. }
            ) {
                skipped += 1;
                continue;
            }
            let Some(files) = (match joined {
                Some(files) => Some(files),
                None => items::decode(DOMAIN, item)?,
            }) else {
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
            if holds_a_secret(&item.key) {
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
            self.forget_index();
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
