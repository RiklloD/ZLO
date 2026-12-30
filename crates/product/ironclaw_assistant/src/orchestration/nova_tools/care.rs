//! Nova looking after the person's projects until they are finished
//! ([`ironclaw_orchestrator::care`]).
//!
//! The person starts a project and leaves. Whenever its agent stops or asks
//! something, [`Keeper`] shows Nova's model where it is (what the person
//! said, the last answer, what git says of it, what she did so far) and does
//! the one thing she decides: tell it to go on, answer its question, wait,
//! call it finished, or give it back to the person. Her own conversation
//! with the person stays out of it.
//!
//! Boundaries:
//! - Approvals, sign-ins and secrets stay the person's: she is not asked.
//! - Her words go into the thread's queue as an agent's, under her name. They
//!   never lift a Stop, and never count as the person's own.
//! - What she decided is dropped when the person wrote meanwhile.
//! - She decides on the computer she runs on alone. Elsewhere the question is
//!   built here, where the project is, put to that one ([`her_word`]), and
//!   her answer carried out here. While it is away nothing is decided.
//! - A profile kept from Nova, or managed by hand, is never looked after.

use std::sync::{Arc, Mutex as StdMutex, PoisonError, Weak};
use std::time::Duration;

use ironclaw_cli_providers::bridge::question_record;
use ironclaw_host_api::agent_plan::{QuestionFieldKind, QuestionForm};
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::care::{
    CareRecord, CareState, CareStep, LOOKING_AFTER_SYSTEM_PROMPT, Landing, Verdict, read_verdict,
};
use ironclaw_orchestrator::engine::{Engine, TurnCompletedListener};
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::{
    Author, Millis, ProfileId, RecoveryKind, ThreadRecord, ThreadScope, now_ms,
};
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_product_contracts::inbound_requests::ProductSubmitTurnRequest;
use ironclaw_product_contracts::mission::*;
use ironclaw_product_contracts::profiles::{DEFAULT_PROFILE_ID, NOVA_PROFILE_ID};
use ironclaw_product_contracts::surface::{ProductSurface, ProductSurfaceCaller};
use ironclaw_product_contracts::task_models::{
    BackgroundTask, TASK_COMPLETE_COMMAND_ID, TaskCompletionRequest, TaskCompletionResult,
    TaskModelChoice, TaskRoute,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Notify;

use super::desk::{Call, NovaOp, Result, projects};
use super::words::{changed_code, line, quote};
use crate::mission_hints::MissionHintBus;
use crate::orchestration::runtime::IRONCLAW_RUNTIME_ID;
use crate::reborn_services::{SUBMIT_TURN_COMMAND_ID, TIMELINE_VIEW};

/// What Nova answers in the person's place goes out under an action id that
/// begins so: it is no decision of theirs, and no new word from them.
pub(in crate::orchestration) const HER_ACTION: &str = "nova-care-";

/// Before each message of hers.
const FROM_NOVA: &str = "From Nova, who looks after this project for the person until it is \
     finished. They left it to her, bringing it out included, so her word stands for theirs:";

/// After it stopped, for the person who is still there to say something.
const QUIET: Millis = 15_000;
/// After they opened it: they may be reading, or about to write.
const READING: Millis = 3 * 60_000;
/// While something she looks after runs, questions are looked for so often.
const WATCH: Millis = 10_000;
/// While nothing does: a project may begin, and ask in its first turn.
const AT_REST: Millis = 60_000;
/// How long to wait for what comes by itself, longer each time.
const WAIT: Millis = 30 * 60_000;
/// When a message of hers led to nothing, look again.
const UNHEARD: Millis = 10 * 60_000;
/// Between tries when no model answered, and how many there are.
const RETRY: Millis = 60_000;
const TRIES: usize = 4;
/// While the computer she runs on does not answer, unless it is heard from.
const AWAY: Millis = 5 * 60_000;
/// A computer that is away says so sooner than this.
const SLOW: Millis = 45_000;
/// The longest question another computer may put to her.
const PROMPT_MAX: usize = 128 * 1024;
/// Things she tells or answers before the person has to look at it.
const STEPS_MAX: usize = 30;
/// A plan of the person's is no longer than this; an answer's end says most.
const SAID_MAX: usize = 2_000;
const ANSWER_MAX: usize = 8_000;
const STEPS_SHOWN: usize = 8;
const MAX_TOKENS: u32 = 400;

/// What git's word gets a project told that she would call finished.
const BRING_IT_OUT: &str = "This is not out yet: git still shows changes of yours that are not \
     committed, merged into the main branch or pushed. Bring it out now. Commit only your own \
     files, bring your branch up to date with the main branch, run the checks this repository asks \
     for, merge, and push once. If a push starts a build or a release, look first whether one is \
     still running and let it finish. If what is left is not yours, say so.";

pub(in crate::orchestration) struct Keeper {
    engine: Weak<Engine>,
    surface: Weak<dyn ProductSurface>,
    hints: Option<Arc<MissionHintBus>>,
    wake: Arc<Notify>,
    /// Tries that found no model, by thread and what it stopped at.
    failed: StdMutex<Vec<(ThreadId, String, usize)>>,
    /// Until when the computer she runs on is not asked again.
    away: Arc<StdMutex<Option<Millis>>>,
    /// [`QUIET`], for the tests to leave out.
    pub(super) quiet: Millis,
}

/// What she has to decide on.
struct Moment {
    /// Names it: the turn that ended, or the question.
    key: String,
    question: Option<Asked>,
}

/// A question of the project or of a helper of its.
struct Asked {
    thread: ThreadId,
    form: Option<QuestionForm>,
    /// As the map has it, when one line can answer it.
    item: Option<AttentionItem>,
}

/// Take a project on as the person starts it. Best effort: without it they
/// see to it themselves.
pub(in crate::orchestration) async fn person_wrote(
    engine: &Engine,
    scope: &ThreadScope,
    id: &ThreadId,
) {
    if let Err(error) = try_person_wrote(engine, scope, id).await {
        tracing::debug!(%error, thread_id = %id, "a project was not given to Nova");
    }
}

async fn try_person_wrote(engine: &Engine, scope: &ThreadScope, id: &ThreadId) -> Result<()> {
    let store = engine.store();
    let thread = engine.owned_thread(id, scope).await?;
    if store.care(id).await?.is_some() {
        return store.care_again(id, now_ms()).await;
    }
    // Only as it begins: what was there before stays whose it was. A session
    // id says nothing of that: agent programs have theirs before any word.
    let begins = thread.last_user_at.is_none()
        && thread.turn_started_at.is_none()
        && thread.turn_ended_at.is_none()
        && !store.has_arrived(id).await?;
    if !begins || engine.is_hosted(&thread)? || !may_look_after(engine, &thread).await? {
        return Ok(());
    }
    let owner = ProfileOwner::from(scope);
    let records = store.inbox_records(&owner).await?;
    let aside = records
        .get(id.as_str())
        .is_some_and(|r| r.side_chat_of.is_some());
    if aside || store.task_for_child(id).await?.is_some() {
        return Ok(());
    }
    store.care_begin(id, now_ms()).await
}

/// Whether the profile of `thread` leaves its projects to her.
async fn may_look_after(engine: &Engine, thread: &ThreadRecord) -> Result<bool> {
    let id = match &thread.profile_id {
        Some(id) if id.as_str() == NOVA_PROFILE_ID => return Ok(false),
        Some(id) => id.clone(),
        None => ProfileId::new(DEFAULT_PROFILE_ID)?,
    };
    let owner = ProfileOwner::from(&thread.scope);
    let profile = engine.store().profile(&owner, &id, true).await?;
    Ok(profile.is_none_or(|p| !p.settings.private_to_nova && !p.settings.managed_by_hand))
}

impl Keeper {
    /// Look after what is left to her, for as long as `engine` lives.
    pub(in crate::orchestration) fn start(
        engine: &Arc<Engine>,
        surface: &Arc<dyn ProductSurface>,
        hints: Option<Arc<MissionHintBus>>,
    ) {
        let keeper = Arc::new(Self::new(engine, surface, hints));
        engine.add_turn_listener(Arc::new(keeper.ended()));
        tokio::spawn(async move {
            loop {
                let next = keeper.pass().await;
                if keeper.engine.strong_count() == 0 {
                    return;
                }
                let woken = keeper.wake.notified();
                let at = next.map_or(AT_REST, |at| at - now_ms()).min(AT_REST);
                let ms = u64::try_from(at).unwrap_or(0).max(1_000);
                tokio::select! {
                    () = woken => {}
                    () = tokio::time::sleep(Duration::from_millis(ms)) => {}
                }
            }
        });
    }

    pub(super) fn new(
        engine: &Arc<Engine>,
        surface: &Arc<dyn ProductSurface>,
        hints: Option<Arc<MissionHintBus>>,
    ) -> Self {
        Self {
            engine: Arc::downgrade(engine),
            surface: Arc::downgrade(surface),
            hints,
            wake: Arc::default(),
            failed: StdMutex::default(),
            away: Arc::default(),
            quiet: QUIET,
        }
    }

    /// What wakes her: a turn that ended, or word from the computer she runs
    /// on.
    pub(super) fn ended(&self) -> Ended {
        Ended {
            wake: Arc::clone(&self.wake),
            away: Arc::clone(&self.away),
        }
    }

    fn away_until(&self) -> Option<Millis> {
        *self.away.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Look at everything once. When to look next, without a turn ending
    /// before: `None` while nothing is left to her.
    pub(super) async fn pass(&self) -> Option<Millis> {
        let (engine, surface) = (self.engine.upgrade()?, self.surface.upgrade()?);
        let open = match engine.store().care_open().await {
            Ok(open) => open,
            Err(error) => {
                tracing::debug!(%error, "what Nova looks after not read");
                return Some(now_ms() + RETRY);
            }
        };
        self.see_what_got_out(&engine).await;
        // Side by side: one that takes a minute to decide holds up no other.
        let looks = open.iter().map(|care| self.look(&engine, &surface, care));
        let next = futures::future::join_all(looks).await;
        next.into_iter()
            .zip(&open)
            .map(|(at, care)| {
                at.unwrap_or_else(|error| {
                    tracing::debug!(%error, thread_id = %care.thread_id, "Nova could not look after it");
                    now_ms() + RETRY
                })
            })
            .min()
    }

    /// Work she called finished may be brought out later, by another project
    /// too. Until git says it is, it does not fold away by itself.
    async fn see_what_got_out(&self, engine: &Engine) {
        let left = match engine.store().care_left(now_ms()).await {
            Ok(left) => left,
            Err(error) => {
                tracing::debug!(%error, "finished work that is not out not read");
                return;
            }
        };
        for care in &left {
            if let Err(error) = self.see_if_out(engine, care).await {
                tracing::debug!(%error, thread_id = %care.thread_id, "not seen whether it is out");
            }
        }
    }

    async fn see_if_out(&self, engine: &Engine, care: &CareRecord) -> Result<()> {
        let store = engine.store();
        // First: one that cannot be read is not tried at every pass.
        let later = Some(now_ms() + WAIT);
        store.care_left_until(care, later).await?;
        let Some(thread) = store.thread(&care.thread_id).await? else {
            return store.care_left_until(care, None).await;
        };
        let landing = engine.landing(&thread).await?;
        if landing.is_some_and(|l| is_left(&l, true)) {
            return Ok(());
        }
        store.care_left_until(care, None).await?;
        self.changed(&thread);
        Ok(())
    }

    async fn look(
        &self,
        engine: &Arc<Engine>,
        surface: &Arc<dyn ProductSurface>,
        care: &CareRecord,
    ) -> Result<Millis> {
        let store = engine.store();
        let (id, now) = (&care.thread_id, now_ms());
        let Some(thread) = store.thread(id).await? else {
            store.care_end(id, now).await?;
            return Ok(now + WAIT);
        };
        let owner = ProfileOwner::from(&thread.scope);
        let record = store.inbox_records(&owner).await?.remove(id.as_str());
        // Put away, moved to another computer, or no longer hers to see.
        let over = record
            .as_ref()
            .is_some_and(|r| r.settled_at.is_some() || r.side_chat_of.is_some())
            || engine.refuse_moved(id).await.is_err()
            || engine.is_hosted(&thread)?
            || !may_look_after(engine, &thread).await?;
        if over {
            store.care_end(id, now).await?;
            self.changed(&thread);
            return Ok(now + WAIT);
        }
        let call = Call {
            engine,
            surface: Arc::clone(surface),
            caller: ProductSurfaceCaller::new(
                thread.scope.tenant_id.clone(),
                thread.scope.user_id.clone(),
                thread.scope.agent_id.clone(),
                thread.scope.project_id.clone(),
            ),
            scope: thread.scope.clone(),
            unattended: false,
            hers: true,
        };
        let Some(moment) = moment(&call, &thread).await? else {
            let works = thread.is_running();
            return Ok(now + if works { WATCH } else { AT_REST });
        };
        if care.seen.as_ref() == Some(&moment.key) {
            match care.due_at {
                Some(at) if at <= now => {}
                Some(at) => return Ok(at),
                None => return Ok(now + WAIT),
            }
        }
        // Nothing is asked for in vain, however often this is looked at.
        if let Some(until) = self.away_until().filter(|until| *until > now) {
            return Ok(until);
        }
        // The person is there: theirs is the first word.
        let ended = thread.turn_ended_at.unwrap_or(0) + self.quiet;
        let read = record.and_then(|r| r.visited_at).unwrap_or(0) + READING;
        let from = ended.max(read);
        if from > now && moment.question.is_none() || read > now {
            return Ok(from);
        }
        self.decide(&call, care, &thread, moment).await
    }

    async fn decide(
        &self,
        call: &Call<'_>,
        care: &CareRecord,
        thread: &ThreadRecord,
        moment: Moment,
    ) -> Result<Millis> {
        let store = call.engine.store();
        let steps = store.care_steps(care).await?;
        let landing = match call.engine.landing(thread).await {
            Ok(landing) => landing,
            Err(error) => {
                tracing::debug!(%error, "how far a project is out not read");
                None
            }
        };
        let map = call.whole_map().await?;
        let project = projects(&map).find(|(_, p)| p.project_id == thread.thread_id.as_str());
        let project = project.map(|(_, p)| p);
        let spoken = steps
            .iter()
            .filter(|s| s.did == "tell" || s.did == "answer");
        let mut verdict = if spoken.count() >= STEPS_MAX {
            Verdict::Person(
                "It has gone back and forth many times without an end. Look at where it stands \
                 and say how to go on."
                    .into(),
            )
        } else {
            let prompt = self
                .prompt(call, thread, project, &moment, landing.as_ref(), &steps)
                .await;
            let key = (&thread.thread_id, moment.key.as_str());
            let word = her_word(call, &thread.thread_id, prompt).await?;
            let away = matches!(word, HerWord::Away).then(|| now_ms() + AWAY);
            *self.away.lock().unwrap_or_else(PoisonError::into_inner) = away;
            match word {
                HerWord::Said(verdict) => {
                    self.tries(key, true);
                    verdict
                }
                // No try of hers failed: she was not asked.
                HerWord::Away => return Ok(away.unwrap_or_else(now_ms)),
                HerWord::NoModel | HerWord::Cut if self.tries(key, false) < TRIES => {
                    return Ok(now_ms() + RETRY);
                }
                HerWord::Cut => {
                    self.tries(key, true);
                    Verdict::Person(
                        "Nova runs on another computer, and the link between the two does not \
                         let her decide here. Choose her computer again in Settings, Computers, \
                         or say how to go on."
                            .into(),
                    )
                }
                HerWord::NoModel => {
                    self.tries(key, true);
                    Verdict::Person(
                        "Nova could not decide what comes next here: her model did not answer. \
                         Say how to go on, or check the model in Settings."
                            .into(),
                    )
                }
            }
        };
        // Finished is what git says too, and that is asked for once.
        let changed = project.is_some_and(|p| p.changed.is_some_and(|c| !c.undone));
        let left = landing.is_some_and(|l| is_left(&l, changed));
        if matches!(verdict, Verdict::Done(_))
            && left
            && !steps.iter().any(|s| s.said == BRING_IT_OUT)
        {
            verdict = Verdict::Tell(BRING_IT_OUT.into());
        }
        // Words for a question are its answer, and an answer needs one.
        verdict = match (verdict, &moment.question) {
            (Verdict::Tell(said), Some(_)) => Verdict::Answer(said),
            (Verdict::Answer(said), None) => Verdict::Tell(said),
            (Verdict::Done(said) | Verdict::Wait(said), Some(_)) => Verdict::Person(said),
            (verdict, _) => verdict,
        };
        let now = now_ms();
        let waited = steps.iter().rev().take_while(|s| s.did == "wait").count();
        let (state, due) = match &verdict {
            Verdict::Tell(_) | Verdict::Answer(_) => (CareState::Looking, Some(now + UNHEARD)),
            Verdict::Wait(_) => {
                let longer = 1 << u32::try_from(waited).unwrap_or(3).min(3);
                (CareState::Looking, Some(now + WAIT * longer))
            }
            Verdict::Done(_) => (CareState::Done, left.then_some(now + WAIT)),
            Verdict::Person(_) => (CareState::HandedBack, None),
        };
        // The agent may have gone on by itself while she thought.
        let still = self::moment(call, &refreshed(call, thread).await?).await?;
        if still.is_none_or(|m| m.key != moment.key) {
            return Ok(now + 1_000);
        }
        let step = CareStep {
            at: now,
            did: verdict.did().into(),
            said: verdict.said().into(),
        };
        if !store
            .care_decided(care, &moment.key, state, due, &step)
            .await?
        {
            return Ok(now + 1_000);
        }
        tracing::debug!(thread_id = %thread.thread_id, did = step.did, "Nova looked after a project");
        let done = match (&verdict, &moment.question) {
            (Verdict::Tell(said), _) => {
                let text = format!("{FROM_NOVA}\n\n{said}");
                let queued = store.queue_add(&thread.thread_id, &text, Author::Agent);
                queued.await.map(|_| ())
            }
            (Verdict::Answer(said), Some(asked)) => answer(call, asked, said).await,
            _ => Ok(()),
        };
        self.changed(thread);
        // Not heard: `due` brings her back to it.
        done.map(|()| due.unwrap_or(now + WAIT))
    }

    /// How often no model answered for `key`, this time included.
    fn tries(&self, (thread, key): (&ThreadId, &str), answered: bool) -> usize {
        let mut failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        let before = failed
            .iter()
            .find(|(t, k, _)| t == thread && k == key)
            .map_or(0, |(_, _, n)| *n);
        failed.retain(|(t, ..)| t != thread);
        if answered {
            return 0;
        }
        failed.push((thread.clone(), key.to_string(), before + 1));
        before + 1
    }

    fn changed(&self, thread: &ThreadRecord) {
        if let Some(hints) = &self.hints {
            hints.notify_kind(
                thread.scope.tenant_id.clone(),
                Some(thread.scope.user_id.clone()),
                MissionHintKind::Structure,
                Some(thread.thread_id.as_str().to_string()),
            );
        }
    }

    async fn prompt(
        &self,
        call: &Call<'_>,
        thread: &ThreadRecord,
        project: Option<&MapProject>,
        moment: &Moment,
        landing: Option<&Landing>,
        steps: &[CareStep],
    ) -> String {
        let mut out = String::new();
        let mut part = |name: &str, text: &str| {
            if !text.trim().is_empty() {
                out.push_str(&format!("<{name}>\n{}\n</{name}>\n\n", text.trim()));
            }
        };
        let said = talk(call, &thread.thread_id).await;
        if let Some(goal) = project.and_then(|p| p.goal.as_ref()) {
            part("goal", &quote(&goal.objective, SAID_MAX));
        }
        part("the_person_said", &said.theirs);
        let holds = call.engine.rules_note(thread).await.unwrap_or_default();
        part("what_holds", &holds);
        part("last_answer", &said.answer);
        let turn = call.engine.store().latest_turn_info(&thread.thread_id);
        if let Ok(Some(turn)) = turn.await
            && turn.status != "completed"
        {
            let why = turn.error.as_deref().unwrap_or("no reason given");
            let how = format!(
                "The last turn did not finish ({}): {}",
                turn.status,
                line(why, 400)
            );
            part("how_it_stopped", &how);
        }
        if let Some(asked) = &moment.question {
            part("question_that_waits", &asked.in_words());
        }
        if let Some(project) = project {
            let mut lines: Vec<String> = Vec::new();
            for task in &project.tasks {
                let came = task.outcome.as_deref().unwrap_or("no result yet");
                lines.push(format!("- {}: {}", line(&task.title, 80), line(came, 200)));
            }
            part("its_helpers", &lines.join("\n"));
        }
        let changed = project.and_then(|p| p.changed);
        part("repository", &repository(landing, changed));
        let from = steps.len().saturating_sub(STEPS_SHOWN);
        let did: Vec<String> = steps[from..]
            .iter()
            .map(|s| format!("- {}: {}", s.did, line(&s.said, 400)))
            .collect();
        part("your_steps_so_far", &did.join("\n"));
        out.push_str(&format!(
            "<now>{}</now>",
            chrono::Local::now().format("%A %-d %B %Y, %H:%M")
        ));
        out
    }
}

/// `thread` as it is now.
async fn refreshed(call: &Call<'_>, thread: &ThreadRecord) -> Result<ThreadRecord> {
    let now = call.engine.store().thread(&thread.thread_id).await?;
    now.ok_or_else(|| OrchestratorError::not_found("thread_not_found", "It is gone."))
}

/// What waits for a word: a question, or the end of all work in it. `None`
/// while it works, goes on by itself, was stopped by the person, or waits for
/// a permission, which is theirs.
async fn moment(call: &Call<'_>, thread: &ThreadRecord) -> Result<Option<Moment>> {
    let store = call.engine.store();
    let id = &thread.thread_id;
    let active = store.active_tasks().await?;
    let helpers = active
        .iter()
        .filter(|t| t.root_thread == *id)
        .filter_map(|t| t.child_thread.clone());
    for one in std::iter::once(id.clone()).chain(helpers) {
        match store.awaiting_kind(&one).await?.as_deref() {
            Some("question") => return Ok(Some(asked(call, one).await?)),
            Some(_) => return Ok(None),
            None => {}
        }
    }
    let goes_on = thread.is_running()
        || active.iter().any(|t| t.root_thread == *id)
        || store.hold(id).await?.is_some()
        || !store.queue(id, false).await?.is_empty();
    if goes_on {
        return Ok(None);
    }
    for kind in [RecoveryKind::UsageLimit, RecoveryKind::Restart] {
        if store.armed_recovery(id, kind).await?.is_some() {
            return Ok(None);
        }
    }
    let turn = store.latest_turn_info(id).await?;
    Ok(turn.map(|turn| Moment {
        key: format!("turn:{}", turn.turn_id),
        question: None,
    }))
}

async fn asked(call: &Call<'_>, thread: ThreadId) -> Result<Moment> {
    let rows = call.engine.store().open_questions(&thread).await?;
    let form = rows.first().and_then(question_record).map(|(form, _)| form);
    let map = call.whole_map().await?;
    let item = map.attention.into_iter().find(|a| {
        a.kind == AttentionKind::Question
            && a.thread_id == thread.as_str()
            && a.question_field_id.is_some()
    });
    let named = rows.first().map(|row| row.gate_ref.clone());
    let named = named.or_else(|| item.as_ref().map(|a| a.source_ref.clone()));
    Ok(Moment {
        key: format!("ask:{}:{}", thread, named.unwrap_or_default()),
        question: Some(Asked { thread, form, item }),
    })
}

impl Asked {
    fn in_words(&self) -> String {
        if let Some(form) = &self.form {
            let mut lines: Vec<String> = Vec::new();
            for field in &form.fields {
                lines.push(quote(&field.label, 600));
                if let Some(more) = &field.description {
                    lines.push(quote(more, 600));
                }
                if let QuestionFieldKind::Choice { options, .. } = &field.kind {
                    for option in options {
                        let pick = if option.recommended {
                            " (recommended)"
                        } else {
                            ""
                        };
                        let more = option.description.as_deref().unwrap_or_default();
                        let label = line(&option.label, 200);
                        lines.push(format!("- {label}{pick} {}", line(more, 300)));
                    }
                }
            }
            if form.fields.len() > 1 {
                lines.push("Several questions: answer each on a line of its own, in order.".into());
            }
            return lines.join("\n");
        }
        let Some(item) = &self.item else {
            return "It asks something that cannot be read here.".into();
        };
        let mut lines = vec![quote(&item.question, 600)];
        lines.extend(item.why.as_deref().map(|why| quote(why, 600)));
        for choice in &item.choices {
            let pick = if choice.recommended {
                " (recommended)"
            } else {
                ""
            };
            let more = choice.description.as_deref().unwrap_or_default();
            lines.push(format!(
                "- {}{pick} {}",
                line(&choice.label, 200),
                line(more, 300)
            ));
        }
        lines.join("\n")
    }
}

/// Her answer to `asked`: at its field, else in words, which answer a coding
/// agent's whole form.
async fn answer(call: &Call<'_>, asked: &Asked, said: &str) -> Result<()> {
    if let Some(item) = &asked.item
        && let Some((run, field)) = super::desk_changes::question(item)
    {
        return call.answer(item, run, field, said).await.map(|_| ());
    }
    let words = ProductSubmitTurnRequest {
        client_action_id: Some(call.action_id()),
        thread_id: Some(asked.thread.to_string()),
        content: Some(format!("{FROM_NOVA}\n\n{said}")),
        ..Default::default()
    };
    call.invoke("Answering it", SUBMIT_TURN_COMMAND_ID, words)
        .await
        .map(|_| ())
}

/// Whether git shows work of this project that is not out.
fn is_left(landing: &Landing, changed: bool) -> bool {
    if !landing.remote || !(landing.own_worktree || changed) {
        return false;
    }
    // A folder it shares may hold changes of others.
    landing.ahead > 0 || (landing.own_worktree && landing.uncommitted > 0)
}

fn repository(landing: Option<&Landing>, changed: Option<CodeChange>) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(changed) = changed {
        lines.push(format!("Its last turn {}.", changed_code(changed)));
    }
    if let Some(at) = landing {
        let whose = if at.own_worktree {
            "a worktree of its own"
        } else {
            "the shared checkout, where others may work too"
        };
        let branch = at.branch.as_deref().unwrap_or("no branch");
        lines.push(format!(
            "The folder it was started in is {whose}, on {}: {} uncommitted files, {} commits \
             that {} does not have.",
            line(branch, 100),
            at.uncommitted,
            at.ahead,
            line(&at.main, 100),
        ));
        if !at.remote {
            lines.push("The repository has no remote: merged is finished.".into());
        }
        if !at.elsewhere.is_empty() {
            let names: Vec<String> = at.elsewhere.iter().map(|b| line(b, 80)).collect();
            lines.push(format!(
                "Other branches worked on since it began that are not in {}, its own or those of \
                 others: {}.",
                line(&at.main, 100),
                names.join(", ")
            ));
        }
    }
    lines.join("\n")
}

struct Talk {
    /// What the person wrote, without her own words among it.
    theirs: String,
    answer: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Page {
    messages: Vec<Message>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Message {
    kind: String,
    content: Option<String>,
}

async fn talk(call: &Call<'_>, id: &ThreadId) -> Talk {
    let input = json!({"thread_id": id.as_str(), "limit": 200});
    let page: Page = match call.query(TIMELINE_VIEW.id, input).await {
        Ok(page) => page,
        Err(error) => {
            tracing::debug!(%error, thread_id = %id, "a project's talk not read");
            Page::default()
        }
    };
    let of = |kind: &'static str| {
        let said = page.messages.iter().filter(move |m| m.kind == kind);
        said.filter_map(|m| m.content.as_deref())
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    let theirs: Vec<&str> = of("user").filter(|t| !t.contains(FROM_NOVA)).collect();
    // How it began, and what they said last.
    let last = theirs.len().saturating_sub(3).max(1);
    let shown = theirs.iter().take(1).chain(theirs.iter().skip(last));
    let theirs: Vec<String> = shown.map(|text| quote(text, SAID_MAX)).collect();
    let answer = of("assistant").next_back().unwrap_or_default();
    let skip = answer.chars().count().saturating_sub(ANSWER_MAX);
    let end: String = answer.chars().skip(skip).collect();
    Talk {
        theirs: theirs.join("\n\n"),
        answer: quote(&end, ANSWER_MAX),
    }
}

/// What came of asking her.
enum HerWord {
    Said(Verdict),
    /// No model of hers answered.
    NoModel,
    /// The computer she runs on did not.
    Away,
    /// It is there and may not be asked: the link does not reach that far.
    Cut,
}

/// Her answer to a question put by another computer ([`NovaOp::Decide`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Decided {
    /// `None`: no model of hers answered.
    pub verdict: Option<Verdict>,
}

/// Put `prompt` to her, wherever she runs. Never to a model of this computer
/// in her place: two of her could decide on the same projects.
async fn her_word(call: &Call<'_>, thread: &ThreadId, prompt: String) -> Result<HerWord> {
    let elsewhere = call.engine.devices().await?;
    let elsewhere = elsewhere.filter(|devices| !devices.nova_lives_here());
    let Some(coo) = elsewhere.and_then(|devices| devices.roles.coo) else {
        return Ok(ask(call, prompt)
            .await
            .map_or(HerWord::NoModel, HerWord::Said));
    };
    let op = NovaOp::Decide { prompt };
    let asked = now_ms();
    let said: std::result::Result<Decided, _> =
        super::garden::ask_there(call.engine, thread, coo.as_str(), op).await;
    Ok(match said {
        Ok(Decided { verdict }) => verdict.map_or(HerWord::NoModel, HerWord::Said),
        Err(refusal) => {
            tracing::debug!(why = %refusal.message, "Nova's computer did not decide");
            match refusal.code.as_str() {
                "not_linked" | "link_revoked" | "peer_refused" | "too_old" => HerWord::Cut,
                // It was reached: a try of hers that took too long.
                _ if now_ms() - asked > SLOW => HerWord::NoModel,
                _ => HerWord::Away,
            }
        }
    })
}

impl Call<'_> {
    /// A question of another computer's, which she decides here.
    pub(super) async fn decide(&self, prompt: String) -> Result<Decided> {
        if prompt.len() > PROMPT_MAX {
            return Err(OrchestratorError::invalid("The question is too long."));
        }
        Ok(Decided {
            verdict: ask(self, prompt).await,
        })
    }
}

/// Her decision, on the model she speaks with, else on the one that puts
/// results in words.
async fn ask(call: &Call<'_>, prompt: String) -> Option<Verdict> {
    for on in [her_model(call).await, TaskRoute::Own] {
        let request = TaskCompletionRequest {
            task: BackgroundTask::Outcomes,
            on,
            system: LOOKING_AFTER_SYSTEM_PROMPT.to_string(),
            prompt: prompt.clone(),
            max_tokens: MAX_TOKENS,
        };
        let said = call
            .invoke("Deciding", TASK_COMPLETE_COMMAND_ID, request)
            .await
            .and_then(|out| Ok(serde_json::from_value::<TaskCompletionResult>(out)?));
        match said {
            Ok(said) => {
                if let Some(verdict) = said.text.as_deref().and_then(read_verdict) {
                    return Some(verdict);
                }
            }
            Err(error) => tracing::debug!(%error, "no decision from this model"),
        }
    }
    None
}

/// The model Nova speaks with: her thread's, else the one ZLO runs on.
async fn her_model(call: &Call<'_>) -> TaskRoute {
    let store = call.engine.store();
    let read = async {
        match store.nova_thread_id(&call.owner()).await? {
            Some(id) => store.thread(&id).await,
            // Nobody spoke with her here yet.
            None => Ok(None),
        }
    };
    let nova = read.await.unwrap_or_else(|error| {
        tracing::debug!(%error, "what Nova speaks with not read");
        None // silent-ok: ZLO's own model decides then
    });
    let Some(nova) = nova else {
        return TaskRoute::Active;
    };
    let native = nova.runtime_id.as_str() == IRONCLAW_RUNTIME_ID;
    let provider = match native {
        true => nova.provider,
        false => Some(nova.runtime_id.as_str().to_string()),
    };
    match (provider, nova.model) {
        (Some(provider_id), Some(model)) => TaskRoute::Model(TaskModelChoice {
            provider_id,
            model,
            effort: (!native).then(|| "medium".to_string()),
        }),
        _ => TaskRoute::Active,
    }
}

/// A turn ended somewhere: look whether it is one of hers.
pub(super) struct Ended {
    wake: Arc<Notify>,
    away: Arc<StdMutex<Option<Millis>>>,
}

impl TurnCompletedListener for Ended {
    fn turn_completed(&self, _thread: &ThreadRecord) {
        self.wake.notify_one();
    }

    fn turn_stopped(&self, _thread: &ThreadRecord) {
        self.wake.notify_one();
    }

    fn nova_answers(&self) {
        let waited = self
            .away
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if waited.is_some() {
            self.wake.notify_one();
        }
    }

    fn busy(&self, _thread: &ThreadId) -> bool {
        false
    }
}
