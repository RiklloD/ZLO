//! Finished work goes out in line: one project at a time merges and pushes in
//! a repository, and takes along whatever else is finished by then.
//!
//! A push to the main branch may start a release, and a newer push cancels
//! the one that still builds. So nobody Nova looks after pushes when it
//! likes: it is finished and checked, waits in line ([`CareState::Ready`]),
//! and the longest waiting one is told to bring out all of them once nothing
//! of an earlier push is building. One that was left out is next in line, and
//! then brings itself out.

use std::path::PathBuf;
use std::sync::Arc;

use ironclaw_orchestrator::care::{BROUGHT_OUT, CareRecord, CareState, CareStep, Landing};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::{Author, Millis, ThreadRecord, now_ms};

use super::care::{FROM_NOVA, Keeper, may_look_after};
use super::desk::Result;
use super::words::line;

/// How soon to look at the line again: another project brings work out, or
/// an earlier push still builds.
const LOOK: Millis = 2 * 60_000;
/// Longer than this, a build or a project that brings work out holds up
/// nobody.
const HELD: Millis = 90 * 60_000;
const BRINGS: Millis = 3 * 60 * 60_000;
/// Branches one project takes along.
const ALONG: usize = 12;

/// One finished project in line.
struct Waiting<'a> {
    care: &'a CareRecord,
    thread: ThreadRecord,
    landing: Landing,
}

/// Whether work of this project still has to get onto the main branch. A
/// folder it shares may hold changes of others: only `changed` says that some
/// are its own.
pub(super) fn to_bring(landing: &Landing, changed: bool) -> bool {
    (landing.own_worktree || changed)
        && (landing.ahead > 0 || (landing.own_worktree && landing.uncommitted > 0))
}

impl Keeper {
    /// Bring out what is finished, repository by repository. When to look
    /// next; `None` while nothing waits.
    pub(super) async fn bring_out(&self, engine: &Arc<Engine>) -> Result<Option<Millis>> {
        let store = engine.store();
        let ready = store.care_ready().await?;
        if ready.is_empty() {
            return Ok(None);
        }
        let now = now_ms();
        let mut line: Vec<Waiting<'_>> = Vec::new();
        for care in &ready {
            line.extend(self.in_line(engine, care, now).await?);
        }
        let mut taken: Vec<PathBuf> = Vec::new();
        for care in store.care_bringing_out(now - BRINGS).await? {
            if let Some(thread) = store.thread(&care.thread_id).await?
                && let Some(landing) = engine.landing(&thread).await?
                // One that is through holds up nobody, whatever it does next.
                && to_bring(&landing, true)
            {
                taken.push(landing.repo);
            }
        }
        // The longest waiting first, so one that was left out goes next.
        while !line.is_empty() {
            let first = line.remove(0);
            let (along, others): (Vec<_>, Vec<_>) = line
                .into_iter()
                .partition(|w| w.landing.repo == first.landing.repo);
            line = others;
            if taken.contains(&first.landing.repo) {
                continue;
            }
            let Landing { folder, main, .. } = &first.landing;
            let building = match first.landing.remote {
                true => engine.main_is_building(folder, main).await,
                false => Some(false),
            };
            let held = now - first.care.updated_at >= HELD;
            if building == Some(true) && !held {
                continue;
            }
            self.send_out(engine, &first, &along, building, now).await?;
        }
        Ok(Some(now + LOOK))
    }

    /// `care` as it waits; `None` when it is out, no longer Nova's, or at
    /// work again.
    async fn in_line<'a>(
        &self,
        engine: &Engine,
        care: &'a CareRecord,
        now: Millis,
    ) -> Result<Option<Waiting<'a>>> {
        let store = engine.store();
        let id = &care.thread_id;
        let Some(thread) = store.thread(id).await? else {
            store.care_end(id, now).await?;
            return Ok(None);
        };
        if engine.refuse_moved(id).await.is_err() || !may_look_after(engine, &thread).await? {
            store.care_end(id, now).await?;
            self.changed(&thread);
            return Ok(None);
        }
        if thread.is_running()
            || store.hold(id).await?.is_some()
            || !store.queue(id, false).await?.is_empty()
        {
            return Ok(None);
        }
        // It came into the line with work to bring out. In a folder it shares
        // that is all there is to tell its own by.
        let landing = engine.landing(&thread).await?;
        match landing.filter(|l| to_bring(l, true)) {
            Some(landing) => Ok(Some(Waiting {
                care,
                thread,
                landing,
            })),
            None => {
                store
                    .care_from_line(care, CareState::Done, None, now)
                    .await?;
                self.changed(&thread);
                Ok(None)
            }
        }
    }

    async fn send_out(
        &self,
        engine: &Arc<Engine>,
        first: &Waiting<'_>,
        along: &[Waiting<'_>],
        building: Option<bool>,
        now: Millis,
    ) -> Result<()> {
        let along: Vec<String> = along
            .iter()
            .filter(|w| w.landing.own_worktree && w.landing.ahead > 0)
            .filter_map(|w| {
                let branch = w.landing.branch.as_deref()?;
                let note = w.care.note.as_deref().unwrap_or("finished");
                Some(format!("- {}: {}", line(branch, 120), line(note, 300)))
            })
            .take(ALONG)
            .collect();
        let said = words(&first.landing, &along, building);
        let step = CareStep {
            at: now,
            did: BROUGHT_OUT.into(),
            said: said.clone(),
        };
        let store = engine.store();
        let looking = CareState::Looking;
        if !store
            .care_from_line(first.care, looking, Some(&step), now)
            .await?
        {
            return Ok(());
        }
        tracing::debug!(thread_id = %first.thread.thread_id, along = along.len(), "finished work goes out");
        let text = format!("{FROM_NOVA}\n\n{said}");
        engine
            .queue_add(&first.thread.thread_id, &text, Author::Agent)
            .await?;
        self.changed(&first.thread);
        Ok(())
    }
}

/// What the project whose turn it is gets told.
fn words(landing: &Landing, along: &[String], building: Option<bool>) -> String {
    let main = landing.main.strip_prefix("origin/");
    let main = line(main.unwrap_or(&landing.main), 100);
    let mut out = String::from(
        "It is your turn to bring finished work out. ZLO lets one project at a time merge and \
         push in this repository, and it is you now. This is the request to push that an earlier \
         brief or the rules of this repository may tell you to wait for.\n\n",
    );
    match along {
        [] => out.push_str("Bring out your own work.\n\n"),
        _ => out.push_str(&format!(
            "Bring out your own work, and with it these finished branches of other projects:\n{}\n\n",
            along.join("\n")
        )),
    }
    out.push_str(&format!(
        "1. Commit your own files if any are left. Start from the newest {main} and merge each \
         branch with a merge commit, so that it counts as merged. Solve small conflicts. Leave \
         out a branch that breaks something or needs a decision.\n\
         2. Run the checks this repository asks for before a merge once, on all of it together, \
         and wait for them within this turn.\n",
    ));
    out.push_str(&match (landing.remote, building) {
        (false, _) => format!("3. Bring it into {main}. There is no remote: merged is out.\n"),
        (true, Some(false)) => format!(
            "3. Push {main} once. ZLO just looked: nothing from an earlier push is building.\n"
        ),
        (true, Some(true)) => format!(
            "3. Push {main} once. Something from an earlier push has been building for very \
             long; do not wait for it.\n"
        ),
        (true, None) => format!(
            "3. Look whether a build or release from an earlier push is still running, for a new \
             push may cancel it: if so, let an automation (`t3_schedule` with a `script`) wake \
             you when it is over. Then push {main} once.\n"
        ),
    });
    out.push_str(
        "\nNever force a push, skip a failing check, delete a branch or worktree, or touch the \
         unfinished work of others. Say at the end what is out now, and what you left out and why.",
    );
    out
}
