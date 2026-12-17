//! Background maintenance for [`HttpPeerLinkService`]: renewing idle peer
//! links near expiry and driving backend-to-backend config sync.

use std::sync::Arc;
use std::time::Duration;

use crate::peer_client::HttpPeerLinkService;

const PEER_LINK_RENEW_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

impl HttpPeerLinkService {
    /// Run background peer-link maintenance (expiry renewals and automatic
    /// backend-to-backend config sync) until cancelled.
    pub async fn run_background(self: Arc<Self>) {
        let mut renew = tokio::time::interval(PEER_LINK_RENEW_EVERY);
        renew.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut sync_tick = tokio::time::interval(Duration::from_secs(10));
        sync_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = renew.tick() => {
                    let renewed = self.renew_expiring().await;
                    if renewed > 0 {
                        tracing::debug!(renewed, "renewed idle peer links near expiry");
                    }
                }
                _ = sync_tick.tick() => {
                    crate::peer_sync::tick(&self).await;
                }
            }
        }
    }
}
