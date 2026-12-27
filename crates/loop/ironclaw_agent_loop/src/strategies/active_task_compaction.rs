use crate::state::{IndexedMessageKind, LoopExecutionState, MessageIndexEntry};
use crate::strategies::compaction::tail_preserving_user_boundary;
use ironclaw_loop_contracts::{CompactionInitiator, LoopRunContext};

use super::compaction::{
    CompactionDecision, CompactionStrategy, DefaultCompactionStrategy,
    eligible_window_eviction_boundary,
};

/// Compaction policy for Reborn runs that must preserve the live active task.
///
/// The latest user message stays in the prompt tail so the next model turn can
/// answer the current request directly. Older user boundaries are still
/// compactable once enough prefix and tail context remains outside the summary.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ActiveTaskPreservingCompactionStrategy {
    pub base: DefaultCompactionStrategy,
    pub minimum_compacted_messages: usize,
    pub minimum_tail_messages: usize,
}

impl Default for ActiveTaskPreservingCompactionStrategy {
    fn default() -> Self {
        Self::from(DefaultCompactionStrategy::default())
    }
}

impl From<DefaultCompactionStrategy> for ActiveTaskPreservingCompactionStrategy {
    fn from(base: DefaultCompactionStrategy) -> Self {
        Self {
            base,
            minimum_compacted_messages: Self::DEFAULT_MINIMUM_COMPACTED_MESSAGES,
            minimum_tail_messages: Self::DEFAULT_MINIMUM_TAIL_MESSAGES,
        }
    }
}

impl ActiveTaskPreservingCompactionStrategy {
    pub(crate) const DEFAULT_MINIMUM_COMPACTED_MESSAGES: usize = 3;
    pub(crate) const DEFAULT_MINIMUM_TAIL_MESSAGES: usize = 3;
}

impl CompactionStrategy for ActiveTaskPreservingCompactionStrategy {
    fn should_compact(
        &self,
        state: &LoopExecutionState,
        ctx: &LoopRunContext,
    ) -> CompactionDecision {
        if !self.base.can_evaluate(state, ctx) {
            return CompactionDecision::Skip;
        }

        let prompt_fingerprint = state.compaction_prompt.fingerprint();
        if state.compaction_state.force_compact_initiator
            == Some(CompactionInitiator::WindowEviction)
        {
            let preserve_from_sequence = latest_additional_user_sequence(state);
            return eligible_window_eviction_boundary(
                state,
                prompt_fingerprint,
                preserve_from_sequence,
            )
            .map(|sequence| self.base.trigger_at(state, sequence, ctx))
            .unwrap_or(CompactionDecision::Skip);
        }
        active_task_preserving_user_boundary(
            state,
            prompt_fingerprint,
            self.base.preserve_tail_tokens_for(ctx),
            self.minimum_tail_messages,
            self.minimum_compacted_messages,
        )
        .map(|sequence| self.base.trigger_at(state, sequence, ctx))
        .unwrap_or(CompactionDecision::Skip)
    }
}

fn latest_additional_user_sequence(state: &LoopExecutionState) -> Option<u64> {
    let mut user_entries = state
        .compaction_prompt
        .message_index
        .iter()
        .rev()
        .filter(|entry| entry.kind == IndexedMessageKind::User);
    let latest_user = user_entries.next()?;
    // The accepted task is re-pinned by the context port after compaction. A
    // second user entry is a later follow-up or steering instruction and has
    // no equivalent pin, so the cut point must remain strictly before it.
    user_entries.next().map(|_| latest_user.sequence)
}

fn active_task_preserving_user_boundary(
    state: &LoopExecutionState,
    prompt_fingerprint: u64,
    preserve_tail_tokens: u64,
    minimum_tail_messages: usize,
    minimum_compacted_messages: usize,
) -> Option<u64> {
    let boundary = tail_preserving_user_boundary(
        state,
        prompt_fingerprint,
        preserve_tail_tokens,
        minimum_tail_messages,
        |_| true,
    )?;
    let compacted_prefix_messages = state
        .compaction_prompt
        .message_index
        .iter()
        .filter(|entry| {
            entry.sequence <= boundary
                && Some(entry.sequence) > state.compaction_state.last_compacted_through_seq
                && is_compaction_prefix_message(entry)
        })
        .count();
    (compacted_prefix_messages >= minimum_compacted_messages).then_some(boundary)
}

fn is_compaction_prefix_message(entry: &MessageIndexEntry) -> bool {
    !matches!(
        entry.kind,
        IndexedMessageKind::System | IndexedMessageKind::Summary
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{
        CompactionEffectivenessBaseline, CompactionPromptSnapshot, LoopExecutionState,
        MessageIndexEntry,
    };
    use ironclaw_loop_contracts::PromptContextTokenBudget;

    fn active_task_preserving_strategy(
        preserve_tail_tokens: u64,
    ) -> ActiveTaskPreservingCompactionStrategy {
        ActiveTaskPreservingCompactionStrategy::from(DefaultCompactionStrategy {
            prompt_context_budget: PromptContextTokenBudget::new(100, 10, 0),
            preserve_tail_tokens,
            deadline_ms: 7,
        })
    }

    fn active_task_message_index() -> Vec<MessageIndexEntry> {
        vec![
            message_index_entry(1, IndexedMessageKind::User),
            message_index_entry(2, IndexedMessageKind::Assistant),
            message_index_entry(3, IndexedMessageKind::User),
            message_index_entry(4, IndexedMessageKind::Assistant),
            message_index_entry(5, IndexedMessageKind::User),
            message_index_entry(6, IndexedMessageKind::Assistant),
            message_index_entry(7, IndexedMessageKind::User),
            message_index_entry(8, IndexedMessageKind::Assistant),
        ]
    }

    fn message_index_entry(sequence: u64, kind: IndexedMessageKind) -> MessageIndexEntry {
        MessageIndexEntry {
            sequence,
            kind,
            estimated_tokens: 10,
        }
    }

    #[test]
    fn forced_compaction_does_not_drop_latest_user_message() {
        let context = crate::test_support::test_run_context("active-task-preserving-forced");
        let mut state = LoopExecutionState::initial_for_run(&context);
        state.compaction_state.force_compact_on_next_iteration = true;
        state.compaction_prompt =
            CompactionPromptSnapshot::from_message_index(active_task_message_index());
        let strategy = active_task_preserving_strategy(1);

        assert_eq!(
            strategy.should_compact(&state, &context),
            CompactionDecision::Trigger {
                drop_through_seq: 5,
                preserve_tail_tokens: 1,
                deadline_ms: 7,
                effectiveness_baseline:
                    CompactionEffectivenessBaseline::PreCompactionPromptTokens { tokens: 80 },
            }
        );
    }

    #[test]
    fn forced_compaction_skips_when_only_latest_user_is_safe_candidate() {
        let context = crate::test_support::test_run_context("active-task-preserving-only-latest");
        let mut state = LoopExecutionState::initial_for_run(&context);
        state.compaction_state.force_compact_on_next_iteration = true;
        state.compaction_prompt = CompactionPromptSnapshot::from_message_index(vec![
            message_index_entry(1, IndexedMessageKind::Assistant),
            message_index_entry(2, IndexedMessageKind::User),
        ]);
        let strategy = active_task_preserving_strategy(1);

        assert_eq!(
            strategy.should_compact(&state, &context),
            CompactionDecision::Skip
        );
    }

    #[test]
    fn forced_compaction_still_respects_tail_budget() {
        let context = crate::test_support::test_run_context("active-task-preserving-tail-budget");
        let mut state = LoopExecutionState::initial_for_run(&context);
        state.compaction_state.force_compact_on_next_iteration = true;
        state.compaction_prompt =
            CompactionPromptSnapshot::from_message_index(active_task_message_index());
        let strategy = active_task_preserving_strategy(60);

        assert_eq!(
            strategy.should_compact(&state, &context),
            CompactionDecision::Skip
        );
    }

    #[test]
    fn threshold_driven_compaction_triggers_without_force() {
        let context = crate::test_support::test_run_context("active-task-preserving-threshold");
        let mut state = LoopExecutionState::initial_for_run(&context);
        state.compaction_prompt =
            CompactionPromptSnapshot::from_message_index(active_task_message_index());
        state.compaction_prompt.observed_prompt_tokens = 90;
        let strategy = active_task_preserving_strategy(1);

        assert_eq!(
            strategy.should_compact(&state, &context),
            CompactionDecision::Trigger {
                drop_through_seq: 5,
                preserve_tail_tokens: 1,
                deadline_ms: 7,
                effectiveness_baseline: CompactionEffectivenessBaseline::TriggerThresholdTokens {
                    tokens: 90
                },
            }
        );
    }

    #[test]
    fn threshold_uses_selected_model_context_window() {
        let mut context = crate::test_support::test_run_context("selected-model-window");
        context.model_context_window_tokens = Some(70);
        let mut state = LoopExecutionState::initial_for_run(&context);
        state.compaction_prompt =
            CompactionPromptSnapshot::from_message_index(active_task_message_index());
        state.compaction_prompt.observed_prompt_tokens = 60;
        let strategy = active_task_preserving_strategy(1);

        assert_eq!(
            strategy.should_compact(&state, &context),
            CompactionDecision::Trigger {
                drop_through_seq: 5,
                preserve_tail_tokens: 1,
                deadline_ms: 7,
                effectiveness_baseline: CompactionEffectivenessBaseline::TriggerThresholdTokens {
                    tokens: 60
                },
            }
        );
    }

    #[test]
    fn window_eviction_cases() {
        for (case, input, input_2, tokens_2) in [
            (
                "bypasses active task tail thresholds at safe tool result",
                "active-task-window-eviction",
                vec![
                    message_index_entry(1, IndexedMessageKind::User),
                    message_index_entry(129, IndexedMessageKind::ToolResult),
                ],
                20,
            ),
            (
                "keeps latest steering user outside compacted prefix",
                "active-task-window-steering",
                vec![
                    message_index_entry(1, IndexedMessageKind::User),
                    message_index_entry(129, IndexedMessageKind::ToolResult),
                    message_index_entry(130, IndexedMessageKind::User),
                    message_index_entry(131, IndexedMessageKind::Assistant),
                ],
                40,
            ),
        ] {
            let context = crate::test_support::test_run_context(input);
            let mut state = LoopExecutionState::initial_for_run(&context);
            state.compaction_state.force_compact_on_next_iteration = true;
            state.compaction_state.force_compact_initiator =
                Some(CompactionInitiator::WindowEviction);
            state.compaction_state.window_eviction =
                Some(ironclaw_loop_contracts::LoopContextWindowTruncation {
                    omitted_through_sequence: 2,
                    omitted_through_kind:
                        ironclaw_loop_contracts::LoopContextCompactionKind::ToolResult,
                });
            state.compaction_prompt = CompactionPromptSnapshot::from_message_index(input_2);
            let strategy =
                ActiveTaskPreservingCompactionStrategy::from(DefaultCompactionStrategy {
                    prompt_context_budget: PromptContextTokenBudget::new(128_000, 20_000, 0),
                    preserve_tail_tokens: 8_000,
                    deadline_ms: 7,
                });

            assert_eq!(
                strategy.should_compact(&state, &context),
                CompactionDecision::Trigger {
                    drop_through_seq: 129,
                    preserve_tail_tokens: 8_000,
                    deadline_ms: 7,
                    effectiveness_baseline:
                        CompactionEffectivenessBaseline::PreCompactionPromptTokens {
                            tokens: tokens_2
                        }
                },
                "{case}"
            );
        }
    }

    #[test]
    fn compaction_skips_when_index_shorter_than_minimum_compacted_messages() {
        let context = crate::test_support::test_run_context("active-task-preserving-short-prefix");
        let mut state = LoopExecutionState::initial_for_run(&context);
        state.compaction_state.force_compact_on_next_iteration = true;
        state.compaction_prompt = CompactionPromptSnapshot::from_message_index(vec![
            message_index_entry(1, IndexedMessageKind::User),
            message_index_entry(2, IndexedMessageKind::User),
        ]);
        let mut strategy = active_task_preserving_strategy(0);
        strategy.minimum_tail_messages = 0;
        strategy.minimum_compacted_messages = 3;

        assert_eq!(
            strategy.should_compact(&state, &context),
            CompactionDecision::Skip
        );
    }

    #[test]
    fn active_task_strategy_skips_when_compaction_circuit_is_open() {
        let context = crate::test_support::test_run_context("active-task-preserving-circuit-open");
        let mut state = LoopExecutionState::initial_for_run(&context);
        state.compaction_state.compaction_circuit_open = true;
        state.compaction_prompt =
            CompactionPromptSnapshot::from_message_index(active_task_message_index());
        state.compaction_prompt.observed_prompt_tokens = 90;
        let strategy = active_task_preserving_strategy(1);

        assert_eq!(
            strategy.should_compact(&state, &context),
            CompactionDecision::Skip
        );
    }

    #[test]
    fn active_task_strategy_forced_compaction_bypasses_open_circuit() {
        // BUG B1 regression: forced/recovery compactions must run even after
        // the ineffective-compaction breaker opened — the breaker only gates
        // automatic threshold-triggered compaction.
        let context =
            crate::test_support::test_run_context("active-task-preserving-circuit-open-forced");
        let mut state = LoopExecutionState::initial_for_run(&context);
        state.compaction_state.compaction_circuit_open = true;
        state.compaction_state.force_compact_on_next_iteration = true;
        state.compaction_prompt =
            CompactionPromptSnapshot::from_message_index(active_task_message_index());
        let strategy = active_task_preserving_strategy(1);

        assert_eq!(
            strategy.should_compact(&state, &context),
            CompactionDecision::Trigger {
                drop_through_seq: 5,
                preserve_tail_tokens: 1,
                deadline_ms: 7,
                effectiveness_baseline:
                    CompactionEffectivenessBaseline::PreCompactionPromptTokens { tokens: 80 },
            }
        );
    }

    #[test]
    fn compaction_skips_when_minimum_tail_messages_not_met() {
        let context = crate::test_support::test_run_context("active-task-preserving-tail-messages");
        let mut state = LoopExecutionState::initial_for_run(&context);
        state.compaction_state.force_compact_on_next_iteration = true;
        state.compaction_prompt =
            CompactionPromptSnapshot::from_message_index(active_task_message_index());
        let mut strategy = active_task_preserving_strategy(0);
        strategy.minimum_compacted_messages = 0;
        strategy.minimum_tail_messages = active_task_message_index().len() + 1;

        assert_eq!(
            strategy.should_compact(&state, &context),
            CompactionDecision::Skip
        );
    }
}
