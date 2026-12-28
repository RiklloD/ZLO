//! Thread operations: the durable queue, send/steer, runs, fork and
//! merge-back, lineage.

use ironclaw_host_api::ids::ThreadId;
use serde_json::{Value, json};

use crate::admission::{Admitted, SendIntent};
use crate::delegation::Target;
use crate::engine::{CallContext, Engine, Result, json_ok};
use crate::error::OrchestratorError;
use crate::handoff;
use crate::model::*;
use crate::profile_runtime::UserTurn;
use crate::runtime::*;

fn require_text(text: &str, field: &str) -> Result<String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(OrchestratorError::invalid(format!("{field} is required")));
    }
    Ok(text.to_string())
}

/// Whether an unattended caller may change `item` (edit, remove, clear,
/// reorder, promote): only an item an unattended run queued, or a
/// schedule's own fire. What a person or an attended agent queued is theirs.
pub(crate) fn unattended_may_touch(item: &QueueItem) -> bool {
    item.unattended || item.created_by == Author::Schedule
}

/// The model-visible refusal of an unattended caller's `action` on an item
/// it may not touch.
pub(crate) fn queue_refused(action: &str) -> OrchestratorError {
    OrchestratorError::request(
        "queue_refused",
        format!(
            "A run nobody started by hand can't {action} a message a person (or an attended \
             agent) queued. Leave it as it is; queue your own message with action='add'."
        ),
    )
}

impl Engine {
    // ── queue ───────────────────────────────────────────────────────────

    pub async fn queue_list(&self, thread: &ThreadId) -> Result<Value> {
        let hold = self.store.hold(thread).await?;
        // Clients poll this document; a thread off IronClaw's loop has no run
        // stream, so its runtime and turn state ride along.
        let record = self.store.thread(thread).await?;
        let items: Vec<Value> = self
            .store
            .queue(thread, false)
            .await?
            .iter()
            .enumerate()
            .map(|(i, q)| {
                json!({"id": q.id.as_str(), "text": q.text, "position": i + 1, "status": q.status.as_str(),
                       "createdAt": q.created_at, "updatedAt": q.updated_at, "createdBy": q.created_by.as_str(),
                       "kind": q.kind.as_str(), "steerRun": q.steer_run})
            })
            .collect();
        Ok(json!({"threadId": thread.as_str(), "held": hold.is_some(),
                  "holdReason": hold.map(HoldReason::as_str), "items": items,
                  "runtime": record.as_ref().map(|t| t.runtime_id.as_str()),
                  "running": record.as_ref().is_some_and(ThreadRecord::is_running),
                  "compacting": self.compacting(thread).await?,
                  "activeRunId": record.as_ref().and_then(|t| t.active_run_id.as_deref())}))
    }

    pub(crate) async fn pending_item(
        &self,
        thread: &ThreadId,
        id: &QueueItemId,
    ) -> Result<QueueItem> {
        let item = self.store.queue_item(thread, id).await?.ok_or_else(|| {
            OrchestratorError::not_found(
                "not_found",
                format!("No queued message {id} in this thread."),
            )
        })?;
        if item.status != QueueStatus::Pending {
            return Err(OrchestratorError::request(
                "not_queued",
                format!("Queued message {id} is already {}.", item.status),
            ));
        }
        Ok(item)
    }

    pub async fn queue_add(&self, thread: &ThreadId, text: &str, author: Author) -> Result<Value> {
        self.queue_add_prepared(thread, text, None, author).await
    }

    /// An agent's queued message (`t3_queue add`, a `queue` send): from a
    /// run nobody started by hand (`unattended`), the turn it becomes runs
    /// unattended too.
    pub(crate) async fn queue_add_from_agent(
        &self,
        thread: &ThreadId,
        text: &str,
        unattended: bool,
    ) -> Result<Value> {
        self.queue_add_with(thread, text, None, Author::Agent, unattended)
            .await
    }

    /// [`Self::queue_add`] with the text the item goes out as
    /// ([`QueueItem::prepared`]); the queue keeps showing `text`.
    pub async fn queue_add_prepared(
        &self,
        thread: &ThreadId,
        text: &str,
        prepared: Option<&str>,
        author: Author,
    ) -> Result<Value> {
        self.queue_add_with(thread, text, prepared, author, false)
            .await
    }

    async fn queue_add_with(
        &self,
        thread: &ThreadId,
        text: &str,
        prepared: Option<&str>,
        author: Author,
        unattended: bool,
    ) -> Result<Value> {
        let text = require_text(text, "text")?;
        self.refuse_moved(thread).await?;
        let id = QueueItemId::generate();
        self.store
            .queue_add_prepared(&id, thread, &text, prepared, author, unattended)
            .await?;
        let mut view = self.queue_list(thread).await?;
        view["queuedId"] = json!(id.as_str());
        Ok(json_ok(view))
    }

    /// The person's edit of a pending item (the desktop's queue): its text,
    /// and what it goes out as (`None`: as written). A schedule's fire keeps
    /// the screen reads the person gave that schedule.
    pub async fn queue_edit(
        &self,
        thread: &ThreadId,
        id: &QueueItemId,
        text: &str,
        prepared: Option<&str>,
    ) -> Result<Value> {
        self.queue_edit_as(thread, id, text, prepared, true).await
    }

    /// The model's edit (`t3_queue edit`): a schedule's fire it rewrites no
    /// longer carries the screen reads the person gave that schedule. An
    /// unattended caller edits only unattended items
    /// ([`unattended_may_touch`]).
    pub(crate) async fn queue_edit_by_agent(
        &self,
        thread: &ThreadId,
        id: &QueueItemId,
        text: &str,
        unattended: bool,
    ) -> Result<Value> {
        if unattended {
            let item = self.pending_item(thread, id).await?;
            if !unattended_may_touch(&item) {
                return Err(queue_refused("edit"));
            }
        }
        self.queue_edit_as(thread, id, text, None, false).await
    }

    async fn queue_edit_as(
        &self,
        thread: &ThreadId,
        id: &QueueItemId,
        text: &str,
        prepared: Option<&str>,
        keep_reads: bool,
    ) -> Result<Value> {
        self.pending_item(thread, id).await?;
        let text = require_text(text, "text")?;
        if !self
            .store
            .queue_edit_prepared(id, &text, prepared, keep_reads)
            .await?
        {
            return Err(OrchestratorError::request(
                "not_queued",
                "The message was sent meanwhile.",
            ));
        }
        self.queue_list(thread).await.map(json_ok)
    }

    pub async fn queue_reorder(
        &self,
        thread: &ThreadId,
        id: &QueueItemId,
        before: Option<&QueueItemId>,
    ) -> Result<Value> {
        self.queue_reorder_by(thread, id, before, false).await
    }

    /// [`Self::queue_reorder`] asked by a model call (`t3_queue reorder`).
    /// An unattended caller moves only an unattended item, and never ahead
    /// of an item it may not touch that was ahead of it.
    pub(crate) async fn queue_reorder_by(
        &self,
        thread: &ThreadId,
        id: &QueueItemId,
        before: Option<&QueueItemId>,
        unattended: bool,
    ) -> Result<Value> {
        let item = self.pending_item(thread, id).await?;
        if unattended {
            if !unattended_may_touch(&item) {
                return Err(queue_refused("reorder"));
            }
            let rest: Vec<QueueItem> = self
                .store
                .queue(thread, false)
                .await?
                .into_iter()
                .filter(|q| q.status == QueueStatus::Pending && &q.id != id)
                .collect();
            let at = before
                .and_then(|b| rest.iter().position(|q| &q.id == b))
                .unwrap_or(rest.len());
            let jumps_a_person = rest
                .iter()
                .enumerate()
                .any(|(i, q)| i >= at && q.position < item.position && !unattended_may_touch(q));
            if jumps_a_person {
                return Err(OrchestratorError::request(
                    "queue_refused",
                    "A run nobody started by hand can't move its message ahead of one a person \
                     (or an attended agent) queued. It can only move it behind them.",
                ));
            }
        }
        self.store.queue_reorder(thread, id, before).await?;
        self.queue_list(thread).await.map(json_ok)
    }

    pub async fn queue_remove(&self, thread: &ThreadId, id: &QueueItemId) -> Result<Value> {
        self.queue_remove_by(thread, id, false).await
    }

    /// [`Self::queue_remove`] asked by a model call: an unattended caller
    /// removes only unattended items.
    pub(crate) async fn queue_remove_by(
        &self,
        thread: &ThreadId,
        id: &QueueItemId,
        unattended: bool,
    ) -> Result<Value> {
        let item = self.pending_item(thread, id).await?;
        if unattended && !unattended_may_touch(&item) {
            return Err(queue_refused("remove"));
        }
        // A drain or Send now may claim it between the check and here.
        if !self
            .store
            .set_queue_status(id, QueueStatus::Pending, QueueStatus::Cancelled)
            .await?
        {
            return Err(OrchestratorError::request(
                "not_queued",
                "The message was sent meanwhile.",
            ));
        }
        self.queue_list(thread).await.map(json_ok)
    }

    pub async fn queue_clear(&self, thread: &ThreadId) -> Result<Value> {
        self.queue_clear_by(thread, false).await
    }

    /// [`Self::queue_clear`] asked by a model call: an unattended caller
    /// clears only unattended items (one statement); what a person or an
    /// attended agent queued stays, and the answer says how many.
    pub(crate) async fn queue_clear_by(
        &self,
        thread: &ThreadId,
        unattended: bool,
    ) -> Result<Value> {
        if !unattended {
            self.store.queue_clear(thread).await?;
            return self.queue_list(thread).await.map(json_ok);
        }
        self.store.queue_clear_unattended(thread).await?;
        let mut view = self.queue_list(thread).await?;
        let kept = view["items"].as_array().map_or(0, |items| {
            items.iter().filter(|i| i["status"] == "pending").count()
        });
        if kept > 0 {
            view["kept"] = json!(kept);
            view["note"] = json!(
                "Only messages a run nobody started by hand queued were cleared; what a person \
                 (or an attended agent) queued stays."
            );
        }
        Ok(json_ok(view))
    }

    /// Releasing an `Interrupted` hold is the Continue action: the cut turn
    /// resumes first, then the queue drains behind it. The person's hold
    /// also takes back a fire they sent next (`send_next`), as a Stop does.
    pub async fn queue_hold(&self, thread: &ThreadId, held: bool) -> Result<Value> {
        self.queue_hold_by(thread, held, false).await
    }

    /// [`Self::queue_hold`] asked by a model call (`t3_queue hold` /
    /// `release`). An unattended caller never lifts a hold a person put (a
    /// hold, a Stop) or a quit left (`Interrupted`, whose release would
    /// resume the cut turn), and its own hold never replaces one already
    /// there.
    pub(crate) async fn queue_hold_by(
        &self,
        thread: &ThreadId,
        held: bool,
        unattended: bool,
    ) -> Result<Value> {
        let current = self.store.hold(thread).await?;
        if unattended && current.is_some() {
            let persons = matches!(
                current,
                Some(HoldReason::User | HoldReason::Stopped | HoldReason::Interrupted)
            );
            if !held && persons {
                return Err(OrchestratorError::request(
                    "release_refused",
                    "A person (or a quit) holds this queue; a run nobody started by hand can't \
                     release it. It stays held until the person releases it.",
                ));
            }
            if held {
                return self.queue_list(thread).await.map(json_ok);
            }
        }
        let was_interrupted = current == Some(HoldReason::Interrupted);
        self.store
            .set_hold(thread, held.then_some(HoldReason::User))
            .await?;
        if held && !unattended {
            self.store.clear_send_next(thread).await?;
        }
        if !held && was_interrupted {
            self.deliver(
                thread,
                crate::restart::CONTINUE_PROMPT.to_string(),
                TurnOrigin::AutoContinue,
                true,
            )
            .await?;
        }
        self.queue_list(thread).await.map(json_ok)
    }

    // ── send ────────────────────────────────────────────────────────────

    /// T3's `t3_thread send`: `auto` starts an idle thread, steers an
    /// active one, or queues behind a turn that cannot take input; `queue`,
    /// `steer` and `restart` are explicit (an explicit steer with no
    /// steerable run is an error). The answer's `delivery` is `started`,
    /// `steered`, `queued` or `restarted`.
    pub async fn send(
        &self,
        ctx: &CallContext,
        thread: &ThreadId,
        text: &str,
        mode: SendMode,
    ) -> Result<Value> {
        let text = require_text(text, "message")?;
        if thread == &ctx.thread_id && mode != SendMode::Queue {
            return Err(OrchestratorError::invalid(
                "Use mode='queue' to send a follow-up to this same thread.",
            ));
        }
        self.refuse_from_side_chat(&ctx.thread_id, thread).await?;
        let record = self.owned_thread(thread, &ctx.scope).await?;
        // Every mode (send, steer, restart, queue) of a moved thread.
        self.refuse_moved(thread).await?;
        // From a run nobody started by hand, the turn this starts (now or
        // from the queue) runs unattended too.
        let unattended = self.caller_unattended(ctx);
        let intent = match mode {
            SendMode::Queue => {
                let mut view = self.queue_add_from_agent(thread, &text, unattended).await?;
                view["delivery"] = json!("queued");
                return Ok(view);
            }
            SendMode::Auto => SendIntent::Auto,
            SendMode::Steer | SendMode::Restart => {
                if !record.is_running() {
                    return Err(OrchestratorError::request(
                        "no_active_run",
                        format!("mode={mode} needs an active turn in the target thread."),
                    ));
                }
                if mode == SendMode::Steer {
                    SendIntent::Steer
                } else {
                    SendIntent::Restart
                }
            }
        };
        let auto = intent == SendIntent::Auto;
        Ok(
            match self.agent_send(thread, &text, intent, unattended).await? {
                Admitted::Refused => json!({"ok": false, "status": "rejected"}),
                Admitted::Turn(UserTurn::Started { .. }) => {
                    json!({"ok": true, "status": "started", "delivery": "started"})
                }
                Admitted::Turn(UserTurn::Restarted { .. }) => {
                    let status = if auto {
                        "steered (restarted)"
                    } else {
                        "restarted"
                    };
                    json!({"ok": true, "status": status, "delivery": "restarted"})
                }
                Admitted::Turn(UserTurn::Steered {
                    waiting_for_turn: true,
                    queued_id,
                    ..
                }) => json!({"ok": true, "status": "steer_when_ready", "delivery": "steered",
                         "queuedId": queued_id.as_ref().map(QueueItemId::as_str)}),
                Admitted::Turn(UserTurn::Steered { steer_id, .. }) => {
                    let status = if auto { "steered (steered)" } else { "steered" };
                    json!({"ok": true, "status": status, "delivery": "steered",
                       "steerId": steer_id.as_ref().map(SteerId::as_str)})
                }
                Admitted::Turn(UserTurn::Queued { queued_id, .. }) => {
                    let mut view = self.queue_list(thread).await?;
                    view["queuedId"] = json!(queued_id.as_str());
                    view["delivery"] = json!("queued");
                    json_ok(view)
                }
            },
        )
    }

    // ── runs, fork, merge-back ──────────────────────────────────────────

    pub async fn runs(&self, thread: &ThreadRecord) -> Result<Value> {
        let messages = self.history(thread).await?;
        let usage = self.store.turn_log(&thread.thread_id, 200).await?;
        Ok(
            json!({"threadId": thread.thread_id.as_str(), "runs": handoff::runs(&messages), "turns": usage}),
        )
    }

    pub async fn fork(
        &self,
        ctx: &CallContext,
        source: &ThreadRecord,
        run: Option<usize>,
        title: Option<&str>,
        target: Option<&Target>,
        created_by: Author,
    ) -> Result<Value> {
        let spec = ForkSpec {
            run,
            title,
            target,
            summary: false,
        };
        self.fork_with(ctx, source, spec, created_by).await
    }

    /// What the person knows `thread` by: the name it was given (by them, the
    /// title model or its first words), else the one it was made with.
    pub(crate) async fn name_of(&self, thread: &ThreadRecord) -> Option<String> {
        let owner = crate::profiles::ProfileOwner::from(&thread.scope);
        match self.store.inbox_title(&owner, &thread.thread_id).await {
            Ok(Some(saved)) => Some(saved.title),
            Ok(None) => thread.title.clone(),
            Err(error) => {
                tracing::debug!(%error, thread = %thread.thread_id, "saved name unreadable");
                thread.title.clone()
            }
        }
    }

    /// A fresh thread seeded with a bounded digest of `source` instead of a
    /// branch of its session: the "new thread from summary" a full context
    /// window offers.
    pub async fn fork_from_summary(
        &self,
        ctx: &CallContext,
        source: &ThreadRecord,
        title: Option<&str>,
        created_by: Author,
    ) -> Result<Value> {
        let spec = ForkSpec {
            run: None,
            title,
            target: None,
            summary: true,
        };
        self.fork_with(ctx, source, spec, created_by).await
    }

    async fn fork_with(
        &self,
        ctx: &CallContext,
        source: &ThreadRecord,
        spec: ForkSpec<'_>,
        created_by: Author,
    ) -> Result<Value> {
        let ForkSpec {
            run,
            title,
            target,
            summary,
        } = spec;
        let messages = self.history(source).await?;
        if messages.is_empty() {
            return Err(OrchestratorError::invalid(
                "Nothing to fork: the thread has no messages yet.",
            ));
        }
        let all_runs = handoff::runs(&messages);
        let cut = handoff::cut_for_run(&messages, run).map_err(OrchestratorError::invalid)?;
        let ordinal = run.unwrap_or(all_runs.len());
        let latest = run.is_none() || run == Some(all_runs.len());
        let source_ctx = CallContext {
            thread_id: source.thread_id.clone(),
            scope: source.scope.clone(),
            provider: source.provider.clone(),
            model: source.model.clone(),
            run_id: None,
            unattended: false,
        };
        if target.is_some_and(|t| t.profile.as_deref().is_some_and(|p| !p.trim().is_empty())) {
            return Err(OrchestratorError::request(
                "profile_unavailable",
                "A fork keeps its source thread's profile; delegate to run as another profile.",
            ));
        }
        let target = target.cloned().unwrap_or_default();
        let crate::delegation::Route {
            runtime: runtime_id,
            provider,
            model,
            effort: route_effort,
        } = self
            .resolve_target(&target, &source_ctx, &source.runtime_id)
            .await?;
        let fork_effort = match crate::delegation::EffortPick::of(&target).or_route(route_effort) {
            Some(effort) => Some(effort),
            None => self.store.thread_effort(&source.thread_id).await?,
        };
        let runtime = self.runtime(&runtime_id)?;
        let source_title = self
            .name_of(source)
            .await
            .unwrap_or_else(|| "thread".into());
        let name = match title.map(str::trim).filter(|t| !t.is_empty()) {
            Some(t) => t.to_string(),
            None if summary => format!("{source_title} (from summary)"),
            None if run.is_some() => format!("{source_title} (fork @ run {ordinal})"),
            None => format!("{source_title} (fork)"),
        };
        let transfer_id = TransferId::generate();
        let request = CreateThread {
            scope: ctx.scope.clone(),
            title: Some(name.clone()),
            provider: provider.clone(),
            model: model.clone(),
            idempotency_key: format!("t3o:{transfer_id}"),
        };
        // A thread that switched runtime has no single native session to branch.
        let want_native = runtime.capabilities().native_fork
            && !summary
            && latest
            && runtime_id == source.runtime_id
            && self.store.segments(&source.thread_id).await?.is_empty();
        let native_created = if want_native {
            match runtime.fork_native(source, request.clone()).await {
                Ok(created) => Some(created),
                // A runtime whose session is not on disk yet (e.g. mid-first-turn)
                // falls back cleanly to portable context handoff.
                Err(crate::runtime::RuntimeError::Unsupported(_)) => None,
                Err(err) => return Err(err.into()),
            }
        } else {
            None
        };
        let (created, strategy, handoff_text) = if let Some(created) = native_created {
            (created, TransferStrategy::NativeFork, None)
        } else {
            let route = format!(
                "{} / {}",
                source.provider.as_deref().unwrap_or("default provider"),
                source.model.as_deref().unwrap_or("default model")
            );
            let budget = self.store.settings().await?.handoff_bytes;
            // A fork of a fork: its history no longer holds the context it was
            // seeded with, so carry that along ahead of its own conversation.
            // One budget covers both: the inheritance gets at most half (its
            // newest part), the conversation the rest.
            let seed = self
                .store
                .fork_origin(&source.thread_id)
                .await?
                .and_then(|o| o.handoff)
                .map(|seed| handoff::clip_inherited(&seed, budget / 2));
            let digest_budget = budget.saturating_sub(seed.as_ref().map_or(0, |s| s.len() + 2));
            let digest = handoff::portable_context(
                &messages[..cut],
                &source_title,
                source.thread_id.as_str(),
                &route,
                "fork",
                digest_budget,
            );
            let text = match seed {
                Some(seed) => format!("{seed}\n\n{digest}"),
                None => digest,
            };
            (
                runtime.create_thread(request).await?,
                TransferStrategy::PortableContext,
                Some(text),
            )
        };
        let native = strategy == TransferStrategy::NativeFork;
        let mut fork = ThreadRecord::new(created.thread_id.clone(), ctx.scope.clone(), runtime_id);
        fork.profile_id = source.profile_id.clone();
        fork.provider = created.provider.or(provider);
        fork.model = created.model.or(model);
        fork.title = Some(name.clone());
        fork.native_session_id = created.native_session_id;
        self.store.ensure_thread(&fork).await?;
        if fork_effort.is_some() {
            self.store
                .set_thread_effort(&fork.thread_id, fork_effort.as_deref())
                .await?;
        }
        let pending = handoff_text.is_some();
        let copied_visible = if native {
            match runtime.history(&fork, crate::engine::HISTORY_LIMIT).await {
                Ok(fork_messages) => handoff::visible_count(&fork_messages),
                Err(error) => {
                    tracing::debug!(%error, "fork history unreadable; counting the source's messages");
                    handoff::visible_count(&messages[..cut]) // safety: a slice of messages, not of text
                }
            }
        } else {
            0
        };
        // A portable fork rides its context on the first message sent in it,
        // so it runs nothing until then and merge-back has no run to skip.
        let point = json!({
            "run": ordinal, "messages": cut,
            "runStatus": all_runs.get(ordinal.saturating_sub(1)).map(|r| r.status),
            "copiedVisible": copied_visible,
            "handoffRuns": 0,
        });
        let now = now_ms();
        self.store
            .insert_transfer(&TransferRecord {
                id: transfer_id.clone(),
                kind: TransferKind::Fork,
                source_thread: source.thread_id.clone(),
                target_thread: Some(fork.thread_id.clone()),
                source_point: Some(point.clone()),
                base_point: None,
                strategy,
                status: if pending {
                    TransferStatus::Pending
                } else {
                    TransferStatus::Consumed
                },
                // The fork cannot adopt a transcript: the handoff waits for the
                // person's first message there instead of starting a turn.
                delivery: TransferDelivery::NextMessage,
                handoff: handoff_text,
                created_by,
                created_at: now,
                consumed_at: (!pending).then_some(now),
                unattended: created_by != Author::User && self.caller_unattended(ctx),
            })
            .await?;
        Ok(json!({
            "ok": true, "forkThreadId": fork.thread_id.as_str(), "title": name,
            "strategy": strategy.as_str(), "sourcePoint": point,
            "provider": fork.provider, "model": fork.model, "transferId": transfer_id.as_str(),
        }))
    }

    pub async fn merge_back(
        &self,
        ctx: &CallContext,
        fork: &ThreadRecord,
        target: Option<&ThreadId>,
        run: Option<usize>,
        delivery: Option<TransferDelivery>,
        created_by: Author,
    ) -> Result<Value> {
        let origin = self.store.fork_origin(&fork.thread_id).await?;
        let target_id = match (target, &origin) {
            (Some(t), _) => t.clone(),
            (None, Some(o)) => o.source_thread.clone(),
            (None, None) => {
                return Err(OrchestratorError::invalid(
                    "This thread is not a fork; pass target_thread explicitly.",
                ));
            }
        };
        if created_by != Author::User {
            self.refuse_from_side_chat(&ctx.thread_id, &target_id)
                .await?;
        }
        self.refuse_moved(&target_id).await?;
        let target_thread = self.owned_thread(&target_id, &ctx.scope).await?;
        let messages = self.history(fork).await?;
        let cut = handoff::cut_for_run(&messages, run).map_err(OrchestratorError::invalid)?;
        let base = match &origin {
            Some(o) if o.source_thread == target_id => {
                let point = o.source_point.clone().unwrap_or(Value::Null);
                let copied = point["copiedVisible"].as_u64().unwrap_or(0) as usize;
                let handoff_runs = point["handoffRuns"].as_u64().unwrap_or(0) as usize;
                let after_copy = handoff::index_after_visible(&messages, copied);
                let rs = handoff::runs(&messages);
                match handoff_runs {
                    0 => after_copy,
                    n => rs
                        .get(n - 1)
                        .map_or(after_copy, |r| r.end_index.max(after_copy)),
                }
            }
            _ => 0,
        }
        .min(cut);
        let fork_title = self.name_of(fork).await.unwrap_or_else(|| "fork".into());
        let text = handoff::delta_context(
            &messages[..cut],
            &fork_title,
            fork.thread_id.as_str(),
            base,
            self.store.settings().await?.handoff_bytes,
        );
        // Runtimes here cannot inject hidden context, so `auto` means a context turn.
        let delivery = delivery.unwrap_or(TransferDelivery::Now);
        let transfer_id = TransferId::generate();
        self.store
            .insert_transfer(&TransferRecord {
                id: transfer_id.clone(),
                kind: TransferKind::MergeBack,
                source_thread: fork.thread_id.clone(),
                target_thread: Some(target_thread.thread_id.clone()),
                source_point: Some(json!({"run": run, "messages": cut})),
                base_point: Some(json!({"messages": base})),
                strategy: TransferStrategy::DeltaContext,
                status: TransferStatus::Pending,
                delivery,
                handoff: Some(text.clone()),
                created_by,
                created_at: now_ms(),
                consumed_at: None,
                // A handoff an unattended run made starts an unattended
                // turn on the target (`crate::unattended`); a person's own
                // merge is theirs.
                unattended: created_by != Author::User && self.caller_unattended(ctx),
            })
            .await?;
        Ok(json!({
            "ok": true, "transferId": transfer_id.as_str(), "targetThreadId": target_id.as_str(),
            "delivery": delivery.as_str(), "deltaMessages": cut.saturating_sub(base),
            "handoffBytes": text.len(),
            "note": match delivery {
                TransferDelivery::NextMessage => "Delivered with the next message sent in the target thread.",
                TransferDelivery::Now => "Delivered as a context turn as soon as the target thread is idle.",
            },
        }))
    }

    pub async fn lineage(&self, thread: &ThreadId) -> Result<Value> {
        let rows = self.store.lineage_rows(thread).await?;
        let pick = |kind: TransferKind, outgoing: bool| -> Vec<&TransferRecord> {
            rows.iter()
                .filter(|x| x.kind == kind)
                .filter(|x| {
                    if outgoing {
                        &x.source_thread == thread
                    } else {
                        x.target_thread.as_ref() == Some(thread)
                    }
                })
                .collect()
        };
        // A child knows its parent from the store, not from whichever chat
        // the app happened to open first.
        let delegated_from = match self.store.task_for_child(thread).await? {
            // Read by the child: its result wakes the parent, not this thread.
            Some(task) => Some(self.task_view(&task, None, None).await?),
            None => None,
        };
        Ok(json!({
            "threadId": thread.as_str(),
            "delegatedFrom": delegated_from,
            "forkedFrom": pick(TransferKind::Fork, false).last(),
            "forks": pick(TransferKind::Fork, true),
            "mergesIn": pick(TransferKind::MergeBack, false),
            "mergesOut": pick(TransferKind::MergeBack, true),
        }))
    }
}

/// What a fork copies: up to which run, under which name and route, and
/// whether as a digest rather than a session branch.
struct ForkSpec<'a> {
    run: Option<usize>,
    title: Option<&'a str>,
    target: Option<&'a Target>,
    summary: bool,
}
