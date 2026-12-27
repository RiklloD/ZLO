#![deny(clippy::let_underscore_must_use)]
use crate::support;

use std::{sync::Arc, time::Duration};

use crate::postgres_support::postgres_pool_or_skip;
use crate::support::shared::{
    EnvVarGuard, RecordingSchedulerWakeNotifier, production_runtime_policy,
};
use ironclaw_composition::{
    PostgresProductionSubstrateConfig, RebornCompositionError, RebornProductionRuntimePolicy,
    build_postgres_production_host_runtime_services,
};
use ironclaw_event_store::RebornEventStoreConfig;
use ironclaw_host_api::process::{
    CommandExecutionOutput, CommandExecutionRequest, RuntimeProcessError, SandboxCommandTransport,
};
use ironclaw_host_runtime::{CapabilitySurfaceVersion, ProductionWiringConfig};
use secrecy::SecretString;
use support::production_readiness::{
    assert_required_backend_readiness_diagnostics, required_backend_parity_config,
};
use tokio::sync::Mutex;

static SECRETS_MASTER_KEY_ENV_LOCK: Mutex<()> = Mutex::const_new(());

#[tokio::test]
async fn postgres_substrate_builder_wires_production_components_without_local_only_seams() {
    let Some((_container, pool, database_url)) = postgres_pool_or_skip().await else {
        return;
    };

    let services = build_postgres_test_services(pool, database_url).await;

    let production_config = ProductionWiringConfig::new([])
        .require_runtime_http_egress()
        .require_credential_broker();
    services
        .validate_production_wiring(&production_config)
        .expect("postgres substrate production wiring should not use fake seams");
}

#[tokio::test]
async fn postgres_substrate_readiness_diagnostics_cover_required_backend_gaps() {
    let Some((_container, pool, database_url)) = postgres_pool_or_skip().await else {
        return;
    };
    let services = build_postgres_test_services(pool, database_url).await;

    let report = services
        .validate_production_wiring(&required_backend_parity_config())
        .expect_err("required runtime gaps should block production readiness");

    assert_required_backend_readiness_diagnostics(&report);
}

#[tokio::test]
async fn postgres_substrate_builder_rejects_invalid_secret_master_key() {
    let Some((_container, pool, database_url)) = postgres_pool_or_skip().await else {
        return;
    };

    let result =
        build_postgres_production_host_runtime_services(PostgresProductionSubstrateConfig {
            pool,
            event_store: RebornEventStoreConfig::Postgres {
                url: SecretString::from(database_url),
                tls_options: Default::default(),
            },
            process_local_resource_governor_singleton: true,
            secret_master_key: Some(SecretString::from("too-short")),
            trust_policy: Arc::new(ironclaw_trust::HostTrustPolicy::fail_closed()),
            runtime_policy: RebornProductionRuntimePolicy::with_user_sandbox_process_port(
                production_runtime_policy(),
                sandbox_process_port(),
            )
            .unwrap(),
            turn_run_wake_notifier: Arc::new(RecordingSchedulerWakeNotifier),
            surface_version: CapabilitySurfaceVersion::new("test-surface").unwrap(),
        })
        .await;

    assert!(matches!(
        result,
        Err(RebornCompositionError::Secret(
            ironclaw_secrets::SecretError::InvalidMasterKey
        ))
    ));
}

#[tokio::test]
async fn postgres_substrate_builder_rejects_weak_env_secret_master_key() {
    let _guard = SECRETS_MASTER_KEY_ENV_LOCK.lock().await;
    let _env = EnvVarGuard::set(
        ironclaw_secrets::keychain::SECRETS_MASTER_KEY_ENV,
        "correct horse battery staple pad!!",
    );
    let Some((_container, pool, database_url)) = postgres_pool_or_skip().await else {
        return;
    };

    let result =
        build_postgres_production_host_runtime_services(PostgresProductionSubstrateConfig {
            pool,
            event_store: RebornEventStoreConfig::Postgres {
                url: SecretString::from(database_url),
                tls_options: Default::default(),
            },
            process_local_resource_governor_singleton: true,
            secret_master_key: None,
            trust_policy: Arc::new(ironclaw_trust::HostTrustPolicy::fail_closed()),
            runtime_policy: RebornProductionRuntimePolicy::with_user_sandbox_process_port(
                production_runtime_policy(),
                sandbox_process_port(),
            )
            .unwrap(),
            turn_run_wake_notifier: Arc::new(RecordingSchedulerWakeNotifier),
            surface_version: CapabilitySurfaceVersion::new("test-surface").unwrap(),
        })
        .await;

    assert!(matches!(
        result,
        Err(RebornCompositionError::Secret(
            ironclaw_secrets::SecretError::InvalidMasterKey
        ))
    ));
}

#[tokio::test]
async fn postgres_substrate_builder_rejects_without_singleton_resource_governor_authority() {
    let Some((_container, pool, database_url)) = postgres_pool_or_skip().await else {
        return;
    };

    let result =
        build_postgres_production_host_runtime_services(PostgresProductionSubstrateConfig {
            pool,
            event_store: RebornEventStoreConfig::Postgres {
                url: SecretString::from(database_url),
                tls_options: Default::default(),
            },
            process_local_resource_governor_singleton: false,
            secret_master_key: Some(SecretString::from("01234567890123456789012345678901")),
            trust_policy: Arc::new(ironclaw_trust::HostTrustPolicy::fail_closed()),
            runtime_policy: RebornProductionRuntimePolicy::with_user_sandbox_process_port(
                production_runtime_policy(),
                sandbox_process_port(),
            )
            .unwrap(),
            turn_run_wake_notifier: Arc::new(RecordingSchedulerWakeNotifier),
            surface_version: CapabilitySurfaceVersion::new("test-surface").unwrap(),
        })
        .await;

    assert!(matches!(
        result,
        Err(RebornCompositionError::InvalidConfig { reason }) if reason.contains("singleton or elected resource-governor owner")
    ));
}

async fn build_postgres_test_services(
    pool: deadpool_postgres::Pool,
    database_url: String,
) -> ironclaw_composition::PostgresProductionHostRuntimeServices {
    build_postgres_production_host_runtime_services(PostgresProductionSubstrateConfig {
        pool,
        event_store: RebornEventStoreConfig::Postgres {
            url: SecretString::from(database_url),
            tls_options: Default::default(),
        },
        process_local_resource_governor_singleton: true,
        secret_master_key: Some(SecretString::from("01234567890123456789012345678901")),
        trust_policy: Arc::new(ironclaw_trust::HostTrustPolicy::fail_closed()),
        runtime_policy: RebornProductionRuntimePolicy::with_user_sandbox_process_port(
            production_runtime_policy(),
            sandbox_process_port(),
        )
        .unwrap(),
        turn_run_wake_notifier: Arc::new(RecordingSchedulerWakeNotifier),
        surface_version: CapabilitySurfaceVersion::new("test-surface").unwrap(),
    })
    .await
    .unwrap()
}

fn sandbox_process_port() -> Arc<ironclaw_host_runtime::UserSandboxProcessPort> {
    Arc::new(ironclaw_host_runtime::UserSandboxProcessPort::new(
        Arc::new(RecordingSandboxTransport),
    ))
}

#[derive(Debug)]
struct RecordingSandboxTransport;

#[async_trait::async_trait]
impl SandboxCommandTransport for RecordingSandboxTransport {
    async fn run_command(
        &self,
        _request: CommandExecutionRequest,
    ) -> Result<CommandExecutionOutput, RuntimeProcessError> {
        Ok(CommandExecutionOutput {
            output: String::new(),
            saved_output: None,
            exit_code: 0,
            sandboxed: true,
            duration: Duration::ZERO,
        })
    }
}
