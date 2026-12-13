//! The engine's side of keeping coding-agent CLIs current: the
//! [`CliMaintenance`] port the host implements, and [`RuntimeHold`], which
//! keeps new turns off the runtimes a program serves while it is replaced.

use std::sync::{Arc, Weak};

use ironclaw_product_contracts::cli_updates::{CliAgentId, CliUpdatesView};

use super::Engine;
use super::Result;
use crate::error::OrchestratorError;
use crate::model::RuntimeId;

/// Keeps the programs behind the host's runtimes current (coding-agent
/// CLIs): what is installed and how new it is, and updating one. The
/// implementation holds the runtimes a program serves while it replaces it
/// ([`Engine::hold_runtimes`]).
#[async_trait::async_trait]
pub trait CliMaintenance: Send + Sync {
    /// What is known now; never waits on the network.
    async fn status(&self, engine: &Arc<Engine>) -> Result<CliUpdatesView>;
    /// Look the newest releases up again, then answer the status.
    async fn check(&self, engine: &Arc<Engine>) -> Result<CliUpdatesView>;
    /// Start updating `agent` (answers at once).
    async fn start(&self, engine: &Arc<Engine>, agent: &CliAgentId) -> Result<CliUpdatesView>;
    /// Call off an update of `agent` whose updater has not started.
    async fn cancel(&self, engine: &Arc<Engine>, agent: &CliAgentId) -> Result<CliUpdatesView>;
}

/// While alive, no turn starts on the runtimes it names (the ones already
/// running go on); a turn that would start waits in its queue. Dropping it
/// lets them start again at the next tick.
#[must_use = "the runtimes are held only while the hold is alive"]
pub struct RuntimeHold {
    engine: Weak<Engine>,
    ids: Vec<RuntimeId>,
}

impl Drop for RuntimeHold {
    fn drop(&mut self) {
        let Some(engine) = self.engine.upgrade() else {
            return;
        };
        // A poisoned map is still the map: a hold must always be released.
        let mut holds = engine
            .runtime_holds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for id in &self.ids {
            if let Some(count) = holds.get_mut(id) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    holds.remove(id);
                }
            }
        }
    }
}

impl Engine {
    /// Wire what keeps the host's CLIs current (first call wins).
    pub fn set_cli_maintenance(&self, maintenance: Arc<dyn CliMaintenance>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "first call wins: the host wires one maintenance per process"
        )]
        let _ = self.cli_maintenance.set(maintenance);
    }

    /// What keeps the host's CLIs current; an error when none is wired.
    pub fn cli_maintenance(&self) -> Result<Arc<dyn CliMaintenance>> {
        self.cli_maintenance.get().cloned().ok_or_else(|| {
            OrchestratorError::request(
                "cli_updates_unavailable",
                "This backend does not manage coding-agent CLIs.",
            )
        })
    }

    /// Hold `ids`: from now on no turn starts on them until the hold is
    /// dropped. Taken under the dispatch lock, so a start that was already
    /// under way has finished (and counts as running) when this returns.
    pub async fn hold_runtimes(&self, ids: Vec<RuntimeId>) -> RuntimeHold {
        let _guard = self.dispatch.lock().await;
        // A poisoned map is still the map: a hold must always be taken.
        let mut holds = self
            .runtime_holds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for id in &ids {
            *holds.entry(id.clone()).or_insert(0) += 1;
        }
        drop(holds);
        RuntimeHold {
            engine: self.me.clone(),
            ids,
        }
    }

    /// Whether a [`RuntimeHold`] keeps turns off `id`.
    pub(crate) fn runtime_held(&self, id: &RuntimeId) -> bool {
        self.runtime_holds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(id)
    }

    /// Whether any runtime is held.
    pub(crate) fn any_runtime_held(&self) -> bool {
        !self
            .runtime_holds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }

    /// How many threads have a turn running on one of `ids`.
    pub async fn running_threads_on(&self, ids: &[RuntimeId]) -> Result<u32> {
        self.store.running_threads_on(ids).await
    }
}
