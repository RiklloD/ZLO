//! Unit-test matrix for the hook activation / projection / factory path.
//!
//! Moved out of the production module (serrrfirat's #3951 P1 finding #4: keep
//! the production hooks modules focused; the test matrix lives here).

use super::*;
// The activation logic was decomposed into focused submodules (#3951 finding
// #4); the test matrix reaches every production item — including the
// crate-private `pub(super)` ones — through these submodule globs.
use super::factory::*;
use super::projection::*;

use std::sync::Arc;

use ironclaw_hooks::dispatch::HookDispatcherBuilder;

use super::HookActivationError;
use ironclaw_extension_registry::ExtensionRegistry;

use ironclaw_extension_registry::v2::ManifestSource;
use ironclaw_extension_registry::{ExtensionManifest, ExtensionPackage};
use ironclaw_hooks::HookPhase;
use ironclaw_hooks::identity::{HookId, HookVersion};
use ironclaw_hooks::points::ObserverHookContext;
use ironclaw_hooks::registry::HookPointSpec;
use ironclaw_hooks::sink::{ObserverHook, ObserverSink};
use ironclaw_host_api::{host_port::HostPortCatalog, path::VirtualPath};

/// Canonical identity path for the TEST-ONLY first-party no-op observer.
/// Lives here (not in the production catalog) so the activation machinery
/// can be exercised end-to-end through the real composition path without
/// shipping a no-op hook in production.
const TEST_NOOP_OBSERVER_CANONICAL_PATH: &str =
    "ironclaw_extension_manager::hooks::tests::NoOpObserverHook";

/// A test-only first-party no-op observer. Observers cannot affect
/// outcomes; this one records nothing. It proves the builtin install +
/// dispatch path end to end through `build_hook_dispatcher_builder_factory_with`.
#[derive(Debug, Default)]
struct NoOpObserverHook;

#[async_trait::async_trait]
impl ObserverHook for NoOpObserverHook {
    async fn observe(&self, _ctx: &ObserverHookContext, _sink: &mut dyn ObserverSink) {}
}

/// Test-only first-party installer: installs the [`NoOpObserverHook`] at
/// `AfterCapability`. Passed to
/// [`build_hook_dispatcher_builder_factory_with`] in place of the empty
/// production catalog so the activation machinery is covered with a real
/// first-party binding.
fn install_test_first_party_hook(
    builder: HookDispatcherBuilder,
) -> Result<HookDispatcherBuilder, HookActivationError> {
    let hook_id = HookId::for_builtin(TEST_NOOP_OBSERVER_CANONICAL_PATH, HookVersion::ONE);
    builder
        .install_builtin_observer(
            hook_id,
            HookPhase::Telemetry,
            HookPointSpec::AfterCapability,
            Box::new(NoOpObserverHook),
        )
        .map_err(|error| HookActivationError::InvalidConfig {
            reason: format!("failed to install test first-party no-op observer hook: {error}"),
        })
}

/// Build a single-capability `reborn.extension_manifest.v2` manifest TOML
/// for `id`, optionally carrying a `[[hooks]]` block. The capability id is
/// provider-prefixed (`<id>.run`) as `ExtensionPackage::from_manifest`
/// requires.
fn manifest_toml(id: &str, hooks_block: &str) -> String {
    format!(
        r#"schema_version = "reborn.extension_manifest.v2"
id = "{id}"
name = "{id}"
version = "0.1.0"
description = "{id} extension"
trust = "untrusted"

[runtime]
kind = "wasm"
module = "wasm/{id}.wasm"

[[host_api]]
id = "ironclaw.capability_provider/v1"
section = "capability_provider.tools"

[capability_provider.tools]

[[capability_provider.tools.capabilities]]
id = "{id}.run"
description = "Run {id}"
effects = ["dispatch_capability"]
default_permission = "allow"
visibility = "model"
input_schema_ref = "schemas/{id}/run.input.v1.json"
output_schema_ref = "schemas/{id}/run.output.v1.json"
prompt_doc_ref = "prompts/{id}/run.md"
{hooks_block}"#
    )
}

/// Parse `toml` into a validated package rooted at the conventional
/// extensions path and insert it into a fresh registry. `source` selects the
/// trust posture: `InstalledLocal` (untrusted → quarantine on bad hooks) vs
/// `HostBundled` (trusted → fail-closed-whole-build).
fn registry_with_manifest_source(
    id: &str,
    toml: &str,
    source: ManifestSource,
) -> ExtensionRegistry {
    let manifest = ExtensionManifest::parse(
        toml,
        source,
        &HostPortCatalog::empty(),
        &capability_provider_contracts(),
    )
    .expect("manifest parses");
    let package = ExtensionPackage::from_manifest(
        manifest,
        VirtualPath::new(format!("/system/extensions/{id}")).expect("valid root path"),
    )
    .expect("package builds from manifest");
    let mut registry = ExtensionRegistry::new();
    registry.insert(package).expect("package inserts");
    registry
}

/// As [`registry_with_manifest_source`] with the default untrusted
/// (`InstalledLocal`) source.
fn registry_with_manifest(id: &str, toml: &str) -> ExtensionRegistry {
    registry_with_manifest_source(id, toml, ManifestSource::InstalledLocal)
}

/// Extract a plain registry's hook-only projections into a
/// [`HookProjectionRegistry`] for the hook-factory tests (the factory only
/// accepts the hook-only newtype). Mirrors the production extraction.
fn projection(registry: ExtensionRegistry) -> HookProjectionRegistry {
    HookProjectionRegistry::from_projections(
        registry
            .extensions()
            .filter_map(HookProjection::from_package)
            .collect(),
    )
}

#[test]
fn config_defaults_to_disabled() {
    assert!(!HooksActivationConfig::default().is_enabled());
    assert!(!HooksActivationConfig::disabled().is_enabled());
    assert!(HooksActivationConfig::enabled().is_enabled());
}

#[test]
fn third_party_flag_requires_master_flag_and_defaults_off() {
    // Default + master-only configs must report third-party OFF.
    assert!(!HooksActivationConfig::default().is_third_party_enabled());
    assert!(!HooksActivationConfig::disabled().is_third_party_enabled());
    assert!(
        !HooksActivationConfig::enabled().is_third_party_enabled(),
        "master flag alone must NOT enable third-party"
    );
    // Sub-flag on but master off ⇒ still OFF (master gate dominates).
    assert!(
        !HooksActivationConfig::disabled()
            .with_third_party_enabled(true)
            .is_third_party_enabled(),
        "sub-flag without the master flag must stay OFF"
    );
    // Both on ⇒ ON.
    assert!(
        HooksActivationConfig::enabled()
            .with_third_party_enabled(true)
            .is_third_party_enabled(),
        "master + sub-flag both on must enable third-party"
    );
    // Setting the sub-flag must never silently flip the master flag.
    assert!(
        !HooksActivationConfig::disabled()
            .with_third_party_enabled(true)
            .is_enabled()
    );
}

#[test]
fn truthy_tokens_enable_only_canonical_values() {
    for token in ["1", "true", "TRUE", "Yes", "on", " on "] {
        assert!(is_truthy(token), "{token:?} should be truthy");
    }
    for token in ["0", "false", "", "off", "no", "enabled", "2", "tru"] {
        assert!(!is_truthy(token), "{token:?} should be falsy");
    }
}

#[test]
fn disabled_config_yields_no_factory() {
    let registry = projection(ExtensionRegistry::new());
    let result =
        build_hook_dispatcher_builder_factory(HooksActivationConfig::disabled(), &registry)
            .expect("disabled build never errors");
    assert!(result.is_none(), "flag OFF must compose no dispatcher");
}

#[test]
fn enabled_config_with_empty_production_catalog_yields_valid_zero_binding_factory() {
    // The PRODUCTION first-party catalog is empty. Flag ON + empty
    // first-party set + no extension hooks must still compose a valid
    // dispatcher — a zero-binding dispatcher, not a panic/error. This pins
    // the empty-catalog-is-valid contract.
    let registry = projection(ExtensionRegistry::new());
    let factory =
        build_hook_dispatcher_builder_factory(HooksActivationConfig::enabled(), &registry)
            .expect("enabled build with empty registry + empty catalog succeeds")
            .expect("flag ON yields a factory even with an empty catalog");
    // The factory mints a valid dispatcher with no first-party bindings.
    let dispatcher = mint(&factory).expect("mint hook builder").build_arc();
    let bindings = dispatcher.active_bindings_snapshot(HookPointSpec::AfterCapability);
    assert!(
        bindings.is_empty(),
        "empty production catalog must yield zero first-party bindings, saw {bindings:?}"
    );
}

#[test]
fn activation_installs_a_test_first_party_hook_through_the_real_path() {
    // The activation machinery is exercised end-to-end with a TEST-ONLY
    // first-party hook (not a production-shipped no-op). We drive the same
    // composition path via the `*_with` seam and confirm the test hook is
    // bound at AfterCapability.
    let registry = projection(ExtensionRegistry::new());
    let factory = build_hook_dispatcher_builder_factory_with(
        HooksActivationConfig::enabled(),
        &registry,
        None,
        None,
        install_test_first_party_hook,
    )
    .expect("enabled build with a test first-party hook succeeds")
    .expect("flag ON yields a factory");
    let dispatcher = mint(&factory).expect("mint hook builder").build_arc();
    let test_id = HookId::for_builtin(TEST_NOOP_OBSERVER_CANONICAL_PATH, HookVersion::ONE);
    let bindings = dispatcher.active_bindings_snapshot(HookPointSpec::AfterCapability);
    assert!(
        bindings.iter().any(|binding| binding.hook_id == test_id),
        "test-only first-party hook must be installed through the real composition path"
    );
}

#[test]
fn factory_mints_independent_dispatchers_per_call() {
    let registry = projection(ExtensionRegistry::new());
    let factory =
        build_hook_dispatcher_builder_factory(HooksActivationConfig::enabled(), &registry)
            .expect("enabled build succeeds")
            .expect("flag ON yields a factory");
    let a = mint(&factory).expect("mint hook builder").build_arc();
    let b = mint(&factory).expect("mint hook builder").build_arc();
    assert!(
        !Arc::ptr_eq(&a, &b),
        "each factory call must mint a fresh dispatcher (per-run isolation)"
    );
}

// ─── Helpers for the projection / quarantine test matrix ─────────────────

use ironclaw_hooks::identity::{ExtensionId as HookExtensionId, HookLocalId};

/// Derive the registrar-minted hook id for an installed predicate hook.
fn installed_hook_id(ext: &str, version: &str, local: &str) -> HookId {
    HookId::derive(
        &HookExtensionId::new(ext).expect("valid extension id"),
        version,
        &HookLocalId::new(local).expect("valid hook local id"),
        HookVersion::ONE,
    )
}

/// `[[hooks]]` block for a valid `own_capabilities` deny predicate (needs no
/// grant, no WASM runtime).
fn own_deny_hook(local: &str, target: &str) -> String {
    format!(
        r#"
[[hooks]]
id = "{local}"
kind = "before_capability"
scope = "own_capabilities"
body = {{ mode = "predicate", spec = {{ type = "deny_capability", reason = "blocked by manifest hook", when = {{ type = "name_equals", name = "{target}" }} }} }}
"#
    )
}

/// Build an [`ExtensionRegistry`] directly from `(id, source, hooks)`
/// triples (no discovery).
fn registry_with(packages: &[(&str, ManifestSource, String)]) -> ExtensionRegistry {
    let mut registry = ExtensionRegistry::new();
    for (id, source, hooks_block) in packages {
        let manifest = ExtensionManifest::parse(
            &manifest_toml(id, hooks_block),
            *source,
            &HostPortCatalog::empty(),
            &capability_provider_contracts(),
        )
        .expect("manifest parses");
        let package = ExtensionPackage::from_manifest(
            manifest,
            VirtualPath::new(format!("/system/extensions/{id}")).expect("valid root path"),
        )
        .expect("package builds from manifest");
        registry.insert(package).expect("package inserts");
    }
    registry
}

/// Bind `registry`'s third-party packages the only way production binds a
/// third-party package's hooks: published to the active registry with its
/// consent grant's pins, visible to the run's user, through the per-run live
/// installer. Returns the dispatcher a run would get.
fn live_dispatcher(registry: ExtensionRegistry) -> Arc<ironclaw_hooks::dispatch::HookDispatcher> {
    live_dispatcher_with(registry, install_first_party_hooks)
}

fn live_dispatcher_with(
    registry: ExtensionRegistry,
    first_party: fn(HookDispatcherBuilder) -> Result<HookDispatcherBuilder, HookActivationError>,
) -> Arc<ironclaw_hooks::dispatch::HookDispatcher> {
    let active = Arc::new(ironclaw_extension_registry::SharedExtensionRegistry::new(
        ExtensionRegistry::new(),
    ));
    let mut ids = Vec::new();
    for package in registry.extensions() {
        ids.push(package.id.as_str().to_string());
        active.upsert(consented(package.clone())).expect("activate");
    }
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let tenant = ironclaw_host_api::ids::TenantId::new("tenant-live").expect("tenant");
    let tenant_root = tenant_extension_root(&tenant).expect("root");
    let installer = super::live::LiveHookInstaller::new(
        true,
        tenant,
        tenant_root,
        super::live::LiveHookSources {
            active,
            filesystem: Arc::new(ironclaw_filesystem::InMemoryBackend::new()),
            settings: Arc::new(
                ironclaw_extension_registry::settings::DefaultsOnlyExtensionSettings,
            ),
            owners: StaticOwners::tenant_shared(&id_refs),
            quarantines: Default::default(),
        },
        Arc::new(ironclaw_hooks::evaluator::PredicateEvaluator::new()),
        Arc::new(first_party),
        Vec::new(),
    )
    .expect("installer builds");
    futures::executor::block_on(installer.build(build_for(user_scope("alice"))))
        .expect("mint hook builder")
        .build_arc()
}

/// The hook module fixtures, as the bytes a consent grant pins.
fn fixture_module_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        (
            "wasm/gate.wasm",
            wat::parse_str(PASS_GATE_WAT).expect("wat"),
        ),
        (
            "wasm/observe.wasm",
            wat::parse_str(NOOP_OBSERVER_WAT).expect("wat"),
        ),
    ]
}

/// `package` as the lifecycle publishes a consented third-party package: with
/// the grant's per-file pins (here: the fixture hook modules).
fn consented(package: ExtensionPackage) -> ExtensionPackage {
    let files = fixture_module_files();
    package.with_content_pins(
        ironclaw_extension_registry::PackageContentPins::from_files(
            files.iter().map(|(path, bytes)| (*path, bytes.as_slice())),
        )
        .with_consent_digest(FIXTURE_CONSENT_DIGEST),
    )
}

/// The consent digest the fixture pins are granted under.
const FIXTURE_CONSENT_DIGEST: &str = "fixture-generation-a";

fn capability_provider_contracts() -> ironclaw_extension_registry::HostApiContractRegistry {
    let mut contracts = ironclaw_extension_registry::HostApiContractRegistry::new();
    contracts
        .register(std::sync::Arc::new(
            ironclaw_extension_registry::CapabilityProviderHostApiContract::new()
                .expect("capability provider contract"),
        ))
        .expect("register capability provider contract");
    contracts
}

fn mint(
    factory: &ironclaw_turn_runner::loop_driver_host::HookDispatcherBuilderFactory,
) -> Result<
    ironclaw_hooks::dispatch::HookDispatcherBuilder,
    ironclaw_turn_runner::loop_driver_host::RebornLoopDriverHostError,
> {
    futures::executor::block_on(factory(
        ironclaw_turn_runner::loop_driver_host::HookDispatcherBuildRequest {
            scope: ironclaw_host_api::resource::ResourceScope::system(),
        },
    ))
}

mod installed;
mod live;

use live::{NOOP_OBSERVER_WAT, PASS_GATE_WAT, StaticOwners, build_for, user_scope};
