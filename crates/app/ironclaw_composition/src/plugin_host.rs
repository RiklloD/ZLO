//! The on-demand plugin port (`ironclaw_assistant::orchestration::PluginHost`)
//! over installed extensions: the registry's descriptors, the active
//! extension surface (owner-filtered), and the host runtime's canonical
//! invoke pipeline for CLI agents' `plugin_call` (the same shape as
//! `product_capability.rs`'s invoker: one exact host-issued grant).

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_assistant::orchestration::{
    PluginCall, PluginCallOutcome, PluginHost, PluginHostError, PluginInfo, group_plugins,
};
use ironclaw_extension_host::capability_surface::ExtensionCapabilitySurfaceSource;
use ironclaw_extension_registry::{ExtensionRegistry, SharedExtensionRegistry};
use ironclaw_host_api::{
    capability::CapabilitySet,
    ids::{CapabilityId, CorrelationId, ExtensionId, InvocationId, UserId},
    invocation::InvocationOrigin,
    mount::MountView,
    resource::{ResourceEstimate, ResourceScope},
    runtime::{RuntimeKind, TrustClass},
    scope::ExecutionContext,
};
use ironclaw_host_runtime::{HostRuntime, RuntimeCapabilityOutcome};

/// The principal a CLI agent's plugin calls are granted to.
const CLI_AGENT_EXTENSION_ID: &str = "zlo_cli_agent";

/// Group `capabilities` into plugins with the registry's descriptors and
/// package names, keeping the tools `admit` accepts. Callers pass active
/// extension capabilities only: the registry also holds the host's builtin
/// and bound memory packages, which are never plugins.
pub(crate) fn plugin_infos<'a>(
    capabilities: impl IntoIterator<Item = &'a CapabilityId>,
    registry: &ExtensionRegistry,
    admit: impl Fn(&ironclaw_host_api::capability::CapabilityDescriptor) -> bool,
) -> Vec<PluginInfo> {
    group_plugins(capabilities, |id| {
        let descriptor = registry.get_capability(id)?.clone();
        if !admit(&descriptor) {
            return None;
        }
        let (name, description) = registry
            .get_extension(&descriptor.provider)
            .map(|package| {
                (
                    package.manifest.name.clone(),
                    package.manifest.description.clone(),
                )
            })
            .unwrap_or_else(|| (descriptor.provider.to_string(), String::new()));
        Some((descriptor, name, description))
    })
}

/// The plugins behind `grants`: active extension capabilities whose tools
/// this run's policy admits.
pub(crate) fn run_plugin_infos(
    grants: &[ironclaw_host_api::capability::CapabilityGrant],
    extension_surface: &ironclaw_extension_host::capability_surface::ExtensionCapabilitySurface,
    registry: &ironclaw_extension_registry::ExtensionRegistry,
    policy: &ironclaw_host_api::capability_surface::CapabilitySurfacePolicy,
) -> Vec<ironclaw_assistant::orchestration::PluginInfo> {
    plugin_infos(
        grants
            .iter()
            .map(|grant| &grant.capability)
            .filter(|id| extension_surface.capability(id).is_some()),
        registry,
        |tool| policy.allows_runtime(tool.runtime) && policy.allows_effects(&tool.effects),
    )
}

pub(crate) struct RuntimePluginHost {
    host_runtime: Arc<dyn HostRuntime>,
    registry: Arc<SharedExtensionRegistry>,
    surface: ExtensionCapabilitySurfaceSource,
}

impl RuntimePluginHost {
    pub(crate) fn new(
        host_runtime: Arc<dyn HostRuntime>,
        registry: Arc<SharedExtensionRegistry>,
        surface: ExtensionCapabilitySurfaceSource,
    ) -> Self {
        Self {
            host_runtime,
            registry,
            surface,
        }
    }

    /// Over the runtime's stores, before the runtime is assembled (the
    /// profile surface resolver needs it).
    pub(crate) fn for_stores(services: &crate::factory::RebornRuntimeStores) -> Self {
        Self::new(
            Arc::clone(&services.host_runtime),
            Arc::clone(&services.shared_extension_registry),
            ExtensionCapabilitySurfaceSource::new(Some(Arc::clone(&services.extension_management))),
        )
    }

    fn grantee() -> Result<ExtensionId, PluginHostError> {
        ExtensionId::new(CLI_AGENT_EXTENSION_ID).map_err(|error| PluginHostError::Unavailable {
            reason: error.to_string(),
        })
    }
}

#[async_trait]
impl PluginHost for RuntimePluginHost {
    async fn plugins(&self, user: &UserId) -> Result<Vec<PluginInfo>, PluginHostError> {
        let surface =
            self.surface
                .snapshot()
                .await
                .map_err(|error| PluginHostError::Unavailable {
                    reason: error.to_string(),
                })?;
        // Owner-filtered exactly like the agent loop's grants.
        let grants = surface.grants(&Self::grantee()?, user);
        let registry = self.registry.snapshot();
        Ok(plugin_infos(
            grants.iter().map(|g| &g.capability),
            &registry,
            |_| true,
        ))
    }

    async fn plugin_capability_ids(&self) -> Result<Vec<CapabilityId>, PluginHostError> {
        let surface =
            self.surface
                .snapshot()
                .await
                .map_err(|error| PluginHostError::Unavailable {
                    reason: error.to_string(),
                })?;
        Ok(surface.capability_ids().cloned().collect())
    }

    async fn call(&self, call: PluginCall) -> PluginCallOutcome {
        let grantee = match Self::grantee() {
            Ok(grantee) => grantee,
            Err(error) => return PluginCallOutcome::Failed(error.to_string()),
        };
        let surface = match self.surface.snapshot().await {
            Ok(surface) => surface,
            Err(error) => {
                tracing::debug!(%error, "plugin_call: active extensions unreadable");
                return PluginCallOutcome::Failed("plugins are temporarily unavailable".into());
            }
        };
        let user = call.scope.user_id.clone();
        // The same owner-filtered grant the agent loop would hold, limited to
        // this one call: the person's approval at the CLI gate is the consent.
        let Some(mut grant) = surface
            .grants(&grantee, &user)
            .into_iter()
            .find(|grant| grant.capability == call.capability)
        else {
            return PluginCallOutcome::Unavailable(format!(
                "{} is not an active plugin tool here",
                call.capability
            ));
        };
        grant.constraints.max_invocations = Some(1);
        let registry = self.registry.snapshot();
        let Some(descriptor) = registry.get_capability(&call.capability) else {
            return PluginCallOutcome::Unavailable(format!("{} is not installed", call.capability));
        };
        // Checked before the person is asked too; kept here so the host
        // never runs one whatever the caller.
        if ironclaw_assistant::orchestration::always_asks(descriptor) {
            return PluginCallOutcome::NeedsApproval;
        }
        let invocation_id = InvocationId::new();
        let resource_scope = ResourceScope {
            tenant_id: call.scope.tenant_id.clone(),
            user_id: user.clone(),
            agent_id: call.scope.agent_id.clone(),
            project_id: call.scope.project_id.clone(),
            mission_id: None,
            thread_id: Some(call.thread_id.clone()),
            invocation_id,
        };
        let context = ExecutionContext {
            invocation_id,
            correlation_id: CorrelationId::new(),
            process_id: None,
            parent_process_id: None,
            tenant_id: call.scope.tenant_id.clone(),
            user_id: user.clone(),
            authenticated_actor_user_id: Some(user),
            agent_id: call.scope.agent_id.clone(),
            project_id: call.scope.project_id.clone(),
            mission_id: None,
            thread_id: Some(call.thread_id.clone()),
            run_id: Some(call.run_id),
            // The CLI agent is a model in a running turn of this thread.
            origin: Some(InvocationOrigin::LoopRun(call.run_id)),
            extension_id: grantee,
            // Provisional, as for product calls: resolve/authorize derive the
            // real lane and trust from the descriptor.
            runtime: RuntimeKind::FirstParty,
            trust: TrustClass::Sandbox,
            grants: CapabilitySet {
                grants: vec![grant],
            },
            mounts: MountView::default(),
            resource_scope,
        };
        if let Err(error) = context.validate() {
            tracing::debug!(%error, "plugin_call: execution context rejected");
            return PluginCallOutcome::Failed("the call could not be prepared".into());
        }
        let outcome = self
            .host_runtime
            .invoke_capability((
                context,
                call.capability.clone(),
                ResourceEstimate::default(),
                call.input,
            ))
            .await;
        match outcome {
            Ok(RuntimeCapabilityOutcome::Completed(done)) => {
                PluginCallOutcome::Completed(done.output)
            }
            Ok(RuntimeCapabilityOutcome::AuthRequired(_)) => PluginCallOutcome::NeedsAuth,
            Ok(RuntimeCapabilityOutcome::ApprovalRequired(_)) => PluginCallOutcome::NeedsApproval,
            Ok(RuntimeCapabilityOutcome::ResourceBlocked(_)) => {
                PluginCallOutcome::Failed("a resource budget blocked this call".into())
            }
            Ok(RuntimeCapabilityOutcome::SpawnedProcess(_)) => PluginCallOutcome::Failed(
                "this tool runs as a background process, which CLI agents cannot follow".into(),
            ),
            Ok(RuntimeCapabilityOutcome::Failed(failure)) => {
                let text = failure
                    .model_visible_cause()
                    .map(str::to_string)
                    .or_else(|| failure.safe_summary())
                    .unwrap_or_else(|| format!("the tool failed ({})", failure.kind.as_str()));
                PluginCallOutcome::Failed(text)
            }
            Err(error) => {
                tracing::debug!(%error, "plugin_call: host runtime error");
                PluginCallOutcome::Failed("the tool could not run".into())
            }
        }
    }
}

#[cfg(test)]
#[path = "plugin_host_tests.rs"]
mod tests;
