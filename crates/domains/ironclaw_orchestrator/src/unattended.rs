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
        }
    }

    /// A stored row back; an unknown or incomplete one reads as `Starting`
    /// (every run of the thread counts) with no reads: a mark is never
    /// lost to a row this binary cannot read, and reads are never granted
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
            _ => Some(Mark::Starting {
                superseded: None,
                declared: no_reads(),
            }),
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
    pub fn run_unattended(&self, thread: &ThreadId, run: Option<&str>) -> bool {
        self.with(|marks| match marks.get(thread) {
            None | Some(Mark::Ended(_)) => false,
            Some(Mark::Starting { .. }) => true,
            Some(Mark::Run(marked, _)) => run.is_none_or(|run| run == marked),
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

    /// Before the engine asks a runtime for a turn on `thread`: whether
    /// that turn is unattended — a schedule's, one an unattended run asked
    /// for (`sent_unattended`: a subagent it delegated, a message it sent or
    /// queued), or the engine's own follow-up of an unattended turn. An
    /// unattended one is marked until the returned guard learns its run.
    /// Any other turn lifts the thread's mark only once it has started
    /// ([`Starting::started`]): a start the runtime refuses or folds into
    /// the running turn leaves that turn's mark as it was.
    pub(crate) fn begin(
        self: &Arc<Self>,
        thread: &ThreadId,
        origin: TurnOrigin,
        sent_unattended: bool,
    ) -> Starting {
        self.begin_declared(thread, origin, sent_unattended, no_reads())
    }

    /// [`Self::begin`] for a schedule's turn carrying the reads its
    /// schedule declared (kept only when the turn is unattended).
    pub(crate) fn begin_declared(
        self: &Arc<Self>,
        thread: &ThreadId,
        origin: TurnOrigin,
        sent_unattended: bool,
        declared: DeclaredReads,
    ) -> Starting {
        let (unattended, previous) = self.update(thread, |marks| {
            let unattended = sent_unattended
                || origin == TurnOrigin::Schedule
                || (marks.contains_key(thread) && origin.is_engine_scaffolding());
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
            (unattended, previous)
        });
        Starting {
            runs: Arc::clone(self),
            thread: thread.clone(),
            unattended,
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
    /// [`UnattendedRuns::bind_starting`] names it. An attended one leaves
    /// the marks as they were: the cancelled run's mark ends with it, and a
    /// pending unattended start keeps counting (that can only cost the new
    /// turn computer use, never leak it).
    pub(crate) fn restarted(mut self) {
        self.settled = true;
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
                mark: Some(Mark::Starting {
                    superseded: None,
                    declared: no_reads(),
                }),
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
    /// does not read names no thread and is skipped.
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

    /// [`Self::save_unattended`] where the turn already runs: a failed
    /// write is retried later, never a reason to report the turn failed.
    pub(crate) async fn save_unattended_later(&self) {
        if let Err(error) = self.save_unattended().await {
            tracing::debug!(%error, "unattended marks not saved; retried on the tick");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::CallContext;

    fn thread(raw: &str) -> ThreadId {
        ThreadId::new(raw).unwrap()
    }

    #[test]
    fn a_schedule_turn_is_unattended_from_before_it_starts_to_its_run() {
        let runs = Arc::new(UnattendedRuns::default());
        let t = thread("scheduled");
        let starting = runs.begin(&t, TurnOrigin::Schedule, false);
        assert!(runs.run_unattended(&t, None), "before the run is known");
        assert!(runs.run_unattended(&t, Some("any")), "every run counts");
        starting.started(Some("r1"));
        assert!(runs.run_unattended(&t, Some("r1")));
        assert!(!runs.run_unattended(&t, Some("r2")), "another run is not");

        // The engine's own follow-up stays unattended; a person's turn clears.
        runs.begin(&t, TurnOrigin::ResultDelivery, false)
            .started(Some("r2"));
        assert!(runs.run_unattended(&t, Some("r2")));
        runs.begin(&t, TurnOrigin::UserPrompt, false)
            .started(Some("r3"));
        assert!(!runs.run_unattended(&t, Some("r3")));
        assert!(!runs.run_unattended(&t, None));
    }

    #[test]
    fn a_refused_start_lifts_the_mark_and_a_sent_one_marks_only_its_turn() {
        let runs = Arc::new(UnattendedRuns::default());
        let t = thread("refused");
        drop(runs.begin(&t, TurnOrigin::Schedule, false));
        assert!(!runs.run_unattended(&t, None));

        // A subagent (or a message) an unattended run started.
        let child = thread("child");
        runs.begin(&child, TurnOrigin::DelegatedBrief, true)
            .started(Some("c1"));
        assert!(runs.run_unattended(&child, Some("c1")));
        runs.begin(&child, TurnOrigin::AgentSend, false)
            .started(Some("c2"));
        assert!(!runs.run_unattended(&child, Some("c2")));
    }

    /// A start the runtime answers Busy, or folds into the running turn,
    /// never costs the running unattended turn its mark: neither a
    /// person's (attended) start nor another unattended one.
    #[test]
    fn a_busy_or_steered_start_keeps_the_running_turns_mark() {
        let runs = Arc::new(UnattendedRuns::default());
        let t = thread("busy");
        runs.begin(&t, TurnOrigin::Schedule, false)
            .started(Some("sched"));

        let attended = runs.begin(&t, TurnOrigin::UserPrompt, false);
        assert!(
            runs.run_unattended(&t, Some("sched")),
            "marked while the person's start is in flight"
        );
        drop(attended); // Busy, or steered into the schedule's run
        assert!(runs.run_unattended(&t, Some("sched")));

        drop(runs.begin(&t, TurnOrigin::AgentSend, true));
        assert!(runs.run_unattended(&t, Some("sched")));
        assert!(!runs.run_unattended(&t, Some("other")));

        // Once the person's turn starts, the thread is theirs.
        runs.begin(&t, TurnOrigin::UserPrompt, false)
            .started(Some("mine"));
        assert!(!runs.run_unattended(&t, None));
    }

    /// Through the engine: a schedule's queued prompt drains as an
    /// unattended run, and the subagent that run delegates is one too; a
    /// person's own queued message is not.
    #[tokio::test]
    async fn a_drained_schedule_turn_and_its_subagent_are_unattended() {
        use crate::model::Author;
        use crate::tests::{delegate_from, harness, scope};

        let h = harness().await;
        let runs = h.engine.unattended_runs();
        let a = thread("unattended-engine-a");
        h.engine.ensure_thread(&a, &scope(), None).await.unwrap();
        h.engine
            .store()
            .queue_add(&a, "[Scheduled: Mail]\n\ncheck mail", Author::Schedule)
            .await
            .unwrap();
        *h.rt.next_run.lock().unwrap() = Some("sched-run".into());
        h.engine.tick().await;
        assert_eq!(h.rt.starts_on(&a).len(), 1, "the schedule's turn started");
        assert!(runs.run_unattended(&a, Some("sched-run")));
        assert!(!runs.run_unattended(&a, Some("other-run")));

        let (_, child) = delegate_from(&h, a.as_str(), "look around").await;
        assert_eq!(h.rt.starts_on(&child).len(), 1, "the subagent started");
        assert!(runs.run_unattended(&child, None));

        // A trigger fire on the in-app loop: marked by its host only
        // (`CallContext::unattended`); its subagent is marked by the engine,
        // which is what the CLI bridge reads for a Claude or Codex child.
        let fire = thread("unattended-engine-fire");
        h.engine.ensure_thread(&fire, &scope(), None).await.unwrap();
        let fire_ctx = CallContext {
            unattended: true,
            run_id: Some("fire-run".into()),
            ..crate::tests::ctx("unattended-engine-fire")
        };
        let task = h
            .engine
            .delegate(
                &fire_ctx,
                serde_json::from_value(serde_json::json!({"task": "look around"})).unwrap(),
            )
            .await
            .unwrap();
        let fire_child = ThreadId::new(task["childThreadId"].as_str().unwrap()).unwrap();
        assert!(runs.run_unattended(&fire_child, None));
        let (_, attended_child) = delegate_from(&h, "unattended-engine-person", "look").await;
        assert!(!runs.run_unattended(&attended_child, None));

        let b = thread("unattended-engine-b");
        h.engine.ensure_thread(&b, &scope(), None).await.unwrap();
        h.engine
            .store()
            .queue_add(&b, "my own words", Author::User)
            .await
            .unwrap();
        h.engine.tick().await;
        assert_eq!(h.rt.starts_on(&b).len(), 1);
        assert!(!runs.run_unattended(&b, None));
    }

    /// A run the host marked (a trigger fire: `CallContext::unattended`)
    /// or the engine marked (a schedule's turn) sends into another thread:
    /// the turn that starts there is unattended, started now or drained
    /// later from the queue (the mark is stored on the queue row and read
    /// back by a fresh engine); a person's run sending the same way starts
    /// an attended one.
    #[tokio::test]
    async fn sends_and_queued_messages_of_an_unattended_run_start_unattended_turns() {
        use crate::model::{Author, SendMode};
        use crate::tests::{ctx, harness, open_engine, scope};

        let h = harness().await;
        let runs = h.engine.unattended_runs();
        let ensure = |raw: &'static str| {
            let engine = std::sync::Arc::clone(&h.engine);
            async move {
                let t = thread(raw);
                engine.ensure_thread(&t, &scope(), None).await.unwrap();
                t
            }
        };
        let fire = ctx("send-fire");
        let fire = CallContext {
            unattended: true,
            ..fire
        };
        let person = ctx("send-person");
        ensure("send-fire").await;
        ensure("send-person").await;

        // Sent now.
        let to_fire = ensure("send-target-fire").await;
        *h.rt.next_run.lock().unwrap() = Some("sent-run".into());
        let sent = h
            .engine
            .send(&fire, &to_fire, "look at Mail", SendMode::Auto)
            .await
            .unwrap();
        assert_eq!(sent["delivery"], "started", "{sent}");
        assert!(runs.run_unattended(&to_fire, Some("sent-run")));
        let to_person = ensure("send-target-person").await;
        h.engine
            .send(&person, &to_person, "look", SendMode::Auto)
            .await
            .unwrap();
        assert_eq!(h.rt.starts_on(&to_person).len(), 1);
        assert!(!runs.run_unattended(&to_person, None));

        // Queued (a queue send and `t3_queue add`), drained on the tick.
        let queued = ensure("send-target-queued").await;
        h.engine
            .send(&fire, &queued, "queued look", SendMode::Queue)
            .await
            .unwrap();
        let added = ensure("send-target-added").await;
        let out = h
            .engine
            .call_tool(
                "t3_queue",
                &fire,
                &serde_json::json!({"action": "add", "thread": added.as_str(), "text": "added look"}),
            )
            .await;
        assert_eq!(out["ok"], true, "{out}");
        let mine = ensure("send-target-mine").await;
        h.engine
            .queue_add(&mine, "my own words", Author::User)
            .await
            .unwrap();
        let reopened = open_engine(&h.db).await;
        for (t, marked) in [(&queued, true), (&added, true), (&mine, false)] {
            let items = reopened.store().queue(t, false).await.unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].unattended, marked, "stored mark of {t}");
        }
        h.engine.tick().await;
        for (t, marked) in [(&queued, true), (&added, true), (&mine, false)] {
            assert_eq!(h.rt.starts_on(t).len(), 1, "{t} drained");
            assert_eq!(runs.run_unattended(t, None), marked, "drained turn of {t}");
        }

        // A schedule's run the engine marked sends without the host's mark.
        let home = ensure("send-schedule-home").await;
        h.engine
            .store()
            .queue_add(&home, "[Scheduled: Mail]\n\nsend it on", Author::Schedule)
            .await
            .unwrap();
        *h.rt.next_run.lock().unwrap() = Some("sched-send".into());
        h.engine.tick().await;
        let scheduled = CallContext {
            run_id: Some("sched-send".into()),
            ..ctx("send-schedule-home")
        };
        let from_schedule = ensure("send-target-schedule").await;
        h.engine
            .send(&scheduled, &from_schedule, "look", SendMode::Auto)
            .await
            .unwrap();
        assert!(runs.run_unattended(&from_schedule, None));
    }

    /// A thread running `run`, marked unattended as a schedule's turn.
    async fn running_unattended(h: &crate::tests::Harness, raw: &str, run: &str) -> ThreadId {
        use crate::tests::scope;
        let t = thread(raw);
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        h.engine
            .store()
            .set_turn_running(&t, Some(run), crate::model::now_ms())
            .await
            .unwrap();
        h.engine
            .unattended_runs()
            .begin(&t, TurnOrigin::Schedule, false)
            .started(Some(run));
        t
    }

    fn fire_ctx() -> CallContext {
        CallContext {
            unattended: true,
            ..crate::tests::ctx("restart-fire")
        }
    }

    /// An unattended run's restart of another thread's turn: the runtime
    /// names the restarted run later, from its own task, so the cancelled
    /// run's id (still the thread's active run when the restart returns) is
    /// never what gets marked. Until the report every run of the thread
    /// counts; after it only the new one. A refused restart leaves the
    /// thread's mark alone.
    #[tokio::test]
    async fn an_unattended_restart_marks_the_restarted_turn() {
        use crate::model::SendMode;
        use crate::runtime::{SteerOutcome, TurnEventSink as _};
        use crate::tests::{harness, scope};

        let h = harness().await;
        let runs = h.engine.unattended_runs();
        let t = thread("restart-target");
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        h.engine
            .ensure_thread(&thread("restart-fire"), &scope(), None)
            .await
            .unwrap();
        h.engine
            .store()
            .set_turn_running(&t, Some("r0"), crate::model::now_ms())
            .await
            .unwrap();
        h.rt.script_steers(&[SteerOutcome::Rejected]);
        h.engine
            .send(&fire_ctx(), &t, "again", SendMode::Restart)
            .await
            .unwrap();
        assert!(!runs.run_unattended(&t, None), "nothing restarted");

        h.rt.script_steers(&[SteerOutcome::Restarted]);
        h.engine
            .send(&fire_ctx(), &t, "again", SendMode::Restart)
            .await
            .unwrap();
        assert!(
            runs.run_unattended(&t, Some("r1")),
            "every run counts until the runtime names the new one"
        );
        // A late report of the cancelled run never takes the mark.
        h.engine
            .turn_started(&t, Some("r0".into()), crate::model::now_ms())
            .await;
        h.engine
            .turn_started(&t, Some("r1".into()), crate::model::now_ms())
            .await;
        assert!(runs.run_unattended(&t, Some("r1")));
        assert!(!runs.run_unattended(&t, Some("r0")), "the cancelled run");
    }

    /// A plain steer the runtime turns into a new turn (the running one
    /// ended mid-steer) is a start like any other: one an unattended run
    /// sent, and automatic input into an unattended run, mark the new run;
    /// a steer that joins the running turn leaves its mark as it was.
    #[tokio::test]
    async fn steers_that_become_new_turns_are_marked() {
        use crate::model::SendMode;
        use crate::runtime::{SteerOutcome, TurnEventSink as _};
        use crate::tests::{FakeRuntime, harness_with, scope};

        let h = harness_with(FakeRuntime {
            gentle: true,
            ..FakeRuntime::default()
        })
        .await;
        let runs = h.engine.unattended_runs();
        h.engine
            .ensure_thread(&thread("restart-fire"), &scope(), None)
            .await
            .unwrap();

        let t = running_unattended(&h, "steer-target", "s0").await;
        h.engine
            .send(&fire_ctx(), &t, "joins", SendMode::Auto)
            .await
            .unwrap();
        assert_eq!(h.rt.steered_on(&t), vec!["joins"]);
        assert!(runs.run_unattended(&t, Some("s0")), "steered: as it was");
        assert!(!runs.run_unattended(&t, Some("other")));

        h.rt.script_steers(&[SteerOutcome::Restarted]);
        let sent = h
            .engine
            .send(&fire_ctx(), &t, "becomes a turn", SendMode::Auto)
            .await
            .unwrap();
        assert_eq!(sent["delivery"], "restarted", "{sent}");
        h.engine
            .turn_started(&t, Some("s1".into()), crate::model::now_ms())
            .await;
        assert!(runs.run_unattended(&t, Some("s1")), "the new run");
        assert!(!runs.run_unattended(&t, Some("s0")));

        // A delegated result steered into an unattended parent.
        let parent = running_unattended(&h, "steer-parent", "p0").await;
        h.rt.script_steers(&[SteerOutcome::Restarted]);
        h.engine
            .steer_automatic(&parent, "the child's result", false)
            .await
            .unwrap();
        h.engine
            .turn_started(&parent, Some("p1".into()), crate::model::now_ms())
            .await;
        assert!(runs.run_unattended(&parent, Some("p1")));
        assert!(!runs.run_unattended(&parent, Some("p0")));
    }

    /// An unattended run's message never joins a turn a person is running:
    /// it waits in the queue (still marked) and runs as its own unattended
    /// turn once the person's turn ends.
    #[tokio::test]
    async fn an_unattended_send_waits_for_a_persons_turn() {
        use crate::model::SendMode;
        use crate::tests::{finish, harness, scope};

        let h = harness().await;
        let runs = h.engine.unattended_runs();
        h.engine
            .ensure_thread(&thread("restart-fire"), &scope(), None)
            .await
            .unwrap();
        let t = thread("person-running");
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        h.engine
            .store()
            .set_turn_running(&t, Some("mine"), crate::model::now_ms())
            .await
            .unwrap();

        let sent = h
            .engine
            .send(&fire_ctx(), &t, "look at Mail", SendMode::Auto)
            .await
            .unwrap();
        assert_eq!(sent["delivery"], "queued", "{sent}");
        assert!(h.rt.steered_on(&t).is_empty(), "never steered");
        assert!(!runs.run_unattended(&t, Some("mine")));
        let items = h.engine.store().queue(&t, false).await.unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].unattended);

        // An explicit steer is refused, as on a runtime that cannot steer.
        let steer = h
            .engine
            .send(&fire_ctx(), &t, "steer it", SendMode::Steer)
            .await
            .unwrap();
        assert_eq!(steer["status"], "rejected", "{steer}");
        assert!(h.rt.steered_on(&t).is_empty());

        finish(&h.engine, &t, crate::runtime::TurnOutcome::completed(None)).await;
        *h.rt.next_run.lock().unwrap() = Some("drained".into());
        h.engine.tick().await;
        assert_eq!(h.rt.starts_on(&t), vec!["look at Mail"]);
        assert!(runs.run_unattended(&t, Some("drained")));
    }

    /// A finished unattended run's mark no longer makes a run-less caller
    /// count; the engine's own follow-up of it still starts unattended, and
    /// a start already waiting for a newer run keeps its mark.
    #[tokio::test]
    async fn a_finished_run_no_longer_counts() {
        use crate::model::Author;
        use crate::tests::{finish, harness, scope};

        let h = harness().await;
        let runs = h.engine.unattended_runs();
        let t = thread("finished-schedule");
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        h.engine
            .store()
            .queue_add(&t, "[Scheduled: Mail]\n\ncheck mail", Author::Schedule)
            .await
            .unwrap();
        *h.rt.next_run.lock().unwrap() = Some("sched".into());
        h.engine.tick().await;
        assert!(runs.run_unattended(&t, None));
        finish(&h.engine, &t, crate::runtime::TurnOutcome::completed(None)).await;
        assert!(!runs.run_unattended(&t, None), "an old run's mark");
        assert!(!runs.run_unattended(&t, Some("later")));

        runs.begin(&t, TurnOrigin::ResultDelivery, false)
            .started(Some("follow-up"));
        assert!(runs.run_unattended(&t, Some("follow-up")));

        // A restart waiting for its run outlives the cancelled run's end.
        let starting = runs
            .begin(&t, TurnOrigin::AgentSend, true)
            .superseding(Some("follow-up"));
        starting.restarted();
        runs.finished(&t, Some("follow-up"));
        assert!(runs.run_unattended(&t, None));
        runs.bind_starting(&t, "next");
        assert!(runs.run_unattended(&t, Some("next")));
    }

    /// A steer an unattended run sent that comes back to the queue after
    /// its delivery row is gone comes back unattended.
    #[tokio::test]
    async fn a_recovered_steer_keeps_its_mark() {
        use crate::model::{Author, SteerState};
        use crate::runtime::SteerId;
        use crate::steers::SteerRecord;
        use crate::tests::{harness, scope};

        let h = harness().await;
        let t = thread("recovered-steer");
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        for (raw, unattended) in [("unattended", true), ("attended", false)] {
            let id = SteerId::generate();
            let now = crate::model::now_ms();
            h.engine
                .store()
                .insert_steer(&SteerRecord {
                    id: id.clone(),
                    thread_id: t.clone(),
                    run_id: Some(format!("gone-{raw}")),
                    text: raw.into(),
                    created_by: Author::Agent,
                    state: SteerState::Pending,
                    queue_id: None,
                    sent_at: now,
                    updated_at: now,
                    unattended,
                    declared_reads: Vec::new(),
                })
                .await
                .unwrap();
            h.engine.store().recover_steer(&t, &id).await.unwrap();
        }
        let items = h.engine.store().queue(&t, false).await.unwrap();
        let marks: Vec<(String, bool)> = items
            .iter()
            .map(|q| (q.text.clone(), q.unattended))
            .collect();
        assert_eq!(
            marks,
            vec![("unattended".into(), true), ("attended".into(), false)]
        );
    }

    /// A backend restart keeps the marks: an engine reopened on the same
    /// store counts a schedule's run as unattended before anything runs,
    /// its recovered follow-up (auto-continue) starts unattended, and a
    /// mark a person's turn lifted stays lifted.
    #[tokio::test]
    async fn marks_survive_a_backend_restart() {
        use crate::model::Author;
        use crate::tests::{harness, open_engine, scope};

        let h = harness().await;
        let first = open_engine(&h.db).await;
        first.register_runtime(h.rt.clone());
        let sched = thread("durable-schedule");
        let mine = thread("durable-person");
        let reads = ["computer_use.eng.get_app_state".to_string()];
        for (t, run) in [(&sched, "sched-run"), (&mine, "mine-run")] {
            first.ensure_thread(t, &scope(), None).await.unwrap();
            let text = "[Scheduled: Mail]\n\ncheck mail";
            let store = first.store();
            if t == &sched {
                store.queue_add_scheduled(t, text, &reads).await.unwrap();
            } else {
                store.queue_add(t, text, Author::Schedule).await.unwrap();
            }
            *h.rt.next_run.lock().unwrap() = Some(run.into());
            first.tick().await;
        }
        assert!(
            first
                .unattended_runs()
                .run_unattended(&sched, Some("sched-run"))
        );
        // The person took `mine` over after its schedule's turn.
        first
            .unattended
            .begin(&mine, TurnOrigin::UserPrompt, false)
            .started(Some("person-run"));
        first.save_unattended().await.unwrap();
        drop(first);

        let reopened = open_engine(&h.db).await;
        let runs = reopened.unattended_runs();
        assert!(
            runs.run_unattended(&sched, Some("sched-run")),
            "recovered run"
        );
        assert!(!runs.run_unattended(&sched, Some("other")));
        assert!(!runs.run_unattended(&mine, None), "lifted stays lifted");
        // The schedule's declared reads came back with its run's mark.
        assert_eq!(&*runs.declared_reads(&sched, Some("sched-run")), &reads);
        reopened
            .unattended
            .begin(&sched, TurnOrigin::AutoContinue, false)
            .started(Some("continued"));
        assert!(runs.run_unattended(&sched, Some("continued")));
        assert!(runs.declared_reads(&sched, None).is_empty(), "follow-ups");
        reopened.save_unattended().await.unwrap();

        // An older backend writes the mark alone: reads stored for an
        // earlier generation never count under its newer mark.
        let store = reopened.store();
        let stale = StoredReads::encode(1, &reads).unwrap();
        store
            .exec(
                "UPDATE orch_unattended SET mark = 'run', run_id = 'old-run', \
                 generation = 2, declared_reads = ?2 WHERE thread_id = ?1",
                vec![s(sched.as_str()), stale],
            )
            .await
            .unwrap();
        let restored = UnattendedRuns::restore(store.unattended_marks().await.unwrap());
        assert!(restored.run_unattended(&sched, Some("old-run")));
        assert!(restored.declared_reads(&sched, Some("old-run")).is_empty());
        reopened
            .unattended
            .begin(&mine, TurnOrigin::AutoContinue, false)
            .started(Some("mine-continued"));
        assert!(!runs.run_unattended(&mine, None));
    }

    /// An older write never replaces a newer one (two writers racing, or
    /// another engine sharing the store).
    #[tokio::test]
    async fn an_older_mark_write_never_wins() {
        use crate::tests::harness;
        let h = harness().await;
        let t = thread("durable-order");
        let write = |mark: Option<Mark>, generation| MarkWrite {
            thread: t.clone(),
            mark,
            generation,
        };
        let store = h.engine.store();
        store.put_unattended_mark(&write(None, 20)).await.unwrap();
        store
            .put_unattended_mark(&write(Some(Mark::Run("old".into(), no_reads())), 10))
            .await
            .unwrap();
        let rows = store.unattended_marks().await.unwrap();
        let row = rows.iter().find(|r| r.thread == t).unwrap();
        assert_eq!((row.mark.clone(), row.generation), (None, 20));
        let restored = UnattendedRuns::restore(rows);
        assert!(!restored.run_unattended(&t, None));
        assert_eq!(
            Mark::from_row("unknown", None, no_reads()),
            Some(Mark::Starting {
                superseded: None,
                declared: no_reads()
            })
        );
    }

    /// A write that fails is owed again, but never over a newer change made
    /// while it was in flight; nothing owed is lost.
    #[test]
    fn a_failed_write_is_owed_again_and_the_newer_mark_wins() {
        let runs = Arc::new(UnattendedRuns::default());
        let t = thread("owed");
        let other = thread("owed-other");
        runs.begin(&t, TurnOrigin::Schedule, false)
            .started(Some("r1"));
        runs.begin(&other, TurnOrigin::Schedule, false)
            .started(Some("o1"));
        let mut first = runs.take_dirty();
        first.sort_by(|a, b| a.thread.as_str().cmp(b.thread.as_str()));
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].mark, Some(Mark::Run("r1".into(), no_reads())));
        assert!(runs.take_dirty().is_empty(), "handed to the writer");

        // A person's turn lifts `t` while the writes are in flight; both fail.
        runs.begin(&t, TurnOrigin::UserPrompt, false)
            .started(Some("r2"));
        for write in &first {
            runs.owe_again(write);
        }
        let mut second = runs.take_dirty();
        second.sort_by(|a, b| a.thread.as_str().cmp(b.thread.as_str()));
        assert_eq!(second.len(), 2, "nothing lost");
        assert_eq!(second[0].thread, t);
        assert_eq!(second[0].mark, None, "the newer mark wins");
        assert!(second[0].generation > first[0].generation);
        assert_eq!(second[1], first[1], "the other is owed as it was");

        // Failed again with nothing newer: owed again, unchanged.
        for write in &second {
            runs.owe_again(write);
        }
        let mut third = runs.take_dirty();
        third.sort_by(|a, b| a.thread.as_str().cmp(b.thread.as_str()));
        assert_eq!(third, second);
    }

    /// One bad row never stops the engine opening: a row whose mark or
    /// generation does not read counts every run of its thread (fail
    /// closed) until a person's started turn lifts it, and that lift is
    /// stored over the bad row; a row naming no thread is skipped.
    #[tokio::test]
    async fn a_bad_mark_row_never_stops_the_engine_opening() {
        use crate::tests::{harness, open_engine};

        let h = harness().await;
        let store = h.engine.store();
        for (raw, mark, run, generation) in [
            ("bad-generation", "run", "r1", "'not a number'"),
            ("bad/thread", "run", "r1", "5"),
            ("", "run", "r1", "6"),
            ("good-row", "run", "g1", "7"),
        ] {
            store
                .exec(
                    &format!(
                        "INSERT INTO orch_unattended (thread_id, mark, run_id, generation, updated_at) \
                         VALUES (?1, ?2, ?3, {generation}, 0)"
                    ),
                    vec![s(raw), s(mark), s(run)],
                )
                .await
                .unwrap();
        }
        let bad = thread("bad-generation");
        let reopened = open_engine(&h.db).await;
        let runs = reopened.unattended_runs();
        assert!(runs.run_unattended(&bad, Some("any")), "every run counts");
        assert!(runs.run_unattended(&thread("good-row"), Some("g1")));

        reopened
            .unattended
            .begin(&bad, TurnOrigin::UserPrompt, false)
            .started(Some("person"));
        reopened.save_unattended().await.unwrap();
        let again = open_engine(&h.db).await;
        assert!(
            !again.unattended_runs().run_unattended(&bad, None),
            "the person's lift replaced the bad row"
        );
    }

    /// A start the runtime refuses puts the thread's mark back and stores
    /// that at once: a crash right after never leaves the refused start's
    /// `Starting` mark in the store.
    #[tokio::test]
    async fn a_refused_start_stores_the_mark_put_back() {
        use crate::model::Author;
        use crate::tests::{harness, open_engine, scope};

        let h = harness().await;
        let t = thread("refused-durable");
        h.engine.ensure_thread(&t, &scope(), None).await.unwrap();
        h.rt.unknown.lock().unwrap().push(t.clone());
        h.engine
            .store()
            .queue_add(&t, "[Scheduled: Mail]\n\ncheck mail", Author::Schedule)
            .await
            .unwrap();
        h.engine.tick().await;
        assert!(h.rt.starts_on(&t).is_empty(), "refused");
        // No later tick: what a crash now would leave.
        let reopened = open_engine(&h.db).await;
        assert!(!reopened.unattended_runs().run_unattended(&t, None));
    }

    /// Only the starting thread's own mark write can stop its start: when
    /// it fails nothing reaches the runtime (the queued item waits for the
    /// tick); another thread's failing write is retried on the tick and
    /// never blocks an attended or unattended start elsewhere.
    #[tokio::test]
    async fn only_the_starting_threads_own_mark_write_fails_its_start() {
        use crate::model::Author;
        use crate::tests::{harness, open_engine, scope};

        let h = harness().await;
        let store = h.engine.store();
        let runs = h.engine.unattended_runs();
        for event in ["INSERT", "UPDATE"] {
            store
                .exec(
                    &format!(
                        "CREATE TRIGGER refuse_mark_{event} BEFORE {event} ON orch_unattended \
                         WHEN NEW.thread_id IN ('fail-own', 'fail-other') \
                         BEGIN SELECT RAISE(ABORT, 'refused'); END"
                    ),
                    vec![],
                )
                .await
                .unwrap();
        }
        let own = thread("fail-own");
        let other = thread("fail-other");
        let attended = thread("ok-attended");
        let scheduled = thread("ok-scheduled");
        for t in [&own, &other, &attended, &scheduled] {
            h.engine.ensure_thread(t, &scope(), None).await.unwrap();
        }
        // An owed write the store refuses.
        h.engine
            .unattended
            .begin(&other, TurnOrigin::Schedule, false)
            .started(Some("o1"));

        store
            .queue_add(&own, "[Scheduled: Mail]\n\ncheck mail", Author::Schedule)
            .await
            .unwrap();
        h.engine.tick().await;
        assert!(h.rt.starts_on(&own).is_empty(), "its mark was not stored");
        assert!(!runs.run_unattended(&own, None), "the mark was put back");
        assert_eq!(store.queue(&own, false).await.unwrap().len(), 1);

        store
            .queue_add(&attended, "my own words", Author::User)
            .await
            .unwrap();
        store
            .queue_add(&scheduled, "[Scheduled: Mail]\n\ncheck", Author::Schedule)
            .await
            .unwrap();
        h.engine.tick().await;
        assert_eq!(h.rt.starts_on(&attended).len(), 1, "attended start");
        assert_eq!(h.rt.starts_on(&scheduled).len(), 1, "unattended start");
        assert!(runs.run_unattended(&scheduled, None));

        // The store takes writes again: the tick writes what is owed.
        for event in ["INSERT", "UPDATE"] {
            store
                .exec(&format!("DROP TRIGGER refuse_mark_{event}"), vec![])
                .await
                .unwrap();
        }
        h.engine.wake_backoff.clear(&own); // the failed start backed off
        h.engine.tick().await;
        assert_eq!(h.rt.starts_on(&own).len(), 1, "drained once stored");
        let reopened = open_engine(&h.db).await;
        let stored = reopened.unattended_runs();
        assert!(stored.run_unattended(&other, Some("o1")), "the owed write");
        assert!(stored.run_unattended(&own, None));
        assert!(stored.run_unattended(&scheduled, None));
    }

    /// A context handoff an unattended run made (`t3_thread merge_back`)
    /// is delivered as an unattended turn on the target, whether it starts
    /// a turn there or restarts the running one, and keeps its mark on the
    /// stored transfer; a person's own merge stays attended.
    #[tokio::test]
    async fn an_unattended_runs_handoff_starts_an_unattended_turn() {
        use crate::model::Author;
        use crate::runtime::{HistoryRole, SteerOutcome, TurnEventSink as _};
        use crate::tests::{FakeRuntime, ctx, finish, harness_with, msg, open_engine, scope};

        let h = harness_with(FakeRuntime {
            gentle: true,
            ..FakeRuntime::default()
        })
        .await;
        let runs = h.engine.unattended_runs();
        let fork = thread("handoff-fork");
        h.engine.ensure_thread(&fork, &scope(), None).await.unwrap();
        h.rt.history.lock().unwrap().insert(
            fork.clone(),
            vec![
                msg(HistoryRole::User, "look at Mail"),
                msg(HistoryRole::Assistant, "three new messages"),
            ],
        );
        let fork_row = h.engine.store().thread(&fork).await.unwrap().unwrap();
        let fire = CallContext {
            unattended: true,
            ..ctx("handoff-fork")
        };
        let merge = |target: ThreadId, from: CallContext, by: Author| {
            let engine = std::sync::Arc::clone(&h.engine);
            let fork_row = fork_row.clone();
            async move {
                engine.ensure_thread(&target, &scope(), None).await.unwrap();
                let out = engine
                    .merge_back(&from, &fork_row, Some(&target), None, None, by)
                    .await
                    .unwrap();
                crate::model::TransferId::new(out["transferId"].as_str().unwrap()).unwrap()
            }
        };

        // Started as its own turn on an idle target.
        let idle = thread("handoff-idle");
        let sent = merge(idle.clone(), fire.clone(), Author::Agent).await;
        *h.rt.next_run.lock().unwrap() = Some("handoff-run".into());
        h.engine.tick().await;
        assert_eq!(h.rt.starts_on(&idle).len(), 1, "delivered");
        assert!(runs.run_unattended(&idle, Some("handoff-run")));
        let stored = open_engine(&h.db)
            .await
            .store()
            .transfer(&sent)
            .await
            .unwrap();
        assert!(stored.unwrap().unattended, "the mark is on the transfer");

        // Never joins a person's running turn: it waits for its end, then
        // starts as an unattended turn.
        let busy = thread("handoff-busy");
        h.engine.ensure_thread(&busy, &scope(), None).await.unwrap();
        h.engine
            .store()
            .set_turn_running(&busy, Some("b0"), crate::model::now_ms())
            .await
            .unwrap();
        merge(busy.clone(), fire.clone(), Author::Agent).await;
        h.engine.tick().await;
        assert!(h.rt.steered_on(&busy).is_empty(), "never steered");
        finish(
            &h.engine,
            &busy,
            crate::runtime::TurnOutcome::completed(None),
        )
        .await;
        *h.rt.next_run.lock().unwrap() = Some("b1".into());
        h.engine.tick().await;
        assert_eq!(h.rt.starts_on(&busy).len(), 1);
        assert!(runs.run_unattended(&busy, Some("b1")));

        // Taken by restarting an unattended running turn: the new run is
        // marked, and the handoff goes out once.
        let running = running_unattended(&h, "handoff-running", "u0").await;
        merge(running.clone(), fire.clone(), Author::Agent).await;
        h.rt.script_steers(&[SteerOutcome::Restarted]);
        h.engine.tick().await;
        assert_eq!(h.rt.steered_on(&running).len(), 1);
        h.engine
            .turn_started(&running, Some("u1".into()), crate::model::now_ms())
            .await;
        assert!(runs.run_unattended(&running, Some("u1")));
        finish(
            &h.engine,
            &running,
            crate::runtime::TurnOutcome::completed(None),
        )
        .await;
        h.engine.tick().await;
        assert!(h.rt.starts_on(&running).is_empty(), "delivered once");

        // A person's merge, and an agent's in an attended run, stay attended.
        for (raw, by) in [
            ("handoff-person", Author::User),
            ("handoff-agent", Author::Agent),
        ] {
            let target = thread(raw);
            let x = merge(target.clone(), ctx("handoff-fork"), by).await;
            h.engine.tick().await;
            assert_eq!(h.rt.starts_on(&target).len(), 1, "{raw} delivered");
            assert!(!runs.run_unattended(&target, None), "{raw}");
            let stored = h.engine.store().transfer(&x).await.unwrap().unwrap();
            assert!(!stored.unattended);
        }
        // An unattended run's own merge, made from a person's ctx route.
        let by_person = thread("handoff-person-unattended-ctx");
        merge(by_person.clone(), fire, Author::User).await;
        h.engine.tick().await;
        assert!(!runs.run_unattended(&by_person, None));
    }
}
