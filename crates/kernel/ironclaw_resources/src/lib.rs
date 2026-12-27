//! Resource reservation governor for IronClaw Reborn.
//!
//! `ironclaw_resources` enforces the host-level reservation protocol used by
//! runtime lanes before they spend money or consume scarce sandbox capacity:
//! reserve estimated resources, execute work, then reconcile actual usage or
//! release the unused hold.
//!
//! Durable persistence is provided by [`ResourceGovernorStore`]
//! over a [`ScopedFilesystem`](ironclaw_filesystem::ScopedFilesystem). The
//! `RootFilesystem` choice (libSQL-backed, PostgreSQL-backed, in-memory, or
//! local-disk) is made at the filesystem layer — the consumer-store level no
//! longer carries per-backend impls. See
//! `docs/internal/plans/2026-05-16-scoped-filesystem-tenant-isolation.md`.
//!
//! Persistent governors fail closed when snapshot reads, writes, locks, or
//! schema validation fail. Callers must handle [`ResourceError::Storage`] the
//! same way as quota denials: do not start costed or quota-limited work until a
//! reservation operation succeeds.

#![deny(clippy::let_underscore_must_use)]
mod cas_snapshot;
mod event;
mod filesystem_governor;
mod gate;
mod period;
mod resource_store;
mod runtime_budget;
// arch-exempt: large_file, +test_support module decl for §4.3 budget-gate store consolidation (delete InMemoryBudgetGateStore), no logic change, plan #6168
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

pub use event::{
    BroadcastBudgetEventSink, BudgetEvent, BudgetEventSink, CompositeBudgetEventSink,
    InMemoryBudgetEventSink, NoOpBudgetEventSink,
};
pub use filesystem_governor::FilesystemResourceGovernor;
pub use gate::{
    BudgetApprovalGate, BudgetGateError, BudgetGateId, BudgetGateOutcome, BudgetGateStatus,
    BudgetGateStorePort,
};
pub use period::{
    BudgetPeriod, BudgetThresholds, BudgetThresholdsError, PeriodUnit, period_bounds,
    period_has_rolled_over,
};
pub use resource_store::{BudgetGateStore, ResourceGovernorStore};
pub use runtime_budget::GovernorRuntimeBudget;
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, Duration, Utc};

use ironclaw_host_api::resource::ReservationStatus;
pub use ironclaw_host_api::resource::{ResourceReceipt, ResourceReservation};
use ironclaw_host_api::{
    ids::{AgentId, MissionId, ProjectId, ResourceReservationId, TenantId, ThreadId, UserId},
    resource::{ResourceEstimate, ResourceScope, ResourceUsage},
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use thiserror::Error;

mod decimal_string_or_legacy_number {
    use super::*;

    pub(crate) fn serialize<S>(value: &Decimal, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        rust_decimal::serde::str::serialize(value, serializer)
    }

    pub(crate) fn deserialize<'de, D>(deserializer: D) -> Result<Decimal, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        decimal_from_value(serde_json::Value::deserialize(deserializer)?)
    }

    fn decimal_from_value<E>(value: serde_json::Value) -> Result<Decimal, E>
    where
        E: serde::de::Error,
    {
        match value {
            serde_json::Value::String(raw) => parse_decimal(&raw),
            serde_json::Value::Number(raw) => parse_decimal(&raw.to_string()),
            other => Err(E::custom(format!(
                "expected decimal string or legacy numeric JSON, got {other}"
            ))),
        }
    }

    fn parse_decimal<E>(raw: &str) -> Result<Decimal, E>
    where
        E: serde::de::Error,
    {
        Decimal::from_str(raw).map_err(E::custom)
    }

    pub(crate) mod option {
        use super::*;

        pub(crate) fn serialize<S>(
            value: &Option<Decimal>,
            serializer: S,
        ) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            rust_decimal::serde::str_option::serialize(value, serializer)
        }

        pub(crate) fn deserialize<'de, D>(deserializer: D) -> Result<Option<Decimal>, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            match serde_json::Value::deserialize(deserializer)? {
                serde_json::Value::Null => Ok(None),
                value => super::decimal_from_value(value).map(Some),
            }
        }
    }
}

/// Source of `now` for governor period accounting.
///
/// The default [`SystemClock`] returns `Utc::now()`. Tests inject a
/// [`FakeClock`] (see test helpers) for deterministic period boundaries.
pub trait Clock: Send + Sync + std::fmt::Debug {
    fn now(&self) -> DateTime<Utc>;
}

/// Default wall-clock implementation.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Test-only fixed-or-advanceable clock.
#[derive(Debug, Clone)]
pub struct FakeClock {
    inner: Arc<Mutex<DateTime<Utc>>>,
}

impl FakeClock {
    pub fn new(now: DateTime<Utc>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(now)),
        }
    }

    pub fn advance(&self, by: chrono::Duration) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard += by;
    }

    pub fn set(&self, now: DateTime<Utc>) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = now;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> DateTime<Utc> {
        *self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Durable account level that can carry resource limits and ledgers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ResourceAccount {
    Tenant {
        tenant_id: TenantId,
    },
    User {
        tenant_id: TenantId,
        user_id: UserId,
    },
    Project {
        tenant_id: TenantId,
        user_id: UserId,
        project_id: ProjectId,
    },
    Agent {
        tenant_id: TenantId,
        user_id: UserId,
        project_id: Option<ProjectId>,
        agent_id: AgentId,
    },
    Mission {
        tenant_id: TenantId,
        user_id: UserId,
        project_id: Option<ProjectId>,
        mission_id: MissionId,
    },
    Thread {
        tenant_id: TenantId,
        user_id: UserId,
        project_id: Option<ProjectId>,
        mission_id: Option<MissionId>,
        thread_id: ThreadId,
    },
}

impl ResourceAccount {
    pub fn tenant(tenant_id: TenantId) -> Self {
        Self::Tenant { tenant_id }
    }

    pub fn user(tenant_id: TenantId, user_id: UserId) -> Self {
        Self::User { tenant_id, user_id }
    }

    pub fn project(tenant_id: TenantId, user_id: UserId, project_id: ProjectId) -> Self {
        Self::Project {
            tenant_id,
            user_id,
            project_id,
        }
    }

    pub fn agent(
        tenant_id: TenantId,
        user_id: UserId,
        project_id: Option<ProjectId>,
        agent_id: AgentId,
    ) -> Self {
        Self::Agent {
            tenant_id,
            user_id,
            project_id,
            agent_id,
        }
    }

    pub fn mission(
        tenant_id: TenantId,
        user_id: UserId,
        project_id: Option<ProjectId>,
        mission_id: MissionId,
    ) -> Self {
        Self::Mission {
            tenant_id,
            user_id,
            project_id,
            mission_id,
        }
    }

    pub fn thread(
        tenant_id: TenantId,
        user_id: UserId,
        project_id: Option<ProjectId>,
        mission_id: Option<MissionId>,
        thread_id: ThreadId,
    ) -> Self {
        Self::Thread {
            tenant_id,
            user_id,
            project_id,
            mission_id,
            thread_id,
        }
    }

    /// Returns every account whose limit applies to this scope, from broadest to
    /// narrowest.
    ///
    /// A reservation succeeds only if every account returned by this cascade
    /// remains within its limit. Deeper accounts do not override shallower
    /// accounts; tenant, user, project, agent, mission, and thread limits all
    /// apply when present.
    pub fn cascade(scope: &ResourceScope) -> Vec<Self> {
        let mut accounts = vec![
            Self::tenant(scope.tenant_id.clone()),
            Self::user(scope.tenant_id.clone(), scope.user_id.clone()),
        ];

        if let Some(project_id) = &scope.project_id {
            accounts.push(Self::project(
                scope.tenant_id.clone(),
                scope.user_id.clone(),
                project_id.clone(),
            ));
        }

        if let Some(agent_id) = &scope.agent_id {
            accounts.push(Self::agent(
                scope.tenant_id.clone(),
                scope.user_id.clone(),
                scope.project_id.clone(),
                agent_id.clone(),
            ));
        }

        if let Some(mission_id) = &scope.mission_id {
            accounts.push(Self::mission(
                scope.tenant_id.clone(),
                scope.user_id.clone(),
                scope.project_id.clone(),
                mission_id.clone(),
            ));
        }

        if let Some(thread_id) = &scope.thread_id {
            accounts.push(Self::thread(
                scope.tenant_id.clone(),
                scope.user_id.clone(),
                scope.project_id.clone(),
                scope.mission_id.clone(),
                thread_id.clone(),
            ));
        }

        accounts
    }
}

/// Stable string label of the form `tenant/<t>/user/<u>/project/<p>/...`
/// — the canonical wire representation used by SSE projections, audit
/// logs, and CLI status surfaces. Missing optional segments render as
/// `_` so the slot count is stable per variant.
impl std::fmt::Display for ResourceAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tenant { tenant_id } => write!(f, "tenant/{}", tenant_id.as_str()),
            Self::User { tenant_id, user_id } => {
                write!(f, "tenant/{}/user/{}", tenant_id.as_str(), user_id.as_str())
            }
            Self::Project {
                tenant_id,
                user_id,
                project_id,
            } => write!(
                f,
                "tenant/{}/user/{}/project/{}",
                tenant_id.as_str(),
                user_id.as_str(),
                project_id.as_str()
            ),
            Self::Agent {
                tenant_id,
                user_id,
                project_id,
                agent_id,
            } => write!(
                f,
                "tenant/{}/user/{}/project/{}/agent/{}",
                tenant_id.as_str(),
                user_id.as_str(),
                project_id.as_ref().map(|p| p.as_str()).unwrap_or("_"),
                agent_id.as_str()
            ),
            Self::Mission {
                tenant_id,
                user_id,
                project_id,
                mission_id,
            } => write!(
                f,
                "tenant/{}/user/{}/project/{}/mission/{}",
                tenant_id.as_str(),
                user_id.as_str(),
                project_id.as_ref().map(|p| p.as_str()).unwrap_or("_"),
                mission_id.as_str()
            ),
            Self::Thread {
                tenant_id,
                user_id,
                project_id,
                mission_id,
                thread_id,
            } => write!(
                f,
                "tenant/{}/user/{}/project/{}/mission/{}/thread/{}",
                tenant_id.as_str(),
                user_id.as_str(),
                project_id.as_ref().map(|p| p.as_str()).unwrap_or("_"),
                mission_id.as_ref().map(|m| m.as_str()).unwrap_or("_"),
                thread_id.as_str()
            ),
        }
    }
}

/// Optional maximums for each resource dimension.
///
/// **Zero semantics:** for any dimension, `Some(zero)` means **unlimited**
/// (explicit opt-out of enforcement). `None` is the same as the unset/
/// uninstalled limit and also means unlimited. To deny *any* spending in a
/// dimension, set the limit to a small non-zero value rather than zero.
/// This convention exists so configuration files can express "no budget cap
/// for this account" with a plain `0` rather than dropping the key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceLimits {
    #[serde(default, with = "decimal_string_or_legacy_number::option")]
    pub max_usd: Option<Decimal>,
    pub max_input_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub max_wall_clock_ms: Option<u64>,
    pub max_output_bytes: Option<u64>,
    pub max_network_egress_bytes: Option<u64>,
    pub max_process_count: Option<u32>,
    pub max_concurrency_slots: Option<u32>,
    /// Period over which `max_*` limits accumulate. Defaults to
    /// [`BudgetPeriod::PerInvocation`] for backwards-compatible behavior
    /// with v1 limits that did not carry a period.
    #[serde(default)]
    pub period: BudgetPeriod,
    /// Graduated-intervention thresholds. Defaults to
    /// [`BudgetThresholds::DISABLED`] so that pre-existing limits never
    /// emit warnings or approval gates without explicit opt-in.
    #[serde(default)]
    pub thresholds: BudgetThresholds,
}

impl ResourceLimits {
    pub fn set_max_usd(mut self, max_usd: Decimal) -> Self {
        self.max_usd = Some(max_usd);
        self
    }

    pub fn set_max_input_tokens(mut self, max_input_tokens: u64) -> Self {
        self.max_input_tokens = Some(max_input_tokens);
        self
    }

    pub fn set_max_output_tokens(mut self, max_output_tokens: u64) -> Self {
        self.max_output_tokens = Some(max_output_tokens);
        self
    }

    pub fn set_max_wall_clock_ms(mut self, max_wall_clock_ms: u64) -> Self {
        self.max_wall_clock_ms = Some(max_wall_clock_ms);
        self
    }

    pub fn set_max_output_bytes(mut self, max_output_bytes: u64) -> Self {
        self.max_output_bytes = Some(max_output_bytes);
        self
    }

    pub fn set_max_network_egress_bytes(mut self, max_network_egress_bytes: u64) -> Self {
        self.max_network_egress_bytes = Some(max_network_egress_bytes);
        self
    }

    pub fn set_max_process_count(mut self, max_process_count: u32) -> Self {
        self.max_process_count = Some(max_process_count);
        self
    }

    pub fn set_max_concurrency_slots(mut self, max_concurrency_slots: u32) -> Self {
        self.max_concurrency_slots = Some(max_concurrency_slots);
        self
    }

    pub fn set_period(mut self, period: BudgetPeriod) -> Self {
        self.period = period;
        self
    }

    pub fn set_thresholds(mut self, thresholds: BudgetThresholds) -> Self {
        self.thresholds = thresholds;
        self
    }

    /// True when every dimension is unbounded (None or explicit zero).
    pub fn is_unlimited(&self) -> bool {
        is_decimal_unlimited(self.max_usd)
            && is_integer_unlimited(self.max_input_tokens)
            && is_integer_unlimited(self.max_output_tokens)
            && is_integer_unlimited(self.max_wall_clock_ms)
            && is_integer_unlimited(self.max_output_bytes)
            && is_integer_unlimited(self.max_network_egress_bytes)
            && is_integer_unlimited(self.max_process_count.map(u64::from))
            && is_integer_unlimited(self.max_concurrency_slots.map(u64::from))
    }
}

fn is_decimal_unlimited(value: Option<Decimal>) -> bool {
    match value {
        None => true,
        Some(v) => v <= Decimal::ZERO,
    }
}

fn is_integer_unlimited(value: Option<u64>) -> bool {
    matches!(value, None | Some(0))
}

/// Resource dimension that may deny a reservation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceDimension {
    Usd,
    InputTokens,
    OutputTokens,
    WallClockMs,
    OutputBytes,
    NetworkEgressBytes,
    ProcessCount,
    ConcurrencySlots,
}

impl std::fmt::Display for ResourceDimension {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Usd => "usd",
            Self::InputTokens => "input_tokens",
            Self::OutputTokens => "output_tokens",
            Self::WallClockMs => "wall_clock_ms",
            Self::OutputBytes => "output_bytes",
            Self::NetworkEgressBytes => "network_egress_bytes",
            Self::ProcessCount => "process_count",
            Self::ConcurrencySlots => "concurrency_slots",
        })
    }
}

/// Comparable amount for denial details.
///
/// Uses adjacent tagging because `Decimal` serializes as a JSON string via
/// `serde-with-str`, which is incompatible with `serde(tag = …)` internal
/// tagging on newtype variants (rust-lang/serde#1402). Adjacent tagging keeps
/// the `kind` discriminator while embedding the inner value under `value`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ResourceValue {
    Decimal(#[serde(with = "decimal_string_or_legacy_number")] Decimal),
    Integer(u64),
}

/// Structured reservation denial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceDenial {
    pub account: ResourceAccount,
    pub dimension: ResourceDimension,
    pub limit: ResourceValue,
    pub current_usage: ResourceValue,
    pub active_reserved: ResourceValue,
    pub requested: ResourceValue,
}

/// Reservation pause: utilization would cross the configured pause-threshold
/// before reaching the hard limit. Callers route this through their
/// approval surface (foreground modal, background notification, CLI) before
/// retrying.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceApprovalNeeded {
    pub account: ResourceAccount,
    pub dimension: ResourceDimension,
    pub limit: ResourceValue,
    pub current_usage: ResourceValue,
    pub active_reserved: ResourceValue,
    pub requested: ResourceValue,
    /// Fraction in `[0.0, 1.0]` (may exceed 1.0 in pathological cases) —
    /// `(usage + reserved + requested) / limit`.
    pub utilization: f64,
    /// When the current period naturally rolls over and the gate would
    /// resolve without user action. `None` for `PerInvocation`.
    pub period_end: Option<DateTime<Utc>>,
}

/// Threshold-crossing event surfaced from `reserve()`.
///
/// Warnings do *not* deny the reservation. They tell callers the account
/// has crossed [`BudgetThresholds::warn_at`] but is still below
/// [`BudgetThresholds::pause_at`]; UI surfaces typically render a chip
/// change but allow the work to proceed.
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetWarning {
    pub account: ResourceAccount,
    pub dimension: ResourceDimension,
    pub utilization: f64,
    pub limit: ResourceValue,
    pub period_end: Option<DateTime<Utc>>,
}

/// Resource governor errors.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum ResourceError {
    /// Hard cap exceeded for a dimension. `warnings` carries any threshold
    /// crossings that fired before this terminal denial; downstream audit
    /// sinks emit them as their own `BudgetEvent::Warned` records so the
    /// user sees the warn signal that preceded the stop.
    #[error("resource limit exceeded for {dimension} at {account:?}", account = denial.account, dimension = denial.dimension)]
    LimitExceeded {
        denial: Box<ResourceDenial>,
        warnings: Vec<BudgetWarning>,
    },
    /// Reservation would push utilization past the configured pause
    /// threshold. The work is not denied; callers must surface an approval
    /// gate, capture the user's decision, and retry the reservation (with
    /// an extended limit or after the period rolls over). `warnings`
    /// carries any other dimensions that crossed warn before the pause.
    #[error("resource budget approval required for {dimension} at {account:?}", account = needed.account, dimension = needed.dimension)]
    RequiresApproval {
        needed: Box<ResourceApprovalNeeded>,
        warnings: Vec<BudgetWarning>,
    },
    #[error("resource reservation {id} already exists")]
    ReservationAlreadyExists { id: ResourceReservationId },
    #[error("invalid resource estimate for {dimension}: {reason}")]
    InvalidEstimate {
        dimension: ResourceDimension,
        reason: &'static str,
    },
    #[error("resource reservation {id} does not match requested scope or estimate")]
    ReservationMismatch { id: ResourceReservationId },
    #[error("unknown resource reservation {id}")]
    UnknownReservation { id: ResourceReservationId },
    #[error("resource reservation {id} is already {status:?}")]
    ReservationClosed {
        id: ResourceReservationId,
        status: ReservationStatus,
    },
    /// Durable storage or snapshot schema validation failed. Governors must
    /// fail closed when this is returned.
    #[error("resource governor storage error")]
    Storage { reason: String },
}

/// Aggregated resource usage/reservation tally.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceTally {
    #[serde(with = "decimal_string_or_legacy_number")]
    pub usd: Decimal,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub wall_clock_ms: u64,
    pub output_bytes: u64,
    pub network_egress_bytes: u64,
    pub process_count: u32,
    pub concurrency_slots: u32,
}

impl ResourceTally {
    pub(crate) fn from_estimate(estimate: &ResourceEstimate) -> Self {
        Self {
            usd: estimate.usd.unwrap_or_default(),
            input_tokens: estimate.input_tokens.unwrap_or_default(),
            output_tokens: estimate.output_tokens.unwrap_or_default(),
            wall_clock_ms: estimate.wall_clock_ms.unwrap_or_default(),
            output_bytes: estimate.output_bytes.unwrap_or_default(),
            network_egress_bytes: estimate.network_egress_bytes.unwrap_or_default(),
            process_count: estimate.process_count.unwrap_or_default(),
            concurrency_slots: estimate.concurrency_slots.unwrap_or_default(),
        }
    }

    pub(crate) fn from_usage(usage: &ResourceUsage) -> Self {
        Self {
            usd: usage.usd,
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            wall_clock_ms: usage.wall_clock_ms,
            output_bytes: usage.output_bytes,
            network_egress_bytes: usage.network_egress_bytes,
            process_count: usage.process_count,
            concurrency_slots: 0,
        }
    }

    pub(crate) fn add_assign(&mut self, other: &Self) {
        self.usd = self.usd.checked_add(other.usd).unwrap_or(Decimal::MAX);
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.wall_clock_ms = self.wall_clock_ms.saturating_add(other.wall_clock_ms);
        self.output_bytes = self.output_bytes.saturating_add(other.output_bytes);
        self.network_egress_bytes = self
            .network_egress_bytes
            .saturating_add(other.network_egress_bytes);
        self.process_count = self.process_count.saturating_add(other.process_count);
        self.concurrency_slots = self
            .concurrency_slots
            .saturating_add(other.concurrency_slots);
    }

    pub(crate) fn sub_assign(&mut self, other: &Self) {
        self.usd = self
            .usd
            .checked_sub(other.usd)
            .map(|value| value.max(Decimal::ZERO))
            .unwrap_or(Decimal::ZERO);
        self.input_tokens = self.input_tokens.saturating_sub(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_sub(other.output_tokens);
        self.wall_clock_ms = self.wall_clock_ms.saturating_sub(other.wall_clock_ms);
        self.output_bytes = self.output_bytes.saturating_sub(other.output_bytes);
        self.network_egress_bytes = self
            .network_egress_bytes
            .saturating_sub(other.network_egress_bytes);
        self.process_count = self.process_count.saturating_sub(other.process_count);
        self.concurrency_slots = self
            .concurrency_slots
            .saturating_sub(other.concurrency_slots);
    }
}

/// Successful reservation with any threshold-crossing warnings that fired
/// during cascade evaluation.
#[derive(Debug, Clone)]
pub struct ReservationOutcome {
    pub reservation: ResourceReservation,
    pub warnings: Vec<BudgetWarning>,
}

/// Snapshot of one account's current period + utilization for UI/audit.
#[derive(Debug, Clone)]
pub struct AccountSnapshot {
    pub account: ResourceAccount,
    pub limits: Option<ResourceLimits>,
    pub ledger: PeriodLedger,
}

/// Synchronous resource governor contract.
///
/// Persistent implementations may return [`ResourceError::Storage`] from any
/// method when durable reads, writes, locking, serialization, or schema
/// validation fail. Callers must treat storage failures as fail-closed and avoid
/// starting quota-limited work without a successful reservation.
pub trait ResourceGovernor: Send + Sync {
    /// Sets or replaces limits for a scoped resource account without mutating existing reservations.
    fn set_limit(
        &self,
        account: ResourceAccount,
        limits: ResourceLimits,
    ) -> Result<(), ResourceError>;

    /// Reserves estimated resources before costed/quota-limited work starts.
    ///
    /// A reservation succeeds only if every account in [`ResourceAccount::cascade`]
    /// would remain within its limits. Limits at deeper accounts do not override
    /// shallower limits; tenant, user, project, agent, mission, and thread limits
    /// all apply when present.
    ///
    /// Returns just the reservation handle; any threshold-crossing warnings
    /// are discarded. New callers should prefer
    /// [`ResourceGovernor::reserve_with_outcome`] to receive warnings.
    fn reserve(
        &self,
        scope: ResourceScope,
        estimate: ResourceEstimate,
    ) -> Result<ResourceReservation, ResourceError> {
        self.reserve_with_outcome(scope, estimate)
            .map(|outcome| outcome.reservation)
    }

    /// Reserves estimated resources with a caller-supplied reservation id for obligation handoff.
    fn reserve_with_id(
        &self,
        scope: ResourceScope,
        estimate: ResourceEstimate,
        reservation_id: ResourceReservationId,
    ) -> Result<ResourceReservation, ResourceError> {
        self.reserve_with_id_and_outcome(scope, estimate, reservation_id)
            .map(|outcome| outcome.reservation)
    }

    /// Reserve, returning any threshold-crossing warnings alongside the
    /// reservation handle. Production callers that surface budget UI go
    /// through this method so the warning list reaches the event sink.
    fn reserve_with_outcome(
        &self,
        scope: ResourceScope,
        estimate: ResourceEstimate,
    ) -> Result<ReservationOutcome, ResourceError>;

    /// Like [`Self::reserve_with_outcome`] but with a caller-supplied
    /// reservation id for obligation handoff.
    fn reserve_with_id_and_outcome(
        &self,
        scope: ResourceScope,
        estimate: ResourceEstimate,
        reservation_id: ResourceReservationId,
    ) -> Result<ReservationOutcome, ResourceError>;

    /// Reconciles an active reservation with actual usage and releases reserved capacity exactly once.
    fn reconcile(
        &self,
        reservation_id: ResourceReservationId,
        actual: ResourceUsage,
    ) -> Result<ResourceReceipt, ResourceError>;

    /// Validates that a prepared reservation is still active and matches the
    /// reservation facts being handed to a runtime before side effects start.
    fn validate_reservation(&self, reservation: &ResourceReservation) -> Result<(), ResourceError>;

    /// Releases an active reservation without usage when work is cancelled or fails before reconciliation.
    fn release(
        &self,
        reservation_id: ResourceReservationId,
    ) -> Result<ResourceReceipt, ResourceError>;

    /// Read current account state (limits + period ledger) for UI/audit.
    /// Returns `None` if no limit was ever set and no reservation has ever
    /// touched the account.
    fn account_snapshot(
        &self,
        account: &ResourceAccount,
    ) -> Result<Option<AccountSnapshot>, ResourceError>;

    /// Convenience helper that returns the recorded spend tally for an
    /// account. Default impl reads through [`Self::account_snapshot`].
    /// Implementations that hold spend directly may override for cheaper
    /// access. Returns the zero tally when the account has never been
    /// touched.
    fn usage_for(&self, account: &ResourceAccount) -> Result<ResourceTally, ResourceError> {
        Ok(self
            .account_snapshot(account)?
            .map(|snapshot| snapshot.ledger.spent)
            .unwrap_or_default())
    }
}

#[cfg(any(test, feature = "test-support"))]
ironclaw_host_api::test_double! {
    /// A test double of [`ResourceGovernor`]; see [`ironclaw_host_api::test_double`].
    ResourceGovernorDouble for ResourceGovernor {
        fn set_limit(
            &self,
            account: ResourceAccount,
            limits: ResourceLimits
        ) -> Result<(), ResourceError>;
        fn reserve_with_outcome(
            &self,
            scope: ResourceScope,
            estimate: ResourceEstimate
        ) -> Result<ReservationOutcome, ResourceError>;
        fn reserve_with_id_and_outcome(
            &self,
            scope: ResourceScope,
            estimate: ResourceEstimate,
            reservation_id: ResourceReservationId
        ) -> Result<ReservationOutcome, ResourceError>;
        fn reconcile(
            &self,
            reservation_id: ResourceReservationId,
            actual: ResourceUsage
        ) -> Result<ResourceReceipt, ResourceError>;
        fn validate_reservation(&self, reservation: &ResourceReservation) -> Result<(), ResourceError>;
        fn release(
            &self,
            reservation_id: ResourceReservationId
        ) -> Result<ResourceReceipt, ResourceError>;
        fn account_snapshot(
            &self,
            account: &ResourceAccount
        ) -> Result<Option<AccountSnapshot>, ResourceError>;
        defaults {}
    }
}

/// Snapshot schema version.
///
/// **v1** (deprecated, read-only-compat) — `usage_by_account` and
/// `reserved_by_account` HashMaps with no period concept.
/// **v2** (deprecated, read-only-compat) — adds `ResourceLimits::period` and
/// `ResourceLimits::thresholds`, plus per-account `period_anchors` carrying
/// the current period's end instant for rollover.
/// **v3** (current) — adds `journal_seq`, the durable delta-log cursor used
/// by [`FilesystemResourceGovernor`] snapshot compaction.
///
/// Migration: v1 and v2 snapshots are accepted on read. The first write
/// rewrites them in v3 shape. v1 entries are treated as `PerInvocation` with
/// `BudgetThresholds::DISABLED` — no behavior change unless callers explicitly
/// install new-shape limits. v1/v2 snapshots start with `journal_seq = 0`.
pub(crate) const RESOURCE_GOVERNOR_SNAPSHOT_SCHEMA_VERSION: u32 = 3;
const RESOURCE_GOVERNOR_SNAPSHOT_SCHEMA_V1_ACCEPTED: u32 = 1;
const RESOURCE_GOVERNOR_SNAPSHOT_SCHEMA_V2_ACCEPTED: u32 = 2;

/// Serializable governor snapshot stored by durable stores.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResourceGovernorSnapshot {
    pub(crate) schema_version: u32,
    pub(crate) state: ResourceState,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) journal_seq: u64,
}

impl Default for ResourceGovernorSnapshot {
    fn default() -> Self {
        Self {
            schema_version: RESOURCE_GOVERNOR_SNAPSHOT_SCHEMA_VERSION,
            state: ResourceState::default(),
            journal_seq: 0,
        }
    }
}

impl crate::cas_snapshot::Snapshot for ResourceGovernorSnapshot {
    const RECORD_KIND: &'static str = "resource_governor_snapshot";

    fn fresh() -> Self {
        Self::default()
    }
}

impl crate::cas_snapshot::StorageError for ResourceError {
    fn storage(reason: String) -> Self {
        Self::Storage { reason }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceGovernorSnapshotSerde {
    #[serde(default = "current_resource_governor_snapshot_schema_version")]
    schema_version: u32,
    state: ResourceState,
    #[serde(default)]
    journal_seq: u64,
}

impl<'de> Deserialize<'de> for ResourceGovernorSnapshot {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let snapshot = ResourceGovernorSnapshotSerde::deserialize(deserializer)?;
        match snapshot.schema_version {
            RESOURCE_GOVERNOR_SNAPSHOT_SCHEMA_VERSION => Ok(Self {
                schema_version: snapshot.schema_version,
                state: snapshot.state,
                journal_seq: snapshot.journal_seq,
            }),
            RESOURCE_GOVERNOR_SNAPSHOT_SCHEMA_V1_ACCEPTED
            | RESOURCE_GOVERNOR_SNAPSHOT_SCHEMA_V2_ACCEPTED => {
                // v1 → v2 in-place: existing `usage_by_account` /
                // `reserved_by_account` entries keep their values; period
                // anchors are absent so accounts fall back to
                // `PerInvocation` semantics until callers explicitly
                // install a new-shape limit. v2 snapshots predate the
                // journal cursor used by filesystem governor compaction.
                // Both old shapes are rewritten as v3 on next save.
                Ok(Self {
                    schema_version: RESOURCE_GOVERNOR_SNAPSHOT_SCHEMA_VERSION,
                    state: snapshot.state,
                    journal_seq: 0,
                })
            }
            other => Err(serde::de::Error::custom(format!(
                "unsupported resource governor snapshot schema version {other}; expected {} (current), {} (v2, migrated on first write), or {} (v1, migrated on first write)",
                RESOURCE_GOVERNOR_SNAPSHOT_SCHEMA_VERSION,
                RESOURCE_GOVERNOR_SNAPSHOT_SCHEMA_V2_ACCEPTED,
                RESOURCE_GOVERNOR_SNAPSHOT_SCHEMA_V1_ACCEPTED
            ))),
        }
    }
}

fn current_resource_governor_snapshot_schema_version() -> u32 {
    RESOURCE_GOVERNOR_SNAPSHOT_SCHEMA_VERSION
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Transactional storage primitive for the governor snapshot.
///
/// Implementations must keep the account-wide snapshot durably consistent
/// under concurrent writers — typically via optimistic compare-and-swap
/// rather than a mandatory exclusive lock — and re-run `update`'s closure
/// against a fresh snapshot on each retry.
pub trait ResourceGovernorStorePort: Send + Sync + 'static {
    /// Run a read-modify-write transaction against the governor snapshot.
    ///
    /// The closure is `FnMut`, not `FnOnce`: filesystem-backed stores route
    /// through the shared `cas_update` helper, which re-runs the closure
    /// against a freshly read snapshot on every CAS retry. Closures must
    /// therefore be re-runnable (idempotent / no move-out of captures).
    fn update<T, F>(&self, update: F) -> Result<T, ResourceError>
    where
        T: Send + 'static,
        F: FnMut(&mut ResourceGovernorSnapshot) -> Result<T, ResourceError> + Send + 'static;

    /// Lock-free read of the governor snapshot. Implementations should skip
    /// the write path's CAS/retry overhead where possible — this is a
    /// read-only lookup, not a read-modify-write transaction.
    fn inspect<T, F>(&self, inspect: F) -> Result<T, ResourceError>
    where
        T: Send + 'static,
        F: FnOnce(&ResourceGovernorSnapshot) -> Result<T, ResourceError> + Send + 'static;
}

/// In-memory governor used by early Reborn contract tests.
#[derive(Debug)]
pub struct InMemoryResourceGovernor {
    state: Mutex<ResourceState>,
    clock: Arc<dyn Clock>,
    /// Optional sink that receives `BudgetEvent`s as reservations,
    /// reconciliations, warnings, and denials happen. Wired by composition;
    /// defaults to [`NoOpBudgetEventSink`] so the governor stays usable
    /// without observability.
    event_sink: Arc<dyn BudgetEventSink>,
}

impl Default for InMemoryResourceGovernor {
    fn default() -> Self {
        Self {
            state: Mutex::new(ResourceState::default()),
            clock: Arc::new(SystemClock),
            event_sink: Arc::new(NoOpBudgetEventSink),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ResourceState {
    pub(crate) limits: HashMap<ResourceAccount, ResourceLimits>,
    pub(crate) reserved_by_account: HashMap<ResourceAccount, ResourceTally>,
    pub(crate) usage_by_account: HashMap<ResourceAccount, ResourceTally>,
    pub(crate) reservations: HashMap<ResourceReservationId, ReservationRecord>,
    /// Per-account period anchors. `period_end_at_anchor[acc]` is the UTC
    /// instant at which `usage_by_account[acc]` was last advanced; any
    /// `now >= period_end_at_anchor[acc]` triggers a fresh window before the
    /// next limit check. Missing entries inherit `PerInvocation` semantics
    /// (no carry-over). Storage is best-effort and recomputed from
    /// `ResourceLimits::period` on each mutation; v1 snapshots that lack
    /// this field migrate transparently.
    pub(crate) period_anchors: HashMap<ResourceAccount, DateTime<Utc>>,
}

/// Snapshot of accumulated period-scoped spend + reserved.
///
/// Returned by [`ResourceGovernor`] query helpers so callers can render
/// utilization in UI without re-implementing the period-rollover rules.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PeriodLedger {
    pub period_start: DateTime<Utc>,
    pub period_end: DateTime<Utc>,
    pub spent: ResourceTally,
    pub reserved: ResourceTally,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ReservationRecord {
    pub(crate) reservation: ResourceReservation,
    pub(crate) accounts: Vec<ResourceAccount>,
    pub(crate) tally: ResourceTally,
    pub(crate) status: ReservationStatus,
    pub(crate) actual: Option<ResourceUsage>,
    /// When the hold was taken. The only age basis a stale-`Active` sweeper
    /// has: a reservation whose owner died before releasing leaves an
    /// `Active` record that replays forever. `None` for records written
    /// before this field existed — those are never swept, because an
    /// unknown age cannot be proven stale.
    ///
    /// Rollback restriction. Reading forward is safe (`serde(default)`), and a
    /// record without a timestamp still serializes byte-identically
    /// (`skip_serializing_if`), so snapshots written before this field are
    /// unaffected. Reading *backward* is not: [`ReservationRecordSerde`] uses
    /// `deny_unknown_fields`, so a binary predating this field rejects any
    /// snapshot containing a reservation taken after the upgrade — the whole
    /// snapshot load fails closed rather than dropping the field. Rolling the
    /// governor back therefore requires restoring a snapshot written before the
    /// upgrade and validating that its delta cursor matches the retained delta
    /// log before starting the old binary (the log replays unchanged from that
    /// cursor). The schema version is deliberately not bumped, because bumping
    /// it would fail the same load with a different message and break nothing
    /// extra.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reserved_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
#[serde(remote = "ResourceScope", deny_unknown_fields)]
struct StrictResourceScope {
    tenant_id: TenantId,
    user_id: UserId,
    #[serde(default)]
    agent_id: Option<AgentId>,
    #[serde(default)]
    project_id: Option<ProjectId>,
    #[serde(default)]
    mission_id: Option<MissionId>,
    #[serde(default)]
    thread_id: Option<ThreadId>,
    invocation_id: ironclaw_host_api::ids::InvocationId,
}

#[derive(Deserialize)]
#[serde(remote = "ResourceEstimate", deny_unknown_fields)]
struct StrictResourceEstimate {
    #[serde(default, with = "decimal_string_or_legacy_number::option")]
    usd: Option<Decimal>,
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    wall_clock_ms: Option<u64>,
    #[serde(default)]
    output_bytes: Option<u64>,
    #[serde(default)]
    network_egress_bytes: Option<u64>,
    #[serde(default)]
    process_count: Option<u32>,
    #[serde(default)]
    concurrency_slots: Option<u32>,
}

#[derive(Deserialize)]
#[serde(remote = "ResourceUsage", deny_unknown_fields)]
struct StrictResourceUsage {
    #[serde(with = "decimal_string_or_legacy_number")]
    usd: Decimal,
    input_tokens: u64,
    output_tokens: u64,
    wall_clock_ms: u64,
    output_bytes: u64,
    network_egress_bytes: u64,
    process_count: u32,
}

#[derive(Deserialize)]
#[serde(remote = "ResourceReservation", deny_unknown_fields)]
struct StrictResourceReservation {
    id: ResourceReservationId,
    #[serde(with = "StrictResourceScope")]
    scope: ResourceScope,
    #[serde(with = "StrictResourceEstimate")]
    estimate: ResourceEstimate,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReservationRecordSerde {
    #[serde(with = "StrictResourceReservation")]
    reservation: ResourceReservation,
    accounts: Vec<ResourceAccount>,
    tally: ResourceTally,
    status: ReservationStatus,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_strict_resource_usage"
    )]
    actual: Option<ResourceUsage>,
    #[serde(default)]
    reserved_at: Option<DateTime<Utc>>,
}

impl<'de> Deserialize<'de> for ReservationRecord {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = ReservationRecordSerde::deserialize(deserializer)?;
        Ok(Self {
            reservation: value.reservation,
            accounts: value.accounts,
            tally: value.tally,
            status: value.status,
            actual: value.actual,
            reserved_at: value.reserved_at,
        })
    }
}

fn deserialize_optional_strict_resource_usage<'de, D>(
    deserializer: D,
) -> Result<Option<ResourceUsage>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    struct StrictResourceUsageOption(#[serde(with = "StrictResourceUsage")] ResourceUsage);

    Option::<StrictResourceUsageOption>::deserialize(deserializer)
        .map(|value| value.map(|wrapper| wrapper.0))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceStateSerde {
    limits: Vec<(ResourceAccount, ResourceLimits)>,
    reserved_by_account: Vec<(ResourceAccount, ResourceTally)>,
    usage_by_account: Vec<(ResourceAccount, ResourceTally)>,
    reservations: Vec<(ResourceReservationId, ReservationRecord)>,
    /// Per-account period anchors, populated on v2 snapshots and absent on
    /// v1 snapshots. v1 → v2 migration treats a missing entry as the
    /// default `BudgetPeriod::PerInvocation` semantics (no carry-over).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    period_anchors: Option<Vec<(ResourceAccount, DateTime<Utc>)>>,
}

impl Serialize for ResourceState {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        ResourceStateSerde {
            limits: self
                .limits
                .iter()
                .map(|(account, limits)| (account.clone(), limits.clone()))
                .collect(),
            reserved_by_account: self
                .reserved_by_account
                .iter()
                .map(|(account, tally)| (account.clone(), tally.clone()))
                .collect(),
            usage_by_account: self
                .usage_by_account
                .iter()
                .map(|(account, tally)| (account.clone(), tally.clone()))
                .collect(),
            reservations: self
                .reservations
                .iter()
                .map(|(id, record)| (*id, record.clone()))
                .collect(),
            period_anchors: if self.period_anchors.is_empty() {
                None
            } else {
                Some(
                    self.period_anchors
                        .iter()
                        .map(|(account, anchor)| (account.clone(), *anchor))
                        .collect(),
                )
            },
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ResourceState {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = ResourceStateSerde::deserialize(deserializer)?;
        Ok(Self {
            limits: value.limits.into_iter().collect(),
            reserved_by_account: value.reserved_by_account.into_iter().collect(),
            usage_by_account: value.usage_by_account.into_iter().collect(),
            reservations: value.reservations.into_iter().collect(),
            period_anchors: value
                .period_anchors
                .map(|entries| entries.into_iter().collect())
                .unwrap_or_default(),
        })
    }
}

impl InMemoryResourceGovernor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            state: Mutex::new(ResourceState::default()),
            clock,
            event_sink: Arc::new(NoOpBudgetEventSink),
        }
    }

    /// Plug in an audit/SSE sink. Every `reserve`, `reconcile`, `release`,
    /// warning, and approval/denial emits a [`BudgetEvent`] to this sink.
    /// Calls are best-effort and synchronous; sinks must be cheap (forward
    /// to a `broadcast` channel for SSE).
    pub fn with_event_sink(mut self, sink: Arc<dyn BudgetEventSink>) -> Self {
        self.event_sink = sink;
        self
    }

    pub fn reserved_for(&self, account: &ResourceAccount) -> ResourceTally {
        let now = self.clock.now();
        let mut state = self.lock_state();
        advance_period_if_rolled_over(&mut state, account, now);
        state
            .reserved_by_account
            .get(account)
            .cloned()
            .unwrap_or_default()
    }

    pub fn usage_for(&self, account: &ResourceAccount) -> ResourceTally {
        let now = self.clock.now();
        let mut state = self.lock_state();
        advance_period_if_rolled_over(&mut state, account, now);
        state
            .usage_by_account
            .get(account)
            .cloned()
            .unwrap_or_default()
    }

    fn lock_state(&self) -> MutexGuard<'_, ResourceState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl ResourceGovernor for InMemoryResourceGovernor {
    fn set_limit(
        &self,
        account: ResourceAccount,
        limits: ResourceLimits,
    ) -> Result<(), ResourceError> {
        let now = self.clock.now();
        set_limit_in_state(&mut self.lock_state(), account.clone(), limits, now);
        self.event_sink
            .emit(BudgetEvent::LimitChanged { account, at: now });
        Ok(())
    }

    fn reserve_with_outcome(
        &self,
        scope: ResourceScope,
        estimate: ResourceEstimate,
    ) -> Result<ReservationOutcome, ResourceError> {
        self.reserve_with_id_and_outcome(scope, estimate, ResourceReservationId::new())
    }

    fn reserve_with_id_and_outcome(
        &self,
        scope: ResourceScope,
        estimate: ResourceEstimate,
        reservation_id: ResourceReservationId,
    ) -> Result<ReservationOutcome, ResourceError> {
        let now = self.clock.now();
        let result = reserve_with_outcome_in_state(
            &mut self.lock_state(),
            scope,
            estimate,
            reservation_id,
            now,
        );
        emit_reserve_events(self.event_sink.as_ref(), &result, now);
        result
    }

    fn reconcile(
        &self,
        reservation_id: ResourceReservationId,
        actual: ResourceUsage,
    ) -> Result<ResourceReceipt, ResourceError> {
        let now = self.clock.now();
        let result = reconcile_in_state(&mut self.lock_state(), reservation_id, actual, now);
        if let Ok(receipt) = &result {
            self.event_sink.emit(BudgetEvent::Reconciled {
                account: most_specific_account(&receipt.scope),
                receipt: receipt.clone(),
                at: now,
            });
        }
        result
    }

    fn validate_reservation(&self, reservation: &ResourceReservation) -> Result<(), ResourceError> {
        validate_reservation_in_state(&mut self.lock_state(), reservation)
    }

    fn release(
        &self,
        reservation_id: ResourceReservationId,
    ) -> Result<ResourceReceipt, ResourceError> {
        let now = self.clock.now();
        let result = release_in_state(&mut self.lock_state(), reservation_id, now);
        if let Ok(receipt) = &result {
            self.event_sink.emit(BudgetEvent::Released {
                account: most_specific_account(&receipt.scope),
                receipt: receipt.clone(),
                at: now,
            });
        }
        result
    }

    fn account_snapshot(
        &self,
        account: &ResourceAccount,
    ) -> Result<Option<AccountSnapshot>, ResourceError> {
        let now = self.clock.now();
        Ok(account_snapshot_in_state(
            &mut self.lock_state(),
            account,
            now,
        ))
    }
}

/// Translate a `Result<ReservationOutcome, ResourceError>` to a stream of
/// `BudgetEvent`s. Emits `Warned` for every warning regardless of the
/// terminal outcome, then either `Reserved` (success), `ApprovalRequested`
/// (pause), or `Denied` (hard cap).
pub(crate) fn emit_reserve_events(
    sink: &dyn BudgetEventSink,
    result: &Result<ReservationOutcome, ResourceError>,
    at: DateTime<Utc>,
) {
    let warnings: &[BudgetWarning] = match result {
        Ok(outcome) => &outcome.warnings,
        Err(ResourceError::RequiresApproval { warnings, .. }) => warnings,
        Err(ResourceError::LimitExceeded { warnings, .. }) => warnings,
        Err(_) => &[],
    };
    for warning in warnings {
        sink.emit(BudgetEvent::Warned {
            warning: warning.clone(),
            at,
        });
    }
    match result {
        Ok(outcome) => {
            sink.emit(BudgetEvent::Reserved {
                account: most_specific_account(&outcome.reservation.scope),
                reservation: outcome.reservation.clone(),
                warnings: outcome.warnings.clone(),
                at,
            });
        }
        Err(ResourceError::RequiresApproval { needed, .. }) => {
            sink.emit(BudgetEvent::ApprovalRequested {
                needed: (**needed).clone(),
                at,
            });
        }
        Err(ResourceError::LimitExceeded { denial, .. }) => {
            sink.emit(BudgetEvent::Denied {
                denial: (**denial).clone(),
                at,
            });
        }
        Err(_) => {}
    }
}

/// The deepest account in the cascade — the one whose limits are the
/// "owning" cap for this reservation. Used for `Reserved`/`Reconciled`/
/// `Released` events so subscribers can route per-thread/per-project.
pub(crate) fn most_specific_account(scope: &ResourceScope) -> ResourceAccount {
    ResourceAccount::cascade(scope)
        .into_iter()
        .next_back()
        .unwrap_or_else(|| ResourceAccount::tenant(scope.tenant_id.clone()))
}

pub(crate) fn set_limit_in_state(
    state: &mut ResourceState,
    account: ResourceAccount,
    limits: ResourceLimits,
    now: DateTime<Utc>,
) {
    // Advance any existing ledger to the freshly-configured period boundary.
    // A period change resets accumulated `usage_by_account` for the account
    // because the new period semantics may differ from the prior shape.
    let prior_period = state.limits.get(&account).map(|l| l.period.clone());
    let new_period = limits.period.clone();
    if prior_period.as_ref() != Some(&new_period) {
        state.usage_by_account.remove(&account);
        state.period_anchors.remove(&account);
    }
    state.limits.insert(account.clone(), limits);
    // Set initial period anchor so subsequent reserves see correct bounds.
    let (_, period_end) = period_bounds(&new_period, now);
    state.period_anchors.insert(account, period_end);
}

pub(crate) fn advance_period_if_rolled_over(
    state: &mut ResourceState,
    account: &ResourceAccount,
    now: DateTime<Utc>,
) {
    let Some(limits) = state.limits.get(account) else {
        return;
    };
    let period = limits.period.clone();
    if matches!(period, BudgetPeriod::PerInvocation) {
        // PerInvocation has no accumulating ledger; nothing to roll over.
        return;
    }
    let needs_advance = state
        .period_anchors
        .get(account)
        .map(|anchor| period_has_rolled_over(*anchor, now))
        .unwrap_or(true);
    if needs_advance {
        state.usage_by_account.remove(account);
        let (_, new_end) = period_bounds(&period, now);
        state.period_anchors.insert(account.clone(), new_end);
    }
}

pub(crate) fn reserve_with_outcome_in_state(
    state: &mut ResourceState,
    scope: ResourceScope,
    estimate: ResourceEstimate,
    reservation_id: ResourceReservationId,
    now: DateTime<Utc>,
) -> Result<ReservationOutcome, ResourceError> {
    validate_estimate(&estimate)?;

    if state.reservations.contains_key(&reservation_id) {
        return Err(ResourceError::ReservationAlreadyExists { id: reservation_id });
    }
    let accounts = ResourceAccount::cascade(&scope);
    let requested = ResourceTally::from_estimate(&estimate);

    // Roll over any periods whose anchors have passed before checking limits.
    for account in &accounts {
        advance_period_if_rolled_over(state, account, now);
    }

    let mut warnings = Vec::new();
    for account in &accounts {
        if let Some(limits) = state.limits.get(account) {
            let usage = state
                .usage_by_account
                .get(account)
                .cloned()
                .unwrap_or_default();
            let reserved = state
                .reserved_by_account
                .get(account)
                .cloned()
                .unwrap_or_default();
            let period_end = state.period_anchors.get(account).copied();
            match evaluate_cascade_for_account(
                account, limits, &usage, &reserved, &requested, period_end,
            )? {
                CascadeOutcome::Allow(mut acc_warnings) => warnings.append(&mut acc_warnings),
                CascadeOutcome::RequiresApproval {
                    warnings: mut acc_warnings,
                    needed,
                } => {
                    warnings.append(&mut acc_warnings);
                    return Err(ResourceError::RequiresApproval {
                        needed: Box::new(needed),
                        warnings,
                    });
                }
                CascadeOutcome::Deny {
                    warnings: mut acc_warnings,
                    denial,
                } => {
                    warnings.append(&mut acc_warnings);
                    return Err(ResourceError::LimitExceeded {
                        denial: Box::new(denial),
                        warnings,
                    });
                }
            }
        }
    }

    let reservation = ResourceReservation {
        id: reservation_id,
        scope,
        estimate,
    };

    for account in &accounts {
        state
            .reserved_by_account
            .entry(account.clone())
            .or_default()
            .add_assign(&requested);
    }

    state.reservations.insert(
        reservation.id,
        ReservationRecord {
            reservation: reservation.clone(),
            accounts,
            tally: requested,
            status: ReservationStatus::Active,
            actual: None,
            reserved_at: Some(now),
        },
    );

    Ok(ReservationOutcome {
        reservation,
        warnings,
    })
}

pub(crate) fn reconcile_in_state(
    state: &mut ResourceState,
    reservation_id: ResourceReservationId,
    actual: ResourceUsage,
    now: DateTime<Utc>,
) -> Result<ResourceReceipt, ResourceError> {
    let mut record = state
        .reservations
        .remove(&reservation_id)
        .ok_or(ResourceError::UnknownReservation { id: reservation_id })?;

    if record.status != ReservationStatus::Active {
        let status = record.status;
        state.reservations.insert(reservation_id, record);
        return Err(ResourceError::ReservationClosed {
            id: reservation_id,
            status,
        });
    }

    if let Err(error) = validate_usage(&actual) {
        state.reservations.insert(reservation_id, record);
        return Err(error);
    }

    for account in &record.accounts {
        advance_period_if_rolled_over(state, account, now);
        state
            .reserved_by_account
            .entry(account.clone())
            .or_default()
            .sub_assign(&record.tally);
        state
            .usage_by_account
            .entry(account.clone())
            .or_default()
            .add_assign(&ResourceTally::from_usage(&actual));
    }

    record.status = ReservationStatus::Reconciled;
    record.actual = Some(actual.clone());
    let receipt = ResourceReceipt {
        id: reservation_id,
        scope: record.reservation.scope.clone(),
        status: ReservationStatus::Reconciled,
        estimate: record.reservation.estimate.clone(),
        actual: Some(actual),
    };
    state.reservations.insert(reservation_id, record);
    Ok(receipt)
}

fn validate_reservation_in_state(
    state: &mut ResourceState,
    reservation: &ResourceReservation,
) -> Result<(), ResourceError> {
    let record = state
        .reservations
        .get(&reservation.id)
        .ok_or(ResourceError::UnknownReservation { id: reservation.id })?;
    if record.status != ReservationStatus::Active {
        return Err(ResourceError::ReservationClosed {
            id: reservation.id,
            status: record.status,
        });
    }
    if record.reservation != *reservation {
        return Err(ResourceError::ReservationMismatch { id: reservation.id });
    }
    Ok(())
}

pub(crate) fn release_in_state(
    state: &mut ResourceState,
    reservation_id: ResourceReservationId,
    now: DateTime<Utc>,
) -> Result<ResourceReceipt, ResourceError> {
    let mut record = state
        .reservations
        .remove(&reservation_id)
        .ok_or(ResourceError::UnknownReservation { id: reservation_id })?;

    if record.status != ReservationStatus::Active {
        let status = record.status;
        state.reservations.insert(reservation_id, record);
        return Err(ResourceError::ReservationClosed {
            id: reservation_id,
            status,
        });
    }

    for account in &record.accounts {
        advance_period_if_rolled_over(state, account, now);
        state
            .reserved_by_account
            .entry(account.clone())
            .or_default()
            .sub_assign(&record.tally);
    }

    record.status = ReservationStatus::Released;
    let receipt = ResourceReceipt {
        id: reservation_id,
        scope: record.reservation.scope.clone(),
        status: ReservationStatus::Released,
        estimate: record.reservation.estimate.clone(),
        actual: None,
    };
    state.reservations.insert(reservation_id, record);
    Ok(receipt)
}

pub(crate) fn account_snapshot_in_state(
    state: &mut ResourceState,
    account: &ResourceAccount,
    now: DateTime<Utc>,
) -> Option<AccountSnapshot> {
    advance_period_if_rolled_over(state, account, now);
    let limits = state.limits.get(account).cloned();
    let reserved = state
        .reserved_by_account
        .get(account)
        .cloned()
        .unwrap_or_default();
    let spent = state
        .usage_by_account
        .get(account)
        .cloned()
        .unwrap_or_default();
    if limits.is_none() && reserved == ResourceTally::default() && spent == ResourceTally::default()
    {
        return None;
    }
    let period = limits
        .as_ref()
        .map(|l| l.period.clone())
        .unwrap_or_default();
    // Rolling24h is anchored to when the limit was set (or last rolled
    // over) — not to `now`. Derive the start from the stored anchor so
    // the snapshot reports the window the ledger is actually accumulating
    // against. For Calendar/PerInvocation, `period_bounds(now)` already
    // returns the correct wall-clock-anchored window.
    let (period_start, period_end) = match (state.period_anchors.get(account), &period) {
        (Some(end), BudgetPeriod::Rolling24h) => (*end - Duration::hours(24), *end),
        _ => period_bounds(&period, now),
    };
    Some(AccountSnapshot {
        account: account.clone(),
        limits,
        ledger: PeriodLedger {
            period_start,
            period_end,
            spent,
            reserved,
        },
    })
}

fn validate_estimate(estimate: &ResourceEstimate) -> Result<(), ResourceError> {
    if let Some(usd) = estimate.usd
        && usd < Decimal::ZERO
    {
        return Err(ResourceError::InvalidEstimate {
            dimension: ResourceDimension::Usd,
            reason: "must be non-negative",
        });
    }

    Ok(())
}

fn validate_usage(usage: &ResourceUsage) -> Result<(), ResourceError> {
    if usage.usd < Decimal::ZERO {
        return Err(ResourceError::InvalidEstimate {
            dimension: ResourceDimension::Usd,
            reason: "must be non-negative",
        });
    }

    Ok(())
}

/// Result of evaluating one account in the cascade.
///
/// Each variant carries the *accumulated* warnings produced across every
/// dimension and threshold check, not just the first one. Earlier
/// implementations short-circuited on the first non-`Allow` intervention,
/// which silently dropped warnings the UI / audit sink should still see —
/// see the #3841 follow-up "report accumulated metrics before pausing".
enum CascadeOutcome {
    /// Reservation allowed, optionally with warning entries (warn threshold
    /// crossed but pause threshold not yet).
    Allow(Vec<BudgetWarning>),
    /// Pause threshold crossed — caller must surface an approval gate.
    /// `warnings` are dimensions on this same account that crossed the warn
    /// threshold before the pause point was hit.
    RequiresApproval {
        warnings: Vec<BudgetWarning>,
        needed: ResourceApprovalNeeded,
    },
    /// Hard limit exceeded — fail closed.
    /// `warnings` are dimensions on this same account that crossed the warn
    /// or pause threshold before this terminal denial fired.
    Deny {
        warnings: Vec<BudgetWarning>,
        denial: ResourceDenial,
    },
}

/// Evaluate one account in the cascade. Hard denial wins over approval
/// requirement (a 100% overrun is never "ask the user", it's "stop"). In
/// either terminal outcome we still carry through every warning the
/// dimensions produced so the audit sink / UI can render the full picture.
fn evaluate_cascade_for_account(
    account: &ResourceAccount,
    limits: &ResourceLimits,
    usage: &ResourceTally,
    reserved: &ResourceTally,
    requested: &ResourceTally,
    period_end: Option<DateTime<Utc>>,
) -> Result<CascadeOutcome, ResourceError> {
    // Collect warnings across every dimension first. Even if a later step
    // hard-denies or pauses, these warnings should still surface to the
    // event sink so users see the warn signal that preceded the terminal.
    let (warnings, approval) =
        check_thresholds_all_interventions(account, limits, usage, reserved, requested, period_end);
    if let Some(denial) = check_limits_first_denial(account, limits, usage, reserved, requested) {
        return Ok(CascadeOutcome::Deny { warnings, denial });
    }
    if let Some(needed) = approval {
        return Ok(CascadeOutcome::RequiresApproval { warnings, needed });
    }
    Ok(CascadeOutcome::Allow(warnings))
}

/// Threshold-driven intervention (warn or pause-with-approval).
enum ThresholdIntervention {
    Warning(BudgetWarning),
    Approval(ResourceApprovalNeeded),
}

/// Returns the first denied dimension in canonical resource order.
///
/// `Some(0)` or `Some(<0)` in any dimension is treated as unlimited (see
/// [`ResourceLimits`] docstring); `None` is also unlimited.
fn check_limits_first_denial(
    account: &ResourceAccount,
    limits: &ResourceLimits,
    usage: &ResourceTally,
    reserved: &ResourceTally,
    requested: &ResourceTally,
) -> Option<ResourceDenial> {
    check_decimal(
        account,
        ResourceDimension::Usd,
        limits.max_usd,
        usage.usd,
        reserved.usd,
        requested.usd,
    )
    .or_else(|| {
        check_integer(
            account,
            ResourceDimension::InputTokens,
            limits.max_input_tokens,
            usage.input_tokens,
            reserved.input_tokens,
            requested.input_tokens,
        )
    })
    .or_else(|| {
        check_integer(
            account,
            ResourceDimension::OutputTokens,
            limits.max_output_tokens,
            usage.output_tokens,
            reserved.output_tokens,
            requested.output_tokens,
        )
    })
    .or_else(|| {
        check_integer(
            account,
            ResourceDimension::WallClockMs,
            limits.max_wall_clock_ms,
            usage.wall_clock_ms,
            reserved.wall_clock_ms,
            requested.wall_clock_ms,
        )
    })
    .or_else(|| {
        check_integer(
            account,
            ResourceDimension::OutputBytes,
            limits.max_output_bytes,
            usage.output_bytes,
            reserved.output_bytes,
            requested.output_bytes,
        )
    })
    .or_else(|| {
        check_integer(
            account,
            ResourceDimension::NetworkEgressBytes,
            limits.max_network_egress_bytes,
            usage.network_egress_bytes,
            reserved.network_egress_bytes,
            requested.network_egress_bytes,
        )
    })
    .or_else(|| {
        check_integer(
            account,
            ResourceDimension::ProcessCount,
            limits.max_process_count.map(u64::from),
            u64::from(usage.process_count),
            u64::from(reserved.process_count),
            u64::from(requested.process_count),
        )
    })
    .or_else(|| {
        check_integer(
            account,
            ResourceDimension::ConcurrencySlots,
            limits.max_concurrency_slots.map(u64::from),
            u64::from(usage.concurrency_slots),
            u64::from(reserved.concurrency_slots),
            u64::from(requested.concurrency_slots),
        )
    })
}

/// Walk every dimension, collecting every warning along the way. Returns
/// the first pause-approval (a single account can only be paused on one
/// dimension at a time, but every warning that fired before / alongside
/// the pause is still in `warnings`).
fn check_thresholds_all_interventions(
    account: &ResourceAccount,
    limits: &ResourceLimits,
    usage: &ResourceTally,
    reserved: &ResourceTally,
    requested: &ResourceTally,
    period_end: Option<DateTime<Utc>>,
) -> (Vec<BudgetWarning>, Option<ResourceApprovalNeeded>) {
    let mut warnings: Vec<BudgetWarning> = Vec::new();
    let mut approval: Option<ResourceApprovalNeeded> = None;
    if limits.thresholds.pause_at >= 1.0 && limits.thresholds.warn_at >= 1.0 {
        return (warnings, approval);
    }
    let mut absorb = |intervention: ThresholdIntervention| match intervention {
        ThresholdIntervention::Warning(warning) => warnings.push(warning),
        ThresholdIntervention::Approval(needed) => {
            // Record a warning-shaped record for the paused dimension
            // even though the approval is the terminal action — if
            // another dimension hard-denies later in this pass, the
            // cascade returns `Deny { warnings, denial }` and the
            // pause signal would otherwise be lost (review feedback:
            // Medium #6). The warning carries the same dimension /
            // utilization / limit shape so downstream audit / SSE
            // consumers see every crossed threshold.
            warnings.push(BudgetWarning {
                account: needed.account.clone(),
                dimension: needed.dimension,
                utilization: needed.utilization,
                limit: needed.limit.clone(),
                period_end: needed.period_end,
            });
            if approval.is_none() {
                approval = Some(needed);
            }
        }
    };
    if let Some(intervention) = threshold_decimal(ThresholdInputs {
        account,
        dimension: ResourceDimension::Usd,
        limit: limits.max_usd,
        usage: usage.usd,
        reserved: reserved.usd,
        requested: requested.usd,
        thresholds: limits.thresholds,
        period_end,
    }) {
        absorb(intervention);
    }
    for (dimension, limit, usage_v, reserved_v, requested_v) in [
        (
            ResourceDimension::InputTokens,
            limits.max_input_tokens,
            usage.input_tokens,
            reserved.input_tokens,
            requested.input_tokens,
        ),
        (
            ResourceDimension::OutputTokens,
            limits.max_output_tokens,
            usage.output_tokens,
            reserved.output_tokens,
            requested.output_tokens,
        ),
        (
            ResourceDimension::WallClockMs,
            limits.max_wall_clock_ms,
            usage.wall_clock_ms,
            reserved.wall_clock_ms,
            requested.wall_clock_ms,
        ),
        (
            ResourceDimension::OutputBytes,
            limits.max_output_bytes,
            usage.output_bytes,
            reserved.output_bytes,
            requested.output_bytes,
        ),
        (
            ResourceDimension::NetworkEgressBytes,
            limits.max_network_egress_bytes,
            usage.network_egress_bytes,
            reserved.network_egress_bytes,
            requested.network_egress_bytes,
        ),
        (
            ResourceDimension::ProcessCount,
            limits.max_process_count.map(u64::from),
            u64::from(usage.process_count),
            u64::from(reserved.process_count),
            u64::from(requested.process_count),
        ),
        (
            ResourceDimension::ConcurrencySlots,
            limits.max_concurrency_slots.map(u64::from),
            u64::from(usage.concurrency_slots),
            u64::from(reserved.concurrency_slots),
            u64::from(requested.concurrency_slots),
        ),
    ] {
        if let Some(intervention) = threshold_integer(ThresholdInputs {
            account,
            dimension,
            limit,
            usage: usage_v,
            reserved: reserved_v,
            requested: requested_v,
            thresholds: limits.thresholds,
            period_end,
        }) {
            absorb(intervention);
        }
    }
    (warnings, approval)
}

fn check_decimal(
    account: &ResourceAccount,
    dimension: ResourceDimension,
    limit: Option<Decimal>,
    usage: Decimal,
    reserved: Decimal,
    requested: Decimal,
) -> Option<ResourceDenial> {
    // 0 (or negative) = unlimited per the convention in `ResourceLimits`.
    let limit = limit.filter(|v| *v > Decimal::ZERO)?;
    let exceeds = match usage
        .checked_add(reserved)
        .and_then(|subtotal| subtotal.checked_add(requested))
    {
        Some(total) => total > limit,
        None => true,
    };
    if exceeds {
        Some(ResourceDenial {
            account: account.clone(),
            dimension,
            limit: ResourceValue::Decimal(limit),
            current_usage: ResourceValue::Decimal(usage),
            active_reserved: ResourceValue::Decimal(reserved),
            requested: ResourceValue::Decimal(requested),
        })
    } else {
        None
    }
}

fn check_integer(
    account: &ResourceAccount,
    dimension: ResourceDimension,
    limit: Option<u64>,
    usage: u64,
    reserved: u64,
    requested: u64,
) -> Option<ResourceDenial> {
    // 0 = unlimited per the convention in `ResourceLimits`.
    let limit = limit.filter(|v| *v > 0)?;
    if usage.saturating_add(reserved).saturating_add(requested) > limit {
        Some(ResourceDenial {
            account: account.clone(),
            dimension,
            limit: ResourceValue::Integer(limit),
            current_usage: ResourceValue::Integer(usage),
            active_reserved: ResourceValue::Integer(reserved),
            requested: ResourceValue::Integer(requested),
        })
    } else {
        None
    }
}

/// Inputs to threshold evaluation. Bundled so the dimension-typed helpers stay
/// inside clippy's `too_many_arguments` default and so the cascade can pass
/// per-dimension snapshots without re-spelling six positional parameters.
struct ThresholdInputs<'a, T> {
    account: &'a ResourceAccount,
    dimension: ResourceDimension,
    limit: Option<T>,
    usage: T,
    reserved: T,
    requested: T,
    thresholds: BudgetThresholds,
    period_end: Option<DateTime<Utc>>,
}

fn threshold_decimal(inputs: ThresholdInputs<'_, Decimal>) -> Option<ThresholdIntervention> {
    let ThresholdInputs {
        account,
        dimension,
        limit,
        usage,
        reserved,
        requested,
        thresholds,
        period_end,
    } = inputs;
    let limit = limit.filter(|v| *v > Decimal::ZERO)?;
    let total = usage.checked_add(reserved)?.checked_add(requested)?;
    let utilization = decimal_to_f64(total) / decimal_to_f64(limit);
    // A threshold at or above 1.0 is "disabled": utilization that hits 1.0
    // is already a hard deny, so the only useful pause point is strictly
    // below 1.0. Approval at exactly 100% utilization fires when pause_at
    // is set below 1.0 (e.g. the recommended 0.90 default).
    if thresholds.pause_at < 1.0 && utilization >= thresholds.pause_at {
        return Some(ThresholdIntervention::Approval(ResourceApprovalNeeded {
            account: account.clone(),
            dimension,
            limit: ResourceValue::Decimal(limit),
            current_usage: ResourceValue::Decimal(usage),
            active_reserved: ResourceValue::Decimal(reserved),
            requested: ResourceValue::Decimal(requested),
            utilization,
            period_end,
        }));
    }
    if thresholds.warn_at < 1.0 && utilization >= thresholds.warn_at {
        return Some(ThresholdIntervention::Warning(BudgetWarning {
            account: account.clone(),
            dimension,
            utilization,
            limit: ResourceValue::Decimal(limit),
            period_end,
        }));
    }
    None
}

fn threshold_integer(inputs: ThresholdInputs<'_, u64>) -> Option<ThresholdIntervention> {
    let ThresholdInputs {
        account,
        dimension,
        limit,
        usage,
        reserved,
        requested,
        thresholds,
        period_end,
    } = inputs;
    let limit = limit.filter(|v| *v > 0)?;
    let total = usage.saturating_add(reserved).saturating_add(requested);
    let utilization = total as f64 / limit as f64;
    if thresholds.pause_at < 1.0 && utilization >= thresholds.pause_at {
        return Some(ThresholdIntervention::Approval(ResourceApprovalNeeded {
            account: account.clone(),
            dimension,
            limit: ResourceValue::Integer(limit),
            current_usage: ResourceValue::Integer(usage),
            active_reserved: ResourceValue::Integer(reserved),
            requested: ResourceValue::Integer(requested),
            utilization,
            period_end,
        }));
    }
    if thresholds.warn_at < 1.0 && utilization >= thresholds.warn_at {
        return Some(ThresholdIntervention::Warning(BudgetWarning {
            account: account.clone(),
            dimension,
            utilization,
            limit: ResourceValue::Integer(limit),
            period_end,
        }));
    }
    None
}

fn decimal_to_f64(d: Decimal) -> f64 {
    use rust_decimal::prelude::ToPrimitive;
    d.to_f64().unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record with no `reserved_at` must stay byte-identical on the wire, so
    /// snapshots written before that field existed keep loading in a binary
    /// that predates it. Documented in full on `ReservationRecord::reserved_at`:
    /// forward reads are safe, backward reads are not, because
    /// `ReservationRecordSerde` denies unknown fields.
    #[test]
    fn reservation_record_without_a_timestamp_omits_the_field_for_older_readers() {
        /// The pre-`reserved_at` reader, reproduced field for field.
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        #[allow(dead_code)]
        struct LegacyReservationRecordSerde {
            reservation: serde_json::Value,
            accounts: serde_json::Value,
            tally: serde_json::Value,
            status: serde_json::Value,
            #[serde(default)]
            actual: Option<serde_json::Value>,
        }

        let scope = ResourceScope::system();
        let record = ReservationRecord {
            reservation: ResourceReservation {
                id: ironclaw_host_api::ids::ResourceReservationId::new(),
                scope: scope.clone(),
                estimate: ResourceEstimate::default(),
            },
            accounts: Vec::new(),
            tally: ResourceTally::default(),
            status: ReservationStatus::Active,
            actual: None,
            reserved_at: None,
        };
        let legacy_shaped = serde_json::to_value(&record).expect("serialize");
        assert!(
            legacy_shaped.get("reserved_at").is_none(),
            "a timestampless record must not grow a key an older reader rejects"
        );
        serde_json::from_value::<LegacyReservationRecordSerde>(legacy_shaped)
            .expect("an older binary must still load a timestampless record");

        let stamped = serde_json::to_value(&ReservationRecord {
            reserved_at: Some(Utc::now()),
            ..record
        })
        .expect("serialize");
        assert!(
            serde_json::from_value::<LegacyReservationRecordSerde>(stamped).is_err(),
            "a stamped record is not loadable by an older binary — this is the \
             documented rollback restriction, not an accident"
        );
    }

    #[test]
    fn snapshot_loads_every_accepted_schema_as_the_current_one() {
        let state = serde_json::json!({
            "limits": [],
            "reserved_by_account": [],
            "usage_by_account": [],
            "reservations": []
        });
        for (case, snapshot) in [
            ("unversioned", serde_json::json!({ "state": state })),
            (
                "v1",
                serde_json::json!({ "schema_version": 1, "state": state }),
            ),
        ] {
            let loaded: ResourceGovernorSnapshot = serde_json::from_value(snapshot).expect(case);
            assert_eq!(
                serde_json::to_value(&loaded).expect(case)["schema_version"],
                serde_json::json!(3),
                "{case}"
            );
        }
    }

    #[test]
    fn snapshot_rejects_shapes_it_does_not_know() {
        let scope = ResourceScope {
            tenant_id: TenantId::new("tenant1").expect("tenant"),
            user_id: UserId::new("user1").expect("user"),
            ..ResourceScope::system()
        };
        let account = ResourceAccount::tenant(scope.tenant_id.clone());
        let id = ResourceReservationId::new();
        let now = Utc::now();
        let mut snapshot = ResourceGovernorSnapshot::default();
        set_limit_in_state(&mut snapshot.state, account, ResourceLimits::default(), now);
        reserve_with_outcome_in_state(
            &mut snapshot.state,
            scope,
            ResourceEstimate::default(),
            id,
            now,
        )
        .expect("reserve");
        reconcile_in_state(&mut snapshot.state, id, ResourceUsage::default(), now)
            .expect("reconcile");
        let valid = serde_json::to_value(&snapshot).expect("serialize");
        serde_json::from_value::<ResourceGovernorSnapshot>(valid.clone()).expect("valid");

        for parent in [
            "",
            "/state/limits/0/1",
            "/state/reservations/0/1/reservation/scope",
            "/state/reservations/0/1/reservation/estimate",
            "/state/reservations/0/1/actual",
        ] {
            let mut broken = valid.clone();
            broken.pointer_mut(parent).expect(parent)["unexpected"] = serde_json::json!(true);
            let error = serde_json::from_value::<ResourceGovernorSnapshot>(broken)
                .expect_err(parent)
                .to_string();
            assert!(error.contains("unknown field"), "{parent}: {error}");
        }

        let mut newer = valid;
        newer["schema_version"] = serde_json::json!(999);
        for (snapshot, expected) in [
            (serde_json::json!({ "schema_version": 1 }), "missing field"),
            (
                newer,
                "unsupported resource governor snapshot schema version 999",
            ),
        ] {
            let error = serde_json::from_value::<ResourceGovernorSnapshot>(snapshot)
                .expect_err(expected)
                .to_string();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn resource_value_decimal_uses_stable_string_json() {
        let value = ResourceValue::Decimal(Decimal::new(125, 2));
        let encoded = serde_json::to_value(&value).unwrap();

        assert_eq!(
            encoded,
            serde_json::json!({
                "kind": "decimal",
                "value": "1.25"
            })
        );
        assert_eq!(
            serde_json::from_value::<ResourceValue>(encoded).unwrap(),
            value
        );
    }

    #[test]
    fn resource_tally_usd_uses_stable_string_json() {
        let tally = ResourceTally {
            usd: Decimal::new(625, 2),
            ..ResourceTally::default()
        };
        let encoded = serde_json::to_value(&tally).unwrap();

        assert_eq!(encoded["usd"], "6.25");
        assert_eq!(
            serde_json::from_value::<ResourceTally>(encoded).unwrap(),
            tally
        );
    }

    #[test]
    fn legacy_numeric_decimal_json_still_decodes() {
        let value = serde_json::from_value::<ResourceValue>(serde_json::json!({
            "kind": "decimal",
            "value": 1.25
        }))
        .unwrap();
        assert_eq!(value, ResourceValue::Decimal(Decimal::new(125, 2)));

        let tally = serde_json::from_value::<ResourceTally>(serde_json::json!({
            "usd": 6.25,
            "input_tokens": 0,
            "output_tokens": 0,
            "wall_clock_ms": 0,
            "output_bytes": 0,
            "network_egress_bytes": 0,
            "process_count": 0,
            "concurrency_slots": 0
        }))
        .unwrap();
        assert_eq!(tally.usd, Decimal::new(625, 2));

        let limits = serde_json::from_value::<ResourceLimits>(serde_json::json!({
            "max_usd": 1000.0,
            "max_input_tokens": null,
            "max_output_tokens": null,
            "max_wall_clock_ms": null,
            "max_output_bytes": null,
            "max_network_egress_bytes": null,
            "max_process_count": null,
            "max_concurrency_slots": null,
            "period": { "kind": "rolling24h" },
            "thresholds": {
                "warn_at": 1.0,
                "pause_at": 1.0
            }
        }))
        .unwrap();
        assert_eq!(limits.max_usd, Some(Decimal::from(1000)));

        let limits_without_usd = serde_json::from_value::<ResourceLimits>(serde_json::json!({
            "max_input_tokens": null,
            "max_output_tokens": null,
            "max_wall_clock_ms": null,
            "max_output_bytes": null,
            "max_network_egress_bytes": null,
            "max_process_count": null,
            "max_concurrency_slots": null,
            "period": { "kind": "rolling24h" },
            "thresholds": {
                "warn_at": 1.0,
                "pause_at": 1.0
            }
        }))
        .unwrap();
        assert_eq!(limits_without_usd.max_usd, None);
    }
}
