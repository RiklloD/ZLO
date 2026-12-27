use std::sync::Arc;

use crate::SkillBundleSource;
use ironclaw_loop_contracts::LoopRunContext;
use ironclaw_turns::{AcceptedMessageRef, TurnRunId, TurnScope};

use super::{
    SelectableSkillContextSource, SkillActivationPlan, SkillActivationRequest,
    SkillActivationSelectionError, SkillBundleAsset, SkillBundleAssetReadError,
    SkillBundleAssetReader,
};

/// Prepares an activated skill for a Reborn loop run.
///
/// This adapter captures the activation plan of a run and grants
/// bundle-relative asset reads for selected skills only. It intentionally does
/// not execute scripts; future script support should go through
/// `ironclaw_processes`.
#[derive(Debug)]
pub struct SkillExecutionAdapter<S>
where
    S: SkillBundleSource + ?Sized,
{
    selector: Arc<SelectableSkillContextSource<S>>,
}

impl<S> SkillExecutionAdapter<S>
where
    S: SkillBundleSource + ?Sized,
{
    pub fn new(selector: Arc<SelectableSkillContextSource<S>>) -> Self {
        Self { selector }
    }

    pub fn record_user_message_for_execution(
        &self,
        scope: TurnScope,
        accepted_message_ref: AcceptedMessageRef,
        message: impl Into<String>,
    ) -> Result<(), SkillActivationSelectionError> {
        self.selector
            .record_user_message_for_execution(scope, accepted_message_ref, message)
    }

    pub fn take_execution_plan_for_run(
        &self,
        scope: &TurnScope,
        run_id: TurnRunId,
    ) -> Result<Option<SkillExecutionPlan>, SkillActivationSelectionError> {
        Ok(self
            .selector
            .take_activation_plan_for_run(scope, run_id)?
            .map(|captured| SkillExecutionPlan {
                activation_plan: captured.plan,
                run_context: captured.run_context,
            }))
    }

    pub async fn read_file_for_activation(
        &self,
        run_context: &LoopRunContext,
        plan: &SkillActivationPlan,
        activation: &SkillActivationRequest,
        path: impl AsRef<str>,
    ) -> Result<SkillBundleAsset, SkillBundleAssetReadError> {
        let asset_reader = SkillBundleAssetReader::new(
            self.selector.bundle_source(),
            plan.activated_bundles().iter().cloned(),
        );
        asset_reader
            .read_file_for_activation(run_context, activation, path)
            .await
    }
}

/// Skill execution inputs captured for a Reborn loop run.
#[derive(Debug, Clone)]
pub struct SkillExecutionPlan {
    activation_plan: SkillActivationPlan,
    run_context: LoopRunContext,
}

impl SkillExecutionPlan {
    pub fn activation_plan(&self) -> &SkillActivationPlan {
        &self.activation_plan
    }

    pub fn run_context(&self) -> &LoopRunContext {
        &self.run_context
    }
}
