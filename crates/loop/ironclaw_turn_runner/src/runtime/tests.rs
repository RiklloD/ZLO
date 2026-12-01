use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use super::{
    DefaultPlannedRuntimeConfig, REBORN_TOOL_DISCLOSURE_PROFILE_PINS_ENV,
    RuntimeProfiledCapabilityPortFactory, SCHEDULED_TRIGGER_DENIED_CAPABILITY_IDS,
    ToolDisclosureCapabilityDecorator, ToolDisclosureMode, parse_tool_disclosure_profile_pins,
    scheduler_permit_count, turn_run_scheduler_config,
};
use async_trait::async_trait;
use ironclaw_host_api::{
    capability_surface::CapabilitySurfacePolicy,
    execution_policy::TurnExecutionPolicy,
    ids::{AgentId, CapabilityId, ProjectId, TenantId, ThreadId, UserId},
    resolution::{Resolution, ResolutionBatch},
    runtime::RuntimeKind,
    turn::{ProductTurnContext, TurnOriginKind, TurnOwner},
};
use ironclaw_host_runtime::{
    TRIGGER_CREATE_CAPABILITY_ID, TRIGGER_LIST_CAPABILITY_ID, TRIGGER_PAUSE_CAPABILITY_ID,
    TRIGGER_REMOVE_CAPABILITY_ID, TRIGGER_RESUME_CAPABILITY_ID, TRIGGER_RUN_CAPABILITY_ID,
};
use ironclaw_loop_contracts::{
    AgentLoopHostError, AgentLoopHostErrorKind, CapabilityDescriptorView,
    CapabilitySurfaceProfileId, CapabilitySurfaceVersion, InMemoryRunProfileResolver,
    LoopCapabilityPort, LoopRequest, LoopRequestBatch, LoopRunContext, RunProfileResolutionRequest,
    RunProfileResolver, VisibleCapabilityRequest, VisibleCapabilitySurface,
};
use ironclaw_turns::{TurnId, TurnRunId, TurnScope};

use ironclaw_loop_host::{
    CapabilityResolveError, CapabilitySurfaceProfileResolver, DecoratingLoopCapabilityPortFactory,
    LoopCapabilityPortDecorator, LoopCapabilityPortFactory,
};

#[test]
fn planned_runtime_wires_fifteen_second_heartbeat_and_three_failure_budget() {
    let scheduler_config = turn_run_scheduler_config(&DefaultPlannedRuntimeConfig::default());
    assert_eq!(
        scheduler_config.runner_heartbeat_interval(),
        std::time::Duration::from_secs(15)
    );
    assert_eq!(scheduler_config.max_consecutive_heartbeat_failures(), 3);
}

#[test]
fn scheduler_permit_count_unlimited_uses_max_permits() {
    // `None` is the "no global throttle" sentinel — the scheduler semaphore
    // must be sized to the largest value tokio accepts, and `Semaphore::new`
    // must not panic on it.
    let permits = scheduler_permit_count(None);
    assert_eq!(permits, tokio::sync::Semaphore::MAX_PERMITS);
    // Constructing the semaphore with this count must not panic.
    let _ = tokio::sync::Semaphore::new(permits);
}

#[test]
fn scheduler_permit_count_bounded_passes_through() {
    let permits = scheduler_permit_count(Some(std::num::NonZeroUsize::new(7).expect("non-zero")));
    assert_eq!(permits, 7);
}

#[test]
fn scheduler_permit_count_saturates_above_max_permits() {
    // A direct composition caller passing more permits than tokio accepts must
    // not panic the scheduler; it saturates to the ceiling instead.
    let over =
        std::num::NonZeroUsize::new(tokio::sync::Semaphore::MAX_PERMITS + 1).expect("non-zero");
    let permits = scheduler_permit_count(Some(over));
    assert_eq!(permits, tokio::sync::Semaphore::MAX_PERMITS);
    // Must not panic.
    let _ = tokio::sync::Semaphore::new(permits);
}

#[test]
fn profile_pin_config_parses_typed_capability_ids() {
    let parsed = parse_tool_disclosure_profile_pins(
        r#"{"interactive_tools":["github.search_code","gmail.list_messages"]}"#,
    )
    .expect("valid profile-pin configuration");

    assert_eq!(
        parsed
            [&CapabilitySurfaceProfileId::new("interactive_tools").expect("valid test profile id")]
            .iter()
            .map(CapabilityId::as_str)
            .collect::<Vec<_>>(),
        vec!["github.search_code", "gmail.list_messages"]
    );
}

#[test]
fn profile_pin_config_rejects_the_entire_map_when_any_id_is_invalid() {
    assert!(
        parse_tool_disclosure_profile_pins(
            r#"{"interactive_tools":["github.search_code"],"mission":["invalid"]}"#,
        )
        .is_err()
    );
    assert!(parse_tool_disclosure_profile_pins("[]").is_err());
    assert!(
        parse_tool_disclosure_profile_pins(r#"{"INVALID PROFILE":["github.search_code"]}"#,)
            .is_err(),
        "profile identities must be validated at the environment boundary"
    );
}

#[test]
fn profile_pin_environment_rejects_invalid_configuration_at_runtime_startup() {
    const CHILD_MARKER: &str = "IRONCLAW_PROFILE_PIN_CONFIG_TEST_CHILD";
    if std::env::var_os(CHILD_MARKER).is_some() {
        let error = DefaultPlannedRuntimeConfig::try_from_env()
            .expect_err("invalid profile pins must reject runtime configuration");
        assert!(
            error.to_string().contains("is invalid"),
            "startup error must retain configuration context: {error}"
        );
        return;
    }

    for invalid in ["{", r#"{"interactive_tools":["invalid"]}"#] {
        let output =
            std::process::Command::new(std::env::current_exe().expect("current test executable"))
                .args([
                    "profile_pin_environment_rejects_invalid_configuration_at_runtime_startup",
                    "--nocapture",
                ])
                .env(CHILD_MARKER, "1")
                .env(REBORN_TOOL_DISCLOSURE_PROFILE_PINS_ENV, invalid)
                .output()
                .expect("child test process executes");
        assert!(
            output.status.success(),
            "runtime startup must reject invalid pin config: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

async fn test_run_context() -> LoopRunContext {
    let resolved = InMemoryRunProfileResolver::default()
        .resolve_run_profile(RunProfileResolutionRequest::interactive_default())
        .await
        .unwrap();
    test_run_context_with_resolved_profile(resolved)
}

fn test_run_context_with_resolved_profile(
    resolved: ironclaw_loop_contracts::ResolvedRunProfile,
) -> LoopRunContext {
    let tenant_id = TenantId::new("tenant-runtime-test").unwrap();
    let agent_id = AgentId::new("agent-runtime-test").unwrap();
    let project_id = ProjectId::new("project-runtime-test").unwrap();
    let thread_id = ThreadId::new("thread-runtime-test").unwrap();
    let turn_scope = TurnScope::new(tenant_id, Some(agent_id), Some(project_id), thread_id);
    LoopRunContext::new(turn_scope, TurnId::new(), TurnRunId::new(), resolved)
}

/// Run context whose resolved profile carries the `scheduled_trigger`
/// capability-surface-profile id — built through the real production
/// resolver (`default_planned_run_profile_resolver`), not a hand-rolled
/// `ResolvedRunProfile`, so the test tracks the actual registration.
async fn scheduled_trigger_run_context() -> LoopRunContext {
    use crate::planned_driver_factory::default_planned_run_profile_resolver;
    use ironclaw_turns::{RunProfileId, RunProfileRequest};

    let resolver = default_planned_run_profile_resolver().expect("planned resolver should build");
    let resolved = resolver
        .resolve_run_profile(
            RunProfileResolutionRequest::interactive_default().with_requested_run_profile(
                RunProfileRequest::new(RunProfileId::scheduled_trigger().as_str()).unwrap(),
            ),
        )
        .await
        .expect("scheduled_trigger profile should resolve");
    test_run_context_with_resolved_profile(resolved)
}

struct FailingFactory {
    error: AgentLoopHostError,
}

#[async_trait]
impl LoopCapabilityPortFactory for FailingFactory {
    async fn create_capability_port(
        &self,
        _run_context: &LoopRunContext,
    ) -> Result<Arc<dyn LoopCapabilityPort>, AgentLoopHostError> {
        Err(self.error.clone())
    }
}

struct InnerPort {
    label: &'static str,
    log: Arc<Mutex<Vec<&'static str>>>,
}

#[async_trait]
impl LoopCapabilityPort for InnerPort {
    async fn visible_capabilities(
        &self,
        _request: VisibleCapabilityRequest,
    ) -> Result<VisibleCapabilitySurface, AgentLoopHostError> {
        self.log.lock().unwrap().push(self.label);
        Err(AgentLoopHostError::new(
            AgentLoopHostErrorKind::Unavailable,
            format!("{label} failed", label = self.label),
        ))
    }

    async fn invoke_capability(
        &self,
        _request: LoopRequest,
    ) -> Result<Resolution, AgentLoopHostError> {
        Err(AgentLoopHostError::new(
            AgentLoopHostErrorKind::Unavailable,
            format!("{label} unused", label = self.label),
        ))
    }

    async fn invoke_capability_batch(
        &self,
        _request: LoopRequestBatch,
    ) -> Result<ResolutionBatch, AgentLoopHostError> {
        Err(AgentLoopHostError::new(
            AgentLoopHostErrorKind::Unavailable,
            format!("{label} unused", label = self.label),
        ))
    }
}

struct LoggingDecorator {
    label: &'static str,
    log: Arc<Mutex<Vec<&'static str>>>,
}

impl LoopCapabilityPortDecorator for LoggingDecorator {
    fn decorate(
        &self,
        _run_context: &LoopRunContext,
        inner: Arc<dyn LoopCapabilityPort>,
    ) -> Arc<dyn LoopCapabilityPort> {
        Arc::new(LoggingDecoratorPort {
            label: self.label,
            log: Arc::clone(&self.log),
            inner,
        })
    }
}

struct LoggingDecoratorPort {
    label: &'static str,
    log: Arc<Mutex<Vec<&'static str>>>,
    inner: Arc<dyn LoopCapabilityPort>,
}

#[async_trait]
impl LoopCapabilityPort for LoggingDecoratorPort {
    async fn visible_capabilities(
        &self,
        request: VisibleCapabilityRequest,
    ) -> Result<VisibleCapabilitySurface, AgentLoopHostError> {
        self.log.lock().unwrap().push(self.label);
        self.inner.visible_capabilities(request).await
    }

    async fn invoke_capability(
        &self,
        request: LoopRequest,
    ) -> Result<Resolution, AgentLoopHostError> {
        self.log.lock().unwrap().push(self.label);
        self.inner.invoke_capability(request).await
    }

    async fn invoke_capability_batch(
        &self,
        request: LoopRequestBatch,
    ) -> Result<ResolutionBatch, AgentLoopHostError> {
        self.log.lock().unwrap().push(self.label);
        self.inner.invoke_capability_batch(request).await
    }
}

#[tokio::test]
async fn decorating_factory_applies_layers_in_order() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let inner = Arc::new(InnerPort {
        label: "inner",
        log: Arc::clone(&log),
    });
    let factory = DecoratingLoopCapabilityPortFactory::new(Arc::new(StaticFactory { port: inner }))
        .with_decorator(Arc::new(LoggingDecorator {
            label: "first",
            log: Arc::clone(&log),
        }))
        .with_decorator(Arc::new(LoggingDecorator {
            label: "second",
            log: Arc::clone(&log),
        }));

    let port = factory
        .create_capability_port(&test_run_context().await)
        .await
        .expect("decorated capability port");

    let error = match port.visible_capabilities(VisibleCapabilityRequest).await {
        Ok(_) => panic!("inner port should fail"),
        Err(error) => error,
    };

    assert_eq!(error.kind, AgentLoopHostErrorKind::Unavailable);
    assert_eq!(&*log.lock().unwrap(), &["second", "first", "inner"]);
}

#[tokio::test]
async fn decorating_factory_propagates_inner_error() {
    let decorate_calls = Arc::new(AtomicUsize::new(0));
    let factory = DecoratingLoopCapabilityPortFactory::new(Arc::new(FailingFactory {
        error: AgentLoopHostError::new(AgentLoopHostErrorKind::Unavailable, "inner factory failed"),
    }))
    .with_decorator(Arc::new(NoopDecorator {
        decorate_calls: Arc::clone(&decorate_calls),
    }));

    let error = match factory
        .create_capability_port(&test_run_context().await)
        .await
    {
        Ok(_) => panic!("inner error should propagate"),
        Err(error) => error,
    };

    assert_eq!(error.kind, AgentLoopHostErrorKind::Unavailable);
    assert_eq!(error.safe_summary, "inner factory failed");
    assert_eq!(decorate_calls.load(Ordering::SeqCst), 0);
}

struct StaticFactory {
    port: Arc<dyn LoopCapabilityPort>,
}

#[async_trait]
impl LoopCapabilityPortFactory for StaticFactory {
    async fn create_capability_port(
        &self,
        _run_context: &LoopRunContext,
    ) -> Result<Arc<dyn LoopCapabilityPort>, AgentLoopHostError> {
        Ok(Arc::clone(&self.port))
    }
}

struct RecordingSurfacePolicyFactory {
    port: Arc<dyn LoopCapabilityPort>,
    policies: Arc<Mutex<Vec<CapabilitySurfacePolicy>>>,
}

#[async_trait]
impl LoopCapabilityPortFactory for RecordingSurfacePolicyFactory {
    async fn create_capability_port(
        &self,
        _run_context: &LoopRunContext,
    ) -> Result<Arc<dyn LoopCapabilityPort>, AgentLoopHostError> {
        Ok(Arc::clone(&self.port))
    }

    async fn create_capability_port_with_surface_policy(
        &self,
        _run_context: &LoopRunContext,
        surface_policy: Arc<CapabilitySurfacePolicy>,
    ) -> Result<Arc<dyn LoopCapabilityPort>, AgentLoopHostError> {
        self.policies
            .lock()
            .unwrap()
            .push(surface_policy.as_ref().clone());
        Ok(Arc::clone(&self.port))
    }
}

struct NoopDecorator {
    decorate_calls: Arc<AtomicUsize>,
}

impl LoopCapabilityPortDecorator for NoopDecorator {
    fn decorate(
        &self,
        _run_context: &LoopRunContext,
        inner: Arc<dyn LoopCapabilityPort>,
    ) -> Arc<dyn LoopCapabilityPort> {
        self.decorate_calls.fetch_add(1, Ordering::SeqCst);
        inner
    }
}

struct CountingSurfaceResolver {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl CapabilitySurfaceProfileResolver for CountingSurfaceResolver {
    async fn resolve(
        &self,
        _run_context: &LoopRunContext,
    ) -> Result<CapabilitySurfacePolicy, CapabilityResolveError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(CapabilitySurfacePolicy::allow_all())
    }
}

struct UnusedResultWriter;

#[async_trait]
impl ironclaw_loop_host::LoopCapabilityResultWriter for UnusedResultWriter {
    async fn write_capability_result(
        &self,
        _write: ironclaw_loop_host::CapabilityResultWrite<'_>,
    ) -> Result<ironclaw_loop_host::CapabilityWriteResult, AgentLoopHostError> {
        Err(AgentLoopHostError::new(
            AgentLoopHostErrorKind::Unavailable,
            "unused in profile-resolution test",
        ))
    }
}

#[tokio::test]
async fn profiled_factory_resolves_policy_once_with_tool_disclosure() {
    let calls = Arc::new(AtomicUsize::new(0));
    let decorate_calls = Arc::new(AtomicUsize::new(0));
    let policies = Arc::new(Mutex::new(Vec::new()));
    let denied_id = CapabilityId::new("demo.denied").expect("valid capability id");
    let inner = Arc::new(InnerPort {
        label: "inner",
        log: Arc::new(Mutex::new(Vec::new())),
    });
    let factory = RuntimeProfiledCapabilityPortFactory {
        inner: Arc::new(RecordingSurfacePolicyFactory {
            port: inner,
            policies: Arc::clone(&policies),
        }),
        surface_resolver: Arc::new(CountingSurfaceResolver {
            calls: Arc::clone(&calls),
        }),
        spawn_decorator: Arc::new(NoopDecorator {
            decorate_calls: Arc::clone(&decorate_calls),
        }),
        tool_disclosure_decorator: Some(Arc::new(ToolDisclosureCapabilityDecorator::new(
            Arc::new(UnusedResultWriter),
            ToolDisclosureMode::Bridged,
            Arc::default(),
        ))),
        global_denied: vec![denied_id.clone()],
        scheduled_trigger_denied: Vec::new(),
        unbound_denied: Vec::new(),
        unattended_denied: Vec::new(),
        declarations_thread_service: Arc::new(
            ironclaw_threads::InMemorySessionThreadService::default(),
        ),
        tool_disclosure_profile_pins: HashMap::new(),
    };

    factory
        .create_capability_port(&test_run_context().await)
        .await
        .expect("profiled capability port should build");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "one resolved policy must be shared by disclosure and enforcement"
    );
    let policies = policies.lock().unwrap();
    assert_eq!(
        policies.len(),
        1,
        "the resolved policy is passed inward once"
    );
    assert!(
        !policies[0].permits_capability_id(&denied_id),
        "the host-visible request must receive the final deny-subtracted policy"
    );
}

#[tokio::test]
async fn structured_trigger_allowlist_narrows_the_canonical_surface_policy() {
    let policies = Arc::new(Mutex::new(Vec::new()));
    let allowed = CapabilityId::new("demo.allowed").expect("allowed id");
    let excluded = CapabilityId::new("demo.excluded").expect("excluded id");
    let inner = Arc::new(InnerPort {
        label: "inner",
        log: Arc::new(Mutex::new(Vec::new())),
    });
    let factory = RuntimeProfiledCapabilityPortFactory {
        inner: Arc::new(RecordingSurfacePolicyFactory {
            port: inner,
            policies: Arc::clone(&policies),
        }),
        surface_resolver: Arc::new(CountingSurfaceResolver {
            calls: Arc::new(AtomicUsize::new(0)),
        }),
        spawn_decorator: Arc::new(NoopDecorator {
            decorate_calls: Arc::new(AtomicUsize::new(0)),
        }),
        tool_disclosure_decorator: None,
        global_denied: Vec::new(),
        scheduled_trigger_denied: Vec::new(),
        unbound_denied: Vec::new(),
        unattended_denied: Vec::new(),
        declarations_thread_service: Arc::new(
            ironclaw_threads::InMemorySessionThreadService::default(),
        ),
        tool_disclosure_profile_pins: HashMap::new(),
    };
    let mut context = test_run_context().await;
    let mut product_context = ProductTurnContext::new(
        TurnOriginKind::ScheduledTrigger,
        None,
        None,
        TurnOwner::Personal {
            user: UserId::new("user-runtime-test").expect("user id"),
        },
    );
    product_context.execution_policy = Some(TurnExecutionPolicy {
        allowed_capability_ids: Some(vec![allowed.clone()]),
        required_skills: Vec::new(),
        ..TurnExecutionPolicy::default()
    });
    context.product_context = Some(product_context);

    factory
        .create_capability_port(&context)
        .await
        .expect("profiled capability port");

    let policies = policies.lock().unwrap();
    assert!(policies[0].permits_capability_id(&allowed));
    assert!(!policies[0].permits_capability_id(&excluded));
}

/// A trusted trigger fire resolves through the production profile resolver
/// to the `scheduled_trigger` profile, and its one policy is marked
/// unattended with exactly what the automation declared; an interactive run
/// is not. (`SyntheticCapability::admitted_by` reads the mark.)
#[tokio::test]
async fn scheduled_trigger_runs_resolve_to_an_unattended_policy_with_their_declarations() {
    let policies = Arc::new(Mutex::new(Vec::new()));
    let factory = RuntimeProfiledCapabilityPortFactory {
        inner: Arc::new(RecordingSurfacePolicyFactory {
            port: Arc::new(InnerPort {
                label: "inner",
                log: Arc::new(Mutex::new(Vec::new())),
            }),
            policies: Arc::clone(&policies),
        }),
        surface_resolver: Arc::new(CountingSurfaceResolver {
            calls: Arc::new(AtomicUsize::new(0)),
        }),
        spawn_decorator: Arc::new(NoopDecorator {
            decorate_calls: Arc::new(AtomicUsize::new(0)),
        }),
        tool_disclosure_decorator: None,
        global_denied: Vec::new(),
        scheduled_trigger_denied: Vec::new(),
        unbound_denied: Vec::new(),
        unattended_denied: Vec::new(),
        declarations_thread_service: Arc::new(
            ironclaw_threads::InMemorySessionThreadService::default(),
        ),
        tool_disclosure_profile_pins: HashMap::new(),
    };
    let declared = CapabilityId::new("computer_use.engine.list_windows").expect("id");
    let fire = |execution_policy: Option<TurnExecutionPolicy>| async move {
        let mut context = scheduled_trigger_run_context().await;
        let mut product_context = ProductTurnContext::new(
            TurnOriginKind::ScheduledTrigger,
            None,
            None,
            TurnOwner::Personal {
                user: UserId::new("user-runtime-test").expect("user id"),
            },
        );
        product_context.execution_policy = execution_policy;
        context.product_context = Some(product_context);
        context
    };

    factory
        .create_capability_port(&test_run_context().await)
        .await
        .expect("interactive port");
    factory
        .create_capability_port(&fire(None).await)
        .await
        .expect("undeclared fire port");
    factory
        .create_capability_port(
            &fire(Some(TurnExecutionPolicy {
                allowed_capability_ids: Some(vec![declared.clone()]),
                ..TurnExecutionPolicy::default()
            }))
            .await,
        )
        .await
        .expect("declared fire port");

    let policies = policies.lock().unwrap();
    assert!(
        !policies[0].is_unattended(),
        "an interactive run is attended"
    );
    assert!(policies[1].is_unattended(), "a trigger fire is unattended");
    assert!(!policies[1].unattended_declares(&declared));
    assert!(
        policies[1].include_requires_approval,
        "a fire may still park"
    );
    assert!(policies[2].is_unattended());
    assert!(policies[2].unattended_declares(&declared));
}

// ── Issue #5505: scheduled-trigger capability-surface deny-map ───────────

/// Fixed-surface inner port standing in for the host capability port.
struct FixedSurfacePort {
    surface: VisibleCapabilitySurface,
}

#[async_trait]
impl LoopCapabilityPort for FixedSurfacePort {
    async fn visible_capabilities(
        &self,
        _request: VisibleCapabilityRequest,
    ) -> Result<VisibleCapabilitySurface, AgentLoopHostError> {
        Ok(self.surface.clone())
    }

    async fn invoke_capability(
        &self,
        _request: LoopRequest,
    ) -> Result<Resolution, AgentLoopHostError> {
        Err(AgentLoopHostError::new(
            AgentLoopHostErrorKind::Unavailable,
            "unused in this test",
        ))
    }

    async fn invoke_capability_batch(
        &self,
        _request: LoopRequestBatch,
    ) -> Result<ResolutionBatch, AgentLoopHostError> {
        Err(AgentLoopHostError::new(
            AgentLoopHostErrorKind::Unavailable,
            "unused in this test",
        ))
    }
}

fn descriptor(capability_id: &str) -> CapabilityDescriptorView {
    CapabilityDescriptorView {
        capability_id: CapabilityId::new(capability_id).expect("test capability id is valid"),
        provider: None,
        runtime: RuntimeKind::Wasm,
        safe_name: capability_id.to_string(),
        safe_description: format!("{capability_id} description"),
        description_trust: Default::default(),
        parameters_schema: serde_json::json!({"type": "object"}),
    }
}

fn full_trigger_and_spawn_surface() -> VisibleCapabilitySurface {
    VisibleCapabilitySurface {
        version: CapabilitySurfaceVersion::new("surface-v1").expect("test version is valid"),
        descriptors: vec![
            descriptor(ironclaw_loop_host::DEFAULT_SPAWN_SUBAGENT_CAPABILITY_ID),
            descriptor(TRIGGER_CREATE_CAPABILITY_ID),
            descriptor(TRIGGER_LIST_CAPABILITY_ID),
            descriptor(TRIGGER_REMOVE_CAPABILITY_ID),
            descriptor(TRIGGER_PAUSE_CAPABILITY_ID),
            descriptor(TRIGGER_RESUME_CAPABILITY_ID),
            descriptor(TRIGGER_RUN_CAPABILITY_ID),
            descriptor("builtin.echo"),
        ],
        callable_capability_ids: None,
    }
}

/// Derives the test-driven mutator id list directly from the production
/// `SCHEDULED_TRIGGER_DENIED_CAPABILITY_IDS` constant rather than
/// re-listing the capability ids by name. Hand-duplicating the list
/// here would let the unit tests below keep passing even if the
/// production const accidentally dropped one of the mutators — deriving
/// from the const closes that drift risk (PR #5515 review comment).
fn scheduled_trigger_mutator_ids() -> Vec<CapabilityId> {
    SCHEDULED_TRIGGER_DENIED_CAPABILITY_IDS
        .iter()
        .map(|id| CapabilityId::new(*id).expect("trigger mutator capability id is valid"))
        .collect()
}

async fn visible_capability_ids(
    factory: &dyn LoopCapabilityPortFactory,
    run_context: &LoopRunContext,
) -> Vec<String> {
    let port = factory
        .create_capability_port(run_context)
        .await
        .expect("composed capability port");
    port.visible_capabilities(VisibleCapabilityRequest)
        .await
        .expect("visible capabilities")
        .descriptors
        .into_iter()
        .map(|descriptor| descriptor.capability_id.as_str().to_string())
        .collect()
}

#[tokio::test]
async fn scheduled_trigger_surface_excludes_mutators_interactive_includes_them() {
    // Test through the caller: drive the same runner-private factory that
    // resolves and enforces the production policy.
    let global_denied =
        vec![CapabilityId::new(ironclaw_loop_host::DEFAULT_SPAWN_SUBAGENT_CAPABILITY_ID).unwrap()];
    let inner: Arc<dyn LoopCapabilityPort> = Arc::new(FixedSurfacePort {
        surface: full_trigger_and_spawn_surface(),
    });
    let factory = RuntimeProfiledCapabilityPortFactory {
        inner: Arc::new(StaticFactory { port: inner }),
        surface_resolver: Arc::new(CountingSurfaceResolver {
            calls: Arc::new(AtomicUsize::new(0)),
        }),
        spawn_decorator: Arc::new(NoopDecorator {
            decorate_calls: Arc::new(AtomicUsize::new(0)),
        }),
        tool_disclosure_decorator: None,
        global_denied,
        scheduled_trigger_denied: scheduled_trigger_mutator_ids(),
        unbound_denied: Vec::new(),
        unattended_denied: Vec::new(),
        declarations_thread_service: Arc::new(
            ironclaw_threads::InMemorySessionThreadService::default(),
        ),
        tool_disclosure_profile_pins: HashMap::new(),
    };

    let scheduled_ids =
        visible_capability_ids(&factory, &scheduled_trigger_run_context().await).await;
    assert!(
        !scheduled_ids.contains(&TRIGGER_CREATE_CAPABILITY_ID.to_string()),
        "scheduled_trigger surface must exclude trigger_create: {scheduled_ids:?}"
    );
    assert!(!scheduled_ids.contains(&TRIGGER_REMOVE_CAPABILITY_ID.to_string()));
    assert!(!scheduled_ids.contains(&TRIGGER_PAUSE_CAPABILITY_ID.to_string()));
    assert!(!scheduled_ids.contains(&TRIGGER_RESUME_CAPABILITY_ID.to_string()));
    assert!(!scheduled_ids.contains(&TRIGGER_RUN_CAPABILITY_ID.to_string()));
    assert!(
        scheduled_ids.contains(&TRIGGER_LIST_CAPABILITY_ID.to_string()),
        "read-only trigger_list must remain visible on scheduled_trigger surface: {scheduled_ids:?}"
    );
    assert!(
        !scheduled_ids
            .contains(&ironclaw_loop_host::DEFAULT_SPAWN_SUBAGENT_CAPABILITY_ID.to_string()),
        "global deny list must still apply on scheduled_trigger surface"
    );

    let interactive_ids = visible_capability_ids(&factory, &test_run_context().await).await;
    assert!(
        interactive_ids.contains(&TRIGGER_CREATE_CAPABILITY_ID.to_string()),
        "interactive_tools surface must include trigger_create: {interactive_ids:?}"
    );
    assert!(interactive_ids.contains(&TRIGGER_REMOVE_CAPABILITY_ID.to_string()));
    assert!(interactive_ids.contains(&TRIGGER_PAUSE_CAPABILITY_ID.to_string()));
    assert!(interactive_ids.contains(&TRIGGER_RESUME_CAPABILITY_ID.to_string()));
    assert!(interactive_ids.contains(&TRIGGER_RUN_CAPABILITY_ID.to_string()));
    assert!(interactive_ids.contains(&TRIGGER_LIST_CAPABILITY_ID.to_string()));
    assert!(
        !interactive_ids
            .contains(&ironclaw_loop_host::DEFAULT_SPAWN_SUBAGENT_CAPABILITY_ID.to_string()),
        "global deny list must still apply on the interactive surface"
    );
}

#[tokio::test]
async fn scheduled_trigger_mutators_stay_denied_when_global_deny_list_is_emptied() {
    // Regression for the footgun described in the plan: emptying
    // the global disabled-capability list (the documented spawn_subagent
    // re-enable toggle) must never silently re-enable the trigger mutators
    // for a scheduled fire.
    let inner: Arc<dyn LoopCapabilityPort> = Arc::new(FixedSurfacePort {
        surface: full_trigger_and_spawn_surface(),
    });
    let factory = RuntimeProfiledCapabilityPortFactory {
        inner: Arc::new(StaticFactory { port: inner }),
        surface_resolver: Arc::new(CountingSurfaceResolver {
            calls: Arc::new(AtomicUsize::new(0)),
        }),
        spawn_decorator: Arc::new(NoopDecorator {
            decorate_calls: Arc::new(AtomicUsize::new(0)),
        }),
        tool_disclosure_decorator: None,
        global_denied: Vec::new(),
        scheduled_trigger_denied: scheduled_trigger_mutator_ids(),
        unbound_denied: Vec::new(),
        unattended_denied: Vec::new(),
        declarations_thread_service: Arc::new(
            ironclaw_threads::InMemorySessionThreadService::default(),
        ),
        tool_disclosure_profile_pins: HashMap::new(),
    };

    let scheduled_ids =
        visible_capability_ids(&factory, &scheduled_trigger_run_context().await).await;

    assert!(!scheduled_ids.contains(&TRIGGER_CREATE_CAPABILITY_ID.to_string()));
    assert!(!scheduled_ids.contains(&TRIGGER_REMOVE_CAPABILITY_ID.to_string()));
    assert!(!scheduled_ids.contains(&TRIGGER_PAUSE_CAPABILITY_ID.to_string()));
    assert!(!scheduled_ids.contains(&TRIGGER_RESUME_CAPABILITY_ID.to_string()));
    assert!(!scheduled_ids.contains(&TRIGGER_RUN_CAPABILITY_ID.to_string()));
    assert!(scheduled_ids.contains(&TRIGGER_LIST_CAPABILITY_ID.to_string()));
    // Global list was empty, so the previously-denied spawn_subagent
    // capability is now visible again (expected — this is what "emptying
    // the toggle" means); only the scheduled-trigger set stays denied.
    assert!(
        scheduled_ids
            .contains(&ironclaw_loop_host::DEFAULT_SPAWN_SUBAGENT_CAPABILITY_ID.to_string())
    );
}

// ── Gap 3: decorator non-empty catalog → schema enum present ─────────────

#[test]
fn builtin_flavor_catalog_threads_enum_into_schema() {
    // Verifies that `builtin_flavor_catalog()` — the source-of-truth
    // function the decorator wires into `SubagentSpawnCapabilityPort` — is
    // non-empty AND that the resulting `build_spawn_subagent_parameters_schema`
    // output includes an `enum` key containing all four expected flavor IDs
    // in registry order.
    //
    // This indirectly proves the threading: if the decorator passes a
    // non-empty catalog, the produced schema will have a satisfiable enum
    // constraint. The companion empty-catalog test (gap 1, loop_host)
    // confirms the absent-enum guard on the other side.
    use ironclaw_loop_host::build_spawn_subagent_parameters_schema;

    let catalog = crate::subagent::flavors::builtin_flavor_catalog();

    assert!(
        !catalog.is_empty(),
        "builtin_flavor_catalog must be non-empty"
    );
    assert_eq!(catalog.len(), 4, "expected exactly 4 builtin flavors");

    let schema = build_spawn_subagent_parameters_schema(&catalog);

    let enum_vals = schema["properties"]["subagent_type"]["enum"]
        .as_array()
        .expect("schema must have an 'enum' key when catalog is non-empty");

    assert_eq!(enum_vals.len(), 4);
    assert_eq!(enum_vals[0], serde_json::json!("general"));
    assert_eq!(enum_vals[1], serde_json::json!("explorer"));
    assert_eq!(enum_vals[2], serde_json::json!("coder"));
    assert_eq!(enum_vals[3], serde_json::json!("planner"));
}
