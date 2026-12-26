//! The generic product-view conduit's descriptor types and provider port
//! (PROPOSAL §6.1.3).
//!
//! Product features register a read-only view instead of growing
//! `ProductSurface` with a feature-specific query method. The *inventory* of
//! concrete views is product's frozen surface and stays there; the descriptor,
//! the page envelope, and the port a view provider implements are boundary
//! vocabulary, because providers legitimately sit outside product — the
//! admin-configuration view is implemented by `ironclaw_extension_manager`
//! (WS2.4).
//!
//! Never here: any concrete view id, or any provider implementation. The typed
//! `ProductView` declaration wrapper lives beside the other two operation
//! shapes in [`crate::descriptors`] — WS1.4 left it in product because it
//! carried product-defined request/response DTOs, and the WS5 port inversion
//! removed that reason (PROPOSAL §6.1.3 names it as a descriptor *type*).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::surface::{ProductSurfaceCaller, ProductSurfaceError};

/// Stable metadata for one read-only product view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RebornViewDescriptor {
    pub id: &'static str,
    pub paginated: bool,
}

/// One registered, read-only product view invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebornViewQuery {
    pub view_id: String,
    pub params: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// One page returned by the generic product view conduit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebornViewPage {
    pub payload: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// One composition-supplied implementation behind the generic view conduit.
///
/// Product features register descriptors and providers instead of growing
/// `ProductSurface` with feature-specific read methods.
#[async_trait]
pub trait RebornViewProvider: Send + Sync {
    fn descriptor(&self) -> RebornViewDescriptor;

    async fn query(
        &self,
        caller: ProductSurfaceCaller,
        params: serde_json::Value,
        cursor: Option<String>,
    ) -> Result<RebornViewPage, ProductSurfaceError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    static_assertions::assert_obj_safe!(RebornViewProvider);

    #[test]
    fn an_unpaginated_page_omits_next_cursor_on_the_wire() {
        // `next_cursor: None` must not serialize: the browser treats a present
        // cursor as "there is more", so emitting `null` would make every
        // unpaginated view look paginated.
        let page = RebornViewPage {
            payload: serde_json::json!({"rows": []}),
            next_cursor: None,
        };
        assert_eq!(
            serde_json::to_value(&page).expect("serialize"),
            serde_json::json!({"payload": {"rows": []}})
        );
    }

    #[test]
    fn a_view_query_round_trips_its_params_and_optional_cursor() {
        let query = RebornViewQuery {
            view_id: "test_view".to_string(),
            params: serde_json::json!({"limit": 10}),
            cursor: Some("c1".to_string()),
        };
        let encoded = serde_json::to_value(&query).expect("serialize");
        let decoded: RebornViewQuery = serde_json::from_value(encoded).expect("round trip");
        assert_eq!(decoded, query);
    }
}
