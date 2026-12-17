//! Backend-to-backend automatic config sync over `Full` peer links.

use crate::peer_client::HttpPeerLinkService;

/// Periodic tick driven by [`crate::peer_background`].
pub(crate) async fn tick(_client: &HttpPeerLinkService) {}
