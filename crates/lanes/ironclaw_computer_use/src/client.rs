//! The two seams [`ComputerUse`] implements:
//!
//! - the MCP lane's [`McpClient`]: a host-normalized `tools/call` request in,
//!   the model-visible document out. The request's `command`/`args`/`url`
//!   are ignored; the engine is the one the host attached;
//! - the product port [`ComputerUseSessions`], whose tool calls go through
//!   that client seam.

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_mcp::{McpClient, McpClientError, McpClientOutput, McpClientRequest};
use ironclaw_product_contracts::computer_use::{
    COMPUTER_USE_CAPABILITY_PREFIX, ComputerUseControlAction, ComputerUseEngineBinding,
    ComputerUseFrameRequest, ComputerUseImage, ComputerUseSession, ComputerUseSessions,
    ComputerUseToolSpec,
};
use serde_json::{Value, json};

use crate::session::ComputerUse;

/// Transport name on the requests this crate builds.
pub const COMPUTER_USE_TRANSPORT: &str = "stdio";
/// Model-visible tool output cap (the tree text). Screenshots stay host-side
/// as session frames; the model port hands each result's own to vision models.
const MAX_OUTPUT_BYTES: u64 = 256 * 1024;

#[async_trait]
impl McpClient for ComputerUse {
    async fn call_tool(
        &self,
        request: McpClientRequest,
    ) -> Result<McpClientOutput, McpClientError> {
        // `computer_use.<engine>.<tool>`: the engine the call was approved
        // for travels with it; `computer_use.<tool>` names none.
        let Some(rest) = request
            .capability_id
            .as_str()
            .strip_prefix(COMPUTER_USE_CAPABILITY_PREFIX)
        else {
            return Err(McpClientError::client("computer_use_unknown_tool"));
        };
        let (engine, tool) = match rest.split_once('.') {
            Some((engine, tool)) => (
                Some(ComputerUseEngineBinding {
                    engine: engine.to_string(),
                    generation: None,
                }),
                tool,
            ),
            None => (None, rest),
        };
        let limit = usize::try_from(request.max_output_bytes).unwrap_or(usize::MAX);
        let call = self.dispatch(&request.scope, engine.as_ref(), tool, request.input, limit)?;
        Ok(McpClientOutput::json(call.await.to_json()))
    }
}

impl ComputerUse {
    /// One tool call as `scope`, bound to `engine`: the checks both seams
    /// share, then the call.
    fn dispatch<'a>(
        &'a self,
        scope: &ResourceScope,
        engine: Option<&'a ComputerUseEngineBinding>,
        tool: &'a str,
        input: Value,
        limit: usize,
    ) -> Result<impl std::future::Future<Output = crate::ComputerUseOutcome> + 'a, McpClientError>
    {
        // A tool the engine it names lacks is the caller's mistake; with no
        // engine at all, or another one (or build) attached now, the call
        // answers model-visibly.
        if let Some(attached) = self.attached()
            && engine.is_none_or(|engine| attached.answers_to(engine))
            && attached.tool(tool).is_none()
        {
            return Err(McpClientError::client("computer_use_unknown_tool"));
        }
        let Some(session) = ComputerUseSession::from_scope(scope) else {
            return Err(McpClientError::client("computer_use_requires_thread"));
        };
        Ok(async move {
            self.call_with_images(&session, engine, tool, input, limit, true)
                .await
        })
    }
}

#[async_trait]
impl ComputerUseSessions for ComputerUse {
    fn tools(&self) -> Arc<[ComputerUseToolSpec]> {
        ComputerUse::tools(self)
    }

    fn pointer(&self) -> Option<String> {
        ComputerUse::pointer(self)
    }

    async fn call_tool(
        &self,
        scope: ResourceScope,
        engine: Option<&ComputerUseEngineBinding>,
        tool: &str,
        input: Value,
    ) -> Value {
        let limit = usize::try_from(MAX_OUTPUT_BYTES).unwrap_or(usize::MAX);
        match self.dispatch(&scope, engine, tool, input, limit) {
            Ok(call) => call.await.to_json(),
            Err(error) => json!({"ok": false, "code": error.stable_reason()}),
        }
    }

    fn bind_result_frame(&self, session: &ComputerUseSession, seq: u64, result_ref: &str) {
        ComputerUse::bind_result_frame(self, session, seq, result_ref);
    }

    fn result_image(
        &self,
        session: &ComputerUseSession,
        result_ref: &str,
    ) -> Option<ComputerUseImage> {
        let frame = self.result_frame(session, result_ref)?;
        Some(ComputerUseImage {
            mime_type: frame.mime_type.clone(),
            data: frame.data.clone(),
        })
    }

    fn session_view(&self, session: &ComputerUseSession, after_frame: Option<u64>) -> Value {
        json!({
            "enabled": self.attached().is_some(),
            "session": self.status(session),
            "frame": self.latest_frame(session, after_frame).as_deref(),
        })
    }

    fn viewer_state(&self, tenant_id: &TenantId, user_id: &UserId, viewer: Option<&str>) -> Value {
        ComputerUse::viewer_state(self, &(tenant_id.clone(), user_id.clone()), viewer)
    }

    async fn window_frame(
        &self,
        session: &ComputerUseSession,
        request: &ComputerUseFrameRequest,
    ) -> Value {
        ComputerUse::window_frame(
            self,
            session,
            request.window_id,
            request.width.unwrap_or(640),
            request.fps.unwrap_or(8.0),
            request.after_seq,
        )
        .await
    }

    async fn control(
        &self,
        session: &ComputerUseSession,
        action: ComputerUseControlAction,
        viewer: Option<&str>,
    ) -> Value {
        // Nothing to take over with no engine attached: a lease taken now
        // would only pause the next engine's first action. Stop and hand
        // back stay available (they only ever release).
        let enabled = self.attached().is_some();
        let status = match action {
            ComputerUseControlAction::Stop => self.stop(session).await,
            ComputerUseControlAction::TakeOver if !enabled => {
                return json!({"ok": false, "enabled": false, "session": self.status(session)});
            }
            ComputerUseControlAction::TakeOver => {
                self.take_over_as(session, viewer.unwrap_or("route"))
            }
            ComputerUseControlAction::HandBack => self.hand_back(session),
            // The caller's own session only (the route keys it by the
            // caller), whether or not an engine is attached: the setting is
            // the thread's, and outlives engine switches.
            ComputerUseControlAction::ReadOnlyOn | ComputerUseControlAction::ReadOnlyOff => {
                let on = action == ComputerUseControlAction::ReadOnlyOn;
                match self.set_read_only(session, on).await {
                    Ok(status) => status,
                    Err(error) => {
                        return json!({
                            "ok": false,
                            "enabled": enabled,
                            "error": error,
                            "session": self.status(session),
                        });
                    }
                }
            }
        };
        json!({"ok": true, "enabled": enabled, "session": status})
    }

    fn prewarm(&self, session: &ComputerUseSession, tool: Option<&str>) {
        ComputerUse::prewarm(self, session, tool);
    }

    fn refusal_before_approval(&self, session: &ComputerUseSession, tool: &str) -> Option<Value> {
        let acts = !self.attached()?.tool(tool)?.reads_only();
        (acts && self.read_only(session))
            .then(|| crate::ComputerUseOutcome::Refused(crate::RefusalCode::ReadOnly).to_json())
    }

    async fn thread_stopped(&self, tenant_id: &TenantId, thread_id: &ThreadId) {
        self.stop_thread(tenant_id, thread_id).await;
    }

    async fn turn_ended(&self, tenant_id: &TenantId, thread_id: &ThreadId) {
        ComputerUse::turn_ended(self, tenant_id, thread_id).await;
    }
}
