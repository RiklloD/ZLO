//! Usage-budget accounting for embedding calls.
//!
//! [`BudgetedEmbeddingProvider`] wraps the deployment's embedding provider and
//! charges every call against the same [`ResourceGovernor`] accounts the
//! model-call accountant ([`crate::GovernorBackedAccountant`]) charges:
//! reserve an estimate before the call, reconcile to the provider-reported
//! usage after it, release on failure or cancellation. The caller's
//! [`EmbeddingRequest::scope`] (tenant / user / agent / project) is the
//! account, so a memory write's chunk embedding and its recall query are
//! billed to the memory operation's own scope.
//!
//! An embedding call never opens a budget approval gate: no one is waiting to
//! approve a background chunk embedding, and every consumer degrades without
//! vectors (memory stores the document text-only and searches full text). A
//! budget that has no room fails the call with
//! [`EmbeddingError::BudgetExhausted`] before anything is sent.
//!
//! The budget is bound late ([`EmbeddingBudgetSlot`]): the memory provider is
//! assembled before the runtime's governor exists. Until bound, calls pass
//! through unaccounted — the same as model calls in a deployment that builds
//! no accountant (budget enforcement off, or no cost table).

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use ironclaw_host_api::ids::ResourceReservationId;
use ironclaw_host_api::resource::{ResourceEstimate, ResourceScope, ResourceUsage};
use ironclaw_llm::embeddings::{
    EmbeddingError, EmbeddingLimits, EmbeddingProvider, EmbeddingRequest, EmbeddingResponse,
    EmbeddingUsage,
};
use ironclaw_resources::{ResourceError, ResourceGovernor};
use rust_decimal::Decimal;

use crate::budget_seeding::{BudgetSeeder, BudgetSeedingPolicy};

const LOG_TARGET: &str = "ironclaw_loop_host::embedding_budget";

/// The governor, first-touch seeding and overestimate factor embedding calls
/// are charged through. Production takes it from the model-call accountant
/// ([`crate::GovernorBackedAccountant::embedding_budget`]) so both share one
/// seeded set.
#[derive(Clone)]
pub struct EmbeddingBudget {
    governor: Arc<dyn ResourceGovernor>,
    seeder: BudgetSeeder,
    overestimate_factor: Decimal,
}

impl std::fmt::Debug for EmbeddingBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbeddingBudget")
            .field("overestimate_factor", &self.overestimate_factor)
            .finish_non_exhaustive()
    }
}

impl EmbeddingBudget {
    /// A budget over `governor` with its own seeding (`None`: limits are
    /// whatever the governor already holds).
    pub fn standalone(
        governor: Arc<dyn ResourceGovernor>,
        seeding_policy: Option<BudgetSeedingPolicy>,
        overestimate_factor: Decimal,
    ) -> Self {
        let seeder = seeding_policy.map(BudgetSeeder::new).unwrap_or_default();
        Self::new(governor, seeder, overestimate_factor)
    }

    pub(crate) fn new(
        governor: Arc<dyn ResourceGovernor>,
        seeder: BudgetSeeder,
        overestimate_factor: Decimal,
    ) -> Self {
        Self {
            governor,
            seeder,
            overestimate_factor,
        }
    }

    /// Seed the scope's accounts, then reserve `tokens × usd_per_token ×
    /// overestimate`. A full budget is [`EmbeddingError::BudgetExhausted`];
    /// any other governor failure fails closed as
    /// [`EmbeddingError::BudgetUnavailable`].
    fn reserve(
        &self,
        scope: &ResourceScope,
        estimated_tokens: u64,
        usd_per_token: Decimal,
    ) -> Result<HeldReservation<'_>, EmbeddingError> {
        let unavailable = |error: ResourceError| {
            tracing::debug!(target: LOG_TARGET, %error, "embedding budget unavailable; skipping the call");
            EmbeddingError::BudgetUnavailable {
                reason: error.to_string(),
            }
        };
        self.seeder
            .seed_if_missing(self.governor.as_ref(), scope)
            .map_err(unavailable)?;
        let usd = Decimal::from(estimated_tokens) * usd_per_token * self.overestimate_factor;
        let estimate = ResourceEstimate {
            usd: (usd > Decimal::ZERO).then_some(usd),
            input_tokens: Some(estimated_tokens),
            output_tokens: Some(0),
            ..ResourceEstimate::default()
        };
        match self.governor.reserve(scope.clone(), estimate) {
            Ok(reservation) => Ok(HeldReservation {
                governor: self.governor.as_ref(),
                id: Some(reservation.id),
            }),
            Err(ResourceError::LimitExceeded { .. } | ResourceError::RequiresApproval { .. }) => {
                tracing::debug!(target: LOG_TARGET, "embedding budget exhausted; skipping the call");
                Err(EmbeddingError::BudgetExhausted)
            }
            Err(error) => Err(unavailable(error)),
        }
    }
}

/// An active reservation. Dropped unsettled (provider error, or the caller
/// dropped the call on a timeout), it is released, so a cancelled embedding
/// never holds budget.
struct HeldReservation<'a> {
    governor: &'a dyn ResourceGovernor,
    id: Option<ResourceReservationId>,
}

impl HeldReservation<'_> {
    fn settle(mut self, actual: ResourceUsage) {
        let Some(id) = self.id.take() else {
            return;
        };
        if let Err(error) = self.governor.reconcile(id, actual) {
            tracing::debug!(target: LOG_TARGET, %error, "embedding usage reconcile failed; releasing the reservation");
            self.release(id);
        }
    }

    fn release(&self, id: ResourceReservationId) {
        if let Err(error) = self.governor.release(id) {
            tracing::debug!(target: LOG_TARGET, %error, "embedding reservation release failed");
        }
    }
}

impl Drop for HeldReservation<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.release(id);
        }
    }
}

/// Late-bound [`EmbeddingBudget`]. Clones share the slot; the first bind
/// wins.
#[derive(Debug, Clone, Default)]
pub struct EmbeddingBudgetSlot(Arc<OnceLock<EmbeddingBudget>>);

impl EmbeddingBudgetSlot {
    pub fn bind(&self, budget: EmbeddingBudget) {
        if self.0.set(budget).is_err() {
            tracing::debug!(target: LOG_TARGET, "embedding budget already bound; keeping the first");
        }
    }

    fn get(&self) -> Option<&EmbeddingBudget> {
        self.0.get()
    }
}

/// USD per input token for embedding `model`: the operator's configured
/// per-1k-token price when set, else the model catalog's input price
/// (`ironclaw_common::llm_costs`, which prices the OpenAI embedding family),
/// else zero — usage is still counted in tokens.
pub fn embedding_usd_per_token(
    model: &str,
    configured_usd_per_1k_tokens: Option<Decimal>,
) -> Decimal {
    if let Some(per_1k) = configured_usd_per_1k_tokens {
        return per_1k / Decimal::from(1000);
    }
    match ironclaw_common::llm_costs::model_cost(model) {
        Some((input_per_token, _)) => input_per_token,
        None => {
            tracing::debug!(
                target: LOG_TARGET,
                model,
                "no price for this embedding model; charging tokens at zero USD (set [embeddings] price_per_1k_tokens)"
            );
            Decimal::ZERO
        }
    }
}

/// The tokens a call is billed for: the provider's `prompt_tokens`, else its
/// `total_tokens`, else (a provider that reports none) the estimate.
fn billed_tokens(usage: EmbeddingUsage, estimated: u64) -> u64 {
    match (usage.prompt_tokens, usage.total_tokens) {
        (0, 0) => estimated,
        (0, total) => total,
        (prompt, _) => prompt,
    }
}

/// An [`EmbeddingProvider`] whose every call is charged to the caller's
/// usage budget. Delegates every other trait method unchanged.
pub struct BudgetedEmbeddingProvider {
    inner: Arc<dyn EmbeddingProvider>,
    budget: EmbeddingBudgetSlot,
    usd_per_token: Decimal,
}

impl BudgetedEmbeddingProvider {
    /// Wrap `inner` in a budget priced for its model
    /// ([`embedding_usd_per_token`] with the operator's configured per-1k
    /// price, if any), charging whatever `budget` is later bound to.
    pub fn priced(
        inner: Arc<dyn EmbeddingProvider>,
        budget: EmbeddingBudgetSlot,
        configured_usd_per_1k_tokens: Option<f64>,
    ) -> Self {
        let configured = configured_usd_per_1k_tokens.and_then(Decimal::from_f64_retain);
        let usd_per_token = embedding_usd_per_token(inner.model_name(), configured);
        Self::new(inner, budget, usd_per_token)
    }

    pub fn new(
        inner: Arc<dyn EmbeddingProvider>,
        budget: EmbeddingBudgetSlot,
        usd_per_token: Decimal,
    ) -> Self {
        Self {
            inner,
            budget,
            usd_per_token,
        }
    }
}

#[async_trait]
impl EmbeddingProvider for BudgetedEmbeddingProvider {
    fn model_name(&self) -> &str {
        self.inner.model_name()
    }

    fn dimension(&self) -> u32 {
        self.inner.dimension()
    }

    fn limits(&self) -> EmbeddingLimits {
        self.inner.limits()
    }

    fn fingerprint(&self) -> String {
        self.inner.fingerprint()
    }

    fn estimate_input_tokens(&self, request: &EmbeddingRequest) -> u64 {
        self.inner.estimate_input_tokens(request)
    }

    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse, EmbeddingError> {
        let Some(budget) = self.budget.get() else {
            return self.inner.embed(request).await;
        };
        let estimated = self.inner.estimate_input_tokens(&request);
        let held = budget.reserve(&request.scope, estimated, self.usd_per_token)?;
        // On error (or if this future is dropped) `held` releases on drop.
        let response = self.inner.embed(request).await?;
        let tokens = billed_tokens(response.usage, estimated);
        held.settle(
            ResourceUsage::default()
                .set_usd(Decimal::from(tokens) * self.usd_per_token)
                .set_input_tokens(tokens),
        );
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use ironclaw_host_api::ids::{InvocationId, ProjectId, TenantId, UserId};
    use ironclaw_resources::{InMemoryResourceGovernor, ResourceAccount, ResourceLimits};
    use rust_decimal_macros::dec;

    use super::*;

    /// Reports `prompt_tokens = reported` (0 = reports nothing); fails when
    /// `fail`; sleeps `delay` first.
    struct Stub {
        reported: u64,
        fail: bool,
        delay: Duration,
        calls: Mutex<usize>,
    }

    impl Stub {
        fn new(reported: u64) -> Self {
            Self {
                reported,
                fail: false,
                delay: Duration::ZERO,
                calls: Mutex::new(0),
            }
        }

        fn calls(&self) -> usize {
            *self.calls.lock().unwrap()
        }
    }

    #[async_trait]
    impl EmbeddingProvider for Stub {
        fn model_name(&self) -> &str {
            "text-embedding-3-small"
        }
        fn dimension(&self) -> u32 {
            2
        }
        fn limits(&self) -> EmbeddingLimits {
            EmbeddingLimits {
                max_inputs: 7,
                max_input_bytes: 99,
            }
        }
        fn fingerprint(&self) -> String {
            "stub:fp".to_string()
        }
        fn estimate_input_tokens(&self, _request: &EmbeddingRequest) -> u64 {
            1000
        }
        async fn embed(
            &self,
            request: EmbeddingRequest,
        ) -> Result<EmbeddingResponse, EmbeddingError> {
            *self.calls.lock().unwrap() += 1;
            tokio::time::sleep(self.delay).await;
            if self.fail {
                return Err(EmbeddingError::Http { status: 500 });
            }
            Ok(EmbeddingResponse {
                embeddings: vec![vec![1.0, 0.0]; request.inputs.len()],
                usage: EmbeddingUsage {
                    prompt_tokens: self.reported,
                    total_tokens: self.reported,
                },
            })
        }
    }

    fn scope() -> ResourceScope {
        ResourceScope {
            tenant_id: TenantId::new("t-emb").unwrap(),
            user_id: UserId::new("u-emb").unwrap(),
            agent_id: None,
            project_id: Some(ProjectId::new("p-emb").unwrap()),
            mission_id: None,
            thread_id: None,
            invocation_id: InvocationId::new(),
        }
    }

    fn user() -> ResourceAccount {
        ResourceAccount::user(
            TenantId::new("t-emb").unwrap(),
            UserId::new("u-emb").unwrap(),
        )
    }

    fn project() -> ResourceAccount {
        ResourceAccount::project(
            TenantId::new("t-emb").unwrap(),
            UserId::new("u-emb").unwrap(),
            ProjectId::new("p-emb").unwrap(),
        )
    }

    /// $1 per 1k tokens keeps the arithmetic legible.
    const USD_PER_TOKEN: Decimal = dec!(0.001);

    fn budgeted(
        stub: Arc<Stub>,
        governor: &Arc<InMemoryResourceGovernor>,
    ) -> BudgetedEmbeddingProvider {
        let slot = EmbeddingBudgetSlot::default();
        slot.bind(EmbeddingBudget::standalone(
            Arc::clone(governor) as Arc<dyn ResourceGovernor>,
            None,
            dec!(1.5),
        ));
        BudgetedEmbeddingProvider::new(stub, slot, USD_PER_TOKEN)
    }

    fn request() -> EmbeddingRequest {
        EmbeddingRequest::new(scope(), vec!["my car".to_string()])
    }

    #[tokio::test]
    async fn a_call_is_reserved_then_settled_to_the_reported_usage_on_the_callers_accounts() {
        let governor = Arc::new(InMemoryResourceGovernor::new());
        let provider = budgeted(Arc::new(Stub::new(40)), &governor);

        provider.embed(request()).await.expect("embedded");

        for account in [user(), project()] {
            let spent = governor.usage_for(&account);
            assert_eq!(spent.input_tokens, 40, "{account:?}");
            assert_eq!(spent.output_tokens, 0);
            assert_eq!(
                spent.usd,
                dec!(0.040),
                "settled at the reported tokens, not the estimate"
            );
            assert_eq!(
                governor.reserved_for(&account).input_tokens,
                0,
                "nothing stays reserved"
            );
        }
    }

    #[tokio::test]
    async fn a_provider_that_reports_no_usage_is_billed_its_estimate() {
        let governor = Arc::new(InMemoryResourceGovernor::new());
        let provider = budgeted(Arc::new(Stub::new(0)), &governor);
        provider.embed(request()).await.expect("embedded");
        assert_eq!(governor.usage_for(&user()).input_tokens, 1000);
        assert_eq!(governor.usage_for(&user()).usd, dec!(1.000));
    }

    #[tokio::test]
    async fn a_failed_call_releases_its_reservation_and_charges_nothing() {
        let governor = Arc::new(InMemoryResourceGovernor::new());
        let stub = Arc::new(Stub {
            fail: true,
            ..Stub::new(40)
        });
        let provider = budgeted(Arc::clone(&stub), &governor);
        assert!(matches!(
            provider.embed(request()).await,
            Err(EmbeddingError::Http { status: 500 })
        ));
        assert_eq!(stub.calls(), 1);
        assert_eq!(governor.usage_for(&user()).input_tokens, 0);
        assert_eq!(governor.reserved_for(&user()).input_tokens, 0);
    }

    #[tokio::test]
    async fn a_cancelled_call_releases_its_reservation() {
        let governor = Arc::new(InMemoryResourceGovernor::new());
        let stub = Arc::new(Stub {
            delay: Duration::from_secs(30),
            ..Stub::new(40)
        });
        let provider = budgeted(Arc::clone(&stub), &governor);
        let timed_out = tokio::time::timeout(Duration::from_millis(20), provider.embed(request()))
            .await
            .is_err();
        assert!(timed_out);
        assert_eq!(stub.calls(), 1, "the call started");
        assert_eq!(
            governor.reserved_for(&user()).input_tokens,
            0,
            "dropped, released"
        );
        assert_eq!(governor.usage_for(&user()).input_tokens, 0);
    }

    #[tokio::test]
    async fn an_exhausted_budget_refuses_the_call_before_the_provider() {
        let governor = Arc::new(InMemoryResourceGovernor::new());
        // $1 left, the estimate is 1000 tokens × $0.001 × 1.5 = $1.50.
        governor
            .set_limit(user(), ResourceLimits::default().set_max_usd(dec!(1)))
            .unwrap();
        let stub = Arc::new(Stub::new(40));
        let provider = budgeted(Arc::clone(&stub), &governor);
        assert!(matches!(
            provider.embed(request()).await,
            Err(EmbeddingError::BudgetExhausted)
        ));
        assert_eq!(stub.calls(), 0, "nothing reached the provider");
        assert_eq!(governor.usage_for(&user()).input_tokens, 0);
    }

    #[tokio::test]
    async fn the_seeding_policy_installs_default_limits_on_first_touch() {
        let governor = Arc::new(InMemoryResourceGovernor::new());
        let policy = BudgetSeedingPolicy::new(
            dec!(0.5),
            dec!(0),
            ironclaw_resources::BudgetPeriod::Rolling24h,
            ironclaw_resources::BudgetThresholds::default(),
        );
        let slot = EmbeddingBudgetSlot::default();
        slot.bind(EmbeddingBudget::standalone(
            Arc::clone(&governor) as Arc<dyn ResourceGovernor>,
            Some(policy),
            Decimal::ONE,
        ));
        let stub = Arc::new(Stub::new(40));
        let provider = BudgetedEmbeddingProvider::new(Arc::clone(&stub) as _, slot, USD_PER_TOKEN);
        // The $1.00 estimate exceeds the seeded $0.50 user cap.
        assert!(matches!(
            provider.embed(request()).await,
            Err(EmbeddingError::BudgetExhausted)
        ));
        let limits = governor.account_snapshot(&user()).unwrap().unwrap().limits;
        assert_eq!(limits.and_then(|limits| limits.max_usd), Some(dec!(0.5)));
        assert_eq!(stub.calls(), 0);
    }

    #[tokio::test]
    async fn an_unbound_budget_passes_calls_through_unaccounted() {
        let stub = Arc::new(Stub::new(40));
        let provider = BudgetedEmbeddingProvider::new(
            Arc::clone(&stub) as _,
            EmbeddingBudgetSlot::default(),
            USD_PER_TOKEN,
        );
        provider.embed(request()).await.expect("embedded");
        assert_eq!(stub.calls(), 1);
    }

    #[test]
    fn every_trait_method_delegates() {
        let provider = BudgetedEmbeddingProvider::new(
            Arc::new(Stub::new(0)),
            EmbeddingBudgetSlot::default(),
            USD_PER_TOKEN,
        );
        assert_eq!(provider.model_name(), "text-embedding-3-small");
        assert_eq!(provider.dimension(), 2);
        assert_eq!(provider.limits().max_inputs, 7);
        assert_eq!(provider.fingerprint(), "stub:fp");
        assert_eq!(provider.estimate_input_tokens(&request()), 1000);
    }

    #[test]
    fn price_is_configured_then_catalog_then_zero() {
        assert_eq!(
            embedding_usd_per_token("text-embedding-3-small", Some(dec!(0.5))),
            dec!(0.0005)
        );
        assert_eq!(
            embedding_usd_per_token("text-embedding-3-small", None),
            dec!(0.00000002)
        );
        assert_eq!(
            embedding_usd_per_token("text-embedding-ada-002", None),
            dec!(0.0000001)
        );
        assert_eq!(
            embedding_usd_per_token("nomic-embed-text", None),
            Decimal::ZERO
        );
    }
}
