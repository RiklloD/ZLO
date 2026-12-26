//! Projection read/subscription contracts.

use async_trait::async_trait;
use ironclaw_host_api::turn::{TurnActor, TurnScope};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::outbound::{
    ProductOutboundEnvelope, ProductOutboundPayload, ProductProjectionItem, ProjectionCursor,
};
use ironclaw_host_api::product_adapter_error::ProductAdapterError;
use ironclaw_host_api::product_adapter_error::RedactedString;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProjectionReadRequest {
    pub actor: TurnActor,
    pub scope: TurnScope,
    pub after_cursor: Option<ProjectionCursor>,
    pub limit: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProjectionSubscriptionRequest {
    pub actor: TurnActor,
    pub scope: TurnScope,
    pub after_cursor: Option<ProjectionCursor>,
}

pub struct ProjectionStreamSubscription {
    receiver: mpsc::Receiver<Result<ProductOutboundEnvelope, ProductAdapterError>>,
    /// Read while looking for a newer copy of a live text, and not one.
    held: Option<Result<ProductOutboundEnvelope, ProductAdapterError>>,
}

impl ProjectionStreamSubscription {
    pub fn new(
        receiver: mpsc::Receiver<Result<ProductOutboundEnvelope, ProductAdapterError>>,
    ) -> Self {
        Self {
            receiver,
            held: None,
        }
    }

    /// The next event. Of one live text that several waiting events tell, only
    /// the newest comes: a reader that keeps up gets every step, one that is
    /// behind is not made to go through the steps it missed.
    pub async fn next(&mut self) -> Option<Result<ProductOutboundEnvelope, ProductAdapterError>> {
        let mut next = match self.held.take() {
            Some(held) => held,
            None => self.receiver.recv().await?,
        };
        while let Ok(later) = self.receiver.try_recv() {
            if replaces_live_text(&later, &next) {
                next = later;
            } else {
                self.held = Some(later);
                break;
            }
        }
        Some(next)
    }
}

/// Whether `later` is `earlier`'s one live text again, further on. Live texts
/// are cumulative and keyed by id, so the later one says all of the earlier. A
/// text that turned into narration is another thing told of it, not a step.
fn replaces_live_text(
    later: &Result<ProductOutboundEnvelope, ProductAdapterError>,
    earlier: &Result<ProductOutboundEnvelope, ProductAdapterError>,
) -> bool {
    match (live_text_item(later), live_text_item(earlier)) {
        (
            Some(ProductProjectionItem::Text {
                id,
                run_id,
                narration,
                ..
            }),
            Some(ProductProjectionItem::Text {
                id: earlier_id,
                run_id: earlier_run_id,
                narration: earlier_narration,
                ..
            }),
        ) => id == earlier_id && run_id == earlier_run_id && narration == earlier_narration,
        (
            Some(ProductProjectionItem::Thinking { id, run_id, .. }),
            Some(ProductProjectionItem::Thinking {
                id: earlier_id,
                run_id: earlier_run_id,
                ..
            }),
        ) => id == earlier_id && run_id == earlier_run_id,
        _ => false,
    }
}

fn live_text_item(
    event: &Result<ProductOutboundEnvelope, ProductAdapterError>,
) -> Option<&ProductProjectionItem> {
    let ProductOutboundPayload::ProjectionUpdate { state } = &event.as_ref().ok()?.payload else {
        return None;
    };
    match state.items.as_slice() {
        [
            item @ (ProductProjectionItem::Text {
                finalized: false, ..
            }
            | ProductProjectionItem::Thinking { .. }),
        ] => Some(item),
        _ => None,
    }
}

#[async_trait]
pub trait ProjectionStream: Send + Sync {
    async fn drain(
        &self,
        request: ProjectionSubscriptionRequest,
    ) -> Result<Vec<ProductOutboundEnvelope>, ProductAdapterError>;

    fn supports_subscription(&self) -> bool {
        false
    }

    async fn subscribe(
        &self,
        _request: ProjectionSubscriptionRequest,
    ) -> Result<ProjectionStreamSubscription, ProductAdapterError> {
        Err(ProductAdapterError::Internal {
            detail: RedactedString::new(
                "projection subscription is not supported by this ProjectionStream implementation",
            ),
        })
    }
}
