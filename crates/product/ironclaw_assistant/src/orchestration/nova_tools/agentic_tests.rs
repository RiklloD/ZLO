//! Nova sees to things without being asked: finished work goes out in line,
//! nothing waits for what is gone, and she does what she said she would.

use ironclaw_orchestrator::care::CareState;
use ironclaw_orchestrator::promises::Once;
use ironclaw_orchestrator::runtime::{TurnEventSink, TurnOutcome};

use super::care::keeper;
use super::own_work_tests::{COMMIT, sh, studio};
use super::*;

const AS_TESTER: &str = "git -c user.name=t -c user.email=t@example.com";

impl House {
    /// Nova starts `goal` in the repository; its agent commits `file` and is
    /// done. Its id and folder.
    async fn built(
        &self,
        agent: &super::own_work_tests::Agent,
        goal: &str,
        file: &str,
    ) -> (String, std::path::PathBuf) {
        let start = json!({"profile": "code", "goal": goal,
            "prompt": "Make it fast. Do not push."});
        self.said(MISSION_START_TOOL, start).await;
        let folder = agent.last().work_dir.unwrap();
        std::fs::write(folder.join(file), "two\n").unwrap();
        sh(&folder, COMMIT);
        let map = self.map().await;
        let mut all = map.profiles.iter().flat_map(|p| &p.projects);
        let id = all.find(|p| p.title == goal).unwrap().project_id.clone();
        self.ends(&id).await;
        (id, folder)
    }

    async fn ends(&self, id: &str) {
        let store = self.engine.store();
        let run = store.thread(&tid(id)).await.unwrap().unwrap().active_run_id;
        self.engine
            .turn_finished(&tid(id), run, TurnOutcome::completed(None), now_ms())
            .await;
    }

    async fn stands(&self, id: &str) -> CareState {
        let care = self.engine.store().care(&tid(id)).await.unwrap();
        care.unwrap().state
    }

    async fn left_for(&self, id: &str) -> Vec<String> {
        let queue = self.engine.store().queue(&tid(id), false).await.unwrap();
        for item in &queue {
            self.engine.queue_remove(&tid(id), &item.id).await.unwrap();
        }
        queue.into_iter().map(|item| item.text).collect()
    }
}

/// Two projects are finished: one of them brings out both, once, and nobody
/// is asked.
#[tokio::test]
async fn finished_work_goes_out_together_one_push_at_a_time() {
    let (here, agent, _, repo) = studio().await;
    sh(
        &repo,
        "git init -q --bare ../origin.git && git remote add origin \"$PWD/../origin.git\" \
         && git push -q origin main",
    );
    let (first, at) = here.built(&agent, "Search is fast", "b.txt").await;
    let (second, beside) = here.built(&agent, "Search is pretty", "c.txt").await;
    let ship = "Do: ship\nSay: Search answers at once.";
    let (keeper, model) = keeper(&here, &[ship, ship, "Do: done\nSay: Both are out."]);
    keeper.pass().await;
    let prompt = model.asked.lock().unwrap()[0].prompt.clone();
    assert!(prompt.contains("Nothing of its own"), "{prompt}");

    // The one that waited longest goes, and takes the other along.
    let (goes, rides) = match here.stands(&first).await {
        CareState::Looking => ((&first, &at), (&second, &beside)),
        _ => ((&second, &beside), (&first, &at)),
    };
    assert_eq!(here.stands(goes.0).await, CareState::Looking);
    assert_eq!(here.stands(rides.0).await, CareState::Ready);
    let told = here.left_for(goes.0).await;
    assert_eq!(told.len(), 1, "{told:?}");
    let branch = sh(rides.1, "git branch --show-current");
    assert!(
        told[0].contains(&format!("- {branch}: Search answers at once.")),
        "{}",
        told[0]
    );
    assert!(here.left_for(rides.0).await.is_empty());
    // Until then it is no result, and does not fold away.
    let map = here.map().await;
    let mut all = map.profiles.iter().flat_map(|p| &p.projects);
    let waits = all.find(|p| p.project_id == *rides.0).unwrap();
    assert_eq!(waits.state, MapProjectState::Open);
    assert!(waits.nova.as_ref().unwrap().left);
    // While one is at it, nobody else is sent.
    keeper.pass().await;
    assert!(here.left_for(rides.0).await.is_empty());

    here.works(goes.0).await;
    sh(
        goes.1,
        &format!("{AS_TESTER} merge -q --no-ff -m in '{branch}' && git push -q origin HEAD:main"),
    );
    here.ends(goes.0).await;
    keeper.pass().await;
    assert_eq!(here.stands(goes.0).await, CareState::Done);
    keeper.pass().await;
    assert_eq!(
        here.stands(rides.0).await,
        CareState::Done,
        "found out by itself"
    );
}

/// An answer says that tests still run. ZLO knows that nothing does: the
/// project goes on instead of waiting, and only an automation is waited for.
#[tokio::test]
async fn nothing_waits_for_what_is_gone() {
    let here = house().await;
    here.profile("lab", "Lab", |_| {}).await;
    here.project(FLATS, "lab", "Fix the parser").await;
    let words = json!({"thread_id": FLATS, "content": "Fix it", "client_action_id": "a"});
    here.invoke(SUBMIT_TURN_COMMAND_ID, words).await;
    here.finished(FLATS, "The tests run in the background.")
        .await;
    let wait = "Do: wait\nSay: The tests still run.";
    let (keeper, _model) = keeper(&here, &[wait; 5]);
    for _ in 0..3 {
        keeper.pass().await;
        let told = here.left_for(FLATS).await;
        assert_eq!(told.len(), 1);
        assert!(told[0].contains("Nothing is running that you could wait for"));
        here.finished(FLATS, "They still run.").await;
    }
    // It leads nowhere: then it is the person's to look at.
    keeper.pass().await;
    assert_eq!(here.stands(FLATS).await, CareState::HandedBack);
}

/// She owes something for after an update. ZLO wakes her when it is in, and
/// she does it with no new message of the person's.
#[tokio::test]
async fn nova_does_what_she_promised_once_it_can_be_done() {
    let here = house().await;
    here.profile("luft", "Luft", |_| {}).await;
    let shift = json!({"action": "move", "profile": "luft", "garden": "games"});
    here.holds(json!([{"kind": "user", "content": "can you move Luft to the gaming garden?"}]));
    let promise = json!({"action": "promise", "what": "Move Luft to the Games garden",
        "once": "updated"});
    let said = here.said(MISSION_PROMISE_TOOL, promise.clone()).await;
    assert!(said.contains("[p-"), "{said}");
    let unasked = here.run(MISSION_PROMISE_TOOL, promise, true).await;
    assert_eq!(unasked.unwrap_err().code, "not_the_persons_message");
    let state = here.briefing(false).await;
    assert!(
        state.contains("Move Luft to the Games garden, once ZLO is updated"),
        "{state}"
    );

    // The same build still runs: nothing happens, and nothing is hers to do.
    here.engine.keep_novas_promises().await;
    assert!(here.left_for(here.nova.as_str()).await.is_empty());
    let early = here.run(MISSION_PROFILE_TOOL, shift.clone(), true).await;
    assert_eq!(early.unwrap_err().code, "not_the_persons_message");

    let owner = ProfileOwner::from(&scope());
    let store = here.engine.store();
    let open = store.promises(&owner).await.unwrap().remove(0);
    assert_eq!(
        open.because.as_deref(),
        Some("can you move Luft to the gaming garden?")
    );
    store.promise_closed(&open.id, "test", 1).await.unwrap();
    let older = Once::Updated {
        build: "older".into(),
    };
    let because = open.because.as_deref();
    let id = store.promise(&owner, &open.what, because, &older, false, now_ms());
    let known = super::super::promises::promise_ref(&id.await.unwrap());

    here.engine.keep_novas_promises().await;
    let woken = here.left_for(here.nova.as_str()).await;
    assert_eq!(woken.len(), 1);
    assert!(
        woken[0].contains("They had said: \"can you move Luft"),
        "{}",
        woken[0]
    );
    let shown = ironclaw_orchestrator::handoff::strip_context(&woken[0]);
    assert_eq!(shown.map(str::trim), Some(""), "no app shows it as theirs");
    let state = here.briefing(true).await;
    assert!(state.contains("ZLO woke you for what you owe"), "{state}");
    here.run(MISSION_PROFILE_TOOL, shift, true).await.unwrap();
    assert!(here.map().await.profiles.iter().any(|p| p.in_games));
    let delete = json!({"action": "delete", "profile": "luft"});
    let refused = here.run(MISSION_PROFILE_TOOL, delete, true).await;
    assert_eq!(refused.unwrap_err().code, "not_the_persons_message");
    let kept = json!({"action": "kept", "known": known, "what": "Luft is there."});
    here.run(MISSION_PROMISE_TOOL, kept, true).await.unwrap();
    assert!(store.promises(&owner).await.unwrap().is_empty());
}

/// What a project she started came to is hers to say, once. What she wrote in
/// its brief is not taken for the person's word.
#[tokio::test]
async fn nova_tells_what_came_of_a_project_she_started() {
    let here = house().await;
    here.profile("lab", "Lab", |_| {}).await;
    let start = json!({"profile": "lab", "goal": "Three flats",
        "prompt": "Find three. Do not book."});
    here.holds(json!([{"kind": "user", "content": "find me flats"}]));
    here.said(MISSION_START_TOOL, start).await;
    here.holds(json!([
        {"kind": "user", "content": "Find three. Do not book."},
        {"kind": "assistant", "content": "Found them."},
    ]));
    let map = here.map().await;
    let mut all = map.profiles.iter().flat_map(|p| &p.projects);
    let id = all.next().unwrap().project_id.clone();
    here.finished(&id, "Found them.").await;
    here.engine.keep_novas_promises().await;
    let nova = here.nova.as_str();
    assert!(
        here.left_for(nova).await.is_empty(),
        "it is seen through first"
    );
    let (keeper, model) = keeper(&here, &["Do: done\nSay: The second has no lift."]);
    keeper.pass().await;
    let prompt = model.asked.lock().unwrap()[0].prompt.clone();
    let said =
        "<the_person_said>\nfind me flats\n</the_person_said>\n\n<nova_passed_on>\nFind three.";
    assert!(prompt.contains(said), "{prompt}");
    here.engine.keep_novas_promises().await;
    let woken = here.left_for(nova).await;
    assert_eq!(woken.len(), 1, "{woken:?}");
    assert!(
        woken[0].contains("is finished: The second has no lift."),
        "{}",
        woken[0]
    );
    here.engine.keep_novas_promises().await;
    assert!(here.left_for(nova).await.is_empty());
}
