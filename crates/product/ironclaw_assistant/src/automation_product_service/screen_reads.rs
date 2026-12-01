//! The person's "Allow reading the screen (computer use)" switch for a
//! trigger automation (`AUTOMATION_SCREEN_READS_COMMAND`).
//!
//! On declares every reading tool of the computer-use engine attached now
//! (the same check as a schedule's, `DeclaredReadCheck`); off clears the
//! declaration. Only the trigger's owner reaches it (the WebUI route's
//! authenticated caller, scoped like rename); the model has no tool for it
//! and its trigger tools never write reads. Triggers have no webhook kind,
//! so no trigger's prompt carries outside text.

use ironclaw_host_api::ids::CapabilityId;
use ironclaw_orchestrator::schedule_reads::DeclaredReadCheck;
use ironclaw_product_contracts::surface::{
    ProductSurfaceError, ProductSurfaceErrorCode, ProductSurfaceErrorKind,
};
use ironclaw_triggers::TriggerOwnerScope;

use crate::ProductAgentBoundCaller;

/// No engine catalog wired: turning reads on is refused.
pub(super) struct NoComputerUse;

impl DeclaredReadCheck for NoComputerUse {
    fn offer(&self) -> Option<ironclaw_orchestrator::schedule_reads::ReadOffer> {
        None
    }

    fn check(&self, _ids: &[String]) -> Result<(), String> {
        Err("no computer-use engine is attached".to_string())
    }
}

/// The reads switching on declares: the attached engine's reading tools.
pub(super) fn reads_to_declare(
    check: &dyn DeclaredReadCheck,
) -> Result<Vec<CapabilityId>, ProductSurfaceError> {
    let reads = check
        .offer()
        .map(|offer| offer.reads)
        .filter(|reads| !reads.is_empty())
        .ok_or_else(no_reading_engine)?;
    check.check(&reads).map_err(|reason| {
        tracing::debug!(%reason, "screen reads offer failed its own check");
        no_reading_engine()
    })?;
    reads
        .into_iter()
        .map(|id| CapabilityId::new(id).map_err(ProductSurfaceError::internal_from))
        .collect()
}

pub(super) fn owner_scope(caller: &ProductAgentBoundCaller) -> TriggerOwnerScope {
    TriggerOwnerScope {
        tenant_id: caller.tenant_id.clone(),
        creator_user_id: caller.user_id.clone(),
        agent_id: Some(caller.agent_id.clone()),
        project_id: caller.project_id.clone(),
    }
}

/// 409 `computer_use_reads`: no engine with reading tools is attached
/// (install one in Settings → Plugins → Computer Use first).
fn no_reading_engine() -> ProductSurfaceError {
    ProductSurfaceError {
        code: ProductSurfaceErrorCode::Conflict,
        kind: ProductSurfaceErrorKind::Conflict,
        status_code: 409,
        retryable: false,
        field: Some("computer_use_reads".to_string()),
        validation_code: None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ironclaw_host_api::ids::{AgentId, ProjectId, TenantId, UserId};
    use ironclaw_orchestrator::schedule_reads::{DeclaredReadCheck, ReadOffer};
    use ironclaw_triggers::{
        InMemoryTriggerRepository, MissingTriggerActiveRunLookup, TriggerId, TriggerRecord,
        TriggerRepository, TriggerSchedule, TriggerSourceKind, TriggerState,
    };

    use crate::{AutomationProductService, ProductAgentBoundCaller};

    use super::super::RebornAutomationProductService;

    const READ: &str = "computer_use.cua-driver.get_window_state";

    struct Attached(Vec<String>);

    impl DeclaredReadCheck for Attached {
        fn offer(&self) -> Option<ReadOffer> {
            Some(ReadOffer {
                engine: "cua-driver".to_string(),
                reads: self.0.clone(),
            })
        }

        fn check(&self, ids: &[String]) -> Result<(), String> {
            match ids.iter().find(|id| !self.0.contains(id)) {
                Some(id) => Err(format!("{id} is not a reading tool")),
                None => Ok(()),
            }
        }
    }

    fn caller(user: &str) -> ProductAgentBoundCaller {
        ProductAgentBoundCaller {
            tenant_id: TenantId::new("tenant-a").unwrap(),
            user_id: UserId::new(user).unwrap(),
            agent_id: AgentId::new("agent-a").unwrap(),
            project_id: Some(ProjectId::new("project-a").unwrap()),
        }
    }

    async fn stored(repo: &InMemoryTriggerRepository) -> TriggerId {
        let owner = caller("owner");
        let trigger_id = TriggerId::new();
        repo.upsert_trigger(TriggerRecord {
            trigger_id,
            tenant_id: owner.tenant_id,
            creator_user_id: owner.user_id,
            agent_id: Some(owner.agent_id),
            project_id: owner.project_id,
            name: "read the dashboard".to_string(),
            source: TriggerSourceKind::Schedule,
            schedule: TriggerSchedule::cron("0 8 * * *").unwrap(),
            prompt: "Read the dashboard.".to_string(),
            execution_spec: None,
            delivery_target: None,
            state: TriggerState::Scheduled,
            next_run_at: chrono::Utc::now(),
            last_run_at: None,
            last_fired_slot: None,
            last_status: None,
            active_fire_slot: None,
            active_run_ref: None,
            created_at: chrono::Utc::now(),
            computer_use_reads: Vec::new(),
        })
        .await
        .unwrap();
        trigger_id
    }

    fn service(
        repo: &Arc<InMemoryTriggerRepository>,
        check: Option<Attached>,
    ) -> RebornAutomationProductService {
        let service = RebornAutomationProductService::new(
            Arc::clone(repo) as Arc<dyn TriggerRepository>,
            Arc::new(MissingTriggerActiveRunLookup),
        );
        match check {
            Some(check) => service.with_screen_reads(Arc::new(check)),
            None => service,
        }
    }

    #[tokio::test]
    async fn the_owner_turns_reads_on_and_off_and_nobody_else_can() {
        let repo = Arc::new(InMemoryTriggerRepository::default());
        let id = stored(&repo).await;
        let service = service(&repo, Some(Attached(vec![READ.to_string()])));

        let stranger = service
            .set_automation_screen_reads(caller("stranger"), id.to_string(), true)
            .await
            .unwrap();
        assert!(!stranger.updated && stranger.automation.is_none());

        let on = service
            .set_automation_screen_reads(caller("owner"), id.to_string(), true)
            .await
            .unwrap();
        assert!(on.updated);
        assert_eq!(on.automation.unwrap().computer_use_reads, vec![READ]);
        let tenant = TenantId::new("tenant-a").unwrap();
        let record = repo.get_trigger(tenant.clone(), id).await.unwrap().unwrap();
        assert_eq!(record.computer_use_reads[0].as_str(), READ);
        assert_eq!(
            record.fire_execution_policy().unwrap().computer_use_reads,
            record.computer_use_reads
        );

        let off = service
            .set_automation_screen_reads(caller("owner"), id.to_string(), false)
            .await
            .unwrap();
        assert!(off.automation.unwrap().computer_use_reads.is_empty());
        let record = repo.get_trigger(tenant, id).await.unwrap().unwrap();
        assert!(record.computer_use_reads.is_empty());
    }

    #[tokio::test]
    async fn on_without_an_engine_with_reading_tools_is_refused_and_stores_nothing() {
        for check in [None, Some(Attached(Vec::new()))] {
            let repo = Arc::new(InMemoryTriggerRepository::default());
            let id = stored(&repo).await;
            let error = service(&repo, check)
                .set_automation_screen_reads(caller("owner"), id.to_string(), true)
                .await
                .unwrap_err();
            assert_eq!(error.status_code, 409);
            assert_eq!(error.field.as_deref(), Some("computer_use_reads"));
            let record = repo
                .get_trigger(TenantId::new("tenant-a").unwrap(), id)
                .await
                .unwrap()
                .unwrap();
            assert!(record.computer_use_reads.is_empty());
        }
    }
}
