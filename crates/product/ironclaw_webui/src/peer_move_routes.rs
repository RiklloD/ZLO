//! Peer-authenticated thread-arrival route (`/api/peer/v1/thread-arrivals`)
//! and one-shot WebUI/mobile move route (`POST /api/webchat/v2/threads/{thread_id}/move`).

use std::sync::Arc;

use axum::Router;
use ironclaw_host_api::ingress::IngressRouteDescriptor;

use crate::peer_routes::PeerRouteConfig;

pub(crate) fn routes() -> (Router<Arc<PeerRouteConfig>>, Vec<IngressRouteDescriptor>) {
    (Router::new(), Vec::new())
}
