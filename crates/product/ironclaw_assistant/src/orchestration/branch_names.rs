//! A user thread made in its own worktree starts on a placeholder branch
//! (`zlo/thread-<hex>`): the worktree is made before the first message, so
//! there is nothing to name it by yet. When that message is sent, its branch
//! is named from it in the background on the "Thread titles" task model, the
//! way t3code names its temporary `t3/<hex>` worktree branches. The turn
//! never waits on it; when naming fails, the placeholder stays.

use std::sync::Arc;

use ironclaw_host_api::ids::{ActivityId, ThreadId};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::worktree::{WorktreeState, is_placeholder_branch};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
};
use ironclaw_product_contracts::task_models::{
    BackgroundTask, TASK_COMPLETE_COMMAND, TaskCompletionRequest, TaskCompletionResult, TaskRoute,
};

use super::inbox::clip_chars;
use crate::inbox_hints::InboxHintBus;

const BRANCH_SYSTEM_PROMPT: &str = include_str!("../../prompts/worktree_branch_name.md");
/// The message given to the model (t3code's bound).
const BRANCH_MESSAGE_CHARS: usize = 8_000;
/// Room for reasoning models, which think before they answer.
const BRANCH_MAX_TOKENS: u32 = 400;

/// Name `thread`'s placeholder worktree branch from `message`, in the
/// background. Nothing happens unless the thread works in a worktree whose
/// branch is still a placeholder.
pub(super) fn name_soon(
    engine: &Arc<Engine>,
    completions: &Arc<dyn ProductSurface>,
    hints: &Arc<InboxHintBus>,
    caller: &ProductSurfaceCaller,
    thread: &ThreadId,
    message: &str,
) {
    let message = message.trim();
    if message.is_empty() {
        return;
    }
    let (engine, completions, hints) = (
        Arc::clone(engine),
        Arc::clone(completions),
        Arc::clone(hints),
    );
    let (caller, thread) = (caller.clone(), thread.clone());
    let message = clip_chars(message, BRANCH_MESSAGE_CHARS).to_string();
    tokio::spawn(async move {
        match name(&engine, completions.as_ref(), &caller, &thread, message).await {
            Ok(true) => hints.notify_caller(&caller, Some(thread.to_string())),
            Ok(false) => {}
            Err(error) => tracing::debug!(%error, %thread, "worktree branch not named"),
        }
    });
}

/// Whether the branch was renamed.
async fn name(
    engine: &Engine,
    completions: &dyn ProductSurface,
    caller: &ProductSurfaceCaller,
    thread: &ThreadId,
    message: String,
) -> Result<bool, ProductSurfaceError> {
    // Checked first so a thread without a placeholder costs no model call.
    let waiting = engine
        .store()
        .worktree(thread)
        .await
        .map_err(ProductSurfaceError::internal_from)?
        .is_some_and(|b| {
            b.state == WorktreeState::Active && is_placeholder_branch(b.branch.as_str())
        });
    if !waiting {
        return Ok(false);
    }
    let completion = TaskCompletionRequest {
        task: BackgroundTask::ThreadTitles,
        on: TaskRoute::Own,
        system: BRANCH_SYSTEM_PROMPT.to_string(),
        prompt: format!("User message:\n{message}"),
        max_tokens: BRANCH_MAX_TOKENS,
    };
    let response = completions
        .invoke(
            caller.clone(),
            ProductSurfaceInvokeRequest {
                operation_id: TASK_COMPLETE_COMMAND.capability_id()?,
                input: serde_json::to_value(completion)
                    .map_err(ProductSurfaceError::internal_from)?,
                activity_id: ActivityId::new(),
            },
        )
        .await?;
    let result: TaskCompletionResult =
        serde_json::from_value(response.output).map_err(ProductSurfaceError::internal_from)?;
    // No model set, or no usable answer: the placeholder stays.
    let Some(name) = result.text.as_deref().and_then(clean_branch_name) else {
        return Ok(false);
    };
    let renamed = engine
        .name_worktree_branch(thread, &name)
        .await
        .map_err(ProductSurfaceError::internal_from)?;
    Ok(renamed.is_some())
}

/// The model's answer as a branch fragment: its first line, without quotes,
/// a `branch:` label, or a namespace it added anyway. The engine slugs it.
fn clean_branch_name(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line
        .trim_start_matches(|c: char| c == '#' || c == '-' || c.is_whitespace())
        .trim();
    let line = line
        .strip_prefix("Branch:")
        .or_else(|| line.strip_prefix("branch:"))
        .unwrap_or(line)
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '*' | '“' | '”'))
        .trim();
    // A namespace the model added anyway (`feat/…`, `zlo/…`): its last part.
    let line = line.rsplit('/').next().unwrap_or(line).trim();
    line.chars()
        .any(|c| c.is_ascii_alphanumeric())
        .then(|| line.to_string())
}

#[cfg(test)]
mod tests {
    use super::clean_branch_name;

    #[test]
    fn a_model_answer_becomes_a_branch_fragment() {
        assert_eq!(
            clean_branch_name("fix-login-redirect").as_deref(),
            Some("fix-login-redirect")
        );
        assert_eq!(
            clean_branch_name("\n`feat/add-csv-export`\nBecause…").as_deref(),
            Some("add-csv-export")
        );
        assert_eq!(
            clean_branch_name("Branch: \"zlo/auto-name-worktrees\"").as_deref(),
            Some("auto-name-worktrees")
        );
        assert_eq!(clean_branch_name("  \n \"…\" "), None);
    }
}
