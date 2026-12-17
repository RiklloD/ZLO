//! `t3_thread action="list"` and `action="read"`: an agent finds the
//! threads it may see and reads their latest messages, here or on a linked
//! computer (`environment`). Linked work below full access sees only the
//! threads its link started (the same fence as every other thread call,
//! `crate::peer`), and a link's hidden parent is never listed.

use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::environment_access::PeerLinkAccess;
use serde_json::{Value, json};

use crate::engine::{CallContext, Engine, Result};
use crate::error::OrchestratorError;
use crate::model::*;
use crate::runtime::HistoryRole;
use crate::store::{Cols, s};

/// Threads one list returns at most (and by default).
const LIST_MAX: usize = 50;
const LIST_DEFAULT: usize = 20;
/// Messages one read returns at most (and by default).
const READ_MAX: usize = 100;
const READ_DEFAULT: usize = 20;
/// Characters of one message a read keeps.
const MESSAGE_CHARS: usize = 4_000;

fn role(role: HistoryRole) -> &'static str {
    match role {
        HistoryRole::User => "user",
        HistoryRole::Assistant => "assistant",
        HistoryRole::Tool => "tool",
        HistoryRole::System => "system",
    }
}

impl Engine {
    /// The link a caller's reads are fenced to: linked work below full
    /// access sees only its link's threads. `None`: the caller's scope.
    pub(crate) async fn read_fence(&self, ctx: &CallContext) -> Result<Option<ThreadId>> {
        let origin = match self.store.link_origin(&ctx.thread_id).await? {
            Some(origin) => origin,
            None => match self.store.task_for_child(&ctx.thread_id).await? {
                // A link child's subagent: fenced like the child.
                Some(task) => match self.store.link_origin(&task.root_thread).await? {
                    Some(origin) => origin,
                    None => return Ok(None),
                },
                None => return Ok(None),
            },
        };
        if origin.access == PeerLinkAccess::Full {
            return Ok(None);
        }
        Ok(Some(crate::peer::link_thread_id(&origin.device_id)?))
    }

    /// Whether `thread` lies under `link` (a link child or its descendant).
    pub(crate) async fn under_link(&self, thread: &ThreadId, link: &ThreadId) -> Result<bool> {
        let Some(task) = self.store.task_for_child(thread).await? else {
            return Ok(false);
        };
        Ok(&task.root_thread == link || &task.parent_thread == link)
    }

    /// `t3_thread action="list"`: the newest threads of `scope`, only those
    /// under `fence` when one applies.
    pub(crate) async fn thread_list(
        &self,
        scope: &ThreadScope,
        fence: Option<&ThreadId>,
        limit: Option<usize>,
        query: Option<&str>,
    ) -> Result<Value> {
        let limit = limit.unwrap_or(LIST_DEFAULT).clamp(1, LIST_MAX);
        let mut params = vec![s(scope.tenant_id.as_str()), s(scope.user_id.as_str())];
        if let Some(link) = fence {
            params.push(s(link.as_str()));
        }
        // `search`: the title, or the brief a task started the thread with.
        let matching = match query.map(str::trim).filter(|q| !q.is_empty()) {
            Some(q) => {
                params.push(s(format!("%{}%", like_escape(q))));
                let n = params.len();
                format!(
                    "AND (t.title LIKE ?{n} ESCAPE '\\' OR t.thread_id IN (SELECT k.child_thread \
                       FROM orch_tasks k WHERE k.child_thread IS NOT NULL \
                       AND (k.title LIKE ?{n} ESCAPE '\\' OR k.prompt LIKE ?{n} ESCAPE '\\')))"
                )
            }
            None => String::new(),
        };
        let under = match fence {
            Some(_) => {
                "AND t.thread_id IN (WITH RECURSIVE tree(id) AS ( \
                   SELECT child_thread FROM orch_tasks WHERE parent_thread = ?3 \
                     AND child_thread IS NOT NULL \
                   UNION SELECT k.child_thread FROM orch_tasks k JOIN tree ON k.parent_thread = tree.id \
                     WHERE k.child_thread IS NOT NULL) SELECT id FROM tree)"
            }
            None => "",
        };
        let sql = format!(
            "SELECT t.thread_id, t.title, t.runtime_id, t.provider, t.model, t.turn_state, \
               t.updated_at, (SELECT k.parent_thread FROM orch_tasks k \
                 WHERE k.child_thread = t.thread_id ORDER BY k.created_at LIMIT 1) \
             FROM orch_threads t WHERE t.tenant_id = ?1 AND t.user_id = ?2 \
               AND t.thread_id NOT LIKE '{prefix}%' \
               AND t.thread_id NOT LIKE '{outside}%' {under} {matching} \
             ORDER BY t.updated_at DESC LIMIT {limit}",
            prefix = crate::peer::LINK_THREAD_PREFIX,
            outside = crate::peer::OUTSIDE_AGENT_THREAD_PREFIX,
        );
        let threads = self
            .store
            .rows(&sql, params, |r| {
                let mut c = Cols::new(r);
                let id = c.text()?;
                let title = c.otext()?;
                let runtime = c.text()?;
                let provider = c.otext()?;
                let model = c.otext()?;
                let state = c.text()?;
                let updated = c.int()?;
                // A link or outside-agent child's parent is a hidden holder: none.
                let parent = c.otext()?.filter(|p| {
                    !crate::peer::is_link_thread_id(p)
                        && !crate::peer::is_outside_agent_thread_id(p)
                });
                Ok(json!({
                    "threadId": id, "title": title, "runtime": runtime, "provider": provider,
                    "model": model, "state": state, "running": state == "running",
                    "updatedAt": updated, "parentThreadId": parent,
                }))
            })
            .await?;
        let mut list = json!({"threads": threads, "fenced": fence.is_some()});
        if fence.is_some() {
            list["note"] = json!(FENCED_LIST_NOTE);
        }
        Ok(list)
    }

    /// `t3_thread action="read"`: the latest `limit` messages of `thread`
    /// (tool calls and results included), oldest first.
    pub(crate) async fn thread_read(
        &self,
        ctx: &CallContext,
        thread: &ThreadId,
        limit: Option<usize>,
    ) -> Result<Value> {
        if crate::peer::is_link_thread_id(thread.as_str())
            || crate::peer::is_outside_agent_thread_id(thread.as_str())
        {
            return Err(OrchestratorError::not_found(
                "thread_not_found",
                format!("No thread {thread} for this user."),
            ));
        }
        if let Some(link) = self.read_fence(ctx).await?
            && !self.under_link(thread, &link).await?
        {
            return Err(OrchestratorError::request(
                "peer_refused",
                "This link may only read threads it started.",
            ));
        }
        let record = self.owned_thread(thread, &ctx.scope).await?;
        let limit = limit.unwrap_or(READ_DEFAULT).clamp(1, READ_MAX);
        let messages = self.history(&record).await?;
        let visible: Vec<_> = messages.iter().filter(|m| !m.hidden).collect();
        let total = visible.len();
        let latest: Vec<Value> = visible
            .into_iter()
            .skip(total.saturating_sub(limit))
            .map(|m| {
                json!({
                    "role": role(m.role), "text": clip(&m.text, MESSAGE_CHARS),
                    "toolCalls": m.tool_calls, "runId": m.run_id, "at": m.at,
                })
            })
            .collect();
        Ok(json!({
            "threadId": thread.as_str(), "title": record.title,
            "state": record.turn_state.as_str(), "running": record.is_running(),
            "messages": latest, "total": total, "truncated": total > limit,
        }))
    }

    /// `t3_thread action="list"` (or `search` with `query`) for `ctx`,
    /// fenced like its reads.
    pub(crate) async fn thread_list_for(
        &self,
        ctx: &CallContext,
        limit: Option<usize>,
        query: Option<&str>,
    ) -> Result<Value> {
        let fence = self.read_fence(ctx).await?;
        self.thread_list(&ctx.scope, fence.as_ref(), limit, query)
            .await
    }

    /// `t3_thread action="search" environment="all"`: this computer and
    /// every active link, newest first. A computer that does not answer is
    /// named under `unreachable`, never fails the search.
    pub(crate) async fn search_everywhere(
        &self,
        ctx: &CallContext,
        input: &Value,
    ) -> Result<Value> {
        let query = input["query"]
            .as_str()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .ok_or_else(|| OrchestratorError::invalid("query is required"))?;
        let limit = limit_arg(input).unwrap_or(LIST_DEFAULT).clamp(1, LIST_MAX);
        let mut local_input = input.clone();
        if let Some(map) = local_input.as_object_mut() {
            map.remove("environment");
        }
        let here = self.thread_list_for(ctx, Some(limit), Some(query)).await?;
        let mut threads = tagged(&here, "local");
        let links = self.active_links().await?;
        let peers = self.peers()?;
        let mut tasks = tokio::task::JoinSet::new();
        let mut unreachable = Vec::new();
        for link in links {
            if self.peer_liveness.known(&link.environment_id) == Some(false) {
                unreachable.push(json!({"environment": link.label, "message": "offline lately"}));
                continue;
            }
            let request = self
                .peer_request(ctx, "t3_thread", local_input.clone())
                .await?;
            let peers = peers.clone();
            tasks.spawn(async move {
                let res = tokio::time::timeout(
                    std::time::Duration::from_secs(15),
                    peers.call_tool(&link.environment_id, "t3_thread", request),
                )
                .await;
                (link, res)
            });
        }
        let mut fenced = Vec::new();
        while let Some(joined) = tasks.join_next().await {
            let Ok((link, outcome)) = joined else {
                continue;
            };
            let label = link.label;
            match outcome {
                Ok(answer) => {
                    self.peer_liveness.record(&link.environment_id, &answer);
                    match answer {
                        Ok(found) if found["ok"] != Value::Bool(false) => {
                            if found["fenced"] == Value::Bool(true) {
                                // Say why that computer's share is short.
                                fenced.push(json!({"environment": label, "note": found["note"]}));
                            }
                            threads.extend(tagged(&found, &label));
                        }
                        Ok(found) => unreachable
                            .push(json!({"environment": label, "message": found["message"]})),
                        Err(error) => unreachable
                            .push(json!({"environment": label, "message": error.to_string()})),
                    }
                }
                Err(_) => {
                    self.peer_liveness.record::<()>(
                        &link.environment_id,
                        &Err(
                            ironclaw_product_contracts::peer::PeerLinkError::Unreachable(
                                label.clone(),
                            ),
                        ),
                    );
                    unreachable.push(json!({"environment": label, "message": "timed out"}));
                }
            }
        }
        threads.sort_by_key(|t| std::cmp::Reverse(t["updatedAt"].as_i64().unwrap_or(0)));
        threads.truncate(limit);
        let mut view = json!({"threads": threads, "unreachable": unreachable});
        if !fenced.is_empty() {
            view["fenced"] = json!(fenced);
        }
        Ok(view)
    }
}

/// Why a fenced list is short: below full access a link sees only its own work.
const FENCED_LIST_NOTE: &str = "Below full access (Operate or Read only), this lists only threads \
     started by this link; other threads on that computer stay private.";

/// A list's threads, each marked with the computer it is on.
fn tagged(list: &Value, environment: &str) -> Vec<Value> {
    let mut threads = list["threads"].as_array().cloned().unwrap_or_default();
    for thread in &mut threads {
        thread["environment"] = json!(environment);
    }
    threads
}

/// `q` with LIKE's wildcards and its escape character taken literally.
fn like_escape(q: &str) -> String {
    q.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// `limit` from a tool input, when it is a positive count.
pub(crate) fn limit_arg(input: &Value) -> Option<usize> {
    input["limit"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn outside_agent_parent_is_hidden_refuses_turns_and_skips_child_delivery() {
        let h = crate::tests::harness().await;
        let parent_id = ThreadId::new("outside-agent-dev-session1").expect("tid");
        let ctx = crate::tests::ctx(parent_id.as_str());
        let delegated = h
            .engine
            .call_tool(
                "t3_delegate",
                &ctx,
                &json!({ "task": "child work", "mode": "async" }),
            )
            .await;
        let task_id = crate::model::TaskId::new(delegated["taskId"].as_str().expect("taskId"))
            .expect("valid taskId");
        let task = h
            .engine
            .store()
            .task(&task_id)
            .await
            .expect("task")
            .expect("exists");
        assert_eq!(
            task.delivery,
            crate::model::Delivery::Skipped,
            "outside-agent child must skip parent delivery so no ghost turn runs"
        );

        let err = h
            .engine
            .refuse_link_parent(&parent_id)
            .await
            .expect_err("direct turn on outside-agent parent must be refused");
        assert_eq!(err.code(), "outside_agent_parent");

        let listed = h
            .engine
            .thread_list(&ctx.scope, None, None, None)
            .await
            .expect("list");
        let ids: Vec<&str> = listed["threads"]
            .as_array()
            .expect("threads")
            .iter()
            .filter_map(|t| t["threadId"].as_str())
            .collect();
        assert!(
            !ids.contains(&parent_id.as_str()),
            "outside-agent parent must not appear in thread_list: {ids:?}"
        );
        let read_err = h
            .engine
            .thread_read(&ctx, &parent_id, None)
            .await
            .expect_err("thread_read on outside-agent parent must fail");
        assert_eq!(read_err.code(), "thread_not_found");
    }
}
