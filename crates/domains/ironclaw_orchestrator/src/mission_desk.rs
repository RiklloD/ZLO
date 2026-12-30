//! Mission Control as the engine reaches it ([`MissionDesk`], implemented by
//! the product tier, which owns the map): the state of things put before each
//! turn of Nova's thread, and what Nova on a linked computer asks of this one
//! ([`MISSION_PEER_TOOL`]).
//!
//! A linked computer's Nova sees the work of the whole computer, not only
//! what its link started, so every call needs a full link. What it may change
//! is what the person's own message asked for: a call from a run nobody
//! started by hand only reads. Which computer's Nova is answered at all is
//! `crate::device_roles`.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::environment_access::PeerLinkAccess;
use ironclaw_product_contracts::peer::{PeerCaller, PeerLinkSummary, PeerToolRequest};
use serde_json::Value;

use crate::engine::{Engine, Result};
use crate::error::OrchestratorError;
use crate::model::{Millis, ThreadRecord, ThreadScope, now_ms};
use crate::peer::{caller_key, peer_error};

/// The peer tool carrying one Mission Control request.
pub const MISSION_PEER_TOOL: &str = "t3_mission";

/// Mission Control, for the engine.
#[async_trait]
pub trait MissionDesk: Send + Sync {
    /// The state of things for a turn about to start on `thread`: a note for
    /// its system prompt, never part of the conversation. `None` for every
    /// thread but Nova's. `unattended`: the turn is not the person's message.
    async fn briefing(&self, thread: &ThreadRecord, unattended: bool) -> Option<String>;

    /// One request from Nova on a linked computer, already fenced.
    async fn answer(&self, scope: &ThreadScope, unattended: bool, input: Value) -> Result<Value>;

    /// See how things are on the linked computers and remember it, so one
    /// that goes away is still known as it last was.
    async fn look_around(&self) {}

    /// See whether something Nova owes the person is due, and wake her for
    /// it (`crate::promises`).
    async fn keep_promises(&self) {}
}

/// How often the linked computers are looked at with nobody asking.
const LOOK_AROUND_MS: Millis = 2 * 60 * 1000;

impl Engine {
    /// Plug in Mission Control (first call wins).
    pub fn set_mission_desk(&self, desk: Arc<dyn MissionDesk>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "first call wins by contract; a later wiring is ignored"
        )]
        let _ = self.mission_desk.set(desk);
    }

    /// [`MissionDesk::keep_promises`].
    pub async fn keep_novas_promises(&self) {
        if let Some(desk) = self.mission_desk.get() {
            desk.keep_promises().await;
        }
    }

    /// [`MissionDesk::look_around`], from time to time and beside the tick.
    pub(crate) fn look_around_when_due(&self) {
        let (Some(desk), true) = (self.mission_desk.get(), self.peer_links.get().is_some()) else {
            return;
        };
        let now = now_ms();
        if now - self.looked_around.load(Ordering::Relaxed) < LOOK_AROUND_MS {
            return;
        }
        self.looked_around.store(now, Ordering::Relaxed);
        let desk = Arc::clone(desk);
        tokio::spawn(async move { desk.look_around().await });
    }

    /// [`MissionDesk::briefing`] for `thread`.
    pub async fn mission_briefing(
        &self,
        thread: &ThreadRecord,
        unattended: bool,
    ) -> Option<String> {
        if !thread.host_tools_only() {
            return None;
        }
        self.mission_desk.get()?.briefing(thread, unattended).await
    }

    /// The linked computers work can be reached on now (not revoked, not
    /// expired). Empty when none is linked.
    pub async fn usable_links(&self) -> Result<Vec<PeerLinkSummary>> {
        if self.peer_links.get().is_none() {
            return Ok(Vec::new());
        }
        self.active_links().await
    }

    /// This computer's name, as linked ones know it.
    pub async fn local_label(&self) -> Option<String> {
        let (_, label) = self.peer_links.get()?.local_environment().await.ok()?; // silent-ok: a label only
        Some(label)
    }

    /// Whether `environment_id` answered lately; `None` when not known.
    pub fn answered_lately(&self, environment_id: &str) -> Option<bool> {
        self.peer_liveness.known(environment_id)
    }

    /// Ask Mission Control on `environment_id`. The call goes as far as the
    /// link itself does, whatever Nova's own access mode: what it carries is
    /// what the person asked for (`unattended` says when it is not, and the
    /// other side then only reads).
    pub async fn ask_mission(
        &self,
        thread: &ThreadId,
        environment_id: &str,
        unattended: bool,
        input: Value,
    ) -> Result<Value> {
        let origin_label = self.local_label().await;
        let mut request = PeerToolRequest {
            devices: self.as_sender(&input).await?,
            input,
            mode_limit: PeerLinkAccess::Full,
            caller_key: caller_key(thread),
            origin_label: origin_label.unwrap_or_else(|| "another machine".to_string()),
            unattended: Some(unattended),
        };
        let peers = self.peers()?;
        let mut outcome = peers
            .call_tool(environment_id, MISSION_PEER_TOOL, request.clone())
            .await;
        if let Ok(answer) = &outcome
            && self.is_still_coo(answer).await?
        {
            request.devices = self.devices().await?;
            outcome = peers
                .call_tool(environment_id, MISSION_PEER_TOOL, request)
                .await;
        }
        self.peer_liveness.record(environment_id, &outcome);
        outcome.map_err(peer_error)
    }

    /// The receiving side of [`Self::ask_mission`].
    pub(crate) async fn answer_mission(
        &self,
        scope: &ThreadScope,
        caller: &PeerCaller,
        input: Value,
    ) -> Result<Value> {
        if caller.access != PeerLinkAccess::Full {
            return Err(OrchestratorError::request(
                "peer_refused",
                format!(
                    "The link from {} has {} access here; seeing all work needs full access.",
                    caller.label,
                    caller.access.as_str()
                ),
            ));
        }
        if let Some(roles) = self.check_sender(caller, &input).await? {
            return Ok(roles);
        }
        let desk = self.mission_desk.get().ok_or_else(|| {
            OrchestratorError::request("unavailable", "Mission Control is not running here.")
        })?;
        desk.answer(scope, caller.unattended, input).await
    }
}
