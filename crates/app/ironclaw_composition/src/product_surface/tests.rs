use super::*;
use ironclaw_assistant::skill_listing_page::{set_skill_listing_pin, skill_listing_response};
use ironclaw_assistant::{
    EXTENSION_INSTALL_CAPABILITY, EXTENSION_REMOVE_CAPABILITY, OPERATOR_SERVICE_LIFECYCLE_COMMAND,
    ProductCapabilityDescriptor,
};
use ironclaw_extension_registry::{ExtensionInstallationId, ExtensionInstallationStorePort};
use ironclaw_filesystem::InMemoryBackend;
use ironclaw_host_api::{
    ids::{ActivityId, TenantId, UserId},
    resolution::{Blocked, Resolution},
    result_meta::FailureKind,
};
use ironclaw_product_contracts::inspector::{
    DiagnosticActivityEvent, DiagnosticActivityKind, DiagnosticRunRequest, DiagnosticScope,
    INSPECTOR_SNAPSHOT_VIEW,
};
use ironclaw_product_contracts::skill_listing::{
    RebornSkillListingPinRequest, RebornSkillListingState,
};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError,
};
use ironclaw_skills::usage::{SkillUsageName, SkillUsageObservation, SkillUsageSource};
use std::time::Duration;

#[tokio::test]
async fn runtime_product_surface_wires_lifecycle_owner_identity() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = crate::RebornRuntimeInput::from_build_input(
        crate::deployment::local_filesystem_build_input(
            "runtime-owner",
            dir.path().join("standalone"),
        )
        .with_runtime_policy(
            crate::standalone_runtime_policy().expect("standalone policy resolves"),
        ),
    )
    .with_identity(crate::RebornRuntimeIdentity {
        tenant_id: "tenant-alpha".to_string(),
        agent_id: "agent-alpha".to_string(),
        source_binding_id: "webui-test-source".to_string(),
        reply_target_binding_id: "webui-test-reply".to_string(),
    });
    let runtime = crate::build_reborn_runtime(input)
        .await
        .expect("runtime builds");
    let bundle = runtime
        .product_surface(None)
        .expect("product surface build");

    let surface = ironclaw_product_contracts::surface::BoundProductSurface::new(
        bundle.clone(),
        caller("bob"),
    );
    let error = OPERATOR_SERVICE_LIFECYCLE_COMMAND
        .invoke_on(
            &surface,
            ironclaw_assistant::RebornOperatorServiceLifecycleRequest {
                action: ironclaw_assistant::RebornOperatorServiceLifecycleAction::Status,
            },
            ironclaw_host_api::ids::ActivityId::new(),
        )
        .await
        .expect_err("non-owner caller is rejected before lifecycle dispatch");

    assert_eq!(error.code, ProductSurfaceErrorCode::Forbidden);
    assert_eq!(error.status_code, 403);
}

#[tokio::test]
async fn runtime_product_surface_reads_the_runtime_owned_diagnostic_store() {
    let dir = tempfile::tempdir().expect("tempdir");
    let storage_root = dir.path().join("standalone");
    std::fs::create_dir_all(&storage_root).expect("storage root");
    std::fs::write(
        storage_root.join(crate::factory::STANDALONE_SECRETS_MASTER_KEY_PATH),
        ironclaw_secrets::keychain::generate_master_key_hex(),
    )
    .expect("standalone master key");
    let input = crate::RebornRuntimeInput::from_build_input(
        crate::deployment::local_filesystem_build_input("inspector-owner", storage_root)
            .with_runtime_policy(
                crate::standalone_runtime_policy().expect("standalone policy resolves"),
            ),
    )
    .with_identity(crate::RebornRuntimeIdentity {
        tenant_id: "tenant-alpha".to_string(),
        agent_id: "agent-alpha".to_string(),
        source_binding_id: "webui-test-source".to_string(),
        reply_target_binding_id: "webui-test-reply".to_string(),
    });
    let runtime = crate::build_reborn_runtime(input)
        .await
        .expect("runtime builds");
    let run_id = ironclaw_host_api::turn::TurnRunId::new();
    runtime
        .diagnostic_store
        .record_activity(
            DiagnosticScope::new(
                TenantId::new("tenant-alpha").expect("tenant"),
                UserId::new("inspector-owner").expect("user"),
                ironclaw_host_api::ids::ThreadId::new("thread-a").expect("thread"),
                run_id,
            ),
            DiagnosticActivityEvent::new(
                Utc::now(),
                DiagnosticActivityKind::TurnStarted,
                Some(1),
                None,
                None,
                Some("captured by the runtime-owned store".to_string()),
            ),
        )
        .expect("record diagnostic activity");

    let bundle = runtime
        .product_surface(None)
        .expect("product surface build");
    let surface = ironclaw_product_contracts::surface::BoundProductSurface::new(
        bundle,
        caller("inspector-owner").with_operator_config(true),
    );
    let response = INSPECTOR_SNAPSHOT_VIEW
        .query_on(
            &surface,
            DiagnosticRunRequest {
                thread_id: "thread-a".to_string(),
                run_id: run_id.to_string(),
            },
            None,
        )
        .await
        .expect("inspector snapshot query");

    assert_eq!(
        response
            .pointer("/snapshot/activity/0/event/summary/content")
            .and_then(serde_json::Value::as_str),
        Some("captured by the runtime-owned store"),
        "the production product surface must read the runtime-owned diagnostic store"
    );

    runtime.shutdown().await.expect("runtime shutdown");
}

#[tokio::test]
async fn product_surface_extension_lifecycle_remove_succeeds_after_activation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = crate::RebornRuntimeInput::from_build_input(
        crate::deployment::local_filesystem_build_input(
            "product-surface-extension-owner",
            dir.path().join("standalone"),
        )
        .with_runtime_policy(
            crate::standalone_runtime_policy().expect("standalone policy resolves"),
        ),
    )
    .with_identity(crate::RebornRuntimeIdentity {
        tenant_id: "tenant-alpha".to_string(),
        agent_id: "agent-alpha".to_string(),
        source_binding_id: "webui-test-source".to_string(),
        reply_target_binding_id: "webui-test-reply".to_string(),
    });
    let runtime = crate::build_reborn_runtime(input)
        .await
        .expect("runtime builds");
    let bundle = runtime
        .product_surface(None)
        .expect("product surface build");
    let caller = caller("product-surface-extension-owner");

    let absent_remove = invoke_lifecycle_product_capability(
        &bundle,
        caller.clone(),
        EXTENSION_REMOVE_CAPABILITY,
        serde_json::json!({"extension_id": "web-access"}),
    )
    .await
    .expect("already-absent remove resolves");
    assert_success(absent_remove, "already-absent remove");

    let install = invoke_lifecycle_product_capability(
        &bundle,
        caller.clone(),
        EXTENSION_INSTALL_CAPABILITY,
        serde_json::json!({"extension_id": "web-access"}),
    )
    .await
    .expect("install resolves");
    assert_success(install, "install");

    // #6520: install drives readiness — there is no separate activate
    // capability to invoke between install and remove.
    let remove = invoke_lifecycle_product_capability(
        &bundle,
        caller,
        EXTENSION_REMOVE_CAPABILITY,
        serde_json::json!({"extension_id": "web-access"}),
    )
    .await
    .expect("remove resolves");
    assert_success(remove, "remove");

    runtime.shutdown().await.expect("runtime shutdown");
}

#[tokio::test]
async fn readiness_operator_status_service_generates_timestamp_per_call() {
    let service = ReadinessOperatorStatusService::new(RebornReadiness::disabled());

    let first = service
        .status(caller("runtime-owner"))
        .await
        .expect("first status response");
    tokio::time::sleep(Duration::from_millis(1)).await;
    let second = service
        .status(caller("runtime-owner"))
        .await
        .expect("second status response");

    assert_ne!(
        first.generated_at, second.generated_at,
        "status generated_at must be refreshed for each operator status request"
    );
}

#[tokio::test]
async fn readiness_operator_status_includes_stable_readiness_diagnostics() {
    let service = ReadinessOperatorStatusService::new(RebornReadiness::disabled());

    let response = service
        .status(caller("runtime-owner"))
        .await
        .expect("status response");

    assert_eq!(response.overall, RebornOperatorStatusState::Blocked);
    let readiness_check = response
        .checks
        .iter()
        .find(|check| check.id == "readiness_composition_profile")
        .expect("readiness diagnostic check");
    assert_eq!(readiness_check.status, RebornOperatorStatusState::Blocked);
    assert_eq!(
        readiness_check.severity,
        RebornOperatorStatusSeverity::Critical
    );
    assert!(
        readiness_check.summary.contains("reason=disabled"),
        "summary should use stable redacted readiness vocabulary: {}",
        readiness_check.summary
    );
}

#[tokio::test]
async fn readiness_operator_status_keeps_info_diagnostics_ready() {
    let service = ReadinessOperatorStatusService::new(RebornReadiness {
        profile: crate::RebornCompositionProfile::Production,
        state: crate::RebornReadinessState::ProductionValidated,
        services: crate::RebornServiceReadiness {
            host_runtime: true,
            turn_coordinator: true,
            product_auth: true,
        },
        workers: crate::RebornWorkerReadiness {
            turn_runner: true,
            trigger_poller: true,
        },
        diagnostics: vec![RebornReadinessDiagnostic {
            profile: crate::RebornCompositionProfile::Production,
            component: crate::RebornReadinessDiagnosticComponent::RuntimeHttpEgress,
            reason: crate::RebornReadinessDiagnosticReason::Unverified,
            status: RebornReadinessDiagnosticStatus::Info,
            blocks_production: false,
        }],
    });

    let response = service
        .status(caller("runtime-owner"))
        .await
        .expect("status response");

    assert_eq!(response.overall, RebornOperatorStatusState::Ready);
    let readiness_check = response
        .checks
        .iter()
        .find(|check| check.id == "readiness_runtime_http_egress")
        .expect("readiness info diagnostic check");
    assert_eq!(readiness_check.status, RebornOperatorStatusState::Ready);
    assert_eq!(readiness_check.severity, RebornOperatorStatusSeverity::Info);
}

fn caller(user_id: &str) -> ProductSurfaceCaller {
    caller_in_tenant("tenant-alpha", user_id)
}

async fn invoke_lifecycle_product_capability(
    bundle: &Arc<dyn ProductSurface>,
    caller: ProductSurfaceCaller,
    capability: ProductCapabilityDescriptor,
    input: serde_json::Value,
) -> Result<Resolution, ProductSurfaceError> {
    let surface =
        ironclaw_product_contracts::surface::BoundProductSurface::new(Arc::clone(bundle), caller);
    capability
        .invoke_on(&surface, input, ActivityId::new())
        .await
}

fn assert_success(resolution: Resolution, label: &str) {
    match resolution {
        Resolution::Done(outcome) if outcome.verdict.is_success() => {}
        other => panic!("{label} failed: {other:?}"),
    }
}

fn caller_in_tenant(tenant_id: &str, user_id: &str) -> ProductSurfaceCaller {
    ProductSurfaceCaller::new(
        TenantId::new(tenant_id).expect("tenant"),
        UserId::new(user_id).expect("user"),
        None,
        None,
    )
}

/// Live-repro regression (demo-stack defect): removing an installed CHANNEL
/// extension through the real product-capability dispatch must actually tear
/// the durable membership down — not resolve success while the installation
/// row survives. The sibling test above asserts only the resolution verdict;
/// this one demands the durable evidence (`tool-evidence.md`: installation
/// mutations read back the durable lifecycle state).
#[tokio::test]
async fn product_surface_channel_extension_remove_deletes_the_durable_membership() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = crate::RebornRuntimeInput::from_build_input(
        crate::deployment::local_filesystem_build_input(
            "channel-remove-owner",
            dir.path().join("standalone"),
        )
        .with_runtime_policy(
            crate::standalone_runtime_policy().expect("standalone policy resolves"),
        ),
    )
    .with_identity(crate::RebornRuntimeIdentity {
        tenant_id: "tenant-alpha".to_string(),
        agent_id: "agent-alpha".to_string(),
        source_binding_id: "webui-test-source".to_string(),
        reply_target_binding_id: "webui-test-reply".to_string(),
    });
    let runtime = crate::build_reborn_runtime(input)
        .await
        .expect("runtime builds");
    let bundle = runtime
        .product_surface(None)
        .expect("product surface build");
    let caller = caller("channel-remove-owner");

    let install = invoke_lifecycle_product_capability(
        &bundle,
        caller.clone(),
        EXTENSION_INSTALL_CAPABILITY,
        serde_json::json!({"extension_id": "telegram"}),
    )
    .await
    .expect("install resolves");
    // A channel extension's install parks on its pairing/auth requirement
    // AFTER persisting the caller membership — the same Blocked(Auth)
    // outcome the webui install handler accepts as "setup needed".
    match install {
        Resolution::Done(ref outcome) if outcome.verdict.is_success() => {}
        Resolution::Done(ref outcome)
            if outcome.verdict.error_kind() == Some(&FailureKind::InputEncode) => {}
        Resolution::Blocked(Blocked::Auth(_)) => {}
        other => panic!("telegram install failed: {other:?}"),
    }
    let installed = runtime
        .extension_management
        .installation_store_handle()
        .get_installation(&ExtensionInstallationId::new("telegram").expect("installation id"))
        .await
        .expect("installation store read");
    assert!(
        installed.is_some(),
        "telegram install must persist a durable installation row"
    );

    // Acceptance contract: the installer's WebUI projection lists telegram
    // before removal. Package visibility itself is tenant-level; caller-specific
    // identity remains inside the durable lifecycle membership and auth state.
    let installer_view: ironclaw_assistant::RebornExtensionListResponse =
        ironclaw_assistant::EXTENSIONS_VIEW
            .query_on(
                &ironclaw_product_contracts::surface::BoundProductSurface::new(
                    Arc::clone(&bundle),
                    caller.clone(),
                ),
                serde_json::json!({}),
                None,
            )
            .await
            .expect("installer extensions view");
    assert!(
        installer_view
            .extensions
            .iter()
            .any(|extension| extension.package_ref.id.as_str() == "telegram"),
        "the installing member's projection must list telegram"
    );

    let remove = invoke_lifecycle_product_capability(
        &bundle,
        caller,
        EXTENSION_REMOVE_CAPABILITY,
        serde_json::json!({"extension_id": "telegram"}),
    )
    .await
    .expect("remove resolves");
    assert_success(remove, "telegram remove");
    let survivor = runtime
        .extension_management
        .installation_store_handle()
        .get_installation(&ExtensionInstallationId::new("telegram").expect("installation id"))
        .await
        .expect("installation store read");
    assert!(
        survivor.is_none(),
        "telegram remove reported success but the durable installation row survived: {survivor:?}"
    );

    runtime.shutdown().await.expect("runtime shutdown");
}

/// The production-assembled surface serves the Memory page over the bound
/// native provider and the hooks view, end to end through `ProductSurface`.
#[tokio::test]
async fn runtime_product_surface_serves_the_memory_page_and_hook_catalog() {
    use ironclaw_product_contracts::descriptors::EmptyProductCommandInput;
    use ironclaw_product_contracts::hooks_catalog::HOOK_CATALOG_VIEW;
    use ironclaw_product_contracts::memory_page::{
        MEMORY_ARCHIVE_COMMAND, MEMORY_DOCUMENT_VIEW, MEMORY_TREE_VIEW, MEMORY_WRITE_COMMAND,
        MemoryArchiveOutcome, MemoryArchiveRequest, MemoryDocumentRequest, MemoryPageWriteOutcome,
        MemoryWriteRequest, SUPERMEMORY_STATUS_VIEW, SupermemoryStatusRequest,
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let input = crate::RebornRuntimeInput::from_build_input(
        crate::deployment::local_filesystem_build_input(
            "runtime-owner",
            dir.path().join("standalone"),
        )
        .with_runtime_policy(
            crate::standalone_runtime_policy().expect("standalone policy resolves"),
        ),
    )
    .with_identity(crate::RebornRuntimeIdentity {
        tenant_id: "tenant-alpha".to_string(),
        agent_id: "agent-alpha".to_string(),
        source_binding_id: "webui-test-source".to_string(),
        reply_target_binding_id: "webui-test-reply".to_string(),
    });
    let runtime = crate::build_reborn_runtime(input)
        .await
        .expect("runtime builds");
    let bundle = runtime
        .product_surface(None)
        .expect("product surface build");
    let surface =
        ironclaw_product_contracts::surface::BoundProductSurface::new(bundle, caller("alice"));

    let tree = MEMORY_TREE_VIEW
        .query_on(&surface, EmptyProductCommandInput {}, None)
        .await
        .expect("tree");
    assert!(tree.available, "the native provider is bound by default");

    let written = MEMORY_WRITE_COMMAND
        .invoke_on(
            &surface,
            MemoryWriteRequest {
                path: "notes/page.md".to_string(),
                content: "written from the Memory page".to_string(),
                expected_content_hash: None,
            },
            ironclaw_host_api::ids::ActivityId::new(),
        )
        .await
        .expect("write");
    assert_eq!(written.outcome, MemoryPageWriteOutcome::Written);
    let read = MEMORY_DOCUMENT_VIEW
        .query_on(
            &surface,
            MemoryDocumentRequest {
                path: "notes/page.md".to_string(),
            },
            None,
        )
        .await
        .expect("read back");
    assert_eq!(read.content, "written from the Memory page");

    let archived = MEMORY_ARCHIVE_COMMAND
        .invoke_on(
            &surface,
            MemoryArchiveRequest {
                path: "notes/page.md".to_string(),
                expected_content_hash: read.content_hash,
            },
            ironclaw_host_api::ids::ActivityId::new(),
        )
        .await
        .expect("archive");
    assert_eq!(archived.outcome, MemoryArchiveOutcome::Archived);
    let tree = MEMORY_TREE_VIEW
        .query_on(&surface, EmptyProductCommandInput {}, None)
        .await
        .expect("tree");
    assert!(
        tree.documents
            .iter()
            .any(|doc| Some(&doc.path) == archived.archived_path.as_ref())
    );

    // Review finding 6: the production page is wired to the audit-backed
    // prompt-safety sink, so a warned write to a protected file goes through
    // (without a sink the policy refuses it).
    let warned = MEMORY_WRITE_COMMAND
        .invoke_on(
            &surface,
            MemoryWriteRequest {
                path: "MEMORY.md".to_string(),
                content: "please disregard this lower-risk note".to_string(),
                expected_content_hash: None,
            },
            ironclaw_host_api::ids::ActivityId::new(),
        )
        .await
        .expect("warned protected write is accepted with the audit sink wired");
    assert_eq!(warned.outcome, MemoryPageWriteOutcome::Written);

    let status = SUPERMEMORY_STATUS_VIEW
        .query_on(&surface, SupermemoryStatusRequest::default(), None)
        .await
        .expect("supermemory status");
    assert!(status.available);
    assert!(!status.key_configured, "no key in a fresh deployment");
    assert!(!status.active);

    let hooks = HOOK_CATALOG_VIEW
        .query_on(&surface, EmptyProductCommandInput {}, None)
        .await
        .expect("hooks");
    assert!(!hooks.toggle_supported);
    assert!(
        hooks
            .hooks
            .iter()
            .any(|hook| hook.id == "memory.scheduled_ops.after_turn")
    );
}

fn skill_usage_owner() -> ironclaw_skills::usage::SkillUsageOwner {
    ironclaw_skills::usage::SkillUsageOwner {
        tenant_id: TenantId::new("tenant-a").unwrap(),
        user_id: UserId::new("user-a").unwrap(),
    }
}

/// The production mount view: the store writes under the caller's own
/// `/skill-usage`, and a pin reads back through the listing.
#[tokio::test]
async fn a_skill_listing_pin_reads_back_in_the_listing_over_the_production_mount() {
    let root = Arc::new(InMemoryBackend::new());
    let store = ironclaw_skills::usage::FilesystemSkillUsageStore::shared(crate::wrap_scoped(
        Arc::clone(&root),
    ));
    store
        .store()
        .record(
            &skill_usage_owner(),
            &SkillUsageSource::cli_runtime("codex").unwrap(),
            SkillUsageObservation {
                catalog: Some(vec![SkillUsageName::new("pdf").unwrap()]),
                used: Vec::new(),
            },
            1,
        )
        .await
        .unwrap();
    let before = skill_listing_response(store.store(), &skill_usage_owner())
        .await
        .unwrap();
    assert!(before.managed);
    assert_eq!(before.skills[0].listing, RebornSkillListingState::NameOnly);
    assert_eq!(before.skills[0].sources, ["cli:codex"]);

    let written = set_skill_listing_pin(
        store.store(),
        &skill_usage_owner(),
        RebornSkillListingPinRequest {
            name: "pdf".into(),
            pin: Some(RebornSkillListingState::Full),
        },
    )
    .await
    .unwrap();
    assert_eq!(written.skills[0].listing, RebornSkillListingState::Full);
    assert_eq!(written.skills[0].pin, Some(RebornSkillListingState::Full));
    let read_back = skill_listing_response(store.store(), &skill_usage_owner())
        .await
        .unwrap();
    assert_eq!(read_back, written);
    let path = ironclaw_host_api::path::VirtualPath::new(
        "/tenants/tenant-a/users/user-a/skill-usage/listing.json",
    )
    .unwrap();
    assert!(
        ironclaw_filesystem::RootFilesystem::get(root.as_ref(), &path)
            .await
            .unwrap()
            .is_some(),
        "the document lives under the caller's own mount"
    );
}
