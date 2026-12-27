//! `automations` domain handler: the person's schedules (the orchestrator's
//! `t3_schedule` rows, made by an agent or on the Automations page) and
//! routines (trigger records), as definitions.
//!
//! Nothing fires twice. What an item carries is what the automation *is*
//! (its name or title, prompt or script, when it fires); whether it runs here is this
//! computer's own switch and is never part of an item: a schedule's
//! `enabled`, a routine's state. An automation that arrives from the other
//! computer is stored switched off (a paused routine, a disabled
//! schedule), and taking a later edit of one already here keeps its
//! switch and its run state. So a switch turned on or off on one computer
//! never reaches the other, and the original keeps running exactly where
//! the person turned it on. Run history, webhook addresses and signing
//! secrets, and the screen reads the person allowed stay on each computer.
//!
//! Each automation is an item, keyed `schedule/<id>` or `trigger/<id>` with
//! the same id on both computers; the later change wins (`stamps`). A
//! removed automation is removed on the other computer too, after a copy of
//! its definition is kept in sync's conflict notes there. A routine in the
//! middle of a run is not rewritten; it is carried again on the next pass.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_host_api::ids::{AgentId, ProjectId, ThreadId};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::ScheduleId;
use ironclaw_orchestrator::schedule_sync::{ScheduleDefinition, SyncedSchedulePut};
use ironclaw_product_contracts::config_sync::{
    ConfigSyncDomain, ConfigSyncDomainDigest, ConfigSyncDomainPayload, DefinitionsDomainPayload,
};
use ironclaw_triggers::{
    TriggerExecutionSpec, TriggerId, TriggerRecord, TriggerRepository, TriggerSchedule,
    TriggerSourceKind, TriggerState,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::stamps::{self, Ledger};
use super::{ConfigSyncContext, ConfigSyncDomainHandler, ConfigSyncError, DomainApplyResult};

const DOMAIN: ConfigSyncDomain = ConfigSyncDomain::Automations;
const SCHEDULE: &str = "schedule/";
const TRIGGER: &str = "trigger/";

/// A routine's definition: the part both computers share.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RoutineDefinition {
    name: String,
    source: TriggerSourceKind,
    schedule: TriggerSchedule,
    prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    execution_spec: Option<TriggerExecutionSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_id: Option<AgentId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_id: Option<ProjectId>,
}

impl RoutineDefinition {
    fn of(record: &TriggerRecord) -> Self {
        Self {
            name: record.name.clone(),
            source: record.source,
            schedule: record.schedule.clone(),
            prompt: record.prompt.clone(),
            execution_spec: record.execution_spec.clone(),
            agent_id: record.agent_id.clone(),
            project_id: record.project_id.clone(),
        }
    }
}

/// One incoming item, read.
enum Automation {
    Schedule(ScheduleId, ScheduleDefinition),
    Routine(TriggerId, Box<RoutineDefinition>),
}

fn invalid(key: &str, reason: impl std::fmt::Display) -> ConfigSyncError {
    ConfigSyncError::validation("automations.items", format!("`{key}`: {reason}"))
}

fn store_error(reason: impl std::fmt::Display) -> ConfigSyncError {
    ConfigSyncError::Store {
        domain: DOMAIN,
        reason: reason.to_string(),
    }
}

fn to_value<T: Serialize>(value: &T) -> Result<Value, ConfigSyncError> {
    serde_json::to_value(value).map_err(|source| ConfigSyncError::Serialization {
        domain: DOMAIN,
        source,
    })
}

/// Read one item (key and value) without touching anything.
fn parse(key: &str, value: &Value) -> Result<Automation, ConfigSyncError> {
    if let Some(id) = key.strip_prefix(SCHEDULE) {
        let id = ScheduleId::new(id).map_err(|e| invalid(key, e))?;
        let definition = serde_json::from_value(value.clone()).map_err(|e| invalid(key, e))?;
        return Ok(Automation::Schedule(id, definition));
    }
    if let Some(id) = key.strip_prefix(TRIGGER) {
        let id = TriggerId::parse(id).map_err(|e| invalid(key, e))?;
        let definition = serde_json::from_value(value.clone()).map_err(|e| invalid(key, e))?;
        return Ok(Automation::Routine(id, Box::new(definition)));
    }
    Err(invalid(key, "not an automation"))
}

/// The display name of an item, for notes.
fn label(value: &Value) -> String {
    value
        .get("title")
        .or_else(|| value.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("an automation")
        .to_string()
}

pub struct AutomationsDomainHandler {
    // arch-exempt: optional_arc, the orchestrator engine exists only on libSQL hosts (schedules live there), plan #orchestrator-stage-3
    engine: Option<Arc<Engine>>,
    triggers: Arc<dyn TriggerRepository>,
}

impl AutomationsDomainHandler {
    pub fn new(engine: Option<Arc<Engine>>, triggers: Arc<dyn TriggerRepository>) -> Self {
        Self { engine, triggers }
    }

    /// This person's routines, by id.
    async fn routines(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<BTreeMap<TriggerId, TriggerRecord>, ConfigSyncError> {
        Ok(self
            .triggers
            .list_triggers(ctx.caller.tenant_id.clone())
            .await
            .map_err(store_error)?
            .into_iter()
            .filter(|record| record.creator_user_id == ctx.caller.user_id)
            .map(|record| (record.trigger_id, record))
            .collect())
    }

    /// Every automation as an item.
    async fn read(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<BTreeMap<String, Value>, ConfigSyncError> {
        let mut out = BTreeMap::new();
        if let Some(engine) = &self.engine {
            let schedules = engine
                .schedules_for_sync(&ctx.caller.tenant_id, &ctx.caller.user_id)
                .await
                .map_err(store_error)?;
            for record in schedules {
                out.insert(
                    format!("{SCHEDULE}{}", record.id.as_str()),
                    to_value(&ScheduleDefinition::of(&record))?,
                );
            }
        }
        for (id, record) in self.routines(ctx).await? {
            out.insert(
                format!("{TRIGGER}{id}"),
                to_value(&RoutineDefinition::of(&record))?,
            );
        }
        Ok(out)
    }

    fn hash(items: &BTreeMap<String, Value>) -> Result<String, ConfigSyncError> {
        Ok(super::items::domain_hash(&stamps::hashes(DOMAIN, items)?))
    }

    /// Write one taken item; `Ok(Some(note))` says what the person should
    /// know about it. `Err` leaves this item as it was.
    async fn write(
        &self,
        ctx: &ConfigSyncContext,
        key: &str,
        value: Option<&Value>,
    ) -> Result<Option<String>, ConfigSyncError> {
        let (tenant, user) = (&ctx.caller.tenant_id, &ctx.caller.user_id);
        let Some(value) = value else {
            if let Some(id) = key.strip_prefix(SCHEDULE) {
                let engine = self.engine.as_ref().ok_or_else(no_schedules)?;
                let id = ScheduleId::new(id).map_err(store_error)?;
                engine
                    .remove_synced_schedule(tenant, user, &id)
                    .await
                    .map_err(store_error)?;
            } else if let Some(id) = key.strip_prefix(TRIGGER) {
                let id = TriggerId::parse(id).map_err(store_error)?;
                if let Some(record) = self
                    .triggers
                    .get_trigger(tenant.clone(), id)
                    .await
                    .map_err(store_error)?
                    && record.has_active_fire()
                {
                    return Err(store_error("the routine is running; removed after the run"));
                }
                self.triggers
                    .remove_trigger(tenant.clone(), id)
                    .await
                    .map_err(store_error)?;
            }
            return Ok(None);
        };
        match parse(key, value)? {
            Automation::Schedule(id, definition) => {
                let engine = self.engine.as_ref().ok_or_else(no_schedules)?;
                let put = engine
                    .put_synced_schedule(tenant, user, &id, &definition)
                    .await
                    .map_err(store_error)?;
                if put != SyncedSchedulePut::CreatedPaused {
                    return Ok(None);
                }
                let thread_here = match ThreadId::new(definition.thread_id.clone()) {
                    Ok(thread) => engine
                        .store()
                        .thread(&thread)
                        .await
                        .map_err(store_error)?
                        .is_some(),
                    Err(_) => false,
                };
                let title = &definition.title;
                let here = &ctx.here;
                Ok(Some(if thread_here {
                    format!(
                        "automation “{title}” arrived paused on {here}: turn it on there only if {here} should run it"
                    )
                } else {
                    format!(
                        "automation “{title}” arrived paused on {here}; its thread is on the other computer, so it runs there"
                    )
                }))
            }
            Automation::Routine(id, definition) => {
                let now = chrono::Utc::now();
                let existing = self
                    .triggers
                    .get_trigger(tenant.clone(), id)
                    .await
                    .map_err(store_error)?;
                // A schedule changed on a routine here must still have a slot
                // ahead: without one the `unwrap_or(now)` below would fire it
                // at once. A new copy arrives paused and cannot be resumed
                // without a slot, so a used-up one is taken as it is.
                if existing
                    .as_ref()
                    .is_some_and(|record| record.schedule != definition.schedule)
                {
                    definition.schedule.validate_new().map_err(store_error)?;
                }
                let record = match existing {
                    Some(record) if record.creator_user_id != *user => {
                        return Err(store_error(
                            "a routine with this id belongs to someone else",
                        ));
                    }
                    Some(record) if record.has_active_fire() => {
                        return Err(store_error("the routine is running; carried after the run"));
                    }
                    Some(mut record) => {
                        let rescheduled = record.schedule != definition.schedule;
                        record.name = definition.name.clone();
                        record.source = definition.source;
                        record.prompt = definition.prompt.clone();
                        record.execution_spec = definition.execution_spec.clone();
                        record.agent_id = definition.agent_id.clone();
                        record.project_id = definition.project_id.clone();
                        if rescheduled {
                            record.next_run_at = definition
                                .schedule
                                .next_slot_after(now)
                                .map_err(store_error)?
                                .unwrap_or(now);
                        }
                        record.schedule = definition.schedule.clone();
                        (record, false)
                    }
                    None => (
                        TriggerRecord {
                            trigger_id: id,
                            tenant_id: tenant.clone(),
                            creator_user_id: user.clone(),
                            agent_id: definition.agent_id.clone(),
                            project_id: definition.project_id.clone(),
                            name: definition.name.clone(),
                            source: definition.source,
                            next_run_at: definition
                                .schedule
                                .next_slot_after(now)
                                .map_err(store_error)?
                                .unwrap_or(now),
                            schedule: definition.schedule.clone(),
                            prompt: definition.prompt.clone(),
                            execution_spec: definition.execution_spec.clone(),
                            delivery_target: None,
                            // Arrives switched off: this computer's own switch.
                            state: TriggerState::Paused,
                            last_run_at: None,
                            last_fired_slot: None,
                            last_status: None,
                            active_fire_slot: None,
                            active_run_ref: None,
                            created_at: now,
                            computer_use_reads: Vec::new(),
                        },
                        true,
                    ),
                };
                let (record, created) = record;
                self.triggers
                    .upsert_trigger(record)
                    .await
                    .map_err(store_error)?;
                let (name, here) = (&definition.name, &ctx.here);
                Ok(created.then(|| {
                    format!("routine “{name}” arrived paused on {here}: resume it there only if {here} should run it")
                }))
            }
        }
    }
}

fn no_schedules() -> ConfigSyncError {
    ConfigSyncError::Unavailable {
        reason: "schedules are not kept on this computer".to_string(),
    }
}

#[async_trait]
impl ConfigSyncDomainHandler for AutomationsDomainHandler {
    fn domain(&self) -> ConfigSyncDomain {
        DOMAIN
    }

    async fn manifest(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainDigest, ConfigSyncError> {
        let items = self.read(ctx).await?;
        Ok(ConfigSyncDomainDigest {
            hash: Self::hash(&items)?,
            updated_at: None,
            item_count: items.len() as u64,
        })
    }

    async fn export(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainPayload, ConfigSyncError> {
        let items = self.read(ctx).await?;
        let held = stamps::hashes(DOMAIN, &items)?;
        let mut ledger = Ledger::observed(ctx, DOMAIN, &held, &BTreeMap::new(), true).await?;
        ledger.save(ctx).await?;
        Ok(ConfigSyncDomainPayload::Automations(
            DefinitionsDomainPayload {
                hash: Self::hash(&items)?,
                items,
                stamps: ledger.stamps(),
            },
        ))
    }

    fn validate(&self, payload: &ConfigSyncDomainPayload) -> Result<(), ConfigSyncError> {
        let ConfigSyncDomainPayload::Automations(p) = payload else {
            return Err(ConfigSyncError::validation(
                "automations",
                "expected automations payload",
            ));
        };
        for (key, value) in &p.items {
            parse(key, value)?;
        }
        for key in p.stamps.keys() {
            if !(key.starts_with(SCHEDULE) || key.starts_with(TRIGGER)) {
                return Err(invalid(key, "not an automation"));
            }
        }
        Ok(())
    }

    async fn apply(
        &self,
        ctx: &ConfigSyncContext,
        payload: &ConfigSyncDomainPayload,
    ) -> Result<DomainApplyResult, ConfigSyncError> {
        let ConfigSyncDomainPayload::Automations(p) = payload else {
            return Err(ConfigSyncError::validation(
                "automations",
                "expected automations payload",
            ));
        };
        let local = self.read(ctx).await?;
        let held = stamps::hashes(DOMAIN, &local)?;
        let mut ledger = Ledger::observed(ctx, DOMAIN, &held, &BTreeMap::new(), true).await?;
        let prior = ledger.clone();
        // Schedules cannot be taken where there is no orchestrator: left
        // out of the merge, so they are not mistaken for removals here.
        let mut incoming = p.items.clone();
        let mut stamps_in = p.stamps.clone();
        let mut warnings = Vec::new();
        if self.engine.is_none() {
            let before = incoming.len();
            incoming.retain(|key, _| !key.starts_with(SCHEDULE));
            stamps_in.retain(|key, _| !key.starts_with(SCHEDULE));
            if incoming.len() < before {
                warnings.push(format!("schedules are not kept on {}", ctx.here));
            }
        }
        let merge = stamps::merge(&mut ledger, &local, &incoming, &stamps_in)?;
        // An edit here that lost, and an automation about to be removed,
        // are kept as copies first.
        let mut kept = merge.replaced;
        for (key, value) in &merge.changes {
            if value.is_none()
                && let Some(ours) = local.get(key)
            {
                kept.push((key.clone(), ours.clone()));
            }
        }
        stamps::keep_replaced(ctx, DOMAIN, &kept).await?;
        let mut applied = 0u64;
        let mut skipped = 0u64;
        for (key, value) in &merge.changes {
            match self.write(ctx, key, value.as_ref()).await {
                Ok(note) => {
                    applied += 1;
                    warnings.extend(note);
                }
                Err(error) => {
                    tracing::debug!(key, %error, "config sync: automation not taken");
                    let name = value
                        .as_ref()
                        .or_else(|| local.get(key))
                        .map_or_else(|| key.clone(), label);
                    warnings.push(format!(
                        "automation “{name}” not changed on {}: {error}",
                        ctx.here
                    ));
                    ledger.restore(&prior, key);
                    skipped += 1;
                }
            }
        }
        ledger.save(ctx).await?;
        if applied == 0 && skipped == 0 {
            let mut result = DomainApplyResult::unchanged(p.items.len() as u64);
            result.outcome.warnings = warnings;
            return Ok(result);
        }
        let mut result = DomainApplyResult::applied(applied, skipped);
        result.outcome.warnings = warnings;
        Ok(result)
    }
}
