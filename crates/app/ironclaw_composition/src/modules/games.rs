//! The games vertical: the bridge to games under development
//! (`ironclaw_game`), given to the orchestrator, whose `zlo_game` tool and the
//! app's routes both reach it there.

use std::sync::{Arc, OnceLock};

use ironclaw_game::Games;
use ironclaw_product_contracts::games::GameBridge;
use ironclaw_product_contracts::surface::ProductSurface;

use super::{
    FnWorker, ModuleContributions, RuntimeModule, RuntimeModuleContext, SurfaceDecorationContext,
};
use crate::RebornBuildError;
use crate::runtime::RebornRuntimeError;

#[derive(Default)]
pub(super) struct GamesModule {
    games: Arc<OnceLock<Arc<Games>>>,
}

impl RuntimeModule for GamesModule {
    fn id(&self) -> &'static str {
        "games"
    }

    fn contribute(
        &self,
        _ctx: &RuntimeModuleContext<'_>,
    ) -> Result<ModuleContributions, RebornRuntimeError> {
        let games = Arc::clone(&self.games);
        Ok(ModuleContributions {
            // What a launch started ends with the backend.
            workers: vec![FnWorker::boxed("games", move || async move {
                if let Some(games) = games.get() {
                    games.stop_all().await;
                }
            })],
            ..ModuleContributions::default()
        })
    }

    /// Gives the orchestrator the games; the surface passes through
    /// unchanged. A host without an orchestrator or a data folder has none.
    fn decorate_product_surface(
        &self,
        ctx: &SurfaceDecorationContext<'_>,
        surface: Arc<dyn ProductSurface>,
    ) -> Result<Arc<dyn ProductSurface>, RebornBuildError> {
        if let Some(runtime) = ctx.runtime
            && let (Some(engine), Some(boot)) =
                (runtime.orchestrator.as_ref(), runtime.webui_boot_config())
        {
            // One bridge a runtime, however often its surface is built.
            let games = self
                .games
                .get_or_init(|| Arc::new(Games::new(boot.home().path())));
            engine.set_game_bridge(Arc::clone(games) as _);
        }
        Ok(surface)
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::assert_module_conformance;
    use super::*;

    #[tokio::test]
    async fn games_module_meets_the_conformance_contract() {
        assert_module_conformance(|| Box::new(GamesModule::default())).await;
    }
}
