//! First-touch seeding policy consumed by
//! [`crate::GovernorBackedAccountant`].
//!
//! When composition supplies a [`BudgetSeedingPolicy`], the accountant
//! installs the bundled limits the first time it sees a particular
//! `ResourceAccount` in the cascade — but only if no limit is already
//! in place. This lets composition declare defaults once at boot
//! without forcing a "seed every user" migration; the cost of the
//! first model call by a fresh user covers the seeding write.

use std::sync::Arc;

use dashmap::DashSet;
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_resources::{
    BudgetPeriod, BudgetThresholds, ResourceAccount, ResourceError, ResourceGovernor,
    ResourceLimits,
};
use rust_decimal::Decimal;

/// Composition-supplied first-touch seeding policy. Holds the limits
/// that get installed on first contact for the user and project
/// cascade levels.
#[derive(Debug, Clone)]
pub struct BudgetSeedingPolicy {
    pub user_daily: ResourceLimits,
    pub project_daily: ResourceLimits,
}

impl BudgetSeedingPolicy {
    /// Construct from typed defaults, expressed as `(usd, period,
    /// thresholds)`. Use `Decimal::ZERO` for unlimited per the
    /// governor's `0 = unlimited` convention.
    pub fn new(
        user_daily_usd: Decimal,
        project_daily_usd: Decimal,
        period: BudgetPeriod,
        thresholds: BudgetThresholds,
    ) -> Self {
        let user_daily = ResourceLimits::default()
            .set_max_usd(user_daily_usd)
            .set_period(period.clone())
            .set_thresholds(thresholds);
        let project_daily = ResourceLimits::default()
            .set_max_usd(project_daily_usd)
            .set_period(period)
            .set_thresholds(thresholds);
        Self {
            user_daily,
            project_daily,
        }
    }
}

/// Applies a [`BudgetSeedingPolicy`] once per account. Clones share the
/// seeded set, so the model-call accountant and the embedding budget seed
/// each account once between them.
#[derive(Debug, Clone, Default)]
pub(crate) struct BudgetSeeder {
    policy: Option<BudgetSeedingPolicy>,
    /// Accounts already successfully seeded this process lifetime.
    /// Bounded by the number of distinct (user, project) pairs the
    /// process sees; production tenants typically have O(1k) entries.
    seeded: Arc<DashSet<ResourceAccount>>,
}

impl BudgetSeeder {
    pub(crate) fn new(policy: BudgetSeedingPolicy) -> Self {
        Self {
            policy: Some(policy),
            seeded: Arc::new(DashSet::new()),
        }
    }

    /// Install the policy's user (and project) limits on first touch when
    /// none is set. A no-op without a policy.
    pub(crate) fn seed_if_missing(
        &self,
        governor: &dyn ResourceGovernor,
        scope: &ResourceScope,
    ) -> Result<(), ResourceError> {
        let Some(policy) = self.policy.as_ref() else {
            return Ok(());
        };
        let user_account = ResourceAccount::user(scope.tenant_id.clone(), scope.user_id.clone());
        self.install_if_unseeded(governor, &user_account, &policy.user_daily)?;
        if let Some(project_id) = scope.project_id.clone() {
            let project_account = ResourceAccount::project(
                scope.tenant_id.clone(),
                scope.user_id.clone(),
                project_id,
            );
            self.install_if_unseeded(governor, &project_account, &policy.project_daily)?;
        }
        Ok(())
    }

    fn install_if_unseeded(
        &self,
        governor: &dyn ResourceGovernor,
        account: &ResourceAccount,
        limits: &ResourceLimits,
    ) -> Result<(), ResourceError> {
        if self.seeded.contains(account) {
            return Ok(());
        }
        // Honor existing user/admin overrides: a successful read showing
        // an existing limit means seeding is a no-op. We mark seeded only
        // after the governor has confirmed the state (read or write) — a
        // failed snapshot/set_limit must not poison the cache, or future
        // reservations will silently proceed without the intended default
        // cap (rules/error-handling.md, "Silent-Failure Anti-Patterns").
        match governor.account_snapshot(account)? {
            Some(snapshot) if snapshot.limits.is_some() => {}
            _ => governor.set_limit(account.clone(), limits.clone())?,
        }
        self.seeded.insert(account.clone());
        Ok(())
    }
}
