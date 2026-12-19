//! A thread's timeline through the orchestrator: across provider segments
//! (`stitched`), from a CLI runtime's journal (`external`), or the inner
//! surface's own; then, for a thread carried from another computer
//! (`ironclaw_orchestrator::thread_moves`), its carried rows ahead of its own.
//!
//! Carried rows come before every row of the thread's own, so they are
//! numbered `1..=n` and the thread's own rows move up by `n`. The oldest own
//! page is filled up with the newest carried rows; older carried rows are
//! served on `carried:<end>` cursor pages, newest first like every page.
//! Only the carried rows a page shows are read (by ordinal), never all.

use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::model::ThreadScope;
use ironclaw_product_contracts::surface::{
    ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceErrorCode, ProductSurfaceQueryPage,
    ProductSurfaceQueryRequest,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{OrchestratedProductSurface, external, soft};

const CARRIED_CURSOR: &str = "carried:";

fn limit_of(request: &ProductSurfaceQueryRequest) -> usize {
    request.input["limit"].as_u64().unwrap_or(200).clamp(1, 500) as usize
}

fn cursor_of(request: &ProductSurfaceQueryRequest) -> Option<String> {
    request
        .cursor
        .clone()
        .or_else(|| request.input["cursor"].as_str().map(str::to_string))
}

/// Carried row `i` of `thread`, re-keyed for this computer.
fn carried_row(thread: &ThreadId, i: usize, raw: &str) -> Value {
    let mut row: Value = serde_json::from_str(raw).unwrap_or_else(|error| {
        tracing::debug!(%error, "carried row unreadable; shown as a note");
        json!({"kind": "system", "content": "(a message that could not be read)"})
    });
    row["message_id"] = json!(Uuid::new_v5(
        &Uuid::NAMESPACE_OID,
        format!("{thread}:carried:{i}").as_bytes()
    ));
    row["thread_id"] = json!(thread.as_str());
    row["sequence"] = json!(i + 1);
    row["status"] = json!("finalized");
    row
}

impl OrchestratedProductSurface {
    pub(super) async fn timeline(
        &self,
        caller: ProductSurfaceCaller,
        mut request: ProductSurfaceQueryRequest,
        scope: &ThreadScope,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        let carried = match request.input["thread_id"]
            .as_str()
            .and_then(|raw| ThreadId::new(raw).ok())
        {
            Some(id) if self.engine.owned_thread(&id, scope).await.is_ok() => {
                match self.engine.store().carried_count(&id).await {
                    Ok(n) if n > 0 => Some((id, usize::try_from(n).unwrap_or(usize::MAX))),
                    Ok(_) => None,
                    Err(error) => {
                        soft("carried rows", Err::<(), _>(error));
                        None
                    }
                }
            }
            _ => None,
        };
        let Some((id, n)) = carried else {
            return self.own_timeline(caller, request, scope).await;
        };
        let limit = limit_of(&request);
        let carried_end = cursor_of(&request)
            .and_then(|c| c.strip_prefix(CARRIED_CURSOR).map(str::to_string))
            .map(|end| end.parse::<usize>().unwrap_or(0).min(n));
        let mut page = match carried_end {
            // An older page of carried rows: the envelope from the first own page.
            Some(_) => {
                request.cursor = None;
                request.input["cursor"] = Value::Null;
                request.input["limit"] = json!(1);
                let mut page = self.own_timeline(caller, request, scope).await?;
                if let Some(item) = page.items.first_mut() {
                    item["messages"] = json!([]);
                    item["steer_marks"] = json!([]);
                }
                page
            }
            None => self.own_timeline(caller, request, scope).await?,
        };
        let Some(item) = page.items.first_mut() else {
            return Ok(page);
        };
        let mut messages = match item["messages"].take() {
            Value::Array(messages) => messages,
            _ => Vec::new(),
        };
        for m in &mut messages {
            let own = m["sequence"].as_u64().unwrap_or(0);
            m["sequence"] = json!(own + n as u64);
        }
        let oldest_own = page.next_cursor.is_none() || carried_end.is_some();
        let next = if oldest_own {
            let end = carried_end.unwrap_or(n);
            let room = limit
                .saturating_sub(messages.len())
                .max(usize::from(carried_end.is_some()));
            let start = end.saturating_sub(room);
            let rows = self
                .engine
                .store()
                .carried_rows_page(&id, start as u64, end as u64)
                .await
                .map_err(ProductSurfaceError::internal_from)?;
            let mut shown: Vec<Value> = rows
                .iter()
                .enumerate()
                .map(|(k, raw)| carried_row(&id, start + k, raw))
                .collect();
            shown.append(&mut messages);
            messages = shown;
            (start > 0).then(|| format!("{CARRIED_CURSOR}{start}"))
        } else {
            page.next_cursor.clone()
        };
        item["messages"] = Value::Array(messages);
        item["next_cursor"] = next.clone().map_or(Value::Null, Value::String);
        page.next_cursor = next;
        Ok(page)
    }

    /// The thread's own rows: across segments, from a CLI journal, or inner.
    // safety: product-surface timeline reads, no database writes to make atomic
    async fn own_timeline(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
        scope: &ThreadScope,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        let id = request.input["thread_id"]
            .as_str()
            .and_then(|raw| ThreadId::new(raw).ok());
        // A thread that switched provider reads across its segments.
        if let Some(id) = &id
            && let Ok(thread) = self.engine.owned_thread(id, scope).await
        {
            match self.engine.segments(id).await {
                Ok(segments) if !segments.is_empty() => {
                    return super::super::stitched::timeline(
                        &self.inner,
                        &self.engine,
                        caller,
                        request,
                        &thread,
                        &segments,
                    )
                    .await;
                }
                Ok(_) => {}
                Err(error) => soft("thread segments", Err::<(), _>(error)),
            }
        }
        let Some(id) = id else {
            return self.inner.query(caller, request).await;
        };
        let Some(thread) = self.external(&id, scope).await else {
            return self.inner.query(caller, request).await;
        };
        let limit = limit_of(&request);
        let mut request = request;
        let cursor = cursor_of(&request);
        request.cursor = None;
        request.input["cursor"] = Value::Null;
        let mut history = self
            .engine
            .external_history(&thread)
            .await
            .map_err(ProductSurfaceError::internal_from)?;
        let steers = self
            .engine
            .thread_steers(&id)
            .await
            .map_err(ProductSurfaceError::internal_from)?;
        external::adopt_steer_runs(&mut history, &steers);
        // A fork or delegated child the orchestrator made has no session
        // thread for the inner timeline to read: its own header stands in,
        // for a caller in the thread's project. (Not the agent: one
        // person's threads span their own agent profiles.)
        let in_scope = caller.project_id == thread.scope.project_id;
        let caller_agent_id = caller.agent_id.clone();
        let mut result = match self.inner.query(caller, request).await {
            Ok(result) => result,
            Err(e) if e.code == ProductSurfaceErrorCode::NotFound && in_scope => {
                external::bare_timeline(&thread, caller_agent_id.as_ref()).ok_or(e)?
            }
            Err(e) => return Err(e),
        };
        // Rows over the whole runtime history (stable ids), paged
        // backwards with a `cli:` cursor.
        let mut rows = external::timeline_values(&id, &history);
        external::annotate_steers(&mut rows, &steers);
        let (page, next) = external::page_rows(rows, limit, cursor.as_deref());
        if let Some(item) = result.items.first_mut() {
            item["steer_marks"] = external::steer_marks(&page);
            item["messages"] = Value::Array(page);
            item["next_cursor"] = next.clone().map_or(Value::Null, Value::String);
        }
        result.next_cursor = next;
        Ok(result)
    }
}
