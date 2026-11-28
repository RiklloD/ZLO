//! The Computer Use plugin's download: the lane's `EngineDownloader` over
//! the policy-checked host egress, limited to the release's own hosts.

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
    async fn download(
        &self,
        url: &str,
        hosts: &'static [&'static str],
        max_bytes: u64,
    ) -> Result<Vec<u8>, String> {
        let download = ironclaw_network::https_download(&self.0, url, hosts, max_bytes, 300_000);
        download.await.map_err(|error| error.to_string())
    }
}
