//! Background maintenance for [`HttpPeerLinkService`]: renewing idle peer
//! links near expiry and driving backend-to-backend config sync.

use std::sync::Arc;
use std::time::Duration;

use crate::peer_client::HttpPeerLinkService;
use crate::peer_sync::PeerSyncState;

/// How often idle peer links near expiry are pinged to renew them.
const PEER_LINK_RENEW_EVERY: Duration = Duration::from_secs(60 * 60);
/// How often config sync looks for local changes and due peers.
const PEER_SYNC_TICK_EVERY: Duration = Duration::from_secs(10);
/// Config sync waits this long after start so startup finishes first.
const PEER_SYNC_WARMUP: Duration = Duration::from_secs(15);

impl HttpPeerLinkService {
    /// Run background peer-link maintenance (expiry renewals and automatic
    /// backend-to-backend config sync) until cancelled.
    pub async fn run_background(self: Arc<Self>) {
        // Renewal runs on its own task so a slow sync pass never delays it
        // (and a slow renewal never delays sync).
        let renewer = Arc::clone(&self);
        let renewals = tokio::spawn(async move {
            let mut renew = tokio::time::interval(PEER_LINK_RENEW_EVERY);
            renew.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                renew.tick().await;
                let renewed = renewer.renew_expiring().await;
                if renewed > 0 {
                    tracing::debug!(renewed, "renewed idle peer links near expiry");
                }
            }
        });
        // Ends the renewal task when this future is dropped (cancelled).
        let _abort_renewals = AbortOnDrop(renewals);

        let mut sync_tick = tokio::time::interval_at(
            tokio::time::Instant::now() + PEER_SYNC_WARMUP,
            PEER_SYNC_TICK_EVERY,
        );
        sync_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut state = PeerSyncState::default();
        loop {
            sync_tick.tick().await;
            crate::peer_sync::tick(&self, &mut state).await;
        }
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}
