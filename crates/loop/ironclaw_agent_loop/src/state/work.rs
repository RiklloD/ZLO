//! Bounded, advisory coding evidence. Never checkpoint raw shell input, paths,
//! file contents or plan text. Durable result references retain the details.
use super::BoundedRing;
use crate::executor::AgentLoopExecutorError;
use ironclaw_host_api::turn::LoopResultRef;
use ironclaw_loop_contracts::{
    CapabilityCallCandidate, CapabilityProgress, CapabilityResultMessage, LoopInlineMessage,
    LoopInlineMessageBody, LoopInlineMessageRole,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WorkCheckpoint {
    edits: BoundedRing<LoopResultRef, 6>,
    check: Check,
    plan_remaining: usize,
    background: bool,
    pending_check: bool,
    #[serde(default)]
    failed_edits: u32,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Check {
    #[default]
    None,
    Unverified,
    Failed,
    Interrupted,
    Succeeded,
}

pub(crate) struct Observation {
    pub edited: bool,
    pub waiting: bool,
}

impl WorkCheckpoint {
    pub(crate) fn suspend(&mut self) {
        if self.background {
            self.background = false;
            self.pending_check = false;
            self.check = Check::Interrupted;
        }
    }
    pub(crate) fn empty(&self) -> bool {
        self == &Self::default()
    }
    pub(crate) fn failed(&mut self, call: &CapabilityCallCandidate) {
        match call.capability_id.as_str() {
            "builtin.apply_patch" | "builtin.write_file" => {
                self.failed_edits = self.failed_edits.saturating_add(1)
            }
            "builtin.shell"
                if call
                    .provider_replay
                    .as_ref()
                    .and_then(|r| r.arguments["command"].as_str())
                    .is_some_and(is_check) =>
            {
                self.check = Check::Interrupted
            }
            _ => {}
        }
    }

    pub(crate) fn observe(
        &mut self,
        call: &CapabilityCallCandidate,
        result: &CapabilityResultMessage,
    ) -> Observation {
        let args = call.provider_replay.as_ref().map(|r| &r.arguments);
        let mut observation = Observation {
            edited: false,
            waiting: false,
        };
        // Failure summaries and dependent-run results have no output digest.
        if result.output_digest.is_none() {
            return observation;
        }
        match call.capability_id.as_str() {
            "builtin.apply_patch" | "builtin.write_file" => {
                self.failed_edits = 0;
                self.edits.push(result.result_ref.clone());
                self.check = match result.progress {
                    CapabilityProgress::Blocked => Check::Failed,
                    CapabilityProgress::MadeProgress => Check::Succeeded,
                    _ if args.and_then(|a| a["path"].as_str()).is_some_and(|path| {
                        path.rsplit_once('.').is_some_and(|(_, ext)| {
                            ext.eq_ignore_ascii_case("txt") || ext.eq_ignore_ascii_case("md")
                        })
                    }) =>
                    {
                        self.check
                    }
                    _ => Check::Unverified,
                };
                self.pending_check = false;
                observation.edited = true;
            }
            "builtin.plan_update" => {
                if let Some(entries) = args.and_then(|a| a["entries"].as_array()) {
                    self.plan_remaining = entries
                        .iter()
                        .filter(|e| matches!(e["status"].as_str(), Some("pending" | "in_progress")))
                        .count();
                }
            }
            "builtin.shell" => {
                let Some(args) = args else { return observation };
                let control = args["job_id"].is_string();
                let check = args["command"].as_str().is_some_and(is_check);
                if result.progress == CapabilityProgress::NoChange {
                    self.background = true;
                    observation.waiting = true;
                    if !control {
                        self.pending_check = check;
                    }
                } else if control {
                    self.background = false;
                    if self.pending_check {
                        self.check = check_outcome(result.progress);
                    }
                    self.pending_check = false;
                } else if check {
                    self.check = check_outcome(result.progress);
                }
            }
            _ => {}
        }
        observation
    }

    pub(crate) fn needs_review(&self) -> bool {
        self.failed_edits > 0
            || self.plan_remaining > 0
            || self.background
            || matches!(
                self.check,
                Check::Failed | Check::Interrupted | Check::Unverified
            )
    }

    pub(crate) fn has_work(&self) -> bool {
        self.needs_review() || !self.edits.is_empty()
    }

    pub(crate) fn message(
        &self,
        review: bool,
    ) -> Result<LoopInlineMessage, AgentLoopExecutorError> {
        let refs = self
            .edits
            .iter()
            .map(LoopResultRef::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        let check = match self.check {
            Check::None => "none observed",
            Check::Interrupted => {
                "command interrupted or could not run, inspect current state before retrying"
            }
            Check::Unverified => "edit since last observed check",
            Check::Failed => "last check failed or was interrupted",
            Check::Succeeded => "an observed check exited successfully, scope unconfirmed",
        };
        let directive = if review {
            include_str!("../../prompts/work_review.md").trim()
        } else {
            ""
        };
        let body = format!(
            "Work checkpoint. Recent edit results ({refs}). Verification: {check}. Open plan steps: {}. Unsuccessful edits since last write: {}. Background command outstanding: {}. {directive}",
            self.plan_remaining, self.failed_edits, self.background
        );
        let safe_body = LoopInlineMessageBody::new(body).map_err(|reason| {
            tracing::debug!(%reason,"work checkpoint rejected");
            AgentLoopExecutorError::PlannerContract {
                detail: "invalid work checkpoint",
            }
        })?;
        Ok(LoopInlineMessage {
            role: if review {
                LoopInlineMessageRole::User
            } else {
                LoopInlineMessageRole::System
            },
            safe_body,
        })
    }
}

fn check_outcome(progress: CapabilityProgress) -> Check {
    match progress {
        CapabilityProgress::MadeProgress => Check::Succeeded,
        CapabilityProgress::Blocked => Check::Failed,
        _ => Check::Unverified,
    }
}

// A successful unrelated command such as git status cannot clear failed checks.
fn is_check(command: &str) -> bool {
    if command.contains(['|', ';', '&', '\n', '`', '$', '>', '<']) {
        return false;
    }
    let mut words = command.split_whitespace();
    matches!(
        (words.next(), words.next()),
        (Some("cargo"), Some("test" | "check" | "clippy"))
            | (
                Some("npm" | "bun" | "yarn" | "go" | "pnpm" | "just" | "make"),
                Some("test")
            )
            | (Some("pytest"), _)
    )
}
