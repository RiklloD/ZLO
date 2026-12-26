//! Resolve the same update for status, manual download and background staging.
//! The release feed never supplies a checkout, branch or build command.
use super::git::Checkout;
use super::job::InstallKind;
use super::records::UpdatePaths;
use super::release::{
    ReleaseManifest, current_artifact_key, fetch_manifest, metadata, unavailable,
};
use ironclaw_config::{DEFAULT_RELEASE_TAG, ReleaseUpdateSettings, SourceUpdateSettings};
use ironclaw_product_contracts::self_update::{MAX_UPDATE_SUBJECTS, ReleaseState, bound_subject};
use serde::Deserialize;
use std::time::Duration;

pub(super) struct Plan {
    pub upstream: String,
    pub behind: u32,
    pub subjects: Vec<String>,
    pub local_changes: u32,
    pub state: ReleaseState,
    pub manifest: Option<ReleaseManifest>,
    pub source: Option<SourceUpdateSettings>,
}

fn checkout(
    paths: &UpdatePaths,
    settings: &ReleaseUpdateSettings,
    timeout: Duration,
) -> anyhow::Result<Option<(Checkout, SourceUpdateSettings)>> {
    if settings.tag != DEFAULT_RELEASE_TAG {
        return Ok(None);
    }
    let Some((repo, branch)) = super::recorded_checkout(&paths.dir().with_file_name("config.toml"))
    else {
        return Ok(None);
    };
    let checkout = Checkout::open(&repo)?.fetching_within(timeout);
    let tracking = checkout.tracking(branch.as_deref())?;
    if !checkout.follows_release(&tracking, &settings.repo)? {
        return Ok(None);
    }
    Ok(Some((
        checkout,
        SourceUpdateSettings {
            repo,
            branch: Some(tracking.branch),
            auto_download: false,
        },
    )))
}

#[derive(Deserialize)]
struct WorkflowRuns {
    workflow_runs: Vec<WorkflowRun>,
}
#[derive(Deserialize)]
struct WorkflowRun {
    status: String,
    conclusion: Option<String>,
    head_sha: String,
}

impl WorkflowRun {
    fn active(&self) -> bool {
        matches!(
            self.status.as_str(),
            "queued" | "in_progress" | "waiting" | "pending" | "requested"
        )
    }
}

fn building(settings: &ReleaseUpdateSettings, head: &str, timeout: Duration) -> bool {
    let url = format!(
        "https://api.github.com/repos/{}/actions/workflows/zlo-prebuilt-release.yml/runs?branch=main&head_sha={head}&per_page=1",
        settings.repo
    );
    match metadata::<WorkflowRuns>(&url, timeout) {
        Ok(runs) => runs
            .workflow_runs
            .first()
            .is_some_and(|run| run.head_sha == head && run.active()),
        Err(error) => {
            // Workflow metadata is advisory. An unavailable API cannot authorize a build.
            tracing::debug!(%error, "cannot read release workflow status");
            false
        }
    }
}

fn local_plan(
    settings: &ReleaseUpdateSettings,
    install: &InstallKind,
    running: &str,
    (checkout, source): (Checkout, SourceUpdateSettings),
    manifest: Option<ReleaseManifest>,
    building: impl FnOnce(&str) -> bool,
) -> anyhow::Result<Plan> {
    let outcome = checkout.check(source.branch.as_deref(), Some(running), install.scope())?;
    // A shallow or replaced checkout must never substitute its HEAD for the running build.
    let (verified, tracking) = Checkout::open_build_checkout(&source.repo, Some(running))?;
    anyhow::ensure!(
        tracking == outcome.tracking,
        "The checkout changed during the update check."
    );
    let mut plan = Plan {
        upstream: outcome.upstream,
        behind: outcome.behind,
        subjects: outcome.subjects,
        local_changes: outcome.local_changes,
        state: ReleaseState::Ready,
        manifest: None,
        source: None,
    };
    if plan.behind == 0 {
        return Ok(plan);
    }
    if let Some(m) = manifest
        && current_artifact_key(install).is_ok_and(|key| m.artifacts.contains_key(key))
        && (m.commit == plan.upstream
            || (verified.knows(&m.commit)
                && verified.unpublished(Some(running), &m.commit)? == 0
                && m.commit != running
                && verified.unpublished(Some(&m.commit), &plan.upstream)? == 0
                && !verified.changes_install(install.scope(), &m.commit, &plan.upstream)?))
    {
        plan.upstream.clone_from(&m.commit);
        plan.manifest = Some(m);
    } else {
        plan.state = if building(&plan.upstream) {
            ReleaseState::Building
        } else {
            ReleaseState::Fallback
        };
    }
    // Only a matching, recorded main checkout can be used for an explicit fallback.
    if verified.follows_release(&tracking, &settings.repo)? {
        plan.source = Some(source);
    }
    Ok(plan)
}

#[derive(Deserialize)]
struct Comparison {
    status: String,
    ahead_by: u32,
}
fn is_forward(status: &str, ahead: u32) -> bool {
    status == "ahead" && ahead > 0
}

/// Without local history, require positive ancestry proof. Release dates and
/// different hashes alone cannot establish whether an update is newer.
fn remote_plan(
    settings: &ReleaseUpdateSettings,
    install: &InstallKind,
    running: &str,
    manifest: ReleaseManifest,
    timeout: Duration,
) -> anyhow::Result<Plan> {
    let key = current_artifact_key(install)?;
    anyhow::ensure!(
        manifest.artifacts.contains_key(key),
        "No prebuilt {key} is available and no matching source checkout was found."
    );
    let behind = if running == manifest.commit {
        0
    } else {
        let url = format!(
            "https://api.github.com/repos/{}/compare/{running}...{}?per_page=1",
            settings.repo, manifest.commit
        );
        let comparison: Comparison = metadata(&url, timeout)?;
        anyhow::ensure!(
            is_forward(&comparison.status, comparison.ahead_by),
            "This release is older than or diverges from the installed build. Nothing was changed."
        );
        comparison.ahead_by
    };
    Ok(Plan {
        upstream: manifest.commit.clone(),
        behind,
        subjects: manifest
            .subjects
            .iter()
            .take(MAX_UPDATE_SUBJECTS.min(behind as usize))
            .map(|s| bound_subject(s))
            .collect(),
        local_changes: 0,
        state: ReleaseState::Ready,
        manifest: Some(manifest),
        source: None,
    })
}

pub(super) fn resolve(
    paths: &UpdatePaths,
    settings: &ReleaseUpdateSettings,
    install: &InstallKind,
    running: Option<&str>,
    limit: Option<Duration>,
) -> anyhow::Result<Plan> {
    let running = running
        .filter(|c| super::git::is_full_hash(c))
        .ok_or_else(|| {
            anyhow::anyhow!("Cannot verify this build's commit. Use source to update.")
        })?;
    let timeout = limit.unwrap_or(Duration::from_secs(20));
    let manifest = match fetch_manifest(settings, Some(timeout)) {
        Ok(manifest) => Some(manifest),
        Err(error) if unavailable(&error) => {
            tracing::debug!(%error, "prebuilt release unavailable");
            None
        }
        Err(error) => return Err(error),
    };
    let local = checkout(paths, settings, timeout).and_then(|candidate| {
        candidate
            .map(|source| {
                local_plan(
                    settings,
                    install,
                    running,
                    source,
                    manifest.clone(),
                    |head| building(settings, head, timeout),
                )
            })
            .transpose()
    });
    match local {
        Ok(Some(plan)) if plan.behind == 0 || plan.source.is_some() => return Ok(plan),
        Err(error) => {
            tracing::debug!(%error,"source checkout unavailable for release verification")
        }
        _ => {}
    }
    // Release-only machines have no git history to tell them the feed is
    // stale. An unfinished or failed newer workflow is not a successful check.
    if settings.tag == DEFAULT_RELEASE_TAG {
        let url = format!(
            "https://api.github.com/repos/{}/actions/workflows/zlo-prebuilt-release.yml/runs?branch=main&per_page=1",
            settings.repo
        );
        let runs: WorkflowRuns = metadata(&url, timeout)?;
        if let Some(run) = runs.workflow_runs.first()
            && manifest.as_ref().is_none_or(|m| m.commit != run.head_sha)
            && running != run.head_sha
        {
            if run.active() {
                anyhow::bail!(
                    "GitHub is building the update. No matching local checkout is available. Check again later."
                );
            }
            if run.conclusion.as_deref() != Some("success") {
                anyhow::bail!(
                    "The latest prebuilt build did not finish. No matching local checkout is available. Retry after the next build."
                );
            }
            anyhow::bail!("The latest release is still being published. Check again later.");
        }
    }
    let manifest = manifest.ok_or_else(|| {
        anyhow::anyhow!(
            "No prebuilt release or verified main checkout is available. Retry later or use source."
        )
    })?;
    remote_plan(settings, install, running, manifest, timeout)
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;
