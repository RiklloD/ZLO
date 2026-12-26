//! Test-only helpers for the Reborn integration-test framework and budget E2E tests.
//!
//! Gated behind the `test-support` feature so production builds never pay the cost
//! of the mock gateway / introspection accessors. Each independent seam family
//! lives in its own submodule; this file is a thin re-export layer so the full
//! public surface is visible at a glance without wading through implementation
//! bodies:
//!
//! 1. [`budget_gateway`] — [`BudgetTestGateway`], [`FailingTestGateway`],
//!    [`ScriptedReply`] — scripted model responses with configurable token
//!    counts for `RebornRuntimeInput::with_model_gateway_override` tests.
//! 2. [`oauth_product_auth`] — [`ScriptedOAuthTokenEgress`],
//!    [`OAuthProductAuthTestBundle`], `build_oauth_product_auth_for_test`,
//!    `build_google_oauth_product_auth_for_test` — real store / real client /
//!    scripted HTTP egress for OAuth connect, refresh, and error-path tests.
//! 3. [`standalone_boot`] — `build_approval_gate_evidence_for_test`,
//!    `build_default_database_roots_for_test`,
//!    `mount_database_roots_for_test`,
//!    `build_secret_store_for_test` — mirror the production
//!    standalone boot sequence so the integration-test harness
//!    (`tests/support/reborn/`) drives the real standalone composition paths
//!    without duplicating the wiring logic.
//! 4. [`project_create`] — `project_create` synthetic-capability test support
//!    (E-PROJ seam).
//! 5. [`durable`] — extension-installation, approval-request, trigger,
//!    outbound-preferences, and approval-settings durable-store test support
//!    (E-DURABLE / C-DURABLE / W6-COLD-SPOTS / W5-WEBUI-API-1 seam).
//! 6. [`skill_activation`] — `skill_activate` synthetic-capability test
//!    support (E-SKILL seam).
//! 7. [`user_profile`] — `HostUserProfileSource` test support (E-PROFILE
//!    seam).
//! 8. [`trigger_materializer`] — `materialize_trigger_prompt_for_test`, the
//!    single production-owned trusted-trigger prompt materializer entry
//!    point for the integration-test harness (E-TRIGGERED-SUBMIT seam).
//! 9. [`trace_capture`] — `trace_capture_turn_event_sink_for_test`, the
//!    production `TraceCaptureTurnEventSink` factory for the integration-test
//!    harness (C-TRACECAP seam).
//! 10. [`automation`] — `standalone_automation_product_service_for_test`, the
//!     production `RebornAutomationProductService` constructor for the
//!     automations-cold-LIST scenario (W5-WEBUI-API-1 Enabler B.2), plus
//!     `standalone_trigger_active_run_lookup_for_test` (the raw
//!     `TriggerActiveRunLookup`, for wiring the `builtin.trigger_list`
//!     capability directly rather than through the service, #5886).
//! 11. [`projection`] — `build_product_event_stream_for_test`, a deliberately
//!     narrowed `ProjectionStream` (turn-lifecycle events only) for the SSE
//!     activity-stream scenario (W5-WEBUI-API-1 Enabler A).
//! 12. [`refreshing_capability_port`] — `create_refreshing_capability_port_for_test`,
//!     the production `create_refreshing_capability_port` factory
//!     (all wrap layers) driven with harness-injectable parts (harness-port-seam
//!     P1 seam).
//! 13. [`standalone_capability_io`] — `staged_capability_io_for_test`, the
//!     production `StagedCapabilityIo` constructor (`capability_wiring`'s
//!     `new_with_durable_previews` call), for durable tool-result projection
//!     coverage (issue #5838).
//! 14. [`result_read`] — `wrap_result_read_capability_for_test`, the
//!     production `result_read` synthetic-capability wrap, for the same
//!     durable tool-result projection coverage (issue #5838).
//! 15. [`channel_connection`] — [`ChannelConnectionTestBundle`],
//!     `build_channel_connection_for_test` — the REAL generic
//!     channel-connection service (§6.4) + OAuth-callback-shaped identity
//!     binding over a composed harness's own stores, late-bound into the
//!     same removal-cleanup slot production fills (C-SLACK-LIFECYCLE seam,
//!     issue #6105).
//! 16. [`session_channel`] — `with_test_authenticated_session_channel` — a
//!     neutral manifest-backed session channel for composition tests that must
//!     not link the concrete Web App package.

/// Leave reply publication unstarted at build, so an integration harness
/// whose runs execute on its own turn runtime can start the coordinator's
/// one publication lane itself with the kernel handles those runs actually
/// live in (`RebornHostBindings::start_reply_publication_at_build`).
/// Native memory's embedding port over `provider` — the exact adapter
/// production composition builds from `[embeddings]` — for harnesses that
/// assemble the memory tools themselves.
pub fn memory_embedder_for_test(
    provider: std::sync::Arc<dyn ironclaw_llm::embeddings::EmbeddingProvider>,
) -> Result<std::sync::Arc<dyn ironclaw_memory_native::MemoryEmbedder>, crate::RebornBuildError> {
    crate::embeddings::memory_embedder(provider)
}

/// The production `[embeddings]` → native-memory chain, for the integration
/// tier: `RebornHostBindings::with_embeddings_section` (registry resolution +
/// the real `OpenAiCompatibleEmbeddings` over the production network egress,
/// metered and budgeted)
/// → the operator key stored through `LlmKeyStore` into `operator_secrets`
/// → `bind_key_store` (and `bind_budget` when `budget` is set, as the
/// runtime's kernel stage does) → `memory_embedder` →
/// `ResolvedMemoryProvider::with_native_embedder` → the resolver's native
/// service over `filesystem` (what host-managed recall uses). Nothing is
/// substituted: the only test input is where the HTTP endpoint and secret
/// store live.
pub async fn semantic_native_memory_for_test(
    section: &ironclaw_config::EmbeddingsSection,
    operator_secrets: std::sync::Arc<
        dyn ironclaw_product_contracts::operator_secrets::OperatorSecretValueStore,
    >,
    api_key: secrecy::SecretString,
    filesystem: std::sync::Arc<dyn ironclaw_filesystem::RootFilesystem>,
    budget: Option<ironclaw_loop_host::EmbeddingBudget>,
) -> Result<std::sync::Arc<dyn ironclaw_memory::MemoryService>, crate::RebornBuildError> {
    let resolved =
        production_native_memory_chain(section, operator_secrets, api_key, budget).await?;
    resolved
        .resolver
        .resolve_provider(filesystem, None)
        .ok_or_else(|| crate::RebornBuildError::InvalidConfig {
            reason: "native memory did not resolve".to_string(),
        })
}

/// The filesystem `runtime`'s native memory lives on (`/memory/...`), for
/// seeding and reading back memory state.
pub fn memory_filesystem_for_test(
    runtime: &crate::RebornRuntime,
) -> std::sync::Arc<dyn ironclaw_filesystem::RootFilesystem> {
    runtime.extension_filesystem.clone()
}

/// Whether `runtime` started the background memory re-embed worker.
pub fn memory_reembed_background_started_for_test(runtime: &crate::RebornRuntime) -> bool {
    runtime
        .background_workers
        .names()
        .contains(&"memory_reembed_background")
}

/// Native memory's re-embed backfill over the same production `[embeddings]`
/// chain [`semantic_native_memory_for_test`] builds — the job the runtime
/// assembles from the resolver's native embedder (`runtime/assembly.rs`).
pub async fn memory_reembed_job_for_test(
    section: &ironclaw_config::EmbeddingsSection,
    operator_secrets: std::sync::Arc<
        dyn ironclaw_product_contracts::operator_secrets::OperatorSecretValueStore,
    >,
    api_key: secrecy::SecretString,
    filesystem: std::sync::Arc<dyn ironclaw_filesystem::RootFilesystem>,
) -> Result<ironclaw_memory_native::MemoryReembedJob, crate::RebornBuildError> {
    let resolved = production_native_memory_chain(section, operator_secrets, api_key, None).await?;
    let embedder = resolved.resolver.native_embedder().ok_or_else(|| {
        crate::RebornBuildError::InvalidConfig {
            reason: "the native binding has no embedder".to_string(),
        }
    })?;
    Ok(ironclaw_memory_native::MemoryReembedJob::new(
        filesystem, embedder,
    ))
}

async fn production_native_memory_chain(
    section: &ironclaw_config::EmbeddingsSection,
    operator_secrets: std::sync::Arc<
        dyn ironclaw_product_contracts::operator_secrets::OperatorSecretValueStore,
    >,
    api_key: secrecy::SecretString,
    budget: Option<ironclaw_loop_host::EmbeddingBudget>,
) -> Result<crate::memory_provider_factory::ResolvedMemoryProvider, crate::RebornBuildError> {
    let invalid = |reason: String| crate::RebornBuildError::InvalidConfig { reason };
    let bindings =
        crate::RebornHostBindings::disabled("test-owner").with_embeddings_section(section, None)?;
    let assembly = bindings
        .embeddings
        .clone()
        .ok_or_else(|| invalid("[embeddings] built no assembly".to_string()))?;
    let keys = ironclaw_operator::LlmKeyStore::new(operator_secrets);
    keys.put(&section.provider, api_key)
        .await
        .map_err(|error| invalid(format!("seed operator key: {error}")))?;
    assembly.assembly.bind_key_store(keys);
    if let Some(budget) = budget {
        assembly.budget.bind(budget);
    }
    let resolved = crate::resolve_memory_provider(
        None,
        &crate::MemoryProviderDeps::for_third_party(crate::Mem0ConnectionConfig::default()),
    )?
    .with_native_embedder(crate::embeddings::memory_embedder(
        assembly.assembly.provider(),
    )?);
    Ok(resolved)
}

pub fn defer_reply_publication_for_test(input: &mut crate::RebornRuntimeInput) {
    if let Some(services) = input.services.as_mut() {
        services.start_reply_publication_at_build = false;
    }
}

/// Build the production runtime and return the exact resource governor wired
/// into its capability path.
///
/// This mirrors [`crate::build_runtime`] while keeping the lower substrate
/// authority out of [`crate::RebornRuntime`]'s service-shaped public surface.
/// Integration tests use the returned governor only for post-transition
/// reservation read-back.
pub async fn build_runtime_with_resource_governor_for_test(
    input: crate::RebornRuntimeInput,
) -> Result<
    (
        crate::RebornRuntime,
        std::sync::Arc<dyn ironclaw_resources::ResourceGovernor>,
    ),
    crate::RebornRuntimeError,
> {
    crate::runtime::build_runtime_with_resource_governor(input).await
}

/// Test-support view of the production-composed background-delivery subsystem.
/// The runtime owns these handles in production; this function only exposes
/// them to caller-level composition tests without growing `RebornRuntime`'s
/// test-only field or method surface.
pub struct SubagentDeliveryTestParts {
    pub turn_tree_store: std::sync::Arc<dyn ironclaw_turns::AgentTurnSpawnTreeRuntimePort>,
    pub resolver: std::sync::Arc<
        ironclaw_turn_runner::subagent::await_edge::resolver::AwaitEdgeResolver<
            dyn ironclaw_threads::SessionThreadService,
        >,
    >,
    pub store: std::sync::Arc<ironclaw_turn_runner::subagent::await_edge::store::AwaitEdgeStore>,
    pub input_queue: std::sync::Arc<
        ironclaw_loop_host::FilesystemHostInputQueue<ironclaw_filesystem::CompositeRootFilesystem>,
    >,
}

pub async fn subagent_delivery_test_parts(
    runtime: &crate::RebornRuntime,
) -> SubagentDeliveryTestParts {
    crate::runtime::subagent_delivery_test_support::parts(runtime).await
}

mod automation;
mod budget_gateway;
mod capability_io;
#[cfg(feature = "test-support")]
#[path = "channel_connection_tests.rs"]
mod channel_connection;
mod durable;
mod libsql_host_bindings;
mod oauth_product_auth;
mod outbound_delivery;
mod project_create;
mod projection;
mod refreshing_capability_port;
mod result_read;
#[cfg(feature = "test-support")]
mod session_channel;
mod skill_activation;
mod standalone_boot;
mod trace_capture;
mod trigger_materializer;
mod user_profile;

#[cfg(feature = "test-support")]
pub use automation::{
    rebind_standalone_trigger_source_turn_state_for_test,
    standalone_automation_product_service_for_test, standalone_trigger_active_run_lookup_for_test,
};
pub use budget_gateway::{
    BudgetTestGateway, FailingTestGateway, ScriptedReply, assistant_reply_without_text_for_test,
};
#[cfg(feature = "test-support")]
pub use capability_io::{
    staged_capability_io_for_test, staged_capability_io_with_observer_for_test,
};
#[cfg(feature = "test-support")]
pub use channel_connection::{
    ChannelConnectionTestBundle, ChannelConnectionTestConfig, build_channel_connection_for_test,
};
#[cfg(feature = "test-support")]
pub use durable::{
    extension_management_for_test, open_standalone_extension_installation_store_for_test,
};
#[cfg(feature = "test-support")]
pub use durable::{
    open_standalone_approval_request_store_for_test,
    open_standalone_approval_settings_stores_for_test,
    open_standalone_outbound_preferences_store_for_test,
    open_standalone_trigger_repository_for_test,
};
pub use libsql_host_bindings::{
    libsql_host_bindings_for_test, libsql_host_bindings_from_runtime_for_test,
    libsql_host_bindings_with_resolved_secret_master_key_for_test,
};
pub use oauth_product_auth::build_google_oauth_product_auth_for_test;
pub use oauth_product_auth::build_oauth_product_auth_for_test_on_libsql;
pub use oauth_product_auth::build_oauth_product_auth_for_test_on_root;
pub use oauth_product_auth::{
    OAuthProductAuthTestBundle, ScriptedOAuthTokenEgress, build_oauth_product_auth_for_test,
    build_oauth_product_auth_with_identity_for_test,
    handle_oauth_callback_with_channel_identity_binding_for_test,
};
#[cfg(feature = "test-support")]
pub use outbound_delivery::{
    OUTBOUND_DELIVERY_TARGETS_LIST_CAPABILITY_ID, OUTBOUND_NOTIFICATION_CHANNELS_SET_CAPABILITY_ID,
};
#[cfg(feature = "test-support")]
pub use project_create::PROJECT_CREATE_CAPABILITY_ID;
#[cfg(feature = "test-support")]
pub use projection::{build_product_event_stream_for_test, runtime_event_sink_for_test};
#[cfg(feature = "test-support")]
pub use refreshing_capability_port::{
    ExtensionManagementTestHandle, RefreshingCapabilityPortTestParts,
    build_extension_management_for_test, create_refreshing_capability_port_for_test,
    scoped_workspace_mount_view_for_test,
};
#[cfg(feature = "test-support")]
pub use result_read::{RESULT_READ_CAPABILITY_ID, wrap_result_read_capability_for_test};
#[cfg(feature = "test-support")]
pub use session_channel::{TEST_SESSION_EXTENSION_ID, with_test_authenticated_session_channel};
#[cfg(feature = "test-support")]
pub use skill_activation::{
    SKILL_ACTIVATE_CAPABILITY_ID, SkillActivationTestSource, build_skill_context_source_for_test,
};
pub use standalone_boot::STANDALONE_DB_FILENAME;
pub use standalone_boot::build_secret_store_for_test;
#[cfg(feature = "test-support")]
pub use standalone_boot::{
    build_approval_gate_evidence_for_test, build_default_database_roots_for_test,
    mount_database_roots_for_test,
};
#[cfg(feature = "test-support")]
pub use trace_capture::{
    operator_metered_model_provider_for_test, operator_metered_runtime_event_sink_for_test,
    operator_metrics_turn_event_sink_for_test, trace_capture_turn_event_sink_for_test,
};
#[cfg(feature = "test-support")]
pub use trigger_materializer::materialize_trigger_prompt_for_test;
#[cfg(feature = "test-support")]
pub use user_profile::build_user_profile_source_for_test;

/// Expose the production skill mount views so a test can compare the read and write sides.
///
/// They must resolve `/skills` to the same tree. When they did not, `skill_install` wrote to the
/// database and discovery listed the host disk, and an agent-installed skill was invisible forever
/// (nearai/ironclaw#7168). Comparing the views directly is the cheapest guard that names the
/// divergence, and neither view is public outside this crate.
pub fn production_skill_management_mount_view_for_test(
    scope: &ironclaw_host_api::resource::ResourceScope,
) -> Result<ironclaw_host_api::mount::MountView, ironclaw_host_api::error::HostApiError> {
    crate::factory::production_backend_assembly::production_skill_management_mount_view(scope)
}

/// Read-side counterpart of [`production_skill_management_mount_view_for_test`].
pub fn production_skill_context_mount_view_for_test(
    scope: &ironclaw_host_api::resource::ResourceScope,
) -> Result<ironclaw_host_api::mount::MountView, ironclaw_host_api::error::HostApiError> {
    crate::factory::production_backend_assembly::production_skill_context_mount_view(scope)
}

/// The filesystem tools' mount view for a run, including the read-only skill paths.
///
/// Exposed so a test can pin that `read_file` can reach a SKILL.md and cannot write one.
pub fn capability_workspace_mounts_with_skills_for_test(
    workspace_mounts: ironclaw_host_api::mount::MountView,
    scope: &ironclaw_host_api::resource::ResourceScope,
) -> Result<ironclaw_host_api::mount::MountView, ironclaw_host_api::error::HostApiError> {
    crate::runtime::capability_host::with_read_only_skill_paths_for_test(workspace_mounts, scope)
}

/// Expose the production database composite so a test can assert what production actually mounts.
///
/// Used to pin that `/system/skills` is seeded with the bundled skills on the Postgres path, which
/// shipped empty.
pub fn production_database_root_filesystem_for_test<F>(
    backend: std::sync::Arc<F>,
    backend_id: &str,
) -> Result<std::sync::Arc<ironclaw_filesystem::CompositeRootFilesystem>, crate::RebornBuildError>
where
    F: ironclaw_filesystem::RootFilesystem + 'static,
{
    crate::filesystem_assembly::production_database_root_filesystem(backend, backend_id)
}

/// Read-side skill mounts for the local-dev / local-storage / hosted-single-tenant shapes.
///
/// A separate seam because those shapes take a different branch: they supply their own
/// `workspace_filesystems`, so they never reach the view above. That is how #7168 survived its first
/// fix — the fix landed on the branch only hosted multi-tenant Postgres takes, while local-dev kept
/// reading the host disk. Both readers need a parity guard against the same writer.
pub fn db_backed_skill_context_mount_view_for_test(
    scope: &ironclaw_host_api::resource::ResourceScope,
) -> Result<ironclaw_host_api::mount::MountView, ironclaw_host_api::error::HostApiError> {
    crate::runtime_mounts::db_backed_skill_context_mount_view(scope)
}
