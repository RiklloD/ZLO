//! A project the person started and left, up to where it is finished.

use std::collections::VecDeque;

use ironclaw_orchestrator::care::CareState;
use ironclaw_product_contracts::surface::ProductSurfaceStreamResponse;
use ironclaw_product_contracts::task_models::{TASK_COMPLETE_COMMAND_ID, TaskCompletionRequest};

use super::super::care::Keeper;
use super::own_work_tests::{COMMIT, sh, studio};
use super::*;

/// The surface with a model that decides as written down, one after the
/// other; nothing written down is no answer.
pub(super) struct Deciding {
    inner: Arc<dyn ProductSurface>,
    says: Mutex<VecDeque<&'static str>>,
    pub(super) asked: Mutex<Vec<TaskCompletionRequest>>,
}

#[async_trait]
impl ironclaw_product_contracts::surface::ProductSurfaceDouble for Deciding {
    async fn invoke(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        if request.operation_id.as_str() != TASK_COMPLETE_COMMAND_ID {
            return self.inner.invoke(caller, request).await;
        }
        let ask = serde_json::from_value(request.input).unwrap();
        self.asked.lock().unwrap().push(ask);
        let text = self.says.lock().unwrap().pop_front();
        Ok(ProductSurfaceInvokeResponse {
            output: json!({ "text": text }),
        })
    }

    async fn query(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        self.inner.query(caller, request).await
    }

    async fn stream_events(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        self.inner.stream_events(caller, request).await
    }
}

pub(super) fn keeper(here: &House, says: &[&'static str]) -> (Keeper, Arc<Deciding>) {
    let model = Arc::new(Deciding {
        inner: Arc::clone(&here.surface),
        says: Mutex::new(says.iter().copied().collect()),
        asked: Mutex::default(),
    });
    let surface: Arc<dyn ProductSurface> = model.clone();
    let mut keeper = Keeper::new(&here.engine, &surface, None);
    keeper.quiet = 0;
    (keeper, model)
}

impl House {
    /// The person writes `words` in `id`.
    async fn writes(&self, id: &str, words: &str) {
        let words = json!({"thread_id": id, "content": words, "client_action_id": words});
        self.invoke(SUBMIT_TURN_COMMAND_ID, words).await;
    }

    async fn care(&self, id: &str) -> Option<CareState> {
        let care = self.engine.store().care(&tid(id)).await.unwrap();
        care.map(|c| c.state)
    }

    /// What Nova left in the queue of `id`, taken out.
    async fn told(&self, id: &str) -> Vec<String> {
        let store = self.engine.store();
        let queue = store.queue(&tid(id), false).await.unwrap();
        for item in &queue {
            assert_eq!(item.created_by, ironclaw_orchestrator::model::Author::Agent);
            self.engine.queue_remove(&tid(id), &item.id).await.unwrap();
        }
        queue.into_iter().map(|item| item.text).collect()
    }

    async fn at(&self, id: &str) -> MapProject {
        let map = self.map().await;
        let all = map.profiles.into_iter().flat_map(|p| p.projects);
        all.into_iter().find(|p| p.project_id == id).unwrap()
    }
}

/// Started by the person, it is Nova's until it is finished, and they hear
/// of it once.
#[tokio::test]
async fn a_project_the_person_starts_is_seen_through_by_nova() {
    let here = house().await;
    here.profile("lab", "Lab", |_| {}).await;
    here.project(FLATS, "lab", "Fix the parser").await;
    here.writes(FLATS, "Fix the parser").await;
    assert_eq!(here.care(FLATS).await, Some(CareState::Looking));
    let (keeper, model) = keeper(
        &here,
        &[
            "Do: tell\nSay: Commit it, merge it and push once.",
            "Do: done\nSay: The parser skips empty lines now, and it is out.",
        ],
    );

    // While it works, nobody is asked anything.
    here.works(FLATS).await;
    keeper.pass().await;
    assert!(model.asked.lock().unwrap().is_empty());

    here.finished(FLATS, "Fixed. Shall I commit?").await;
    // Between two turns it is no result for the person.
    let between = here.at(FLATS).await;
    assert_eq!(between.state, MapProjectState::Open);
    assert_eq!(between.nova.unwrap().state, NovaCareState::Looking);
    keeper.pass().await;
    let told = here.told(FLATS).await;
    assert_eq!(told.len(), 1);
    assert!(told[0].starts_with("From Nova") && told[0].ends_with("push once."));
    let prompt = model.asked.lock().unwrap()[0].prompt.clone();
    assert!(
        prompt.contains("<the_person_said>\nCompare them"),
        "{prompt}"
    );
    assert!(prompt.contains("‹/report›"), "{prompt}");
    // One stop, one word.
    keeper.pass().await;
    assert!(here.told(FLATS).await.is_empty());

    here.finished(FLATS, "Merged and pushed.").await;
    keeper.pass().await;
    let prompt = model.asked.lock().unwrap()[1].prompt.clone();
    assert!(prompt.contains("- tell: Commit it, merge it and push once."));
    let out = here.at(FLATS).await;
    assert_eq!(out.state, MapProjectState::CompleteUnread);
    let said = "The parser skips empty lines now, and it is out.";
    assert_eq!(out.outcome.as_deref(), Some(said));
    assert!(here.told(FLATS).await.is_empty());

    // Another word from them, and it is hers again.
    here.writes(FLATS, "And tabs too").await;
    assert_eq!(here.care(FLATS).await, Some(CareState::Looking));
}

/// Claude, Codex and the like have a session before the first word: such a
/// project is Nova's as any other, until the person takes it back.
#[tokio::test]
async fn a_project_on_an_agent_program_is_novas_from_the_first_word() {
    let here = house().await;
    here.profile("lab", "Lab", |_| {}).await;
    here.project(FLATS, "lab", "Fix the parser").await;
    let store = here.engine.store();
    let runtime = store.thread(&tid(FLATS)).await.unwrap().unwrap().runtime_id;
    store
        .set_thread_runtime(&tid(FLATS), &runtime, None, None, Some("session-1"))
        .await
        .unwrap();
    here.writes(FLATS, "Fix the parser").await;
    assert_eq!(here.care(FLATS).await, Some(CareState::Looking));
    let nova = here.at(FLATS).await.nova.unwrap();
    assert_eq!(nova.state, NovaCareState::Looking, "what the button reads");

    let back = json!({"action": "leave_to_person", "projects": [FLATS]});
    here.said(MISSION_TIDY_TOOL, back).await;
    here.writes(FLATS, "I do it myself").await;
    assert_eq!(here.care(FLATS).await, Some(CareState::TakenBack));
    assert!(here.at(FLATS).await.nova.is_none());
}

/// Read is what came after her last word, and finished is what is on the main
/// branch: until both are so, a project does not settle by itself.
#[tokio::test]
async fn finished_work_waits_until_it_is_read_and_out() {
    let (here, _, _, repo) = studio().await;
    sh(
        &repo,
        "git init -q --bare ../origin.git && git remote add origin ../origin.git \
         && git push -q origin main && echo two > a.txt",
    );
    sh(&repo, COMMIT);
    let folder = repo.to_string_lossy().into_owned();
    here.profile("lab", "Lab", |s| s.working_folder = Some(folder))
        .await;
    here.project(FLATS, "lab", "Fix the parser").await;
    here.writes(FLATS, "Fix the parser").await;
    let store = here.engine.store();
    let owner = ProfileOwner::from(&scope());
    here.finished(FLATS, "Fixed.").await;
    here.changed(FLATS, false).await;

    let done = "Do: done\nSay: The parser is fixed.";
    let (keeper, _model) = keeper(&here, &[done, done]);
    keeper.pass().await;
    assert_eq!(here.told(FLATS).await.len(), 1, "asked to bring it out");
    here.finished(FLATS, "It stays on my branch.").await;
    here.changed(FLATS, false).await;
    // The person looked before she says it is finished.
    let read = now_ms() - 200_000;
    let visit = InboxAction::Visit;
    store
        .inbox_mark(&owner, &tid(FLATS), visit, None, read)
        .await
        .unwrap();
    keeper.pass().await;
    let at = here.at(FLATS).await;
    let nova = at.nova.unwrap();
    assert_eq!(nova.state, NovaCareState::Done);
    assert!(nova.left, "not on the main branch");
    assert_eq!(at.state, MapProjectState::CompleteUnread);

    // Somebody else brings it out: found by itself, when it is looked at again.
    sh(&repo, "git push -q origin main");
    let care = store.care(&tid(FLATS)).await.unwrap().unwrap();
    store.care_left_until(&care, Some(1)).await.unwrap();
    keeper.pass().await;
    assert!(!here.at(FLATS).await.nova.unwrap().left);
    here.mark(FLATS, InboxAction::Visit).await;
    assert_eq!(here.at(FLATS).await.state, MapProjectState::CompleteRead);
}

/// An agent told to keep out of the shared folder makes a worktree with git by
/// itself. What it committed there is its work: it goes out, and is not called
/// finished because the folder it was started in has nothing.
#[tokio::test]
async fn a_branch_it_made_by_itself_goes_out_too() {
    let (here, _, _, repo) = studio().await;
    sh(
        &repo,
        "git init -q --bare ../origin.git && git remote add origin \"$PWD/../origin.git\" \
         && git push -q origin main && git worktree add -q -b fix/parser ../by-hand \
         && echo two > ../by-hand/a.txt",
    );
    let by_hand = repo.parent().unwrap().join("by-hand");
    sh(&by_hand, COMMIT);
    let folder = repo.to_string_lossy().into_owned();
    here.profile("lab", "Lab", |s| s.working_folder = Some(folder))
        .await;
    here.project(FLATS, "lab", "Fix the parser").await;
    here.writes(FLATS, "Fix the parser").await;
    here.finished(FLATS, "Fixed on a branch, not pushed.").await;

    let (keeper, model) = keeper(
        &here,
        &[
            "Do: ship\nSay: The parser is fixed.",
            "Do: done\nSay: The parser is fixed, and out.",
        ],
    );
    keeper.pass().await;
    let prompt = model.asked.lock().unwrap()[0].prompt.clone();
    assert!(
        prompt.contains("on fix/parser: 0 uncommitted files, 1 commits"),
        "{prompt}"
    );
    let told = here.told(FLATS).await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("It is your turn"), "{told:?}");
    assert_eq!(here.care(FLATS).await, Some(CareState::Looking));

    sh(
        &repo,
        "git merge -q --no-edit fix/parser && git push -q origin main",
    );
    here.finished(FLATS, "Merged and pushed.").await;
    keeper.pass().await;
    assert_eq!(here.care(FLATS).await, Some(CareState::Done));
    assert!(!here.at(FLATS).await.nova.unwrap().left);
}

/// What it asks is hers to answer and no decision of the person's; a
/// permission stays theirs.
#[tokio::test]
async fn nova_answers_its_questions_and_no_permission() {
    let here = house().await;
    here.profile("lab", "Lab", |_| {}).await;
    here.project(FLATS, "lab", "The poster").await;
    here.writes(FLATS, "Make the poster").await;
    here.works(FLATS).await;
    let store = here.engine.store();
    let form = json!({"question_form": {"fields": [{
        "id": "q1", "label": "Merge it now?", "required": true,
        "kind": {"type": "choice", "allow_other": true,
                 "options": [{"label": "Merge", "recommended": true}, {"label": "Leave it"}]},
    }]}});
    let row = CliApprovalRecord {
        gate_ref: "gate:question-1".into(),
        thread_id: tid(FLATS),
        run_id: "run-1".into(),
        tool_name: "ask_user".into(),
        body: Some(form.to_string()),
        requested_at: now_ms(),
        decision: None,
        reason: None,
        decided_at: None,
    };
    store.cli_approval_opened(&row).await.unwrap();
    assert!(here.map().await.attention.is_empty(), "hers first");
    let (keeper, model) = keeper(&here, &["Do: answer\nSay: Merge"]);
    keeper.pass().await;
    let prompt = model.asked.lock().unwrap()[0].prompt.clone();
    assert!(prompt.contains("- Merge (recommended)"), "{prompt}");
    let sent = here.asked(RESOLVE_GATE_COMMAND_ID).pop().unwrap();
    assert_eq!(sent["answer"]["values"]["q1"], json!(["Merge"]));
    let owner = ProfileOwner::from(&scope());
    let decided = store.decisions(&owner, None, 0, 9).await.unwrap();
    assert_eq!(decided, [], "not the person's word");

    // It asks for a permission: she is not asked, and they see it.
    let closed = ironclaw_orchestrator::cli_approvals::CliApprovalDecision::Allowed;
    store
        .cli_approval_closed("gate:question-1", closed, None, now_ms())
        .await
        .unwrap();
    here.waits(FLATS, "rm -r build").await;
    keeper.pass().await;
    assert_eq!(model.asked.lock().unwrap().len(), 1);
    assert_eq!(here.map().await.attention.len(), 1);
}

/// She gives a question back that only the person can answer. Their answer is
/// all it takes: the project waits on them no longer, though they wrote nothing
/// in its thread.
#[tokio::test]
async fn an_answered_question_no_longer_waits_on_the_person() {
    let here = house().await;
    here.profile("lab", "Lab", |_| {}).await;
    here.project(FLATS, "lab", "The course page").await;
    here.writes(FLATS, "Read the comments").await;
    here.works(FLATS).await;
    let store = here.engine.store();
    let form = json!({"question_form": {"fields": [{
        "id": "q1", "label": "Can you sign in?", "required": true,
        "kind": {"type": "choice", "options": [{"label": "Signed in"}, {"label": "Later"}]},
    }]}});
    let row = CliApprovalRecord {
        gate_ref: "gate:question-1".into(),
        thread_id: tid(FLATS),
        run_id: "run-1".into(),
        tool_name: "ask_user".into(),
        body: Some(form.to_string()),
        requested_at: now_ms(),
        decision: None,
        reason: None,
        decided_at: None,
    };
    store.cli_approval_opened(&row).await.unwrap();
    let (keeper, _model) = keeper(&here, &["Do: person\nSay: Sign in to the course page."]);
    keeper.pass().await;
    assert_eq!(here.care(FLATS).await, Some(CareState::HandedBack));
    assert_eq!(here.map().await.attention[0].question, "Can you sign in?");

    let answer = |action: &str| {
        json!({
            "thread_id": FLATS, "run_id": "run-1", "gate_ref": "gate:question-1",
            "resolution": "answered", "client_action_id": action,
            "answer": {"values": {"q1": ["Signed in"]}},
        })
    };
    // Nova's own action is no word of theirs.
    here.invoke(RESOLVE_GATE_COMMAND_ID, answer("nova-care-1"))
        .await;
    assert_eq!(here.care(FLATS).await, Some(CareState::HandedBack));
    here.invoke(RESOLVE_GATE_COMMAND_ID, answer("press-1"))
        .await;
    let closed = ironclaw_orchestrator::cli_approvals::CliApprovalDecision::Allowed;
    store
        .cli_approval_closed("gate:question-1", closed, None, now_ms())
        .await
        .unwrap();
    let waits = here.map().await.attention;
    assert!(waits.is_empty(), "{:?}", waits[0].question);
    assert_eq!(here.care(FLATS).await, Some(CareState::Looking));
}

/// What is left for the person to do outside waits until they read it; what
/// she asks them waits for their answer, read or not.
#[tokio::test]
async fn what_is_left_to_do_waits_until_it_is_read() {
    let here = house().await;
    here.profile("lab", "Lab", |_| {}).await;
    for (id, says, waits) in [
        (FLATS, "Do: person\nSay: Upload the PDF to Canvas.", false),
        (SLIDES, "Do: person\nSay: It costs 40 francs. Buy it?", true),
    ] {
        here.project(id, "lab", "The proposal").await;
        here.writes(id, "Revise the proposal").await;
        here.finished(id, "It is revised.").await;
        // Read before she wrote: her word is still new.
        let owner = ProfileOwner::from(&scope());
        let before = now_ms() - 200_000;
        let store = here.engine.store();
        let (thread, visit) = (tid(id), InboxAction::Visit);
        let read = store.inbox_mark(&owner, &thread, visit, None, before);
        read.await.unwrap();
        let (keeper, _model) = keeper(&here, &[says]);
        keeper.pass().await;
        let waiting = |map: MissionMap| map.attention.iter().any(|a| a.thread_id == id);
        assert!(waiting(here.map().await));
        here.mark(id, InboxAction::Visit).await;
        assert_eq!(waiting(here.map().await), waits);
        assert_eq!(here.care(id).await, Some(CareState::HandedBack));
        if !waits {
            assert_eq!(here.at(id).await.state, MapProjectState::CompleteRead);
        }
    }
}

/// What only the person can do comes to them, and so does a project no model
/// answers for.
#[tokio::test]
async fn what_only_the_person_can_do_comes_back_to_them() {
    let here = house().await;
    here.profile("lab", "Lab", |_| {}).await;
    for (id, says) in [
        (
            FLATS,
            Some("Do: person\nSay: The domain costs 40 francs a year. Buy it?"),
        ),
        (SLIDES, None),
    ] {
        here.project(id, "lab", "The site").await;
        here.writes(id, "Put the site online").await;
        here.finished(id, "It needs a domain.").await;
        let (keeper, _model) = keeper(&here, says.as_slice());
        for _ in 0..4 {
            keeper.pass().await;
        }
        assert_eq!(here.care(id).await, Some(CareState::HandedBack));
        assert!(here.told(id).await.is_empty());
        let map = here.map().await;
        let mine = map.attention.iter().find(|a| a.thread_id == id).unwrap();
        assert_eq!(mine.kind, AttentionKind::Question);
        let word = if says.is_some() { "40 francs" } else { "model" };
        assert!(mine.question.contains(word), "{}", mine.question);
        // Told to Nova, it goes to the project as their word.
        let tell = json!({"project": id, "message": "Yes, buy it"});
        here.said(MISSION_TELL_TOOL, tell).await;
        assert_eq!(here.care(id).await, Some(CareState::Looking));
        assert!(here.map().await.attention.iter().all(|a| a.thread_id != id));
        here.mark(id, InboxAction::Settle).await;
        keeper.pass().await;
        assert_eq!(here.care(id).await, Some(CareState::TakenBack));
    }
}

/// Left alone: a profile kept from her or managed by hand, work from before,
/// what the person took back, and what they stopped.
#[tokio::test]
async fn what_is_not_left_to_nova_she_leaves_alone() {
    let here = house().await;
    here.profile("diary", "Diary", |s| s.private_to_nova = true)
        .await;
    here.profile("hand", "By hand", |s| s.managed_by_hand = true)
        .await;
    here.profile("lab", "Lab", |_| {}).await;
    for (id, profile) in [(THESIS, "diary"), (SLIDES, "hand"), (OLD, "lab")] {
        here.project(id, profile, "Something").await;
        if id == OLD {
            here.finished(id, "Long ago.").await;
        }
        here.writes(id, "Go").await;
        assert_eq!(here.care(id).await, None, "{profile}");
    }

    let (keeper, model) = keeper(&here, &["Do: tell\nSay: Go on."]);
    // Asked to, she takes one on, and gives it back.
    let tidy = |action: &str| json!({"action": action, "projects": [OLD]});
    here.said(MISSION_TIDY_TOOL, tidy("look_after")).await;
    assert_eq!(here.care(OLD).await, Some(CareState::Looking));
    let store = here.engine.store();
    let stopped = ironclaw_orchestrator::model::HoldReason::Stopped;
    store.set_hold(&tid(OLD), Some(stopped)).await.unwrap();
    keeper.pass().await;
    assert!(model.asked.lock().unwrap().is_empty(), "stopped is stopped");
    store.set_hold(&tid(OLD), None).await.unwrap();
    here.said(MISSION_TIDY_TOOL, tidy("leave_to_person")).await;
    keeper.pass().await;
    here.writes(OLD, "I do it myself").await;
    assert_eq!(here.care(OLD).await, Some(CareState::TakenBack));
    assert!(model.asked.lock().unwrap().is_empty());
}
