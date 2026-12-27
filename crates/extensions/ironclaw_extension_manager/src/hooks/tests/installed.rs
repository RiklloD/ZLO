//! Installed-extension projection, quarantine, catalog and live activation
//! tests for the hook activation path.

use super::*;

// ─── Atomic quarantine + trust-discrimination coverage ───────────────────

/// A valid `own_capabilities` predicate hook from an untrusted
/// (`InstalledLocal`) extension installs through the real
/// `HookRegistrar::install` path at the `Installed` tier, alongside the
/// test-only first-party hook (extension install does not displace
/// first-party).
#[test]
fn valid_extension_hook_manifest_installs_at_installed_tier() {
    let registry = registry_with_manifest(
        "valid-ext",
        &manifest_toml("valid-ext", &own_deny_hook("deny-run", "valid-ext.run")),
    );

    let dispatcher = live_dispatcher_with(registry, install_test_first_party_hook);

    let expected = installed_hook_id("valid-ext", "0.1.0", "deny-run");
    let bindings = dispatcher.active_bindings_snapshot(HookPointSpec::BeforeCapability);
    assert!(
        bindings.iter().any(|binding| binding.hook_id == expected),
        "installed extension hook must be bound at BeforeCapability; saw {bindings:?}"
    );

    let test_id = HookId::for_builtin(TEST_NOOP_OBSERVER_CANONICAL_PATH, HookVersion::ONE);
    let after = dispatcher.active_bindings_snapshot(HookPointSpec::AfterCapability);
    assert!(
        after.iter().any(|binding| binding.hook_id == test_id),
        "test-only first-party hook must remain installed alongside extension hooks"
    );
}

/// A malformed hook payload from an UNTRUSTED (`InstalledLocal`) extension
/// must be QUARANTINED — the build SUCCEEDS, that extension's hook is
/// absent, and (critically) no panic. This is the third-party degradation
/// contract: an attacker-controlled installed manifest cannot crash
/// composition nor fail the whole build.
#[test]
fn malformed_installed_extension_hook_is_quarantined_not_fatal() {
    let hooks_block = r#"
[[hooks]]
id = "broken-hook"
kind = "before_capability"
body = { mode = "nonsense" }
"#;
    let registry = registry_with_manifest("broken-ext", &manifest_toml("broken-ext", hooks_block));

    let dispatcher = live_dispatcher(registry);
    assert!(
        dispatcher
            .active_bindings_snapshot(HookPointSpec::BeforeCapability)
            .is_empty(),
        "quarantined extension must contribute no bindings"
    );
}

/// The SAME malformed payload from a TRUSTED (`HostBundled`) package must
/// fail the whole build closed with `InvalidConfig` — builtin/host-bundled
/// hooks are fail-closed-whole-build, never quarantined.
#[test]
fn malformed_host_bundled_extension_hook_fails_closed() {
    let hooks_block = r#"
[[hooks]]
id = "broken-hook"
kind = "before_capability"
body = { mode = "nonsense" }
"#;
    // HostBundled ids are reserved to the `ironclaw.` prefix.
    let registry = projection(registry_with_manifest_source(
        "ironclaw.broken",
        &manifest_toml("ironclaw.broken", hooks_block),
        ManifestSource::HostBundled,
    ));

    match build_hook_dispatcher_builder_factory(HooksActivationConfig::enabled(), &registry) {
        Err(HookActivationError::InvalidConfig { reason }) => {
            assert!(
                reason.contains("ironclaw.broken") && reason.contains("broken-hook"),
                "fail-closed error must name the offending host-bundled extension + hook, got: {reason}"
            );
        }
        Ok(_) => panic!("malformed host-bundled manifest must fail the whole build"),
    }
}

/// Atomic quarantine: an extension with two VALID hooks and one INVALID
/// hook must install NONE of its three hooks (whole-set atomicity), while a
/// sibling valid extension's hook IS installed.
#[test]
fn extension_with_one_invalid_hook_quarantines_the_whole_set_sibling_survives() {
    let bad_set = format!(
        "{}{}{}",
        own_deny_hook("ok-1", "mixed.run"),
        own_deny_hook("ok-2", "mixed.run"),
        // invalid third hook
        r#"
[[hooks]]
id = "bad-3"
kind = "before_capability"
body = { mode = "nonsense" }
"#
    );
    let registry = registry_with(&[
        ("mixed", ManifestSource::InstalledLocal, bad_set),
        (
            "good",
            ManifestSource::InstalledLocal,
            own_deny_hook("good-1", "good.run"),
        ),
    ]);

    let dispatcher = live_dispatcher(registry);
    let bindings = dispatcher.active_bindings_snapshot(HookPointSpec::BeforeCapability);

    // None of `mixed`'s hooks installed.
    for local in ["ok-1", "ok-2", "bad-3"] {
        let id = installed_hook_id("mixed", "0.1.0", local);
        assert!(
            !bindings.iter().any(|b| b.hook_id == id),
            "atomic quarantine must drop ALL of the offending extension's hooks ({local} leaked)"
        );
    }
    // Sibling `good` survives.
    let good_id = installed_hook_id("good", "0.1.0", "good-1");
    assert!(
        bindings.iter().any(|b| b.hook_id == good_id),
        "a sibling valid extension's hooks must still install"
    );
}

/// An untrusted extension claiming `scope = same_tenant` (a wider scope
/// than its own capabilities) with no host-verified grant is QUARANTINED by
/// the registrar's trust-attenuation check — build succeeds, hook absent.
#[test]
fn installed_extension_claiming_ungranted_wider_scope_is_quarantined() {
    let hooks_block = r#"
[[hooks]]
id = "cross-tenant-deny"
kind = "before_capability"
scope = "same_tenant"
requires_grant = "cross-tenant-policy"
body = { mode = "predicate", spec = { type = "deny_capability", reason = "wider-scope deny", when = { type = "name_equals", name = "other-ext.run" } } }
"#;
    let registry = registry_with_manifest("reachy-ext", &manifest_toml("reachy-ext", hooks_block));

    let dispatcher = live_dispatcher(registry);
    assert!(
        dispatcher
            .active_bindings_snapshot(HookPointSpec::BeforeCapability)
            .is_empty(),
        "ungranted wider-scope hook must be quarantined (no binding)"
    );
}

/// Third-party WASM stays OUT: the projection registrar has no
/// `wasm_runtime`, so a WASM-bodied installed hook fails install → under
/// quarantine the extension is dropped and the build continues (Step 6
/// negative test). A sibling predicate-only extension still installs.
#[test]
fn wasm_bodied_third_party_hook_is_quarantined_build_continues() {
    let wasm_block = r#"
[[hooks]]
id = "wasm-hook"
kind = "before_capability"
scope = "own_capabilities"
body = { mode = "wasm", export = "evaluate" }
"#;
    let registry = registry_with(&[
        (
            "wasm-ext",
            ManifestSource::InstalledLocal,
            wasm_block.to_string(),
        ),
        (
            "pred-ext",
            ManifestSource::InstalledLocal,
            own_deny_hook("pred-1", "pred-ext.run"),
        ),
    ]);

    let dispatcher = live_dispatcher(registry);
    let bindings = dispatcher.active_bindings_snapshot(HookPointSpec::BeforeCapability);
    assert!(
        !bindings
            .iter()
            .any(|b| b.hook_id == installed_hook_id("wasm-ext", "0.1.0", "wasm-hook")),
        "WASM-bodied third-party hook must be quarantined (no runtime in loader registrar)"
    );
    assert!(
        bindings
            .iter()
            .any(|b| b.hook_id == installed_hook_id("pred-ext", "0.1.0", "pred-1")),
        "sibling predicate extension must still install after a WASM quarantine"
    );
}

/// Containment: a package whose root escapes the tenant root via `..` is
/// rejected by `enforce_root_containment` (FS-hardening v1).
#[test]
fn root_containment_rejects_traversal_and_non_child() {
    let tenant_root = VirtualPath::new("/system/extensions/alpha").expect("root");
    // Strict child OK.
    assert!(
        enforce_root_containment(
            &tenant_root,
            &VirtualPath::new("/system/extensions/alpha/ext-1").expect("child")
        )
        .is_ok()
    );
    // Sibling tenant is not a child.
    assert!(
        enforce_root_containment(
            &tenant_root,
            &VirtualPath::new("/system/extensions/beta/ext-1").expect("sibling")
        )
        .is_err(),
        "another tenant's tree must not be a child of this tenant root"
    );
    // The tenant root itself is not a strict child.
    assert!(enforce_root_containment(&tenant_root, &tenant_root).is_err());
}

/// `tenant_extension_root` returns the fixed `/system/extensions` root
/// (Option 1 — FS-scoped isolation; the per-tenant `RootFilesystem`, not a
/// path segment, is the isolation boundary). The signature still requires
/// identity so callers must thread it (and the containment defense knows the
/// root), but the path is profile-independent. The cross-tenant proof lives
/// in the integration test driving two distinct per-tenant filesystems.
#[test]
fn tenant_root_is_the_fixed_system_extensions_root() {
    let a = tenant_extension_root(&ironclaw_host_api::ids::TenantId::new("alpha").expect("a"))
        .expect("root a");
    let b = tenant_extension_root(&ironclaw_host_api::ids::TenantId::new("beta").expect("b"))
        .expect("root b");
    assert_eq!(a.as_str(), "/system/extensions");
    assert_eq!(b.as_str(), "/system/extensions");
}

/// DoS cap: more than `MAX_INSTALLED_EXTENSIONS_CONSIDERED` hook-bearing
/// untrusted extensions ⇒ the surplus is quarantined (skipped), and the
/// build still succeeds. We use a small synthetic set keyed off the const
/// boundary so the test stays fast yet pins the ceiling.
#[test]
fn surplus_extensions_beyond_consider_cap_are_quarantined() {
    let mut packages: Vec<(String, ManifestSource, String)> = Vec::new();
    for i in 0..(MAX_INSTALLED_EXTENSIONS_CONSIDERED + 2) {
        let id = format!("ext-{i:03}");
        let hooks = own_deny_hook("h", &format!("{id}.run"));
        packages.push((id, ManifestSource::InstalledLocal, hooks));
    }
    let refs: Vec<(&str, ManifestSource, String)> = packages
        .iter()
        .map(|(id, src, hooks)| (id.as_str(), *src, hooks.clone()))
        .collect();
    let registry = registry_with(&refs);

    let dispatcher = live_dispatcher(registry);
    let installed = dispatcher
        .active_bindings_snapshot(HookPointSpec::BeforeCapability)
        .len();
    assert!(
        installed <= MAX_INSTALLED_EXTENSIONS_CONSIDERED,
        "no more than the consider-cap of extensions may install (saw {installed})"
    );
    assert!(
        installed >= 1,
        "the first extensions under the cap must still install"
    );
}

// ─── Tenant attribution for install-time quarantine audits (#3951 P1 #3) ──

/// The tenant-attributed production entry point
/// (`build_hook_dispatcher_builder_factory_for_tenant`) must emit install-time
/// quarantine audits under the REAL tenant id, not the synthetic
/// `"reborn-hook-projection"` fallback the no-tenant convenience entry point
/// uses. Drives the same call site `build_reborn_runtime` uses, and asserts on
/// the deterministic thread-local audit capture (see `audit::test_capture`) so
/// the test is immune to `tracing`'s process-wide max-level filter under
/// parallel `cargo test`.
#[test]
fn for_tenant_entry_point_attributes_install_time_quarantine_to_real_tenant() {
    // An active, consented third-party package whose hook payload is
    // malformed → quarantined when a run's live installer validates it,
    // which must be attributed to the real tenant.
    let hooks_block = r#"
[[hooks]]
id = "broken-hook"
kind = "before_capability"
body = { mode = "nonsense" }
"#;
    let package = consented(
        registry_with_manifest("broken-ext", &manifest_toml("broken-ext", hooks_block))
            .extensions()
            .next()
            .expect("fixture package")
            .clone(),
    );
    let active = Arc::new(ironclaw_extension_registry::SharedExtensionRegistry::new(
        ExtensionRegistry::new(),
    ));
    active.upsert(package).expect("activate");
    let real_tenant = ironclaw_host_api::ids::TenantId::new("acme-real-tenant").expect("tenant");
    let factory = build_hook_dispatcher_builder_factory_for_tenant(
        HooksActivationConfig::enabled().with_third_party_enabled(true),
        &HookProjectionRegistry::from_projections(Vec::new()),
        &real_tenant,
        Some(crate::hooks::live::LiveHookSources {
            active,
            filesystem: Arc::new(ironclaw_filesystem::InMemoryBackend::new()),
            settings: Arc::new(
                ironclaw_extension_registry::settings::DefaultsOnlyExtensionSettings,
            ),
            owners: StaticOwners::tenant_shared(&["broken-ext"]),
            quarantines: Default::default(),
        }),
    )
    .expect("factory builds")
    .expect("flag ON yields a factory");

    let (minted, captured) = crate::hooks::audit::test_capture::with_capture(|| {
        futures::executor::block_on(factory(build_for(user_scope("alice"))))
    });
    let dispatcher = minted.expect("quarantine, not a failed run").build_arc();
    assert!(
        dispatcher
            .active_bindings_snapshot(HookPointSpec::BeforeCapability)
            .is_empty()
    );

    let tenants: Vec<&str> = captured
        .iter()
        .map(|(tenant, _ext)| tenant.as_str())
        .collect();
    assert!(
        captured
            .iter()
            .any(|(tenant, ext)| tenant == real_tenant.as_str() && ext == "broken-ext"),
        "install-time quarantine audit must carry the real tenant id `{}` for the \
         quarantined extension; captured {captured:?}",
        real_tenant.as_str()
    );
    assert!(
        !tenants.contains(&"reborn-hook-projection"),
        "the tenant-attributed entry point must NOT fall back to the synthetic \
         audit tenant; captured {captured:?}"
    );
}

// ─── Settings hook inventory ─────────────────────────────────────────────

/// The read-only catalog lists every projected extension hook with its
/// point and the `Installed` tier, live only when the flags allow it.
#[test]
fn hook_catalog_lists_extension_hooks_with_point_trust_and_flag_state() {
    let registry = projection(registry_with(&[(
        "catalog-ext",
        ManifestSource::InstalledLocal,
        own_deny_hook("deny-run", "catalog-ext.run"),
    )]));
    let master_only = crate::hooks::catalog::hook_catalog(
        HooksActivationConfig::enabled(),
        Some(&registry),
        false,
    );
    let hook = master_only
        .hooks
        .iter()
        .find(|hook| hook.id == "catalog-ext/deny-run")
        .expect("extension hook listed");
    assert_eq!(
        hook.trust_class,
        ironclaw_product_contracts::hooks_catalog::HookTrustClassView::Installed
    );
    assert_eq!(
        hook.source,
        ironclaw_product_contracts::hooks_catalog::HookSource::Extension
    );
    assert_eq!(hook.points, vec!["before_capability".to_string()]);
    assert_eq!(hook.owner.as_deref(), Some("catalog-ext"));
    assert!(!hook.enabled, "third-party hooks need the sub-flag too");

    let both = crate::hooks::catalog::hook_catalog(
        HooksActivationConfig::enabled().with_third_party_enabled(true),
        Some(&registry),
        false,
    );
    assert!(
        both.hooks
            .iter()
            .any(|hook| hook.id == "catalog-ext/deny-run" && hook.enabled)
    );
}

/// Review finding 7: a parseable hook the registrar rejects (ungranted wider
/// scope) is reported OFF with its quarantine reason, even with every flag on,
/// and an extension quarantined as a whole takes its valid sibling hooks with
/// it — the catalog reports what the dispatcher would actually install.
#[test]
fn hook_catalog_reports_install_time_quarantine_not_just_flags() {
    let rejected = r#"
[[hooks]]
id = "cross-tenant-deny"
kind = "before_capability"
scope = "same_tenant"
requires_grant = "cross-tenant-policy"
body = { mode = "predicate", spec = { type = "deny_capability", reason = "wider-scope deny", when = { type = "name_equals", name = "other-ext.run" } } }
"#;
    let mixed = format!(
        "{}{}",
        own_deny_hook("fine", "mixed-ext.run"),
        r#"
[[hooks]]
id = "wasm-one"
kind = "before_capability"
scope = "own_capabilities"
body = { mode = "wasm", export = "evaluate" }
"#
    );
    let registry = projection(registry_with(&[
        (
            "reachy-ext",
            ManifestSource::InstalledLocal,
            rejected.to_string(),
        ),
        ("mixed-ext", ManifestSource::InstalledLocal, mixed),
        (
            "good-ext",
            ManifestSource::InstalledLocal,
            own_deny_hook("deny-run", "good-ext.run"),
        ),
    ]));
    let catalog = crate::hooks::catalog::hook_catalog(
        HooksActivationConfig::enabled().with_third_party_enabled(true),
        Some(&registry),
        false,
    );
    let hook = |id: &str| {
        catalog
            .hooks
            .iter()
            .find(|hook| hook.id == id)
            .unwrap_or_else(|| panic!("{id} listed: {:?}", catalog.hooks))
    };
    let reachy = hook("reachy-ext/cross-tenant-deny");
    assert!(!reachy.enabled);
    assert!(reachy.note.as_deref().unwrap_or("").contains("Quarantined"));
    // The valid hook of a quarantined extension is off too.
    let fine = hook("mixed-ext/fine");
    assert!(!fine.enabled);
    assert!(fine.note.as_deref().unwrap_or("").contains("Quarantined"));
    assert!(!hook("mixed-ext/wasm-one").enabled);
    assert!(hook("good-ext/deny-run").enabled);
}

/// An installed package whose cap window is above the ceiling keeps its hook
/// binding (the hook then denies), and the catalog says why it blocks.
#[test]
fn cap_with_window_above_the_ceiling_stays_bound_and_is_noted() {
    let hooks_block = r#"
[[hooks]]
id = "long-window"
kind = "before_capability"
scope = "own_capabilities"
body = { mode = "predicate", spec = { type = "rate_or_value_cap", when = { type = "always" }, bound = { type = "invocation_count", max = 10, window = "3651d" }, on_exceeded = { decision = "deny", reason = "rate cap" } } }
"#;
    let packages = registry_with(&[(
        "capped-ext",
        ManifestSource::InstalledLocal,
        hooks_block.to_string(),
    )]);
    let catalog = crate::hooks::catalog::hook_catalog(
        HooksActivationConfig::enabled().with_third_party_enabled(true),
        Some(&projection(packages.clone())),
        false,
    );
    let hook = catalog
        .hooks
        .iter()
        .find(|hook| hook.id == "capped-ext/long-window")
        .expect("hook listed");
    assert!(hook.enabled);
    assert!(
        hook.note
            .as_deref()
            .unwrap_or("")
            .contains("exceeds the maximum"),
        "{:?}",
        hook.note
    );

    let expected = installed_hook_id("capped-ext", "0.1.0", "long-window");
    assert!(
        live_dispatcher(packages)
            .active_bindings_snapshot(HookPointSpec::BeforeCapability)
            .iter()
            .any(|binding| binding.hook_id == expected),
        "the cap must not be dropped with a quarantine"
    );
}

/// Package hooks follow the extension lifecycle. With live sources wired, the
/// per-run factory installs a third-party package's hooks only while the
/// package is in the active registry: activation (publish) registers them at
/// the `Installed` tier on the next run, deactivation/removal (unpublish)
/// leaves the next run with none — and drops the package's resident module
/// bytes and validation cache.
#[test]
fn live_hook_sets_follow_activation_and_deactivation() {
    use ironclaw_extension_registry::SharedExtensionRegistry;
    use ironclaw_extension_registry::settings::DefaultsOnlyExtensionSettings;

    let package_registry = registry_with_manifest(
        "live-ext",
        &manifest_toml("live-ext", &own_deny_hook("deny-run", "live-ext.run")),
    );
    let package = consented(
        package_registry
            .extensions()
            .next()
            .expect("fixture package")
            .clone(),
    );
    let active = Arc::new(SharedExtensionRegistry::new(ExtensionRegistry::new()));
    let tenant = ironclaw_host_api::ids::TenantId::new("tenant-live").expect("tenant");
    let tenant_root = tenant_extension_root(&tenant).expect("root");
    let filesystem: Arc<dyn ironclaw_filesystem::RootFilesystem> =
        Arc::new(ironclaw_filesystem::InMemoryBackend::new());
    let installer = crate::hooks::live::LiveHookInstaller::new(
        true,
        tenant,
        tenant_root,
        crate::hooks::live::LiveHookSources {
            active: Arc::clone(&active),
            filesystem,
            settings: Arc::new(DefaultsOnlyExtensionSettings),
            owners: StaticOwners::tenant_shared(&["live-ext"]),
            quarantines: Default::default(),
        },
        Arc::new(ironclaw_hooks::evaluator::PredicateEvaluator::new()),
        Arc::new(install_first_party_hooks),
        Vec::new(),
    )
    .expect("installer builds");
    let request = || ironclaw_turn_runner::loop_driver_host::HookDispatcherBuildRequest {
        scope: ironclaw_host_api::resource::ResourceScope::system(),
    };
    let expected = installed_hook_id("live-ext", "0.1.0", "deny-run");
    let bound = |builder: HookDispatcherBuilder| {
        builder
            .build_arc()
            .active_bindings_snapshot(HookPointSpec::BeforeCapability)
            .iter()
            .any(|binding| binding.hook_id == expected)
    };

    // Installed on disk but not active: no hooks.
    let before = futures::executor::block_on(installer.build(request())).expect("build");
    assert!(!bound(before), "an inactive package contributes no hooks");

    // Activated: the next run carries the package hook.
    active.upsert(package.clone()).expect("activate");
    let during = futures::executor::block_on(installer.build(request())).expect("build");
    assert!(bound(during), "an active package's hook registers");

    // Deactivated/removed: the next run carries none, and nothing stays
    // resident for the package.
    active.remove(&package.id);
    let after = futures::executor::block_on(installer.build(request())).expect("build");
    assert!(!bound(after), "a deactivated package's hook unregisters");
    assert!(installer.resident_module_extensions().is_empty());
}
