//! Host/operator control-plane services for Reborn.

#![deny(clippy::let_underscore_must_use)]
pub mod config_reload;
pub mod embeddings;
pub mod ironhub_link_serve;
pub mod llm_admin;
pub mod metrics;
pub mod operator_logs;
pub mod operator_service_lifecycle;

pub use config_reload::RebornConfigReloader;
pub use llm_admin::{
    FilesystemModelSelectionPolicyStore, FilesystemUserModelPreferenceStore, LiveLlmDefault,
    LiveLlmDefaultGuard, LlmKeyStore, LlmKeyStoreError, LlmReloadTrigger,
    ProviderActiveModelReader, ProviderRepo, ProviderRepoError, RebornLlmConfigService,
    RebornLlmReloadAdapter, RebornProviderAdmin, RebornProviderAdminError, RebornProviderFactory,
    RebornProviderRoutes, ResolvedRebornLlm, apply_stored_api_key, nearai_login_callback_mount,
    resolve_reborn_runtime_llm,
};
pub use metrics::{
    MetricsApprovalRequestStore, MetricsDurableEventLog, MetricsEmbeddingProvider,
    MetricsLlmProvider, OperatorMetrics, TurnRunMetrics, TurnRunOutcome, operator_metrics,
};
pub use operator_logs::{OperatorLogLayer, capture_tracing_log, operator_log_buffer};
pub use operator_service_lifecycle::OperatorServiceLifecycle;
