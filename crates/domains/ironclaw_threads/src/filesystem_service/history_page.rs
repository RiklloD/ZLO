//! One page of a thread's history, read from the message projections without
//! the rest of the transcript.

use std::collections::HashSet;

use ironclaw_filesystem::{
    Filter, IndexSpec, IndexValue, OrderedPage, OrderedQueryCursor, Page, RootFilesystem,
    SortDirection,
};
use ironclaw_host_api::ids::ThreadId;

use crate::context_projection::{history_messages, history_summary_artifacts};
use crate::contract::submitted_user_run;
use crate::{
    MessageKind, MessageStatus, SessionThreadError, SummaryArtifact, ThreadHistoryPage,
    ThreadHistoryPageRequest, ThreadMessageRecord, ThreadScope,
};

use super::{
    FilesystemSessionThreadService, deserialize, fs_index_key, message_kind_status_index_spec,
    message_sequence_index_spec, messages_root, serde_enum_index_value, thread_partition_filter,
};

/// Submitted user messages read before a page to find the start of the run
/// the page opens in. The previous one is that start, or belongs to another
/// run; a few more cover messages sent while a run was ending.
const EARLIER_RUN_FIRST_READ: usize = 4;

/// Every kind a message row can have: a removed message of any of them hides
/// the summaries that cover it.
const MESSAGE_KINDS: [MessageKind; 7] = [
    MessageKind::User,
    MessageKind::Assistant,
    MessageKind::System,
    MessageKind::Summary,
    MessageKind::CheckpointReference,
    MessageKind::ToolResultReference,
    MessageKind::CapabilityDisplayPreview,
];

impl<F> FilesystemSessionThreadService<F>
where
    F: RootFilesystem + 'static,
{
    pub(super) async fn read_history_page(
        &self,
        request: ThreadHistoryPageRequest,
    ) -> Result<ThreadHistoryPage, SessionThreadError> {
        let ThreadHistoryPageRequest {
            scope,
            thread_id,
            before_sequence,
            limit,
        } = request;
        let thread = self
            .read_thread_versioned(&scope, &thread_id)
            .await?
            .ok_or_else(|| SessionThreadError::UnknownThread {
                thread_id: thread_id.clone(),
            })?
            .0;
        self.ensure_transcript_indexes_migrated(&scope).await?;
        let limit = limit.max(1);
        // One row more than the page tells whether there are older ones.
        let mut newest_first = self
            .messages_before(
                &scope,
                &thread_id,
                message_sequence_index_spec()?,
                thread_partition_filter(&thread_id)?,
                before_sequence,
                limit.saturating_add(1),
            )
            .await?;
        newest_first.reverse();
        let rows = newest_first;
        let page_start = rows.len().saturating_sub(limit);
        let runs_submitted_earlier = self
            .runs_submitted_earlier(&scope, &thread_id, &rows, page_start)
            .await?;
        let summaries = self.list_thread_summaries(&scope, &thread_id).await?;
        let summary_artifacts = self
            .displayed_summaries(&scope, &thread_id, summaries)
            .await?;
        Ok(ThreadHistoryPage {
            thread: self.thread_record_with_index_overlay(thread).await?,
            messages: history_messages(&rows[page_start..]),
            summary_artifacts,
            has_older: page_start > 0,
            runs_submitted_earlier,
        })
    }

    /// Up to `limit` messages below `before`, newest first, from a projection
    /// ordered by sequence within `filter`.
    async fn messages_before(
        &self,
        scope: &ThreadScope,
        thread_id: &ThreadId,
        index: IndexSpec,
        filter: Filter,
        before: Option<u64>,
        limit: usize,
    ) -> Result<Vec<ThreadMessageRecord>, SessionThreadError> {
        let root = messages_root(scope, thread_id)?;
        let mut before = before;
        let mut messages: Vec<ThreadMessageRecord> = Vec::new();
        while messages.len() < limit {
            let wanted = u32::try_from(limit - messages.len())
                .unwrap_or(Page::MAX_LIMIT)
                .min(Page::MAX_LIMIT);
            let mut page = OrderedPage::new(
                index.name.clone(),
                fs_index_key("sequence")?,
                fs_index_key("message_id")?,
                SortDirection::Descending,
                wanted,
            );
            // A bound above every indexed sequence bounds nothing.
            if let Some(sequence) = before.and_then(|sequence| i64::try_from(sequence).ok()) {
                page = page.after(OrderedQueryCursor {
                    value: IndexValue::I64(sequence),
                    // Sorts before every message id: `sequence` itself is out.
                    tie_breaker: IndexValue::Text(String::new()),
                });
            }
            let entries = self
                .filesystem
                .query_ordered(&scope.to_resource_scope(), &root, &filter, &page)
                .await?;
            let count = entries.len();
            for entry in &entries {
                let message = deserialize::<ThreadMessageRecord>(&entry.entry.body)?;
                if before.is_some_and(|before| message.sequence >= before) {
                    return Err(SessionThreadError::Backend(format!(
                        "message sequence projection is out of order at sequence {}",
                        message.sequence
                    )));
                }
                before = Some(message.sequence);
                messages.push(message);
            }
            if count < wanted as usize {
                break;
            }
        }
        Ok(messages)
    }

    /// The runs of the page (`rows[page_start..]`) that had already consumed
    /// a user message before it.
    ///
    /// A thread runs one turn at a time, so that message is among the last
    /// submitted ones before the page. The exception is a message that was
    /// accepted, waited while later ones ran, and then started its run from
    /// its old place. Its run is known by the rows it wrote before the page's
    /// message joined it; only then are all earlier messages looked through.
    async fn runs_submitted_earlier(
        &self,
        scope: &ThreadScope,
        thread_id: &ThreadId,
        rows: &[ThreadMessageRecord],
        page_start: usize,
    ) -> Result<HashSet<String>, SessionThreadError> {
        let mut earlier = HashSet::new();
        if page_start == 0 {
            return Ok(earlier);
        }
        // The page's first submitted message of each run.
        let mut seen = HashSet::new();
        let mut open: Vec<usize> = (page_start..rows.len())
            .filter(|at| submitted_user_run(&rows[*at]).is_some_and(|run| seen.insert(run)))
            .collect();
        if open.is_empty() {
            return Ok(earlier);
        }
        let mut before = rows[page_start].sequence;
        let mut limit = EARLIER_RUN_FIRST_READ;
        loop {
            let submitted = self
                .messages_before(
                    scope,
                    thread_id,
                    message_kind_status_index_spec()?,
                    kind_status_filter(thread_id, MessageKind::User, MessageStatus::Submitted)?,
                    Some(before),
                    limit,
                )
                .await?;
            let found: HashSet<&str> = submitted.iter().filter_map(submitted_user_run).collect();
            open.retain(|at| {
                let run = submitted_user_run(&rows[*at]).unwrap_or_default();
                let is_earlier = found.contains(run);
                if is_earlier {
                    earlier.insert(run.to_string());
                }
                !is_earlier
                    && rows[..*at]
                        .iter()
                        .any(|row| row.turn_run_id.as_deref() == Some(run))
            });
            match submitted.last() {
                Some(oldest) if submitted.len() == limit && !open.is_empty() => {
                    before = oldest.sequence;
                }
                _ => return Ok(earlier),
            }
            limit = Page::MAX_LIMIT as usize;
        }
    }

    /// The summaries as history shows them: one that covers a removed message
    /// loses its text. Only removed messages are read for that.
    async fn displayed_summaries(
        &self,
        scope: &ThreadScope,
        thread_id: &ThreadId,
        summaries: Vec<SummaryArtifact>,
    ) -> Result<Vec<SummaryArtifact>, SessionThreadError> {
        if summaries.is_empty() {
            return Ok(summaries);
        }
        let mut removed = Vec::new();
        for kind in MESSAGE_KINDS {
            for status in [MessageStatus::Redacted, MessageStatus::Deleted] {
                removed.extend(
                    self.messages_before(
                        scope,
                        thread_id,
                        message_kind_status_index_spec()?,
                        kind_status_filter(thread_id, kind, status)?,
                        None,
                        usize::MAX,
                    )
                    .await?,
                );
            }
        }
        Ok(history_summary_artifacts(&removed, summaries))
    }
}

fn kind_status_filter(
    thread_id: &ThreadId,
    kind: MessageKind,
    status: MessageStatus,
) -> Result<Filter, SessionThreadError> {
    Ok(Filter::And(vec![
        thread_partition_filter(thread_id)?,
        Filter::Eq {
            key: fs_index_key("message_kind")?,
            value: IndexValue::Text(serde_enum_index_value(&kind)?),
        },
        Filter::Eq {
            key: fs_index_key("message_status")?,
            value: IndexValue::Text(serde_enum_index_value(&status)?),
        },
    ]))
}
