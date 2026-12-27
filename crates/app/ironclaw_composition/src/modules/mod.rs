//! The runtime module seam: an explicit, ordered list of [`RuntimeModule`]s
//! plugged into the boot stages of `runtime/assembly.rs`. Every hook defaults
//! to "contribute nothing"; workers are stopped by `RebornRuntime::shutdown`
//! in declared order. Modules and workers are boxed and owned, never shared.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ironclaw_product_contracts::surface::ProductSurface;

use crate::RebornBuildError;
use crate::runtime::RebornRuntimeError;

mod computer_use;
mod config_sync;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "stage contexts carry borrows no shipped module reads yet"
    )
)]
mod context;
mod extensions_ui;
mod games;
mod history_and_plugins;
mod hooks;
mod host_management;
mod image_gen;
mod memory;
mod scripts;
mod skills;
#[cfg(test)]
mod tests;
mod usage;
// `cfg(test)`, not `test-support`: the harness has no in-crate non-test caller.
#[cfg(test)]
pub(crate) mod test_support;

pub(crate) use image_gen::{ImageBackend, image_backend};

pub(crate) use context::{RuntimeModuleContext, SubstrateObserverStage, SurfaceDecorationContext};

/// The runtime modules this build assembles, in boot order. Vertical modules
/// join this list as they migrate out of the assembly stages.
pub(crate) fn runtime_modules() -> Vec<Box<dyn RuntimeModule>> {
    vec![
        Box::new(history_and_plugins::HistoryAndPluginsModule),
        Box::new(scripts::ScriptsModule::default()),
        Box::new(games::GamesModule::default()),
        Box::new(host_management::HostManagementModule),
        Box::new(config_sync::ConfigSyncModule),
        Box::new(computer_use::ComputerUseModule),
        Box::new(image_gen::ImageGenModule),
        Box::new(usage::UsageModule),
        Box::new(extensions_ui::ExtensionsUiModule),
        Box::new(hooks::HooksModule),
        Box::new(skills::SkillsModule),
        Box::new(memory::MemoryModule),
    ]
}

/// One vertical slice of the runtime, plugged into the boot stages.
pub(crate) trait RuntimeModule: Send + Sync {
    /// Stable, unique identifier; the registry rejects duplicates.
    fn id(&self) -> &'static str;

    /// Stage 1: subscribe process observers before the planned runtime
    /// starts, so replay covers commits made before and after boot.
    fn register_substrate_observers(
        &self,
        _ctx: &mut SubstrateObserverStage<'_>,
    ) -> Result<(), RebornRuntimeError> {
        Ok(())
    }

    /// Stage 4: contribute workers, readiness notes and routes once the
    /// runtime graph exists.
    fn contribute(
        &self,
        _ctx: &RuntimeModuleContext<'_>,
    ) -> Result<ModuleContributions, RebornRuntimeError> {
        Ok(ModuleContributions::default())
    }

    /// Wrap the canonical product surface. Applied after every built-in
    /// decorator, in registry order.
    fn decorate_product_surface(
        &self,
        _ctx: &SurfaceDecorationContext<'_>,
        surface: Arc<dyn ProductSurface>,
    ) -> Result<Arc<dyn ProductSurface>, RebornBuildError> {
        Ok(surface)
    }
}

/// What one module adds to the assembled runtime.
#[derive(Default)]
pub(crate) struct ModuleContributions {
    /// Background work the runtime stops at shutdown, in this order.
    pub(crate) workers: Vec<Box<dyn ManagedWorker>>,
    /// `(component, ready)` notes recorded at boot.
    pub(crate) readiness_notes: Vec<(&'static str, bool)>,
    pub(crate) public_routes: Vec<ironclaw_host_ingress::PublicRouteMount>,
    pub(crate) protected_routes: Vec<ironclaw_host_ingress::ProtectedRouteMount>,
}

/// A background task the runtime owns and stops at shutdown.
pub(crate) trait ManagedWorker: Send + Sync {
    fn name(&self) -> &'static str;

    /// Stop the work and wait for it. Dropping a worker without calling this
    /// drops whatever handle it owns (abort-on-drop handles stop then).
    fn shutdown(self: Box<Self>) -> Pin<Box<dyn Future<Output = ()> + Send>>;
}

/// A [`ManagedWorker`] whose shutdown is one closure over the handle it owns
/// (join handle, abort handle, cancellation token, drop guard).
pub(crate) struct FnWorker<F> {
    name: &'static str,
    stop: F,
}

impl<F, Fut> FnWorker<F>
where
    F: FnOnce() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    pub(crate) fn boxed(name: &'static str, stop: F) -> Box<dyn ManagedWorker> {
        Box::new(Self { name, stop })
    }
}

impl<F, Fut> ManagedWorker for FnWorker<F>
where
    F: FnOnce() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    fn name(&self) -> &'static str {
        self.name
    }

    fn shutdown(self: Box<Self>) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin((self.stop)())
    }
}

/// Workers stopped one after another in declared (push) order, each awaited
/// before the next starts — the order `RebornRuntime::shutdown` relies on.
#[derive(Default)]
pub(crate) struct ManagedWorkerList {
    workers: Vec<Box<dyn ManagedWorker>>,
}

impl ManagedWorkerList {
    pub(crate) fn push(&mut self, worker: Box<dyn ManagedWorker>) {
        self.workers.push(worker);
    }

    /// Declare a worker whose shutdown is `stop`.
    pub(crate) fn push_fn<F, Fut>(&mut self, name: &'static str, stop: F)
    where
        F: FnOnce() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.push(FnWorker::boxed(name, stop));
    }

    pub(crate) fn extend(&mut self, workers: Vec<Box<dyn ManagedWorker>>) {
        self.workers.extend(workers);
    }

    pub(crate) fn names(&self) -> Vec<&'static str> {
        self.workers.iter().map(|worker| worker.name()).collect()
    }

    pub(crate) async fn shutdown_all(self) {
        tracing::debug!(workers = ?self.names(), "stopping runtime workers");
        for worker in self.workers {
            let name = worker.name();
            worker.shutdown().await;
            tracing::debug!(worker = name, "runtime worker stopped");
        }
    }
}

/// The explicit, ordered set of modules one runtime was assembled with.
pub(crate) struct ModuleRegistry {
    modules: Vec<Box<dyn RuntimeModule>>,
}

impl ModuleRegistry {
    /// Fails closed on an empty or duplicate module id: two modules answering
    /// to one id would make every per-module audit ambiguous.
    pub(crate) fn new(modules: Vec<Box<dyn RuntimeModule>>) -> Result<Self, RebornRuntimeError> {
        let mut seen = std::collections::BTreeSet::new();
        for module in &modules {
            let id = module.id();
            if id.is_empty() || !seen.insert(id) {
                return Err(RebornRuntimeError::InvalidArgument {
                    reason: format!("runtime module id `{id}` is empty or registered twice"),
                });
            }
        }
        Ok(Self { modules })
    }

    pub(crate) fn ids(&self) -> Vec<&'static str> {
        self.modules.iter().map(|module| module.id()).collect()
    }

    pub(crate) fn run_substrate_observers(
        &self,
        ctx: &mut SubstrateObserverStage<'_>,
    ) -> Result<(), RebornRuntimeError> {
        self.modules
            .iter()
            .try_for_each(|module| module.register_substrate_observers(ctx))
    }

    /// Every module's contribution, merged in registry order.
    pub(crate) fn collect_contributions(
        &self,
        ctx: &RuntimeModuleContext<'_>,
    ) -> Result<ModuleContributions, RebornRuntimeError> {
        let mut collected = ModuleContributions::default();
        for module in &self.modules {
            let contributions = module.contribute(ctx)?;
            collected.workers.extend(contributions.workers);
            collected
                .readiness_notes
                .extend(contributions.readiness_notes);
            collected.public_routes.extend(contributions.public_routes);
            collected
                .protected_routes
                .extend(contributions.protected_routes);
        }
        Ok(collected)
    }

    pub(crate) fn apply_surface_decorators(
        &self,
        ctx: &SurfaceDecorationContext<'_>,
        surface: Arc<dyn ProductSurface>,
    ) -> Result<Arc<dyn ProductSurface>, RebornBuildError> {
        self.modules.iter().try_fold(surface, |surface, module| {
            module.decorate_product_surface(ctx, surface)
        })
    }
}
