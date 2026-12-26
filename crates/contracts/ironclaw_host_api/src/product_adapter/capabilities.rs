//! Typed adapter capabilities.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// Capabilities a product adapter may declare. The workflow uses these to
/// pick safe presentation/delivery defaults — for example, ambient progress
/// pushes are only attempted when the adapter advertises [`ProductCapabilityFlag::ExternalProgressPush`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductCapabilityFlag {
    /// Inbound user messages are supported.
    InboundMessages,
    /// Inbound bot commands are supported.
    InboundCommands,
    /// Inbound message attachments are supported.
    InboundAttachments,
    /// Adapter can push final replies to the external surface.
    ExternalFinalReplyPush,
    /// Adapter can push progress (typing indicators, etc.) to the external
    /// surface.
    ExternalProgressPush,
    /// Adapter can deliver approval/auth gate prompts (deferred until #3094).
    ExternalGatePush,
    /// Adapter consumes projection subscriptions (Web/CLI/API).
    ProjectionSubscription,
    /// Adapter can wait synchronously on a projection (synchronous APIs).
    SynchronousWait,
    /// Adapter reports per-push delivery status to the egress sink.
    DeliveryStatusReporting,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProductAdapterCapabilities {
    flags: BTreeSet<ProductCapabilityFlag>,
}

impl ProductAdapterCapabilities {
    pub fn new(flags: impl IntoIterator<Item = ProductCapabilityFlag>) -> Self {
        Self {
            flags: flags.into_iter().collect(),
        }
    }

    pub fn contains(&self, flag: ProductCapabilityFlag) -> bool {
        self.flags.contains(&flag)
    }
}
