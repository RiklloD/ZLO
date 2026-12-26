//! The scripts vertical: programs agents write (`zlo_script`, and a
//! `t3_schedule` with a script), compiled and run by the script lane
//! (`ironclaw_script`), and what they reach beyond the orchestrator: HTTP, and
//! the plugins, inbox and notes of `ironclaw_assistant`'s `ProductScriptOps`.
//!
//! Wired once per runtime, when its first product surface is built: a second
//! surface over the same runtime must not start the counts of a running script
//! over. The compiler's first build of the SDK takes a while, so it is done
//! ahead in the background, well after the start.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ironclaw_assistant::orchestration::ProductScriptOps;
use ironclaw_extension_host::capability_surface::ExtensionCapabilitySurfaceSource;
use ironclaw_product_contracts::surface::ProductSurface;
use ironclaw_script::{BloodScriptRunner, HttpScriptOps};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::{
    FnWorker, ModuleContributions, RuntimeModule, RuntimeModuleContext, SurfaceDecorationContext,
};
use crate::RebornBuildError;
use crate::plugin_host::RuntimePluginHost;
use crate::runtime::RebornRuntimeError;

/// When the SDK is built ahead: once the start's own work is over.
const WARM_AFTER: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct ScriptsModule {
    wired: AtomicBool,
    stop: CancellationToken,
    background: TaskTracker,
}

impl ScriptsModule {
    /// Build the SDK ahead of the first script. The runner does it at most
    /// once per SDK version; stopping drops the build and what it started.
    fn warm_later(&self, runner: Arc<BloodScriptRunner>) {
        // A test build of the runtime starts no compiler.
        if cfg!(any(test, feature = "test-support")) {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::debug!("scripts are not built ahead: no tokio runtime");
            return;
        };
        let stop = self.stop.clone();
        let warm = async move {
            tokio::time::sleep(WARM_AFTER).await;
            runner.warm().await;
        };
        self.background.spawn_on(
            async move {
                stop.run_until_cancelled(warm).await;
            },
            &handle,
        );
    }
}

impl Drop for ScriptsModule {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl RuntimeModule for ScriptsModule {
    fn id(&self) -> &'static str {
        "scripts"
    }

    fn contribute(
        &self,
        _ctx: &RuntimeModuleContext<'_>,
    ) -> Result<ModuleContributions, RebornRuntimeError> {
        let (stop, background) = (self.stop.clone(), self.background.clone());
        Ok(ModuleContributions {
            workers: vec![FnWorker::boxed("script_warmup", move || async move {
                stop.cancel();
                background.close();
                background.wait().await;
            })],
            ..ModuleContributions::default()
        })
    }

    /// Gives the orchestrator its script runner and operations; the surface
    /// passes through unchanged. A host without an orchestrator or without a
    /// data folder runs no scripts.
    fn decorate_product_surface(
        &self,
        ctx: &SurfaceDecorationContext<'_>,
        surface: Arc<dyn ProductSurface>,
    ) -> Result<Arc<dyn ProductSurface>, RebornBuildError> {
        let Some(runtime) = ctx.runtime else {
            return Ok(surface);
        };
        let (Some(engine), Some(boot)) =
            (runtime.orchestrator.as_ref(), runtime.webui_boot_config())
        else {
            return Ok(surface);
        };
        if self.wired.swap(true, Ordering::SeqCst) {
            return Ok(surface);
        }
        engine.add_script_ops(Arc::new(HttpScriptOps::for_host()));
        engine.add_script_ops(Arc::new(ProductScriptOps::new(
            engine,
            Arc::new(RuntimePluginHost::new(
                Arc::clone(&runtime.host_runtime),
                Arc::clone(&runtime.shared_extension_registry),
                ExtensionCapabilitySurfaceSource::new(Some(Arc::clone(
                    &runtime.extension_management,
                ))),
            )),
            Arc::clone(&runtime.nova_surface),
            Arc::clone(&runtime.notification_inbox),
            crate::product_surface::workspace_folders(runtime),
        )));
        // The runner last: from here on a script may run.
        let cache = boot.home().path().join("cache").join("scripts");
        let runner = Arc::new(BloodScriptRunner::for_host(cache));
        engine.set_script_runner(Arc::clone(&runner) as _);
        self.warm_later(runner);
        Ok(surface)
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::assert_module_conformance;
    use super::*;

    #[tokio::test]
    async fn scripts_module_meets_the_conformance_contract() {
        assert_module_conformance(|| Box::new(ScriptsModule::default())).await;
    }
}
