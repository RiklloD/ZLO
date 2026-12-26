//! Fetch and stage under the detached job lock. Never restart on a download.
use super::*;

pub(super) fn steps(
    input: &JobInput<'_>,
    host: &dyn UpdateHost,
    record: &mut RunRecord,
    log: &mut std::fs::File,
    step: &mut Step<'_>,
) -> anyhow::Result<(String, bool)> {
    match input.job {
        UpdateJob::Install => return install(input, host, record, log, step).map(|m| (m, true)),
        UpdateJob::Update | UpdateJob::Download => {}
    }
    match fetch(input)? {
        Fetched::Nothing(message) => {
            // The running build is as new as the source: a staged build
            // has nothing left to give.
            records::clear_staged(input.paths)?;
            Ok((message, false))
        }
        // Installed already, by an install the serving backend outlived:
        // nothing to build or swap, only that backend to replace.
        Fetched::Installed(head) => {
            let short = short(&head);
            records::clear_staged(input.paths)?;
            if input.job == UpdateJob::Download {
                let staging = input.paths.staged_dir();
                std::fs::create_dir_all(&staging)
                    .with_context(|| format!("create {}", staging.display()))?;
                records::write_staged(
                    input.paths,
                    &StagedRecord {
                        origin: Some(records::origin(input.settings)),
                        commit: head.clone(),
                        staged_at: chrono::Utc::now(),
                        base: input.running_commit.map(str::to_string),
                        installed: true,
                    },
                )?;
                return Ok((
                    format!("{short} is already installed here. Restart to run it."),
                    false,
                ));
            }
            restart_into(input, host, record, log, step, short).map(|m| (m, true))
        }
        Fetched::Build(head) => stage_and_finish(input, host, record, log, step, &head, None),
        Fetched::Release(plan) => {
            stage_and_finish(input, host, record, log, step, &plan.upstream, Some(&plan))
        }
    }
}

pub(super) fn stage_and_finish(
    input: &JobInput<'_>,
    host: &dyn UpdateHost,
    record: &mut RunRecord,
    log: &mut std::fs::File,
    step: &mut Step<'_>,
    head: &str,
    plan: Option<&super::super::recovery::Plan>,
) -> anyhow::Result<(String, bool)> {
    // Before *any* staging side effect, including an already-downloaded shortcut.
    if let Some(expected) = input
        .expect
        .as_ref()
        .filter(|_| input.job == UpdateJob::Download)
    {
        anyhow::ensure!(
            expected.as_str() == head && plan.is_some_and(|p| p.manifest.is_some()),
            "The prebuilt release changed. Check for updates again."
        );
    }
    let short = short(head);
    if input.job == UpdateJob::Download
        && records::read_staged(input.paths)?
            .filter(|s| s.origin == Some(records::origin(input.settings)))
            .and_then(|s| s.offer(input.running_commit))
            .is_some_and(|s| s.commit == head)
    {
        return Ok((
            format!("{short} is downloaded. Restart to install it."),
            false,
        ));
    }
    let source = match (plan, input.settings) {
        (Some(plan), _) => {
            let mut fallback = true;
            if let Some(manifest) = &plan.manifest {
                step(record, &format!("Downloading prebuilt {short}"), log)?;
                match release::stage_release(
                    input.paths,
                    input.settings,
                    &input.install,
                    input.running_commit,
                    manifest,
                    log,
                ) {
                    Ok(()) => fallback = false,
                    Err(error)
                        if input.expect.is_none()
                            && plan.source.is_some()
                            && release::unavailable(&error) =>
                    {
                        step(
                            record,
                            &format!("Prebuilt download unavailable ({error}). Building locally."),
                            log,
                        )?;
                    }
                    Err(error) => anyhow::bail!("Prebuilt download failed: {error:#}"),
                }
            }
            if fallback {
                Some(
                    plan.source
                        .as_ref()
                        .context("No verified local source for this update")?,
                )
            } else {
                None
            }
        }
        (None, UpdateSettings::Source(source)) => Some(source),
        (None, UpdateSettings::Release(_)) => anyhow::bail!("Missing release decision"),
    };
    if let Some(source) = source {
        step(
            record,
            &format!("Building {short} locally (this takes a few minutes)"),
            log,
        )?;
        stage_source(input, source, host, head, log)
            .map_err(|e| anyhow::anyhow!("The build failed: {e:#}. See the log."))?;
    }
    if input.job == UpdateJob::Download {
        return Ok((format!("Downloaded {short}. Restart to install it."), false));
    }
    install(input, host, record, log, step).map(|m| (m, true))
}

/// What the fetch found.
enum Fetched {
    /// Nothing to build; the outcome line.
    Nothing(String),
    /// The fast-forwarded head, which this computer needs built from source.
    Build(String),
    /// A prebuilt GitHub Release manifest to download and unpack.
    Release(Box<super::super::recovery::Plan>),
    /// The upstream head is what is installed here, but an older backend
    /// still serves: restart it.
    Installed(String),
}

fn fetch(input: &JobInput<'_>) -> anyhow::Result<Fetched> {
    // Refuse a mode change before a source fetch could update a checkout.
    let automatic = input
        .expect
        .as_ref()
        .filter(|_| input.job == UpdateJob::Download);
    match input.settings {
        UpdateSettings::Source(source) => {
            anyhow::ensure!(
                automatic.is_none(),
                "Update method changed during background download"
            );
            fetch_source(input, source)
        }
        UpdateSettings::Release(rel) => {
            let plan = super::super::recovery::resolve(
                input.paths,
                rel,
                &input.install,
                input.running_commit,
                None,
            )?;
            let head = &plan.upstream;
            if plan.behind == 0 {
                record_nothing_new(input, head, plan.local_changes)?;
                return Ok(Fetched::Nothing(if plan.local_changes > 0 {
                    local_build_line(plan.local_changes)
                } else {
                    format!("Already up to date ({}).", short(head))
                }));
            }
            if input.installed_commit == Some(head.as_str()) {
                return Ok(Fetched::Installed(head.clone()));
            }
            anyhow::ensure!(
                input.installed_commit.is_none() || input.installed_commit == input.running_commit,
                "The installed build changed. Restart ZLO before updating."
            );
            Ok(Fetched::Release(Box::new(plan)))
        }
    }
}

fn fetch_source(input: &JobInput<'_>, source: &SourceUpdateSettings) -> anyhow::Result<Fetched> {
    let checkout = Checkout::open(&source.repo).map_err(anyhow::Error::new)?;
    let tracking = checkout
        .tracking(source.branch.as_deref())
        .map_err(anyhow::Error::new)?;
    // The update is the fetched upstream commit, built in a tree of its
    // own: what the checkout itself holds (edits, other commits) is never
    // built and never in the way.
    let head = checkout.fetch(&tracking).map_err(anyhow::Error::new)?;
    let short = short(&head);
    if input.running_commit == Some(head.as_str()) {
        record_nothing_new(input, &head, 0)?;
        return Ok(Fetched::Nothing(format!("Already up to date ({short}).")));
    }
    // A build of local work: the upstream would take that work away.
    let local = checkout
        .unpublished(input.running_commit, &head)
        .map_err(anyhow::Error::new)?;
    if local > 0 {
        record_nothing_new(input, &head, local)?;
        return Ok(Fetched::Nothing(local_build_line(local)));
    }
    // Keep a clean checkout in step. One with edits or commits of its own
    // is left exactly as it is.
    if let Err(refusal) = checkout.fast_forward(&tracking) {
        tracing::debug!(target: "ironclaw::reborn::cli::update", %refusal, "update: the checkout stays where it is");
    }
    if input.running_commit.is_some() && input.installed_commit == Some(head.as_str()) {
        return Ok(Fetched::Installed(head));
    }
    // New commits that change nothing this computer runs (the app's sources
    // on a plain backend, docs anywhere): no rebuild, no restart.
    if let Some(running) = input.running_commit
        && !checkout
            .changes_install(input.install.scope(), running, &head)
            .map_err(anyhow::Error::new)?
    {
        record_nothing_new(input, &head, 0)?;
        return Ok(Fetched::Nothing(format!(
            "Up to date: nothing new for this computer (source is at {short})."
        )));
    }
    Ok(Fetched::Build(head))
}

/// A job that found nothing to build answers the check too: the status
/// stops offering the update this job was started for.
fn record_nothing_new(input: &JobInput<'_>, head: &str, local: u32) -> anyhow::Result<()> {
    records::write_check(
        input.paths,
        &CheckRecord {
            origin: Some(records::origin(input.settings)),
            check_error: None,
            release_state: matches!(input.settings, UpdateSettings::Release(_))
                .then_some(ironclaw_product_contracts::self_update::ReleaseState::Ready),
            upstream: head.to_string(),
            behind: 0,
            subjects: Vec::new(),
            checked_at: chrono::Utc::now(),
            local_changes: local,
            checked_commit: input.running_commit.map(str::to_string),
        },
    )
}

/// Build `head` into a fresh staging folder and record it there. The old
/// staged build (if any) is forgotten first, so a failed build never leaves
/// a record naming a half-built folder. The build runs in the build
/// worktree (`UpdatePaths::build_dir`), so the record's commit is exactly
/// what was built.
fn stage_source(
    input: &JobInput<'_>,
    source: &SourceUpdateSettings,
    host: &dyn UpdateHost,
    head: &str,
    log: &std::fs::File,
) -> anyhow::Result<()> {
    records::clear_staged(input.paths)?;
    let staging = input.paths.staged_dir();
    std::fs::create_dir_all(&staging).with_context(|| format!("create {}", staging.display()))?;
    // Built from a worktree of its own pinned to `head`, never from the
    // checkout: edits there (during the build or not) cannot reach it.
    let tree = Checkout::open(&source.repo)
        .and_then(|c| c.build_tree(&input.paths.build_dir(), head))
        .map_err(anyhow::Error::new)?;
    host.build_staged(&input.install, tree.path(), &staging, log)?;
    // Still exactly `head` after the build, or it is not that build.
    tree.at_clean(head).map_err(anyhow::Error::new)?;
    records::write_staged(
        input.paths,
        &StagedRecord {
            origin: Some(records::origin(input.settings)),
            commit: head.to_string(),
            staged_at: chrono::Utc::now(),
            base: input.running_commit.map(str::to_string),
            installed: false,
        },
    )
}
