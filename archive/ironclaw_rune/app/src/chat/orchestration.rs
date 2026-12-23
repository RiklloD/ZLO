//! Orchestration around the open thread: subagent rows inline in the
//! transcript (each where its turn launched it), the context strip (delegated from, forked from with Merge back,
//! usage-limit countdown, paused after Stop, interrupted with Continue,
//! queued follow-ups), the queue panel and the Fork action. The views are in
//! `orchestration/view.rs`.
//!
//! Refresh is event-driven: on open, when the thread's stream reports a run
//! end or a timeline reload, and after every mutation here. While a turn
//! runs or a child task is live, a slow poll re-reads tasks and queue, and
//! only while the app window is in front. An idle thread schedules nothing.
//!
//! Every chat has its own: the open one and each side chat in its right
//! pane. Functions take the chat's
//! thread id and find it again with `chat::chat_for`; replies for a chat
//! that closed meanwhile are dropped.
//!
//! # Entry points (the chat calls these)
//!
//! - `opened(s, id)`: after a chat starts.
//! - `refresh(s, id)`: when the stream reports a run end or a timeline reload.
//! - `ensure_poll(s, id)`: after a send starts a run.
//! - `fork(s, id, at_run: Option<u32>)`, `cancel_task(s, id, task_id)`.
//! - `running_run(s, id)`, `thread_runtime(s, id)`, `tail_summary(s, id)`
//!   (the jump-to-end button).
//! - Views: `composer(s, chat, k) -> Option<El>` above the composer,
//!   `tail(s, chat, k) -> Option<El>` as the
//!   transcript's last row.

mod view;

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use zlo_client::ClientError;
use zlo_client::orchestration::{ForkOptions, Lineage, QueueAction, QueueDoc, TaskView};

use crate::jobs;
use crate::state::State;

pub(crate) use view::subagent_version;
pub use view::{composer, subagent_row, tail};

/// Poll period while something is moving. Also the granularity of elapsed
/// and countdown labels, which only repaint when data arrives.
const POLL: Duration = Duration::from_secs(4);

#[derive(Default)]
pub struct OrchestrationState {
    pub tasks: Vec<TaskView>,
    pub(crate) queue: QueueDoc,
    pub lineage: Lineage,
    lineage_loaded: bool,
    /// A queued message being edited in the composer.
    pub(crate) editing: Option<super::steer::Editing>,
    /// The queue panel shows every queued message, not the first two.
    pub(crate) queue_expanded: bool,
    /// When Stop was pressed: the button in its place waits out
    /// `steer::STOP_CLICK_GUARD` before it takes a click.
    pub(crate) stopped_at: Option<std::time::Instant>,
    /// Delegate calls the transcript saw finish, as last counted: a new
    /// one re-reads the tasks at once (`chat::refresh_rows`).
    pub(crate) delegate_calls: usize,
    /// A mutation is in flight; its buttons wait for it.
    pub(crate) busy: bool,
    /// Merge-back outcome, shown in the strip until the next action.
    pub(crate) note: Option<String>,
    loading: bool,
    /// Another refresh was asked for while one was in flight.
    stale: bool,
    polling: bool,
    /// This chat's extras, as opposed to an earlier chat of the same thread
    /// (closed and reopened): replies and poll ticks of that one stop.
    instance: jobs::Instance,
}

thread_local! {
    /// Child thread → the task that created it, for threads delegated from a
    /// thread opened in this session. The routes give a parent its children
    /// but not a child its parent, so this is how a child knows "delegated
    /// from". UI thread only.
    static DELEGATIONS: RefCell<Delegations> = RefCell::default();
}

/// Delegations remembered at most: a long session opening many delegating
/// threads forgets the oldest first.
const DELEGATIONS_MAX: usize = 512;

/// [`DELEGATIONS`]: child thread → task, oldest first.
#[derive(Default)]
struct Delegations {
    by_child: HashMap<String, TaskView>,
    order: std::collections::VecDeque<String>,
}

impl Delegations {
    fn insert(&mut self, child: String, task: TaskView) {
        if self.by_child.insert(child.clone(), task).is_none() {
            self.order.push_back(child);
        }
        while self.order.len() > DELEGATIONS_MAX {
            if let Some(old) = self.order.pop_front() {
                self.by_child.remove(&old);
            }
        }
    }
}

/// The task that delegated `thread_id`, if this session saw it.
pub(crate) fn delegation(thread_id: &str) -> Option<TaskView> {
    DELEGATIONS.with(|d| d.borrow().by_child.get(thread_id).cloned())
}

/// A computer switch: the old computer's delegations name its threads, not
/// the new one's.
pub(crate) fn forget_delegations() {
    DELEGATIONS.with(|d| *d.borrow_mut() = Delegations::default());
}

struct Snapshot {
    tasks: Result<Vec<TaskView>, ClientError>,
    queue: Result<QueueDoc, ClientError>,
    lineage: Option<Result<Lineage, ClientError>>,
}

/// The orchestration of the chat showing `thread_id` (main or side), only
/// while that chat is still open.
fn slot<'a>(s: &'a mut State, thread_id: &str) -> Option<&'a mut OrchestrationState> {
    crate::chat::chat_for(s, thread_id).map(|c| &mut c.orchestration)
}

impl OrchestrationState {
    /// Within the Stop click guard: a click on the send button is ignored.
    pub(crate) fn stop_guard(&self) -> bool {
        self.stopped_at
            .is_some_and(|at| at.elapsed() < crate::chat::steer::STOP_CLICK_GUARD)
    }
}

/// The chat extras instance showing `thread_id` now, for a reply to check
/// with [`slot_of`] (goals and orchestration share it).
pub(crate) fn instance_of(s: &mut State, thread_id: &str) -> Option<jobs::Instance> {
    slot(s, thread_id).map(|o| o.instance)
}

/// `o`'s instance, for a reply to check with [`is_current`].
pub(crate) fn instance_of_state(o: &OrchestrationState) -> jobs::Instance {
    o.instance
}

/// Whether `instance` is still the chat extras showing `thread_id`.
pub(crate) fn is_current(s: &mut State, thread_id: &str, instance: jobs::Instance) -> bool {
    slot_of(s, thread_id, instance).is_some()
}

/// [`slot`], only while it is the instance that asked.
fn slot_of<'a>(
    s: &'a mut State,
    thread_id: &str,
    instance: jobs::Instance,
) -> Option<&'a mut OrchestrationState> {
    slot(s, thread_id).filter(|o| o.instance == instance)
}

/// The chat opened: read everything once.
pub fn opened(s: &mut State, id: &str) {
    crate::chat::steer::recover(s, id);
    refresh(s, id);
}

/// Re-read tasks and queue (and lineage until loaded), and the goal.
/// Coalesces: a call during a refresh only marks it stale.
pub fn refresh(s: &mut State, id: &str) {
    crate::chat::goals::load(s, id);
    let Some(o) = slot(s, id) else { return };
    let thread_id = id.to_string();
    if o.loading {
        o.stale = true;
        return;
    }
    o.loading = true;
    let instance = o.instance;
    // A merge waiting for the next message turns sent once it is.
    let want_lineage =
        !o.lineage_loaded || o.lineage.merges_in.iter().any(|m| m.status == "pending");
    let asked = thread_id.clone();
    jobs::run(
        s,
        "orchestration",
        move |c| async move {
            let (tasks, queue) =
                tokio::join!(c.thread_tasks(&thread_id), c.thread_queue(&thread_id));
            let lineage = match want_lineage {
                true => Some(c.thread_lineage(&thread_id).await),
                false => None,
            };
            Ok(Snapshot {
                tasks: tasks.map(|t| t.tasks),
                queue,
                lineage,
            })
        },
        move |s, result: Result<Snapshot, ClientError>, _| match result {
            Ok(snapshot) => apply_snapshot(s, &asked, instance, snapshot),
            Err(e) => {
                tracing::debug!(error = %e, "orchestration refresh failed");
                if let Some(o) = slot_of(s, &asked, instance) {
                    o.loading = false;
                }
            }
        },
    );
}

fn apply_snapshot(s: &mut State, asked: &str, instance: jobs::Instance, snap: Snapshot) {
    let embedded = crate::chat::embedded(s, asked);
    let Some(o) = slot_of(s, asked, instance) else {
        return;
    };
    let mut reload_timeline = false;
    let mut stopped_run = None;
    let mut edit_gone = false;
    let mut queue_read = false;
    let (mut load_prefix, mut load_merge_list) = (false, false);
    let mut hide_before_ms: Option<Option<i64>> = None;
    o.loading = false;
    // silent-ok: a thread the orchestrator has not seen yet (no message
    // sent) answers 404, as does an older gateway; both mean "nothing".
    match snap.tasks {
        Ok(tasks) => o.tasks = tasks,
        Err(e) if e.is_not_found() => o.tasks.clear(),
        Err(e) => tracing::debug!(error = %e, "thread tasks refresh failed"),
    }
    match snap.queue {
        Ok(queue) => {
            // An external turn shows up only here: reload its transcript
            // while it runs and once more when it ends.
            if queue.external_run().is_some() || o.queue.external_run().is_some() {
                reload_timeline = true;
            }
            if queue.external_run().is_none() {
                stopped_run = o.queue.external_run().map(str::to_string);
            }
            // The message being edited left the queue (the turn took it).
            edit_gone = o
                .editing
                .as_ref()
                .is_some_and(|e| !e.saving && !queue.items.iter().any(|i| i.id == e.item_id));
            o.queue = queue;
            queue_read = true;
        }
        Err(e) if e.is_not_found() => {
            o.queue = QueueDoc::default();
            queue_read = true;
        }
        Err(e) => tracing::debug!(error = %e, "thread queue refresh failed"),
    }
    match snap.lineage {
        Some(Ok(lineage)) => {
            let forked = lineage.forked_from.is_some();
            let native_fork = lineage
                .forked_from
                .as_ref()
                .is_some_and(zlo_client::orchestration::Transfer::is_native_fork);
            if embedded && native_fork {
                hide_before_ms = Some(
                    lineage
                        .forked_from
                        .as_ref()
                        .map(|f| f.created_at)
                        .filter(|&at| at > 0),
                );
            }
            let merged = !lineage.merges_in.is_empty();
            o.lineage = lineage;
            o.lineage_loaded = true;
            // A side chat shows only its own messages; its parent is beside it.
            // A native fork already carries its parent's messages in its own timeline.
            load_prefix = forked && !embedded && !native_fork;
            load_merge_list = merged;
        }
        Some(Err(e)) => tracing::debug!(error = %e, "thread lineage refresh failed"),
        None => {}
    }
    DELEGATIONS.with(|d| {
        let mut d = d.borrow_mut();
        if let Some(task) = &o.lineage.delegated_from {
            d.insert(asked.to_string(), task.clone());
        }
        for task in &o.tasks {
            if let Some(child) = &task.child_thread_id {
                d.insert(child.clone(), task.clone());
            }
        }
    });
    let mut related: Vec<String> = Vec::new();
    if let Some(parent) = delegation(asked).map(|t| t.parent_thread_id) {
        related.push(parent);
    }
    if let Some(from) = &o.lineage.forked_from {
        related.push(from.source_thread.clone());
    }
    let stale = std::mem::take(&mut o.stale);
    let tasks = o.tasks.clone();
    crate::chat::set_tasks(s, asked, tasks);
    crate::workspace::titles_ensure(s, related);
    if let Some(cutoff) = hide_before_ms {
        crate::chat::set_hide_before_ms(s, asked, cutoff);
    }
    if load_prefix {
        load_fork_prefix(s, asked);
    }
    if load_merge_list {
        load_merges(s, asked);
    }
    // A run the transcript still shows working though the orchestrator
    // says it stopped: its end frame was missed (reconnect, restart).
    if let Some(run) = stopped_run
        && let Some(c) = crate::chat::chat_for(s, asked)
    {
        c.transcript.run_gone(&run);
    }
    if reload_timeline {
        crate::chat::load_timeline(s, asked);
    }
    if edit_gone {
        crate::chat::steer::edit_target_gone(s, asked);
    }
    if queue_read {
        crate::chat::steer::resume_edit(s, asked);
    }
    if stale {
        refresh(s, asked);
    }
    ensure_poll(s, asked);
}

/// A fork shows its source conversation above its own messages.
fn load_fork_prefix(s: &mut State, id: &str) {
    let Some(instance) = instance_of(s, id) else {
        return;
    };
    let thread_id = id.to_string();
    let asked = thread_id.clone();
    jobs::run(
        s,
        "orchestration",
        move |c| async move { c.fork_prefix(&thread_id).await },
        move |s, result, _| {
            if !is_current(s, &asked, instance) {
                return;
            }
            match result {
                Ok(prefix) => crate::chat::set_fork_prefix(s, &asked, prefix),
                Err(e) => tracing::debug!(error = %e, "fork source load failed"),
            }
        },
    );
}

/// Forks merged back into this thread show where they arrived.
fn load_merges(s: &mut State, id: &str) {
    let Some(instance) = instance_of(s, id) else {
        return;
    };
    let thread_id = id.to_string();
    let asked = thread_id.clone();
    jobs::run(
        s,
        "orchestration",
        move |c| async move { c.merged_in(&thread_id).await },
        move |s, result, _| {
            if !is_current(s, &asked, instance) {
                return;
            }
            match result {
                Ok(merges) => crate::chat::set_merges(s, &asked, merges),
                Err(e) => tracing::debug!(error = %e, "merged forks load failed"),
            }
        },
    );
}

fn needs_poll(s: &State, id: &str) -> bool {
    let Some(c) = crate::chat::chat_ref(s, id) else {
        return false;
    };
    let o = &c.orchestration;
    // The inbox's word covers the gaps the chat's own state misses: a
    // parent idle while its subagents run (Background), and a run the
    // stream has not reported yet. Without it the tasks went unread until
    // the subagents finished.
    let inbox_live = s.workspace.inbox.row(id).is_some_and(|r| {
        matches!(
            s.workspace.inbox.shown_status(r),
            Some(
                zlo_client::inbox::InboxStatus::Working
                    | zlo_client::inbox::InboxStatus::Background
                    | zlo_client::inbox::InboxStatus::NeedsInput
            )
        )
    });
    inbox_live
        || crate::chat::active_run(s, id).is_some()
        || o.queue.external_run().is_some()
        || o.tasks.iter().any(|t| t.status.is_live())
        || c.goals.check_in_flight()
}

/// Whether [`tail`] has anything to show for `id`'s chat: a secret or
/// machine link the agent waits for, or the goal (when its editor is
/// closed). Subagents are inline rows, queued messages sit above the
/// composer. The chat folds a tail row into its transcript while this holds.
pub fn has_tail(s: &State, id: &str) -> bool {
    let Some(c) = crate::chat::chat_ref(s, id) else {
        return false;
    };
    crate::pages::agent_requests::waiting(s, id) || (!c.goals.editing() && c.goals.goal.is_some())
}

/// Whether `id`'s chat runs its slow poll now.
pub(crate) fn polling(s: &State, id: &str) -> bool {
    crate::chat::chat_ref(s, id).is_some_and(|c| c.orchestration.polling)
}

/// Start the slow poll if something is moving. It stops by itself.
pub fn ensure_poll(s: &mut State, id: &str) {
    let moving = needs_poll(s, id);
    let Some(o) = slot(s, id) else { return };
    if o.polling || !moving {
        return;
    }
    o.polling = true;
    let instance = o.instance;
    schedule_tick(s, id.to_string(), instance);
}

fn schedule_tick(s: &State, thread_id: String, instance: jobs::Instance) {
    // The timer changes nothing the view reads; the refresh's own reply
    // redraws when something moved.
    jobs::after_if(s, POLL, move |s, _| {
        tick(s, thread_id, instance);
        false
    });
}

/// One poll tick of the chat extras `instance`; a tick of a chat that was
/// closed (and maybe reopened as a new instance) ends its loop. `true` when
/// it scheduled the next tick.
fn tick(s: &mut State, thread_id: String, instance: jobs::Instance) -> bool {
    if slot_of(s, &thread_id, instance).is_none() {
        return false;
    }
    if !needs_poll(s, &thread_id) {
        if let Some(o) = slot_of(s, &thread_id, instance) {
            o.polling = false;
        }
        return false;
    }
    // In the background (or idle) nothing is watching: the loop rests,
    // with no timer, until the window is in use again, then reads at once.
    if jobs::resting(s) {
        jobs::when_awake(s, move |s| {
            if slot_of(s, &thread_id, instance).is_some() {
                refresh(s, &thread_id);
                schedule_tick(s, thread_id, instance);
            }
        });
        return true;
    }
    refresh(s, &thread_id);
    schedule_tick(s, thread_id, instance);
    true
}

pub(crate) fn queue_action(s: &mut State, id: &str, action: QueueAction) {
    let Some(o) = slot(s, id) else { return };
    let thread_id = id.to_string();
    if o.busy {
        return;
    }
    o.busy = true;
    // Only this instance's Busy is this reply's to clear.
    let instance = o.instance;
    o.note = None;
    let asked = thread_id.clone();
    jobs::run(
        s,
        "orchestration",
        move |c| async move { c.mutate_queue(&thread_id, &action).await },
        move |s, result, tx| {
            // The person's own action: its result moves (a reply lands at once otherwise).
            tx.animated();
            // A closed (or closed and reopened) chat's reply is dropped.
            let Some(o) = slot_of(s, &asked, instance) else {
                return;
            };
            o.busy = false;
            match result {
                Ok(queue) => o.queue = queue,
                Err(e) => crate::chat::report_error(s, &asked, e.to_string()),
            }
            ensure_poll(s, &asked);
        },
    );
}

pub fn cancel_task(s: &mut State, id: &str, task_id: String) {
    let Some(instance) = instance_of(s, id) else {
        return;
    };
    let thread_id = id.to_string();
    jobs::run(
        s,
        "orchestration",
        move |c| async move { c.cancel_task(&task_id).await },
        move |s, result, tx| cancelled(s, &thread_id, instance, result, tx),
    );
}

/// Cancel's reply: the task as the engine left it, in the strip's list and
/// on its inline row at once (a terminal answer ends the poll that would
/// otherwise have brought it).
fn cancelled(
    s: &mut State,
    thread_id: &str,
    instance: jobs::Instance,
    result: Result<TaskView, ClientError>,
    tx: &mut rune::Tx,
) {
    // The person's own action: its result moves (a reply lands at once otherwise).
    tx.animated();
    let Some(o) = slot_of(s, thread_id, instance) else {
        return;
    };
    match result {
        Ok(view) => {
            if let Some(task) = o.tasks.iter_mut().find(|t| t.task_id == view.task_id) {
                *task = view;
            }
            let tasks = o.tasks.clone();
            if let Some(c) = crate::chat::chat_for(s, thread_id)
                && c.transcript.set_tasks(tasks)
            {
                crate::chat::refresh_rows(s, thread_id, tx);
            }
        }
        Err(e) => crate::chat::report_error(s, thread_id, e.to_string()),
    }
}

/// Fork the thread into a new one. `at_run`: keep only the history up to
/// and including run `at_run` (1-based); `None` keeps everything.
pub fn fork(s: &mut State, id: &str, at_run: Option<u32>) {
    let Some(o) = slot(s, id) else { return };
    let thread_id = id.to_string();
    if o.busy {
        return;
    }
    o.busy = true;
    // Only this instance's Busy is this reply's to clear.
    let instance = o.instance;
    let asked = thread_id.clone();
    jobs::run(
        s,
        "orchestration",
        move |c| async move {
            let options = ForkOptions {
                run: at_run,
                ..ForkOptions::default()
            };
            c.fork_thread(&thread_id, &options).await
        },
        move |s, result, _| {
            // The fork opens as the main chat, from a side chat too; a chat
            // closed since asking drops it.
            let Some(o) = slot_of(s, &asked, instance) else {
                return;
            };
            o.busy = false;
            match result {
                Ok(forked) => crate::workspace::open_thread(s, forked.fork_thread_id),
                Err(e) => crate::chat::report_error(s, &asked, e.to_string()),
            }
        },
    );
}

pub(crate) fn merge_back(s: &mut State, id: &str) {
    let Some(o) = slot(s, id) else { return };
    let thread_id = id.to_string();
    if o.busy {
        return;
    }
    o.busy = true;
    // Only this instance's Busy is this reply's to clear.
    let instance = o.instance;
    o.note = None;
    let asked = thread_id.clone();
    jobs::run(
        s,
        "orchestration",
        move |c| async move { c.merge_back(&thread_id, None).await },
        move |s, result, tx| {
            // The person's own action: its result moves (a reply lands at once otherwise).
            tx.animated();
            // A closed (or closed and reopened) chat's reply is dropped.
            let Some(o) = slot_of(s, &asked, instance) else {
                return;
            };
            o.busy = false;
            match result {
                Ok(merged) => {
                    o.note = Some(merged_words(&merged.delivery).to_string());
                    o.lineage_loaded = false;
                    refresh(s, &asked);
                }
                Err(e) => crate::chat::report_error(s, &asked, e.to_string()),
            }
        },
    );
}

/// Where what was sent back is now, for the person.
fn merged_words(delivery: &str) -> &'static str {
    if delivery == "next_message" {
        "Goes along with your next message there."
    } else {
        "Read there as soon as that thread is free."
    }
}

/// A short line for the jump-to-end button: "1 waits on you", "2 queued",
/// "1 working".
pub fn tail_summary(s: &State, id: &str) -> Option<String> {
    let o = &crate::chat::chat_ref(s, id)?.orchestration;
    let queued = o.queue.items.len();
    let (waiting, working): (Vec<_>, Vec<_>) = o
        .tasks
        .iter()
        .filter(|t| t.status.is_live())
        .partition(|t| t.awaiting.is_some());
    let working = working.len();
    let mut parts = Vec::new();
    match waiting.len() {
        0 => {}
        1 => parts.push("1 waits on you".into()),
        n => parts.push(format!("{n} wait on you")),
    }
    if working > 0 {
        parts.push(format!("{working} working"));
    }
    if queued > 0 {
        parts.push(format!("{queued} queued"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// "in 12 min", "in 2 h 5 min", "any moment now".
pub(crate) fn countdown(at_ms: i64, now_ms: i64) -> String {
    let secs = (at_ms - now_ms) / 1000;
    if secs <= 0 {
        return "any moment now".into();
    }
    format!("in {}", duration(secs))
}

/// "45 s", "3 min", "2 h 5 min".
pub(crate) fn duration(secs: i64) -> String {
    match secs {
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min", s / 60),
        s => format!("{} h {} min", s / 3600, (s % 3600) / 60),
    }
}

/// A forked thread with a live subagent, a held queue and two follow-ups,
/// for the headless scene.
pub fn fixture() -> OrchestrationState {
    let now = chrono::Utc::now().timestamp_millis();
    let task: Option<TaskView> = fixture_value(serde_json::json!({
        "taskId": "task-1",
        "title": "Port the side pane's git tab",
        "status": "running",
        "runtime": "codex",
        "parentThreadId": "t1",
        "childThreadId": "t9",
        "createdAt": now - 200_000,
        "startedAt": now - 185_000,
        "progress": {"running": true, "toolCount": 4, "lastTool": "Read(git.rs)",
                     "latestOutput": "Porting the diff view: staged and unstaged hunks render, the file list is next."},
    }));
    let finished: Option<TaskView> = fixture_value(serde_json::json!({
        "taskId": "task-3",
        "title": "Review: Smooth B1 wasted frames",
        "status": "completed",
        "runtime": "codex",
        "provider": "openai",
        "parentThreadId": "t1",
        "childThreadId": "t8",
        "createdAt": now - 400_000,
        "startedAt": now - 395_000,
        "finishedAt": now - 240_000,
        "summary": "**Should-fix — elapsed time stays stale in accessibility.** `pending.rs:82` switches the timer to a live text that VoiceOver never re-reads.",
    }));
    let waiting: Option<TaskView> = fixture_value(serde_json::json!({
        "taskId": "task-2",
        "title": "Write the parity checklist",
        "status": "waiting",
        "runtime": "claude-cli",
        "parentThreadId": "t1",
        "createdAt": now - 900_000,
        "limitResetAt": now + 725_000,
    }));
    let queue: QueueDoc = fixture_value(serde_json::json!({
        "held": true,
        "holdReason": "stopped",
        "items": [
            {"id": "q1", "text": "Then run the headless scenes and compare the PNGs."},
            {"id": "q2", "text": "Commit on the area branch when it builds clean."},
        ],
        "runtime": "codex",
    }))
    .unwrap_or_default();
    let lineage: Lineage = fixture_value(serde_json::json!({
        "forkedFrom": {
            "id": "x1",
            "kind": "fork",
            "sourceThread": "t2",
            "status": "done",
            "createdAt": now - 3_600_000,
        },
    }))
    .unwrap_or_default();
    OrchestrationState {
        tasks: [finished, task, waiting].into_iter().flatten().collect(),
        queue,
        lineage,
        lineage_loaded: true,
        ..Default::default()
    }
}

fn fixture_value<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> Option<T> {
    serde_json::from_value(v)
        .map_err(|e| tracing::warn!(error = %e, "orchestration fixture does not parse"))
        .ok()
}

/// Scene `orchestration`: a fork whose last turn launched three subagents
/// (one finished, one running, one waiting out a usage limit), drawn
/// inline above that turn's fold; a held queue and its panel open, plus
/// the goal.
pub fn scene(s: &mut State) {
    crate::scenes::chat(s);
    s.workspace.titles.remember("t9", "Port the side pane");
    if let Some(c) = s.chat.as_mut() {
        c.orchestration = fixture();
        c.goals = crate::chat::goals::fixture();
        // The last turn launched them: before its answer, as the
        // transcript places a task whose call row is not drawn.
        let mut rows = (*c.rows).clone();
        let at = rows
            .iter()
            .rposition(|r| matches!(**r, zlo_client::transcript::Row::Assistant { .. }))
            .unwrap_or(rows.len());
        for (n, task) in c.orchestration.tasks.iter().enumerate() {
            rows.insert(
                at + n,
                std::rc::Rc::new(zlo_client::transcript::Row::Subagent {
                    key: zlo_client::transcript::subagent_key(&task.task_id),
                    task: Box::new(task.clone()),
                    preview: zlo_client::transcript::subagent_preview(task),
                }),
            );
        }
        c.rows = std::rc::Rc::new(rows);
    }
    crate::chat::fixtures::refold(s);
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::{Snapshot, apply_snapshot, countdown, duration, fixture, queue_action};
    use crate::chat::chat_ref;
    use crate::chat::fixtures::{close_side_chat, test_state, with_side_chat};

    fn snapshot() -> Snapshot {
        Snapshot {
            tasks: Ok(Vec::new()),
            queue: Ok(fixture().queue),
            lineage: None,
        }
    }

    fn instance(s: &mut crate::state::State, id: &str) -> jobs::Instance {
        slot(s, id).map(|o| o.instance).unwrap_or_default()
    }

    fn queued(s: &crate::state::State, id: &str) -> usize {
        chat_ref(s, id).map_or(0, |c| c.orchestration.queue.items.len())
    }

    #[test]
    fn a_refresh_lands_in_its_own_chat_and_is_dropped_once_that_chat_closed() {
        let mut s = test_state();
        with_side_chat(&mut s, "sc2");
        let inst = instance(&mut s, "sc2");
        apply_snapshot(&mut s, "sc2", inst, snapshot());
        assert_eq!(queued(&s, "sc2"), 2);
        assert_eq!(queued(&s, "t1"), 0, "the open chat's queue is its own");
        let old = instance(&mut s, "sc2");
        close_side_chat(&mut s);
        apply_snapshot(&mut s, "sc2", old, snapshot());
        assert_eq!(queued(&s, "t1"), 0);
    }

    #[test]
    fn a_helper_that_waits_on_the_person_is_not_said_to_work() {
        let mut s = test_state();
        crate::chat::fixtures::chat(&mut s);
        let inst = instance(&mut s, "t1");
        let mut snap = snapshot();
        let mut tasks = fixture().tasks;
        snap.tasks = Ok(tasks.clone());
        snap.queue = Ok(Default::default());
        apply_snapshot(&mut s, "t1", inst, snap);
        assert_eq!(super::tail_summary(&s, "t1").as_deref(), Some("2 working"));
        for task in &mut tasks {
            if task.task_id == "task-1" {
                task.awaiting = Some("approval".into());
            }
        }
        let snap = Snapshot {
            tasks: Ok(tasks),
            queue: Ok(Default::default()),
            lineage: None,
        };
        apply_snapshot(&mut s, "t1", inst, snap);
        assert_eq!(
            super::tail_summary(&s, "t1").as_deref(),
            Some("1 waits on you · 1 working")
        );
    }

    #[test]
    fn a_side_chat_queues_into_its_own_thread() {
        let mut s = test_state();
        with_side_chat(&mut s, "sc2");
        queue_action(&mut s, "sc2", QueueAction::Hold);
        assert!(chat_ref(&s, "sc2").is_some_and(|c| c.orchestration.busy));
        assert!(chat_ref(&s, "t1").is_some_and(|c| !c.orchestration.busy));
        // A closed chat has nothing to queue into.
        close_side_chat(&mut s);
        queue_action(&mut s, "sc2", QueueAction::Hold);
        assert!(chat_ref(&s, "t1").is_some_and(|c| !c.orchestration.busy));
    }

    /// The poll's tasks reach the transcript: each becomes a subagent row
    /// there (the rows rebuild on the next update), and an unchanged poll
    /// leaves nothing to rebuild.
    #[test]
    fn a_polled_task_becomes_a_row_in_the_transcript() {
        let mut s = test_state();
        crate::chat::fixtures::chat(&mut s);
        let inst = instance(&mut s, "t1");
        let mut snap = snapshot();
        let tasks = fixture().tasks;
        snap.tasks = Ok(tasks.clone());
        apply_snapshot(&mut s, "t1", inst, snap);
        let keys: Vec<String> = chat_ref(&s, "t1").map_or_else(Vec::new, |c| {
            c.transcript
                .rows()
                .iter()
                .map(|r| r.key().to_string())
                .filter(|k| k.starts_with("subagent:"))
                .collect()
        });
        assert_eq!(
            keys,
            ["subagent:task-2", "subagent:task-3", "subagent:task-1"],
            "oldest first, each once"
        );
        let changed = crate::chat::chat_for(&mut s, "t1").map(|c| c.transcript.set_tasks(tasks));
        assert_eq!(changed, Some(false), "the same tasks change nothing");
    }

    /// Cancel's reply reaches the inline row at once: the engine's
    /// terminal answer ends the poll that would otherwise have brought it
    /// (review 1).
    #[test]
    fn a_cancelled_task_shows_on_its_row_at_once() {
        use rune::{App, AppSpec, Env, Runtime};
        use zlo_client::orchestration::TaskStatus;
        fn no_init() -> crate::state::State {
            unreachable!("tests build the state themselves")
        }
        let app = App::new(AppSpec::new("ZLO test", (900., 700.), no_init, crate::view));
        let mut s = crate::state::State::new(crate::jobs::Rt::new(app.handle()));
        crate::chat::fixtures::chat(&mut s);
        let tasks = fixture().tasks;
        if let Some(c) = crate::chat::chat_for(&mut s, "t1") {
            c.orchestration.tasks = tasks.clone();
            c.transcript.set_tasks(tasks.clone());
        }
        let mut rt = Runtime::new(s, crate::view, (900., 700.), Env::new(true, 1.));
        rt.frame(0.);
        let status = |rt: &Runtime<crate::state::State>| {
            chat_ref(&rt.state, "t1").and_then(|c| {
                c.rows.iter().find_map(|r| match &**r {
                    zlo_client::transcript::Row::Subagent { task, .. }
                        if task.task_id == "task-1" =>
                    {
                        Some(task.status)
                    }
                    _ => None,
                })
            })
        };
        rt.update(|s, tx| {
            crate::chat::refresh_rows(s, "t1", tx);
        });
        assert_eq!(status(&rt), Some(TaskStatus::Running));
        let mut gone = tasks[1].clone();
        gone.status = TaskStatus::Cancelled;
        gone.finished_at = Some(gone.created_at + 1);
        rt.update(move |s, tx| {
            let inst = slot(s, "t1").map(|o| o.instance).unwrap_or_default();
            super::cancelled(s, "t1", inst, Ok(gone), tx);
        });
        assert_eq!(status(&rt), Some(TaskStatus::Cancelled));
    }

    /// Scene `orchestration`: the subagents are rows in the transcript, not
    /// a box over the composer; a row opens its child's thread, and its
    /// Cancel cancels without opening it.
    #[test]
    fn subagents_draw_inline_and_open_their_thread() {
        use rune::{App, AppSpec, Env, Runtime};
        fn no_init() -> crate::state::State {
            unreachable!("tests build the state themselves")
        }
        let app = App::new(AppSpec::new(
            "ZLO test",
            (1280., 820.),
            no_init,
            crate::view,
        ));
        let mut s = crate::state::State::new(crate::jobs::Rt::new(app.handle()));
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::view, (1280., 820.), Env::new(true, 1.));
        let mut t = 0.;
        for _ in 0..30 {
            t += 1. / 60.;
            rt.frame(t);
        }
        assert!(rt.find("subagents").is_none(), "no box above the composer");
        for id in ["task-1", "task-2", "task-3"] {
            assert!(rt.find(&format!("subagent-{id}")).is_some(), "{id} inline");
        }
        assert!(rt.find("subagent-preview-task-1").is_some(), "live words");
        assert!(rt.find("subagent-preview-task-3").is_some(), "the result");
        // Cancel is the live row's own button: the thread stays.
        let (x, y) = rt
            .find("cancel-task-1")
            .expect("a live row can be cancelled");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        t += 1. / 60.;
        rt.frame(t);
        assert_eq!(crate::workspace::active_id(&rt.state), Some("t1"));
        assert!(
            rt.find("cancel-task-3").is_none(),
            "a finished one has none"
        );
        let (x, y) = rt.find("subagent-task-3").expect("the finished row");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        t += 1. / 60.;
        rt.frame(t);
        assert_eq!(crate::workspace::active_id(&rt.state), Some("t8"));
    }

    #[test]
    fn labels_read_naturally() {
        assert_eq!(duration(45), "45 s");
        assert_eq!(duration(185), "3 min");
        assert_eq!(duration(7_500), "2 h 5 min");
        assert_eq!(countdown(1_000, 5_000), "any moment now");
        assert_eq!(countdown(725_000, 5_000), "in 12 min");
    }

    #[test]
    fn a_reopened_chat_does_not_double_the_poll() {
        // A running turn: the extras poll. Close and reopen the same thread.
        let mut s = crate::chat::fixtures::test_state();
        crate::chat::fixtures::running(&mut s);
        let id = s.chat.as_ref().map(|c| c.thread_id.clone()).expect("chat");
        let old = slot(&mut s, &id).map(|o| o.instance).expect("extras");
        crate::chat::fixtures::running(&mut s);
        assert_eq!(
            s.chat.as_ref().map(|c| c.thread_id.clone()),
            Some(id.clone())
        );
        let new = slot(&mut s, &id).map(|o| o.instance).expect("extras");
        assert_ne!(old, new);
        assert!(needs_poll(&s, &id));
        assert!(
            !tick(&mut s, id.clone(), old),
            "the closed chat's loop keeps polling"
        );
        assert!(tick(&mut s, id, new));
    }
}
