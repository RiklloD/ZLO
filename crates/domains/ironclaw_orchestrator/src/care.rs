//! Projects Nova looks after (`orch_care`): the person starts one and leaves
//! it, and she sees it through until it is merged and pushed. Here is what is
//! kept of it, how her decision is read, and what git says about how far the
//! work is out. Who asks her, and when, is the product tier's
//! (`ironclaw_assistant::orchestration::nova_tools`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ironclaw_host_api::ids::ThreadId;
use libsql::Value;
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::OrchestratorError;
use crate::model::{Millis, ThreadRecord};
use crate::profiles::ProfileOwner;
use crate::store::{Cols, Result, Store, s};
use crate::worktree::HostCommand;

pub(crate) const CARE_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_care (
  thread_id TEXT PRIMARY KEY,
  state TEXT NOT NULL,
  since INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  seen TEXT,
  due_at INTEGER,
  note TEXT
);
CREATE TABLE IF NOT EXISTS orch_care_steps (
  thread_id TEXT NOT NULL,
  at INTEGER NOT NULL,
  did TEXT NOT NULL,
  said TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS orch_care_steps_thread ON orch_care_steps(thread_id, at);
"#;

/// What Nova is asked with.
pub const LOOKING_AFTER_SYSTEM_PROMPT: &str = include_str!("../prompts/looking_after.md");

/// Characters of what she says.
const SAY_MAX: usize = 1_500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CareState {
    /// Nova sees it through.
    Looking,
    /// Finished and checked: it waits its turn to be merged and pushed
    /// ([`Store::care_ready`]).
    Ready,
    /// She saw it finished.
    Done,
    /// Only the person can go on from here.
    HandedBack,
    /// The person took it back. It stays theirs until they hand it over.
    TakenBack,
}

impl CareState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Looking => "looking",
            Self::Ready => "ready",
            Self::Done => "done",
            Self::HandedBack => "handed_back",
            Self::TakenBack => "taken_back",
        }
    }

    fn parse(raw: &str) -> Result<Self> {
        Ok(match raw {
            "looking" => Self::Looking,
            "ready" => Self::Ready,
            "done" => Self::Done,
            "handed_back" => Self::HandedBack,
            "taken_back" => Self::TakenBack,
            other => {
                return Err(OrchestratorError::Corrupt(format!(
                    "unknown care state {other:?}"
                )));
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CareRecord {
    pub thread_id: ThreadId,
    pub state: CareState,
    /// When she took it on, or the person last wrote in it: names this round.
    pub since: Millis,
    pub updated_at: Millis,
    /// The stop or question she decided on last.
    pub seen: Option<String>,
    /// When to look again although nothing happened. On one that is done:
    /// git still shows work of it that is not out ([`Self::is_left`]).
    pub due_at: Option<Millis>,
    /// What came of it, or what the person has to do.
    pub note: Option<String>,
}

impl CareRecord {
    /// She called it finished, and its work is not on the main branch yet.
    pub fn is_left(&self) -> bool {
        self.state == CareState::Done && self.due_at.is_some()
    }
}

/// One thing she did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CareStep {
    pub at: Millis,
    pub did: String,
    pub said: String,
}

/// What she decided.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Tell(String),
    Answer(String),
    Wait(String),
    /// Finished and checked; only merging and pushing is left.
    Ship(String),
    Done(String),
    Person(String),
}

impl Verdict {
    pub fn did(&self) -> &'static str {
        match self {
            Self::Tell(_) => "tell",
            Self::Answer(_) => "answer",
            Self::Wait(_) => "wait",
            Self::Ship(_) => "ship",
            Self::Done(_) => "done",
            Self::Person(_) => "person",
        }
    }

    pub fn said(&self) -> &str {
        match self {
            Self::Tell(said)
            | Self::Answer(said)
            | Self::Wait(said)
            | Self::Ship(said)
            | Self::Done(said)
            | Self::Person(said) => said,
        }
    }
}

/// Her decision in a model's answer. `None` when it kept to no form: nothing
/// is done on a guess.
pub fn read_verdict(answer: &str) -> Option<Verdict> {
    let bare = |line: &str| line.trim().replace("**", "");
    let mut lines = answer.lines().map(bare).skip_while(|line| {
        let start: String = line.chars().take(3).collect();
        !start.eq_ignore_ascii_case("do:")
    });
    let did: String = lines
        .next()?
        .chars()
        .skip(3)
        .filter(|c| c.is_alphabetic())
        .collect();
    let mut said = String::new();
    let mut begun = false;
    for line in lines {
        let start: String = line.chars().take(4).collect();
        if !begun && start.eq_ignore_ascii_case("say:") {
            begun = true;
            said = line.chars().skip(4).collect::<String>().trim().to_string();
        } else if begun {
            said.push('\n');
            said.push_str(&line);
        }
    }
    let said: String = said.trim().chars().take(SAY_MAX).collect();
    if said.is_empty() {
        return None;
    }
    Some(match did.to_lowercase().as_str() {
        "tell" => Verdict::Tell(said),
        "answer" => Verdict::Answer(said),
        "wait" => Verdict::Wait(said),
        "ship" => Verdict::Ship(said),
        "done" => Verdict::Done(said),
        "person" => Verdict::Person(said),
        _ => return None,
    })
}

/// The step of a project whose turn it is to bring work out.
pub const BROUGHT_OUT: &str = "bring out";

const COLS: &str = "c.thread_id, c.state, c.since, c.updated_at, c.seen, c.due_at, c.note";

fn read_row(r: &libsql::Row) -> Result<CareRecord> {
    let mut c = Cols::new(r);
    Ok(CareRecord {
        thread_id: ThreadId::new(c.text()?)?,
        state: CareState::parse(&c.text()?)?,
        since: c.int()?,
        updated_at: c.int()?,
        seen: c.otext()?,
        due_at: c.oint()?,
        note: c.otext()?,
    })
}

impl Store {
    /// Nova looks after `thread` from now on, afresh when she did before.
    pub async fn care_begin(&self, thread: &ThreadId, now: Millis) -> Result<()> {
        self.exec(
            "INSERT INTO orch_care (thread_id, state, since, updated_at) \
             VALUES (?1, 'looking', ?2, ?2) \
             ON CONFLICT(thread_id) DO UPDATE SET state = 'looking', since = ?2, \
               updated_at = ?2, seen = NULL, due_at = NULL, note = NULL",
            vec![s(thread.as_str()), Value::Integer(now)],
        )
        .await?;
        Ok(())
    }

    /// The person wrote in `thread`: one she looked after is hers again, with
    /// what they said now. One they took back stays theirs.
    pub async fn care_again(&self, thread: &ThreadId, now: Millis) -> Result<()> {
        self.exec(
            "UPDATE orch_care SET state = 'looking', since = ?2, updated_at = ?2, \
               due_at = NULL, note = NULL \
             WHERE thread_id = ?1 AND state <> 'taken_back'",
            vec![s(thread.as_str()), Value::Integer(now)],
        )
        .await?;
        Ok(())
    }

    /// The person answered what `thread`, or the project it helps, waited at.
    /// When she had given that project back, they did their part with it: it
    /// is hers again, and no longer waits on them.
    pub async fn care_answered(&self, thread: &ThreadId, now: Millis) -> Result<()> {
        self.exec(
            "UPDATE orch_care SET state = 'looking', since = ?2, updated_at = ?2, \
               due_at = NULL, note = NULL \
             WHERE state = 'handed_back' AND thread_id = COALESCE( \
               (SELECT root_thread FROM orch_tasks WHERE child_thread = ?1 LIMIT 1), ?1)",
            vec![s(thread.as_str()), Value::Integer(now)],
        )
        .await?;
        Ok(())
    }

    /// The person sees to `thread` themselves from now on.
    pub async fn care_end(&self, thread: &ThreadId, now: Millis) -> Result<()> {
        self.exec(
            "INSERT INTO orch_care (thread_id, state, since, updated_at) \
             VALUES (?1, 'taken_back', ?2, ?2) \
             ON CONFLICT(thread_id) DO UPDATE SET state = 'taken_back', updated_at = ?2, \
               due_at = NULL, note = NULL",
            vec![s(thread.as_str()), Value::Integer(now)],
        )
        .await?;
        Ok(())
    }

    pub async fn care(&self, thread: &ThreadId) -> Result<Option<CareRecord>> {
        self.row(
            &format!("SELECT {COLS} FROM orch_care c WHERE c.thread_id = ?1"),
            vec![s(thread.as_str())],
            read_row,
        )
        .await
    }

    /// Everything she looks after now.
    pub async fn care_open(&self) -> Result<Vec<CareRecord>> {
        self.rows(
            &format!("SELECT {COLS} FROM orch_care c WHERE c.state = 'looking' ORDER BY c.since"),
            vec![],
            read_row,
        )
        .await
    }

    /// What is finished and waits to be brought out, the longest first.
    pub async fn care_ready(&self) -> Result<Vec<CareRecord>> {
        self.rows(
            &format!(
                "SELECT {COLS} FROM orch_care c WHERE c.state = 'ready' ORDER BY c.updated_at"
            ),
            vec![],
            read_row,
        )
        .await
    }

    /// Projects told since `since` to bring work out, and still at it.
    pub async fn care_bringing_out(&self, since: Millis) -> Result<Vec<CareRecord>> {
        self.rows(
            &format!(
                "SELECT {COLS} FROM orch_care c WHERE c.state = 'looking' AND EXISTS \
                 (SELECT 1 FROM orch_care_steps p WHERE p.thread_id = c.thread_id \
                  AND p.did = '{BROUGHT_OUT}' AND p.at >= ?1)"
            ),
            vec![Value::Integer(since)],
            read_row,
        )
        .await
    }

    /// `of` waited in line, and now goes from there to `state`. `false`: it
    /// left the line meanwhile.
    pub async fn care_from_line(
        &self,
        of: &CareRecord,
        state: CareState,
        step: Option<&CareStep>,
        now: Millis,
    ) -> Result<bool> {
        let due = (state == CareState::Looking).then_some(now + 10 * 60_000);
        let kept = self
            .exec(
                "UPDATE orch_care SET state = ?3, updated_at = ?4, due_at = ?5 \
                 WHERE thread_id = ?1 AND since = ?2 AND state = 'ready'",
                vec![
                    s(of.thread_id.as_str()),
                    Value::Integer(of.since),
                    s(state.as_str()),
                    Value::Integer(now),
                    due.map_or(Value::Null, Value::Integer),
                ],
            )
            .await?;
        if kept > 0
            && let Some(step) = step
        {
            self.care_step(&of.thread_id, step).await?;
        }
        Ok(kept > 0)
    }

    async fn care_step(&self, thread: &ThreadId, step: &CareStep) -> Result<()> {
        self.exec(
            "INSERT INTO orch_care_steps (thread_id, at, did, said) VALUES (?1, ?2, ?3, ?4)",
            vec![
                s(thread.as_str()),
                Value::Integer(step.at),
                s(&step.did),
                s(&step.said),
            ],
        )
        .await?;
        Ok(())
    }

    /// Finished ones whose work was not out, to look at again by `now`.
    pub async fn care_left(&self, now: Millis) -> Result<Vec<CareRecord>> {
        self.rows(
            &format!("SELECT {COLS} FROM orch_care c WHERE c.state = 'done' AND c.due_at <= ?1"),
            vec![Value::Integer(now)],
            read_row,
        )
        .await
    }

    /// Look at the finished `of` again at `due`; `None`: its work is out.
    pub async fn care_left_until(&self, of: &CareRecord, due: Option<Millis>) -> Result<()> {
        self.exec(
            "UPDATE orch_care SET due_at = ?3 \
             WHERE thread_id = ?1 AND since = ?2 AND state = 'done'",
            vec![
                s(of.thread_id.as_str()),
                Value::Integer(of.since),
                due.map_or(Value::Null, Value::Integer),
            ],
        )
        .await?;
        Ok(())
    }

    pub async fn care_for_owner(
        &self,
        owner: &ProfileOwner,
    ) -> Result<HashMap<String, CareRecord>> {
        let rows = self
            .rows(
                &format!(
                    "SELECT {COLS} FROM orch_care c \
                     JOIN orch_threads t ON t.thread_id = c.thread_id \
                     WHERE t.tenant_id = ?1 AND t.user_id = ?2"
                ),
                vec![s(owner.tenant_id.as_str()), s(owner.user_id.as_str())],
                read_row,
            )
            .await?;
        Ok(rows
            .into_iter()
            .map(|row| (row.thread_id.to_string(), row))
            .collect())
    }

    /// What she decided on `seen` in the round `of`. `false`, and nothing
    /// written, when the person wrote or took it back meanwhile: what she
    /// decided is not done then.
    pub async fn care_decided(
        &self,
        of: &CareRecord,
        seen: &str,
        state: CareState,
        due_at: Option<Millis>,
        step: &CareStep,
    ) -> Result<bool> {
        let note = match state {
            CareState::Looking => None,
            _ => Some(step.said.as_str()),
        };
        let kept = self
            .exec(
                "UPDATE orch_care SET state = ?3, seen = ?4, due_at = ?5, note = ?6, \
                   updated_at = ?7 \
                 WHERE thread_id = ?1 AND since = ?2 AND state = 'looking'",
                vec![
                    s(of.thread_id.as_str()),
                    Value::Integer(of.since),
                    s(state.as_str()),
                    s(seen),
                    due_at.map_or(Value::Null, Value::Integer),
                    note.map_or(Value::Null, s),
                    Value::Integer(step.at),
                ],
            )
            .await?;
        if kept == 0 {
            return Ok(false);
        }
        self.care_step(&of.thread_id, step).await?;
        Ok(true)
    }

    /// Whether `thread` made `branch` by itself: its last commit, at second
    /// `at`, was made in a turn of the thread or of a helper of its, and ZLO
    /// gave the branch to no other thread.
    async fn made_branch(&self, thread: &ThreadId, branch: &str, at: i64) -> Result<bool> {
        let made = self
            .row(
                "SELECT 1 FROM orch_turns t WHERE (t.thread_id = ?1 OR t.thread_id IN \
                   (SELECT child_thread FROM orch_tasks WHERE root_thread = ?1)) \
                 AND ?3 BETWEEN t.started_at / 1000 AND t.ended_at / 1000 + 1 \
                 AND NOT EXISTS (SELECT 1 FROM orch_worktrees w \
                   WHERE w.branch = ?2 AND w.thread_id <> ?1) LIMIT 1",
                vec![s(thread.as_str()), s(branch), Value::Integer(at)],
                |r| Cols::new(r).int(),
            )
            .await?;
        Ok(made.is_some())
    }

    /// What she did in this round, the oldest first.
    pub async fn care_steps(&self, of: &CareRecord) -> Result<Vec<CareStep>> {
        self.rows(
            "SELECT at, did, said FROM orch_care_steps WHERE thread_id = ?1 AND at >= ?2 \
             ORDER BY at, rowid",
            vec![s(of.thread_id.as_str()), Value::Integer(of.since)],
            |r| {
                let mut c = Cols::new(r);
                Ok(CareStep {
                    at: c.int()?,
                    did: c.text()?,
                    said: c.text()?,
                })
            },
        )
        .await
    }
}

/// How far the work of a thread is out, as git on this computer knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landing {
    /// What all worktrees of one repository share.
    pub repo: PathBuf,
    /// The folder looked at.
    pub folder: PathBuf,
    pub branch: Option<String>,
    /// The branch it has to end up on, as the remote has it (`origin/main`),
    /// or the local one of a repository without a remote.
    pub main: String,
    pub remote: bool,
    /// The folder is this thread's own worktree, or `branch` one that it made
    /// by itself with git.
    pub own_worktree: bool,
    pub uncommitted: usize,
    /// Commits here that `main` does not have.
    pub ahead: u64,
    /// Other branches with commits `main` lacks, the latest first.
    pub elsewhere: Vec<String>,
}

const ELSEWHERE_MAX: usize = 8;
const SMALL: usize = 64 * 1024;

impl Engine {
    /// `None` where there is no repository to land anything in.
    pub async fn landing(&self, thread: &ThreadRecord) -> Result<Option<Landing>> {
        let repo = match self.thread_repo(thread).await {
            Ok(repo) => repo,
            Err(error)
                if matches!(
                    error.code(),
                    "git_unavailable" | "no_repository" | "not_a_git_repository"
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let (git, dir) = (&repo.git, repo.root.as_path());
        let named = git
            .default_branch(dir)
            .await?
            .map_or_else(|| "main".to_string(), |(name, _)| name);
        let there = format!("origin/{named}");
        let known = |rev: String| async move {
            let args = ["rev-parse", "-q", "--verify", rev.as_str()];
            git.capture(dir, &args, SMALL)
                .await
                .map(|out| out.success())
        };
        let remote = known(format!("refs/remotes/{there}")).await?;
        if !remote && !known(format!("refs/heads/{named}")).await? {
            return Ok(None);
        }
        let main = if remote { there } else { named.clone() };
        let head = git.symbolic_head(dir).await?;
        let branch = head.and_then(|h| h.strip_prefix("refs/heads/").map(str::to_string));
        let since = format!("--no-merged={main}");
        let list = [
            "for-each-ref",
            since.as_str(),
            "--sort=-committerdate",
            "--count=20",
            "--format=%(committerdate:unix) %(refname:short) %(worktreepath)",
            "refs/heads",
        ];
        let listed = git.capture(dir, &list, SMALL).await?;
        let text = listed.text();
        // Only what was worked on since this project began.
        let fresh: Vec<(Millis, &str, &str)> = text
            .lines()
            .filter_map(|line| {
                let (at, rest) = line.trim().split_once(' ')?;
                let (name, folder) = rest.split_once(' ').unwrap_or((rest, ""));
                let at = at.parse::<i64>().ok()?;
                let others = branch.as_deref() != Some(name);
                (at >= thread.created_at / 1000 && others).then_some((at, name, folder))
            })
            .collect();
        let mut own_worktree = self.store().worktree(&thread.thread_id).await?.is_some();
        let (mut folder, mut branch, mut head) = (dir.to_path_buf(), branch, "HEAD".to_string());
        // One that works in a shared folder may have made itself a branch.
        if !own_worktree {
            for (at, name, place) in &fresh {
                if self
                    .store()
                    .made_branch(&thread.thread_id, name, *at)
                    .await?
                {
                    own_worktree = true;
                    head = format!("refs/heads/{name}");
                    branch = Some(name.to_string());
                    let place = Path::new(place);
                    if place.is_dir() {
                        folder = place.to_path_buf();
                    }
                    break;
                }
            }
        }
        // A branch without a folder has nothing uncommitted of its own.
        let uncommitted = match own_worktree && folder == dir && head != "HEAD" {
            true => 0,
            false => git.dirty_files(&folder).await?.len(),
        };
        let elsewhere = fresh
            .iter()
            .filter(|(_, name, _)| branch.as_deref() != Some(name))
            .map(|(_, name, _)| name.to_string())
            .take(ELSEWHERE_MAX)
            .collect();
        let args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
        let shared = git.capture(dir, &args, SMALL).await?;
        Ok(Some(Landing {
            repo: PathBuf::from(shared.text().trim()),
            folder,
            uncommitted,
            ahead: git.count(dir, &main, &head).await?,
            own_worktree,
            branch,
            main,
            remote,
            elsewhere,
        }))
    }
}

/// A build that a push to the main branch started, as the host of the repository tells it. A
/// computer's background service may not have the folders `gh` is in.
const RUNS: &str = "PATH=\"$PATH:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin\" \
    gh run list --event push --limit 20 --json status,headBranch \
    --jq '.[] | select(.status != \"completed\") | .headBranch'";

impl Engine {
    /// Whether something that a push to `main` started still builds. `None`:
    /// it cannot be seen here (no `gh`, not signed in, another host).
    pub async fn main_is_building(&self, folder: &Path, main: &str) -> Option<bool> {
        let runner = Arc::clone(&self.worktree_host.get()?.runner);
        let command = HostCommand {
            line: RUNS.to_string(),
            workdir: folder.to_path_buf(),
            timeout: Duration::from_secs(20),
        };
        let out = match runner.run(command).await {
            Ok(out) if out.success() => out.output,
            Ok(out) => {
                tracing::debug!(exit = out.exit_code, "builds of a repository not read");
                return None; // silent-ok: whoever pushes is told to look
            }
            Err(error) => {
                tracing::debug!(%error, "builds of a repository not read");
                return None; // silent-ok: whoever pushes is told to look
            }
        };
        let main = main.strip_prefix("origin/").unwrap_or(main);
        Some(out.lines().any(|branch| branch.trim() == main))
    }

    /// What will wake `thread` by itself: its automations that are on, each
    /// with when it runs next.
    pub async fn wakes_itself(&self, thread: &ThreadId) -> Result<Vec<(String, Option<Millis>)>> {
        self.store()
            .rows(
                "SELECT title, next_run_at FROM orch_schedules WHERE thread_id = ?1 \
                 AND enabled = 1 AND (new_thread = 0 OR script IS NOT NULL) ORDER BY next_run_at",
                vec![s(thread.as_str())],
                |r| {
                    let mut c = Cols::new(r);
                    Ok((c.text()?, c.oint()?))
                },
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo_tests::{GIT, fixture, sh};
    use crate::tests::{harness, tid};

    /// The person's answer to a helper counts for its project, and only for
    /// one she had given back.
    #[tokio::test]
    async fn an_answer_takes_back_only_what_was_handed_back() {
        let h = harness().await;
        let store = h.engine.store();
        let (root, child) = (tid("root"), tid("child"));
        store
            .exec(
                "INSERT INTO orch_tasks (id, parent_thread, child_thread, root_thread, depth, \
                   title, role, runtime_id, prompt, status, created_at) \
                 VALUES ('t', 'root', 'child', 'root', 1, 't', 'general', 'r', 'p', 'running', 1)",
                vec![],
            )
            .await
            .unwrap();
        let step = CareStep {
            at: 2,
            did: "person".into(),
            said: "Sign in.".into(),
        };
        for (state, after) in [
            (CareState::HandedBack, CareState::Looking),
            (CareState::Done, CareState::Done),
        ] {
            store.care_begin(&root, 1).await.unwrap();
            let care = store.care(&root).await.unwrap().unwrap();
            let decided = store.care_decided(&care, "stop", state, None, &step);
            assert!(decided.await.unwrap());
            store.care_answered(&child, 3).await.unwrap();
            let care = store.care(&root).await.unwrap().unwrap();
            assert_eq!(care.state, after);
            assert_eq!(care.note.is_none(), after == CareState::Looking);
        }
    }

    #[test]
    fn a_decision_is_read_or_nothing_is_done() {
        let read = |raw: &str| read_verdict(raw);
        assert_eq!(
            read("Do: tell\nSay: Commit your files.\nThen merge and push once."),
            Some(Verdict::Tell(
                "Commit your files.\nThen merge and push once.".into()
            ))
        );
        assert_eq!(
            read("Thinking about it.\n**Do:** Answer.\n**Say:** Seedlings"),
            Some(Verdict::Answer("Seedlings".into()))
        );
        assert_eq!(
            read("Do: ship\nSay: Fixed and tested."),
            Some(Verdict::Ship("Fixed and tested.".into()))
        );
        assert_eq!(
            read("do: DONE\nsay: Out."),
            Some(Verdict::Done("Out.".into()))
        );
        for nothing in [
            "",
            "I would push it.",
            "Do: tell",
            "Do: tell\nSay:",
            "Do: approve\nSay: yes",
            "é",
        ] {
            assert_eq!(read(nothing), None, "{nothing:?}");
        }
    }

    #[tokio::test]
    async fn what_was_decided_before_the_person_spoke_is_not_done() {
        let h = harness().await;
        let store = h.engine.store();
        let thread = tid("fix");
        let step = |at| CareStep {
            at,
            did: "tell".into(),
            said: "Go on.".into(),
        };
        store.care_begin(&thread, 100).await.unwrap();
        let first = store.care(&thread).await.unwrap().unwrap();
        // They wrote while she was thinking.
        store.care_again(&thread, 200).await.unwrap();
        let looking = CareState::Looking;
        assert!(
            !store
                .care_decided(&first, "turn:1", looking, None, &step(210))
                .await
                .unwrap()
        );
        let now = store.care(&thread).await.unwrap().unwrap();
        assert!(
            store
                .care_decided(&now, "turn:1", looking, None, &step(220))
                .await
                .unwrap()
        );
        assert_eq!(store.care_steps(&now).await.unwrap(), [step(220)]);
        // Finished, and another word from them opens it again.
        let now = store.care(&thread).await.unwrap().unwrap();
        let done = CareState::Done;
        assert!(
            store
                .care_decided(&now, "turn:2", done, None, &step(230))
                .await
                .unwrap()
        );
        assert!(store.care_open().await.unwrap().is_empty());
        store.care_again(&thread, 300).await.unwrap();
        assert_eq!(store.care_open().await.unwrap().len(), 1);
        // Taken back, it stays theirs whatever they write.
        store.care_end(&thread, 400).await.unwrap();
        store.care_again(&thread, 500).await.unwrap();
        let theirs = store.care(&thread).await.unwrap().unwrap();
        assert_eq!(theirs.state, CareState::TakenBack);
    }

    /// Work is out once the remote's main branch has it, wherever it was made.
    #[tokio::test]
    async fn git_says_how_far_the_work_is_out() {
        let f = fixture(false).await;
        let at = || async { f.engine.landing(&f.thread).await.unwrap().unwrap() };
        assert!(!at().await.remote, "merged is all there is to do");
        let commit = format!("{GIT} commit -qam more");
        sh(&f.repo, "git init -q --bare ../origin.git");
        sh(
            &f.repo,
            "git remote add origin ../origin.git && git push -q origin main",
        );
        sh(&f.repo, "git checkout -qb fix && echo two > a.txt");
        let now = at().await;
        assert_eq!(
            (now.main.as_str(), now.branch.as_deref()),
            ("origin/main", Some("fix"))
        );
        assert_eq!((now.uncommitted, now.ahead), (1, 0));
        sh(&f.repo, &commit);
        assert_eq!((at().await.uncommitted, at().await.ahead), (0, 1));
        // Merged and not pushed is not out.
        sh(&f.repo, "git checkout -q main && git merge -q fix");
        let now = at().await;
        assert_eq!((now.ahead, now.elsewhere), (1, vec!["fix".to_string()]));
        sh(&f.repo, "git push -q origin main");
        let now = at().await;
        assert_eq!((now.ahead, now.uncommitted, now.elsewhere.len()), (0, 0, 0));
    }
}
