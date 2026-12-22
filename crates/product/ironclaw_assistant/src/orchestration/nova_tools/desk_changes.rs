//! What Nova changes on one computer ([`super::desk`]), each through the
//! operation the person's own click or message uses.

use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::inbox::InboxThread;
use ironclaw_orchestrator::model::{Millis, now_ms};
use ironclaw_product_contracts::inbound_requests::{
    ProductCancelRunRequest, ProductSubmitTurnRequest,
};
use ironclaw_product_contracts::inbox::{
    INBOX_MUTATE_COMMAND_ID, InboxAction, InboxMutationRequest,
};
use ironclaw_product_contracts::mission::*;
use ironclaw_product_contracts::orchestration::{
    ORCHESTRATOR_QUEUE_MUTATE_COMMAND_ID, OrchestratorQueueMutationRequest,
};
use serde_json::{Value, json};

use super::desk::{
    Call, Delivered, Result, Stopped, Tidied, Tidy, TidyAction, TidyAll, Told, holds, is_gate,
    profile_of, projects, request,
};
use super::words::{decision_ref, kind_word, line};
use crate::reborn_services::{CANCEL_RUN_COMMAND_ID, SUBMIT_TURN_COMMAND_ID};

/// A stopped project idle this long counts as seen.
const LONG_IDLE_MS: Millis = 48 * 60 * 60 * 1000;

/// Whether its last result was seen, for a project that is over. One that
/// never ran (a routine waiting for its first time) has none.
fn was_read(project: &MapProject, now: Millis) -> bool {
    if project.last_ended_at.is_none() {
        return false;
    }
    match project.state {
        MapProjectState::CompleteRead => true,
        MapProjectState::Parked => {
            now.saturating_sub(project.last_activity_at) >= LONG_IDLE_MS
                || project
                    .last_ended_at
                    .is_none_or(|ended| project.visited_at.is_some_and(|seen| seen >= ended))
        }
        _ => false,
    }
}

impl Call<'_> {
    /// The person's own message starts it; any other run only proposes it
    /// (`ConfirmStart` on their screen).
    pub(super) async fn start(
        &self,
        profile_id: String,
        prompt: String,
        goal: String,
    ) -> Result<Value> {
        self.invoke(
            "Starting it",
            MISSION_START_COMMAND_ID,
            MissionStartRequest {
                profile_id,
                prompt,
                goal: Some(goal),
                origin: MissionOrigin::Nova,
                confirmed: !self.unattended,
                client_action_id: None,
            },
        )
        .await
    }

    /// Words from the person to a project, as if they typed them there.
    ///
    /// A message into a turn that waits at a gate would answer it (a CLI
    /// takes it as the decline, or as the question's answer), and no gate is
    /// Nova's to answer: those words wait, or the person answers first.
    pub(super) async fn tell(&self, given: &str, message: String, after: bool) -> Result<Told> {
        if message.trim().is_empty() {
            return Err(OrchestratorError::invalid("message is empty"));
        }
        let (id, threads) = self.resolve(given).await?;
        if !after {
            let map = self.raw_map().await?;
            let gate = map
                .attention
                .iter()
                .find(|a| a.thread_id == id.as_str() && is_gate(a.kind));
            if let Some(gate) = gate {
                return Err(self.held_at_gate(gate, &profile_of(&threads, &id)).await?);
            }
        }
        let running = self
            .engine
            .owned_thread(&id, &self.scope)
            .await?
            .is_running();
        if after && running {
            self.invoke(
                "Leaving it a message",
                ORCHESTRATOR_QUEUE_MUTATE_COMMAND_ID,
                OrchestratorQueueMutationRequest {
                    thread_id: id.to_string(),
                    action: "add".into(),
                    item_id: None,
                    text: Some(message),
                    before_id: None,
                    attachments: Vec::new(),
                    mention_roots: Vec::new(),
                },
            )
            .await?;
            return Ok(Told {
                how: Delivered::Queued,
            });
        }
        let sent = self
            .invoke(
                "Telling it",
                SUBMIT_TURN_COMMAND_ID,
                ProductSubmitTurnRequest {
                    client_action_id: Some(uuid::Uuid::new_v4().to_string()),
                    thread_id: Some(id.to_string()),
                    content: Some(message),
                    ..Default::default()
                },
            )
            .await?;
        // By the wire words of `RebornSubmitTurnResponse`.
        let how = match (sent["outcome"].as_str(), sent["delivery"].as_str()) {
            (Some("rejected_busy"), _) => {
                return Err(request(
                    "busy",
                    "It cannot take a message right now; when=after leaves it one.",
                ));
            }
            (_, Some("queued")) => Delivered::Queued,
            (_, Some("steered")) | (Some("deferred_busy"), None) => Delivered::Steered,
            _ => Delivered::Started,
        };
        Ok(Told { how })
    }

    async fn held_at_gate(
        &self,
        gate: &AttentionItem,
        profile_id: &str,
    ) -> Result<OrchestratorError> {
        if self.is_private(profile_id).await? {
            return Ok(request(
                "waits_for_the_person",
                "It waits for the person's own answer to something private.",
            ));
        }
        let suggest = if gate.kind.forbids_preselect() {
            ""
        } else {
            ", with the answer they gave you as suggestion,"
        };
        Ok(request(
            "waits_for_the_person",
            format!(
                "Not sent. It waits for the person's own answer to {} (“{}”), and that answer is \
                 not yours to give. Bring it up with mission_present show=decision \
                 decision={}{suggest} so they answer with one press; or send this with \
                 when=after, for once it is answered.",
                kind_word(gate.kind),
                line(&gate.question, 160),
                decision_ref(&gate.source_ref),
            ),
        ))
    }

    pub(super) async fn stop(&self, given: &str) -> Result<Stopped> {
        let (id, threads) = self.resolve(given).await?;
        let thread = self.engine.owned_thread(&id, &self.scope).await?;
        let children = threads
            .iter()
            .any(|t| t.thread_id == id && t.facts.live_children);
        if !thread.is_running() && !children {
            return Ok(Stopped {
                was_working: false,
                still_working: false,
            });
        }
        if thread.is_running() {
            self.invoke(
                "Stopping it",
                CANCEL_RUN_COMMAND_ID,
                ProductCancelRunRequest {
                    client_action_id: Some(uuid::Uuid::new_v4().to_string()),
                    thread_id: Some(id.to_string()),
                    run_id: thread.active_run_id.clone(),
                    reason: Some("user stop".into()),
                },
            )
            .await?;
        } else {
            // Only what it handed out still works: the same Stop, without a
            // run of its own to cancel.
            self.engine.on_user_stop(&id).await?;
        }
        let after = self.engine.owned_thread(&id, &self.scope).await?;
        Ok(Stopped {
            was_working: true,
            still_working: after.is_running(),
        })
    }

    pub(super) async fn tidy(&self, tidy: Tidy) -> Result<Tidied> {
        let map = self.raw_map().await?;
        let now = now_ms();
        let waiting = |p: &MapProject| {
            map.attention
                .iter()
                .any(|a| a.root_thread_id == p.project_id && is_gate(a.kind))
        };
        let busy = |p: &MapProject| {
            waiting(p)
                || p.working_since.is_some()
                || p.tasks.iter().any(|t| {
                    matches!(
                        t.state,
                        MapTaskState::Working | MapTaskState::Queued | MapTaskState::NeedsYou
                    )
                })
        };
        let mut out = Tidied::default();
        // (thread, title or None when it stays unnamed)
        let mut chosen: Vec<(String, Option<String>)> = Vec::new();
        let named = |profile: &MapProfile, p: &MapProject| {
            (!profile.private_to_nova).then(|| p.title.clone())
        };
        if let Some(all) = tidy.all {
            if !matches!(tidy.action, TidyAction::MarkRead | TidyAction::PutAway) {
                return Err(OrchestratorError::invalid(
                    "all goes with mark_read or put_away; name the projects instead",
                ));
            }
            for (profile, p) in projects(&map) {
                if tidy
                    .profile_id
                    .as_ref()
                    .is_some_and(|id| *id != profile.profile_id)
                    || (tidy.action == TidyAction::PutAway && (p.keep || busy(p)))
                {
                    continue;
                }
                let unread = p.state == MapProjectState::CompleteUnread;
                let fits = match (tidy.action, all) {
                    (TidyAction::MarkRead, _) => unread,
                    (_, TidyAll::Read) => was_read(p, now),
                    (_, TidyAll::Finished) => unread || was_read(p, now),
                };
                if fits {
                    chosen.push((p.project_id.clone(), named(profile, p)));
                }
            }
        }
        for given in &tidy.projects {
            let (id, threads) = self.resolve(given).await?;
            // A task is tidied with its project.
            if let Some((profile, p)) = projects(&map).find(|(_, p)| holds(p, id.as_str())) {
                if tidy.action == TidyAction::PutAway && busy(p) {
                    out.left_out.extend(named(profile, p));
                    continue;
                }
                chosen.push((p.project_id.clone(), named(profile, p)));
            } else {
                let title = self.put_away_title(&id, &threads).await?;
                chosen.push((id.to_string(), title));
            }
        }
        let mut seen = std::collections::HashSet::new();
        chosen.retain(|(id, _)| seen.insert(id.clone()));
        match tidy.action {
            TidyAction::PutAway | TidyAction::BringBack if !chosen.is_empty() => {
                self.invoke(
                    "Tidying",
                    MISSION_SETTLE_COMMAND_ID,
                    MissionSettleRequest {
                        thread_ids: chosen.iter().map(|(id, _)| id.clone()).collect(),
                        settle: tidy.action == TidyAction::PutAway,
                    },
                )
                .await?;
            }
            TidyAction::MarkRead => {
                for (thread_id, _) in &chosen {
                    self.invoke(
                        "Marking it read",
                        MISSION_MARK_READ_COMMAND_ID,
                        json!({"thread_id": thread_id}),
                    )
                    .await?;
                }
            }
            TidyAction::Keep | TidyAction::Unkeep => {
                for (thread_id, _) in &chosen {
                    self.invoke(
                        "Keeping it",
                        INBOX_MUTATE_COMMAND_ID,
                        InboxMutationRequest {
                            thread_id: thread_id.clone(),
                            action: if tidy.action == TidyAction::Keep {
                                InboxAction::Pin
                            } else {
                                InboxAction::Unpin
                            },
                            until: None,
                            side_chat_of: None,
                        },
                    )
                    .await?;
                }
            }
            _ => {}
        }
        for (_, title) in chosen {
            match title {
                Some(title) => out.titles.push(title),
                None => out.unnamed += 1,
            }
        }
        Ok(out)
    }

    /// The title of a project that is not on the map, unless it is private.
    async fn put_away_title(
        &self,
        id: &ThreadId,
        threads: &[InboxThread],
    ) -> Result<Option<String>> {
        if self.is_private(&profile_of(threads, id)).await? {
            return Ok(None);
        }
        let records = self.engine.store().inbox_records(&self.owner()).await?;
        Ok(records
            .get(id.as_str())
            .and_then(|r| r.title.clone())
            .or_else(|| {
                let thread = threads.iter().find(|t| t.thread_id == *id)?;
                thread.title.clone()
            }))
    }
}
