use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use wasmtime::{Config, Engine};

pub use ironclaw_wasm_limiter::WasmResourceLimiter;

/// Epoch tick interval used as the backup timeout mechanism.
pub const EPOCH_TICK_INTERVAL: Duration = Duration::from_millis(500);

const DEFAULT_MEMORY_BYTES: u64 = 10 * 1024 * 1024;
const DEFAULT_FUEL: u64 = 500_000_000;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct SandboxLimits {
    pub memory_bytes: u64,
    pub fuel: u64,
    pub timeout: Duration,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            memory_bytes: DEFAULT_MEMORY_BYTES,
            fuel: DEFAULT_FUEL,
            timeout: DEFAULT_TIMEOUT,
        }
    }
}

impl SandboxLimits {
    pub fn with_memory_bytes(mut self, memory_bytes: u64) -> Self {
        self.memory_bytes = memory_bytes;
        self
    }

    pub fn with_fuel(mut self, fuel: u64) -> Self {
        self.fuel = fuel;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("failed to create WASM engine: {0}")]
    EngineCreationFailed(String),
}

/// Build a component-model engine plus the epoch ticker that drives its
/// wall-clock interruption.
///
/// The ticker parks with zero wakeups while no execution is in flight; every
/// store that runs guest code must be driven under an
/// [`EpochActivityGuard`] obtained from [`EpochTicker::activate`].
pub fn component_engine(
    thread_name: impl Into<String>,
) -> Result<(Engine, EpochTicker), SandboxError> {
    let mut config = Config::new();
    configure_component_engine(&mut config);
    let engine = Engine::new(&config)
        .map_err(|error| SandboxError::EngineCreationFailed(error.to_string()))?;
    let ticker = spawn_epoch_ticker(&engine, thread_name)?;
    Ok((engine, ticker))
}

fn configure_component_engine(config: &mut Config) {
    config.consume_fuel(true);
    config.epoch_interruption(true);
    config.wasm_component_model(true);
    config.wasm_threads(false);
    config.debug_info(false);
}

#[derive(Debug, Default)]
struct TickerState {
    /// Executions currently holding an [`EpochActivityGuard`].
    active: usize,
    /// Set once every [`EpochTicker`] clone is dropped.
    shutdown: bool,
    /// Epoch increments performed so far (observability for tests).
    ticks: u64,
}

#[derive(Debug, Default)]
struct TickerShared {
    state: Mutex<TickerState>,
    wake: Condvar,
}

impl TickerShared {
    fn lock(&self) -> MutexGuard<'_, TickerState> {
        // The state is a pair of counters and a flag; a panic while holding
        // the lock cannot leave it logically torn, so recover from poison.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Owner side of the ticker: dropping the last clone stops the thread.
#[derive(Debug)]
struct TickerOwner {
    shared: Arc<TickerShared>,
}

impl Drop for TickerOwner {
    fn drop(&mut self) {
        self.shared.lock().shutdown = true;
        self.shared.wake.notify_all();
    }
}

/// Handle to a per-engine epoch ticker. Cheap to clone; the ticker thread
/// exits once every clone (and the engine) is dropped.
#[derive(Debug, Clone)]
pub struct EpochTicker {
    owner: Arc<TickerOwner>,
}

impl EpochTicker {
    /// Mark one guest execution as in flight. The ticker advances the engine
    /// epoch every [`EPOCH_TICK_INTERVAL`] while at least one guard is alive
    /// and parks (no wakeups) once the last guard drops.
    pub fn activate(&self) -> EpochActivityGuard {
        let shared = Arc::clone(&self.owner.shared);
        let was_idle = {
            let mut state = shared.lock();
            state.active += 1;
            state.active == 1
        };
        if was_idle {
            shared.wake.notify_all();
        }
        EpochActivityGuard { shared }
    }
}

/// RAII marker for one in-flight guest execution; see
/// [`EpochTicker::activate`].
#[derive(Debug)]
pub struct EpochActivityGuard {
    shared: Arc<TickerShared>,
}

impl Drop for EpochActivityGuard {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.active = state.active.saturating_sub(1);
    }
}

/// Spawn the per-engine epoch ticker.
///
/// The ticker holds a `Weak<Engine>` reference rather than a strong clone so
/// that, once every owned `Engine` clone has been dropped by the host, the
/// ticker observes `upgrade() == None`, exits, and the thread joins. Dropping
/// every [`EpochTicker`] clone also wakes a parked ticker so it exits. Without
/// this, every `component_engine` call would leak both a thread and an
/// `Engine` clone for the lifetime of the process — a real problem for tests
/// and for long-running hosts that rebuild runtimes (config reloads,
/// per-installation runtimes, etc.).
///
/// While no execution is active the thread waits on a condvar, so an idle
/// host pays zero timer wakeups for WASM interruption.
fn spawn_epoch_ticker(
    engine: &Engine,
    thread_name: impl Into<String>,
) -> Result<EpochTicker, SandboxError> {
    let weak = engine.weak();
    let shared = Arc::new(TickerShared::default());
    let thread_shared = Arc::clone(&shared);
    std::thread::Builder::new()
        .name(thread_name.into())
        .spawn(move || {
            loop {
                {
                    let mut state = thread_shared.lock();
                    while state.active == 0 && !state.shutdown {
                        state = thread_shared
                            .wake
                            .wait(state)
                            .unwrap_or_else(PoisonError::into_inner);
                    }
                    if state.shutdown {
                        break;
                    }
                }
                std::thread::sleep(EPOCH_TICK_INTERVAL);
                match weak.upgrade() {
                    Some(engine) => {
                        engine.increment_epoch();
                        thread_shared.lock().ticks += 1;
                    }
                    None => break,
                }
            }
        })
        .map_err(|error| SandboxError::EngineCreationFailed(error.to_string()))?;
    Ok(EpochTicker {
        owner: Arc::new(TickerOwner { shared }),
    })
}

#[cfg(test)]
mod tests {
    use ironclaw_wasm_limiter::WasmResourceLimiter;
    use wasmtime::ResourceLimiter;

    impl super::EpochTicker {
        fn ticks(&self) -> u64 {
            self.owner.shared.lock().ticks
        }
    }

    #[test]
    fn limiter_tracks_aggregate_growth_across_memories() {
        let mut limiter = WasmResourceLimiter::new(128 * 1024);
        assert!(limiter.memory_growing(0, 64 * 1024, None).unwrap());
        assert!(limiter.memory_growing(0, 64 * 1024, None).unwrap());
        assert!(!limiter.memory_growing(0, 64 * 1024, None).unwrap());
    }

    #[test]
    fn limiter_allows_component_model_internal_resources() {
        let limiter = WasmResourceLimiter::new(1024);
        assert_eq!(limiter.instances(), 10);
        assert_eq!(limiter.tables(), 10);
        assert_eq!(limiter.memories(), 10);
    }

    #[test]
    fn limiter_reexport_preserves_bookkeeping_accessors() {
        let mut limiter = WasmResourceLimiter::new(128 * 1024);
        assert_eq!(limiter.memory_limit(), 128 * 1024);
        assert_eq!(limiter.memory_used(), 0);

        assert!(limiter.memory_growing(0, 32 * 1024, None).unwrap());
        assert_eq!(limiter.memory_used(), 32 * 1024);
    }

    /// Regression: the epoch ticker thread must observe `Weak::upgrade() ==
    /// None` and exit after every `Engine` clone is dropped. Without this,
    /// each `component_engine` call would permanently leak a thread + an
    /// `Engine` clone, which is visible immediately in test runs and matters
    /// even more in long-running hosts that rebuild runtimes on config
    /// reload or per-installation.
    #[test]
    fn epoch_ticker_exits_when_engine_is_dropped() {
        use super::{EPOCH_TICK_INTERVAL, component_engine};
        use std::thread;
        use std::time::Duration;

        let (engine, ticker) =
            component_engine("sandbox-core-ticker-drop-test").expect("engine should construct");
        // Hold an activity guard so the ticker is running (not parked) when
        // the engine goes away; the Weak<Engine> path must still release it.
        let guard = ticker.activate();
        // Take a weak handle so we can observe when every owned `Engine`
        // clone has been dropped. We piggy-back on wasmtime's own
        // `Engine::weak()` for this.
        let engine_weak = engine.weak();
        // Drop the caller's strong reference. If the ticker is still
        // holding a clone (the pre-fix bug), `upgrade()` will keep
        // succeeding forever.
        drop(engine);
        drop(guard);
        drop(ticker);

        // The ticker wakes at most once per EPOCH_TICK_INTERVAL. Give it a
        // few intervals of slack for scheduler jitter before declaring the
        // shutdown broken.
        let mut released = false;
        for _ in 0..10 {
            thread::sleep(EPOCH_TICK_INTERVAL + Duration::from_millis(100));
            if engine_weak.upgrade().is_none() {
                released = true;
                break;
            }
        }
        assert!(
            released,
            "epoch ticker still holding an Engine clone after >10 tick intervals; the Weak<Engine> shutdown path is broken"
        );
    }

    /// The ticker must not advance (or wake) while no execution is active,
    /// and must resume ticking as soon as one begins.
    #[test]
    fn epoch_ticker_parks_while_idle_and_ticks_while_active() {
        use super::{EPOCH_TICK_INTERVAL, component_engine};
        use std::thread;

        let (_engine, ticker) =
            component_engine("sandbox-core-ticker-park-test").expect("engine should construct");
        thread::sleep(EPOCH_TICK_INTERVAL * 3);
        assert_eq!(ticker.ticks(), 0, "idle ticker must stay parked");

        let guard = ticker.activate();
        let mut ticked = false;
        for _ in 0..20 {
            thread::sleep(EPOCH_TICK_INTERVAL);
            if ticker.ticks() > 0 {
                ticked = true;
                break;
            }
        }
        assert!(ticked, "active ticker must advance the epoch");
        drop(guard);

        // Allow any in-progress tick to finish, then confirm it parks again.
        thread::sleep(EPOCH_TICK_INTERVAL * 2);
        let parked_at = ticker.ticks();
        thread::sleep(EPOCH_TICK_INTERVAL * 3);
        assert_eq!(
            ticker.ticks(),
            parked_at,
            "ticker must park after the last guard drops"
        );
    }
}
