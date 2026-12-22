//! The config-sync vertical: configuration sync between this user's
//! computers (`ironclaw_assistant::config_sync`), one handler per domain over
//! the stores this host already has. Wiring only; the behavior lives in the
//! handlers.

use std::sync::Arc;

use ironclaw_assistant::config_sync::approvals::ApprovalsDomainHandler;
use ironclaw_assistant::config_sync::automations::AutomationsDomainHandler;
#[cfg(unix)]
use ironclaw_assistant::config_sync::cli_home::CliHomeDomainHandler;
use ironclaw_assistant::config_sync::config::ConfigDomainHandler;
use ironclaw_assistant::config_sync::extensions::{
    ExtensionSyncPort, ExtensionsDomainHandler, McpServersDomainHandler,
};
use ironclaw_assistant::config_sync::keys::KeysDomainHandler;
use ironclaw_assistant::config_sync::memory::MemoryDomainHandler;
use ironclaw_assistant::config_sync::memory_base::SettingsMemorySyncBase;
use ironclaw_assistant::config_sync::notes::SettingsNotes;
use ironclaw_assistant::config_sync::orchestrator_settings::OrchestratorSettingsDomainHandler;
use ironclaw_assistant::config_sync::profiles::ProfilesDomainHandler;
use ironclaw_assistant::config_sync::prompts::PromptsDomainHandler;
use ironclaw_assistant::config_sync::providers::ProvidersDomainHandler;
use ironclaw_assistant::config_sync::skill_usage::SkillUsageDomainHandler;
use ironclaw_assistant::config_sync::skills::SkillsDomainHandler;
use ironclaw_assistant::config_sync::{ConfigSyncService, ConfigSyncSurface};
use ironclaw_extension_contracts::hosted_mcp::RegisterHostedMcpRequest;
use ironclaw_extension_host::ExtensionLifecycleManager;
use ironclaw_extension_manager::operator_tool_catalog::ActiveRegistryOperatorToolCatalog;
use ironclaw_host_api::{ids::UserId, resource::ResourceScope};
use ironclaw_product_contracts::error::ProductOperationFailure as Failure;
use ironclaw_product_contracts::package_lifecycle::LifecycleProductResponse as Response;
use ironclaw_product_contracts::surface::ProductSurface;

use super::{RuntimeModule, SurfaceDecorationContext};
use crate::RebornBuildError;

pub(super) struct ConfigSyncModule;

/// Sync's way into the extension lifecycle: list and register. The
/// lifecycle manager owns each step; nothing here installs or activates.
struct LifecycleSync(Arc<ExtensionLifecycleManager>);

#[async_trait::async_trait]
impl ExtensionSyncPort for LifecycleSync {
    async fn installed(&self, caller: &UserId) -> Result<Response, Failure> {
        self.0.list_installed(caller).await
    }
    async fn hosted_mcp_servers(&self) -> Result<Vec<RegisterHostedMcpRequest>, Failure> {
        self.0.hosted_mcp_registrations().await
    }
    async fn register_hosted_mcp(
        &self,
        request: RegisterHostedMcpRequest,
        scope: ResourceScope,
    ) -> Result<Response, Failure> {
        self.0.register_hosted_mcp(request, scope).await
    }
}

impl RuntimeModule for ConfigSyncModule {
    fn id(&self) -> &'static str {
        "config_sync"
    }

    /// Answers the config-sync views and apply command (operator routes).
    /// A host without a boot config (no data folder to name) passes through.
    fn decorate_product_surface(
        &self,
        ctx: &SurfaceDecorationContext<'_>,
        surface: Arc<dyn ProductSurface>,
    ) -> Result<Arc<dyn ProductSurface>, RebornBuildError> {
        let Some(runtime) = ctx.runtime else {
            return Ok(surface);
        };
        let Some(boot) = runtime.webui_boot_config() else {
            return Ok(surface);
        };
        let home = boot.home();
        let user_home = std::env::var("HOME").unwrap_or_default(); // silent-ok: no HOME rewrites no home paths
        // Where sync keeps what it made and what it replaced on this host.
        let notes = Arc::new(SettingsNotes::new(Arc::clone(
            &runtime.extension_filesystem,
        )));
        // An incoming default model is taken only for a provider set up here.
        let mut config_handler = ConfigDomainHandler::new(home.config_file_path());
        if let Some(routes) = runtime.native_model_routes() {
            config_handler = config_handler.with_provider_routes(routes);
        }
        let host_tools = ironclaw_assistant::host_operator_tools(true).map_err(|error| {
            RebornBuildError::InvalidConfig {
                reason: format!("a host tool's id is invalid: {error}"),
            }
        })?;
        let mut service = ConfigSyncService::new(
            Arc::new(runtime.environment_access_store()),
            home.path().display().to_string(),
            user_home.clone(),
            notes.clone(),
        )
        .with_handler(Arc::new(config_handler))
        .with_handler(Arc::new(ProvidersDomainHandler::new(
            home.providers_file_path(),
        )))
        .with_handler(Arc::new(KeysDomainHandler::for_host(
            runtime.operator_secret_values(),
        )))
        .with_handler(Arc::new(ApprovalsDomainHandler::new(
            runtime.auto_approve_settings.clone(),
            runtime.tool_permission_overrides.clone(),
            runtime.persistent_approval_policies.clone(),
            Arc::new(ActiveRegistryOperatorToolCatalog::new(
                runtime.shared_extension_registry.clone(),
                host_tools,
                Some(runtime.extension_management.clone()),
            )),
        )))
        .with_handler(Arc::new(SkillsDomainHandler::new(
            Arc::clone(&runtime.skill_management),
            notes,
        )))
        .with_handler(Arc::new(SkillUsageDomainHandler::new(
            runtime.skill_usage.clone(),
        )))
        .with_handler(Arc::new(AutomationsDomainHandler::new(
            runtime.orchestrator.clone(),
            Arc::clone(&runtime.trigger_repository),
        )));
        let lifecycle = Arc::new(LifecycleSync(Arc::clone(&runtime.extension_management)));
        service = service
            .with_handler(Arc::new(McpServersDomainHandler::new(lifecycle.clone())))
            .with_handler(Arc::new(ExtensionsDomainHandler::new(lifecycle)));
        // The coding-agent CLIs' own rules and skills files.
        #[cfg(unix)]
        if !user_home.is_empty() {
            service =
                service.with_handler(Arc::new(CliHomeDomainHandler::for_home(user_home.into())));
        }
        // Only the native provider's memory is documents this host can carry.
        if let Some(documents) = runtime.memory_page.documents.clone() {
            service = service.with_handler(Arc::new(MemoryDomainHandler::new(
                documents,
                Arc::new(SettingsMemorySyncBase::new(Arc::clone(
                    &runtime.extension_filesystem,
                ))),
            )));
        }
        if let Some(engine) = runtime.orchestrator.as_ref() {
            service = service
                .with_handler(Arc::new(OrchestratorSettingsDomainHandler::new(
                    Arc::clone(engine),
                )))
                .with_handler(Arc::new(ProfilesDomainHandler::new(Arc::clone(engine))));
        }
        if let Some((storage_root, prompt_path)) = runtime.system_prompt_paths.clone() {
            service = service.with_handler(Arc::new(PromptsDomainHandler::new(
                storage_root,
                prompt_path,
            )));
        }
        Ok(Arc::new(ConfigSyncSurface::new(surface, Arc::new(service))))
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{
        STUB_SURFACE_LABEL, TestModuleHarness, assert_module_conformance,
    };
    use super::*;

    #[tokio::test]
    async fn config_sync_module_meets_the_conformance_contract() {
        assert_module_conformance(|| Box::new(ConfigSyncModule)).await;
    }

    #[tokio::test]
    async fn without_a_runtime_the_surface_passes_through() {
        let harness = TestModuleHarness::new();
        assert_eq!(
            harness.decorated_trail(&ConfigSyncModule).await,
            vec![STUB_SURFACE_LABEL]
        );
    }
}
