//! Live installer tests: per-user visibility, consent pins, module pinning
//! and the settings failure policy.

use super::*;
// ---- live installer: per-user visibility, module pinning, failure policy ----

/// Installation owners for the live-installer tests (the production source is
/// the lifecycle manager's owner projection).
/// Owner rows plus consent decisions keyed by (extension id, user): `None`
/// admits every generation that carries a grant digest; `Some` admits a user
/// only for the digest they decided on.
pub(super) struct StaticOwners(
    std::collections::BTreeMap<
        ironclaw_host_api::ids::ExtensionId,
        ironclaw_extension_registry::InstallationOwner,
    >,
    Option<std::collections::BTreeMap<(String, String), String>>,
);

impl StaticOwners {
    fn rows(
        rows: &[(&str, ironclaw_extension_registry::InstallationOwner)],
    ) -> Arc<dyn crate::installation_visibility::InstallationOwnerSource> {
        Self::rows_with_decisions(rows, None)
    }

    fn rows_with_decisions(
        rows: &[(&str, ironclaw_extension_registry::InstallationOwner)],
        decisions: Option<&[(&str, &str, &str)]>,
    ) -> Arc<dyn crate::installation_visibility::InstallationOwnerSource> {
        Arc::new(Self(
            rows.iter()
                .map(|(id, owner)| {
                    (
                        ironclaw_host_api::ids::ExtensionId::new(*id).expect("extension id"),
                        owner.clone(),
                    )
                })
                .collect(),
            decisions.map(|rows| {
                rows.iter()
                    .map(|(extension, user, digest)| {
                        (
                            (extension.to_string(), user.to_string()),
                            digest.to_string(),
                        )
                    })
                    .collect()
            }),
        ))
    }

    pub(super) fn tenant_shared(
        ids: &[&str],
    ) -> Arc<dyn crate::installation_visibility::InstallationOwnerSource> {
        let rows: Vec<_> = ids
            .iter()
            .map(|id| (*id, ironclaw_extension_registry::InstallationOwner::Tenant))
            .collect();
        Self::rows(&rows)
    }
}

#[async_trait::async_trait]
impl crate::installation_visibility::InstallationOwnerSource for StaticOwners {
    async fn installation_owners(
        &self,
    ) -> Result<
        std::collections::BTreeMap<
            ironclaw_host_api::ids::ExtensionId,
            ironclaw_extension_registry::InstallationOwner,
        >,
        ironclaw_product_contracts::error::ProductOperationFailure,
    > {
        Ok(self.0.clone())
    }

    async fn execution_consented(
        &self,
        extension_id: &ironclaw_host_api::ids::ExtensionId,
        pins: Option<&ironclaw_extension_registry::PackageContentPins>,
        _owner: Option<&ironclaw_extension_registry::InstallationOwner>,
        caller: &ironclaw_host_api::ids::UserId,
    ) -> Result<bool, ironclaw_product_contracts::error::ProductOperationFailure> {
        let Some(granted) = pins.and_then(|pins| pins.consent_digest()) else {
            return Ok(false);
        };
        Ok(match &self.1 {
            None => true,
            Some(decisions) => decisions
                .get(&(
                    extension_id.as_str().to_string(),
                    caller.as_str().to_string(),
                ))
                .is_some_and(|decided| decided == granted),
        })
    }
}

pub(super) fn user_scope(user: &str) -> ironclaw_host_api::resource::ResourceScope {
    ironclaw_host_api::resource::ResourceScope::local_default(
        ironclaw_host_api::ids::UserId::new(user).expect("user id"),
        ironclaw_host_api::ids::InvocationId::new(),
    )
    .expect("scope")
}

pub(super) fn build_for(
    scope: ironclaw_host_api::resource::ResourceScope,
) -> ironclaw_turn_runner::loop_driver_host::HookDispatcherBuildRequest {
    ironclaw_turn_runner::loop_driver_host::HookDispatcherBuildRequest { scope }
}

fn live_installer(
    active: &Arc<ironclaw_extension_registry::SharedExtensionRegistry>,
    filesystem: Arc<dyn ironclaw_filesystem::RootFilesystem>,
    settings: Arc<dyn ironclaw_extension_registry::settings::ExtensionSettingsReader>,
    owners: Arc<dyn crate::installation_visibility::InstallationOwnerSource>,
) -> crate::hooks::live::LiveHookInstaller {
    let tenant = ironclaw_host_api::ids::TenantId::new("tenant-live").expect("tenant");
    let tenant_root = tenant_extension_root(&tenant).expect("root");
    crate::hooks::live::LiveHookInstaller::new(
        true,
        tenant,
        tenant_root,
        crate::hooks::live::LiveHookSources {
            active: Arc::clone(active),
            filesystem,
            settings,
            owners,
            quarantines: Default::default(),
        },
        Arc::new(ironclaw_hooks::evaluator::PredicateEvaluator::new()),
        Arc::new(install_first_party_hooks),
        Vec::new(),
    )
    .expect("installer builds")
}

/// Extension ids with an Installed binding at `point` in a minted builder.
fn bound_extensions(
    builder: HookDispatcherBuilder,
    point: HookPointSpec,
) -> std::collections::BTreeSet<String> {
    builder
        .build_arc()
        .active_bindings_snapshot(point)
        .iter()
        .filter_map(|binding| {
            binding
                .owning_extension
                .as_ref()
                .map(|extension| extension.as_str().to_string())
        })
        .collect()
}

fn v2_package(id: &str, hooks_block: &str) -> ExtensionPackage {
    consented(
        registry_with_manifest(id, &manifest_toml(id, hooks_block))
            .extensions()
            .next()
            .expect("fixture package")
            .clone(),
    )
}

/// Per-user visibility (#5459 P1 applied to package hooks): a run installs
/// only the hooks of active packages whose installation is visible to the
/// run's user. A private install contributes to its members' runs only, a
/// tenant-shared one to everyone's, and a package with no installation row
/// to nobody's (fail closed).
#[tokio::test]
async fn live_hooks_follow_installation_visibility_per_run_user() {
    use ironclaw_extension_registry::InstallationOwner;
    use ironclaw_extension_registry::settings::DefaultsOnlyExtensionSettings;

    let active = Arc::new(ironclaw_extension_registry::SharedExtensionRegistry::new(
        ExtensionRegistry::new(),
    ));
    for id in ["alice-ext", "shared-ext", "orphan-ext"] {
        active
            .upsert(v2_package(
                id,
                &own_deny_hook("deny-run", &format!("{id}.run")),
            ))
            .expect("activate");
    }
    let installer = live_installer(
        &active,
        Arc::new(ironclaw_filesystem::InMemoryBackend::new()),
        Arc::new(DefaultsOnlyExtensionSettings),
        StaticOwners::rows(&[
            (
                "alice-ext",
                InstallationOwner::user(ironclaw_host_api::ids::UserId::new("alice").unwrap()),
            ),
            ("shared-ext", InstallationOwner::Tenant),
        ]),
    );

    let alice = installer
        .build(build_for(user_scope("alice")))
        .await
        .expect("alice's run builds");
    assert_eq!(
        bound_extensions(alice, HookPointSpec::BeforeCapability),
        ["alice-ext", "shared-ext"]
            .into_iter()
            .map(String::from)
            .collect()
    );
    let bob = installer
        .build(build_for(user_scope("bob")))
        .await
        .expect("bob's run builds");
    assert_eq!(
        bound_extensions(bob, HookPointSpec::BeforeCapability),
        ["shared-ext"].into_iter().map(String::from).collect(),
        "another user's private package contributes no hooks to bob's run"
    );
}

/// Per-run consent binds the package generation (P1 of the plugin-consent
/// review): visibility alone is not enough. With the published package's
/// pins granted under generation B, a member whose only decision names the
/// earlier generation A gets no hooks; the member who consented to B does;
/// and with generation A still published, the A decision installs it.
#[tokio::test]
async fn live_hooks_install_only_for_users_who_consented_to_the_published_generation() {
    use ironclaw_extension_registry::InstallationOwner;
    use ironclaw_extension_registry::settings::DefaultsOnlyExtensionSettings;

    let user = |id: &str| ironclaw_host_api::ids::UserId::new(id).unwrap();
    let members = || {
        StaticOwners::rows_with_decisions(
            &[(
                "swap-ext",
                InstallationOwner::users([user("alice"), user("bob")].into_iter().collect())
                    .unwrap(),
            )],
            Some(&[
                ("swap-ext", "alice", FIXTURE_CONSENT_DIGEST),
                ("swap-ext", "bob", "fixture-generation-b"),
            ]),
        )
    };
    let published = |digest: &str| {
        let package = v2_package("swap-ext", &own_deny_hook("deny-run", "swap-ext.run"));
        let pins = package
            .content_pins
            .clone()
            .expect("fixture pins")
            .with_consent_digest(digest);
        let active = Arc::new(ironclaw_extension_registry::SharedExtensionRegistry::new(
            ExtensionRegistry::new(),
        ));
        active
            .upsert(package.with_content_pins(pins))
            .expect("activate");
        active
    };
    async fn hooked(
        installer: &crate::hooks::live::LiveHookInstaller,
        who: &str,
    ) -> std::collections::BTreeSet<String> {
        bound_extensions(
            installer
                .build(build_for(user_scope(who)))
                .await
                .expect("run builds"),
            HookPointSpec::BeforeCapability,
        )
    }

    let generation_b = live_installer(
        &published("fixture-generation-b"),
        Arc::new(ironclaw_filesystem::InMemoryBackend::new()),
        Arc::new(DefaultsOnlyExtensionSettings),
        members(),
    );
    assert!(
        hooked(&generation_b, "alice").await.is_empty(),
        "a decision for generation A installs nothing from generation B"
    );
    assert_eq!(
        hooked(&generation_b, "bob").await,
        ["swap-ext"].into_iter().map(String::from).collect()
    );

    let generation_a = live_installer(
        &published(FIXTURE_CONSENT_DIGEST),
        Arc::new(ironclaw_filesystem::InMemoryBackend::new()),
        Arc::new(DefaultsOnlyExtensionSettings),
        members(),
    );
    assert_eq!(
        hooked(&generation_a, "alice").await,
        ["swap-ext"].into_iter().map(String::from).collect(),
        "the unchanged generation still installs for the user who consented to it"
    );
}

/// A v3 plugin manifest with WASM hooks and one setting.
fn v3_plugin(id: &str, hooks_block: &str) -> ExtensionPackage {
    let toml = format!(
        r#"schema_version = "reborn.extension_manifest.v3"
id = "{id}"
name = "{id}"
version = "0.1.0"
description = "{id} plugin"
trust = "third_party"

[runtime]
kind = "wasm"
module = "wasm/tool.wasm"

[[tools]]
id = "{id}.run"
description = "Run {id}"
effects = []
default_permission = "allow"
visibility = "model"
input_schema_ref = "schemas/run.input.v1.json"
{hooks_block}
[[settings]]
id = "mode"
kind = "switch"
label = "Mode"
default = true
"#
    );
    let root = VirtualPath::new(format!("/system/extensions/{id}")).expect("root");
    let record = ironclaw_extension_registry::ExtensionManifestRecord::from_toml(
        toml,
        ManifestSource::InstalledLocal,
        &ironclaw_host_api::host_port::default_host_port_catalog().expect("catalog"),
        None,
        &ironclaw_extension_registry::HostApiContractRegistry::new(),
        Some(root.clone()),
    )
    .expect("v3 manifest parses");
    let manifest = ExtensionManifest::try_from(record.manifest().clone()).expect("manifest");
    consented(ExtensionPackage::from_manifest(manifest, root).expect("package"))
}

const WASM_GATE_HOOK: &str = r#"
[[hooks]]
id = "gate"
kind = "before_capability"
module = "wasm/gate.wasm"
body = { mode = "wasm", export = "evaluate" }
"#;

const WASM_OBSERVER_HOOK: &str = r#"
[[hooks]]
id = "observe"
kind = "after_capability"
module = "wasm/observe.wasm"
body = { mode = "wasm", export = "evaluate" }
"#;

pub(super) const PASS_GATE_WAT: &str = r#"(module
  (import "ic:hooks/before-capability@1" "pass" (func $pass (result i32)))
  (memory (export "memory") 1)
  (func (export "evaluate") call $pass drop))"#;

pub(super) const NOOP_OBSERVER_WAT: &str = r#"(module
  (memory (export "memory") 1)
  (func (export "evaluate")))"#;

async fn plant_module(
    filesystem: &ironclaw_filesystem::InMemoryBackend,
    extension: &str,
    module: &str,
    wat_src: &str,
) {
    use ironclaw_filesystem::RootFilesystem;
    filesystem
        .write_file(
            &VirtualPath::new(format!("/system/extensions/{extension}/wasm/{module}"))
                .expect("module path"),
            &wat::parse_str(wat_src).expect("wat"),
        )
        .await
        .expect("write module");
}

/// A settings reader that parks inside `stored_values` until released, so a
/// test can interleave another build at that exact await point.
struct ParkedSettings {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl ironclaw_extension_registry::settings::ExtensionSettingsReader for ParkedSettings {
    async fn stored_values(
        &self,
        _scope: &ironclaw_host_api::resource::ResourceScope,
        _extension_id: &ironclaw_host_api::ids::ExtensionId,
    ) -> Result<
        std::collections::BTreeMap<String, serde_json::Value>,
        ironclaw_extension_registry::settings::ExtensionSettingsError,
    > {
        self.entered.notify_one();
        self.release.notified().await;
        Ok(std::collections::BTreeMap::new())
    }
}

/// A settings reader whose every read fails.
struct UnreadableSettings;

#[async_trait::async_trait]
impl ironclaw_extension_registry::settings::ExtensionSettingsReader for UnreadableSettings {
    async fn stored_values(
        &self,
        _scope: &ironclaw_host_api::resource::ResourceScope,
        extension_id: &ironclaw_host_api::ids::ExtensionId,
    ) -> Result<
        std::collections::BTreeMap<String, serde_json::Value>,
        ironclaw_extension_registry::settings::ExtensionSettingsError,
    > {
        Err(
            ironclaw_extension_registry::settings::ExtensionSettingsError::Storage {
                operation: "read",
                reason: format!(
                    "settings record for {} is unreadable",
                    extension_id.as_str()
                ),
            },
        )
    }
}

/// Concurrent dispatcher builds: build A admits a package (validated, module
/// bytes in hand) and parks in its settings read; meanwhile the package is
/// deactivated and build B prunes the shared module cache. Build A must still
/// install from the bytes it admitted rather than fail its run.
#[tokio::test]
async fn admitted_build_keeps_its_module_bytes_when_a_concurrent_build_prunes() {
    let filesystem = Arc::new(ironclaw_filesystem::InMemoryBackend::new());
    plant_module(&filesystem, "pinned-ext", "gate.wasm", PASS_GATE_WAT).await;
    let active = Arc::new(ironclaw_extension_registry::SharedExtensionRegistry::new(
        ExtensionRegistry::new(),
    ));
    let package = v3_plugin("pinned-ext", WASM_GATE_HOOK);
    active.upsert(package.clone()).expect("activate");
    let settings = Arc::new(ParkedSettings {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let installer = live_installer(
        &active,
        filesystem,
        Arc::clone(&settings) as _,
        StaticOwners::tenant_shared(&["pinned-ext"]),
    );

    let build_a = installer.build(build_for(user_scope("alice")));
    let interleave = async {
        settings.entered.notified().await;
        // Deactivated while A is parked: B sees no package and prunes.
        active.remove(&package.id);
        let build_b = installer
            .build(build_for(user_scope("bob")))
            .await
            .expect("build B");
        assert!(bound_extensions(build_b, HookPointSpec::BeforeCapability).is_empty());
        assert!(installer.resident_module_extensions().is_empty());
        settings.release.notify_one();
    };
    let (a, ()) = tokio::join!(build_a, interleave);
    let a = a.expect("build A installs from the module bytes it admitted");
    assert!(
        bound_extensions(a, HookPointSpec::BeforeCapability).contains("pinned-ext"),
        "the admitted run keeps the package's gate"
    );
}

/// Failure policy by hook kind when a package's settings cannot be read for
/// the run's user: after-fact observers are skipped for that run (observer
/// failure isolation) while the package's other hooks still install; a gate
/// (or prompt mutator) that would run on unread settings fails the build
/// closed instead of being skipped.
#[tokio::test]
async fn unreadable_settings_skip_observers_but_fail_gates_closed() {
    let filesystem = Arc::new(ironclaw_filesystem::InMemoryBackend::new());
    plant_module(
        &filesystem,
        "observer-ext",
        "observe.wasm",
        NOOP_OBSERVER_WAT,
    )
    .await;
    plant_module(&filesystem, "gate-ext", "gate.wasm", PASS_GATE_WAT).await;

    // Observer-only WASM: the run builds; the observer is absent, the
    // package's predicate gate (which reads no settings) still installs.
    let observer_block = format!(
        "{WASM_OBSERVER_HOOK}{}",
        own_deny_hook("deny-run", "observer-ext.run")
    );
    let active = Arc::new(ironclaw_extension_registry::SharedExtensionRegistry::new(
        ExtensionRegistry::new(),
    ));
    active
        .upsert(v3_plugin("observer-ext", &observer_block))
        .expect("activate");
    let installer = live_installer(
        &active,
        Arc::clone(&filesystem) as _,
        Arc::new(UnreadableSettings),
        StaticOwners::tenant_shared(&["observer-ext", "gate-ext"]),
    );
    let built = installer
        .build(build_for(user_scope("alice")))
        .await
        .expect("an observer's unreadable settings must not abort the run");
    let dispatcher = built.build_arc();
    assert!(
        dispatcher
            .active_bindings_snapshot(HookPointSpec::AfterCapability)
            .iter()
            .all(|binding| binding.owning_extension.is_none()),
        "the observer is skipped for this run"
    );
    assert!(
        dispatcher
            .active_bindings_snapshot(HookPointSpec::BeforeCapability)
            .iter()
            .any(|binding| binding
                .owning_extension
                .as_ref()
                .is_some_and(|extension| extension.as_str() == "observer-ext")),
        "the package's settings-free gate still installs"
    );

    // A WASM gate on unread settings: fail closed.
    active
        .upsert(v3_plugin("gate-ext", WASM_GATE_HOOK))
        .expect("activate");
    let Err(error) = installer.build(build_for(user_scope("alice"))).await else {
        panic!("a gate on unreadable settings fails the build closed");
    };
    assert!(
        error.to_string().contains("gate-ext"),
        "the failure names the package: {error}"
    );
}

/// A third-party package's hooks are bound to its consent grant: published
/// without the grant's pins it contributes nothing, and a hook module whose
/// bytes are not the pinned ones never compiles — both quarantined and
/// recorded for the hook inventory. The consented bytes install.
#[tokio::test]
async fn live_hooks_need_the_consent_pins_and_refuse_swapped_module_bytes() {
    use ironclaw_extension_registry::settings::DefaultsOnlyExtensionSettings;

    let filesystem = Arc::new(ironclaw_filesystem::InMemoryBackend::new());
    plant_module(&filesystem, "unpinned-ext", "gate.wasm", PASS_GATE_WAT).await;
    plant_module(&filesystem, "swapped-ext", "gate.wasm", NOOP_OBSERVER_WAT).await;
    plant_module(&filesystem, "intact-ext", "gate.wasm", PASS_GATE_WAT).await;
    let active = Arc::new(ironclaw_extension_registry::SharedExtensionRegistry::new(
        ExtensionRegistry::new(),
    ));
    let mut unpinned = v3_plugin("unpinned-ext", WASM_GATE_HOOK);
    unpinned.content_pins = None;
    active.upsert(unpinned).expect("activate");
    active
        .upsert(v3_plugin("swapped-ext", WASM_GATE_HOOK))
        .expect("activate");
    active
        .upsert(v3_plugin("intact-ext", WASM_GATE_HOOK))
        .expect("activate");
    let quarantines = crate::hooks::live::LiveHookQuarantines::default();
    let tenant = ironclaw_host_api::ids::TenantId::new("tenant-live").expect("tenant");
    let installer = crate::hooks::live::LiveHookInstaller::new(
        true,
        tenant.clone(),
        tenant_extension_root(&tenant).expect("root"),
        crate::hooks::live::LiveHookSources {
            active,
            filesystem,
            settings: Arc::new(DefaultsOnlyExtensionSettings),
            owners: StaticOwners::tenant_shared(&["unpinned-ext", "swapped-ext", "intact-ext"]),
            quarantines: quarantines.clone(),
        },
        Arc::new(ironclaw_hooks::evaluator::PredicateEvaluator::new()),
        Arc::new(install_first_party_hooks),
        Vec::new(),
    )
    .expect("installer builds");
    let built = installer
        .build(build_for(user_scope("alice")))
        .await
        .expect("quarantine, not a failed run");
    assert_eq!(
        bound_extensions(built, HookPointSpec::BeforeCapability),
        ["intact-ext"].into_iter().map(String::from).collect(),
        "only the package whose module is the consented one installs"
    );
    assert!(
        quarantines
            .reason("unpinned-ext")
            .is_some_and(|reason| reason.contains("no consent grant")),
        "{:?}",
        quarantines.reason("unpinned-ext")
    );
    assert!(
        quarantines
            .reason("swapped-ext")
            .is_some_and(|reason| reason.contains("tampered")),
        "{:?}",
        quarantines.reason("swapped-ext")
    );
    assert!(quarantines.reason("intact-ext").is_none());
    assert!(
        !installer
            .resident_module_extensions()
            .contains("swapped-ext"),
        "refused bytes are never cached"
    );
}

/// The hook inventory a caller sees narrows third-party packages by the same
/// (consent-filtered) installation visibility a run applies: a private
/// package is listed to its member only, a tenant-shared one to everyone,
/// and a recorded live quarantine is shown with its reason.
#[tokio::test]
async fn hook_inventory_lists_third_party_hooks_only_to_users_who_can_see_them() {
    use ironclaw_extension_registry::InstallationOwner;
    use ironclaw_product_contracts::hooks_catalog::HookCatalogSource;

    let active = Arc::new(ironclaw_extension_registry::SharedExtensionRegistry::new(
        ExtensionRegistry::new(),
    ));
    for id in ["alice-ext", "shared-ext"] {
        active
            .upsert(v2_package(
                id,
                &own_deny_hook("deny-run", &format!("{id}.run")),
            ))
            .expect("activate");
    }
    let config = HooksActivationConfig::enabled().with_third_party_enabled(true);
    let catalog = crate::hooks::catalog::CallerHookCatalog {
        base: crate::hooks::catalog::hook_catalog(config, None, false),
        config,
        live: Some(crate::hooks::live::LiveHookSources {
            active,
            filesystem: Arc::new(ironclaw_filesystem::InMemoryBackend::new()),
            settings: Arc::new(
                ironclaw_extension_registry::settings::DefaultsOnlyExtensionSettings,
            ),
            owners: StaticOwners::rows(&[
                (
                    "alice-ext",
                    InstallationOwner::user(ironclaw_host_api::ids::UserId::new("alice").unwrap()),
                ),
                ("shared-ext", InstallationOwner::Tenant),
            ]),
            quarantines: Default::default(),
        }),
    };
    let ids = |catalog: ironclaw_product_contracts::hooks_catalog::HookCatalog| {
        catalog
            .hooks
            .into_iter()
            .filter(|hook| {
                hook.source == ironclaw_product_contracts::hooks_catalog::HookSource::Extension
            })
            .map(|hook| (hook.id, hook.enabled))
            .collect::<Vec<_>>()
    };
    let alice = ids(catalog
        .catalog(&ironclaw_host_api::ids::UserId::new("alice").unwrap())
        .await);
    assert_eq!(
        alice,
        [
            ("alice-ext/deny-run".to_string(), true),
            ("shared-ext/deny-run".to_string(), true)
        ]
    );
    let bob = ids(catalog
        .catalog(&ironclaw_host_api::ids::UserId::new("bob").unwrap())
        .await);
    assert_eq!(
        bob,
        [("shared-ext/deny-run".to_string(), true)],
        "another user's private plugin is absent from bob's inventory"
    );
}
