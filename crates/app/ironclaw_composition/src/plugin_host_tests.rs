use std::sync::Mutex;

use ironclaw_assistant::orchestration::RunPlugins;
use ironclaw_extension_host::ActiveExtensionCapability;
use ironclaw_extension_host::capability_surface::ExtensionCapabilitySurface;
use ironclaw_extension_registry::{
    ExtensionManifest, ExtensionPackage, InstallationOwner, ManifestSource,
};
use ironclaw_host_api::capability::{CapabilityDescriptor, EffectKind};
use ironclaw_host_api::{
    dispatch::DispatchFailureDetail,
    host_port::HostPortCatalog,
    host_remediation::HostRemediation,
    ids::{RunId, TenantId, ThreadId, UserId},
    path::VirtualPath,
    result_meta::FailureKind,
    safe_summary::SafeSummary,
};
use ironclaw_host_runtime::{
    CancelRuntimeWorkOutcome, CancelRuntimeWorkRequest, CapabilitySurfaceVersion, HostRuntimeError,
    HostRuntimeHealth, HostRuntimeStatus, RuntimeApprovalResume, RuntimeCapabilityCompleted,
    RuntimeCapabilityFailure, RuntimeInvocation, RuntimeStatusRequest, VisibleCapabilityRequest,
    VisibleCapabilitySurface,
};
use ironclaw_orchestrator::model::ThreadScope;
use serde_json::json;

use super::*;

fn package(id: &str, tool: &str, effects: &str) -> ExtensionPackage {
    let toml = format!(
        r#"
schema_version = "reborn.extension_manifest.v2"
id = "{id}"
name = "{id} plugin"
version = "0.1.0"
description = "Does {id} things."
trust = "third_party"

[runtime]
kind = "wasm"
module = "wasm/{id}.wasm"

[[host_api]]
id = "ironclaw.capability_provider/v1"
section = "capability_provider.tools"

[capability_provider.tools]

[[capability_provider.tools.capabilities]]
id = "{id}.{tool}"
description = "{tool}"
effects = [{effects}]
default_permission = "ask"
visibility = "model"
input_schema_ref = "schemas/{tool}.input.json"
output_schema_ref = "schemas/{tool}.output.json"
"#
    );
    let mut contracts = ironclaw_extension_registry::HostApiContractRegistry::new();
    contracts
        .register(Arc::new(
            ironclaw_extension_registry::CapabilityProviderHostApiContract::new().unwrap(),
        ))
        .unwrap();
    let manifest = ExtensionManifest::parse(
        &toml,
        ManifestSource::HostBundled,
        &HostPortCatalog::empty(),
        &contracts,
    )
    .unwrap();
    ExtensionPackage::from_manifest(
        manifest,
        VirtualPath::new(format!("/system/extensions/{id}")).unwrap(),
    )
    .unwrap()
}

/// Records invocations; shows the `visible` descriptors a request holds
/// grants for, with a schema the host "resolved" (as packaged tools' `$ref`
/// schemas are), and records each visibility probe.
#[derive(Default)]
struct RecordingRuntime {
    requests: Mutex<Vec<RuntimeInvocation>>,
    visible: Mutex<Vec<CapabilityDescriptor>>,
    probes: Mutex<Vec<VisibleCapabilityRequest>>,
    /// When set, every invocation fails with this.
    fail_with: Mutex<Option<RuntimeCapabilityFailure>>,
}

fn resolved(id: &CapabilityId) -> serde_json::Value {
    json!({"type": "object", "properties": {"resolved_for": {"type": "string"}}, "x": id.as_str()})
}

#[async_trait]
impl HostRuntime for RecordingRuntime {
    async fn invoke_capability(
        &self,
        request: RuntimeInvocation,
    ) -> Result<RuntimeCapabilityOutcome, HostRuntimeError> {
        let capability_id = request.1.clone();
        self.requests.lock().unwrap().push(request);
        if let Some(failure) = self.fail_with.lock().unwrap().clone() {
            return Ok(RuntimeCapabilityOutcome::Failed(failure));
        }
        Ok(RuntimeCapabilityOutcome::Completed(Box::new(
            RuntimeCapabilityCompleted {
                capability_id,
                output: json!({"ok": true}),
                display_preview: None,
                usage: Default::default(),
            },
        )))
    }

    async fn resume_capability(
        &self,
        _request: RuntimeApprovalResume,
    ) -> Result<RuntimeCapabilityOutcome, HostRuntimeError> {
        Err(HostRuntimeError::unavailable("not used"))
    }

    async fn visible_capabilities(
        &self,
        request: VisibleCapabilityRequest,
    ) -> Result<VisibleCapabilitySurface, HostRuntimeError> {
        let granted: Vec<CapabilityId> = request
            .context
            .grants
            .grants
            .iter()
            .map(|g| g.capability.clone())
            .collect();
        self.probes.lock().unwrap().push(request);
        let capabilities = self
            .visible
            .lock()
            .unwrap()
            .iter()
            .filter(|d| granted.contains(&d.id))
            .map(|d| {
                let mut descriptor = d.clone();
                descriptor.parameters_schema = resolved(&d.id);
                ironclaw_host_runtime::VisibleCapability {
                    descriptor,
                    description_trust: Default::default(),
                    access: ironclaw_host_runtime::VisibleCapabilityAccess::Available,
                    estimated_resources: Default::default(),
                }
            })
            .collect();
        Ok(VisibleCapabilitySurface {
            version: CapabilitySurfaceVersion::new("plugin-host:v1").unwrap(),
            capabilities,
        })
    }

    async fn cancel_work(
        &self,
        _request: CancelRuntimeWorkRequest,
    ) -> Result<CancelRuntimeWorkOutcome, HostRuntimeError> {
        Ok(CancelRuntimeWorkOutcome::default())
    }

    async fn runtime_status(
        &self,
        _request: RuntimeStatusRequest,
    ) -> Result<HostRuntimeStatus, HostRuntimeError> {
        Ok(HostRuntimeStatus::default())
    }

    async fn health(&self) -> Result<HostRuntimeHealth, HostRuntimeError> {
        Ok(HostRuntimeHealth::default())
    }
}

/// github (tenant-wide), mine (alice's own), payments (financial).
fn host() -> (Arc<RecordingRuntime>, RuntimePluginHost) {
    let registry = Arc::new(SharedExtensionRegistry::new(ExtensionRegistry::new()));
    let alice = UserId::new("alice").unwrap();
    let mut active = Vec::new();
    for (id, tool, effects, owner) in [
        (
            "github",
            "create_issue",
            r#""network""#,
            InstallationOwner::Tenant,
        ),
        (
            "mine",
            "notes",
            r#""network""#,
            InstallationOwner::user(alice),
        ),
        (
            "payments",
            "charge",
            r#""network", "financial""#,
            InstallationOwner::Tenant,
        ),
    ] {
        let package = package(id, tool, effects);
        for descriptor in &package.capabilities {
            active.push(ActiveExtensionCapability::from_descriptor(
                descriptor,
                owner.clone(),
            ));
        }
        registry.insert(package).unwrap();
    }
    let runtime = Arc::new(RecordingRuntime::default());
    // The host shows everything but payments (as for a tool disabled in
    // Settings).
    *runtime.visible.lock().unwrap() = registry
        .snapshot()
        .capabilities()
        .filter(|d| d.id.as_str() != "payments.charge")
        .cloned()
        .collect();
    let host = RuntimePluginHost::new(
        runtime.clone(),
        registry,
        ExtensionCapabilitySurfaceSource::from_surface(
            ExtensionCapabilitySurface::from_active_capabilities(active),
        ),
    );
    (runtime, host)
}

fn scope(user: &str) -> ThreadScope {
    ThreadScope {
        tenant_id: TenantId::new("t1").unwrap(),
        user_id: UserId::new(user).unwrap(),
        agent_id: None,
        project_id: None,
    }
}

fn call(user: &str, capability: &str) -> PluginCall {
    PluginCall {
        scope: scope(user),
        thread_id: ThreadId::new("cli-thread").unwrap(),
        run_id: RunId::new(),
        capability: CapabilityId::new(capability).unwrap(),
        input: json!({"title": "x"}),
        still_live: Arc::new(|| true),
    }
}

/// CLI agents see what the host shows the thread's owner: owner-filtered
/// grants, authorized (payments is refused here), schemas as the host
/// resolved them, names from the package.
#[tokio::test]
async fn plugins_are_what_the_host_shows_the_owner() {
    let (runtime, host) = host();
    let alice = host.plugins(&scope("alice")).await.unwrap();
    let ids: Vec<&str> = alice.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["github", "mine"]);
    assert_eq!(alice[0].name, "github plugin");
    assert_eq!(alice[0].description, "Does github things.");
    assert_eq!(alice[0].tools[0].id.as_str(), "github.create_issue");
    assert_eq!(
        alice[0].tools[0].parameters_schema,
        resolved(&alice[0].tools[0].id)
    );
    let probe = runtime.probes.lock().unwrap().remove(0);
    assert_eq!(probe.context.user_id.as_str(), "alice");
    assert!(
        probe
            .provider_trust
            .contains_key(&ExtensionId::new("github").unwrap())
    );

    let bob = host.plugins(&scope("bob")).await.unwrap();
    assert!(bob.iter().all(|p| p.id.as_str() != "mine"));
}

/// The call the kernel receives: a loop-run origin on the thread's run,
/// granted to the CLI principal for exactly one invocation of exactly
/// this capability, with its effects (so the kernel reads it as the
/// person's one-shot approval).
#[tokio::test]
async fn a_cli_call_reaches_the_kernel_as_a_one_shot_loop_run() {
    let (runtime, host) = host();
    let request = call("alice", "github.create_issue");
    let run_id = request.run_id;
    let outcome = host.call(request).await;
    assert_eq!(outcome, PluginCallOutcome::Completed(json!({"ok": true})));

    let requests = runtime.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let (context, capability, _, input) = &requests[0];
    assert_eq!(capability.as_str(), "github.create_issue");
    assert_eq!(input, &json!({"title": "x"}));
    assert_eq!(context.origin, Some(InvocationOrigin::LoopRun(run_id)));
    assert_eq!(context.run_id, Some(run_id));
    assert_eq!(
        context.thread_id.as_ref().map(|t| t.as_str()),
        Some("cli-thread")
    );
    assert_eq!(context.resource_scope.thread_id, context.thread_id);
    assert_eq!(context.user_id.as_str(), "alice");
    assert_eq!(context.grants.grants.len(), 1);
    let grant = &context.grants.grants[0];
    assert_eq!(grant.capability.as_str(), "github.create_issue");
    assert_eq!(grant.constraints.max_invocations, Some(1));
    assert_eq!(
        grant.grantee,
        ironclaw_host_api::scope::Principal::Extension(context.extension_id.clone())
    );
    assert_eq!(
        grant.issued_by,
        ironclaw_host_api::scope::Principal::HostRuntime
    );
    assert_eq!(grant.constraints.allowed_effects, vec![EffectKind::Network]);
    context.validate().unwrap();
}

#[tokio::test]
async fn refused_calls_never_reach_the_kernel() {
    let (runtime, host) = host();
    // Another user's private plugin.
    assert!(matches!(
        host.call(call("bob", "mine.notes")).await,
        PluginCallOutcome::Unavailable(_)
    ));
    // Not installed.
    assert!(matches!(
        host.call(call("alice", "jira.create")).await,
        PluginCallOutcome::Unavailable(_)
    ));
    // A hard-floor effect would ask twice: it runs only in a ZLO agent thread.
    assert_eq!(
        host.call(call("alice", "payments.charge")).await,
        PluginCallOutcome::NeedsApproval
    );
    assert!(runtime.requests.lock().unwrap().is_empty());
}

/// The production registry also holds the host's builtin package: neither
/// the run's plugin list nor the ids a profile leaves on demand may treat it
/// as a plugin, or loading "builtin" would restore a tool the profile left out.
#[tokio::test]
async fn builtins_are_never_plugins_and_only_visible_tools_are_offered() {
    let mut registry = crate::factory::builtin_extension_registry().unwrap();
    let builtin_ids: Vec<CapabilityId> = registry.capabilities().map(|c| c.id.clone()).collect();
    assert!(!builtin_ids.is_empty());
    let github = package("github", "create_issue", r#""network""#);
    let active: Vec<ActiveExtensionCapability> = github
        .capabilities
        .iter()
        .map(|d| ActiveExtensionCapability::from_descriptor(d, InstallationOwner::Tenant))
        .collect();
    registry.insert(github).unwrap();
    let surface = ExtensionCapabilitySurface::from_active_capabilities(active);

    // Grants as a run holds them: every builtin plus the extension's.
    let grantee = ExtensionId::new("agent").unwrap();
    let mut grants = surface.grants(&grantee, &UserId::new("alice").unwrap());
    let template = grants[0].clone();
    for id in &builtin_ids {
        let mut grant = template.clone();
        grant.capability = id.clone();
        grants.push(grant);
    }

    let plugins = run_plugin_infos(&grants, &surface, &registry);
    let ids: Vec<&str> = plugins.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["github"]);

    // What a run is offered is what the host shows it, probed with the
    // candidates' own grants only; a refused tool is not offered.
    let runtime = RecordingRuntime::default();
    let request = VisibleCapabilityRequest::new(
        super::cli_context(&scope("alice"), None, None, grantee.clone(), Vec::new()),
        ironclaw_host_runtime::SurfaceKind::new("agent_loop").unwrap(),
    );
    let run = |plugins: Vec<PluginInfo>| {
        RunPlugins::new(
            ThreadId::new("t").unwrap(),
            ironclaw_assistant::orchestration::ThreadPlugins {
                on_demand: plugins,
                ..Default::default()
            },
        )
    };
    let refused = offer_visible(&runtime, &request, &grants, run(plugins.clone())).await;
    assert!(refused.is_empty());
    let probe = runtime.probes.lock().unwrap().remove(0);
    let probed: Vec<&str> = probe
        .context
        .grants
        .grants
        .iter()
        .map(|g| g.capability.as_str())
        .collect();
    assert_eq!(probed, ["github.create_issue"]);
    *runtime.visible.lock().unwrap() = plugins[0].tools.clone();
    let offered = offer_visible(&runtime, &request, &grants, run(plugins)).await;
    assert_eq!(offered.candidate_tools().len(), 1);

    // The on-demand id set is the active extensions', never a builtin.
    let host = RuntimePluginHost::new(
        Arc::new(RecordingRuntime::default()),
        Arc::new(SharedExtensionRegistry::new(registry)),
        ExtensionCapabilitySurfaceSource::from_surface(surface),
    );
    let on_demand = host.plugin_capability_ids().await.unwrap();
    assert_eq!(
        on_demand,
        vec![CapabilityId::new("github.create_issue").unwrap()]
    );
}

/// A turn stopped while the host looked the call up: never dispatched.
#[tokio::test]
async fn a_call_whose_turn_stopped_is_not_dispatched() {
    let (runtime, host) = host();
    let mut stopped = call("alice", "github.create_issue");
    stopped.still_live = Arc::new(|| false);
    assert!(matches!(
        host.call(stopped).await,
        PluginCallOutcome::Failed(_)
    ));
    assert!(runtime.requests.lock().unwrap().is_empty());
}

/// A failed call whose failure carries the host's fix (e.g. "add the OAuth
/// client credentials in Settings → Extensions"): the CLI agent's tool
/// result names both what went wrong and that fix, whether the remediation
/// rides the failure directly or under a host summary.
#[tokio::test]
async fn a_failed_call_carries_the_hosts_fix_to_the_cli_agent() {
    const FIX: &str = "Add the OAuth client credentials in Settings → Extensions, then try again.";
    let remediation = || DispatchFailureDetail::HostRemediation {
        text: HostRemediation::new(FIX).unwrap(),
    };
    let capability = CapabilityId::new("github.create_issue").unwrap();
    let direct = RuntimeCapabilityFailure::new(
        capability.clone(),
        FailureKind::OperationFailed,
        Some("extension is not connected".into()),
    )
    .with_detail(remediation());
    let nested =
        RuntimeCapabilityFailure::new(capability.clone(), FailureKind::Authorization, None)
            .with_detail(DispatchFailureDetail::HostSummary {
                summary: SafeSummary::new("sign-in is not set up").unwrap(),
                detail: Some(Box::new(remediation())),
            });

    for (failure, cause) in [
        (direct, "extension is not connected"),
        (nested, "sign-in is not set up"),
    ] {
        let (runtime, host) = host();
        *runtime.fail_with.lock().unwrap() = Some(failure);
        let PluginCallOutcome::Failed(text) = host.call(call("alice", "github.create_issue")).await
        else {
            panic!("a failed call is Failed");
        };
        assert!(text.starts_with(cause), "{text}");
        assert!(text.contains(FIX), "the host's fix is dropped: {text}");
    }

    // Without a remediation the text is the cause alone.
    let (runtime, host) = host();
    *runtime.fail_with.lock().unwrap() = Some(RuntimeCapabilityFailure::new(
        capability,
        FailureKind::OperationFailed,
        Some("no such issue".into()),
    ));
    assert_eq!(
        host.call(call("alice", "github.create_issue")).await,
        PluginCallOutcome::Failed("no such issue".into())
    );
}
