//! `DefaultPlanner` — the reference composition of the built-in strategies.
//!
//! Construction is crate-private. Public callers get a sealed
//! `AgentLoopPlanner` through `families::*` and `LoopFamilyRegistry`; they
//! cannot instantiate or mutate planner strategy slots.

use std::sync::Arc;

use crate::families::DEFAULT_FAMILY_DIGEST;
use crate::family::{ComponentIdentity, LoopFamilyId};
use crate::planner::{AgentLoopPlanner, AgentLoopPlannerInternal};
use crate::strategies::{
    ActiveTaskPreservingCompactionStrategy, BudgetStrategy, CapabilityStrategy, CompactionStrategy,
    ContextStrategy, DefaultBudgetStrategy, DefaultCapabilityStrategy, DefaultContextStrategy,
    DefaultGateHandlingStrategy, DefaultInputDrainStrategy, DefaultModelStrategy,
    DefaultRecoveryStrategy, DefaultReplyAdmissionStrategy, DefaultStopConditionStrategy,
    GateHandlingStrategy, InputDrainStrategy, ModelStrategy, RecoveryStrategy,
    ReplyAdmissionStrategy, StopConditionStrategy,
};

/// The reference planner: a concrete, Builtin-only strategy composition.
#[derive(Clone)]
pub(crate) struct DefaultPlanner {
    id: LoopFamilyId,
    version: ComponentIdentity,
    context: Arc<dyn ContextStrategy>,
    compaction: Arc<dyn CompactionStrategy>,
    capability: Arc<dyn CapabilityStrategy>,
    model: Arc<dyn ModelStrategy>,
    gate: Arc<dyn GateHandlingStrategy>,
    recovery: Arc<dyn RecoveryStrategy>,
    reply_admission: Arc<dyn ReplyAdmissionStrategy>,
    stop: Arc<dyn StopConditionStrategy>,
    drain: Arc<dyn InputDrainStrategy>,
    budget: Arc<dyn BudgetStrategy>,
}

impl DefaultPlanner {
    /// Crate-private constructor for the all-default strategy composition.
    pub(crate) fn compose_default() -> Self {
        Self::compose(
            LoopFamilyId::DEFAULT,
            ComponentIdentity::from_static("default", DEFAULT_FAMILY_DIGEST),
            DefaultStrategySlots::default(),
        )
    }

    /// Crate-private constructor used by future family factories that need to
    /// provide an already-selected strategy set.
    pub(crate) fn compose(
        id: LoopFamilyId,
        version: ComponentIdentity,
        slots: DefaultStrategySlots,
    ) -> Self {
        Self {
            id,
            version,
            context: slots.context,
            compaction: slots.compaction,
            capability: slots.capability,
            model: slots.model,
            gate: slots.gate,
            recovery: slots.recovery,
            reply_admission: slots.reply_admission,
            stop: slots.stop,
            drain: slots.drain,
            budget: slots.budget,
        }
    }

    pub(crate) fn with_id(mut self, id: LoopFamilyId) -> Self {
        self.id = id;
        self
    }

    pub(crate) fn with_version(mut self, version: ComponentIdentity) -> Self {
        self.version = version;
        self
    }

    pub(crate) fn with_model(mut self, strategy: Arc<dyn ModelStrategy>) -> Self {
        self.model = strategy;
        self
    }

    pub(crate) fn with_gate(mut self, strategy: Arc<dyn GateHandlingStrategy>) -> Self {
        self.gate = strategy;
        self
    }

    pub(crate) fn with_recovery(mut self, strategy: Arc<dyn RecoveryStrategy>) -> Self {
        self.recovery = strategy;
        self
    }

    pub(crate) fn with_reply_admission(
        mut self,
        strategy: Arc<dyn ReplyAdmissionStrategy>,
    ) -> Self {
        self.reply_admission = strategy;
        self
    }

    pub(crate) fn with_stop(mut self, strategy: Arc<dyn StopConditionStrategy>) -> Self {
        self.stop = strategy;
        self
    }

    pub(crate) fn with_budget(mut self, strategy: Arc<dyn BudgetStrategy>) -> Self {
        self.budget = strategy;
        self
    }
}

impl AgentLoopPlanner for DefaultPlanner {
    fn id(&self) -> &LoopFamilyId {
        &self.id
    }

    fn version(&self) -> &ComponentIdentity {
        &self.version
    }
}

impl AgentLoopPlannerInternal for DefaultPlanner {
    fn context(&self) -> &dyn ContextStrategy {
        &*self.context
    }

    fn compaction(&self) -> &dyn CompactionStrategy {
        &*self.compaction
    }

    fn capability(&self) -> &dyn CapabilityStrategy {
        &*self.capability
    }

    fn model(&self) -> &dyn ModelStrategy {
        &*self.model
    }

    fn gate(&self) -> &dyn GateHandlingStrategy {
        &*self.gate
    }

    fn recovery(&self) -> &dyn RecoveryStrategy {
        &*self.recovery
    }

    fn reply_admission(&self) -> &dyn ReplyAdmissionStrategy {
        &*self.reply_admission
    }

    fn stop(&self) -> &dyn StopConditionStrategy {
        &*self.stop
    }

    fn drain(&self) -> &dyn InputDrainStrategy {
        &*self.drain
    }

    fn budget(&self) -> &dyn BudgetStrategy {
        &*self.budget
    }
}

/// Strategy slots accepted by `DefaultPlanner::compose`.
///
/// The type is crate-private so future family factories can compose slot sets
/// without making strategy traits constructible outside this crate.
pub(crate) struct DefaultStrategySlots {
    context: Arc<dyn ContextStrategy>,
    compaction: Arc<dyn CompactionStrategy>,
    capability: Arc<dyn CapabilityStrategy>,
    model: Arc<dyn ModelStrategy>,
    gate: Arc<dyn GateHandlingStrategy>,
    recovery: Arc<dyn RecoveryStrategy>,
    reply_admission: Arc<dyn ReplyAdmissionStrategy>,
    stop: Arc<dyn StopConditionStrategy>,
    drain: Arc<dyn InputDrainStrategy>,
    budget: Arc<dyn BudgetStrategy>,
}

impl Default for DefaultStrategySlots {
    fn default() -> Self {
        Self {
            context: Arc::new(DefaultContextStrategy::default()),
            compaction: Arc::new(ActiveTaskPreservingCompactionStrategy::default()),
            capability: Arc::new(DefaultCapabilityStrategy),
            model: Arc::new(DefaultModelStrategy),
            gate: Arc::new(DefaultGateHandlingStrategy),
            recovery: Arc::new(DefaultRecoveryStrategy::default()),
            reply_admission: Arc::new(DefaultReplyAdmissionStrategy),
            stop: Arc::new(DefaultStopConditionStrategy::default()),
            drain: Arc::new(DefaultInputDrainStrategy),
            budget: Arc::new(DefaultBudgetStrategy::default()),
        }
    }
}

#[cfg(test)]
mod test_seams {
    use super::*;

    impl DefaultPlanner {
        pub(crate) fn with_context(mut self, strategy: Arc<dyn ContextStrategy>) -> Self {
            self.context = strategy;
            self
        }

        pub(crate) fn with_compaction(mut self, strategy: Arc<dyn CompactionStrategy>) -> Self {
            self.compaction = strategy;
            self
        }

        pub(crate) fn with_capability(mut self, strategy: Arc<dyn CapabilityStrategy>) -> Self {
            self.capability = strategy;
            self
        }

        pub(crate) fn with_drain(mut self, strategy: Arc<dyn InputDrainStrategy>) -> Self {
            self.drain = strategy;
            self
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::test_run_context;
    use async_trait::async_trait;
    use ironclaw_loop_contracts::{LoopPromptBundleRequest, PromptContextTokenBudget, PromptMode};

    use crate::family::{ComponentDigest, LoopFamilyId};
    use crate::state::{
        CompactionPromptSnapshot, IndexedMessageKind, LoopExecutionState, MessageIndexEntry,
    };
    use crate::strategies::{
        ActiveTaskPreservingCompactionStrategy, CapabilityFilter, CompactionDecision, ContextPlan,
        ContextStrategy, DefaultCompactionStrategy,
    };

    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}
    fn assert_clone<T: Clone>() {}

    fn message_index_entry(sequence: u64, kind: IndexedMessageKind) -> MessageIndexEntry {
        MessageIndexEntry {
            sequence,
            kind,
            estimated_tokens: 10,
        }
    }

    #[test]
    fn default_planner_is_send_sync_and_clone() {
        assert_send_sync::<DefaultPlanner>();
        assert_clone::<DefaultPlanner>();
    }

    #[test]
    fn compose_default_uses_default_family_identity() {
        let planner = DefaultPlanner::compose_default();

        assert_eq!(planner.id(), &LoopFamilyId::DEFAULT);
        assert_eq!(planner.version().id, "default");
        assert_eq!(planner.version().digest, DEFAULT_FAMILY_DIGEST);
    }

    #[tokio::test]
    async fn builder_chain_overrides_identity_and_context() {
        #[derive(Default)]
        struct CustomContext;

        #[async_trait]
        impl ContextStrategy for CustomContext {
            async fn plan_context_request(&self, _state: &LoopExecutionState) -> ContextPlan {
                ContextPlan {
                    request: LoopPromptBundleRequest {
                        mode: PromptMode::TextOnly,
                        context_cursor: None,
                        surface_version: None,
                        checkpoint_state_ref: None,
                        max_messages: Some(7),
                        inline_messages: Vec::new(),
                        capability_view: None,
                    },
                    emitted_admission_control: false,
                    emitted_repeated_call_warning: false,
                }
            }
        }

        let id = LoopFamilyId::new("custom").expect("valid custom family id");
        let version = ComponentIdentity::from_static("custom", ComponentDigest([1; 32]));
        let planner = DefaultPlanner::compose_default()
            .with_id(id.clone())
            .with_version(version.clone())
            .with_context(Arc::new(CustomContext));

        assert_eq!(planner.id(), &id);
        assert_eq!(planner.version(), &version);

        let state = LoopExecutionState::initial_for_run(&test_run_context("default-planner"));
        let request = planner.context().plan_context_request(&state).await;
        assert_eq!(request.request.max_messages, Some(7));
    }

    #[tokio::test]
    async fn crate_private_internal_accessors_are_wired() {
        let planner = DefaultPlanner::compose_default();
        let state = LoopExecutionState::initial_for_run(&test_run_context("default-planner"));

        assert_eq!(
            planner.budget().iteration_limit(&state),
            crate::strategies::DEFAULT_ITERATION_BACKSTOP
        );
        let filter = planner.capability().filter(&state).await;
        assert_eq!(filter, CapabilityFilter::All);
    }

    #[test]
    fn builder_chain_overrides_compaction_strategy() {
        let planner = DefaultPlanner::compose_default().with_compaction(Arc::new(
            ActiveTaskPreservingCompactionStrategy::from(DefaultCompactionStrategy {
                prompt_context_budget: PromptContextTokenBudget::new(100, 10, 0),
                preserve_tail_tokens: 1,
                deadline_ms: 7,
            }),
        ));
        let context = test_run_context("default-planner");
        let mut state = LoopExecutionState::initial_for_run(&context);
        state.compaction_state.force_compact_on_next_iteration = true;
        state.compaction_prompt = CompactionPromptSnapshot::from_message_index(vec![
            message_index_entry(1, IndexedMessageKind::User),
            message_index_entry(2, IndexedMessageKind::Assistant),
            message_index_entry(3, IndexedMessageKind::User),
            message_index_entry(4, IndexedMessageKind::Assistant),
            message_index_entry(5, IndexedMessageKind::User),
            message_index_entry(6, IndexedMessageKind::Assistant),
            message_index_entry(7, IndexedMessageKind::User),
            message_index_entry(8, IndexedMessageKind::Assistant),
        ]);

        assert_eq!(
            planner.compaction().should_compact(&state, &context),
            CompactionDecision::Trigger {
                drop_through_seq: 5,
                preserve_tail_tokens: 1,
                deadline_ms: 7,
                effectiveness_baseline:
                    crate::state::CompactionEffectivenessBaseline::PreCompactionPromptTokens {
                        tokens: 80,
                    },
            }
        );
    }
}
