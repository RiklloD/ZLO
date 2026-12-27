//! Host/kernel-facing product surface contract.

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, mpsc};

use ironclaw_extension_contracts::channel_adapter::NormalizedInboundMessage;
use ironclaw_host_api::{
    ids::{ActivityId, AgentId, CapabilityId, ProjectId, TenantId, ThreadId, UserId},
    product_adapter_error::{ProductAdapterError, RedactedString},
    turn::{TurnActor, TurnScope},
};

use crate::inbound::{
    ChannelInboundClassification, ProductInboundAck, ProductInboundEnvelope, TrustedInboundContext,
};

/// One verified, normalized channel message admitted through a product surface.
///
/// The channel ingress router verifies the transport request and runs the
/// adapter's pure normalization first. Product workflow owns conversion into
/// the durable inbound envelope and commit path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelInboundSurfaceRequest {
    /// One paired trust-and-binding context minted at the host boundary.
    /// Invalid cross-products cannot be represented here.
    pub context: TrustedInboundContext,
    pub message: NormalizedInboundMessage,
    pub classification: Option<ChannelInboundClassification>,
    /// Caller-requested model hint for session/API transports. `None` for
    /// channels that don't select a model.
    pub requested_model: Option<String>,
}

/// Durable channel admission evidence returned by product workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelInboundSurfaceAdmission {
    pub envelope: ProductInboundEnvelope,
    pub ack: ProductInboundAck,
}

/// Admission rejection after product workflow had enough trusted input to build
/// the canonical envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelInboundSurfaceRejectedAdmission {
    pub envelope: ProductInboundEnvelope,
    pub error: ProductAdapterError,
}

/// Channel admission outcome returned by the host/product channel ingress door.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelInboundSurfaceOutcome {
    Admitted(Box<ChannelInboundSurfaceAdmission>),
    Invalid(ProductAdapterError),
    Rejected(Box<ChannelInboundSurfaceRejectedAdmission>),
}

impl ChannelInboundSurfaceOutcome {
    pub fn unavailable() -> Self {
        Self::Invalid(ProductAdapterError::Internal {
            detail: RedactedString::new("channel product surface admission is not available"),
        })
    }
}

/// Typed admission door for extension/channel ingress.
#[async_trait]
pub trait ChannelInboundProductSurface: Send + Sync {
    /// Admit one complete, normalized channel message. Attachment bytes live
    /// only in `request.message` and are consumed by the product workflow at
    /// acceptance; they never enter the serialized durable envelope.
    async fn admit_channel_inbound(
        &self,
        request: ChannelInboundSurfaceRequest,
    ) -> ChannelInboundSurfaceOutcome;
}

/// Authenticated product-surface caller stamped by a trusted terminal boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductSurfaceCaller {
    pub tenant_id: TenantId,
    pub user_id: UserId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<AgentId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub operator_config: bool,
}

impl ProductSurfaceCaller {
    pub fn new(
        tenant_id: TenantId,
        user_id: UserId,
        agent_id: Option<AgentId>,
        project_id: Option<ProjectId>,
    ) -> Self {
        Self {
            tenant_id,
            user_id,
            agent_id,
            project_id,
            operator_config: false,
        }
    }

    pub fn with_operator_config(mut self, operator_config: bool) -> Self {
        self.operator_config = operator_config;
        self
    }

    pub fn actor(&self) -> TurnActor {
        TurnActor::new(self.user_id.clone())
    }

    pub fn turn_scope(&self, thread_id: ThreadId) -> TurnScope {
        TurnScope::new_with_owner(
            self.tenant_id.clone(),
            self.agent_id.clone(),
            self.project_id.clone(),
            thread_id,
            Some(self.user_id.clone()),
        )
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Generic product mutation request. The operation id names a host-stable
/// product capability; authority comes from the trusted caller, not from the
/// payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProductSurfaceInvokeRequest {
    pub operation_id: CapabilityId,
    pub input: serde_json::Value,
    pub activity_id: ActivityId,
}

/// Generic product mutation response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProductSurfaceInvokeResponse {
    pub output: serde_json::Value,
}

/// Generic read-only product view request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProductSurfaceQueryRequest {
    pub view_id: String,
    #[serde(default)]
    pub input: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u16>,
}

/// Generic read-only product view page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProductSurfaceQueryPage {
    pub items: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Generic product event stream request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProductSurfaceStreamRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_cursor: Option<String>,
}

/// Generic product event stream response.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct ProductSurfaceStreamResponse {
    pub events: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Optional continuation of this same logical stream.
    ///
    /// This handle is process-local transport state and is intentionally
    /// omitted from the serialized response shape.
    #[serde(skip)]
    pub subscription: Option<ProductSurfaceEventSubscription>,
}

enum SubscriptionReceiver {
    Encoded(mpsc::Receiver<Result<ProductSurfaceStreamResponse, ProductSurfaceError>>),
    Outbound(
        mpsc::Receiver<Result<Vec<crate::outbound::ProductOutboundEnvelope>, ProductSurfaceError>>,
    ),
}

/// One continuous, caller-scoped product event subscription.
///
/// HTTP transports keep this receiver alive for the lifetime of the client
/// connection. This avoids the event-loss window created by repeatedly
/// tearing down and recreating one-event subscriptions.
pub struct ProductSurfaceEventSubscription {
    receiver: Arc<AsyncMutex<SubscriptionReceiver>>,
}

impl ProductSurfaceEventSubscription {
    pub fn new(
        receiver: mpsc::Receiver<Result<ProductSurfaceStreamResponse, ProductSurfaceError>>,
    ) -> Self {
        Self {
            receiver: Arc::new(AsyncMutex::new(SubscriptionReceiver::Encoded(receiver))),
        }
    }

    /// Construct a typed in-process subscription carrying [`ProductOutboundEnvelope`]
    /// batches directly, avoiding an intermediate `serde_json::Value` round-trip
    /// when consumed via [`Self::next_outbound`].
    pub fn from_outbound(
        receiver: mpsc::Receiver<
            Result<Vec<crate::outbound::ProductOutboundEnvelope>, ProductSurfaceError>,
        >,
    ) -> Self {
        Self {
            receiver: Arc::new(AsyncMutex::new(SubscriptionReceiver::Outbound(receiver))),
        }
    }

    pub async fn next(&self) -> Option<Result<ProductSurfaceStreamResponse, ProductSurfaceError>> {
        let mut guard = self.receiver.lock().await;
        match &mut *guard {
            SubscriptionReceiver::Encoded(rx) => rx.recv().await,
            SubscriptionReceiver::Outbound(rx) => rx.recv().await.map(|item| {
                let events = item?
                    .into_iter()
                    .map(serde_json::to_value)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(ProductSurfaceError::internal_from)?;
                Ok(ProductSurfaceStreamResponse {
                    events,
                    next_cursor: None,
                    subscription: None,
                })
            }),
        }
    }

    /// Receive the next batch of typed [`ProductOutboundEnvelope`]s without
    /// allocating an intermediate `serde_json::Value` tree when backed by
    /// [`Self::from_outbound`].
    pub async fn next_outbound(
        &self,
    ) -> Option<Result<Vec<crate::outbound::ProductOutboundEnvelope>, ProductSurfaceError>> {
        let mut guard = self.receiver.lock().await;
        match &mut *guard {
            SubscriptionReceiver::Outbound(rx) => rx.recv().await,
            SubscriptionReceiver::Encoded(rx) => rx.recv().await.map(|item| {
                item?
                    .events
                    .into_iter()
                    .map(serde_json::from_value)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(ProductSurfaceError::internal_from)
            }),
        }
    }
}

impl std::fmt::Debug for ProductSurfaceEventSubscription {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProductSurfaceEventSubscription")
            .finish_non_exhaustive()
    }
}

impl PartialEq for ProductSurfaceEventSubscription {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.receiver, &other.receiver)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductSurfaceErrorCode {
    InvalidRequest,
    Unauthenticated,
    Forbidden,
    NotFound,
    Conflict,
    RateLimited,
    Unavailable,
    Internal,
}

/// Stable product-surface error family for terminal rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductSurfaceErrorKind {
    Validation,
    Duplicate,
    Busy,
    ParticipantDenied,
    BlockedApproval,
    BlockedAuthentication,
    BlockedResource,
    ReplayUnavailable,
    TimelineUnavailable,
    ServiceUnavailable,
    NotFound,
    Conflict,
    /// A requested change was refused by the running server and not kept.
    NotApplied,
    /// A refused change could not be rolled back: the saved configuration
    /// differs from what is running until the next restart or reload.
    NotAppliedConfigDiverged,
    Internal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductSurfaceValidationCode {
    MissingField,
    Blank,
    TooLong,
    InvalidId,
    InvalidControlCharacter,
    InvalidValue,
    AuthSelectionRequired,
    UnknownKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("product surface error: {code:?}")]
pub struct ProductSurfaceError {
    pub code: ProductSurfaceErrorCode,
    pub kind: ProductSurfaceErrorKind,
    pub status_code: u16,
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_code: Option<ProductSurfaceValidationCode>,
}

impl ProductSurfaceError {
    pub fn from_status(code: ProductSurfaceErrorCode, status_code: u16, retryable: bool) -> Self {
        Self::from_status_kind(code, default_kind_for_code(code), status_code, retryable)
    }

    pub fn from_status_kind(
        code: ProductSurfaceErrorCode,
        kind: ProductSurfaceErrorKind,
        status_code: u16,
        retryable: bool,
    ) -> Self {
        Self {
            code,
            kind,
            status_code,
            retryable,
            field: None,
            validation_code: None,
        }
    }

    pub fn validation(
        field: impl Into<String>,
        validation_code: ProductSurfaceValidationCode,
    ) -> Self {
        Self {
            code: ProductSurfaceErrorCode::InvalidRequest,
            kind: ProductSurfaceErrorKind::Validation,
            status_code: 400,
            retryable: false,
            field: Some(field.into()),
            validation_code: Some(validation_code),
        }
    }

    pub fn unavailable(retryable: bool) -> Self {
        Self::from_status_kind(
            ProductSurfaceErrorCode::Unavailable,
            ProductSurfaceErrorKind::ServiceUnavailable,
            503,
            retryable,
        )
    }

    pub fn service_unavailable(retryable: bool) -> Self {
        Self::unavailable(retryable)
    }

    pub fn not_found() -> Self {
        Self::from_status(ProductSurfaceErrorCode::NotFound, 404, false)
    }

    pub fn internal() -> Self {
        Self::from_status(ProductSurfaceErrorCode::Internal, 500, false)
    }

    pub fn internal_invariant() -> Self {
        Self::internal()
    }

    pub fn internal_from(source: impl std::fmt::Display) -> Self {
        tracing::error!(error = %source, "internal product surface error");
        Self::internal()
    }
}

fn default_kind_for_code(code: ProductSurfaceErrorCode) -> ProductSurfaceErrorKind {
    match code {
        ProductSurfaceErrorCode::InvalidRequest => ProductSurfaceErrorKind::Validation,
        ProductSurfaceErrorCode::Unauthenticated | ProductSurfaceErrorCode::Forbidden => {
            ProductSurfaceErrorKind::ParticipantDenied
        }
        ProductSurfaceErrorCode::NotFound => ProductSurfaceErrorKind::NotFound,
        ProductSurfaceErrorCode::Conflict => ProductSurfaceErrorKind::Conflict,
        ProductSurfaceErrorCode::RateLimited => ProductSurfaceErrorKind::Busy,
        ProductSurfaceErrorCode::Unavailable => ProductSurfaceErrorKind::ServiceUnavailable,
        ProductSurfaceErrorCode::Internal => ProductSurfaceErrorKind::Internal,
    }
}

/// Stable product surface exposed by host composition.
#[async_trait]
pub trait ProductSurface: Send + Sync {
    async fn invoke(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError>;

    async fn query(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError>;

    async fn stream_events(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError>;
}

/// A test double of [`ProductSurface`]: implement it with only the methods the
/// test needs, and every other call answers "not found".
#[cfg(any(test, feature = "test-support"))]
#[async_trait]
pub trait ProductSurfaceDouble: Send + Sync {
    async fn invoke(
        &self,
        _caller: ProductSurfaceCaller,
        _request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }

    async fn query(
        &self,
        _caller: ProductSurfaceCaller,
        _request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }

    async fn stream_events(
        &self,
        _caller: ProductSurfaceCaller,
        _request: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        Err(ProductSurfaceError::not_found())
    }
}

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl<T: ProductSurfaceDouble> ProductSurface for T {
    async fn invoke(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        ProductSurfaceDouble::invoke(self, caller, request).await
    }

    async fn query(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        ProductSurfaceDouble::query(self, caller, request).await
    }

    async fn stream_events(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        ProductSurfaceDouble::stream_events(self, caller, request).await
    }
}

/// Product surface bound to one authenticated caller at a trusted edge.
///
/// Route/channel consumers pass this handle inward so operation request DTOs do
/// not carry authority-bearing caller data.
#[derive(Clone)]
pub struct BoundProductSurface {
    surface: Arc<dyn ProductSurface>,
    caller: ProductSurfaceCaller,
}

impl BoundProductSurface {
    pub fn new(surface: Arc<dyn ProductSurface>, caller: ProductSurfaceCaller) -> Self {
        Self { surface, caller }
    }

    pub fn caller(&self) -> &ProductSurfaceCaller {
        &self.caller
    }

    pub async fn invoke(
        &self,
        request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        self.surface.invoke(self.caller.clone(), request).await
    }

    pub async fn query(
        &self,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        self.surface.query(self.caller.clone(), request).await
    }

    pub async fn stream_events(
        &self,
        request: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        self.surface
            .stream_events(self.caller.clone(), request)
            .await
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use ironclaw_host_api::ids::{AgentId, ProjectId, TenantId, UserId};

    #[test]
    fn product_stream_continuation_is_single_consumer() {
        static_assertions::assert_not_impl_any!(ProductSurfaceEventSubscription: Clone);
        static_assertions::assert_not_impl_any!(ProductSurfaceStreamResponse: Clone);
    }

    fn caller() -> ProductSurfaceCaller {
        ProductSurfaceCaller::new(
            TenantId::new("tenant-alpha").expect("tenant"),
            UserId::new("user-alpha").expect("user"),
            Some(AgentId::new("agent-alpha").expect("agent")),
            Some(ProjectId::new("project-alpha").expect("project")),
        )
    }

    /// Answers every call with what it was asked, and by whom.
    struct Echo;

    #[async_trait]
    impl ProductSurface for Echo {
        async fn invoke(
            &self,
            caller: ProductSurfaceCaller,
            request: ProductSurfaceInvokeRequest,
        ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
            let output = json!({ "user": caller.user_id, "input": request.input });
            Ok(ProductSurfaceInvokeResponse { output })
        }

        async fn query(
            &self,
            _caller: ProductSurfaceCaller,
            _request: ProductSurfaceQueryRequest,
        ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
            Err(ProductSurfaceError::unavailable(false))
        }

        async fn stream_events(
            &self,
            _caller: ProductSurfaceCaller,
            _request: ProductSurfaceStreamRequest,
        ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
            Err(ProductSurfaceError::unavailable(false))
        }
    }

    #[tokio::test]
    async fn a_bound_surface_invokes_as_its_caller() {
        let bound = BoundProductSurface::new(Arc::new(Echo), caller());
        let request = ProductSurfaceInvokeRequest {
            operation_id: CapabilityId::new("demo.invoke").expect("operation"),
            input: json!({ "value": 1 }),
            activity_id: ActivityId::new(),
        };

        let response = bound.invoke(request).await.expect("invoke");

        let expected = json!({ "user": "user-alpha", "input": { "value": 1 } });
        assert_eq!(response.output, expected);
    }
}
