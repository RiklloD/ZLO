//! Backend-to-backend thread move carrier (`HttpPeerLinkService::carry_thread`).

use ironclaw_product_contracts::peer::PeerLinkError;
use serde_json::Value;

use crate::peer_client::HttpPeerLinkService;

pub(crate) async fn carry_thread(
    _client: &HttpPeerLinkService,
    _thread_id: &str,
    _environment: &str,
) -> Result<Value, PeerLinkError> {
    Err(PeerLinkError::Unavailable)
}
