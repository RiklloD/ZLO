//! The on-demand plugin port (`ironclaw_assistant::orchestration::PluginHost`)
//! over installed extensions: the active extension surface (owner-filtered),
//! the registry's package names, the host runtime's visibility check (what a
//! caller is shown: authorized, policy-admitted, schemas resolved) and its
//! canonical invoke pipeline for CLI agents' `plugin_call` (the same shape as
//! `product_capability.rs`'s invoker: one exact host-issued grant).

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_assistant::orchestration::{
    PluginCall, PluginCallOutcome, PluginHost, PluginHostError, PluginInfo, RunPlugins,
    group_plugins,
};
use ironclaw_extension_host::capability_surface::{
    ExtensionCapabilitySurface, ExtensionCapabilitySurfaceSource,
};
use ironclaw_extension_registry::{ExtensionRegistry, SharedExtensionRegistry};
use ironclaw_host_api::{
    capability::{CapabilityDescriptor, CapabilityGrant, CapabilitySet},
    capability_surface::CapabilitySurfacePolicy,
    dispatch::DispatchFailureDetail,
    ids::{CapabilityId, CorrelationId, ExtensionId, InvocationId, RunId, ThreadId},
    invocation::InvocationOrigin,
    mount::MountView,
    resource::{ResourceEstimate, ResourceScope},
    runtime::{RuntimeKind, TrustClass},
    scope::ExecutionContext,
};
use ironclaw_host_runtime::{
    HostRuntime, RuntimeCapabilityFailure, RuntimeCapabilityOutcome, SurfaceKind,
    VisibleCapabilityRequest,
};
use ironclaw_orchestrator::model::ThreadScope;

/// The principal a CLI agent's plugin calls are granted to.
const CLI_AGENT_EXTENSION_ID: &str = "zlo_cli_agent";

/// Group descriptors into plugins with their packages' names. Callers pass
/// active extension capabilities only: the registry also holds the host's
/// builtin and bound memory packages, which are never plugins.
fn group(
    descriptors: impl IntoIterator<Item = CapabilityDescriptor>,
    registry: &ExtensionRegistry,
) -> Vec<PluginInfo> {
    let by_id: BTreeMap<CapabilityId, CapabilityDescriptor> =
        descriptors.into_iter().map(|d| (d.id.clone(), d)).collect();
    group_plugins(by_id.keys(), |id| {
        let descriptor = by_id.get(id)?.clone();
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

/// The plugins behind a run's grants: active extension capabilities only,
/// with their registry descriptors. Which tools are hidden is decided from
/// this; what is offered is vetted by [`offer_visible`].
pub(crate) fn run_plugin_infos(
    grants: &[CapabilityGrant],
    extension_surface: &ExtensionCapabilitySurface,
    registry: &ExtensionRegistry,
) -> Vec<PluginInfo> {
    group(
        grants
            .iter()
            .filter(|grant| extension_surface.capability(&grant.capability).is_some())
            .filter_map(|grant| registry.get_capability(&grant.capability).cloned()),
        registry,
    )
}

/// Offer only the candidates the host would show this run — its policy,
/// authorization (a tool disabled in Settings is gone) and resolved schemas
/// — checked against their own grants (`grants`, taken before the hidden
/// ones were dropped). A failed check offers nothing; hidden stays hidden.
pub(crate) async fn offer_visible(
    runtime: &dyn HostRuntime,
    request: &VisibleCapabilityRequest,
    grants: &[CapabilityGrant],
    plugins: RunPlugins,
) -> RunPlugins {
    let candidates = plugins.candidate_tools();
    let mut probe = request.clone();
    probe.context.grants.grants = grants
        .iter()
        .filter(|grant| candidates.contains(&grant.capability))
        .cloned()
        .collect();
    match runtime.visible_capabilities(probe).await {
        Ok(surface) => plugins.offer_only(
            surface
                .capabilities
                .into_iter()
                .map(|c| c.descriptor)
                .collect(),
        ),
        Err(error) => {
            tracing::debug!(%error, "plugin visibility unavailable: nothing offered");
            plugins.offer_only(Vec::new())
        }
    }
}

/// A CLI agent's execution context for `scope`'s thread: a loop run when it
/// acts (`run`), plain when only asking what it would be shown.
fn cli_context(
    scope: &ThreadScope,
    thread: Option<&ThreadId>,
    run: Option<RunId>,
    grantee: ExtensionId,
    grants: Vec<CapabilityGrant>,
) -> ExecutionContext {
    let invocation_id = InvocationId::new();
    ExecutionContext {
        invocation_id,
        correlation_id: CorrelationId::new(),
        process_id: None,
        parent_process_id: None,
        tenant_id: scope.tenant_id.clone(),
        user_id: scope.user_id.clone(),
        authenticated_actor_user_id: Some(scope.user_id.clone()),
        agent_id: scope.agent_id.clone(),
        project_id: scope.project_id.clone(),
        mission_id: None,
        thread_id: thread.cloned(),
        run_id: run,
        // The CLI agent is a model in a running turn of this thread.
        origin: run.map(InvocationOrigin::LoopRun),
        extension_id: grantee,
        // Provisional, as for product calls: resolve/authorize derive the
        // real lane and trust from the descriptor.
        runtime: RuntimeKind::FirstParty,
        trust: TrustClass::Sandbox,
        grants: CapabilitySet { grants },
        mounts: MountView::default(),
        resource_scope: ResourceScope {
            tenant_id: scope.tenant_id.clone(),
            user_id: scope.user_id.clone(),
            agent_id: scope.agent_id.clone(),
            project_id: scope.project_id.clone(),
            mission_id: None,
            thread_id: thread.cloned(),
            invocation_id,
        },
    }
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

    async fn snapshot(&self) -> Result<ExtensionCapabilitySurface, PluginHostError> {
        self.surface
            .snapshot()
            .await
            .map_err(|error| PluginHostError::Unavailable {
                reason: error.to_string(),
            })
    }
}

#[async_trait]
impl PluginHost for RuntimePluginHost {
    async fn plugins(&self, scope: &ThreadScope) -> Result<Vec<PluginInfo>, PluginHostError> {
        let surface = self.snapshot().await?;
        let grantee = Self::grantee()?;
        // Owner-filtered exactly like the agent loop's grants.
        let grants = surface.grants(&grantee, &scope.user_id);
        let kind =
            SurfaceKind::new("cli_plugins").map_err(|error| PluginHostError::Unavailable {
                reason: error.to_string(),
            })?;
        let request =
            VisibleCapabilityRequest::new(cli_context(scope, None, None, grantee, grants), kind)
                .with_provider_trust(surface.provider_trust(&scope.user_id))
                .with_policy(CapabilitySurfacePolicy::allow_all());
        let visible = self
            .host_runtime
            .visible_capabilities(request)
            .await
            .map_err(|error| PluginHostError::Unavailable {
                reason: error.to_string(),
            })?;
        let registry = self.registry.snapshot();
        Ok(group(
            visible.capabilities.into_iter().map(|c| c.descriptor),
            &registry,
        ))
    }

    async fn plugin_capability_ids(&self) -> Result<Vec<CapabilityId>, PluginHostError> {
        Ok(self.snapshot().await?.capability_ids().cloned().collect())
    }

    async fn call(&self, call: PluginCall) -> PluginCallOutcome {
        let grantee = match Self::grantee() {
            Ok(grantee) => grantee,
            Err(error) => return PluginCallOutcome::Failed(error.to_string()),
        };
        let surface = match self.snapshot().await {
            Ok(surface) => surface,
            Err(error) => {
                tracing::debug!(%error, "plugin_call: active extensions unreadable");
                return PluginCallOutcome::Failed("plugins are temporarily unavailable".into());
            }
        };
        // The same owner-filtered grant the agent loop would hold, limited to
        // this one call: the person's approval at the CLI gate is the consent.
        let Some(mut grant) = surface
            .grants(&grantee, &call.scope.user_id)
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
        let context = cli_context(
            &call.scope,
            Some(&call.thread_id),
            Some(call.run_id),
            grantee,
            vec![grant],
        );
        if let Err(error) = context.validate() {
            tracing::debug!(%error, "plugin_call: execution context rejected");
            return PluginCallOutcome::Failed("the call could not be prepared".into());
        }
        // Last thing before dispatch, after the lookups above awaited: a
        // turn stopped meanwhile acts for nobody. Known residual: a Stop
        // landing inside `invoke_capability`'s own awaits (credentials,
        // authorization, obligations) does not recall this approved call;
        // that needs a cancellation hook in the host runtime (follow-up).
        if !(call.still_live)() {
            return PluginCallOutcome::Failed("not run: the turn was stopped".into());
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
                PluginCallOutcome::Failed(failure_text(&failure))
            }
            Err(error) => {
                tracing::debug!(%error, "plugin_call: host runtime error");
                PluginCallOutcome::Failed("the tool could not run".into())
            }
        }
    }
}

/// What a CLI agent reads for a failed call: the cause, then the host's fix
/// when the failure carries one. The fix is host-authored
/// (`DispatchFailureDetail::HostRemediation`), so it goes to the agent
/// intact: without it the agent sees "not connected" and never learns the
/// step (a Settings path, a sign-in) that would make the call work.
fn failure_text(failure: &RuntimeCapabilityFailure) -> String {
    let detail = failure.detail.as_ref();
    let cause = failure
        .model_visible_cause()
        .map(str::to_string)
        .or_else(|| failure.safe_summary())
        .or_else(|| host_summary(detail).map(str::to_string))
        .unwrap_or_else(|| format!("the tool failed ({})", failure.kind.as_str()));
    match host_remediation(detail) {
        Some(fix) if !cause.contains(fix) => format!("{cause}\nHow to fix: {fix}"),
        _ => cause,
    }
}

/// The host-authored fix, directly on the failure or under a host summary.
fn host_remediation(detail: Option<&DispatchFailureDetail>) -> Option<&str> {
    match detail? {
        DispatchFailureDetail::HostRemediation { text } => Some(text.as_str()),
        DispatchFailureDetail::HostSummary { detail, .. } => host_remediation(detail.as_deref()),
        DispatchFailureDetail::InvalidInput { .. } | DispatchFailureDetail::Diagnostic { .. } => {
            None
        }
    }
}

/// The host-authored label a failure carries under its detail, if any.
fn host_summary(detail: Option<&DispatchFailureDetail>) -> Option<&str> {
    match detail? {
        DispatchFailureDetail::HostSummary { summary, .. } => Some(summary.as_str()),
        _ => None,
    }
}

#[cfg(test)]
#[path = "plugin_host_tests.rs"]
mod tests;
