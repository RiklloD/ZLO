//! Routines (automations) as Nova handles them on one computer: the same
//! schedule operations the Automations page uses. A routine Nova makes has a
//! project of its own, named after it, that every run goes on with.

use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::efforts::NOVA_EFFORTS;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::Millis;
use ironclaw_product_contracts::orchestration::{
    ORCHESTRATOR_SCHEDULE_MUTATE_COMMAND_ID, ORCHESTRATOR_SCHEDULE_PREVIEW_VIEW,
    ORCHESTRATOR_SCHEDULES_VIEW, OrchestratorScheduleAction, OrchestratorScheduleMutationRequest,
};
use ironclaw_product_contracts::profiles::{
    DEFAULT_PROFILE_ID, NOVA_PROFILE_ID, PROFILE_THREAD_CREATE_COMMAND_ID,
    ProfileThreadCreateRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::desk::Call;
use super::words::names_thread;

type Result<T> = std::result::Result<T, OrchestratorError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RoutineAction {
    Create,
    /// Its name, brief or time, whichever is given.
    Change,
    Pause,
    Resume,
    RunNow,
    Remove,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct RoutineChange {
    pub action: RoutineAction,
    /// Every action but `create`: its id, or the start of it.
    #[serde(default)]
    pub routine: Option<String>,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    /// With `create`: the effort of its runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// In the schedule grammar of `t3_schedule`.
    #[serde(default)]
    pub schedule: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct RoutineRow {
    pub id: String,
    #[serde(default)]
    pub profile_id: String,
    pub title: String,
    /// Each run is a script, without an agent.
    #[serde(default)]
    pub script: bool,
    /// What that script may reach (`sh`, `http:<host>`, ...).
    #[serde(default)]
    pub uses: Vec<String>,
    /// `weekdays at 07:30 (Europe/Paris)`.
    pub when: String,
    pub enabled: bool,
    #[serde(default)]
    pub next_run_at: Option<Millis>,
    #[serde(default)]
    pub last_run_at: Option<Millis>,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct RoutineList {
    pub routines: Vec<RoutineRow>,
}

/// A row of the schedules view (or a change's read-back) as Nova's.
fn row(view: &Value) -> RoutineRow {
    let text = |key: &str| view[key].as_str().map(str::to_string);
    RoutineRow {
        id: text("id").unwrap_or_default(),
        profile_id: text("profileId").unwrap_or_else(|| DEFAULT_PROFILE_ID.to_string()),
        title: text("title").unwrap_or_default(),
        script: view["kind"] == "script",
        uses: view["uses"]
            .as_array()
            .map(|uses| {
                uses.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        when: text("describe").unwrap_or_default(),
        enabled: view["enabled"].as_bool().unwrap_or(false),
        next_run_at: view["nextRunAt"].as_i64(),
        last_run_at: view["lastRunAt"].as_i64(),
        last_error: text("lastError"),
    }
}

impl Call<'_> {
    async fn routine_rows(&self) -> Result<Vec<RoutineRow>> {
        let list: Value = self
            .query(ORCHESTRATOR_SCHEDULES_VIEW.id, json!({}))
            .await?;
        Ok(list["schedules"]
            .as_array()
            .map(|rows| rows.iter().map(row).collect())
            .unwrap_or_default())
    }

    pub(super) async fn routines(&self) -> Result<Value> {
        let mut routines = Vec::new();
        for row in self.routine_rows().await? {
            if !self.is_private(&row.profile_id).await? {
                routines.push(row);
            }
        }
        Ok(serde_json::to_value(RoutineList { routines })?)
    }

    pub(super) async fn change_routine(&self, change: RoutineChange) -> Result<Value> {
        let view = match change.action {
            RoutineAction::Create => self.create_routine(change).await?,
            action => {
                let given = change.routine.unwrap_or_default();
                let mut hits = self.routine_rows().await?;
                hits.retain(|r| names_thread(&given, &r.id));
                let [routine] = hits.as_slice() else {
                    return Err(OrchestratorError::not_found(
                        "routine_not_found",
                        format!(
                            "No routine here has the reference {given}; mission_schedule list \
                             shows them."
                        ),
                    ));
                };
                if action == RoutineAction::Change && routine.script && change.prompt.is_some() {
                    return Err(OrchestratorError::invalid(
                        "this one runs a script: tell the project that made it what to look at \
                         instead",
                    ));
                }
                let (action, enabled) = match action {
                    RoutineAction::Change => (OrchestratorScheduleAction::Update, None),
                    RoutineAction::Pause => (OrchestratorScheduleAction::Update, Some(false)),
                    RoutineAction::Resume => (OrchestratorScheduleAction::Update, Some(true)),
                    RoutineAction::RunNow => (OrchestratorScheduleAction::RunNow, None),
                    _ => (OrchestratorScheduleAction::Delete, None),
                };
                let done = self
                    .mutate(OrchestratorScheduleMutationRequest {
                        schedule_id: Some(routine.id.clone()),
                        enabled,
                        title: change.title,
                        prompt: change.prompt,
                        schedule: change.schedule,
                        ..blank(action)
                    })
                    .await?;
                if done["schedule"].is_object() {
                    done
                } else {
                    // Removed: what it was.
                    return Ok(serde_json::to_value(routine)?);
                }
            }
        };
        // Read back as stored: the change's own answer names no profile.
        let changed = row(&view["schedule"]);
        let stored = self.routine_rows().await?;
        let stored = stored.into_iter().find(|r| r.id == changed.id);
        Ok(serde_json::to_value(stored.unwrap_or(changed))?)
    }

    /// How many routines of a profile were running, now paused.
    pub(super) async fn pause_routines_of(&self, profile_id: &str) -> Result<usize> {
        let mut running = self.routine_rows().await?;
        running.retain(|r| r.enabled && r.profile_id == profile_id);
        for routine in &running {
            self.mutate(OrchestratorScheduleMutationRequest {
                schedule_id: Some(routine.id.clone()),
                enabled: Some(false),
                ..blank(OrchestratorScheduleAction::Update)
            })
            .await?;
        }
        Ok(running.len())
    }

    async fn mutate(&self, request: OrchestratorScheduleMutationRequest) -> Result<Value> {
        self.invoke(
            "The routine",
            ORCHESTRATOR_SCHEDULE_MUTATE_COMMAND_ID,
            request,
        )
        .await
    }

    async fn create_routine(&self, change: RoutineChange) -> Result<Value> {
        let missing = |what: &str| OrchestratorError::invalid(format!("create needs {what}"));
        let profile_id = change.profile_id.ok_or_else(|| missing("profile"))?;
        let prompt = change.prompt.ok_or_else(|| missing("prompt"))?;
        let title = change.title.ok_or_else(|| missing("title"))?;
        let schedule = change
            .schedule
            .ok_or_else(|| missing("at or every_minutes"))?;
        let effort = change.effort;
        if let Some(effort) = effort.as_deref()
            && !NOVA_EFFORTS.contains(&effort)
        {
            return Err(super::desk::wrong_effort());
        }
        if profile_id == NOVA_PROFILE_ID {
            return Err(OrchestratorError::invalid(
                "a routine belongs to a profile that does the work",
            ));
        }
        // Checked first: a refused schedule must not leave an empty project.
        let checked: Value = self
            .query(
                ORCHESTRATOR_SCHEDULE_PREVIEW_VIEW.id,
                json!({"schedule": schedule, "prompt": prompt}),
            )
            .await?;
        if checked["ok"] == Value::Bool(false) {
            let why = checked["message"].as_str().unwrap_or("not a schedule");
            return Err(OrchestratorError::invalid(why.to_string()));
        }
        let created = self
            .invoke(
                "The routine",
                PROFILE_THREAD_CREATE_COMMAND_ID,
                ProfileThreadCreateRequest {
                    profile_id,
                    client_action_id: Some(uuid::Uuid::new_v4().to_string()),
                },
            )
            .await?;
        let home = created["thread_id"]
            .as_str()
            .or_else(|| created.pointer("/thread/thread_id")?.as_str())
            .ok_or_else(|| OrchestratorError::Store("the new thread has no id".into()))?;
        let home = ThreadId::new(home)?;
        // Every run goes on in this thread, at its effort.
        if let Some(effort) = effort {
            let thread = self.engine.owned_thread(&home, &self.scope).await?;
            self.engine.choose_effort(&thread, &effort).await?;
        }
        let done = self
            .mutate(OrchestratorScheduleMutationRequest {
                thread_id: Some(home.to_string()),
                title: Some(title.clone()),
                prompt: Some(prompt),
                schedule: Some(schedule),
                bind_to_current_thread: Some(true),
                client_request_id: Some(uuid::Uuid::new_v4().to_string()),
                ..blank(OrchestratorScheduleAction::Create)
            })
            .await?;
        super::super::mission::name_project(self.engine, &self.scope, &home, &title).await;
        Ok(done)
    }
}

fn blank(action: OrchestratorScheduleAction) -> OrchestratorScheduleMutationRequest {
    OrchestratorScheduleMutationRequest {
        action,
        schedule_id: None,
        thread_id: None,
        title: None,
        prompt: None,
        script: None,
        uses: None,
        input: None,
        schedule: None,
        bind_to_current_thread: None,
        enabled: None,
        signature: None,
        client_request_id: None,
        computer_use_reads: None,
    }
}
