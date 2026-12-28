//! Which reasoning effort a turn runs at: the one picked for its thread, else
//! [`DEFAULT_EFFORT`] on every provider whose model has it. A model without
//! levels, or without that one, is left to its provider.

use std::time::{Duration, Instant};

use crate::engine::{Engine, Result};
use crate::model::ThreadRecord;
use crate::runtime::CatalogProvider;

/// The effort of a turn nobody picked one for.
pub const DEFAULT_EFFORT: &str = "medium";

/// What Nova may start work at, lightest first. Never the lightest or the
/// heaviest a model has: those are the person's to pick.
pub const NOVA_EFFORTS: [&str; 3] = [DEFAULT_EFFORT, "high", "xhigh"];

/// How long an agent program's list is believed when it lacks a model.
const RELIST_AFTER: Duration = Duration::from_secs(600);

/// An agent program's list as it was last read. Reading it can start the
/// program, which no turn should wait for each time.
pub(crate) struct Listed {
    at: Instant,
    providers: Vec<CatalogProvider>,
}

fn levels<'p>(p: &'p CatalogProvider, model: Option<&str>) -> &'p [String] {
    if !knows(p, model) && model.is_some_and(carries_level) {
        return &[];
    }
    model
        .and_then(|model| p.model_efforts.get(model))
        .unwrap_or(&p.efforts)
}

fn knows(p: &CatalogProvider, model: Option<&str>) -> bool {
    model.is_none_or(|model| p.models.iter().any(|m| m == model))
}

/// A model id nobody lists that names its level itself (`gemini-3-high`,
/// from an agent that has the level in the model's name).
fn carries_level(model: &str) -> bool {
    const LEVELS: [&str; 7] = ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
    model
        .rsplit_once('-')
        .is_some_and(|(_, level)| LEVELS.contains(&level))
}

impl Engine {
    /// The effort `thread`'s next turn runs at: the pick, else the default.
    pub async fn turn_effort(&self, thread: &ThreadRecord) -> Result<Option<String>> {
        match self.store.thread_effort(&thread.thread_id).await? {
            Some(picked) => Ok(Some(picked)),
            None => Ok(self.default_effort(thread).await),
        }
    }

    /// [`DEFAULT_EFFORT`], where the model `thread` runs on has it.
    pub(crate) async fn default_effort(&self, thread: &ThreadRecord) -> Option<String> {
        let offered = self.offered_efforts(thread).await;
        offered.into_iter().find(|level| level == DEFAULT_EFFORT)
    }

    /// Set the effort Nova chose for `thread`, or the closest below it that
    /// its model has. Answers what was set; `None`: the model has none of
    /// [`NOVA_EFFORTS`] up to it, and nothing was changed.
    pub async fn choose_effort(
        &self,
        thread: &ThreadRecord,
        wanted: &str,
    ) -> Result<Option<&'static str>> {
        let Some(most) = NOVA_EFFORTS.iter().position(|level| *level == wanted) else {
            return Err(crate::error::OrchestratorError::invalid(format!(
                "effort must be one of {}",
                NOVA_EFFORTS.join(", ")
            )));
        };
        let offered = self.offered_efforts(thread).await;
        let fits = NOVA_EFFORTS[..=most] // safety: a list, cut at an index found in it
            .iter()
            .rev()
            .find(|level| offered.iter().any(|o| o == *level))
            .copied();
        if fits.is_some() {
            self.store
                .set_thread_effort(&thread.thread_id, fits)
                .await?;
        }
        Ok(fits)
    }

    /// The efforts the model `thread` runs on takes; empty when it has none,
    /// or its runtime picks one itself (a provider's cloud).
    async fn offered_efforts(&self, thread: &ThreadRecord) -> Vec<String> {
        let Ok(runtime) = self.runtime(&thread.runtime_id) else {
            return Vec::new(); // silent-ok: the start itself reports a runtime that is gone
        };
        if runtime.is_hosted() {
            return Vec::new();
        }
        let on = thread
            .provider
            .as_deref()
            .unwrap_or(thread.runtime_id.as_str());
        let model = thread.model.as_deref();
        // ZLO's own loop runs on what the person set last, and lists it
        // without starting anything.
        let native = thread.runtime_id == self.default_runtime;
        if !native
            && let Ok(listed) = self.listed_efforts.lock()
            && let Some(last) = listed.get(&thread.runtime_id)
            && let Some(p) = last.providers.iter().find(|p| p.provider == on)
            && (knows(p, model) || last.at.elapsed() < RELIST_AFTER)
        {
            return levels(p, model).to_vec();
        }
        let providers = match runtime.catalog(&thread.scope).await {
            Ok(providers) => providers,
            Err(error) => {
                tracing::debug!(%error, "efforts not read; the provider's own applies");
                return Vec::new();
            }
        };
        let offered = providers
            .iter()
            .find(|p| p.provider == on)
            .map(|p| levels(p, model).to_vec())
            .unwrap_or_default();
        if !native && let Ok(mut listed) = self.listed_efforts.lock() {
            let at = Instant::now();
            listed.insert(thread.runtime_id.clone(), Listed { at, providers });
        }
        offered
    }
}
