//! Room views and commands on [`OrchestratedProductSurface`].

use ironclaw_host_api::ids::{ActivityId, CapabilityId, ThreadId};
use ironclaw_orchestrator::model::{RoomId, ThreadScope};
use ironclaw_product_contracts::inbound_requests::ProductCreateThreadRequest;
use ironclaw_product_contracts::orchestration::*;
use ironclaw_product_contracts::surface::{
    ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceValidationCode,
};
use serde_json::Value;

use super::{OrchestratedProductSurface, answer, decode, to_json};
use crate::reborn_services::CREATE_THREAD_COMMAND_ID;

impl OrchestratedProductSurface {
    pub(super) async fn room_view(
        &self,
        view: &str,
        input: Value,
        scope: &ThreadScope,
    ) -> Result<Option<Value>, ProductSurfaceError> {
        let engine = &self.engine;
        let result = match view {
            v if v == ORCHESTRATOR_ROOMS_VIEW.id => {
                let req: OrchestratorRoomListRequest = decode(input)?;
                answer(
                    async {
                        let rooms = engine.room_list(scope, req.include_archived).await?;
                        Ok(serde_json::json!({ "rooms": rooms }))
                    }
                    .await,
                )
            }
            v if v == ORCHESTRATOR_ROOM_DETAIL_VIEW.id => {
                let req: OrchestratorRoomRequest = decode(input)?;
                answer(
                    async {
                        let room_id = RoomId::new(req.room_id)?;
                        to_json(engine.room_detail(&room_id, scope).await?)
                    }
                    .await,
                )
            }
            _ => return Ok(None),
        };
        result.map(Some)
    }

    pub(super) async fn room_command(
        &self,
        caller: &ProductSurfaceCaller,
        operation: &str,
        input: Value,
        scope: &ThreadScope,
    ) -> Result<Option<Value>, ProductSurfaceError> {
        let engine = &self.engine;
        match operation {
            ORCHESTRATOR_ROOM_CREATE_COMMAND_ID => {
                let req: OrchestratorRoomCreateRequest = decode(input)?;
                let room = answer(
                    engine
                        .room_create(scope, req.title.as_deref())
                        .await
                        .and_then(to_json),
                )?;
                let room_id_str = room["roomId"]
                    .as_str()
                    .ok_or_else(|| ProductSurfaceError::internal_from("room create returned no id"))?
                    .to_string();
                let room_id = RoomId::new(room_id_str)
                    .map_err(ProductSurfaceError::internal_from)?;
                if let Some(existing_id) = req.initial_thread_id {
                    let tid = ThreadId::new(existing_id).map_err(|_| {
                        ProductSurfaceError::validation(
                            "invalid initial_thread_id",
                            ProductSurfaceValidationCode::InvalidId,
                        )
                    })?;
                    let updated = answer(
                        engine
                            .room_attach_thread(&room_id, &tid, scope)
                            .await
                            .and_then(to_json),
                    )?;
                    return Ok(Some(updated));
                }
                if req.create_initial_draft.unwrap_or(true) {
                    let draft_id = self
                        .create_room_thread(caller, scope, Some("Draft 1"), None, None, None)
                        .await?;
                    let updated = answer(
                        engine
                            .room_attach_thread(&room_id, &draft_id, scope)
                            .await
                            .and_then(to_json),
                    )?;
                    return Ok(Some(updated));
                }
                Ok(Some(room))
            }
            ORCHESTRATOR_ROOM_UPDATE_COMMAND_ID => {
                let req: OrchestratorRoomUpdateRequest = decode(input)?;
                answer(
                    async {
                        let room_id = RoomId::new(req.room_id)?;
                        to_json(
                            engine
                                .room_update(&room_id, scope, req.title.as_deref(), req.archive)
                                .await?,
                        )
                    }
                    .await,
                )
                .map(Some)
            }
            ORCHESTRATOR_ROOM_DRAFT_ADD_COMMAND_ID => {
                let req: OrchestratorRoomDraftAddRequest = decode(input)?;
                let room_id = RoomId::new(req.room_id).map_err(|_| {
                    ProductSurfaceError::validation(
                        "invalid room_id",
                        ProductSurfaceValidationCode::InvalidId,
                    )
                })?;
                let thread_id = match req.thread_id {
                    Some(raw) => ThreadId::new(raw).map_err(|_| {
                        ProductSurfaceError::validation(
                            "invalid thread_id",
                            ProductSurfaceValidationCode::InvalidId,
                        )
                    })?,
                    None => {
                        self.create_room_thread(
                            caller,
                            scope,
                            req.title.as_deref(),
                            req.provider.as_deref(),
                            req.model.as_deref(),
                            req.effort.as_deref(),
                        )
                        .await?
                    }
                };
                let room_json = answer(
                    engine
                        .room_attach_thread(&room_id, &thread_id, scope)
                        .await
                        .and_then(to_json),
                )?;
                Ok(Some(serde_json::json!({
                    "room": room_json,
                    "threadId": thread_id.as_str(),
                })))
            }
            ORCHESTRATOR_ROOM_DRAFT_UPDATE_COMMAND_ID => {
                let req: OrchestratorRoomDraftUpdateRequest = decode(input)?;
                answer(
                    async {
                        let room_id = RoomId::new(req.room_id)?;
                        let thread_id = ThreadId::new(req.thread_id)?;
                        if req.detach.unwrap_or(false) {
                            to_json(engine.room_detach_draft(&room_id, &thread_id, scope).await?)
                        } else {
                            to_json(
                                engine
                                    .room_update_draft(
                                        &room_id,
                                        &thread_id,
                                        scope,
                                        req.bot_excluded,
                                        req.position,
                                    )
                                    .await?,
                            )
                        }
                    }
                    .await,
                )
                .map(Some)
            }
            ORCHESTRATOR_ROOM_LEAD_START_COMMAND_ID => {
                let req: OrchestratorRoomLeadStartRequest = decode(input)?;
                let room_id = RoomId::new(req.room_id).map_err(|_| {
                    ProductSurfaceError::validation(
                        "invalid room_id",
                        ProductSurfaceValidationCode::InvalidId,
                    )
                })?;
                let existing = answer(engine.room_detail(&room_id, scope).await.and_then(to_json))?;
                let lead_id = match existing["leadThreadId"].as_str() {
                    Some(raw) => {
                        let tid = ThreadId::new(raw).map_err(ProductSurfaceError::internal_from)?;
                        if req.provider.is_some() || req.model.is_some() || req.effort.is_some() {
                            let target = ironclaw_orchestrator::delegation::Target {
                                provider: req.provider.clone(),
                                model: req.model.clone(),
                                reasoning_effort: req.effort.clone(),
                                ..Default::default()
                            };
                            let _ = answer(
                                async {
                                    let thread = self.owned(tid.as_str(), scope).await?;
                                    engine.set_route(&thread, &target).await
                                }
                                .await,
                            )?;
                        }
                        tid
                    }
                    None => {
                        let lead_title = format!(
                            "Main Bot · {}",
                            existing["title"].as_str().unwrap_or("Room")
                        );
                        let tid = self
                            .create_room_thread(
                                caller,
                                scope,
                                Some(&lead_title),
                                req.provider.as_deref(),
                                req.model.as_deref(),
                                req.effort.as_deref(),
                            )
                            .await?;
                        let _ = answer(
                            engine
                                .room_bind_lead(&room_id, &tid, scope)
                                .await
                                .and_then(to_json),
                        )?;
                        tid
                    }
                };
                let room_json = answer(engine.room_detail(&room_id, scope).await.and_then(to_json))?;
                Ok(Some(serde_json::json!({
                    "room": room_json,
                    "leadThreadId": lead_id.as_str(),
                })))
            }
            _ => Ok(None),
        }
    }

    async fn create_room_thread(
        &self,
        caller: &ProductSurfaceCaller,
        scope: &ThreadScope,
        title: Option<&str>,
        provider: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<ThreadId, ProductSurfaceError> {
        let create = build_room_thread_create_request(caller);
        let input = serde_json::to_value(create).map_err(ProductSurfaceError::internal_from)?;
        let operation_id = CapabilityId::new(CREATE_THREAD_COMMAND_ID)
            .map_err(ProductSurfaceError::internal_from)?;
        let response = self
            .inner
            .invoke(
                caller.clone(),
                ProductSurfaceInvokeRequest {
                    operation_id,
                    input,
                    activity_id: ActivityId::new(),
                },
            )
            .await?;
        let thread = response.output["thread"]["thread_id"]
            .as_str()
            .and_then(|raw| ThreadId::new(raw).ok())
            .ok_or_else(|| ProductSurfaceError::internal_from("create thread returned no id"))?;
        let _ = answer(
            async {
                self.engine.ensure_thread(&thread, scope, None).await?;
                if let Some(title) = title.map(str::trim).filter(|t| !t.is_empty()) {
                    self.engine.store().set_thread_title(&thread, title).await?;
                }
                if provider.is_some() || model.is_some() || effort.is_some() {
                    let record = self.owned(thread.as_str(), scope).await?;
                    let target = ironclaw_orchestrator::delegation::Target {
                        provider: provider.map(str::to_string),
                        model: model.map(str::to_string),
                        reasoning_effort: effort.map(str::to_string),
                        ..Default::default()
                    };
                    let _ = self.engine.set_route(&record, &target).await?;
                }
                Ok(serde_json::json!({ "ok": true }))
            }
            .await,
        )?;
        Ok(thread)
    }
}

fn build_room_thread_create_request(caller: &ProductSurfaceCaller) -> ProductCreateThreadRequest {
    ProductCreateThreadRequest {
        client_action_id: Some(format!("room-thread-{}", uuid::Uuid::new_v4().simple())),
        requested_thread_id: None,
        project_id: caller.project_id.as_ref().map(|p| p.as_str().to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironclaw_host_api::ids::{TenantId, UserId};

    #[test]
    fn room_thread_create_request_sets_client_action_id() {
        let caller = ProductSurfaceCaller::new(
            TenantId::new("t1").unwrap(),
            UserId::new("u1").unwrap(),
            None,
            None,
        );
        let first = build_room_thread_create_request(&caller);
        let second = build_room_thread_create_request(&caller);
        let first_id = first
            .client_action_id
            .as_deref()
            .expect("room thread creation must supply client_action_id");
        let second_id = second
            .client_action_id
            .as_deref()
            .expect("room thread creation must supply client_action_id");
        assert!(!first_id.is_empty());
        assert_ne!(first_id, second_id);
    }
}
