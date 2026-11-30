//! `TestModuleHarness`: drive a [`RuntimeModule`] through every boot stage in
//! milliseconds — no substrate, no libSQL, no `build_reborn_runtime`.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ironclaw_extension_manager::hooks::HooksActivationConfig;
use ironclaw_extension_manager::hooks::catalog::{CallerHookCatalog, hook_catalog};
use ironclaw_host_api::ids::{AgentId, TenantId, UserId};
use ironclaw_product_contracts::hooks_catalog::HookCatalogSource;
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceInvokeResponse, ProductSurfaceQueryPage, ProductSurfaceQueryRequest,
    ProductSurfaceStreamRequest, ProductSurfaceStreamResponse,
};
use ironclaw_threads::ThreadScope;
use ironclaw_turn_runner::runtime::ProcessRuntimeSystem;

use super::{
    ManagedWorkerList, ModuleContributions, ModuleRegistry, RuntimeModule, RuntimeModuleContext,
    SubstrateObserverStage, SurfaceDecorationContext,
};

/// Every query reaching the innermost surface records this label.
pub(crate) const STUB_SURFACE_LABEL: &str = "stub";

/// Shared, ordered log of which surface layers a query passed through.
pub(crate) type SurfaceTrail = Arc<Mutex<Vec<&'static str>>>;

/// The fixture identity and process system every stage context borrows.
pub(crate) struct TestModuleHarness {
    pub(crate) processes: ProcessRuntimeSystem,
    pub(crate) thread_scope: ThreadScope,
    pub(crate) actor_user_id: UserId,
    pub(crate) trail: SurfaceTrail,
    /// The hook inventory a default-OFF deployment shows.
    pub(crate) hook_catalog: Arc<dyn HookCatalogSource>,
}

impl TestModuleHarness {
    pub(crate) fn new() -> Self {
        let actor_user_id = UserId::new("harness-user").expect("user id");
        Self {
            processes: ProcessRuntimeSystem::in_memory_ephemeral().expect("in-memory processes"),
            thread_scope: ThreadScope {
                tenant_id: TenantId::new("harness-tenant").expect("tenant id"),
                agent_id: AgentId::new("harness-agent").expect("agent id"),
                project_id: None,
                owner_user_id: Some(actor_user_id.clone()),
                mission_id: None,
            },
            actor_user_id,
            trail: Arc::default(),
            hook_catalog: Arc::new(CallerHookCatalog {
                base: hook_catalog(HooksActivationConfig::disabled(), None, false),
                config: HooksActivationConfig::disabled(),
                live: None,
            }),
        }
    }

    pub(crate) fn observer_stage(&self) -> SubstrateObserverStage<'_> {
        SubstrateObserverStage {
            processes: &self.processes,
        }
    }

    pub(crate) fn module_context(&self) -> RuntimeModuleContext<'_> {
        RuntimeModuleContext {
            thread_scope: &self.thread_scope,
            actor_user_id: &self.actor_user_id,
        }
    }

    pub(crate) fn decoration_context(&self) -> SurfaceDecorationContext<'_> {
        SurfaceDecorationContext {
            thread_scope: &self.thread_scope,
            actor_user_id: &self.actor_user_id,
            hook_catalog: &self.hook_catalog,
            runtime: None,
        }
    }

    /// A surface that records [`STUB_SURFACE_LABEL`] on the harness trail.
    pub(crate) fn stub_surface(&self) -> Arc<dyn ProductSurface> {
        Arc::new(TrailSurface {
            label: STUB_SURFACE_LABEL,
            trail: Arc::clone(&self.trail),
            inner: None,
        })
    }

    pub(crate) fn register_observers(&self, module: &dyn RuntimeModule) {
        module
            .register_substrate_observers(&mut self.observer_stage())
            .expect("observer registration");
    }

    pub(crate) fn contributions(&self, module: &dyn RuntimeModule) -> ModuleContributions {
        module
            .contribute(&self.module_context())
            .expect("module contributions")
    }

    pub(crate) fn collect(&self, registry: &ModuleRegistry) -> ModuleContributions {
        registry
            .collect_contributions(&self.module_context())
            .expect("collected contributions")
    }

    /// `contributions`' workers as the list the runtime would own.
    pub(crate) fn worker_list(contributions: ModuleContributions) -> ManagedWorkerList {
        let mut workers = ManagedWorkerList::default();
        workers.extend(contributions.workers);
        workers
    }

    /// Decorate the stub surface with `module`, query it once, and return
    /// the trail the query left (outermost layer first).
    pub(crate) async fn decorated_trail(&self, module: &dyn RuntimeModule) -> Vec<&'static str> {
        let surface = module
            .decorate_product_surface(&self.decoration_context(), self.stub_surface())
            .expect("surface decoration");
        self.query_trail(surface).await
    }

    pub(crate) async fn query_trail(&self, surface: Arc<dyn ProductSurface>) -> Vec<&'static str> {
        self.trail.lock().expect("trail").clear();
        let caller = ProductSurfaceCaller::new(
            self.thread_scope.tenant_id.clone(),
            self.actor_user_id.clone(),
            Some(self.thread_scope.agent_id.clone()),
            None,
        );
        let request = ProductSurfaceQueryRequest {
            view_id: "harness.probe".to_string(),
            input: serde_json::Value::Null,
            cursor: None,
            limit: None,
        };
        // The stub answers with an error; only the trail matters here.
        surface
            .query(caller, request) // safety: ProductSurface::query, not a DB operation
            .await
            .expect_err("the stub surface fails every query");
        self.trail.lock().expect("trail").clone()
    }
}

/// A product surface that appends `label` to a shared trail, then forwards
/// to `inner` (or fails, when it is the innermost stub).
pub(crate) struct TrailSurface {
    pub(crate) label: &'static str,
    pub(crate) trail: SurfaceTrail,
    pub(crate) inner: Option<Arc<dyn ProductSurface>>,
}

impl TrailSurface {
    fn record(&self) -> Result<&dyn ProductSurface, ProductSurfaceError> {
        self.trail.lock().expect("trail").push(self.label);
        self.inner
            .as_deref()
            .ok_or_else(ProductSurfaceError::internal)
    }
}

#[async_trait]
impl ProductSurface for TrailSurface {
    async fn invoke(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        self.record()?.invoke(caller, request).await
    }

    async fn query(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        self.record()?.query(caller, request).await // safety: product-surface forward, not a DB operation
    }

    async fn stream_events(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        self.record()?.stream_events(caller, request).await
    }
}

/// The contract every [`RuntimeModule`] must meet:
/// - a non-empty id that a registry accepts, and the same id from every
///   instance;
/// - two instances side by side behave the same (no hidden global state), and
///   two instances of one module are rejected as duplicates;
/// - observer registration and contribution succeed against the harness;
/// - every contributed worker stops when shut down;
/// - surface decoration keeps the inner surface reachable.
pub(crate) async fn assert_module_conformance(factory: impl Fn() -> Box<dyn RuntimeModule>) {
    let first = factory();
    let second = factory();
    let id = first.id();
    assert!(!id.is_empty(), "module id must not be empty");
    assert_eq!(id, second.id(), "module id must be stable across instances");
    assert!(
        ModuleRegistry::new(vec![factory(), factory()]).is_err(),
        "a registry must reject two instances of `{id}`"
    );

    for module in [first, second] {
        let registry = ModuleRegistry::new(vec![module]).expect("single module registers");
        assert_eq!(registry.ids(), vec![id]);
        let harness = TestModuleHarness::new();
        registry
            .run_substrate_observers(&mut harness.observer_stage())
            .expect("observer registration");
        let workers = TestModuleHarness::worker_list(harness.collect(&registry));
        let names = workers.names();
        assert!(
            names.iter().all(|name| !name.is_empty()),
            "every worker of `{id}` needs a name"
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), workers.shutdown_all())
            .await
            .unwrap_or_else(|_| panic!("workers of `{id}` did not stop within 5s: {names:?}"));

        let surface = registry
            .apply_surface_decorators(&harness.decoration_context(), harness.stub_surface())
            .expect("surface decoration");
        let trail = harness.query_trail(surface).await;
        assert_eq!(
            trail.last(),
            Some(&STUB_SURFACE_LABEL),
            "decorators of `{id}` must keep the inner surface reachable: {trail:?}"
        );
    }
}
