//! Turns nobody started by hand: an orchestrator schedule's queued prompt
//! going out; whatever a run nobody started asks for — the subagent it
//! delegates, the turn its `t3_thread send` starts (now, by restart, or
//! queued: `QueueItem::unattended`), the message it queues — whether the
//! engine marked that run or its host did (`CallContext::unattended`: a
//! trigger fire, an unbound run); and the engine's own follow-ups (a
//! delegated result, a handoff, auto-continue) of an unattended turn.
//!
//! The person may be away while these run, so hosts keep anything that would
//! run unasked in their presence (computer use reading their screen, or
//! driving it) away from them: the CLI bridge refuses computer use in such a
//! run, and the in-app capability surface treats it as unattended. Nothing
//! here asks or refuses; it only says which runs these are.
//!
//! The mark is set before the runtime is asked for the turn (a start, or a
//! steer that may become one), so a run's first tool call can never come
//! before it; until the runtime names the run (at once, or later from its
//! own task: [`UnattendedRuns::bind_starting`]), every run of the thread
//! counts. A run's mark stops counting when it ends
//! ([`UnattendedRuns::finished`]). Every change of a thread's mark is
//! written to `orch_unattended` ([`Engine::save_unattended`]; a start's
//! mark before the runtime is asked) and read back when the engine opens,
//! so a turn recovered or resumed after a backend restart is marked before
//! it can list or call a tool; a queued item's mark is on its row, a
//! handoff's on its transfer (`TransferRecord::unattended`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ironclaw_host_api::ids::ThreadId;

use crate::engine::{Engine, Result};
use crate::model::ThreadRecord;
use crate::runtime::TurnOrigin;
use crate::store::{Cols, Store, opt, s};

/// One row per thread whose runs were ever marked: its current mark. A
/// lifted mark is kept as `none` so a late, older write never revives it
/// (`generation` orders writes, across engine instances too). A schedule
/// turn's declared computer-use reads are stored with its mark
/// (`declared_reads`, [`StoredReads`]): the queue item that carried them is
/// spent once the turn starts, so a run recovered after a restart keeps its
/// reads only through this row.
pub(crate) const UNATTENDED_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_unattended (
  thread_id TEXT PRIMARY KEY,
  mark TEXT NOT NULL,
  run_id TEXT,
  generation INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  declared_reads TEXT
);
"#;

/// The computer-use reads a schedule's turn declared
/// (`crate::schedule_reads`); empty for every other unattended turn.
pub type DeclaredReads = Arc<[String]>;

fn no_reads() -> DeclaredReads {
    Arc::from([])
}

/// `orch_unattended.declared_reads`: the reads with the generation of the
/// write that stored them. They count only while the row's generation is
/// still that one, so an older backend sharing the database (it writes the
/// mark alone) can never leave a later mark of its own holding them.
#[derive(serde::Serialize, serde::Deserialize)]
struct StoredReads {
    generation: i64,
    ids: Vec<String>,
}

impl StoredReads {
    fn encode(generation: i64, ids: &[String]) -> Result<libsql::Value> {
        if ids.is_empty() {
            return Ok(libsql::Value::Null);
        }
        let stored = StoredReads {
            generation,
            ids: ids.to_vec(),
        };
        Ok(s(serde_json::to_string(&stored)?))
    }

    /// The reads stored for the row's `generation`; none for another
    /// generation or a value that does not decode (fail closed).
    fn decode(raw: Option<String>, generation: i64) -> DeclaredReads {
        let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
            return no_reads();
        };
        match serde_json::from_str::<StoredReads>(&raw) {
            Ok(stored) if stored.generation == generation => stored.ids.into(),
            Ok(_) => no_reads(),
            Err(error) => {
                tracing::debug!(%error, "unreadable declared reads on an unattended mark; none kept");
                no_reads()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Mark {
    /// An unattended turn is being started; its run is not known yet. A
    /// restart names the run it cancels, which the new turn never is.
    Starting {
        superseded: Option<String>,
        declared: DeclaredReads,
    },
    /// This run of the thread was started unattended.
    Run(String, DeclaredReads),
    /// The thread's last unattended run ended: no run counts any more, but
    /// the engine's own follow-ups of it (a delegated result, a handoff,
    /// auto-continue) still start unattended.
    Ended(String),
    /// Some run of the thread may be unattended, but which one cannot be
    /// told: a person restarted the thread while an unattended start was
    /// still waiting for its run, or the stored row could not be read.
    /// Every run counts as unattended (fail closed for what a run may do),
    /// none gets declared reads, nothing binds to it, and no unattended
    /// caller may touch a run here (it may be the person's). The engine's
    /// own follow-ups (auto-continue, a delegated result, a handoff) keep
    /// it unbound; a person's started turn lifts it.
    Unbound,
}

impl Mark {
    fn is_starting(&self) -> bool {
        matches!(self, Mark::Starting { .. })
    }

    /// `(mark, run_id, declared reads)` as stored; `None` is a lifted mark.
    fn to_row(mark: Option<&Mark>) -> (&'static str, Option<String>, &[String]) {
        match mark {
            None => ("none", None, &[]),
            Some(Mark::Starting {
                superseded,
                declared,
            }) => ("starting", superseded.clone(), declared),
            Some(Mark::Run(run, declared)) => ("run", Some(run.clone()), declared),
            Some(Mark::Ended(run)) => ("ended", Some(run.clone()), &[]),
            Some(Mark::Unbound) => ("unbound", None, &[]),
        }
    }

    /// A stored row back; an unknown or incomplete one reads as `Unbound`
    /// (every run of the thread counts, none is surely unattended, nothing
    /// binds): a mark is never lost to a row this binary cannot read, and
    /// neither reads nor an unattended caller's say over a run are granted
    /// by one.
    fn from_row(mark: &str, run: Option<String>, declared: DeclaredReads) -> Option<Mark> {
        match (mark, run) {
            ("none", _) => None,
            ("run", Some(run)) => Some(Mark::Run(run, declared)),
            ("ended", Some(run)) => Some(Mark::Ended(run)),
            ("starting", superseded) => Some(Mark::Starting {
                superseded,
                declared,
            }),
            _ => Some(Mark::Unbound),
        }
    }
}

#[derive(Debug, Default)]
struct State {
    marks: HashMap<ThreadId, Mark>,
    /// The last write's order (`orch_unattended.generation`).
    generation: i64,
    /// Threads whose mark changed since it was last written, with the
    /// generation of that change.
    dirty: HashMap<ThreadId, i64>,
}

/// A thread's mark to write, ordered by `generation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MarkWrite {
    thread: ThreadId,
    mark: Option<Mark>,
    generation: i64,
}

/// Which threads' runs nobody started by hand, shared by the engine with the
/// hosts that consult it ([`crate::engine::Engine::unattended_runs`]).
#[derive(Debug, Default)]
pub struct UnattendedRuns {
    state: Mutex<State>,
}

impl UnattendedRuns {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        // A poisoned map only follows a panic elsewhere; its marks are intact.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Read the marks.
    fn with<R>(&self, f: impl FnOnce(&HashMap<ThreadId, Mark>) -> R) -> R {
        f(&self.state().marks)
    }

    /// Change `thread`'s mark; a change is owed to the store.
    fn update<R>(&self, thread: &ThreadId, f: impl FnOnce(&mut HashMap<ThreadId, Mark>) -> R) -> R {
        let mut state = self.state();
        let before = state.marks.get(thread).cloned();
        let out = f(&mut state.marks);
        if state.marks.get(thread) != before.as_ref() {
            // Strictly increasing here, and roughly by time across engines
            // sharing the store.
            let micros = crate::model::now_ms().saturating_mul(1000);
            state.generation = micros.max(state.generation + 1);
            let generation = state.generation;
            state.dirty.insert(thread.clone(), generation);
        }
        out
    }

    /// The marks a fresh engine read back from the store.
    pub(crate) fn restore(rows: Vec<MarkWrite>) -> Self {
        let mut state = State::default();
        for row in rows {
            state.generation = state.generation.max(row.generation);
            if let Some(mark) = row.mark {
                state.marks.insert(row.thread, mark);
            }
        }
        Self {
            state: Mutex::new(state),
        }
    }

    /// Every change not written yet, now handed to the writer.
    pub(crate) fn take_dirty(&self) -> Vec<MarkWrite> {
        let mut state = self.state();
        let dirty = std::mem::take(&mut state.dirty);
        dirty
            .into_iter()
            .map(|(thread, generation)| MarkWrite {
                mark: state.marks.get(&thread).cloned(),
                thread,
                generation,
            })
            .collect()
    }

    /// A write that failed is owed again, unless a newer change is.
    fn owe_again(&self, write: &MarkWrite) {
        let mut state = self.state();
        state
            .dirty
            .entry(write.thread.clone())
            .or_insert(write.generation);
    }

    /// Whether `run` of `thread` was started with nobody present. `None`
    /// (the run is not known) counts any unattended run of the thread.
    ///
    /// This is the question "what may this run do": every doubt answers
    /// unattended. Whether an unattended caller may touch a run (join,
    /// restart, cancel it) asks [`Self::run_surely_unattended`] instead.
    pub fn run_unattended(&self, thread: &ThreadId, run: Option<&str>) -> bool {
        self.with(|marks| match marks.get(thread) {
            None | Some(Mark::Ended(_)) => false,
            Some(Mark::Starting { .. } | Mark::Unbound) => true,
            Some(Mark::Run(marked, _)) => run.is_none_or(|run| run == marked),
        })
    }

    /// Whether `run` of `thread` is known to be an unattended run, for "may
    /// an unattended caller touch it" (join, restart, cancel): only a run
    /// the mark names. A start still waiting for its run, an unbound or
    /// unreadable mark, and an unnamed run (`None`) may each be a person's,
    /// so they answer no (fail closed toward the person).
    pub(crate) fn run_surely_unattended(&self, thread: &ThreadId, run: Option<&str>) -> bool {
        let Some(run) = run else { return false };
        self.with(|marks| matches!(marks.get(thread), Some(Mark::Run(marked, _)) if marked == run))
    }

    /// Whether `run`, `thread`'s last run (ended, or cut by a quit), was
    /// surely an unattended one: the mark names it, running or ended. A
    /// person's started turn lifts the mark, and an unbound, starting or
    /// absent mark, or an unnamed run, answers no (fail closed toward the
    /// person).
    pub(crate) fn last_run_surely_unattended(&self, thread: &ThreadId, run: Option<&str>) -> bool {
        let Some(run) = run else { return false };
        self.with(|marks| {
            matches!(
                marks.get(thread),
                Some(Mark::Run(marked, _) | Mark::Ended(marked)) if marked == run
            )
        })
    }

    /// The computer-use reads `run` of `thread` may use with nobody present:
    /// what its schedule declared, when it is that schedule's unattended
    /// turn; empty for any other run. Matched like [`Self::run_unattended`],
    /// except that a start superseding a run (a restart) never grants them
    /// to that run, nor to an unnamed one that may be it.
    pub fn declared_reads(&self, thread: &ThreadId, run: Option<&str>) -> DeclaredReads {
        self.with(|marks| match marks.get(thread) {
            Some(Mark::Starting {
                declared,
                superseded,
            }) if superseded.is_none() || run.is_some_and(|r| Some(r) != superseded.as_deref()) => {
                Arc::clone(declared)
            }
            Some(Mark::Run(marked, declared)) if run.is_none_or(|run| run == marked) => {
                Arc::clone(declared)
            }
            _ => no_reads(),
        })
    }

    /// [`Self::begin_declared`] declaring no reads.
    #[cfg(test)]
    pub(crate) fn begin(
        self: &Arc<Self>,
        thread: &ThreadId,
        origin: TurnOrigin,
        sent_unattended: bool,
    ) -> Starting {
        self.begin_declared(thread, origin, sent_unattended, no_reads())
    }

    /// Before the engine asks a runtime for a turn on `thread`: whether
    /// that turn is unattended — a schedule's, one an unattended run asked
    /// for (`sent_unattended`: a subagent it delegated, a message it sent or
    /// queued), or the engine's own follow-up of an unattended turn. An
    /// unattended one is marked, with the reads its fire `declared`, until
    /// the returned guard learns its run. An engine follow-up under an
    /// [`Mark::Unbound`] mark keeps it unbound (unattended for what it may
    /// do, never surely unattended: it may continue the person's turn).
    /// Any other turn lifts the thread's
    /// mark only once it has started ([`Starting::started`]): a start the
    /// runtime refuses or folds into the running turn leaves that mark.
    pub(crate) fn begin_declared(
        self: &Arc<Self>,
        thread: &ThreadId,
        origin: TurnOrigin,
        sent_unattended: bool,
        declared: DeclaredReads,
    ) -> Starting {
        let (unattended, keep, previous) = self.update(thread, |marks| {
            let asked = sent_unattended || origin == TurnOrigin::Schedule;
            let follow_up = origin.is_engine_scaffolding() && marks.contains_key(thread);
            // The engine's follow-up under an unbound mark: which run was
            // unattended cannot be told, so the follow-up is unattended for
            // what it may do and never bindable (it may continue the
            // person's turn): the mark stays `Unbound`.
            let keep = !asked && follow_up && matches!(marks.get(thread), Some(Mark::Unbound));
            let unattended = !keep && (asked || follow_up);
            let previous = if unattended {
                marks.insert(
                    thread.clone(),
                    Mark::Starting {
                        superseded: None,
                        declared: Arc::clone(&declared),
                    },
                )
            } else {
                None
            };
            (unattended, keep, previous)
        });
        Starting {
            runs: Arc::clone(self),
            thread: thread.clone(),
            unattended,
            keep,
            declared,
            previous,
            settled: false,
        }
    }

    /// The runtime reported `run` of `thread` started: an unattended start
    /// still waiting for its run (a restart, or a runtime that names runs
    /// only from its own task) is bound to it, unless `run` is the turn
    /// that restart cancelled.
    pub(crate) fn bind_starting(&self, thread: &ThreadId, run: &str) {
        self.update(thread, |marks| {
            if let Some(Mark::Starting {
                superseded,
                declared,
            }) = marks.get(thread)
                && superseded.as_deref() != Some(run)
            {
                let declared = Arc::clone(declared);
                marks.insert(thread.clone(), Mark::Run(run.to_string(), declared));
            }
        });
    }

    /// `run` of `thread` ended: its mark no longer counts for any run (an
    /// unattended start already waiting for a newer run keeps its mark).
    pub(crate) fn finished(&self, thread: &ThreadId, run: Option<&str>) {
        let Some(run) = run else { return };
        self.update(thread, |marks| {
            if matches!(marks.get(thread), Some(Mark::Run(marked, _)) if marked == run) {
                marks.insert(thread.clone(), Mark::Ended(run.to_string()));
            }
        });
    }
}

/// A turn start in flight. [`Self::started`] binds an unattended mark to the
/// run, or lifts the thread's mark for an attended one; dropped without it
/// (the runtime refused, failed, or folded the text into a turn already
/// running) the thread's mark is what it was before.
#[must_use]
pub(crate) struct Starting {
    runs: Arc<UnattendedRuns>,
    thread: ThreadId,
    unattended: bool,
    /// An engine follow-up under an unbound mark: the start leaves the
    /// mark as it is, whatever happens to it.
    keep: bool,
    declared: DeclaredReads,
    /// The thread's mark before an unattended start replaced it.
    previous: Option<Mark>,
    settled: bool,
}

impl Starting {
    /// The turn started as `run` (`None`: the runtime did not say, and every
    /// run of the thread keeps counting while it is unattended, until the
    /// runtime reports it: [`UnattendedRuns::bind_starting`]).
    pub(crate) fn started(mut self, run: Option<&str>) {
        self.settled = true;
        if self.keep {
            return;
        }
        self.runs
            .update(&self.thread, |marks| match (self.unattended, run) {
                (true, Some(run)) => {
                    let declared = Arc::clone(&self.declared);
                    marks.insert(self.thread.clone(), Mark::Run(run.to_string(), declared));
                }
                (true, None) => {}
                (false, _) => {
                    marks.remove(&self.thread);
                }
            });
    }

    /// This start is a steer into the running turn `run`: should it
    /// restart that turn, `run` is the one turn the new mark never binds to.
    pub(crate) fn superseding(self, run: Option<&str>) -> Self {
        if self.unattended {
            self.runs.update(&self.thread, |marks| {
                if marks.get(&self.thread).is_some_and(Mark::is_starting) {
                    marks.insert(
                        self.thread.clone(),
                        Mark::Starting {
                            superseded: run.map(str::to_string),
                            declared: Arc::clone(&self.declared),
                        },
                    );
                }
            });
        }
        self
    }

    /// The steer restarted the running turn (or became a new turn after it
    /// ended). The new run is reported later, from the runtime's own task,
    /// so an unattended one stays marked for every run of the thread until
    /// [`UnattendedRuns::bind_starting`] names it. An attended one (a
    /// person's) supersedes an unattended start still waiting for its run:
    /// the next run named may be the person's, so that start never binds
    /// nor hands its reads to it. Its mark becomes [`Mark::Unbound`]: every
    /// run still counts as unattended (it costs the person's turn computer
    /// use until their next started turn, never leaks it) and no unattended
    /// caller may touch the thread's run. A named unattended run's mark
    /// (`Run`) is left: the cancelled run's mark ends with it.
    pub(crate) fn restarted(mut self) {
        self.settled = true;
        if !self.unattended && !self.keep {
            self.runs.update(&self.thread, |marks| {
                if marks.get(&self.thread).is_some_and(Mark::is_starting) {
                    marks.insert(self.thread.clone(), Mark::Unbound);
                }
            });
        }
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        if self.unattended && !self.settled {
            let previous = self.previous.take();
            self.runs.update(&self.thread, |marks| {
                if marks.get(&self.thread).is_some_and(Mark::is_starting) {
                    match previous {
                        Some(mark) => marks.insert(self.thread.clone(), mark),
                        None => marks.remove(&self.thread),
                    };
                }
            });
        }
    }
}

/// One stored row back ([`Store::unattended_marks`]).
fn mark_row(row: &libsql::Row) -> Option<MarkWrite> {
    let mut c = Cols::new(row);
    let thread = match c.thread() {
        Ok(thread) => thread,
        Err(error) => {
            tracing::debug!(%error, "unattended mark row names no thread; skipped");
            return None;
        }
    };
    let rest = (|| -> Result<(Option<Mark>, i64)> {
        let mark = c.text()?;
        let run = c.otext()?;
        let generation = c.int()?;
        let declared = StoredReads::decode(c.otext()?, generation);
        Ok((Mark::from_row(&mark, run, declared), generation))
    })();
    Some(match rest {
        Ok((mark, generation)) => MarkWrite {
            thread,
            mark,
            generation,
        },
        Err(error) => {
            tracing::debug!(%error, thread = %thread.as_str(), "unreadable unattended mark; every run counts");
            MarkWrite {
                thread,
                mark: Some(Mark::Unbound),
                generation: 0,
            }
        }
    })
}

impl Store {
    /// Every thread's stored mark, for a fresh engine. Each row is read on
    /// its own, so one bad row never stops the engine opening: a row whose
    /// thread reads but whose mark or generation does not counts every run
    /// of that thread (`Starting`, generation 0, which any later write
    /// replaces) until a person's started turn lifts it; a row whose thread
    /// does not read names no thread and is skipped. Such a row restores
    /// as [`Mark::Unbound`], never as a start that could bind a person's run
    /// or let an unattended caller touch it.
    pub(crate) async fn unattended_marks(&self) -> Result<Vec<MarkWrite>> {
        let rows = self
            .rows(
                "SELECT thread_id, mark, run_id, generation, declared_reads FROM orch_unattended",
                vec![],
                |row| Ok(mark_row(row)),
            )
            .await?;
        Ok(rows.into_iter().flatten().collect())
    }

    /// `thread`'s last logged run (`orch_turns`, newest end first); `None`
    /// when it never ended a turn or the run was unnamed.
    async fn last_turn_run(&self, thread: &ThreadId) -> Result<Option<String>> {
        Ok(self
            .row(
                "SELECT run_id FROM orch_turns WHERE thread_id = ?1 \
                 ORDER BY ended_at DESC, rowid DESC LIMIT 1",
                vec![s(thread.as_str())],
                |r| Cols::new(r).otext(),
            )
            .await?
            .flatten())
    }

    /// Write one thread's mark unless a newer write is already there.
    async fn put_unattended_mark(&self, write: &MarkWrite) -> Result<()> {
        let (mark, run, declared) = Mark::to_row(write.mark.as_ref());
        self.exec(
            "INSERT INTO orch_unattended (thread_id, mark, run_id, generation, updated_at, declared_reads) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(thread_id) DO UPDATE SET mark = excluded.mark, \
             run_id = excluded.run_id, generation = excluded.generation, \
             updated_at = excluded.updated_at, declared_reads = excluded.declared_reads \
             WHERE excluded.generation > orch_unattended.generation \
             OR typeof(orch_unattended.generation) != 'integer'",
            vec![
                s(write.thread.as_str()),
                s(mark),
                opt(run),
                write.generation.into(),
                crate::model::now_ms().into(),
                StoredReads::encode(write.generation, declared)?,
            ],
        )
        .await?;
        Ok(())
    }

    /// Create `orch_unattended` (idempotent); a table from before declared
    /// reads gains the column (its rows read as declaring none).
    pub(crate) async fn upgrade_unattended_schema(&self) -> Result<()> {
        self.exec(UNATTENDED_SCHEMA.trim(), vec![]).await?;
        self.add_column_once("orch_unattended", "declared_reads", "TEXT")
            .await
    }
}

impl Engine {
    /// Write every mark that changed since the last write. A write that
    /// fails stays owed (the next call, at the latest the next tick,
    /// retries it) and is returned.
    pub(crate) async fn save_unattended(&self) -> Result<()> {
        self.write_unattended(None).await
    }

    /// Before the runtime is asked for a turn on `thread`: write every owed
    /// mark, but only `thread`'s own may fail the start. Another thread's
    /// failed write stays owed for the tick and never blocks this start.
    pub(crate) async fn save_unattended_for(&self, thread: &ThreadId) -> Result<()> {
        self.write_unattended(Some(thread)).await
    }

    async fn write_unattended(&self, own: Option<&ThreadId>) -> Result<()> {
        let mut own_error = None;
        let mut other_error = None;
        for write in self.unattended.take_dirty() {
            if let Err(error) = self.store.put_unattended_mark(&write).await {
                self.unattended.owe_again(&write);
                if own == Some(&write.thread) {
                    own_error = Some(error);
                } else {
                    other_error.get_or_insert(error);
                }
            }
        }
        match (own, other_error) {
            (None, Some(error)) => Err(error),
            (Some(_), Some(error)) => {
                tracing::debug!(%error, "other unattended marks not saved; retried on the tick");
                own_error.map_or(Ok(()), Err)
            }
            (_, None) => own_error.map_or(Ok(()), Err),
        }
    }

    /// Whether `thread` is surely an unattended run's, for "may an
    /// unattended caller act on it as its own": its running turn is surely
    /// unattended, or, idle, its last run was. A start still being reserved
    /// (it may be the person's), a person's run, and every ambiguous mark
    /// answer no.
    pub(crate) async fn thread_surely_unattended(&self, thread: &ThreadRecord) -> Result<bool> {
        let id = &thread.thread_id;
        if thread.is_running() {
            let run = thread.active_run_id.as_deref();
            return Ok(self.unattended.run_surely_unattended(id, run));
        }
        if self.acks.holds_running(id) {
            return Ok(false);
        }
        let last = self.store.last_turn_run(id).await?;
        Ok(self
            .unattended
            .last_run_surely_unattended(id, last.as_deref()))
    }

    /// `t3_thread merge_worktree` / `remove_worktree` asked by `ctx`: an
    /// unattended caller never changes the worktree of a thread that is not
    /// surely an unattended run's ([`Self::thread_surely_unattended`]): a
    /// person's thread, or a turn that may be the person's.
    pub(crate) async fn refuse_unattended_worktree(
        &self,
        ctx: &crate::engine::CallContext,
        thread: &ThreadRecord,
    ) -> Result<()> {
        if self.caller_unattended(ctx) && !self.thread_surely_unattended(thread).await? {
            return Err(crate::error::OrchestratorError::request(
                "worktree_refused",
                "This thread may be a person's (or its turn may be); a run nobody started by \
                 hand can't merge or remove its worktree. Leave it for the person.",
            ));
        }
        Ok(())
    }

    /// [`Self::save_unattended`] where the turn already runs: a failed
    /// write is retried later, never a reason to report the turn failed.
    pub(crate) async fn save_unattended_later(&self) {
        if let Err(error) = self.save_unattended().await {
            tracing::debug!(%error, "unattended marks not saved; retried on the tick");
        }
    }
}

#[cfg(test)]
#[path = "unattended_tests.rs"]
mod tests;
