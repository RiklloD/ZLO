//! The computer-use vertical on the product surface: the session, state,
//! readiness and plugin views, the control and plugin-install commands
//! (`ironclaw_assistant::computer_use`), and the same engine offered to CLI
//! runs on the bridge, and the catalog a schedule's declared screen reads
//! are checked against. The engine itself and its Stop observer are built in
//! boot stage 1 (`runtime/stage_substrate.rs`), where observer order is fixed.

use std::sync::Arc;

use ironclaw_computer_use::{HostComputerUsePlugin, HostComputerUseReadiness};
use ironclaw_network::{PolicyNetworkHttpEgress, ReqwestNetworkTransport};
use ironclaw_product_contracts::surface::ProductSurface;

use super::{RuntimeModule, SurfaceDecorationContext};
use crate::RebornBuildError;

pub(super) struct ComputerUseModule;

impl RuntimeModule for ComputerUseModule {
    fn id(&self) -> &'static str {
        "computer_use"
    }

    fn decorate_product_surface(
        &self,
        ctx: &SurfaceDecorationContext<'_>,
        surface: Arc<dyn ProductSurface>,
    ) -> Result<Arc<dyn ProductSurface>, RebornBuildError> {
        let Some(runtime) = ctx.runtime else {
            return Ok(surface);
        };
        // A schedule's declared screen reads are checked against this
        // host's attached engine (Automations page and `t3_schedule`).
        if let Some(engine) = runtime.orchestrator.as_ref() {
            engine.set_declared_read_check(Arc::new(
                ironclaw_assistant::computer_use::unattended::ComputerUseReadCheck::new(
                    Arc::clone(&runtime.computer_use),
                ),
            ));
        }
        // A CLI thread drives the same engine and session as the API-model
        // agent, under the same per-tool settings.
        if let Some(bridge) = runtime.cli_bridge.as_ref() {
            ironclaw_assistant::computer_use::cli_bridge::register_computer_use_bridge_tools(
                bridge,
                Arc::clone(&runtime.computer_use),
                runtime
                    .orchestrator
                    .as_ref()
                    .map(|engine| engine.unattended_runs()),
                Arc::clone(&runtime.approval_settings),
            );
        }
        // This host's computer-use readiness (engine, macOS permissions of this
        // process) and the Computer Use plugins' one-click install into
        // ZLO_HOME, attached to the running host at once.
        let readiness = HostComputerUseReadiness::for_host(Arc::clone(&runtime.computer_use));
        let home = runtime.webui_boot_config().map(|b| b.home().path().into());
        let downloader = Arc::new(EgressEngineDownloader::for_host());
        let plugin = Arc::new(HostComputerUsePlugin::for_host(
            home,
            Arc::clone(&runtime.computer_use),
            downloader,
        ));
        // An engine this desktop refuses (Cua Driver on GNOME 50+ Fedora) is
        // swapped for one that works, at startup rather than on the next
        // visit to the Plugins page.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let plugin = Arc::clone(&plugin);
            handle.spawn(async move { plugin.replace_refused_engine().await });
        }
        Ok(ironclaw_assistant::computer_use::wrap_surface(
            surface,
            Some(Arc::clone(&runtime.computer_use)),
            Arc::new(readiness),
            plugin,
        ))
    }
}

/// The plugin's download: the lane's `EngineDownloader` over the
/// policy-checked host egress, limited to the release's own hosts.
struct EgressEngineDownloader(PolicyNetworkHttpEgress<ReqwestNetworkTransport>);

impl EgressEngineDownloader {
    /// A package can be tens of megabytes: the transport is made for
    /// downloads (the default one stops at 10 MiB and 30 s).
    fn for_host() -> Self {
        Self(PolicyNetworkHttpEgress::new(
            ReqwestNetworkTransport::for_downloads(
                std::time::Duration::from_secs(600),
                ironclaw_computer_use::MAX_ENGINE_DOWNLOAD_BYTES,
            ),
        ))
    }
}

#[async_trait::async_trait]
impl ironclaw_computer_use::EngineDownloader for EgressEngineDownloader {
    async fn download(
        &self,
        url: &str,
        hosts: &[String],
        max_bytes: u64,
    ) -> Result<Vec<u8>, String> {
        let hosts: Vec<&str> = hosts.iter().map(String::as_str).collect();
        let download = ironclaw_network::https_download(&self.0, url, &hosts, max_bytes, 600_000);
        download.await.map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{
        STUB_SURFACE_LABEL, TestModuleHarness, assert_module_conformance,
    };
    use super::*;

    #[tokio::test]
    async fn computer_use_module_meets_the_conformance_contract() {
        assert_module_conformance(|| Box::new(ComputerUseModule)).await;
    }

    #[tokio::test]
    async fn without_a_runtime_the_surface_passes_through() {
        let harness = TestModuleHarness::new();
        assert_eq!(
            harness.decorated_trail(&ComputerUseModule).await,
            vec![STUB_SURFACE_LABEL]
        );
    }
}
