//! Mission Control commands: marks, read/settle/undo, Nova start, read-answer, present.

use std::collections::HashSet;
use std::sync::Arc;

use ironclaw_host_api::ids::{ActivityId, ThreadId};
use ironclaw_orchestrator::efforts::NOVA_EFFORTS;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::{ProfileId, now_ms};
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_product_contracts::app_settings::{
    APP_SETTINGS_ANSWER_COMMAND_ID, APP_SETTINGS_ASK_COMMAND_ID, AppSettingsRequest,
};
use ironclaw_product_contracts::device_roles::{
    DEVICE_ROLES_OFFER_COMMAND_ID, DEVICE_ROLES_VIEW_ID, DeviceRoles,
};
use ironclaw_product_contracts::inbound_requests::ProductSubmitTurnRequest;
use ironclaw_product_contracts::inbox::InboxAction;
use ironclaw_product_contracts::mission::*;
use ironclaw_product_contracts::nova_model::{
    NOVA_MODEL_SET_COMMAND_ID, NOVA_MODEL_VIEW_ID, NovaModelChoice,
};
use ironclaw_product_contracts::profiles::{
    DEFAULT_PROFILE_ID, NOVA_PROFILE_ID, PROFILE_THREAD_CREATE_COMMAND_ID,
    ProfileThreadCreateRequest,
};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceValidationCode,
};

use super::super::ahead;
use super::super::cli_attachments::take_local;
use super::super::devices;
use super::super::outcomes::{in_words, read_ask_and_final_answer};
use super::super::profiles::ProfileHome;
use super::super::surface::scope_of;
use super::{MissionGateSources, map_orch_error, mission_map};
use crate::inbox_hints::InboxHintBus;
use crate::mission_hints::MissionHintBus;
use crate::reborn_services::SUBMIT_TURN_COMMAND_ID;

/// The id every create and submit needs. These calls start here, not at a
/// client, so nobody else has given them one; without it both are refused.
fn new_action_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Mark an attention item seen or nudged.
pub(in crate::orchestration) async fn mark_attention(
    engine: &Engine,
    caller: &ProductSurfaceCaller,
    request: MissionAttentionMarkRequest,
    mission_hints: &MissionHintBus,
) -> Result<MissionAck, ProductSurfaceError> {
    let owner = ProfileOwner::from(&scope_of(caller));
    engine
        .store()
        .mark_attention(
            &owner,
            request.kind,
            &request.source_ref,
            request.action,
            now_ms(),
        )
        .await
        .map_err(map_orch_error)?;
    let revision = mission_hints.notify_caller(caller, MissionHintKind::Attention, None);
    Ok(MissionAck { revision })
}

/// Mark one project (and its direct tasks) read by stamping `visited_at`.
/// Deliberately per-project only — never bulk-marks an entire profile.
pub(in crate::orchestration) async fn mark_project_read(
    engine: &Engine,
    caller: &ProductSurfaceCaller,
    request: MissionMarkReadRequest,
    inbox_hints: &InboxHintBus,
    mission_hints: &MissionHintBus,
) -> Result<MissionAck, ProductSurfaceError> {
    let tid = ThreadId::new(&request.thread_id).map_err(|_| {
        ProductSurfaceError::validation("thread_id", ProductSurfaceValidationCode::InvalidId)
    })?;
    let scope = scope_of(caller);
    engine
        .owned_thread(&tid, &scope)
        .await
        .map_err(map_orch_error)?;
    let owner = ProfileOwner::from(&scope);
    let now = now_ms();
    engine
        .store()
        .inbox_mark(&owner, &tid, InboxAction::Visit, None, now)
        .await
        .map_err(map_orch_error)?;
    // Also mark direct tasks of this project visited so unread dots clear together.
    let tasks = engine
        .store()
        .all_mission_tasks_for_owner(&owner)
        .await
        .map_err(map_orch_error)?;
    let (tasks, _) = super::without_hidden_parents(tasks);
    for edge in tasks {
        if edge.root_thread == tid
            && let Some(child) = edge.child_thread
            && let Err(error) = engine
                .store()
                .inbox_mark(&owner, &child, InboxAction::Visit, None, now)
                .await
        {
            tracing::debug!(%error, child = %child, "failed to mark child task visited");
        }
    }
    inbox_hints.notify_caller(caller, Some(request.thread_id.clone()));
    let revision =
        mission_hints.notify_caller(caller, MissionHintKind::Structure, Some(request.thread_id));
    Ok(MissionAck { revision })
}

/// Settle or unsettle (undo) one or more projects via the shared `orch_inbox`
/// marks so classic sidebar and Mission Control never disagree.
pub(in crate::orchestration) async fn settle_projects(
    engine: &Engine,
    caller: &ProductSurfaceCaller,
    request: MissionSettleRequest,
    inbox_hints: &InboxHintBus,
    mission_hints: &MissionHintBus,
) -> Result<MissionAck, ProductSurfaceError> {
    let scope = scope_of(caller);
    let owner = ProfileOwner::from(&scope);
    let now = now_ms();
    let action = if request.settle {
        InboxAction::Settle
    } else {
        InboxAction::Unsettle
    };
    let threads = engine
        .store()
        .inbox_threads(&owner)
        .await
        .map_err(map_orch_error)?;
    let live_ids: HashSet<&str> = threads
        .iter()
        .filter(|t| t.facts.running || t.facts.live_children)
        .map(|t| t.thread_id.as_str())
        .collect();

    for raw in &request.thread_ids {
        let tid = ThreadId::new(raw).map_err(|_| {
            ProductSurfaceError::validation("thread_ids", ProductSurfaceValidationCode::InvalidId)
        })?;
        engine
            .owned_thread(&tid, &scope)
            .await
            .map_err(map_orch_error)?;
        // A project with active work cannot settle (ARCHITECTURE.md §11).
        if request.settle && live_ids.contains(tid.as_str()) {
            continue;
        }
        engine
            .store()
            .inbox_mark(&owner, &tid, action, None, now)
            .await
            .map_err(map_orch_error)?;
    }
    inbox_hints.notify_caller(caller, request.thread_ids.first().cloned());
    let revision = mission_hints.notify_caller(
        caller,
        MissionHintKind::Structure,
        request.thread_ids.first().cloned(),
    );
    Ok(MissionAck { revision })
}

/// Start a new project (root thread + goal + first prompt) in a named profile.
/// `origin == MissionOrigin::Nova && !confirmed` returns
/// `needs_confirmation = true` and emits `MissionPresentAction::ConfirmStart`
/// rather than launching. Confirmed, or asked for in the person's own message,
/// the project runs at its profile's access mode.
pub(in crate::orchestration) async fn start_project(
    surface: &dyn ProductSurface,
    engine: &Engine,
    caller: &ProductSurfaceCaller,
    request: MissionStartRequest,
    inbox_hints: &InboxHintBus,
    mission_hints: &MissionHintBus,
) -> Result<MissionStartResponse, ProductSurfaceError> {
    let prompt = request.prompt.trim();
    if prompt.is_empty() {
        return Err(ProductSurfaceError::validation(
            "prompt",
            ProductSurfaceValidationCode::Blank,
        ));
    }
    if request.profile_id == NOVA_PROFILE_ID {
        return Err(ProductSurfaceError::validation(
            "profile_id",
            ProductSurfaceValidationCode::InvalidValue,
        ));
    }
    let owner = ProfileOwner::from(&scope_of(caller));
    let pid = ProfileId::new(&request.profile_id).map_err(map_orch_error)?;
    if engine
        .store()
        .profile(&owner, &pid, false)
        .await
        .map_err(map_orch_error)?
        .is_none()
    {
        return Err(ProductSurfaceError::not_found());
    }

    // The lightest and the heaviest are the person's to pick, on the thread.
    if request.origin == MissionOrigin::Nova
        && let Some(effort) = request.effort.as_deref()
        && !NOVA_EFFORTS.contains(&effort)
    {
        return Err(ProductSurfaceError::validation(
            "effort",
            ProductSurfaceValidationCode::InvalidValue,
        ));
    }

    if request.origin == MissionOrigin::Nova && !request.confirmed {
        let reason = format!(
            "Nova wants to start a project in `{}` — confirm to launch.",
            request.profile_id
        );
        mission_hints.notify_present(
            caller,
            MissionPresentDirective {
                action: MissionPresentAction::ConfirmStart,
                profile_id: Some(request.profile_id.clone()),
                thread_id: None,
                attention_ref: None,
                nova_suggestion: None,
                pending_start: Some(MissionPendingStart {
                    profile_id: request.profile_id.clone(),
                    prompt: prompt.to_string(),
                    goal: request.goal.clone(),
                    computer: None,
                    effort: request.effort.clone(),
                    own_worktree: request.own_worktree,
                }),
                message: Some(reason.clone()),
                place: None,
                file: None,
                settings: None,
            },
        );
        return Ok(MissionStartResponse {
            placement: None,
            thread_id: None,
            profile_id: request.profile_id,
            needs_confirmation: true,
            confirmation_reason: Some(reason),
            worktree_branch: None,
            effort: None,
            attached: 0,
        });
    }

    // Checked before a thread is made for them: a start is refused whole.
    let attached = u32::try_from(request.attachments.len()).unwrap_or(u32::MAX);
    if attached > 0 {
        let mut probe = ProductSubmitTurnRequest {
            attachments: request.attachments.clone(),
            ..Default::default()
        };
        take_local(&mut probe, &[]).await?;
        crate::DecodeInboundAttachments::decode_attachments(&probe)?;
    }

    // The thread and its first message are one start's: sent again, they
    // are the same ones.
    let action = match request.client_action_id.as_deref().map(str::trim) {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => new_action_id(),
    };
    let create_req = ProfileThreadCreateRequest {
        profile_id: request.profile_id.clone(),
        client_action_id: Some(action.clone()),
    };
    let created = surface
        .invoke(
            caller.clone(),
            ProductSurfaceInvokeRequest {
                operation_id: ironclaw_host_api::ids::CapabilityId::new(
                    PROFILE_THREAD_CREATE_COMMAND_ID,
                )
                .map_err(ProductSurfaceError::internal_from)?,
                input: serde_json::to_value(create_req)
                    .map_err(ProductSurfaceError::internal_from)?,
                activity_id: ActivityId::new(),
            },
        )
        .await?;
    let thread_id_str = created
        .output
        .get("thread_id")
        .or_else(|| created.output.pointer("/thread/thread_id"))
        .and_then(serde_json::Value::as_str)
        .ok_or_else(ProductSurfaceError::internal)?
        .to_string();
    let tid = ThreadId::new(&thread_id_str).map_err(ProductSurfaceError::internal_from)?;
    let now = now_ms();

    let origin_str = match request.origin {
        MissionOrigin::Person => "person",
        MissionOrigin::Nova => ironclaw_orchestrator::mission_reads::NOVA_ORIGIN,
        MissionOrigin::Schedule => "schedule",
    };
    engine
        .store()
        .set_mission_origin(&tid, origin_str, now)
        .await
        .map_err(map_orch_error)?;

    let goal_text = request
        .goal
        .as_deref()
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .unwrap_or(prompt);
    engine
        .store()
        .set_goal(
            &tid,
            Some(goal_text),
            Some(ironclaw_product_contracts::inbox::GoalStatus::Active),
            now,
        )
        .await
        .map_err(map_orch_error)?;

    if let Some(goal) = request.goal.as_deref() {
        name_project(engine, &scope_of(caller), &tid, goal).await;
    }
    // Never expand local files or transfer the profile's private context
    // into a hosted task. The destination gets a self-contained brief.
    let work = if prompt.contains("[@") || attached > 0 || request.origin == MissionOrigin::Schedule
    {
        MissionWork::Local
    } else {
        request.work
    };
    let mut placement = engine
        .place_project(&tid, &scope_of(caller), work)
        .await
        .map_err(map_orch_error)?;
    let mut effort = None;
    let mut worktree = None;
    // A provider's cloud picks the effort itself, and checks out the
    // repository there.
    if !placement.as_ref().is_some_and(|p| p.cloud) {
        // Read again: placing it may have changed what it runs on.
        let thread = engine
            .owned_thread(&tid, &scope_of(caller))
            .await
            .map_err(map_orch_error)?;
        if let Some(wanted) = request.effort.as_deref() {
            effort = engine
                .choose_effort(&thread, wanted)
                .await
                .map_err(map_orch_error)?;
        }
        let name = request.goal.as_deref().filter(|goal| names(goal));
        worktree = engine
            .own_worktree(&thread, request.own_worktree, name)
            .await
            .map_err(map_orch_error)?;
        crate::orchestration::standing::hand_over(engine, &owner, &tid, &request.profile_id).await;
    }

    let submit_req = ProductSubmitTurnRequest {
        client_action_id: Some(format!("{action}-words")),
        thread_id: Some(thread_id_str.clone()),
        content: Some(prompt.to_string()),
        attachments: request.attachments,
        ..Default::default()
    };
    let submission = surface
        .invoke(
            caller.clone(),
            ProductSurfaceInvokeRequest {
                operation_id: ironclaw_host_api::ids::CapabilityId::new(SUBMIT_TURN_COMMAND_ID)
                    .map_err(ProductSurfaceError::internal_from)?,
                input: serde_json::to_value(submit_req)
                    .map_err(ProductSurfaceError::internal_from)?,
                activity_id: ActivityId::new(),
            },
        )
        .await?;

    inbox_hints.notify_caller(caller, Some(thread_id_str.clone()));
    mission_hints.notify_caller(
        caller,
        MissionHintKind::Structure,
        Some(thread_id_str.clone()),
    );

    if let Some(route) = &mut placement {
        route.queued = submission
            .output
            .get("queued_id")
            .is_some_and(|id| id.is_string());
    }
    Ok(MissionStartResponse {
        placement,
        thread_id: Some(thread_id_str),
        profile_id: request.profile_id,
        needs_confirmation: false,
        confirmation_reason: None,
        worktree_branch: worktree.map(|branch| branch.to_string()),
        effort: effort.map(str::to_string),
        attached,
    })
}

/// Longest goal that names its project; a longer one is a description.
const MAX_NAME_CHARS: usize = 80;

/// Whether `goal` can be a name.
fn names(goal: &str) -> bool {
    let goal = goal.trim();
    !goal.is_empty() && !goal.contains('\n') && goal.chars().count() <= MAX_NAME_CHARS
}

/// Call a new project what it is for, until the title model has read enough
/// of it to say better: without a name it reads "Untitled project" until its
/// first answer.
pub(in crate::orchestration) async fn name_project(
    engine: &Engine,
    scope: &ironclaw_orchestrator::model::ThreadScope,
    thread: &ThreadId,
    name: &str,
) {
    let name = name.trim();
    if !names(name) {
        return;
    }
    let title = ironclaw_orchestrator::inbox::SavedTitle {
        title: name.to_string(),
        replies: Some(0),
    };
    let owner = ProfileOwner::from(scope);
    if let Err(error) = engine
        .store()
        .inbox_set_title(&owner, thread, &title, None, now_ms())
        .await
    {
        tracing::debug!(%error, "a new project keeps its default name");
    }
}

/// Ensure the caller's hidden `nova` profile and persistent Nova thread exist.
pub(in crate::orchestration) async fn ensure_nova_thread(
    surface: &dyn ProductSurface,
    engine: &Engine,
    caller: &ProductSurfaceCaller,
) -> Result<MissionNovaThreadResponse, ProductSurfaceError> {
    engine
        .refuse_nova_elsewhere()
        .await
        .map_err(map_orch_error)?;
    let owner = ProfileOwner::from(&scope_of(caller));
    engine
        .store()
        .ensure_nova_profile(&owner)
        .await
        .map_err(map_orch_error)?;
    if let Some(existing) = engine
        .store()
        .nova_thread_id(&owner)
        .await
        .map_err(map_orch_error)?
    {
        return Ok(MissionNovaThreadResponse {
            thread_id: existing.to_string(),
            profile_id: NOVA_PROFILE_ID.to_string(),
        });
    }
    let create_req = ProfileThreadCreateRequest {
        profile_id: NOVA_PROFILE_ID.to_string(),
        client_action_id: Some(new_action_id()),
    };
    let created = surface
        .invoke(
            caller.clone(),
            ProductSurfaceInvokeRequest {
                operation_id: ironclaw_host_api::ids::CapabilityId::new(
                    PROFILE_THREAD_CREATE_COMMAND_ID,
                )
                .map_err(ProductSurfaceError::internal_from)?,
                input: serde_json::to_value(create_req)
                    .map_err(ProductSurfaceError::internal_from)?,
                activity_id: ActivityId::new(),
            },
        )
        .await?;
    let thread_id = created
        .output
        .get("thread_id")
        .or_else(|| created.output.pointer("/thread/thread_id"))
        .and_then(serde_json::Value::as_str)
        .ok_or_else(ProductSurfaceError::internal)?
        .to_string();
    Ok(MissionNovaThreadResponse {
        thread_id,
        profile_id: NOVA_PROFILE_ID.to_string(),
    })
}

/// Read the capped final answer of one finished task (never tool output or raw
/// transcript; respects `private_to_nova` when `for_nova == true`).
pub(in crate::orchestration) async fn read_answer(
    surface: &dyn ProductSurface,
    engine: &Engine,
    caller: &ProductSurfaceCaller,
    request: MissionReadAnswerRequest,
    for_nova: bool,
) -> Result<MissionReadAnswerResponse, ProductSurfaceError> {
    let tid = ThreadId::new(&request.thread_id).map_err(|_| {
        ProductSurfaceError::validation("thread_id", ProductSurfaceValidationCode::InvalidId)
    })?;
    let scope = scope_of(caller);
    let thread = engine
        .owned_thread(&tid, &scope)
        .await
        .map_err(map_orch_error)?;
    let profile_id = thread.profile_id.as_ref().map_or_else(
        || DEFAULT_PROFILE_ID.to_string(),
        |p| p.as_str().to_string(),
    );
    if for_nova {
        let owner = ProfileOwner::from(&scope);
        let pid = ProfileId::new(&profile_id).map_err(map_orch_error)?;
        if let Some(prof) = engine
            .store()
            .profile(&owner, &pid, true)
            .await
            .map_err(map_orch_error)?
            && prof.settings.private_to_nova
        {
            return Err(ProductSurfaceError::validation(
                "thread_id",
                ProductSurfaceValidationCode::InvalidValue,
            ));
        }
    }
    let outcome = engine
        .store()
        .latest_outcome(&tid)
        .await
        .map_err(map_orch_error)?
        .map(|o| in_words(&o));
    let (_, raw_answer) = read_ask_and_final_answer(surface, caller, &tid).await;
    let (answer, truncated) = match raw_answer {
        Some(text) => {
            if text.chars().count() > MAX_READ_ANSWER_CHARS {
                let capped: String = text.chars().take(MAX_READ_ANSWER_CHARS).collect();
                (Some(capped), true)
            } else {
                (Some(text), false)
            }
        }
        None => (None, false),
    };
    Ok(MissionReadAnswerResponse {
        thread_id: request.thread_id,
        profile_id,
        title: thread.title.unwrap_or_else(|| "Untitled".into()),
        outcome,
        answer,
        truncated,
    })
}

/// Emit a UI navigation / presentation directive, enforcing ARCHITECTURE.md §9.3:
/// strips `nova_suggestion` whenever the targeted attention item forbids preselect.
pub(in crate::orchestration) async fn present(
    engine: &Engine,
    caller: &ProductSurfaceCaller,
    gate_sources: &MissionGateSources,
    mut directive: MissionPresentDirective,
    mission_hints: &MissionHintBus,
) -> Result<MissionAck, ProductSurfaceError> {
    // Only an open app can keep something for later, open what was made, or take a question on.
    if matches!(
        directive.action,
        MissionPresentAction::HoldWords
            | MissionPresentAction::HoldStart
            | MissionPresentAction::OpenFile
            | MissionPresentAction::OpenChange
            | MissionPresentAction::OpenSideChat
    ) && !mission_hints.is_watched()
    {
        return Err(ProductSurfaceError::validation(
            "action",
            ProductSurfaceValidationCode::InvalidValue,
        ));
    }
    if directive.nova_suggestion.is_some()
        && let Some(ref attn_ref) = directive.attention_ref
    {
        let map = mission_map(engine, caller, None, gate_sources, mission_hints, true).await?;
        let forbidden = map
            .attention
            .iter()
            .find(|a| &a.source_ref == attn_ref)
            .is_none_or(|a| a.kind.forbids_preselect());
        if forbidden {
            directive.nova_suggestion = None;
        }
    }
    let revision = mission_hints.notify_present(caller, directive);
    Ok(MissionAck { revision })
}

fn decode_mission_input<T: serde::de::DeserializeOwned>(
    value: serde_json::Value,
) -> Result<T, ProductSurfaceError> {
    serde_json::from_value(value).map_err(|_| {
        ProductSurfaceError::validation("body", ProductSurfaceValidationCode::InvalidValue)
    })
}

fn encode_mission_output<T: serde::Serialize>(
    value: T,
) -> Result<serde_json::Value, ProductSurfaceError> {
    serde_json::to_value(value).map_err(ProductSurfaceError::internal_from)
}

pub(in crate::orchestration) async fn dispatch_query(
    engine: &Arc<Engine>,
    caller: &ProductSurfaceCaller,
    home: Option<&ProfileHome>,
    gates: &MissionGateSources,
    hints: &MissionHintBus,
    view_id: &str,
    input: serde_json::Value,
) -> Result<Option<serde_json::Value>, ProductSurfaceError> {
    Ok(Some(match view_id {
        MISSION_MAP_VIEW_ID => {
            let whole = input.get("whole").and_then(serde_json::Value::as_bool) == Some(true);
            let map = mission_map(engine, caller, home, gates, hints, whole).await?;
            encode_mission_output(map)?
        }
        MISSION_ATTENTION_VIEW_ID => {
            let map = mission_map(engine, caller, home, gates, hints, false).await?;
            encode_mission_output(MissionAttentionResponse {
                revision: map.revision,
                items: map.attention,
            })?
        }
        MISSION_LEDGER_VIEW_ID => {
            let req: MissionLedgerRequest = decode_mission_input(input)?;
            encode_mission_output(super::mission_ledger(engine, caller, req).await?)?
        }
        NOVA_MODEL_VIEW_ID => encode_mission_output(
            engine
                .nova_model_view(&scope_of(caller))
                .await
                .map_err(map_orch_error)?,
        )?,
        DEVICE_ROLES_VIEW_ID => encode_mission_output(devices::read(engine).await?)?,
        devices::NAMED_VIEW_ID => {
            encode_mission_output(devices::named(engine).await.map_err(map_orch_error)?)?
        }
        _ => return Ok(None),
    }))
}

#[expect(
    clippy::too_many_arguments,
    reason = "mission command dispatcher forwards the surface's existing collaborators"
)]
pub(in crate::orchestration) async fn dispatch_command(
    surface: &super::super::surface::OrchestratedProductSurface,
    engine: &Arc<Engine>,
    caller: &ProductSurfaceCaller,
    gates: &MissionGateSources,
    inbox_hints: &InboxHintBus,
    mission_hints: &MissionHintBus,
    operation: &str,
    input: serde_json::Value,
) -> Result<Option<serde_json::Value>, ProductSurfaceError> {
    Ok(Some(match operation {
        MISSION_MARK_ATTENTION_COMMAND_ID => {
            let req: MissionAttentionMarkRequest = decode_mission_input(input)?;
            encode_mission_output(mark_attention(engine, caller, req, mission_hints).await?)?
        }
        MISSION_MARK_READ_COMMAND_ID => {
            let req: MissionMarkReadRequest = decode_mission_input(input)?;
            encode_mission_output(
                mark_project_read(engine, caller, req, inbox_hints, mission_hints).await?,
            )?
        }
        MISSION_SETTLE_COMMAND_ID => {
            let req: MissionSettleRequest = decode_mission_input(input)?;
            encode_mission_output(
                settle_projects(engine, caller, req, inbox_hints, mission_hints).await?,
            )?
        }
        MISSION_START_COMMAND_ID => {
            let req: MissionStartRequest = decode_mission_input(input)?;
            encode_mission_output(
                start_project(surface, engine, caller, req, inbox_hints, mission_hints).await?,
            )?
        }
        MISSION_KEEP_COMMAND_ID => {
            let req: MissionKeepRequest = decode_mission_input(input)?;
            let owner = ProfileOwner::from(&scope_of(caller));
            let changed = ahead::change(engine, &owner, &req).await;
            if changed.map_err(map_orch_error)? {
                let (tenant, user) = (caller.tenant_id.clone(), caller.user_id.clone());
                mission_hints.notify_kind(tenant, Some(user), MissionHintKind::Structure, None);
            }
            encode_mission_output(MissionAck::default())?
        }
        DEVICE_ROLES_OFFER_COMMAND_ID => {
            let offered: DeviceRoles = decode_mission_input(input)?;
            encode_mission_output(devices::offer(engine, caller, &offered).await?)?
        }
        devices::ASSIGN_COMMAND_ID => {
            devices::assign(engine, caller, &decode_mission_input(input)?).await?
        }
        MISSION_NOVA_THREAD_COMMAND_ID => {
            let req: MissionNovaThreadRequest = decode_mission_input(input)?;
            if let Some(place) = req.from {
                mission_hints.turned_to_nova(caller, place, now_ms());
            }
            encode_mission_output(ensure_nova_thread(surface, engine, caller).await?)?
        }
        NOVA_MODEL_SET_COMMAND_ID => {
            let wanted: NovaModelChoice = decode_mission_input(input)?;
            encode_mission_output(
                engine
                    .choose_nova_model(&scope_of(caller), &wanted)
                    .await
                    .map_err(map_orch_error)?,
            )?
        }
        MISSION_PRESENT_COMMAND_ID => {
            let req: MissionPresentDirective = decode_mission_input(input)?;
            encode_mission_output(present(engine, caller, gates, req, mission_hints).await?)?
        }
        APP_SETTINGS_ASK_COMMAND_ID => {
            let req: AppSettingsRequest = decode_mission_input(input)?;
            encode_mission_output(mission_hints.ask_app(caller, req.change).await?)?
        }
        APP_SETTINGS_ANSWER_COMMAND_ID => {
            mission_hints.app_answered(caller, decode_mission_input(input)?);
            encode_mission_output(MissionAck::default())?
        }
        MISSION_READ_ANSWER_COMMAND_ID => {
            let for_nova = input
                .get("for_nova")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let req: MissionReadAnswerRequest = decode_mission_input(input)?;
            encode_mission_output(read_answer(surface, engine, caller, req, for_nova).await?)?
        }
        _ => return Ok(None),
    }))
}
