//! Task models: one operator-wide model per background task (thread titles
//! today), set once in Providers and used by every profile. A task call is a
//! single short completion with no tools and no agent run.
//!
//! The selection and the completion are answered by
//! [`crate::operator_llm::LlmConfigService`]; the thread-title command is
//! answered by the orchestrator surface, which owns the inbox title.

use serde::{Deserialize, Serialize};

use crate::descriptors::ProductSurfaceCommandDescriptor;

/// A background job that runs on its own model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundTask {
    ThreadTitles,
    Outcomes,
}

/// A provider from the LLM catalog and one of its models, or a coding-agent
/// CLI (by orchestrator runtime id; the CLI crate says which can run tasks)
/// and one of its models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskModelChoice {
    pub provider_id: String,
    pub model: String,
    /// The CLI's reasoning effort (`low`, `high`, ...), as the runtime
    /// catalog lists it; `None` keeps the CLI's default. API providers
    /// ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// Every task's model. Titles without one are off; what came of a turn is
/// told by the model of the titles until it has one of its own or is off:
/// nobody who chose a model for the one job heard that the other had none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskModels {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_titles: Option<TaskModelChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcomes: Option<TaskModelChoice>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outcomes_off: bool,
}

impl TaskModels {
    pub fn get(&self, task: BackgroundTask) -> Option<&TaskModelChoice> {
        match task {
            BackgroundTask::ThreadTitles => self.thread_titles.as_ref(),
            BackgroundTask::Outcomes if self.outcomes_off => None,
            BackgroundTask::Outcomes => self.outcomes.as_ref().or(self.thread_titles.as_ref()),
        }
    }
}

/// Which model a task's completion runs on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRoute {
    /// The one chosen for the task ([`TaskModels::get`]).
    #[default]
    Own,
    /// The one ZLO's own agent runs on; the task's own when there is none.
    Active,
    Model(TaskModelChoice),
}

/// One short completion on a task's model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCompletionRequest {
    pub task: BackgroundTask,
    #[serde(default)]
    pub on: TaskRoute,
    pub system: String,
    pub prompt: String,
    pub max_tokens: u32,
}

/// `text` is `None` when the task has no model set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCompletionResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Input `{}`. Output: [`TaskModels`].
pub const TASK_MODELS_GET_COMMAND_ID: &str = "llm.task_models.get";
pub const TASK_MODELS_GET_COMMAND: ProductSurfaceCommandDescriptor<serde_json::Value, TaskModels> =
    ProductSurfaceCommandDescriptor::new(TASK_MODELS_GET_COMMAND_ID);

/// Input and output: [`TaskModels`] (the whole set, replaced).
pub const TASK_MODELS_SET_COMMAND_ID: &str = "llm.task_models.set";
pub const TASK_MODELS_SET_COMMAND: ProductSurfaceCommandDescriptor<TaskModels, TaskModels> =
    ProductSurfaceCommandDescriptor::new(TASK_MODELS_SET_COMMAND_ID);

/// Internal: the orchestrator surface asks for a completion through this.
/// No route mounts it.
pub const TASK_COMPLETE_COMMAND_ID: &str = "llm.task.complete";
pub const TASK_COMPLETE_COMMAND: ProductSurfaceCommandDescriptor<
    TaskCompletionRequest,
    TaskCompletionResult,
> = ProductSurfaceCommandDescriptor::new(TASK_COMPLETE_COMMAND_ID);

/// Replies between two title checks of the same thread. The backend titles
/// a thread after its first reply, then re-reads it every this many replies
/// and renames it when the topic moved.
pub const RETITLE_EVERY_REPLIES: usize = 3;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_models_round_trip_with_tasks_off() {
        let empty: TaskModels = serde_json::from_str("{}").expect("empty");
        assert_eq!(empty.get(BackgroundTask::ThreadTitles), None);
        let set: TaskModels = serde_json::from_value(serde_json::json!({
            "thread_titles": {"provider_id": "glm", "model": "glm-4.6"}
        }))
        .expect("set");
        assert_eq!(
            set.get(BackgroundTask::ThreadTitles)
                .map(|c| c.model.as_str()),
            Some("glm-4.6")
        );
        // Results are told by the same model, until one is chosen or none.
        let model = |set: &TaskModels| {
            let choice = set.get(BackgroundTask::Outcomes);
            choice.map(|c| c.model.clone())
        };
        assert_eq!(empty.get(BackgroundTask::Outcomes), None);
        assert_eq!(model(&set).as_deref(), Some("glm-4.6"));
        let own = TaskModels {
            outcomes: Some(TaskModelChoice {
                provider_id: "glm".into(),
                model: "glm-4.6-flash".into(),
                effort: None,
            }),
            ..set.clone()
        };
        assert_eq!(model(&own).as_deref(), Some("glm-4.6-flash"));
        let off = TaskModels {
            outcomes_off: true,
            ..own
        };
        assert_eq!(model(&off), None);
        assert_eq!(
            serde_json::to_value(&empty).expect("ser"),
            serde_json::json!({})
        );
        let cli: TaskModels = serde_json::from_value(serde_json::json!({
            "thread_titles": {"provider_id": "claude-cli", "model": "claude-sonnet-5-5",
                "effort": "low"}
        }))
        .expect("cli");
        assert_eq!(
            cli.get(BackgroundTask::ThreadTitles)
                .and_then(|c| c.effort.as_deref()),
            Some("low")
        );
        // No effort: the field is left out, as older readers expect.
        assert_eq!(
            serde_json::to_value(&set).expect("ser")["thread_titles"],
            serde_json::json!({"provider_id": "glm", "model": "glm-4.6"})
        );
    }
}
