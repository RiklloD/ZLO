use std::sync::{Arc, Mutex};

use ironclaw_product_contracts::surface::ProductSurface;

use super::test_support::{
    STUB_SURFACE_LABEL, SurfaceTrail, TestModuleHarness, TrailSurface, assert_module_conformance,
};
use super::*;

type Log = Arc<Mutex<Vec<String>>>;

/// Logs every stage it is driven through; contributes one worker that logs
/// its shutdown, and wraps the surface in a layer named after its id.
struct RecordingModule {
    id: &'static str,
    log: Log,
    trail: SurfaceTrail,
}

impl RecordingModule {
    fn boxed(id: &'static str, log: &Log) -> Box<dyn RuntimeModule> {
        Self::boxed_on(id, log, &SurfaceTrail::default())
    }

    /// Record surface layers on `trail` (a harness's trail).
    fn boxed_on(id: &'static str, log: &Log, trail: &SurfaceTrail) -> Box<dyn RuntimeModule> {
        Box::new(Self {
            id,
            log: Arc::clone(log),
            trail: Arc::clone(trail),
        })
    }

    fn note(&self, event: &str) {
        self.log
            .lock()
            .expect("log")
            .push(format!("{}:{event}", self.id));
    }
}

impl RuntimeModule for RecordingModule {
    fn id(&self) -> &'static str {
        self.id
    }

    fn register_substrate_observers(
        &self,
        ctx: &mut SubstrateObserverStage<'_>,
    ) -> Result<(), RebornRuntimeError> {
        // The stage lends the live process system.
        let _journal = ctx.processes.journal();
        self.note("observers");
        Ok(())
    }

    fn contribute(
        &self,
        ctx: &RuntimeModuleContext<'_>,
    ) -> Result<ModuleContributions, RebornRuntimeError> {
        assert_eq!(
            ctx.thread_scope.owner_user_id.as_ref(),
            Some(ctx.actor_user_id)
        );
        self.note("contribute");
        let log = Arc::clone(&self.log);
        let id = self.id;
        Ok(ModuleContributions {
            workers: vec![FnWorker::boxed(id, move || async move {
                log.lock().expect("log").push(format!("{id}:stopped"));
            })],
            readiness_notes: vec![(id, true)],
            ..ModuleContributions::default()
        })
    }

    fn decorate_product_surface(
        &self,
        ctx: &SurfaceDecorationContext<'_>,
        surface: Arc<dyn ProductSurface>,
    ) -> Result<Arc<dyn ProductSurface>, RebornBuildError> {
        assert_eq!(
            ctx.thread_scope.owner_user_id.as_ref(),
            Some(ctx.actor_user_id)
        );
        Ok(Arc::new(TrailSurface {
            label: self.id,
            trail: Arc::clone(&self.trail),
            inner: Some(surface),
        }))
    }
}

/// A module that overrides nothing.
struct InertModule;

impl RuntimeModule for InertModule {
    fn id(&self) -> &'static str {
        "inert"
    }
}

fn entries(log: &Log) -> Vec<String> {
    log.lock().expect("log").clone()
}

#[test]
fn registry_keeps_declared_order() {
    let log = Log::default();
    let registry = ModuleRegistry::new(vec![
        RecordingModule::boxed("b", &log),
        RecordingModule::boxed("a", &log),
        RecordingModule::boxed("c", &log),
    ])
    .expect("registry");
    assert_eq!(registry.ids(), vec!["b", "a", "c"]);

    let harness = TestModuleHarness::new();
    registry
        .run_substrate_observers(&mut harness.observer_stage())
        .expect("observers");
    let collected = harness.collect(&registry);
    assert_eq!(
        entries(&log),
        [
            "b:observers",
            "a:observers",
            "c:observers",
            "b:contribute",
            "a:contribute",
            "c:contribute"
        ]
    );
    let names: Vec<_> = collected
        .workers
        .iter()
        .map(|worker| worker.name())
        .collect();
    assert_eq!(names, vec!["b", "a", "c"]);
    assert_eq!(
        collected.readiness_notes,
        vec![("b", true), ("a", true), ("c", true)]
    );
    assert!(collected.public_routes.is_empty() && collected.protected_routes.is_empty());
}

#[test]
fn registry_rejects_duplicate_and_empty_ids_fail_closed() {
    let log = Log::default();
    let duplicate = ModuleRegistry::new(vec![
        RecordingModule::boxed("memory", &log),
        Box::new(InertModule),
        RecordingModule::boxed("memory", &log),
    ]);
    assert!(matches!(
        duplicate,
        Err(RebornRuntimeError::InvalidArgument { reason }) if reason.contains("`memory`")
    ));
    let empty = ModuleRegistry::new(vec![RecordingModule::boxed("", &log)]);
    assert!(matches!(
        empty,
        Err(RebornRuntimeError::InvalidArgument { .. })
    ));
    assert!(
        entries(&log).is_empty(),
        "a rejected registry runs no stage"
    );
}

#[tokio::test]
async fn surface_decorators_chain_in_registry_order() {
    let log = Log::default();
    let harness = TestModuleHarness::new();
    let registry = ModuleRegistry::new(vec![
        RecordingModule::boxed_on("first", &log, &harness.trail),
        Box::new(InertModule),
        RecordingModule::boxed_on("second", &log, &harness.trail),
    ])
    .expect("registry");
    let surface = registry
        .apply_surface_decorators(&harness.decoration_context(), harness.stub_surface())
        .expect("decorated");
    // The last decorator applied is the outermost layer a caller reaches.
    assert_eq!(
        harness.query_trail(surface).await,
        vec!["second", "first", STUB_SURFACE_LABEL]
    );
}

#[tokio::test]
async fn harness_captures_one_module_in_isolation() {
    let log = Log::default();
    let harness = TestModuleHarness::new();
    let module = RecordingModule::boxed_on("solo", &log, &harness.trail);
    harness.register_observers(module.as_ref());
    let contributions = harness.contributions(module.as_ref());
    assert_eq!(contributions.workers.len(), 1);
    assert_eq!(contributions.readiness_notes, vec![("solo", true)]);
    assert_eq!(
        harness.decorated_trail(module.as_ref()).await,
        vec!["solo", STUB_SURFACE_LABEL]
    );
    assert_eq!(
        harness.decorated_trail(&InertModule).await,
        vec![STUB_SURFACE_LABEL]
    );
}

#[tokio::test]
async fn worker_list_stops_workers_in_declared_order_awaiting_each() {
    let log = Log::default();
    let mut workers = ManagedWorkerList::default();
    for name in ["poller", "keepalive", "flush"] {
        let log = Arc::clone(&log);
        workers.push_fn(name, move || async move {
            // Yield so a concurrent shutdown would interleave the entries.
            tokio::task::yield_now().await;
            log.lock().expect("log").push(format!("{name}:stopped"));
        });
    }
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        rx.await.expect_err("sender dropped at shutdown");
    });
    workers.push_fn("join", move || async move {
        drop(tx);
        task.await.expect("task joins");
    });
    assert_eq!(
        workers.names(),
        vec!["poller", "keepalive", "flush", "join"]
    );
    workers.shutdown_all().await;
    assert_eq!(
        entries(&log),
        ["poller:stopped", "keepalive:stopped", "flush:stopped"]
    );
}

#[tokio::test]
async fn dropping_an_unstopped_worker_drops_its_handle() {
    struct Guard(Arc<Mutex<bool>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            *self.0.lock().expect("flag") = true;
        }
    }
    let dropped = Arc::new(Mutex::new(false));
    let guard = Guard(Arc::clone(&dropped));
    let mut workers = ManagedWorkerList::default();
    workers.push_fn("guarded", move || async move { drop(guard) });
    drop(workers);
    assert!(*dropped.lock().expect("flag"));
}

#[test]
fn production_ships_the_migrated_vertical_modules_in_boot_order() {
    let registry = ModuleRegistry::new(runtime_modules()).expect("built-in modules register");
    assert_eq!(
        registry.ids(),
        vec![
            "history_and_plugins",
            "scripts",
            "games",
            "host_management",
            "config_sync",
            "computer_use",
            "image_gen",
            "usage",
            "extensions_ui",
            "hooks",
            "skills",
            "memory"
        ]
    );
}

#[tokio::test]
async fn recording_module_meets_the_conformance_contract() {
    let log = Log::default();
    assert_module_conformance(|| RecordingModule::boxed("conformant", &log)).await;
    assert!(entries(&log).contains(&"conformant:stopped".to_string()));
    assert_module_conformance(|| Box::new(InertModule)).await;
}
