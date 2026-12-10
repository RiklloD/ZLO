//! How often the engine's tick runs.
//!
//! The tick used to run every `period` (2 s) forever, issuing a dozen-plus
//! SQLite queries per pass even with nothing to do. Now the loop keeps that
//! pace only while the engine is busy — a turn running, a write in the last
//! [`HOT_WINDOW_MS`], a step that failed, an owed write — and otherwise
//! sleeps until the earliest durable deadline (schedule fire, usage-limit
//! resume, agent-request expiry, remote-task poll, wake back-off), capped at
//! [`IDLE_CEILING`]. Any write through the [`Store`](crate::store::Store)
//! wakes an idle loop at once, so new work never waits for the ceiling.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use libsql::Value;
use tokio::sync::Notify;

use crate::engine::Engine;
use crate::model::{Millis, Settings, now_ms};
use crate::store::{Cols, Result, Store};

/// After the last write, the tick keeps its busy pace this long: grace
/// windows (cancel 20 s, lost child settles 60 s) and back-offs that follow
/// a change are measured from it.
pub(crate) const HOT_WINDOW_MS: Millis = 90_000;

/// The longest an idle engine sleeps between ticks. Any write through
/// `Store` wakes the loop immediately via `StoreActivity::note_write`; 60 s
/// keeps cross-process writes and non-deadline steps responsive while halving
/// idle wakeups compared to 30 s.
pub(crate) const IDLE_CEILING: Duration = Duration::from_secs(60);

/// A write signal burst (a transaction per statement) is folded into one
/// tick after this pause.
const WAKE_COALESCE: Duration = Duration::from_millis(100);

/// Write generation and wake signal of one store (shared by its clones).
#[derive(Debug, Default)]
pub(crate) struct StoreActivity {
    generation: AtomicU64,
    last_write_ms: AtomicI64,
    wake: Notify,
}

impl StoreActivity {
    /// A write committed: bump the generation and wake an idle tick loop.
    pub(crate) fn note_write(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.last_write_ms.store(now_ms(), Ordering::Release);
        self.wake.notify_waiters();
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn last_write_ms(&self) -> Millis {
        self.last_write_ms.load(Ordering::Acquire)
    }
}

/// `Store::settings` read once and kept until the store writes them.
///
/// The generation stops a read that raced a write from caching the value
/// from before it: `Store::set_settings` invalidates before and after its
/// write, and a fill only lands when no invalidation happened since the
/// reader's `get`.
#[derive(Debug, Default)]
pub(crate) struct SettingsCache {
    state: Mutex<(u64, Option<Settings>)>,
}

impl SettingsCache {
    fn lock(&self) -> MutexGuard<'_, (u64, Option<Settings>)> {
        // A generation and a cached value: a panic cannot tear them.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn get(&self) -> (u64, Option<Settings>) {
        let state = self.lock();
        (state.0, state.1.clone())
    }

    pub(crate) fn fill(&self, generation: u64, settings: &Settings) {
        let mut state = self.lock();
        if state.0 == generation {
            state.1 = Some(settings.clone());
        }
    }

    pub(crate) fn invalidate(&self) {
        let mut state = self.lock();
        state.0 = state.0.wrapping_add(1);
        state.1 = None;
    }
}

/// What an idle check reads in one query.
struct IdlePlan {
    live_work: i64,
    /// Earliest durable deadline, if any.
    next_due: Option<Millis>,
}

impl Store {
    async fn idle_plan(&self, settings: &Settings) -> Result<IdlePlan> {
        let row = self
            .row(
                "SELECT \
                   (SELECT COUNT(*) FROM orch_live_work), \
                   MIN( \
                     COALESCE((SELECT MIN(next_run_at) FROM orch_schedules \
                               WHERE enabled = 1 AND next_run_at IS NOT NULL), 9223372036854775807), \
                     COALESCE((SELECT MIN(CASE WHEN kind = 'usage_limit' THEN reset_at + ?1 ELSE reset_at END) \
                               FROM orch_recoveries WHERE status = 'armed' \
                               AND (kind != 'usage_limit' OR ?2 = 1)), 9223372036854775807), \
                     COALESCE((SELECT MIN(expires_at) FROM orch_agent_requests \
                               WHERE status = 'pending'), 9223372036854775807), \
                     COALESCE((SELECT MIN(next_poll_at) FROM orch_remote_tasks), 9223372036854775807) \
                   )",
                vec![
                    Value::Integer(settings.usage_limit_grace_ms),
                    Value::Integer(i64::from(settings.resume_on_usage_limit)),
                ],
                |r| {
                    let mut c = Cols::new(r);
                    Ok((c.int()?, c.int()?))
                },
            )
            .await?;
        let (live_work, next_due) = row.unwrap_or((0, i64::MAX));
        Ok(IdlePlan {
            live_work,
            next_due: (next_due != i64::MAX).then_some(next_due),
        })
    }
}

impl Engine {
    /// How long the tick loop waits before the next pass. `failed`: a step
    /// of the pass just run failed (its retry keeps the busy pace).
    pub(crate) async fn next_tick_delay(&self, period: Duration, failed: bool) -> Duration {
        if failed || self.shutting_down.load(Ordering::SeqCst) {
            return period;
        }
        let now = now_ms();
        if now - self.store.activity.last_write_ms() < HOT_WINDOW_MS || self.acks.owes_any() {
            return period;
        }
        let plan = match self.store.settings().await {
            Ok(settings) => self.store.idle_plan(&settings).await,
            Err(error) => Err(error),
        };
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                tracing::debug!(%error, "orchestrator idle check failed; keeping the busy pace");
                return period;
            }
        };
        if plan.live_work > 0 {
            return period;
        }
        let next_due = match (plan.next_due, self.wake_backoff.next_ready()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let ceiling = IDLE_CEILING.max(period);
        match next_due {
            Some(due) => {
                let until = u64::try_from(due - now).unwrap_or(0);
                Duration::from_millis(until).clamp(period, ceiling)
            }
            None => ceiling,
        }
    }

    /// Run the tick loop until the engine is dropped or shuts down. Holds
    /// only a weak reference while sleeping.
    pub(crate) async fn run_tick_loop(weak: std::sync::Weak<Self>, period: Duration) {
        let Some(activity) = weak
            .upgrade()
            .map(|engine| std::sync::Arc::clone(&engine.store.activity))
        else {
            return;
        };
        let mut delay = Duration::ZERO;
        let mut seen_generation = activity.generation();
        loop {
            if delay > period {
                // Idle: sleep to the next deadline, or until a write lands.
                let notified = activity.wake.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if activity.generation() != seen_generation {
                    // A write landed while the delay was being worked out.
                    delay = WAKE_COALESCE;
                }
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    () = &mut notified => tokio::time::sleep(WAKE_COALESCE).await,
                }
            } else {
                tokio::time::sleep(delay).await;
            }
            let Some(engine) = weak.upgrade() else { break };
            if engine.shutting_down.load(Ordering::SeqCst) {
                break;
            }
            let failed = engine.tick_pass().await;
            seen_generation = activity.generation();
            delay = engine.next_tick_delay(period, failed).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_racing_a_write_never_caches_the_old_value() {
        let cache = SettingsCache::default();
        let (before, _) = cache.get();
        cache.invalidate(); // the write begins
        cache.fill(before, &Settings::default());
        assert!(cache.get().1.is_none(), "a stale fill must not land");
        let (after, _) = cache.get();
        cache.fill(after, &Settings::default());
        assert!(cache.get().1.is_some());
    }

    /// An idle engine's tick writes nothing, sleeps to the ceiling, and goes
    /// back to the busy pace as soon as anything is written.
    #[tokio::test]
    async fn idle_engine_backs_off_and_a_write_restores_the_busy_pace() {
        let h = crate::tests::harness().await;
        let period = Duration::from_secs(2);
        h.engine.tick().await;
        let generation = h.engine.store.activity.generation();
        h.engine.tick().await;
        assert_eq!(
            h.engine.store.activity.generation(),
            generation,
            "an idle tick must not write"
        );

        // Nothing written lately: the idle ceiling.
        h.engine
            .store
            .activity
            .last_write_ms
            .store(0, Ordering::Release);
        assert_eq!(h.engine.next_tick_delay(period, false).await, IDLE_CEILING);
        // A failed step keeps the busy pace.
        assert_eq!(h.engine.next_tick_delay(period, true).await, period);

        // A write wakes waiters and restores the busy pace.
        let notified = h.engine.store.activity.wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let settings = h
            .engine
            .store
            .set_settings(&serde_json::json!({"max_running_per_parent": 3}))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), notified)
            .await
            .expect("a write wakes the idle tick loop");
        assert_eq!(h.engine.next_tick_delay(period, false).await, period);
        // The cached settings follow the write.
        assert_eq!(h.engine.store.settings().await.unwrap(), settings);
    }

    /// An armed usage-limit resume caps the idle sleep at its due time.
    #[tokio::test]
    async fn idle_sleep_ends_at_the_next_durable_deadline() {
        let h = crate::tests::harness().await;
        let period = Duration::from_secs(2);
        h.engine
            .store
            .set_settings(&serde_json::json!({"usage_limit_grace_ms": 0}))
            .await
            .unwrap();
        h.engine
            .store
            .exec(
                "INSERT INTO orch_agent_requests (id, thread_id, kind, status, created_at, expires_at) \
                 VALUES ('r1', 't', 'question', 'pending', ?1, ?2)",
                vec![Value::Integer(now_ms()), Value::Integer(now_ms() + 10_000)],
            )
            .await
            .unwrap();
        h.engine
            .store
            .activity
            .last_write_ms
            .store(0, Ordering::Release);
        let delay = h.engine.next_tick_delay(period, false).await;
        assert!(
            delay > period && delay <= Duration::from_secs(10),
            "idle sleep must end by the request's expiry, got {delay:?}"
        );
    }
}
