//! History search over the `search_text` FTS projection — read-only.
//!
//! Two ranked full-text queries under the scope's cell: canonical message
//! rows (`<cell>/threads`) and external transcript projections
//! (`<cell>/search-projections`), each narrowed to one thread's directory
//! when the request names a thread, so candidates are selected inside that
//! thread. The backend-independent grouping/snippet pass in
//! `crate::history_search` ranks groups by tier, then relevance. A fetch that
//! saturates while too few tier-0 (the person's own) threads made the answer
//! is retried once wider. The query is index-driven and bounded; it never
//! enumerates the collection and never writes: indexing is
//! `advance_message_search_index`, run off the request path.
//!
//! Candidates only name their thread; the thread's record is hydrated per
//! distinct thread, a bounded number at a time, and remembered for the whole
//! request (`ThreadHydration`), so the widened fetch and the own-thread scan
//! never read again a thread an earlier fetch resolved, found or not.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

use futures::{StreamExt, TryStreamExt};

use ironclaw_filesystem::{
    FilesystemError, Filter, IndexKind, IndexSpec, Page, RecordKind, RootFilesystem, VersionedEntry,
};
use ironclaw_host_api::{ids::ThreadId, path::ScopedPath};

use crate::external_transcript::StoredExternalProjection;
use crate::history_search::{
    HISTORY_SEARCH_CANDIDATES, HISTORY_SEARCH_WIDE_CANDIDATES, RankedCandidate,
    SEARCH_TEXT_INDEX_KEY, SEARCH_TEXT_INDEX_NAME, clamp_max_threads, external_thread_record,
    group_ranked_candidates, tier_zero_groups,
};
use crate::{
    ExternalThreadSummary, FilesystemSessionThreadService, SearchThreadMessagesRequest,
    SearchThreadMessagesResponse, SessionThreadError, SessionThreadRecord, SessionThreadService,
    ThreadHistoryRequest, ThreadMessageRecord, history_query_terms, term_coverage,
};

use super::{
    THREAD_MESSAGE_KIND, deserialize, fs_index_key, fs_index_name, is_not_found, messages_root,
    scope_axes_string, scoped_path,
};

pub(super) const EXTERNAL_PROJECTION_KIND: &str = "thread_search_projection";
pub(super) const EXTERNAL_THREAD_SUMMARY_KIND: &str = "thread_search_projection_summary";

pub(super) fn search_text_index_spec() -> Result<IndexSpec, SessionThreadError> {
    Ok(IndexSpec::new(
        fs_index_name(SEARCH_TEXT_INDEX_NAME)?,
        vec![fs_index_key(SEARCH_TEXT_INDEX_KEY)?],
        IndexKind::Fts,
    ))
}

/// `<cell>/search-projections`, or one thread's directory under it.
pub(super) fn projections_root(
    scope: &crate::ThreadScope,
    thread_id: Option<&ThreadId>,
) -> Result<ScopedPath, SessionThreadError> {
    let base = format!("{}/search-projections", scope_axes_string(scope));
    scoped_path(&match thread_id {
        Some(id) => format!("{base}/{}", id.as_str()),
        None => base,
    })
}

pub(super) fn projection_summary_path(
    scope: &crate::ThreadScope,
    thread_id: &ThreadId,
) -> Result<ScopedPath, SessionThreadError> {
    scoped_path(&format!(
        "{}/summary.json",
        projections_root(scope, Some(thread_id))?.as_str()
    ))
}

impl<F> FilesystemSessionThreadService<F>
where
    F: RootFilesystem + 'static,
{
    pub(super) async fn search_history(
        &self,
        request: SearchThreadMessagesRequest,
    ) -> Result<SearchThreadMessagesResponse, SessionThreadError> {
        let terms = history_query_terms(&request.query);
        if terms.is_empty() {
            return Ok(SearchThreadMessagesResponse {
                threads: Vec::new(),
                index_complete: true,
            });
        }
        let index_complete = self.search_index_complete(&request.scope).await?;
        let wanted = clamp_max_threads(request.max_threads);
        let hydration = ThreadHydration::default();
        let Some(mut pool) = self
            .collect(
                &request,
                &terms,
                HISTORY_SEARCH_CANDIDATES,
                None,
                &hydration,
            )
            .await?
        else {
            // An undeclared index answers nothing yet: not complete.
            return Ok(SearchThreadMessagesResponse {
                threads: Vec::new(),
                index_complete: false,
            });
        };
        let mut groups = pool.group(&terms, &request);
        if pool.saturated && tier_zero_groups(&groups, &request) < wanted {
            if let Some(wide) = self
                .collect(
                    &request,
                    &terms,
                    HISTORY_SEARCH_WIDE_CANDIDATES,
                    None,
                    &hydration,
                )
                .await?
            {
                pool = wide;
                groups = pool.group(&terms, &request);
            }
            // Better-ranked lower-tier threads can still fill every slot
            // beyond the widest fetch: search the person's own threads one
            // by one (most recent first, bounded) so a match there is found.
            if pool.saturated
                && request.tiering.is_some()
                && request.thread_id.is_none()
                && tier_zero_groups(&groups, &request) < wanted
            {
                self.scan_own_threads(&request, &terms, &mut pool, &groups, &hydration)
                    .await?;
                groups = pool.group(&terms, &request);
            }
        }
        Ok(SearchThreadMessagesResponse {
            threads: groups,
            index_complete,
        })
    }

    /// Candidates under the request's prefixes (or one thread's, when
    /// `thread` is given); `None` when the FTS index is not declared yet.
    /// Thread records come from `hydration`, which reads only the threads no
    /// earlier fetch of this request resolved.
    async fn collect(
        &self,
        request: &SearchThreadMessagesRequest,
        terms: &[String],
        limit: u32,
        thread: Option<&ThreadId>,
        hydration: &ThreadHydration,
    ) -> Result<Option<CandidatePool>, SessionThreadError> {
        let scope = &request.scope;
        let narrowed = thread.or(request.thread_id.as_ref());
        let canonical_prefix = match narrowed {
            Some(id) => messages_root(scope, id)?,
            None => scoped_path(&format!("{}/threads", scope_axes_string(scope)))?,
        };
        let projection_prefix = projections_root(scope, narrowed)?;
        let query = terms.join(" ");
        let Some(canonical) = self
            .fts_rows(scope, &canonical_prefix, &query, limit)
            .await?
        else {
            return Ok(None);
        };
        let external = self
            .fts_rows(scope, &projection_prefix, &query, limit)
            .await?
            .unwrap_or_default();
        let mut pool = CandidatePool {
            saturated: canonical.len() >= limit as usize || external.len() >= limit as usize,
            ..CandidatePool::default()
        };
        for (backend_rank, row) in canonical.into_iter().enumerate() {
            if row.entry.kind.as_ref().map(RecordKind::as_str) != Some(THREAD_MESSAGE_KIND) {
                continue;
            }
            let record = deserialize::<ThreadMessageRecord>(&row.entry.body)?;
            // Belt and braces over the prefix: the row must sit in its own
            // thread's message directory.
            let expected = format!("/threads/{}/messages/", record.thread_id.as_str());
            if !row.path.as_str().contains(&expected) {
                continue;
            }
            pool.candidates
                .extend(RankedCandidate::from_record(&record, backend_rank));
        }
        let mut external_threads: HashSet<ThreadId> = HashSet::new();
        for (backend_rank, row) in external.into_iter().enumerate() {
            if row.entry.kind.as_ref().map(RecordKind::as_str) != Some(EXTERNAL_PROJECTION_KIND) {
                continue;
            }
            let stored = deserialize::<StoredExternalProjection>(&row.entry.body)?;
            if stored.superseded {
                continue;
            }
            let expected = format!("/search-projections/{}/", stored.thread_id.as_str());
            if !row.path.as_str().contains(&expected) {
                continue;
            }
            external_threads.insert(stored.thread_id.clone());
            pool.candidates.extend(RankedCandidate::from_external(
                stored.thread_id,
                &stored.message,
                backend_rank,
            ));
        }
        // Distinct candidate threads in candidate order, each with whether
        // an external projection named it (only those may fall back to the
        // projection summary).
        let mut seen: HashSet<&ThreadId> = HashSet::new();
        let mut wanted: Vec<WantedThread> = Vec::new();
        for candidate in &pool.candidates {
            if seen.insert(&candidate.thread_id) {
                wanted.push(WantedThread {
                    external: external_threads.contains(&candidate.thread_id),
                    thread_id: candidate.thread_id.clone(),
                });
            }
        }
        pool.threads = self.hydrate_threads(scope, &wanted, hydration).await?;
        Ok(Some(pool))
    }

    /// The records of `wanted` threads that are results. Threads `hydration`
    /// has not resolved yet are read `HYDRATION_CONCURRENCY` at a time, in
    /// `wanted` order (so the first failing thread in that order is the error
    /// returned), and remembered whether they resolved or not.
    async fn hydrate_threads(
        &self,
        scope: &crate::ThreadScope,
        wanted: &[WantedThread],
        hydration: &ThreadHydration,
    ) -> Result<HashMap<ThreadId, SessionThreadRecord>, SessionThreadError> {
        let reads = hydration.pending(wanted);
        if !reads.is_empty() {
            let resolved: Vec<ResolvedThread> = futures::stream::iter(reads)
                .map(|read| self.hydrate_thread(scope, read))
                .buffered(HYDRATION_CONCURRENCY)
                .try_collect()
                .await?;
            hydration.remember(resolved);
        }
        Ok(hydration.records(wanted))
    }

    /// One thread's missing reads: its session record (exact-scope ownership
    /// and the index overlay are `read_thread`'s) and, when it has none and
    /// an external projection named it, its projection summary.
    async fn hydrate_thread(
        &self,
        scope: &crate::ThreadScope,
        read: PendingRead,
    ) -> Result<ResolvedThread, SessionThreadError> {
        let mut resolved = ResolvedThread {
            thread_id: read.thread_id,
            session: None,
            external: None,
        };
        let mut has_session = false;
        if read.session {
            match self
                .read_thread(ThreadHistoryRequest {
                    scope: scope.clone(),
                    thread_id: resolved.thread_id.clone(),
                })
                .await
            {
                Ok(record) => {
                    has_session = true;
                    resolved.session = Some(Some(record));
                }
                // A message whose thread record is gone (or is another
                // scope's) is not a result.
                Err(SessionThreadError::UnknownThread { .. }) => resolved.session = Some(None),
                Err(error) => return Err(error),
            }
        }
        // A CLI-only thread (a fork or delegated child the orchestrator
        // made) has no session record: its projection summary names it
        // instead.
        if read.summary && !has_session {
            resolved.external = Some(
                self.projection_summary(scope, &resolved.thread_id)
                    .await?
                    .map(|summary| external_thread_record(scope, &summary)),
            );
        }
        Ok(resolved)
    }

    /// Search tier-0 threads, newest activity first, adding their candidates
    /// to `pool` until enough tier-0 threads match to fill the answer or
    /// `OWN_SCAN_MAX_THREADS` were searched. Threads are searched
    /// `OWN_SCAN_CONCURRENCY` at a time but absorbed strictly in listing
    /// order, and the scan stops at the same thread a one-by-one scan would:
    /// searches started past that point are dropped unobserved.
    async fn scan_own_threads(
        &self,
        request: &SearchThreadMessagesRequest,
        terms: &[String],
        pool: &mut CandidatePool,
        groups: &[crate::ThreadSearchResult],
        hydration: &ThreadHydration,
    ) -> Result<(), SessionThreadError> {
        let wanted = clamp_max_threads(request.max_threads);
        let mut found = tier_zero_groups(groups, request);
        let mut searched = 0usize;
        let mut cursor = None;
        let in_groups: HashSet<&ThreadId> = groups.iter().map(|g| &g.thread.thread_id).collect();
        while found < wanted && searched < OWN_SCAN_MAX_THREADS {
            let page = self
                .list_threads_for_scope(crate::ListThreadsForScopeRequest {
                    scope: request.scope.clone(),
                    limit: Some(OWN_SCAN_PAGE),
                    cursor: cursor.take(),
                })
                .await?;
            let own: Vec<ThreadId> = page
                .threads
                .into_iter()
                .filter(|thread| {
                    request.tier_of(thread) == 0 && !in_groups.contains(&thread.thread_id)
                })
                .map(|thread| thread.thread_id)
                .take(OWN_SCAN_MAX_THREADS - searched)
                .collect();
            let mut scans = futures::stream::iter(own)
                .map(|thread_id| async move {
                    self.collect(request, terms, OWN_SCAN_HITS, Some(&thread_id), hydration)
                        .await
                })
                .buffered(OWN_SCAN_CONCURRENCY);
            while let Some(scanned) = scans.next().await {
                let Some(own) = scanned? else {
                    return Ok(());
                };
                searched += 1;
                if own
                    .candidates
                    .iter()
                    .any(|c| term_coverage(&c.text, terms) > 0)
                {
                    found += 1;
                }
                pool.absorb(own);
                if found >= wanted {
                    return Ok(());
                }
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => return Ok(()),
            }
        }
        Ok(())
    }

    /// Ranked rows under `prefix`; `None` when the index is not declared.
    async fn fts_rows(
        &self,
        scope: &crate::ThreadScope,
        prefix: &ScopedPath,
        query: &str,
        limit: u32,
    ) -> Result<Option<Vec<VersionedEntry>>, SessionThreadError> {
        let filter = Filter::FtsRanked {
            key: fs_index_key(SEARCH_TEXT_INDEX_KEY)?,
            query: query.to_string(),
            limit,
        };
        match self
            .filesystem
            .query(
                &scope.to_resource_scope(),
                prefix,
                &filter,
                Page::new(0, limit),
            )
            .await
        {
            Ok(rows) => Ok(Some(rows)),
            Err(error) if is_not_found(&error) => Ok(Some(Vec::new())),
            Err(FilesystemError::Unsupported { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) async fn projection_summary(
        &self,
        scope: &crate::ThreadScope,
        thread_id: &ThreadId,
    ) -> Result<Option<ExternalThreadSummary>, SessionThreadError> {
        let path = projection_summary_path(scope, thread_id)?;
        match self
            .filesystem
            .get(&scope.to_resource_scope(), &path)
            .await?
        {
            Some(row) => Ok(Some(deserialize::<ExternalThreadSummary>(&row.entry.body)?)),
            None => Ok(None),
        }
    }
}

/// Threads listed per page while scanning own threads.
const OWN_SCAN_PAGE: u32 = 100;
/// Own threads searched one by one at most, per search.
const OWN_SCAN_MAX_THREADS: usize = 300;
/// Candidates fetched per own thread.
const OWN_SCAN_HITS: u32 = 20;
/// Own threads searched at once during the scan.
const OWN_SCAN_CONCURRENCY: usize = 8;
/// Threads hydrated at once for one candidate batch.
const HYDRATION_CONCURRENCY: usize = 16;

/// A candidate thread to hydrate, and whether an external projection in the
/// same fetch named it.
struct WantedThread {
    thread_id: ThreadId,
    external: bool,
}

/// The reads a thread still needs in this request.
struct PendingRead {
    thread_id: ThreadId,
    session: bool,
    summary: bool,
}

/// What `PendingRead` found; a `None` field was not read.
struct ResolvedThread {
    thread_id: ThreadId,
    session: Option<Option<SessionThreadRecord>>,
    external: Option<Option<SessionThreadRecord>>,
}

/// Request-local memory of hydrated threads, shared by the narrow fetch, the
/// widened fetch and the own-thread scan of one search. It lives for one
/// request only, so it is never stale across requests; the lock is never
/// held across I/O.
#[derive(Default)]
struct ThreadHydration {
    state: Mutex<HydrationState>,
}

#[derive(Default)]
struct HydrationState {
    /// Session record per thread read so far; `None` is a confirmed miss
    /// (no record, or not this scope's).
    session: HashMap<ThreadId, Option<SessionThreadRecord>>,
    /// For threads without a session record whose summary was looked up:
    /// the record built from it; `None` when there is no summary either.
    external: HashMap<ThreadId, Option<SessionThreadRecord>>,
}

impl ThreadHydration {
    fn state(&self) -> std::sync::MutexGuard<'_, HydrationState> {
        // The guarded maps are only ever inserted into, so a panic while the
        // lock was held leaves them usable.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The reads `wanted` threads still need, in `wanted` order.
    fn pending(&self, wanted: &[WantedThread]) -> Vec<PendingRead> {
        let state = self.state();
        wanted
            .iter()
            .filter_map(|want| {
                let summary = want.external && !state.external.contains_key(&want.thread_id);
                let read = match state.session.get(&want.thread_id) {
                    Some(Some(_)) => return None,
                    Some(None) if !summary => return None,
                    Some(None) => PendingRead {
                        thread_id: want.thread_id.clone(),
                        session: false,
                        summary: true,
                    },
                    None => PendingRead {
                        thread_id: want.thread_id.clone(),
                        session: true,
                        summary,
                    },
                };
                Some(read)
            })
            .collect()
    }

    fn remember(&self, resolved: Vec<ResolvedThread>) {
        let mut state = self.state();
        for thread in resolved {
            if let Some(external) = thread.external {
                state.external.insert(thread.thread_id.clone(), external);
            }
            if let Some(session) = thread.session {
                state.session.insert(thread.thread_id, session);
            }
        }
    }

    /// Records of the `wanted` threads that are results: the session record,
    /// or the summary's when there is none and an external projection in
    /// this fetch named the thread.
    fn records(&self, wanted: &[WantedThread]) -> HashMap<ThreadId, SessionThreadRecord> {
        let state = self.state();
        wanted
            .iter()
            .filter_map(|want| {
                let record = match state.session.get(&want.thread_id)? {
                    Some(session) => session,
                    None if want.external => state.external.get(&want.thread_id)?.as_ref()?,
                    None => return None,
                };
                Some((want.thread_id.clone(), record.clone()))
            })
            .collect()
    }
}

/// Candidates and the records of the threads they belong to.
#[derive(Default)]
struct CandidatePool {
    candidates: Vec<RankedCandidate>,
    threads: HashMap<ThreadId, SessionThreadRecord>,
    saturated: bool,
}

impl CandidatePool {
    fn group(
        &self,
        terms: &[String],
        request: &SearchThreadMessagesRequest,
    ) -> Vec<crate::ThreadSearchResult> {
        group_ranked_candidates(self.candidates.clone(), &self.threads, terms, request)
    }

    /// Add another pool's candidates, ranked after this pool's.
    fn absorb(&mut self, other: CandidatePool) {
        let offset = self.candidates.len();
        self.candidates
            .extend(other.candidates.into_iter().map(|mut c| {
                c.backend_rank += offset;
                c
            }));
        self.threads.extend(other.threads);
    }
}

#[cfg(test)]
mod tests;
