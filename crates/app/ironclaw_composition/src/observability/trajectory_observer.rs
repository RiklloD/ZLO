//! Consumer hook to observe an agent run's trajectory as it happens.
//!
//! The reborn runtime is intentionally sealed — the high-level
//! [`crate::RebornRuntime`] hands back only the final assistant reply, and the
//! per-step capability (tool) calls + their results live in internal stores not
//! otherwise exposed. A downstream caller (e.g. a benchmark harness that wants
//! to render a full step-by-step trajectory, or a UI/debugger) can install a
//! [`RebornTrajectoryObserver`] via
//! [`RebornRuntimeInput::with_trajectory_observer`](crate::RebornRuntimeInput::with_trajectory_observer)
//! to receive those events live.
//!
//! # Service ownership
//!
//! [`RebornTrajectoryObserver`] is a composition-owned trait. The capability
//! port that drives the input hook lives in `ironclaw_loop_host` and speaks
//! its own [`ironclaw_loop_host::CapabilityTrajectoryObserver`]; rather than
//! re-export that substrate trait (which would commit this service to a
//! loop-host contract — see `CONTRACT.md`: "expose service-shaped handles only;
//! keep lower substrate handles private"), we define our own trait and adapt it
//! to the substrate one in [`as_capability_observer`]. Loop-support contract
//! changes therefore stay internal to the adapter instead of breaking the
//! public Reborn API.
//!
//! # Data exposure
//!
//! Capability inputs are the model's own tool arguments and results can contain
//! file contents, command output, or other sensitive material. The default
//! install ([`with_trajectory_observer`](crate::RebornRuntimeInput::with_trajectory_observer))
//! forwards a **bounded safe preview** (see
//! [`ironclaw_loop_host::safe_preview_value`]) so an
//! observer that projects events to logs/UI/telemetry stays within the same
//! truncation boundary the model-visible display path already enforces. A
//! consumer that genuinely needs the raw payloads (e.g. a trajectory recorder
//! that owns its own redaction + access control) must opt in explicitly via
//! [`with_raw_trajectory_observer`](crate::RebornRuntimeInput::with_raw_trajectory_observer).
//!
//! # Threading contract
//!
//! Callbacks fire inline on the per-capability hot path and are best-effort:
//! implementations must never block and must not rely on being called (a
//! panicking observer is caught and dropped at the call site — see
//! `HostRuntimeLoopCapabilityPort` / `StagedCapabilityIo`). An observer that
//! needs to do I/O or contend on a lock must hand the event to its own
//! non-blocking queue and return immediately.

use std::sync::Arc;

use ironclaw_loop_host::CapabilityTrajectoryObserver;

/// Receives each capability (tool) call's resolved input and result during a
/// reborn run. See the [module docs](self) for the data-exposure and threading
/// contract. `call_id` is the capability input ref and correlates the two
/// callbacks.
pub trait RebornTrajectoryObserver: std::fmt::Debug + Send + Sync {
    /// A model tool call resolved to a capability invocation. `capability_id`
    /// is the resolved capability (e.g. `builtin.shell`); `arguments` is the
    /// raw model-emitted tool-call input (before schema normalization).
    fn on_capability_input(
        &self,
        call_id: &str,
        capability_id: &str,
        arguments: &serde_json::Value,
    );
    /// The capability completed; `output` is the result JSON staged for the
    /// model.
    fn on_capability_result(&self, call_id: &str, capability_id: &str, output: &serde_json::Value);
}

/// Wraps a [`RebornTrajectoryObserver`] so it receives
/// [`ironclaw_loop_host::safe_preview_value`]
/// projections instead of raw payloads. Installed by the default
/// `with_trajectory_observer`; bypassed by `with_raw_trajectory_observer`.
#[derive(Debug)]
pub(crate) struct SafePreviewTrajectoryObserver {
    inner: Arc<dyn RebornTrajectoryObserver>,
}

impl SafePreviewTrajectoryObserver {
    pub(crate) fn wrap(
        inner: Arc<dyn RebornTrajectoryObserver>,
    ) -> Arc<dyn RebornTrajectoryObserver> {
        Arc::new(Self { inner })
    }
}

impl RebornTrajectoryObserver for SafePreviewTrajectoryObserver {
    fn on_capability_input(
        &self,
        call_id: &str,
        capability_id: &str,
        arguments: &serde_json::Value,
    ) {
        self.inner.on_capability_input(
            call_id,
            capability_id,
            &ironclaw_loop_host::safe_preview_value(arguments),
        );
    }

    fn on_capability_result(&self, call_id: &str, capability_id: &str, output: &serde_json::Value) {
        self.inner.on_capability_result(
            call_id,
            capability_id,
            &ironclaw_loop_host::safe_preview_value(output),
        );
    }
}

/// Adapts a composition-owned [`RebornTrajectoryObserver`] to the substrate
/// [`CapabilityTrajectoryObserver`] the loop-host capability port consumes,
/// so the service trait never appears in this crate's loop-host boundary.
#[derive(Debug)]
struct CapabilityTrajectoryObserverAdapter {
    inner: Arc<dyn RebornTrajectoryObserver>,
}

impl CapabilityTrajectoryObserver for CapabilityTrajectoryObserverAdapter {
    fn on_capability_input(
        &self,
        call_id: &str,
        capability_id: &str,
        arguments: &serde_json::Value,
    ) {
        self.inner
            .on_capability_input(call_id, capability_id, arguments);
    }

    fn on_capability_result(&self, call_id: &str, capability_id: &str, output: &serde_json::Value) {
        self.inner
            .on_capability_result(call_id, capability_id, output);
    }
}

/// Adapt a composition observer to the substrate observer shared by loop-host
/// capability input and result adapters.
pub(crate) fn as_capability_observer(
    observer: Arc<dyn RebornTrajectoryObserver>,
) -> Arc<dyn CapabilityTrajectoryObserver> {
    Arc::new(CapabilityTrajectoryObserverAdapter { inner: observer })
}
