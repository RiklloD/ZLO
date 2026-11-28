//! The Computer Use plugin's download: the lane's `EngineDownloader` over
//! the policy-checked host egress, limited to the pinned release's hosts.

use ironclaw_network::{PolicyNetworkHttpEgress, ReqwestNetworkTransport};

pub(crate) struct EgressEngineDownloader(PolicyNetworkHttpEgress<ReqwestNetworkTransport>);

impl EgressEngineDownloader {
    pub(crate) fn for_host() -> Self {
        Self(PolicyNetworkHttpEgress::new(
            ReqwestNetworkTransport::default(),
        ))
    }
}

#[async_trait::async_trait]
impl ironclaw_computer_use::EngineDownloader for EgressEngineDownloader {
    async fn download(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
        let hosts = ironclaw_computer_use::ENGINE_RELEASE.hosts;
        ironclaw_network::https_download(&self.0, url, hosts, max_bytes, 300_000, 4)
            .await
            .map_err(|error| {
                tracing::debug!(%error, "computer-use engine download failed");
                format!("Could not download the engine ({error}). Try again.")
            })
    }
}
