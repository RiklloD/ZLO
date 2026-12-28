//! Outcome generator (`orch_outcomes`) on completed and failed turns.
//!
//! Runs on `TurnCompletedListener::turn_completed`, mirroring `ThreadTitler` in
//! `inbox.rs`:
//! 1. Failed / interrupted turns immediately get an `OutcomeSource::Error` row.
//! 2. Completed turns try a short completion on `BackgroundTask::Outcomes`
//!    (`prompts/outcome.md`), capped to the last 6,000 chars of the final
//!    answer (never raw tool output).
//! 3. Fallback chain: `task_model` -> delegated child's own `summary`
//!    (`OutcomeSource::ChildResult`) -> first 240 chars of the final answer
//!    cut at a sentence boundary (`OutcomeSource::Excerpt`).
//!
//! What ended before any of this was written gets its line once, some time
//! after a start ([`OutcomeGenerator::fill_in`]): from the thread's own final
//! answer, with no model asked, so a long history costs nothing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, PoisonError, Weak};

use ironclaw_host_api::failure::summary::reborn_failure_summary_for_category;
use ironclaw_host_api::ids::{ActivityId, ThreadId};
use ironclaw_orchestrator::engine::{Engine, TurnCompletedListener};
use ironclaw_orchestrator::model::{ProfileId, ThreadRecord, now_ms};
use ironclaw_orchestrator::outcomes::{
    EXCERPT_FALLBACK_CHARS, OUTCOME_SYSTEM_PROMPT, OutcomeRecord, bound_outcome_text, read_result,
};
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_product_contracts::mission::{
    MAX_OUTCOME_CHARS, MadeFile, MissionHintKind, OutcomeSource,
};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceQueryRequest,
};
use ironclaw_product_contracts::task_models::{
    BackgroundTask, TASK_COMPLETE_COMMAND, TaskCompletionRequest, TaskCompletionResult, TaskRoute,
};
use serde::Deserialize;

use super::made::Places;
use super::runtime::IRONCLAW_RUNTIME_ID;
use super::standing::Standings;
use super::workspace::WorkspaceFolders;
use crate::mission_hints::MissionHintBus;
use crate::reborn_services::TIMELINE_VIEW;

/// Maximum trailing characters of the final assistant answer sent to the
/// outcome task model (ARCHITECTURE.md §4).
const ANSWER_INPUT_MAX_CHARS: usize = 6_000;
const ASK_INPUT_MAX_CHARS: usize = 1_000;
const OUTCOME_MAX_TOKENS: u32 = 460;
const TIMELINE_LIMIT: u64 = 40;

#[derive(Deserialize, Default)]
#[serde(default)]
struct TimelineDoc {
    messages: Vec<TimelineMsg>,
}

#[derive(Deserialize)]
struct TimelineMsg {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    content: Option<String>,
}

fn tail_chars(raw: &str, max_chars: usize) -> String {
    let total = raw.chars().count();
    if total <= max_chars {
        return raw.to_string();
    }
    raw.chars().skip(total - max_chars).collect()
}

fn head_chars(raw: &str, max_chars: usize) -> String {
    raw.chars().take(max_chars).collect()
}

/// `dates` are those known in its profile, a line each.
fn build_outcome_prompt(ask: Option<&str>, answer: &str, dates: Option<&str>) -> String {
    let mut out = super::ahead::calendar(super::ahead::today());
    if let Some(dates) = dates {
        out.push_str(&format!("<dates_known>\n{dates}\n</dates_known>\n\n"));
    }
    if let Some(ask) = ask
        && !ask.trim().is_empty()
    {
        out.push_str("<task_ask>\n");
        out.push_str(&head_chars(ask.trim(), ASK_INPUT_MAX_CHARS));
        out.push_str("\n</task_ask>\n\n");
    }
    out.push_str("<final_answer>\n");
    out.push_str(&tail_chars(answer.trim(), ANSWER_INPUT_MAX_CHARS));
    out.push_str("\n</final_answer>");
    out
}

/// The most old threads one start writes a line for.
const FILL_IN_MAX: u32 = 2_000;
/// The most old answers one start looks into for documents.
const LOOK_INTO_MAX: u32 = 300;
/// Between two of them.
const FILL_IN_PAUSE: std::time::Duration = std::time::Duration::from_millis(40);
/// How often it is looked whether a day of the person's has come close.
const LOOK_AHEAD: std::time::Duration = std::time::Duration::from_secs(6 * 3_600);
/// How long after a start the old ones wait: a person who opens the app has
/// the computer to themselves first.
const FILL_IN_AFTER: std::time::Duration = std::time::Duration::from_secs(20);

fn caller_of(thread: &ThreadRecord) -> ProductSurfaceCaller {
    ProductSurfaceCaller::new(
        thread.scope.tenant_id.clone(),
        thread.scope.user_id.clone(),
        thread.scope.agent_id.clone(),
        thread.scope.project_id.clone(),
    )
}

/// Who puts a finished turn in a line.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Writer {
    /// The background task model, else its answer's own first sentences.
    Model,
    /// The answer's own first sentences.
    Excerpt,
}

/// What `outcome` says to a person. A turn that broke off may have left no
/// more than the name of its failure (`model_not_configured`), or that name
/// before the reason (`usage_limit: the weekly limit is reached`).
pub(super) fn in_words(outcome: &OutcomeRecord) -> String {
    let text = outcome.text.trim();
    if outcome.source != OutcomeSource::Error {
        return text.to_string();
    }
    let (name, reason) = text.split_once(':').unwrap_or((text, ""));
    let named = name.contains('_')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !named {
        return text.to_string();
    }
    let reason = reason.trim();
    let mut letters = reason.chars();
    match letters.next() {
        None => reborn_failure_summary_for_category(Some(name)).to_string(),
        Some(first) => {
            let stop = if reason.ends_with(['.', '!', '?']) {
                ""
            } else {
                "."
            };
            format!("{}{}{stop}", first.to_uppercase(), letters.as_str())
        }
    }
}

pub(super) struct OutcomeGenerator {
    engine: Weak<Engine>,
    surface: Weak<dyn ProductSurface>,
    workspace: Arc<dyn WorkspaceFolders>,
    running: StdMutex<HashMap<ThreadId, bool>>,
    mission_hints: Option<Arc<MissionHintBus>>,
    /// Told of everything that ended with a word on it.
    standings: Arc<Standings>,
}

impl OutcomeGenerator {
    fn new(
        engine: Weak<Engine>,
        surface: Weak<dyn ProductSurface>,
        workspace: Arc<dyn WorkspaceFolders>,
        mission_hints: Option<Arc<MissionHintBus>>,
    ) -> Self {
        let hints = mission_hints.clone();
        let standings = Standings::new(engine.clone(), surface.clone(), hints);
        Self {
            engine,
            surface,
            standings,
            workspace,
            running: StdMutex::new(HashMap::new()),
            mission_hints,
        }
    }

    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<ThreadId, bool>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn schedule(self: &Arc<Self>, thread: ThreadRecord) {
        {
            let mut running = self.running();
            if let Some(again) = running.get_mut(&thread.thread_id) {
                *again = true;
                return;
            }
            running.insert(thread.thread_id.clone(), false);
        }
        let generator = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                match generator.generate_if_needed(&thread, Writer::Model).await {
                    Ok(true) => {
                        generator.standings.ended(&thread);
                        if let Some(hints) = &generator.mission_hints {
                            hints.notify_kind(
                                thread.scope.tenant_id.clone(),
                                Some(thread.scope.user_id.clone()),
                                MissionHintKind::Outcome,
                                Some(thread.thread_id.as_str().to_string()),
                            );
                        }
                    }
                    Ok(false) => {}
                    Err(error) => {
                        tracing::debug!(?error, thread_id = %thread.thread_id, "outcome generation skipped");
                    }
                }
                let mut running = generator.running();
                match running.get_mut(&thread.thread_id) {
                    Some(again) if *again => *again = false,
                    _ => {
                        running.remove(&thread.thread_id);
                        break;
                    }
                }
            }
        });
    }

    /// Write the missing line of every thread that ended without one, the
    /// latest first, a few at a time so nobody waits for it. Returns how many
    /// were written.
    pub(super) async fn fill_in(&self) -> usize {
        let Some(engine) = self.engine.upgrade() else {
            return 0;
        };
        let ids = match engine.store().threads_without_outcome(FILL_IN_MAX).await {
            Ok(ids) => ids,
            Err(error) => {
                tracing::debug!(%error, "threads without an outcome not listed");
                return 0;
            }
        };
        let mut written = 0;
        // One word to each person's clients, once all is there.
        let mut owners = Vec::new();
        for id in ids {
            let thread = match engine.store().thread(&id).await {
                Ok(Some(thread)) => thread,
                Ok(None) => continue,
                Err(error) => {
                    tracing::debug!(%error, thread_id = %id, "thread not read for its outcome");
                    continue;
                }
            };
            match self.generate_if_needed(&thread, Writer::Excerpt).await {
                Ok(true) => {
                    written += 1;
                    let owner = (thread.scope.tenant_id, thread.scope.user_id);
                    if !owners.contains(&owner) {
                        owners.push(owner);
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::debug!(?error, thread_id = %id, "old outcome not written");
                }
            }
            tokio::time::sleep(FILL_IN_PAUSE).await;
        }
        if let Some(hints) = &self.mission_hints {
            for (tenant, user) in owners {
                hints.notify_kind(tenant, Some(user), MissionHintKind::Outcome, None);
            }
        }
        written
    }

    /// Look into the latest answer of threads that got their line before
    /// documents were kept, so what was made last week is a press away too.
    /// Returns how many of them had made something.
    pub(super) async fn look_into_old(&self) -> usize {
        let (Some(engine), Some(surface)) = (self.engine.upgrade(), self.surface.upgrade()) else {
            return 0;
        };
        let store = engine.store();
        let rows = match store.outcomes_not_looked_into(LOOK_INTO_MAX).await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::debug!(%error, "old outcomes not listed");
                return 0;
            }
        };
        let mut found = 0;
        let mut owners = Vec::new();
        for (id, run) in rows {
            let Ok(Some(thread)) = store.thread(&id).await else {
                continue; // silent-ok: a thread that is gone has nothing to show
            };
            let caller = caller_of(&thread);
            let (_, answer) = read_ask_and_final_answer(surface.as_ref(), &caller, &id).await;
            let made = match &answer {
                Some(answer) => self.made_in(&engine, &thread, &caller, answer).await,
                None => Vec::new(),
            };
            match store.record_made(&id, &run, &made).await {
                Ok(true) if !made.is_empty() => {
                    found += 1;
                    let owner = (thread.scope.tenant_id, thread.scope.user_id);
                    if !owners.contains(&owner) {
                        owners.push(owner);
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::debug!(%error, thread_id = %id, "documents of an old thread not kept");
                }
            }
            tokio::time::sleep(FILL_IN_PAUSE).await;
        }
        if let Some(hints) = &self.mission_hints {
            for (tenant, user) in owners {
                hints.notify_kind(tenant, Some(user), MissionHintKind::Outcome, None);
            }
        }
        found
    }

    /// The documents `answer` hands over, looked up on this computer's disk.
    async fn made_in(
        &self,
        engine: &Engine,
        thread: &ThreadRecord,
        caller: &ProductSurfaceCaller,
        answer: &str,
    ) -> Vec<MadeFile> {
        let id = &thread.thread_id;
        let free = thread.runtime_id.as_str() != IRONCLAW_RUNTIME_ID;
        let project = if free {
            None
        } else {
            self.workspace.project_folder(id).await
        };
        let folder = match (project, engine.thread_cwd(thread).await) {
            (Some(project), _) => Some(project),
            (None, Ok(folder)) => folder,
            (None, Err(error)) => {
                tracing::debug!(%error, thread_id = %id, "no folder to look for documents in");
                None
            }
        };
        let places = Places {
            folder,
            workspace: self.workspace.host_folder(caller),
            home: std::env::home_dir(),
            free,
        };
        let (answer, since) = (answer.to_string(), thread.created_at);
        let looked = tokio::task::spawn_blocking(move || places.made_in(&answer, since)).await;
        looked.unwrap_or_else(|error| {
            tracing::debug!(%error, "documents of an answer not looked up");
            Vec::new()
        })
    }

    async fn generate_if_needed(
        &self,
        thread: &ThreadRecord,
        writer: Writer,
    ) -> Result<bool, ProductSurfaceError> {
        let (Some(engine), Some(surface)) = (self.engine.upgrade(), self.surface.upgrade()) else {
            return Ok(false);
        };
        let store = engine.store();
        let id = &thread.thread_id;
        let Some(turn) = store
            .latest_turn_info(id)
            .await
            .map_err(ProductSurfaceError::internal_from)?
        else {
            return Ok(false);
        };
        // It ended only to wait for an answer: nothing came of it yet.
        let asks = store.open_questions(id).await;
        if !asks.map_err(ProductSurfaceError::internal_from)?.is_empty() {
            return Ok(false);
        }
        let run_key = turn.run_id.clone().unwrap_or_else(|| turn.turn_id.clone());
        if store
            .has_outcome(id, &run_key)
            .await
            .map_err(ProductSurfaceError::internal_from)?
        {
            return Ok(false);
        }
        // What it changed is told with the line, not some time after it.
        engine.code_settled(id).await;

        // An old line is as old as its turn.
        let created_at = match writer {
            Writer::Model => now_ms(),
            Writer::Excerpt => turn.ended_at,
        };

        // Failed or interrupted turns write an Error outcome directly so broken
        // nodes explain why they stopped without opening the transcript.
        if turn.status == "failed" || turn.status == "interrupted" {
            let reason = turn
                .error
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(if turn.status == "interrupted" {
                    "Turn interrupted before finishing."
                } else {
                    "Turn failed before producing an answer."
                });
            let record = OutcomeRecord {
                thread_id: id.clone(),
                run_id: run_key,
                text: reason.to_string(),
                source: OutcomeSource::Error,
                created_at,
                made: Some(Vec::new()),
                changed: None,
                next: Vec::new(),
            };
            return store
                .record_outcome(&record)
                .await
                .map_err(ProductSurfaceError::internal_from);
        }

        if turn.status != "completed" {
            return Ok(false);
        }

        let caller = caller_of(thread);
        let (ask, answer) = read_ask_and_final_answer(surface.as_ref(), &caller, id).await;
        let made = match &answer {
            Some(answer) => Some(self.made_in(&engine, thread, &caller, answer).await),
            None => Some(Vec::new()),
        };

        // A helper reports to whoever sent it, and Nova speaks for herself:
        // neither needs a model to say it again.
        let child = store.task_for_child(id).await.ok().flatten();
        let writer = match writer {
            Writer::Model if child.is_some() || thread.host_tools_only() => Writer::Excerpt,
            writer => writer,
        };

        // 1. Try cheap task model (`BackgroundTask::Outcomes`).
        if writer == Writer::Model
            && let Some(answer_text) = answer.as_deref().filter(|s| !s.trim().is_empty())
        {
            let dates = super::ahead::known(&engine, thread).await;
            let completion = TaskCompletionRequest {
                task: BackgroundTask::Outcomes,
                on: TaskRoute::Own,
                system: OUTCOME_SYSTEM_PROMPT.to_string(),
                prompt: build_outcome_prompt(ask.as_deref(), answer_text, dates.as_deref()),
                max_tokens: OUTCOME_MAX_TOKENS,
            };
            if let Ok(input) = serde_json::to_value(completion)
                && let Ok(cap_id) = TASK_COMPLETE_COMMAND.capability_id()
                && let Ok(response) = surface
                    .invoke(
                        caller.clone(),
                        ProductSurfaceInvokeRequest {
                            operation_id: cap_id,
                            input,
                            activity_id: ActivityId::new(),
                        },
                    )
                    .await
                && let Ok(result) = serde_json::from_value::<TaskCompletionResult>(response.output)
                && let Some(note) = result.text.as_deref().and_then(read_result)
            {
                super::ahead::note(&engine, thread, &note.dates, (ask.as_deref(), answer_text))
                    .await;
                let record = OutcomeRecord {
                    thread_id: id.clone(),
                    run_id: run_key,
                    text: note.text,
                    source: OutcomeSource::TaskModel,
                    created_at,
                    made,
                    changed: None,
                    next: note.next,
                };
                return store
                    .record_outcome(&record)
                    .await
                    .map_err(ProductSurfaceError::internal_from);
            }
        }

        // 2. Fallback: delegated child's own result.
        if let Some(task) = child
            && let Some(summary) = task
                .result
                .as_deref()
                .and_then(|s| bound_outcome_text(s, MAX_OUTCOME_CHARS))
        {
            let record = OutcomeRecord {
                thread_id: id.clone(),
                run_id: run_key,
                text: summary,
                source: OutcomeSource::ChildResult,
                created_at,
                made,
                changed: None,
                next: Vec::new(),
            };
            return store
                .record_outcome(&record)
                .await
                .map_err(ProductSurfaceError::internal_from);
        }

        // 3. Fallback: first 240 chars of final answer cut at sentence end.
        if let Some(excerpt) = answer
            .as_deref()
            .and_then(|a| bound_outcome_text(a, EXCERPT_FALLBACK_CHARS))
        {
            let record = OutcomeRecord {
                thread_id: id.clone(),
                run_id: run_key,
                text: excerpt,
                source: OutcomeSource::Excerpt,
                created_at,
                made,
                changed: None,
                next: Vec::new(),
            };
            return store
                .record_outcome(&record)
                .await
                .map_err(ProductSurfaceError::internal_from);
        }

        Ok(false)
    }
}

/// Before the first message, after the last one.
pub(super) const BEGAN: &str = "\n\n(It began with: ";

/// Read the first user ask and the final assistant answer (never tool output)
/// from the thread's scoped timeline view.
pub(super) async fn read_ask_and_final_answer(
    surface: &dyn ProductSurface,
    caller: &ProductSurfaceCaller,
    thread_id: &ThreadId,
) -> (Option<String>, Option<String>) {
    let request = ProductSurfaceQueryRequest {
        view_id: TIMELINE_VIEW.id.to_string(),
        input: serde_json::json!({
            "thread_id": thread_id.as_str(),
            "limit": TIMELINE_LIMIT,
        }),
        cursor: None,
        limit: None,
    };
    let Ok(page) = surface.query(caller.clone(), request).await else {
        return (None, None);
    };
    let Some(item) = page.items.into_iter().next() else {
        return (None, None);
    };
    let Ok(doc) = serde_json::from_value::<TimelineDoc>(item) else {
        return (None, None);
    };
    let mut asked = doc
        .messages
        .iter()
        .filter(|m| m.kind == "user")
        .filter_map(|m| m.content.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    // What it was all about, and what was asked last: that is answered.
    let ask = match (asked.next(), asked.next_back()) {
        (Some(first), Some(last)) => Some(format!("{last}{BEGAN}{first})")),
        (first, _) => first.map(str::to_string),
    };
    let answer = doc
        .messages
        .iter()
        .rev()
        .find(|m| m.kind == "assistant")
        .and_then(|m| m.content.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    (ask, answer)
}

struct OutcomeOnCompletion(Arc<OutcomeGenerator>);

impl TurnCompletedListener for OutcomeOnCompletion {
    fn turn_completed(&self, thread: &ThreadRecord) {
        self.0.schedule(thread.clone());
    }

    /// Why it stopped is written at once, so "Stopped" says it.
    fn turn_stopped(&self, thread: &ThreadRecord) {
        self.0.schedule(thread.clone());
    }

    fn profile_changed(&self, owner: &ProfileOwner, profile: &ProfileId) {
        self.0.standings.behind(owner.clone(), profile.clone());
    }

    fn busy(&self, thread: &ThreadId) -> bool {
        self.0.running().contains_key(thread)
    }
}

/// Wire outcome generation onto `engine`'s turn-completed listener list.
pub(super) fn outcomes_on_completion(
    engine: &Arc<Engine>,
    surface: &Arc<dyn ProductSurface>,
    workspace: Arc<dyn WorkspaceFolders>,
    mission_hints: Option<Arc<MissionHintBus>>,
) -> Arc<OutcomeGenerator> {
    let generator = Arc::new(OutcomeGenerator::new(
        Arc::downgrade(engine),
        Arc::downgrade(surface),
        workspace,
        mission_hints,
    ));
    engine.add_turn_listener(Arc::new(OutcomeOnCompletion(Arc::clone(&generator))));
    let old = Arc::clone(&generator);
    tokio::spawn(async move {
        tokio::time::sleep(FILL_IN_AFTER).await;
        let written = old.fill_in().await;
        let found = old.look_into_old().await;
        if written + found > 0 {
            tracing::debug!(written, found, "old threads have an outcome now");
        }
        let notes = old.standings.fill_in().await;
        tracing::debug!(notes, "profiles say where they stand");
        let weak = Arc::downgrade(&old);
        drop(old);
        while let Some(writer) = weak.upgrade() {
            let notes = writer.standings.for_days_ahead().await;
            tracing::debug!(notes, "profiles think of the days that came close");
            drop(writer);
            tokio::time::sleep(LOOK_AHEAD).await;
        }
    });
    generator
}
