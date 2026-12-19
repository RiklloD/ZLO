//! Assembly of the per-run refreshing capability port.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};

use ironclaw_assistant::OutboundPreferencesProductService;
use ironclaw_extension_registry::SharedExtensionRegistry;
use ironclaw_host_api::{
    capability_surface::CapabilitySurfacePolicy,
    ids::{CapabilityId, ExtensionId, UserId},
    mount::MountView,
    resolution::{Resolution, ResolutionBatch},
};
use ironclaw_host_runtime::HostRuntime;
use ironclaw_loop_contracts::{
    AgentLoopHostError, AgentLoopHostErrorKind, CapabilityCallCandidate, LoopCapabilityPort,
    LoopHostMilestoneSink, LoopRequest, LoopRequestBatch, LoopRunContext, ProviderToolCall,
    ProviderToolCallCapabilityIds, ProviderToolDefinition, RegisterProviderToolCallRequest,
    VisibleCapabilityRequest, VisibleCapabilitySurface,
};
use ironclaw_loop_host::{
    HostRuntimeLoopCapabilityPortFactory, LoopCapabilityInputResolver, LoopCapabilityResultWriter,
    wrap_external_tools, wrap_surface_disclosure,
};
use ironclaw_product_contracts::project_service::ProjectService;
use ironclaw_threads::SessionThreadService;
use ironclaw_trust::TrustDecision;
use ironclaw_turns::ExternalToolCatalog;
use tokio::sync::Mutex as AsyncMutex;

use crate::builtin_capability_policy::BuiltinCapabilityPolicy;
use crate::runtime::ComposedSelectableSkillContextSource;
use crate::runtime::capability_host::outbound_delivery::outbound_delivery_capabilities;
use ironclaw_approvals::ApprovalSettingsProvider;
use ironclaw_assistant::project_create_capability;
use ironclaw_extension_host::capability_surface::ExtensionCapabilitySurfaceSource;
use ironclaw_loop_host::result_read_capability;
use ironclaw_loop_host::skill_activation_capability;
use ironclaw_loop_host::{
    SyntheticApprovalGate, SyntheticApprovalStores, wrap_synthetic_capabilities,
};

use super::{
    VisibleCapabilityInputs, capability_io_error, host_api_agent_loop_error,
    visible_capability_request,
};

pub(crate) struct RefreshingCapabilityPortConfig {
    pub(super) runtime: Arc<dyn HostRuntime>,
    pub(super) run_context: LoopRunContext,
    pub(super) surface_policy: Arc<CapabilitySurfacePolicy>,
    pub(super) fallback_user_id: UserId,
    pub(super) policy: Arc<BuiltinCapabilityPolicy>,
    pub(super) workspace_mounts: MountView,
    pub(super) skill_mounts: MountView,
    pub(super) memory_mounts: MountView,
    pub(super) system_extensions_lifecycle_mounts: MountView,
    pub(super) extension_surface_source: ExtensionCapabilitySurfaceSource,
    pub(super) input_resolver: Arc<dyn LoopCapabilityInputResolver>,
    pub(super) result_writer: Arc<dyn LoopCapabilityResultWriter>,
    pub(super) milestone_sink: Arc<dyn LoopHostMilestoneSink>,
    pub(super) skill_activation_source: Option<Arc<ComposedSelectableSkillContextSource>>,
    pub(super) project_service: Arc<dyn ProjectService>,
    pub(super) thread_service: Arc<dyn SessionThreadService>,
    pub(super) trajectory_observer: Option<Arc<dyn crate::RebornTrajectoryObserver>>,
    pub(super) outbound_preferences_service: Option<Arc<dyn OutboundPreferencesProductService>>,
    /// The `t3_*` orchestrator tools are offered when the deployment has an engine.
    pub(super) orchestrator: Option<Arc<ironclaw_orchestrator::engine::Engine>>,
    /// Late-bound surface handle for Nova's `mission_*` capabilities.
    pub(super) nova_surface: Option<Arc<ironclaw_assistant::orchestration::NovaSurfaceHandle>>,
    /// Installed plugins' descriptors, for the on-demand plugin filter and
    /// the `plugins` tool (used only with an `orchestrator`).
    pub(super) extension_registry: Arc<SharedExtensionRegistry>,
    /// Swaps local memory tools for Supermemory's on runs it is active for.
    pub(super) supermemory: Option<Arc<ironclaw_supermemory::Supermemory>>,
    pub(super) computer_use: Option<Arc<ironclaw_computer_use::ComputerUse>>,
    pub(super) outbound_preference_write_requires_approval: bool,
    pub(super) approval_settings: Arc<dyn ApprovalSettingsProvider>,
    pub(super) approval_requests: Arc<dyn ironclaw_approvals::ApprovalRequestStorePort>,
    pub(super) capability_leases: Arc<dyn ironclaw_authorization::CapabilityLeaseStorePort>,
    /// Durable model-visible gate-record store the built capability port persists
    /// pending-gate records into (wires the #6245 production gap closed).
    pub(super) gate_record_store: Arc<dyn ironclaw_approvals::GateRecordStorePort>,
    /// Durable host-private replay-payload store the built capability port
    /// persists gate/auth replay payloads into and reconstitutes on resume
    /// (arch-simplification §5.3 Stage 2a-i).
    pub(super) replay_payload_store: Arc<dyn ironclaw_capabilities::ReplayPayloadStorePort>,
    pub(super) external_tool_catalog: Arc<dyn ExternalToolCatalog>,
    /// Per-capability mount overrides, merged via `with_capability_execution_mount`.
    /// Always empty at the sole production call site (`capability_host.rs`'s `create_capability_port`);
    /// populated only by the `test-support` constructor.
    pub(super) capability_execution_mount_overrides: HashMap<CapabilityId, MountView>,
    /// Extra provider-trust entries merged into the visible request's
    /// provider-trust map. Always empty at the sole production call site
    /// (`capability_host.rs`'s `create_capability_port`); populated only by the `test-support` constructor.
    pub(super) additional_provider_trust: BTreeMap<ExtensionId, TrustDecision>,
    /// Narrows the FULL granted-capability set (builtin grants plus any
    /// appended extension grants) to this id set via `retain` in
    /// `build_inner`. `None` = no filtering (production's value at the sole
    /// call site, `capability_host.rs`'s `create_capability_port`); `Some(set)`
    /// keeps exactly `set`, including `Some(empty)` = zero grants.
    pub(super) capability_id_filter: Option<HashSet<CapabilityId>>,
    /// Runtime-unavailable builtins omitted from every refreshed grant set.
    /// Unlike `capability_id_filter`, this production seam is a deny-list and
    /// therefore preserves dynamically discovered extension capabilities.
    pub(super) unavailable_capability_ids: HashSet<CapabilityId>,
    /// Synthetic grants for capability ids that neither the static builtin
    /// policy nor `extension_surface_source` produces (ad-hoc test-only
    /// `HostRuntime` backends). Applied in `build_inner` before
    /// `capability_id_filter`'s retain, only for ids not already granted.
    /// Always empty at the sole production call site (`capability_host.rs`'s
    /// `create_capability_port`); populated only by the `test-support`
    /// constructor.
    pub(super) additional_capability_grants: Vec<ironclaw_host_api::capability::CapabilityGrant>,
}

pub(crate) async fn create_refreshing_capability_port(
    config: RefreshingCapabilityPortConfig,
) -> Result<Arc<dyn LoopCapabilityPort>, AgentLoopHostError> {
    let port = Arc::new(RefreshingCapabilityPort {
        runtime: config.runtime,
        run_context: config.run_context,
        surface_policy: config.surface_policy,
        fallback_user_id: config.fallback_user_id,
        policy: config.policy,
        workspace_mounts: config.workspace_mounts,
        skill_mounts: config.skill_mounts,
        memory_mounts: config.memory_mounts,
        system_extensions_lifecycle_mounts: config.system_extensions_lifecycle_mounts,
        extension_surface_source: config.extension_surface_source,
        input_resolver: config.input_resolver,
        result_writer: config.result_writer,
        milestone_sink: config.milestone_sink,
        skill_activation_source: config.skill_activation_source,
        project_service: config.project_service,
        thread_service: config.thread_service,
        trajectory_observer: config.trajectory_observer,
        outbound_preferences_service: config.outbound_preferences_service,
        orchestrator: config.orchestrator,
        nova_surface: config.nova_surface,
        extension_registry: config.extension_registry,
        supermemory: config.supermemory,
        computer_use: config.computer_use,
        outbound_preference_write_requires_approval: config
            .outbound_preference_write_requires_approval,
        approval_settings: config.approval_settings,
        approval_requests: config.approval_requests,
        capability_leases: config.capability_leases,
        gate_record_store: config.gate_record_store,
        replay_payload_store: config.replay_payload_store,
        external_tool_catalog: config.external_tool_catalog,
        capability_execution_mount_overrides: config.capability_execution_mount_overrides,
        additional_provider_trust: config.additional_provider_trust,
        capability_id_filter: config.capability_id_filter,
        unavailable_capability_ids: config.unavailable_capability_ids,
        additional_capability_grants: config.additional_capability_grants,
        current: StdMutex::new(None),
        refresh_lock: AsyncMutex::new(()),
    });
    let (initial, _) = port
        .refresh_with_surface(VisibleCapabilityRequest {})
        .await?;
    port.replace_current(initial)?;
    Ok(port)
}

struct RefreshingCapabilityPort {
    runtime: Arc<dyn HostRuntime>,
    run_context: LoopRunContext,
    surface_policy: Arc<CapabilitySurfacePolicy>,
    fallback_user_id: UserId,
    policy: Arc<BuiltinCapabilityPolicy>,
    workspace_mounts: MountView,
    skill_mounts: MountView,
    memory_mounts: MountView,
    system_extensions_lifecycle_mounts: MountView,
    extension_surface_source: ExtensionCapabilitySurfaceSource,
    input_resolver: Arc<dyn LoopCapabilityInputResolver>,
    result_writer: Arc<dyn LoopCapabilityResultWriter>,
    milestone_sink: Arc<dyn LoopHostMilestoneSink>,
    skill_activation_source: Option<Arc<ComposedSelectableSkillContextSource>>,
    project_service: Arc<dyn ProjectService>,
    thread_service: Arc<dyn SessionThreadService>,
    trajectory_observer: Option<Arc<dyn crate::RebornTrajectoryObserver>>,
    outbound_preferences_service: Option<Arc<dyn OutboundPreferencesProductService>>,
    orchestrator: Option<Arc<ironclaw_orchestrator::engine::Engine>>,
    nova_surface: Option<Arc<ironclaw_assistant::orchestration::NovaSurfaceHandle>>,
    extension_registry: Arc<SharedExtensionRegistry>,
    supermemory: Option<Arc<ironclaw_supermemory::Supermemory>>,
    computer_use: Option<Arc<ironclaw_computer_use::ComputerUse>>,
    outbound_preference_write_requires_approval: bool,
    approval_settings: Arc<dyn ApprovalSettingsProvider>,
    approval_requests: Arc<dyn ironclaw_approvals::ApprovalRequestStorePort>,
    capability_leases: Arc<dyn ironclaw_authorization::CapabilityLeaseStorePort>,
    gate_record_store: Arc<dyn ironclaw_approvals::GateRecordStorePort>,
    replay_payload_store: Arc<dyn ironclaw_capabilities::ReplayPayloadStorePort>,
    external_tool_catalog: Arc<dyn ExternalToolCatalog>,
    capability_execution_mount_overrides: HashMap<CapabilityId, MountView>,
    additional_provider_trust: BTreeMap<ExtensionId, TrustDecision>,
    capability_id_filter: Option<HashSet<CapabilityId>>,
    unavailable_capability_ids: HashSet<CapabilityId>,
    additional_capability_grants: Vec<ironclaw_host_api::capability::CapabilityGrant>,
    current: StdMutex<Option<Arc<dyn LoopCapabilityPort>>>,
    refresh_lock: AsyncMutex<()>,
}

impl RefreshingCapabilityPort {
    async fn build_inner(&self) -> Result<Arc<dyn LoopCapabilityPort>, AgentLoopHostError> {
        let extension_surface = self
            .extension_surface_source
            .snapshot()
            .await
            .map_err(host_api_agent_loop_error)?;
        // Synthetics bypass the host catalog's approval narrowing; a run that
        // cannot ask loses the ones declared mutating here, and one nobody
        // started by hand those that would run unasked in the person's
        // presence. An orchestrator schedule's turn on this loop (and what it
        // delegates or sends) reached us as an ordinary submit, so the engine
        // says, with the reads that schedule declared.
        let scheduled_reads = self.orchestrator.as_ref().and_then(|engine| {
            let runs = engine.unattended_runs();
            let run = self.run_context.run_id.to_string();
            let thread = &self.run_context.thread_id;
            runs.run_unattended(thread, Some(&run))
                .then(|| runs.declared_reads(thread, Some(&run)))
        });
        let admission_policy = match scheduled_reads {
            Some(declared) => std::borrow::Cow::Owned(
                self.surface_policy.as_ref().clone().unattended(
                    declared
                        .iter()
                        .filter_map(|id| ironclaw_host_api::ids::CapabilityId::new(id).ok()),
                ),
            ),
            None => std::borrow::Cow::Borrowed(self.surface_policy.as_ref()),
        };
        // A run nobody started by hand never changes the trigger fleet: the
        // runner denies it to trigger fires and unbound runs by profile, and
        // here to every other unattended run, an orchestrator schedule's turn
        // on this loop (and what it delegates or sends) included.
        let admission_policy = if admission_policy.is_unattended() {
            let denied = ironclaw_host_runtime::TRIGGER_MUTATION_CAPABILITY_IDS
                .iter()
                .map(|id| ironclaw_host_api::ids::CapabilityId::new(*id))
                .collect::<Result<Vec<_>, _>>()
                .map_err(host_api_agent_loop_error)?;
            std::borrow::Cow::Owned(admission_policy.into_owned().deny_capability_ids(denied))
        } else {
            admission_policy
        };
        // A declared screen read that the engine attached now no longer
        // offers (switched, removed, or the tool now acts) fails the run
        // clearly instead of running it blind or on another engine's tool.
        if let (Some(declared), Some(computer_use)) =
            (&admission_policy.unattended_declared, &self.computer_use)
        {
            ironclaw_assistant::computer_use::unattended::check_unattended_reads(
                &ironclaw_product_contracts::computer_use::ComputerUseSessions::tools(
                    computer_use.as_ref(),
                ),
                declared.iter().map(|id| id.as_str()),
            )
            .map_err(|reason| {
                AgentLoopHostError::new(
                    ironclaw_loop_contracts::AgentLoopHostErrorKind::PolicyDenied,
                    format!("This automation's screen reading cannot run: {reason}"),
                )
            })?;
        }
        let mut visible_request = visible_capability_request(
            &self.run_context,
            &self.fallback_user_id,
            VisibleCapabilityInputs {
                workspace_mounts: &self.workspace_mounts,
                skill_mounts: &self.skill_mounts,
                memory_mounts: &self.memory_mounts,
                system_extensions_lifecycle_mounts: &self.system_extensions_lifecycle_mounts,
                policy: &self.policy,
                surface_policy: &admission_policy,
                extension_surface: &extension_surface,
            },
        )?;
        // Test-support-only synthetic grants (empty in production; see the
        // `additional_capability_grants` doc-comment for the invariant).
        // Overlays network+secrets onto a same-id builtin grant, or inserts
        // the whole synthetic grant when the id has no grant at all.
        if !self.additional_capability_grants.is_empty() {
            let mut missing: Vec<ironclaw_host_api::capability::CapabilityGrant> = Vec::new();
            for synthetic in &self.additional_capability_grants {
                if extension_surface
                    .capability(&synthetic.capability)
                    .is_some()
                {
                    continue;
                }
                match visible_request
                    .context
                    .grants
                    .grants
                    .iter_mut()
                    .find(|existing| existing.capability == synthetic.capability)
                {
                    Some(existing) => {
                        existing.constraints.network = synthetic.constraints.network.clone();
                        existing.constraints.secrets = synthetic.constraints.secrets.clone();
                    }
                    None => missing.push(synthetic.clone()),
                }
            }
            visible_request.context.grants.grants.extend(missing);
        }
        // Test-support-only grant-constraint mount overrides (empty in
        // production; see `capability_execution_mount_overrides`'s
        // doc-comment). Authorization checks the grant's mounts, so this must
        // apply to the grant constraints, not just execution mounts.
        if !self.capability_execution_mount_overrides.is_empty() {
            for grant in &mut visible_request.context.grants.grants {
                if let Some(mounts) = self
                    .capability_execution_mount_overrides
                    .get(&grant.capability)
                {
                    grant.constraints.mounts = mounts.clone();
                }
            }
        }
        // Test-support-only narrowing (`None` in production; see the config
        // field doc-comment). `Some(set)` retains exactly `set`, including
        // `Some(empty)` = zero grants.
        if let Some(filter) = &self.capability_id_filter {
            visible_request
                .context
                .grants
                .grants
                .retain(|grant| filter.contains(&grant.capability));
        }
        visible_request
            .context
            .grants
            .grants
            .retain(|grant| !self.unavailable_capability_ids.contains(&grant.capability));
        // Plugins the thread's profile leaves out stay on demand: their grants
        // go until the thread loads them with the `plugins` tool. Read on
        // every refresh, so a load reaches the very next model step.
        let on_demand_plugins = match &self.orchestrator {
            Some(engine) => {
                let registry = self.extension_registry.snapshot();
                let before = visible_request.context.grants.grants.clone();
                let plugins = ironclaw_assistant::orchestration::apply_plugins_to_grants(
                    engine,
                    &self.run_context,
                    &mut visible_request.context.grants.grants,
                    |grants| {
                        crate::plugin_host::run_plugin_infos(grants, &extension_surface, &registry)
                    },
                )
                .await;
                match plugins {
                    Some(plugins) => Some(
                        crate::plugin_host::offer_visible(
                            self.runtime.as_ref(),
                            &visible_request,
                            &before,
                            plugins,
                        )
                        .await,
                    )
                    .filter(|plugins| !plugins.is_empty()),
                    None => None,
                }
            }
            None => None,
        };
        let supermemory = ironclaw_assistant::supermemory::active_for_run(
            self.supermemory.as_ref(),
            &self.run_context,
            &self.fallback_user_id,
            &mut visible_request.context.grants.grants,
        )
        .await;
        // Test-support-only extra provider-trust entries (empty in production,
        // see the config field doc-comment): merge after the canonical helper
        // has built the base provider-trust map, so the production helper
        // stays byte-identical to the pre-seam version. Overwrite semantics
        // (a test entry wins over a same-id baseline entry) — pinned by
        // `additional_provider_trust_is_forwarded_to_visible_request`, so a
        // harness that supplies an entry for the builtin provider must supply
        // its FULL effect set (the integration harness's primary-provider
        // entry carries the profile's whole `effect_kinds` list).
        if !self.additional_provider_trust.is_empty() {
            visible_request
                .provider_trust
                .extend(self.additional_provider_trust.clone());
        }
        let mut factory = HostRuntimeLoopCapabilityPortFactory::new(
            Arc::clone(&self.runtime),
            visible_request,
            Arc::clone(&self.input_resolver),
            Arc::clone(&self.result_writer),
            Arc::clone(&self.milestone_sink),
        )
        .with_execution_mounts(self.workspace_mounts.clone())
        // Durable gate-record + host-private replay-payload stores (§5.2.9 /
        // §5.3 Stage 2a-i): without these the port defaults to a no-op gate
        // store and a fail-closed replay store, so production gate records never
        // persist and a gate/auth resume cannot reconstitute its replay input.
        .with_gate_record_store(Arc::clone(&self.gate_record_store))
        .with_replay_payload_store(Arc::clone(&self.replay_payload_store))
        // Adapt the composition-owned observer to the loop-host substrate
        // trait the capability port consumes (the input hook). The result hook
        // calls the composition trait directly from `StagedCapabilityIo`.
        .with_trajectory_observer(
            self.trajectory_observer
                .clone()
                .map(crate::observability::trajectory_observer::as_capability_observer),
        );
        for capability_id in self.policy.skill_management_capability_ids() {
            factory = factory
                .with_capability_execution_mount(capability_id.clone(), self.skill_mounts.clone());
        }
        for capability_id in self.policy.memory_capability_ids() {
            factory = factory
                .with_capability_execution_mount(capability_id.clone(), self.memory_mounts.clone());
        }
        for capability_id in self.policy.system_extensions_lifecycle_capability_ids() {
            factory = factory.with_capability_execution_mount(
                capability_id.clone(),
                self.system_extensions_lifecycle_mounts.clone(),
            );
        }
        // Test-support-only overrides (empty in production, see the config
        // field doc-comment): the factory bakes mounts in at construction, so
        // this is the only seam that can reach per-capability test mounts.
        for (capability_id, mounts) in &self.capability_execution_mount_overrides {
            factory =
                factory.with_capability_execution_mount(capability_id.clone(), mounts.clone());
        }
        let port = factory.for_run_context(self.run_context.clone());
        let mut synthetic_capabilities = match &self.skill_activation_source {
            Some(skill_activation_source) => {
                vec![skill_activation_capability(Arc::clone(
                    skill_activation_source,
                ))?]
            }
            None => Vec::new(),
        };
        synthetic_capabilities.push(project_create_capability(
            Arc::clone(&self.project_service),
            self.fallback_user_id.clone(),
        )?);
        synthetic_capabilities.push(result_read_capability(
            Arc::clone(&self.thread_service),
            self.fallback_user_id.clone(),
        )?);
        // Read-only search of the acting user's own past chats.
        synthetic_capabilities.push(
            ironclaw_assistant::orchestration::history_search_capability(
                Arc::clone(&self.thread_service),
                self.orchestrator.clone(),
                self.fallback_user_id.clone(),
            )?,
        );
        if let Some(outbound_preferences_service) = &self.outbound_preferences_service {
            synthetic_capabilities.extend(outbound_delivery_capabilities(
                Arc::clone(outbound_preferences_service),
                self.fallback_user_id.clone(),
            )?);
        }
        if let Some(engine) = &self.orchestrator {
            synthetic_capabilities.extend(
                ironclaw_assistant::orchestration::orchestrator_or_nova_capabilities(
                    Arc::clone(engine),
                    self.nova_surface.as_ref(),
                    &self.run_context.thread_id,
                    self.fallback_user_id.clone(),
                    admission_policy.is_unattended(),
                )
                .await?,
            );
        }
        if let (Some(engine), Some(plugins)) = (&self.orchestrator, on_demand_plugins) {
            // A run nobody can approve for may search but not load.
            let plugins = if self.surface_policy.include_requires_approval {
                plugins
            } else {
                plugins.search_only()
            };
            synthetic_capabilities.push(ironclaw_assistant::orchestration::plugins_capability(
                Arc::clone(engine),
                plugins,
            )?);
        }
        if let Some(supermemory) = supermemory {
            synthetic_capabilities.extend(
                ironclaw_assistant::supermemory::supermemory_capabilities(
                    Arc::clone(supermemory),
                    self.fallback_user_id.clone(),
                )?,
            );
        }
        if let Some(computer_use) = &self.computer_use {
            synthetic_capabilities.extend(
                ironclaw_assistant::computer_use::computer_use_capabilities(
                    Arc::clone(computer_use),
                    self.fallback_user_id.clone(),
                )?,
            );
        }
        let suppressed_scheduled_run = self
            .run_context
            .product_context
            .as_ref()
            .filter(|context| {
                context.origin == ironclaw_host_api::turn::TurnOriginKind::ScheduledTrigger
            })
            .and_then(|context| context.execution_policy.as_ref())
            .is_some_and(|policy| {
                policy.result_delivery
                    == ironclaw_host_api::execution_policy::ResultDeliveryPolicy::SuppressWhenNothingToReport
            });
        if suppressed_scheduled_run {
            synthetic_capabilities.push(ironclaw_loop_host::nothing_to_report_result_capability()?);
        }
        synthetic_capabilities.retain(|capability| capability.admitted_by(&admission_policy));
        let port = wrap_synthetic_capabilities(
            port,
            synthetic_capabilities,
            self.run_context.clone(),
            self.fallback_user_id.clone(),
            Arc::clone(&self.input_resolver),
            Arc::clone(&self.result_writer),
            // Synthetic capabilities bypass the inner port's input hook, so the
            // wrapper needs the observer to emit `on_capability_input` itself.
            self.trajectory_observer
                .clone()
                .map(crate::observability::trajectory_observer::as_capability_observer),
            // Every mutating synthetic passes this gate before its handler runs.
            Arc::new(SyntheticApprovalGate::new(
                SyntheticApprovalStores {
                    approval_requests: Arc::clone(&self.approval_requests),
                    capability_leases: Arc::clone(&self.capability_leases),
                    approval_settings: Arc::clone(&self.approval_settings),
                    replay_payload_store: Arc::clone(&self.replay_payload_store),
                    gate_record_store: Arc::clone(&self.gate_record_store),
                },
                ironclaw_assistant::outbound_delivery_synthetic_provider()
                    .map(ironclaw_host_api::scope::Principal::Extension)
                    .map_err(host_api_agent_loop_error)?,
                self.outbound_preference_write_requires_approval,
            )),
        )?;
        let port = wrap_surface_disclosure(port, &self.workspace_mounts);
        // Outermost: external (client-supplied) tools see the full resolved
        // surface (for shadow-rejection) and park instead of executing.
        // A WebUI run is also offered the native `ask_user` question tool,
        // which parks on the same external-tool gate.
        let catalog = ironclaw_assistant::native_questions::offer_ask_user(
            Arc::clone(&self.external_tool_catalog),
            self.run_context
                .product_context
                .as_ref()
                .map(|context| context.origin),
        );
        Ok(wrap_external_tools(
            port,
            self.run_context.clone(),
            Arc::clone(&self.input_resolver),
            Arc::clone(&self.result_writer),
            catalog,
        ))
    }

    async fn refresh_with_surface(
        &self,
        request: VisibleCapabilityRequest,
    ) -> Result<(Arc<dyn LoopCapabilityPort>, VisibleCapabilitySurface), AgentLoopHostError> {
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        let port = Box::pin(self.build_inner()).await?;
        let surface = Box::pin(port.visible_capabilities(request)).await?;
        Ok((port, surface))
    }

    fn current_port(&self) -> Result<Arc<dyn LoopCapabilityPort>, AgentLoopHostError> {
        self.current
            .lock()
            .map_err(|_| capability_io_error())?
            .clone()
            .ok_or_else(|| {
                AgentLoopHostError::new(
                    AgentLoopHostErrorKind::StaleSurface,
                    "capability surface is unavailable",
                )
            })
    }

    fn replace_current(&self, port: Arc<dyn LoopCapabilityPort>) -> Result<(), AgentLoopHostError> {
        *self.current.lock().map_err(|_| capability_io_error())? = Some(port);
        Ok(())
    }

    async fn refresh_current(
        &self,
        request: VisibleCapabilityRequest,
    ) -> Result<(Arc<dyn LoopCapabilityPort>, VisibleCapabilitySurface), AgentLoopHostError> {
        let _guard = self.refresh_lock.lock().await;
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        let (port, surface) = Box::pin(self.refresh_with_surface(request)).await?;
        self.replace_current(port.clone())?;
        Ok((port, surface))
    }

    async fn current_or_refresh(&self) -> Result<Arc<dyn LoopCapabilityPort>, AgentLoopHostError> {
        match self.current_port() {
            Ok(port) => Ok(port),
            Err(error) if error.kind == AgentLoopHostErrorKind::StaleSurface => {
                let (port, _) = self.refresh_current(VisibleCapabilityRequest {}).await?;
                Ok(port)
            }
            Err(error) => Err(error),
        }
    }
}

#[async_trait::async_trait]
impl LoopCapabilityPort for RefreshingCapabilityPort {
    fn requires_ordered_batch_invocation(&self, invocations: &[LoopRequest]) -> bool {
        self.current_port().map_or(true, |port| {
            port.requires_ordered_batch_invocation(invocations)
        })
    }

    fn tool_definitions(&self) -> Result<Vec<ProviderToolDefinition>, AgentLoopHostError> {
        self.current_port()?.tool_definitions()
    }

    fn provider_tool_call_capability_ids(
        &self,
        tool_call: &ProviderToolCall,
    ) -> Result<ProviderToolCallCapabilityIds, AgentLoopHostError> {
        self.current_port()?
            .provider_tool_call_capability_ids(tool_call)
    }

    fn validate_provider_tool_call(
        &self,
        tool_call: &ProviderToolCall,
    ) -> Result<(), AgentLoopHostError> {
        self.current_port()?.validate_provider_tool_call(tool_call)
    }

    async fn register_provider_tool_call(
        &self,
        request: RegisterProviderToolCallRequest,
    ) -> Result<CapabilityCallCandidate, AgentLoopHostError> {
        let port = self.current_or_refresh().await?;
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        Box::pin(port.register_provider_tool_call(request)).await
    }

    async fn visible_capabilities(
        &self,
        request: VisibleCapabilityRequest,
    ) -> Result<VisibleCapabilitySurface, AgentLoopHostError> {
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        let (_, surface) = Box::pin(self.refresh_current(request)).await?;
        Ok(surface)
    }

    async fn invoke_capability(
        &self,
        request: LoopRequest,
    ) -> Result<Resolution, AgentLoopHostError> {
        let port = self.current_or_refresh().await?;
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        Box::pin(port.invoke_capability(request)).await
    }

    async fn invoke_capability_batch(
        &self,
        request: LoopRequestBatch,
    ) -> Result<ResolutionBatch, AgentLoopHostError> {
        let port = self.current_or_refresh().await?;
        // Chain-boxing: each port delegation is boxed so the stacked
        // decorator chain never compiles into a single oversized poll
        // frame (see reborn_integration_model_recovery stack-overflow).
        Box::pin(port.invoke_capability_batch(request)).await
    }
}

/// Test-support constructor (harness-port-seam P1 seam): assembles a
/// [`RefreshingCapabilityPortConfig`] from the harness's injectable
/// parts and drives the REAL [`create_refreshing_capability_port`]
/// above, so the harness exercises every wrap layer `build_inner` applies.
/// Parts the harness has no opinion on get the same no-op production types
/// the sole call site (`capability_host.rs`'s `create_capability_port`) passes -- never `capability_wiring`'s
/// `RebornServices`-entangled defaults. For tests only -- gated behind
/// `test-support`, ships zero bytes in production builds.
#[cfg(feature = "test-support")]
pub(crate) async fn create_refreshing_capability_port_for_test(
    parts: crate::test_support::RefreshingCapabilityPortTestParts,
) -> Result<Arc<dyn LoopCapabilityPort>, AgentLoopHostError> {
    let crate::test_support::RefreshingCapabilityPortTestParts {
        runtime,
        process_backend,
        run_context,
        surface_policy,
        fallback_user_id,
        workspace_mounts,
        skill_mounts,
        memory_mounts,
        system_extensions_lifecycle_mounts,
        input_resolver,
        result_writer,
        milestone_sink,
        skill_activation_source,
        project_service,
        thread_service,
        trajectory_observer,
        outbound_preferences_service,
        outbound_preference_write_requires_approval,
        tool_permission_overrides,
        auto_approve_settings,
        persistent_approval_policies,
        approval_requests,
        capability_leases,
        gate_record_store,
        replay_payload_store,
        capability_execution_mount_overrides,
        additional_provider_trust,
        capability_id_filter,
        extension_management,
        additional_capability_grants,
        extension_surface_override,
    } = parts;

    let policy = Arc::new(
        crate::builtin_capability_policy::builtin_capability_policy()
            .map_err(host_api_agent_loop_error)?
            .for_process_backend(process_backend)
            .map_err(host_api_agent_loop_error)?,
    );
    let approval_settings: Arc<dyn ApprovalSettingsProvider> = Arc::new(
        crate::capability_authorization::StoreApprovalSettingsProvider::new(
            tool_permission_overrides,
            auto_approve_settings,
            persistent_approval_policies,
        ),
    );
    // Recover the crate-private `ComposedSelectableSkillContextSource` from
    // the opaque `SkillActivationTestSource` handle the harness passed in
    // (see the field's doc-comment on `RefreshingCapabilityPortTestParts`).
    let skill_activation_source = skill_activation_source.map(|handle| handle.activation_source());

    create_refreshing_capability_port(RefreshingCapabilityPortConfig {
        runtime,
        run_context,
        surface_policy: Arc::new(surface_policy),
        fallback_user_id,
        policy,
        workspace_mounts,
        skill_mounts,
        memory_mounts,
        system_extensions_lifecycle_mounts,
        extension_surface_source: match extension_surface_override {
            Some(surface) => ExtensionCapabilitySurfaceSource::from_surface(surface),
            None => ExtensionCapabilitySurfaceSource::new(
                extension_management.map(|handle| handle.extension_management()),
            ),
        },
        input_resolver,
        result_writer,
        milestone_sink,
        skill_activation_source,
        project_service,
        thread_service,
        trajectory_observer,
        outbound_preferences_service,
        orchestrator: None,
        nova_surface: None,
        extension_registry: Arc::new(SharedExtensionRegistry::new(
            ironclaw_extension_registry::ExtensionRegistry::new(),
        )),
        supermemory: None,
        computer_use: None,
        outbound_preference_write_requires_approval,
        approval_settings,
        approval_requests,
        capability_leases,
        gate_record_store,
        replay_payload_store,
        external_tool_catalog: Arc::new(ironclaw_turns::InMemoryExternalToolCatalog::new()),
        capability_execution_mount_overrides,
        additional_provider_trust,
        capability_id_filter,
        unavailable_capability_ids: HashSet::new(),
        additional_capability_grants,
    })
    .await
}
