//! Peer-authenticated config-sync routes (`/api/peer/v1/config-sync/*`).

use std::sync::Arc;

use axum::Router;
use ironclaw_host_api::ingress::IngressRouteDescriptor;

use crate::peer_routes::PeerRouteConfig;

pub(crate) fn routes() -> (Router<Arc<PeerRouteConfig>>, Vec<IngressRouteDescriptor>) {
    (Router::new(), Vec::new())
}
