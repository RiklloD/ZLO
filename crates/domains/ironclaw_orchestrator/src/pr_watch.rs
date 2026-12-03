//! Reactive Pull Request & CI watch primitives.
//!
//! Fetches PR state, CI check rollup, failing workflow logs, and inline review
//! comments through [`HostCommandRunner`] (using `gh`), and computes a
//! deterministic [`PrWatchDelta`] between consecutive snapshots so the
//! orchestrator wakes a thread *only* when something actionable changes
//! (new failing check, new review comment, or PR state transition).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::OrchestratorError;
use crate::worktree::git::sh_quote;
use crate::worktree::{HostCommand, HostCommandRunner};

const GH_TIMEOUT: Duration = Duration::from_secs(30);
/// Cap failing CI logs attached to a wake prompt so a noisy build cannot flood context.
const MAX_FAILED_LOG_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Passed,
    Failed,
    Pending,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrCheck {
    pub name: String,
    pub status: CheckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewComment {
    pub id: u64,
    pub author: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrSnapshot {
    pub number: u64,
    pub url: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(default)]
    pub checks: Vec<PrCheck>,
    #[serde(default)]
    pub review_comments: Vec<PrReviewComment>,
}

/// Actionable changes between two consecutive [`PrSnapshot`] readings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrWatchDelta {
    pub state_changed: Option<(String, String)>,
    pub newly_failed_checks: Vec<PrCheck>,
    pub all_checks_now_green: bool,
    pub new_review_comments: Vec<PrReviewComment>,
}

impl PrWatchDelta {
    pub fn should_wake(&self) -> bool {
        self.state_changed.is_some()
            || !self.newly_failed_checks.is_empty()
            || self.all_checks_now_green
            || !self.new_review_comments.is_empty()
    }

    /// Render a concise, model-ready wake notification describing what changed.
    pub fn format_wake_prompt(
        &self,
        snapshot: &PrSnapshot,
        failed_logs: &[(String, String)],
    ) -> String {
        let mut out = format!("PR #{} update ({}):\n", snapshot.number, snapshot.url);
        if let Some((from, to)) = &self.state_changed {
            out.push_str(&format!("- State changed: {from} -> {to}\n"));
        }
        if !self.newly_failed_checks.is_empty() {
            out.push_str("- Failing CI checks:\n");
            for check in &self.newly_failed_checks {
                out.push_str(&format!("  - {}\n", check.name));
            }
        }
        if self.all_checks_now_green {
            out.push_str("- All CI checks are now passing.\n");
        }
        if !self.new_review_comments.is_empty() {
            out.push_str("- New inline review comments:\n");
            for c in &self.new_review_comments {
                let loc = c
                    .line
                    .map(|l| format!("{}:{l}", c.path))
                    .unwrap_or_else(|| c.path.clone());
                out.push_str(&format!(
                    "  - @{} on {}: {}\n",
                    c.author,
                    loc,
                    c.body.trim()
                ));
            }
        }
        for (name, log) in failed_logs {
            out.push_str(&format!(
                "\nFailing log excerpt for `{name}`:\n```\n{log}\n```\n"
            ));
        }
        out
    }
}

/// Compute what changed between `previous` and `current`.
pub fn diff_snapshots(previous: &PrSnapshot, current: &PrSnapshot) -> PrWatchDelta {
    let state_changed =
        (previous.state != current.state).then(|| (previous.state.clone(), current.state.clone()));

    let prev_checks: BTreeMap<&str, CheckStatus> = previous
        .checks
        .iter()
        .map(|c| (c.name.as_str(), c.status))
        .collect();
    let newly_failed_checks: Vec<PrCheck> = current
        .checks
        .iter()
        .filter(|c| {
            c.status == CheckStatus::Failed
                && prev_checks.get(c.name.as_str()) != Some(&CheckStatus::Failed)
        })
        .cloned()
        .collect();

    let prev_all_green = !previous.checks.is_empty()
        && previous
            .checks
            .iter()
            .all(|c| c.status == CheckStatus::Passed);
    let curr_all_green = !current.checks.is_empty()
        && current
            .checks
            .iter()
            .all(|c| c.status == CheckStatus::Passed);
    let all_checks_now_green = !prev_all_green && curr_all_green;

    let prev_comment_ids: BTreeSet<u64> = previous.review_comments.iter().map(|c| c.id).collect();
    let new_review_comments: Vec<PrReviewComment> = current
        .review_comments
        .iter()
        .filter(|c| !prev_comment_ids.contains(&c.id))
        .cloned()
        .collect();

    PrWatchDelta {
        state_changed,
        newly_failed_checks,
        all_checks_now_green,
        new_review_comments,
    }
}

/// Parse `gh pr view --json number,url,state,reviewDecision,headRefOid,statusCheckRollup`.
pub fn parse_gh_pr_view(raw_json: &str) -> Result<PrSnapshot, OrchestratorError> {
    let val: Value = serde_json::from_str(raw_json)
        .map_err(|e| OrchestratorError::request("pr_watch_parse_failed", e.to_string()))?;
    let number = val
        .get("number")
        .and_then(Value::as_u64)
        .ok_or_else(|| OrchestratorError::request("pr_watch_parse_failed", "missing PR number"))?;
    let url = val
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let state = val
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("OPEN")
        .to_string();
    let review_decision = val
        .get("reviewDecision")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let head_sha = val
        .get("headRefOid")
        .and_then(Value::as_str)
        .map(str::to_string);

    let mut checks = Vec::new();
    if let Some(rollup) = val.get("statusCheckRollup").and_then(Value::as_array) {
        for item in rollup {
            let name = item
                .get("name")
                .or_else(|| item.get("context"))
                .and_then(Value::as_str)
                .unwrap_or("check")
                .to_string();
            let conclusion = item
                .get("conclusion")
                .or_else(|| item.get("state"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_uppercase();
            let status = match conclusion.as_str() {
                "SUCCESS" | "NEUTRAL" | "SKIPPED" => CheckStatus::Passed,
                "FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "ERROR" => {
                    CheckStatus::Failed
                }
                _ => CheckStatus::Pending,
            };
            let details_url = item
                .get("detailsUrl")
                .or_else(|| item.get("targetUrl"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let run_id = details_url.as_deref().and_then(extract_actions_run_id);
            checks.push(PrCheck {
                name,
                status,
                details_url,
                run_id,
            });
        }
    }

    Ok(PrSnapshot {
        number,
        url,
        state,
        review_decision,
        head_sha,
        checks,
        review_comments: Vec::new(),
    })
}

/// Extract a GitHub Actions workflow run ID from a `detailsUrl` like
/// `https://github.com/org/repo/actions/runs/123456789/job/987`.
pub fn extract_actions_run_id(url: &str) -> Option<String> {
    let after = url.split("/actions/runs/").nth(1)?;
    let id = after.split('/').next()?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_string())
}

/// Fetch the current PR snapshot for the checked-out branch in `dir` via `gh`.
pub async fn fetch_pr_snapshot(
    runner: &dyn HostCommandRunner,
    dir: &Path,
) -> Result<PrSnapshot, OrchestratorError> {
    let out = runner
        .run(HostCommand {
            line: "gh pr view --json number,url,state,reviewDecision,headRefOid,statusCheckRollup"
                .into(),
            workdir: dir.to_path_buf(),
            timeout: GH_TIMEOUT,
        })
        .await?;
    if !out.success() {
        return Err(OrchestratorError::request(
            "pr_watch_gh_failed",
            out.output.trim().chars().take(500).collect::<String>(),
        ));
    }
    parse_gh_pr_view(&out.output)
}

/// Fetch the failing log tail for a GitHub Actions `run_id` (bounded to
/// [`MAX_FAILED_LOG_BYTES`]).
pub async fn fetch_failed_run_log(
    runner: &dyn HostCommandRunner,
    dir: &Path,
    run_id: &str,
) -> Result<String, OrchestratorError> {
    if run_id.is_empty() || !run_id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(OrchestratorError::request(
            "pr_watch_invalid_run_id",
            format!("invalid Actions run id `{run_id}`"),
        ));
    }
    let out = runner
        .run(HostCommand {
            line: format!("gh run view {} --log-failed", sh_quote(run_id)),
            workdir: dir.to_path_buf(),
            timeout: GH_TIMEOUT,
        })
        .await?;
    if !out.success() {
        return Err(OrchestratorError::request(
            "pr_watch_log_failed",
            out.output.trim().chars().take(500).collect::<String>(),
        ));
    }
    Ok(truncate_tail(&out.output, MAX_FAILED_LOG_BYTES))
}

fn truncate_tail(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut start = s.len() - max_bytes;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("... (truncated)\n{}", &s[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gh_pr_view_and_extracts_actions_run_id() {
        let json = r#"{
            "number": 42,
            "url": "https://github.com/acme/zlo/pull/42",
            "state": "OPEN",
            "reviewDecision": "REVIEW_REQUIRED",
            "headRefOid": "abc123",
            "statusCheckRollup": [
                {
                    "name": "cargo test",
                    "conclusion": "FAILURE",
                    "detailsUrl": "https://github.com/acme/zlo/actions/runs/99887766/job/123"
                },
                {
                    "name": "clippy",
                    "conclusion": "SUCCESS",
                    "detailsUrl": "https://github.com/acme/zlo/actions/runs/99887766/job/124"
                }
            ]
        }"#;
        let snap = parse_gh_pr_view(json).expect("parse");
        assert_eq!(snap.number, 42);
        assert_eq!(snap.checks.len(), 2);
        assert_eq!(snap.checks[0].status, CheckStatus::Failed);
        assert_eq!(snap.checks[0].run_id.as_deref(), Some("99887766"));
        assert_eq!(snap.checks[1].status, CheckStatus::Passed);
    }

    #[test]
    fn diff_snapshots_wakes_only_on_actionable_changes() {
        let base = PrSnapshot {
            number: 42,
            url: "https://github.com/acme/zlo/pull/42".into(),
            state: "OPEN".into(),
            review_decision: None,
            head_sha: Some("sha1".into()),
            checks: vec![PrCheck {
                name: "ci".into(),
                status: CheckStatus::Pending,
                details_url: None,
                run_id: Some("111".into()),
            }],
            review_comments: Vec::new(),
        };

        // Identical snapshot -> no wake.
        assert!(!diff_snapshots(&base, &base).should_wake());

        // CI fails + new inline review comment -> wakes with both details.
        let mut failed = base.clone();
        failed.checks[0].status = CheckStatus::Failed;
        failed.review_comments.push(PrReviewComment {
            id: 7,
            author: "reviewer".into(),
            path: "src/lib.rs".into(),
            line: Some(12),
            body: "Handle the empty case".into(),
        });
        let delta = diff_snapshots(&base, &failed);
        assert!(delta.should_wake());
        assert_eq!(delta.newly_failed_checks.len(), 1);
        assert_eq!(delta.new_review_comments.len(), 1);
        let prompt = delta.format_wake_prompt(&failed, &[("ci".into(), "assertion failed".into())]);
        assert!(prompt.contains("Failing CI checks"));
        assert!(prompt.contains("@reviewer on src/lib.rs:12"));
        assert!(prompt.contains("assertion failed"));

        // Polling the same failed state again does NOT re-wake.
        assert!(!diff_snapshots(&failed, &failed).should_wake());

        // Passing now triggers `all_checks_now_green`.
        let mut green = failed.clone();
        green.checks[0].status = CheckStatus::Passed;
        let green_delta = diff_snapshots(&failed, &green);
        assert!(green_delta.should_wake());
        assert!(green_delta.all_checks_now_green);
    }

    #[tokio::test]
    async fn fetch_pr_snapshot_and_failed_log_drive_host_command_runner() {
        use crate::worktree::HostCommandOutput;
        use async_trait::async_trait;

        struct StubGhRunner;

        #[async_trait]
        impl HostCommandRunner for StubGhRunner {
            async fn run(&self, c: HostCommand) -> Result<HostCommandOutput, OrchestratorError> {
                if c.line.starts_with("gh pr view") {
                    Ok(HostCommandOutput {
                        exit_code: 0,
                        output: r#"{"number":7,"url":"https://github.com/acme/zlo/pull/7","state":"OPEN","statusCheckRollup":[{"name":"test","conclusion":"FAILURE","detailsUrl":"https://github.com/acme/zlo/actions/runs/555/job/1"}]}"#.into(),
                    })
                } else {
                    Ok(HostCommandOutput {
                        exit_code: 0,
                        output: "error: test failed\n".into(),
                    })
                }
            }
        }

        let snap = fetch_pr_snapshot(&StubGhRunner, Path::new("."))
            .await
            .expect("fetch_pr_snapshot");
        assert_eq!(snap.number, 7);
        let run_id = snap.checks[0].run_id.as_deref().expect("run_id");
        let log = fetch_failed_run_log(&StubGhRunner, Path::new("."), run_id)
            .await
            .expect("fetch_failed_run_log");
        assert!(log.contains("test failed"));
    }
}
