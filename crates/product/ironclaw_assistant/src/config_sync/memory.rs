//! `memory` domain handler: the local memory documents (`MEMORY.md`, daily
//! logs, notes, profile files), through the Memory page's documents port.
//!
//! Two-way, and nothing an agent wrote is lost. Each side remembers, per
//! other computer, the content it last agreed on for every document (the
//! base, [`MemorySyncBaseStore`]). With it a document changed on one side
//! only moves to the other; one removed here stays removed, and is archived
//! on the other side too as long as that still holds the very text the two
//! agreed on (an edited one stays there); and one changed on both sides is settled once: when one text continues the other the
//! longer wins, otherwise the source's text takes the path and the
//! receiver's is kept beside it under `sync-conflicts/`. The return leg
//! never replaces what the receiver changed.
//!
//! Search indexes and embeddings are rebuilt by the provider on write and
//! are not carried.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ironclaw_product_contracts::config_sync::{
    ConfigSyncDomain, ConfigSyncDomainDigest, ConfigSyncDomainPayload,
};
use ironclaw_product_contracts::memory_page::{
    MAX_MEMORY_PATH_BYTES, MemoryArchiveOutcome, MemoryArchiveRequest, MemoryDocumentsSource,
    MemoryPageWriteOutcome, MemoryWriteRequest,
};
use ironclaw_product_contracts::surface::{ProductSurfaceCaller, ProductSurfaceError};

use super::{
    ConfigSyncContext, ConfigSyncDomainHandler, ConfigSyncError, DomainApplyResult, items,
};

const DOMAIN: ConfigSyncDomain = ConfigSyncDomain::Memory;
/// Where the receiver's text goes when both sides changed a document.
pub const CONFLICTS_ROOT: &str = "sync-conflicts";
/// Folders tried for one conflict copy before the document is left alone.
const CONFLICT_SLOTS: usize = 4;
/// How long a computed index answers manifests before documents are read
/// again (skills use it too, where the store cannot say that nothing
/// changed). A "nothing changed" check then costs no document reads; an edit made outside sync shows within this long, and a
/// pass's own writes forget the index at once. Export and apply always
/// read afresh.
pub const INDEX_TTL: Duration = Duration::from_secs(30);

/// The content last agreed with one other computer: document path to
/// digest. Machine-local state of this backend; never synced itself.
#[async_trait]
pub trait MemorySyncBaseStore: Send + Sync {
    async fn load(
        &self,
        caller: &ProductSurfaceCaller,
        peer_environment_id: &str,
    ) -> Result<BTreeMap<String, String>, ConfigSyncError>;

    /// Record what a pass agreed on for that computer. Each change names
    /// the value the pass saw before (`None`: no entry); a path another
    /// pass has moved on meanwhile is left as that pass recorded it.
    async fn record(
        &self,
        caller: &ProductSurfaceCaller,
        peer_environment_id: &str,
        changes: &BTreeMap<String, BaseChange>,
    ) -> Result<(), ConfigSyncError>;
}

/// One path's step in the base: from what the pass saw to what it agreed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseChange {
    pub seen: Option<String>,
    pub agreed: String,
}

/// The provider's archive tree: a removed document's text is kept there
/// (`archive/<when>/<path>`). It is evidence of a removal on this computer
/// and is not itself carried (the provider does not take writes there).
const ARCHIVE_ROOT: &str = "archive/";
/// The provider's own record of each conversation (`threads/<thread>/…`):
/// written by the provider only, about runs that happened on that
/// computer, and refused as a document write.
const THREADS_ROOT: &str = "threads/";

/// A path that belongs to one computer and is not carried.
fn local_only(path: &str) -> bool {
    path.starts_with(ARCHIVE_ROOT) || path.starts_with(THREADS_ROOT)
}

/// One document here: its content digest (the item hash) and the
/// provider's own token for that content, which a conditional write names.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Held {
    hash: String,
    token: String,
}

/// The documents here, as far as sync is concerned.
#[derive(Debug, Clone, Default)]
struct Index {
    /// What travels, by path: every document that is not one computer's own.
    held: BTreeMap<String, Held>,
    /// The paths documents were removed from: the provider keeps a removed
    /// one at `archive/<when>/<path>`, whatever its text was by then.
    archived: BTreeSet<String>,
}

impl Index {
    fn hashes(&self) -> BTreeMap<String, String> {
        self.held
            .iter()
            .map(|(path, held)| (path.clone(), held.hash.clone()))
            .collect()
    }

    /// Whether `path` was removed on this computer and is not back.
    fn removed(&self, path: &str) -> bool {
        !self.held.contains_key(path) && self.archived.contains(path)
    }
}

pub struct MemoryDomainHandler {
    documents: Arc<dyn MemoryDocumentsSource>,
    base: Arc<dyn MemorySyncBaseStore>,
    index_ttl: Duration,
    /// The last index per caller (tenant, user), while it is fresh.
    cached: Mutex<Option<(Instant, String, Index)>>,
}

impl MemoryDomainHandler {
    pub fn new(
        documents: Arc<dyn MemoryDocumentsSource>,
        base: Arc<dyn MemorySyncBaseStore>,
    ) -> Self {
        Self {
            documents,
            base,
            index_ttl: INDEX_TTL,
            cached: Mutex::new(None),
        }
    }

    /// Tests: read documents on every call.
    pub fn with_index_ttl(mut self, ttl: Duration) -> Self {
        self.index_ttl = ttl;
        self
    }

    fn who(caller: &ProductSurfaceCaller) -> String {
        format!("{}/{}", caller.tenant_id.as_str(), caller.user_id.as_str())
    }

    fn forget_index(&self) {
        *self.cached.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Every document here. Only those that travel are read.
    async fn index(
        &self,
        caller: &ProductSurfaceCaller,
        fresh: bool,
    ) -> Result<Index, ConfigSyncError> {
        let who = Self::who(caller);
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
        let mut index = Index::default();
        for entry in self.documents.tree(caller).await.map_err(store_error)? {
            if let Some((_, path)) = entry
                .path
                .strip_prefix(ARCHIVE_ROOT)
                .and_then(|rest| rest.split_once('/'))
            {
                index.archived.insert(path.to_string());
            }
            if local_only(&entry.path) {
                continue;
            }
            match self.documents.read(caller, &entry.path).await {
                Ok(document) => {
                    index.held.insert(
                        entry.path,
                        Held {
                            hash: items::sha256(document.content.as_bytes()),
                            token: document.content_hash,
                        },
                    );
                }
                // Gone between the listing and the read.
                Err(error) => {
                    tracing::debug!(path = %entry.path, %error, "config sync: memory document not read");
                }
            }
        }
        *self.cached.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((Instant::now(), who, index.clone()));
        Ok(index)
    }

    /// Write `content` at `path` only over the version `over` names (`None`:
    /// only where nothing is). `Ok(false)`: something else is there now and
    /// nothing was written.
    async fn put(
        &self,
        caller: &ProductSurfaceCaller,
        path: &str,
        content: &str,
        over: Option<&Held>,
    ) -> Result<bool, ProductSurfaceError> {
        let written = self
            .documents
            .write(
                caller,
                MemoryWriteRequest {
                    path: path.to_string(),
                    content: content.to_string(),
                    expected_content_hash: over.map(|held| held.token.clone()),
                },
            )
            .await?;
        Ok(written.outcome == MemoryPageWriteOutcome::Written)
    }

    /// Keep `text` (this computer's version of `path`, digest `hash`)
    /// beside the document before it is replaced. `Some(where)` only once
    /// a copy with exactly that text is confirmed to exist; an existing
    /// document with other text is never written over.
    async fn keep_aside(
        &self,
        caller: &ProductSurfaceCaller,
        held: &BTreeMap<String, Held>,
        path: &str,
        hash: &str,
        text: &str,
    ) -> Option<String> {
        for attempt in 0..CONFLICT_SLOTS {
            let aside = conflict_path(path, hash, attempt)?;
            match held.get(&aside) {
                // Listed with this text: confirmed by reading it now, since
                // it may have been edited after the listing.
                Some(existing) if existing.hash == hash => {
                    match self.documents.read(caller, &aside).await {
                        Ok(document) if document.content == text => return Some(aside),
                        _ => continue,
                    }
                }
                // Someone changed an earlier copy: it is theirs now.
                Some(_) => continue,
                None => match self.put(caller, &aside, text, None).await {
                    Ok(true) => return Some(aside),
                    Ok(false) => continue,
                    Err(error) => {
                        tracing::debug!(%aside, %error, "config sync: conflict copy not written");
                        return None;
                    }
                },
            }
        }
        None
    }
}

fn store_error(error: ProductSurfaceError) -> ConfigSyncError {
    ConfigSyncError::Store {
        domain: DOMAIN,
        reason: error.to_string(),
    }
}

/// Where the receiver's version of `path` is kept: its own content names
/// the folder, so the same conflict lands in the same place on a retry.
/// `slot` above zero names the next folder, for when that place is taken
/// by other text.
fn conflict_path(path: &str, held_hash: &str, slot: usize) -> Option<String> {
    let short: String = held_hash
        .trim_start_matches("sha256:")
        .chars()
        .take(12)
        .collect();
    let folder = if slot == 0 {
        short
    } else {
        format!("{short}-{}", slot + 1)
    };
    let out = format!("{CONFLICTS_ROOT}/{folder}/{path}");
    (out.len() <= MAX_MEMORY_PATH_BYTES).then_some(out)
}

/// What to do with one incoming document.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Both sides hold the same: remember it.
    Agree,
    /// Leave what is here (or its absence) alone.
    Keep,
    Create,
    Replace,
    /// Both changed and neither continues the other: needs the texts.
    Compare,
}

/// `base`: what this side last agreed on with the sender. `theirs`: what
/// the sender says it last agreed on with this side.
fn step(
    incoming: &str,
    held: Option<&String>,
    base: Option<&String>,
    theirs: Option<&String>,
    has_content: bool,
) -> Step {
    let Some(held) = held else {
        return match base {
            _ if !has_content => Step::Keep,
            // Agreed on before and gone here since: it was removed here.
            Some(base) if base == incoming => Step::Keep,
            _ => Step::Create,
        };
    };
    if held == incoming {
        return Step::Agree;
    }
    if !has_content {
        return Step::Keep;
    }
    if base == Some(held) {
        return Step::Replace;
    }
    // Each side's record of the last agreement speaks for the other's
    // text: this side changed since (the incoming text is the old
    // agreement), or the sender did (what is held here is). One of them
    // may be missing after an interrupted pass; the other still tells.
    let changed_here = base.is_some_and(|base| base == incoming);
    let changed_there = theirs == Some(held);
    match (changed_here, changed_there) {
        (true, false) => Step::Keep,
        (false, true) => Step::Replace,
        _ => Step::Compare,
    }
}

#[async_trait]
impl ConfigSyncDomainHandler for MemoryDomainHandler {
    fn domain(&self) -> ConfigSyncDomain {
        DOMAIN
    }

    async fn manifest(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainDigest, ConfigSyncError> {
        let index = self.index(&ctx.caller, ctx.fresh).await?.hashes();
        Ok(ConfigSyncDomainDigest {
            hash: items::domain_hash(&index),
            updated_at: None,
            item_count: index.len() as u64,
        })
    }

    async fn export(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainPayload, ConfigSyncError> {
        // A later page of the same pass reads the index the first one made.
        let here = self.index(&ctx.caller, ctx.page.after.is_none()).await?;
        let index = here.hashes();
        // What this side last agreed on with the computer the page is for.
        let base = match ctx.page.peer.as_deref() {
            Some(peer) => self.base.load(&ctx.caller, peer).await?,
            None => BTreeMap::new(),
        };
        // A document the two agreed on and that was removed here since is
        // named too, without content.
        let mut listed = index.clone();
        for path in base.keys().filter(|path| here.removed(path)) {
            listed.insert(path.clone(), items::REMOVED.to_string());
        }
        let mut page = items::page(&listed, &ctx.page, |path| {
            let documents = Arc::clone(&self.documents);
            let caller = ctx.caller.clone();
            let listed = index.get(&path).cloned();
            async move {
                match documents.read(&caller, &path).await {
                    // Changed since it was listed: its hash would name other
                    // bytes. It is taken on the next pass.
                    Ok(document)
                        if listed.as_deref()
                            != Some(items::sha256(document.content.as_bytes()).as_str()) =>
                    {
                        Ok(None)
                    }
                    Ok(document) => Ok(Some(vec![(String::new(), document.content.into_bytes())])),
                    Err(error) => {
                        tracing::debug!(%path, %error, "config sync: memory document not exported");
                        Ok(None)
                    }
                }
            }
        })
        .await?;
        page.hash = items::domain_hash(&index);
        for item in &mut page.items {
            item.base = base.get(&item.key).cloned();
        }
        Ok(ConfigSyncDomainPayload::Memory(page))
    }

    fn validate(&self, payload: &ConfigSyncDomainPayload) -> Result<(), ConfigSyncError> {
        let ConfigSyncDomainPayload::Memory(page) = payload else {
            return Err(ConfigSyncError::validation(
                "memory",
                "expected memory payload",
            ));
        };
        items::validate(DOMAIN, page)?;
        for item in &page.items {
            if item.key.len() > MAX_MEMORY_PATH_BYTES {
                return Err(ConfigSyncError::validation(
                    "memory.items",
                    "a document path is too long",
                ));
            }
            if let Some(files) = items::decode(DOMAIN, item)? {
                if files.len() != 1 || std::str::from_utf8(&files[0].1).is_err() {
                    return Err(ConfigSyncError::validation(
                        "memory.items",
                        format!("document `{}` is not one UTF-8 text", item.key),
                    ));
                }
                // The hash decides the merge and is what gets remembered:
                // it must be the hash of the text that came with it.
                if items::sha256(&files[0].1) != item.hash {
                    return Err(ConfigSyncError::validation(
                        "memory.items",
                        format!("document `{}` does not match its hash", item.key),
                    ));
                }
            }
        }
        Ok(())
    }

    async fn apply(
        &self,
        ctx: &ConfigSyncContext,
        payload: &ConfigSyncDomainPayload,
    ) -> Result<DomainApplyResult, ConfigSyncError> {
        let ConfigSyncDomainPayload::Memory(page) = payload else {
            return Err(ConfigSyncError::validation(
                "memory",
                "expected memory payload",
            ));
        };
        let Some(peer) = ctx.peer_environment_id.as_deref() else {
            return Err(ConfigSyncError::validation(
                "snapshot.source_environment_id",
                "memory sync needs to know which computer the documents come from",
            ));
        };
        let caller = &ctx.caller;
        let here = self.index(caller, true).await?;
        let held = &here.held;
        let base = self.base.load(caller, peer).await?;
        // What this pass and the other computer now agree on.
        let mut agreed: BTreeMap<String, BaseChange> = BTreeMap::new();
        let mut agree = |path: &str, hash: &str| {
            agreed.insert(
                path.to_string(),
                BaseChange {
                    seen: base.get(path).cloned(),
                    agreed: hash.to_string(),
                },
            );
        };
        let (mut applied, mut skipped) = (0u64, 0u64);
        let mut warnings: Vec<String> = page
            .not_carried
            .iter()
            .map(|item| format!("memory document {item} was not carried"))
            .collect();

        for item in &page.items {
            let path = item.key.as_str();
            // The archive tree and the conversation records are each
            // computer's own.
            if local_only(path) {
                skipped += 1;
                continue;
            }
            let content = items::decode(DOMAIN, item)?
                .and_then(|mut files| files.pop())
                .and_then(|(_, bytes)| String::from_utf8(bytes).ok());
            let mine = held.get(path);
            // Both computers let go of it: whatever is at that path later is
            // a document of its own.
            let settled = |hash: Option<&String>| hash.is_some_and(|h| h == items::REMOVED);
            if item.hash == items::REMOVED {
                match mine {
                    // Gone on both.
                    None if !settled(base.get(path)) => agree(path, items::REMOVED),
                    // The very text the two agreed on, untouched since.
                    Some(mine)
                        if item.base.as_ref() == Some(&mine.hash) && !settled(base.get(path)) =>
                    {
                        let request = MemoryArchiveRequest {
                            path: path.to_string(),
                            expected_content_hash: mine.token.clone(),
                        };
                        match self.documents.archive(caller, request).await {
                            Ok(done) if done.outcome == MemoryArchiveOutcome::Archived => {
                                agree(path, items::REMOVED);
                                applied += 1;
                                continue;
                            }
                            Ok(_) => warnings.push(format!(
                                "{path} changed while syncing; it is looked at again next time"
                            )),
                            Err(error) => {
                                tracing::debug!(%path, %error, "config sync: memory document not archived");
                                warnings.push(format!(
                                    "{path} was removed on the other computer and could not be removed here: {error}"
                                ));
                            }
                        }
                    }
                    _ => {}
                }
                skipped += 1;
                continue;
            }
            let mut todo = step(
                &item.hash,
                mine.map(|held| &held.hash),
                base.get(path),
                item.base.as_ref(),
                content.is_some(),
            );
            if todo == Step::Agree {
                if base.get(path) != Some(&item.hash) {
                    agree(path, &item.hash);
                }
                skipped += 1;
                continue;
            }
            let Some(content) = content else {
                skipped += 1;
                continue;
            };
            // Removed on this computer, whatever its text was by then: it
            // stays removed, even when the other side has edited it since.
            // Nothing is agreed on, so the removal never reaches that edit.
            if todo == Step::Create
                && here.removed(path)
                && !settled(base.get(path))
                && !settled(item.base.as_ref())
            {
                skipped += 1;
                continue;
            }
            if let (Step::Compare, Some(mine)) = (&todo, mine) {
                let existing = match self.documents.read(caller, path).await {
                    // The text the decision is made on must be the text
                    // that was listed, which the write below names.
                    Ok(document) if document.content_hash == mine.token => document.content,
                    Ok(_) => {
                        warnings.push(format!(
                            "{path} changed while syncing; it is taken next time"
                        ));
                        skipped += 1;
                        continue;
                    }
                    Err(error) => {
                        warnings.push(format!("{path} was not synced: {error}"));
                        skipped += 1;
                        continue;
                    }
                };
                todo = if content.starts_with(&existing) {
                    Step::Replace
                } else if existing.starts_with(&content) || ctx.merge_back {
                    Step::Keep
                } else {
                    // This computer's text is confirmed kept before the
                    // document is touched.
                    match self
                        .keep_aside(caller, held, path, &mine.hash, &existing)
                        .await
                    {
                        Some(aside) => {
                            warnings.push(format!(
                                "{path} changed on both computers; this computer's version is kept at {aside}"
                            ));
                            Step::Replace
                        }
                        None => {
                            warnings.push(format!(
                                "{path} changed on both computers and this computer's version could not be kept aside; left as it is here"
                            ));
                            Step::Keep
                        }
                    }
                };
            }
            if todo == Step::Keep {
                skipped += 1;
                continue;
            }
            // Only over the version the decision was made on: an edit that
            // landed meanwhile makes the write fail, and the next pass
            // decides again with that edit in view.
            let over = if todo == Step::Replace { mine } else { None };
            match self.put(caller, path, &content, over).await {
                Ok(true) => {
                    agree(path, &item.hash);
                    applied += 1;
                }
                Ok(false) => {
                    warnings.push(format!(
                        "{path} changed while syncing; it is taken next time"
                    ));
                    skipped += 1;
                }
                Err(error) => {
                    tracing::debug!(%path, %error, "config sync: memory document not written");
                    warnings.push(format!("{path} was not synced: {error}"));
                    skipped += 1;
                }
            }
        }

        if applied > 0 {
            self.forget_index();
        }
        if !agreed.is_empty() {
            self.base.record(caller, peer, &agreed).await?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_case_of_the_three_way_rule() {
        let (a, b) = ("a".to_string(), "b".to_string());
        let rule = |incoming, held, base| step(incoming, held, base, None, true);
        // Same on both sides.
        assert_eq!(rule("a", Some(&a), None), Step::Agree);
        // New to this side.
        assert_eq!(rule("a", None, None), Step::Create);
        // Agreed on, then removed here: stays removed.
        assert_eq!(rule("a", None, Some(&a)), Step::Keep);
        // Removed here, changed there since: for the caller to decide.
        assert_eq!(rule("b", None, Some(&a)), Step::Create);
        // Only the other side changed.
        assert_eq!(rule("b", Some(&a), Some(&a)), Step::Replace);
        // Only this side changed.
        assert_eq!(rule("a", Some(&b), Some(&a)), Step::Keep);
        // Both changed, or never agreed on.
        assert_eq!(rule("c", Some(&b), Some(&a)), Step::Compare);
        assert_eq!(rule("c", Some(&b), None), Step::Compare);
        // The sender believed this side held it already.
        assert_eq!(step("c", Some(&b), Some(&a), None, false), Step::Keep);

        // This side never recorded the last agreement (the pass was cut
        // short), and the sender did: what is held here is what the
        // sender started from, so its text replaces it.
        assert_eq!(step("c", Some(&b), Some(&a), Some(&b), true), Step::Replace);
        assert_eq!(step("c", Some(&b), None, Some(&b), true), Step::Replace);
        // Each record points at the other's text: no telling.
        assert_eq!(step("a", Some(&b), Some(&a), Some(&b), true), Step::Compare);
    }

    #[test]
    fn a_conflict_copy_is_named_by_the_content_it_keeps() {
        assert_eq!(
            conflict_path("notes/plan.md", "sha256:0123456789abcdef0123", 0).as_deref(),
            Some("sync-conflicts/0123456789ab/notes/plan.md")
        );
        assert_eq!(
            conflict_path("notes/plan.md", "sha256:0123456789abcdef0123", 1).as_deref(),
            Some("sync-conflicts/0123456789ab-2/notes/plan.md")
        );
        assert_eq!(
            conflict_path(&"x".repeat(MAX_MEMORY_PATH_BYTES), "sha256:ab", 0),
            None
        );
    }
}
