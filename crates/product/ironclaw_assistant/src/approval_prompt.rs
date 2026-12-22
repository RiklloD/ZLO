//! Shared approval prompt lookup and redacted context projection.

use ironclaw_approvals::ApprovalRequestStorePort;
use ironclaw_approvals::ApprovalStoreError;
use ironclaw_host_api::ids::{InvocationId, UserId};
use ironclaw_host_api::turn::{TurnGateRef, TurnScope};
use ironclaw_product_contracts::approval_prompt::{
    ApprovalAsk, approval_prompt_context_for_request, approval_prompt_lookup_scope,
    approval_request_id_from_gate_ref,
};
use ironclaw_product_contracts::outbound::ApprovalPromptContextView;
use thiserror::Error;

#[derive(Debug, Default)]
pub struct ApprovalPromptLookup {
    pub context: Option<ApprovalPromptContextView>,
    pub invocation_id: Option<InvocationId>,
    /// What the person is asked, in words.
    pub ask: Option<ApprovalAsk>,
}

#[derive(Debug, Error)]
#[error("approval prompt context is temporarily unavailable")]
pub struct ApprovalPromptLookupError {
    #[source]
    source: ApprovalStoreError,
}

pub async fn approval_prompt_lookup(
    approval_requests: Option<&dyn ApprovalRequestStorePort>,
    gate_ref: &TurnGateRef,
    owner_user_id: &UserId,
    turn_scope: &TurnScope,
) -> Result<ApprovalPromptLookup, ApprovalPromptLookupError> {
    let (store, request_id) =
        match approval_requests.zip(approval_request_id_from_gate_ref(gate_ref)) {
            Some(value) => value,
            None => return Ok(ApprovalPromptLookup::default()),
        };
    let scope = approval_prompt_lookup_scope(turn_scope, owner_user_id);
    match store.get(&scope, request_id).await {
        Ok(Some(record)) => Ok(ApprovalPromptLookup {
            context: approval_prompt_context_for_request(&record.request),
            invocation_id: Some(record.scope.invocation_id),
            ask: Some(ApprovalAsk::for_request(&record.request)),
        }),
        Ok(None) => Ok(ApprovalPromptLookup::default()),
        Err(source) => Err(ApprovalPromptLookupError { source }),
    }
}

pub async fn approval_prompt_context_view(
    approval_requests: Option<&dyn ApprovalRequestStorePort>,
    gate_ref: &TurnGateRef,
    owner_user_id: &UserId,
    turn_scope: &TurnScope,
) -> Result<Option<ApprovalPromptContextView>, ApprovalPromptLookupError> {
    approval_prompt_lookup(approval_requests, gate_ref, owner_user_id, turn_scope)
        .await
        .map(|lookup| lookup.context)
}

/// Characters of [`ask_in_brief`]: one line wherever it is read.
const BRIEF_MAX_CHARS: usize = 120;

/// Question and answer in one line: "Run git push", "Change notes.md",
/// "Hand this task to Studio: Compare the rents".
pub(crate) fn ask_in_brief(ask: &ApprovalAsk) -> String {
    let first = ask.exactly.as_deref().and_then(|e| e.lines().next());
    let (Some(first), Some((verb, what))) = (first, ask.question.split_once(" this ")) else {
        return ask.question.clone();
    };
    let line = if what.contains(' ') {
        format!("{}: {}", ask.question.trim_end_matches('?'), first.trim())
    } else {
        format!("{verb} {}", first.trim())
    };
    match line.char_indices().nth(BRIEF_MAX_CHARS) {
        Some((at, _)) => format!("{}\u{2026}", line[..at].trim_end()),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The overview has one line for what an approval is about.
    #[test]
    fn an_ask_in_brief_is_one_line_that_says_what_it_lets_through() {
        for (tool, exactly, brief) in [
            ("builtin.shell", Some("git push"), "Run git push"),
            ("Bash", Some("ls\nrm x"), "Run ls"),
            ("builtin.write_file", Some("notes.md"), "Change notes.md"),
            ("WebFetch", Some("https://zlo.ch"), "Open https://zlo.ch"),
            ("builtin.shell", None, "Use shell?"),
            ("builtin.t3_delegate", None, "Hand a task to a helper?"),
            (
                "builtin.t3_delegate",
                Some("Compare the rents\n\nRead both lists."),
                "Hand this task to a helper: Compare the rents",
            ),
            (
                "builtin.extension_install",
                Some("calendar"),
                "Install calendar",
            ),
            (
                "tracker.create_issue",
                Some("{}"),
                "Use create issue from tracker?",
            ),
        ] {
            let ask = ApprovalAsk::of_tool(tool, exactly.map(str::to_string));
            assert_eq!(ask_in_brief(&ask), brief, "{tool}");
        }
        let long = ApprovalAsk::of_tool("Bash", Some("é".repeat(400)));
        assert!(ask_in_brief(&long).chars().count() <= 121);
    }
}
