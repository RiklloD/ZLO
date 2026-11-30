//! Boot stage 4, triggers: migrate stored delivery targets, resolve the
//! fire-time authorizer, install the triggered-run delivery hook, and start
//! the trigger poller.

use super::*;

use super::stage_substrate::Stage1SubstrateBundle;

pub(super) struct TriggerPollerWiring<'a> {
    pub(super) sub: &'a Stage1SubstrateBundle,
    pub(super) turn_coordinator: &'a Arc<dyn TurnCoordinator>,
    pub(super) outbound_delivery_target_registry: &'a MutableOutboundDeliveryTargetRegistry,
    pub(super) channel_host_assembly:
        Option<&'a Arc<ironclaw_extension_host::channel_host::GenericChannelHostAssembly>>,
    pub(super) channel_workflow_factory:
        Option<&'a Arc<ironclaw_assistant::RebornChannelWorkflowFactory>>,
}

/// The poller handle, and the pairing service its conversation services
/// built (held by the runtime for test harnesses only).
pub(super) type StartedTriggerPoller = (
    Option<TriggerPollerRuntimeHandle>,
    Option<Arc<dyn ironclaw_conversations::ConversationActorPairingService>>,
);

pub(super) async fn start_trigger_poller(
    input: &mut RebornRuntimeInput,
    wiring: TriggerPollerWiring<'_>,
) -> Result<StartedTriggerPoller, RebornRuntimeError> {
    if !input.trigger_poller.enabled {
        return Ok((None, None));
    }
    let sub = wiring.sub;
    let services = &sub.services;
    let parts = &sub.parts;
    let thread_scope = &sub.thread_scope;
    // Forward-migrate pre-removal routines that still carry a stored delivery
    // target: rewrite the route into the routine's prompt (the only place a
    // fire can still act on it) and clear the field. Runs immediately before
    // an enabled poller starts. Target metadata enriches the prompt when its
    // registry is available; the durable target id remains actionable without
    // it. Idempotent, so every later enabled boot is a no-op.
    ironclaw_assistant::trigger_delivery_migration::migrate_trigger_delivery_targets_at_boot(
        parts.trigger_repository.as_ref(),
        Some(wiring.outbound_delivery_target_registry),
        &thread_scope.tenant_id,
    )
    .await
    .map_err(|error| RebornRuntimeError::MalformedConfig {
        reason: format!("stored trigger delivery-target migration failed: {error}"),
    })?;

    // Fire-time authorizer: an explicit override wins (tests/advanced),
    // otherwise build one from the deployment's `TriggerFireAccessPolicy`
    // (arch-simplification §4.4 — the former `local_trigger_access` store is
    // now a config value, not a per-deployment store type). Grants are
    // OR-combined, preserving the union the single store expressed.
    let mut grant_checkers: Vec<Arc<dyn TriggerFireAccessChecker>> = Vec::new();
    for grant in input.trigger_fire_access.grants() {
        match grant {
            TriggerFireAccessGrant::StaticOwner {
                owner,
                agent,
                project,
            } => grant_checkers.push(Arc::new(StaticOwnerTriggerFireChecker::new(
                thread_scope.tenant_id.clone(),
                owner.clone(),
                agent.clone(),
                project.clone(),
            ))),
            TriggerFireAccessGrant::TenantMembership { agent, project } => {
                // Membership is resolved against the canonical identity
                // directory the SSO login path populates — the same store
                // `reborn_user_directory` opens, built from the same
                // configured scoped filesystem that backs the final runtime.
                let directory = poller_user_directory(
                    Arc::clone(&parts.scoped_filesystem),
                    &thread_scope.tenant_id,
                    &sub.actor_user_id,
                    &thread_scope.agent_id,
                    thread_scope.project_id.as_ref(),
                );
                grant_checkers.push(Arc::new(IdentityMembershipTriggerFireChecker::new(
                    directory,
                    thread_scope.tenant_id.clone(),
                    agent.clone(),
                    project.clone(),
                )));
            }
        }
    }
    let policy_checker = if grant_checkers.len() <= 1 {
        grant_checkers.into_iter().next()
    } else {
        Some(Arc::new(CompositeTriggerFireChecker::new(grant_checkers)) as _)
    };
    let effective_checker = input.trigger_fire_access_checker.clone().or(policy_checker);
    let trigger_poller = std::mem::take(&mut input.trigger_poller);
    validate_trigger_poller_authorization(&trigger_poller, effective_checker.as_ref())?;
    let conversation_services = match parts.trigger_conversation_services.clone() {
        Some(conversation_services) => conversation_services,
        None => RebornFilesystemConversationServices::new(Arc::clone(&parts.scoped_filesystem))
            .await
            .map_err(|error| RebornRuntimeError::InvalidArgument {
                reason: format!("trigger conversation services unavailable: {error}"),
            })?,
    };
    let poller_services = build_trigger_poller_services(
        conversation_services,
        Arc::clone(wiring.turn_coordinator),
        Arc::clone(&parts.thread_service),
        trigger_poller.authorizer,
        effective_checker,
        thread_scope.tenant_id.clone(),
        sub.identity.agent_id.clone(),
    )?;
    let conversation_pairing = Some(Arc::clone(&poller_services.pairing_service));
    let hook_slot = Arc::clone(&poller_services.post_submit_hook_slot);
    // Install the settlement hook before the poller task can observe a due
    // fire. `tokio::spawn` may schedule on another runtime worker immediately,
    // so late binding after `spawn_trigger_poller` creates a startup race.
    // ONE background-run notifier for every channel extension, built by the
    // SAME product-side workflow factory the channel host graphs are built by
    // (§12.11 D-A). It decodes each stored notification target through the
    // assembly's LIVE codec view, so a channel activated after boot still
    // decodes its own targets. Channel egress stays optional.
    let notifier = match (wiring.channel_host_assembly, wiring.channel_workflow_factory) {
        (Some(assembly), Some(workflow_factory)) => workflow_factory.background_run_notifier(
            Arc::new(
                ironclaw_extension_host::channel_triggered_delivery::AssemblyPreferenceTargetCodecs::new(
                    Arc::clone(assembly),
                ),
            ),
        ),
        _ => None,
    };
    // Inbox publication must not depend on channel-host assembly. The durable
    // store is a core runtime service, so install this publisher even in
    // web-only/custom deployments with no channel egress.
    let pre_submit_failure_notifier = ironclaw_assistant::PreSubmitFailureInboxNotifier::new(
        Arc::clone(&services.notification_inbox),
    );
    let generic_trigger_hook = Arc::new(
        ironclaw_extension_host::channel_triggered_delivery::GenericTriggeredRunDeliveryHook::new(
            notifier,
            Some(Arc::new(pre_submit_failure_notifier) as _),
            Arc::clone(&services.triggered_run_delivery),
        ),
    );
    if hook_slot.set(generic_trigger_hook).is_err() {
        tracing::debug!(
            "generic triggered-run delivery hook slot was already occupied; keeping the first hook"
        );
    }
    let handle = spawn_trigger_poller(
        trigger_poller,
        TriggerPollerCompositionDeps {
            repository: Arc::clone(&parts.trigger_repository),
            materializer: poller_services.materializer,
            trusted_submitter: poller_services.trusted_submitter,
            active_run_lookup: build_trigger_active_run_lookup(parts.processes.lifecycle()),
            manual_fire_runner: Arc::clone(&services.trigger_manual_fire_runner),
            post_submit_hook_slot: hook_slot,
        },
    )
    .map_err(|error| RebornRuntimeError::InvalidArgument {
        reason: format!("trigger poller could not be started: {error}"),
    })?;
    Ok((handle, conversation_pairing))
}
