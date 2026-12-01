//! The Skills vertical. Selector policy, the standalone context recipe and the
//! execution-plan vocabulary live in `ironclaw_loop_host`; the CLI mirror in
//! `ironclaw_assistant::orchestration`. Boot stage 2 resolves the skill context
//! source (and validates `IRONCLAW_REBORN_SKILL_*` env switches when backed by
//! the filesystem); this module is the slice's seat in the registry and reports
//! its readiness note without re-reading process env.

use super::{ModuleContributions, RuntimeModule, RuntimeModuleContext};
use crate::runtime::RebornRuntimeError;

/// Readiness component the slice reports under.
pub(crate) const SKILLS_MODULE_ID: &str = "skills";

pub(crate) struct SkillsModule;

impl RuntimeModule for SkillsModule {
    fn id(&self) -> &'static str {
        SKILLS_MODULE_ID
    }

    fn contribute(
        &self,
        _ctx: &RuntimeModuleContext<'_>,
    ) -> Result<ModuleContributions, RebornRuntimeError> {
        Ok(ModuleContributions {
            readiness_notes: vec![(SKILLS_MODULE_ID, true)],
            ..ModuleContributions::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{TestModuleHarness, assert_module_conformance};
    use super::*;

    #[tokio::test]
    async fn skills_module_meets_the_module_contract() {
        assert_module_conformance(|| Box::new(SkillsModule)).await;
    }

    /// The slice owns no background work or routes, reports itself ready, and
    /// leaves the product surface undecorated.
    #[tokio::test]
    async fn skills_module_contributes_only_its_readiness_note() {
        let harness = TestModuleHarness::new();
        let contributions = harness.contributions(&SkillsModule);
        assert!(contributions.workers.is_empty());
        assert!(contributions.public_routes.is_empty());
        assert!(contributions.protected_routes.is_empty());
        assert_eq!(
            contributions.readiness_notes,
            vec![(SKILLS_MODULE_ID, true)]
        );
        assert_eq!(
            harness.decorated_trail(&SkillsModule).await,
            vec![super::super::test_support::STUB_SURFACE_LABEL]
        );
    }
}
