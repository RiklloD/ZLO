//! The linked-computers note an agent's prompt carries while this
//! computer is linked to another (`prompts/linked_machines.md` plus a live
//! roster), read per turn by both prompt paths: the native loop's identity
//! context and the CLI runtimes' `TurnInput::linked_machines`. Also how
//! far a call there reaches (reads at the link's own access) and which
//! linked computers answered lately ([`Liveness`]).

use std::collections::HashMap;
use std::sync::Mutex as StdMutex;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::device_roles::DeviceRoles;
use ironclaw_product_contracts::environment_access::PeerLinkAccess;
use ironclaw_product_contracts::peer::{
    DeviceFacts, PeerLinkError, PeerLinkSummary, PeerToolRequest,
};
use serde_json::Value;

use crate::engine::{CallContext, Engine, Result};
use crate::model::{Millis, now_ms};
use crate::peer::{LinkOrigin, caller_key, peer_error};

/// How long a linked computer's last answer (or silence) is trusted.
const LIVENESS_TTL_MS: Millis = 30_000;

/// Which linked computers answered lately, from the calls already made:
/// in memory only, so neither a turn's roster nor `environment: "auto"`
/// waits on a probe.
#[derive(Default)]
pub(crate) struct Liveness(StdMutex<HashMap<String, (bool, Millis)>>);

impl Liveness {
    /// Note how a call to `environment_id` went. Only an answer (even a
    /// refusal) or silence says anything; a local failure says nothing.
    pub(crate) fn record<T>(
        &self,
        environment_id: &str,
        outcome: &std::result::Result<T, PeerLinkError>,
    ) {
        let online = match outcome {
            Ok(_) | Err(PeerLinkError::Refused(_) | PeerLinkError::Invalid(_)) => true,
            Err(PeerLinkError::Unreachable(_)) => false,
            Err(_) => return,
        };
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(environment_id.to_string(), (online, now_ms()));
    }

    /// Whether `environment_id` answered, when that is known lately.
    pub(crate) fn known(&self, environment_id: &str) -> Option<bool> {
        let map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        map.get(environment_id)
            .filter(|(_, at)| now_ms().saturating_sub(*at) < LIVENESS_TTL_MS)
            .map(|(online, _)| *online)
    }
}

/// Whether `tool` with `input` only reads there. A read reaches as far as
/// the link itself allows, and so does a message (`t3_thread` send);
/// everything else is also capped by the calling agent's own mode. Matches
/// the receiver's fence (`crate::peer_receiver`).
pub(crate) fn read_only_call(tool: &str, input: &Value) -> bool {
    let action = input["action"].as_str().unwrap_or_default();
    match tool {
        "t3_capabilities" => true,
        "t3_task" => matches!(action, "status" | "list"),
        "t3_thread" => matches!(
            action,
            "list" | "search" | "read" | "runs" | "lineage" | "worktree_status"
        ),
        "t3_schedule" | "t3_queue" => action == "list",
        // `fetch` writes a file locally and `send` writes remotely, so only
        // `list` and `read` are pure reads.
        "t3_files" => matches!(action, "list" | "read"),
        _ => false,
    }
}

impl Engine {
    /// The link `thread`'s work came over, when it did: a link's child, or
    /// that child's subagent.
    pub(crate) async fn linked_from(&self, thread: &ThreadId) -> Result<Option<LinkOrigin>> {
        if let Some(origin) = self.store.link_origin(thread).await? {
            return Ok(Some(origin));
        }
        match self.store.task_for_child(thread).await? {
            Some(task) => self.store.link_origin(&task.root_thread).await,
            None => Ok(None),
        }
    }

    /// How far a read or a message by `thread` reaches: the link's own
    /// access, unless the thread is linked work here (never further than its
    /// link).
    async fn read_mode(&self, thread: &ThreadId) -> PeerLinkAccess {
        match self.linked_from(thread).await {
            Ok(Some(origin)) => origin.access,
            Ok(None) => PeerLinkAccess::Full,
            Err(error) => {
                tracing::debug!(%error, "link origin unreadable; call capped by the caller's mode");
                self.caller_mode(thread).await
            }
        }
    }

    /// `input` of a `t3_thread` send to another computer, its message headed
    /// by who wrote it and how to answer. A task's own child there gets the
    /// plain message: it knows its caller, and its reply is followed back.
    pub(crate) async fn signed_message(
        &self,
        ctx: &CallContext,
        environment_id: &str,
        mut input: Value,
    ) -> Result<Value> {
        let text = input["message"].as_str().unwrap_or_default().trim();
        let child = input["thread"].as_str().unwrap_or_default();
        if text.is_empty() || self.has_remote_child(environment_id, child).await? {
            return Ok(input);
        }
        let (id, label) = self
            .peers()?
            .local_environment()
            .await
            .map_err(peer_error)?;
        let signed = format!(
            "Message from an agent on {label}. To answer: `t3_thread` `send`, `environment` \
             \"{}\", `thread` \"{}\".\n\n{text}",
            id.as_str(),
            ctx.thread_id.as_str(),
        );
        input["message"] = Value::String(signed);
        Ok(input)
    }

    /// The request carrying `ctx`'s `tool` call to another computer.
    pub(crate) async fn peer_request(
        &self,
        ctx: &CallContext,
        tool: &str,
        input: Value,
    ) -> Result<PeerToolRequest> {
        let origin_label = match self.peers()?.local_environment().await {
            Ok((_, label)) => label,
            Err(_) => "another machine".to_string(), // silent-ok: a label only
        };
        // A message reaches as far as the link, as one between two threads
        // here does; the thread it goes to keeps its own permissions.
        let message = tool == "t3_thread" && input["action"] == "send";
        let mode_limit = if message || read_only_call(tool, &input) {
            self.read_mode(&ctx.thread_id).await
        } else {
            self.caller_mode(&ctx.thread_id).await
        };
        Ok(PeerToolRequest {
            input,
            mode_limit,
            caller_key: caller_key(&ctx.thread_id),
            origin_label,
            unattended: Some(self.caller_unattended(ctx)),
            devices: None,
        })
    }

    /// `ctx`'s `tool` call on `environment_id`, noting whether it answered.
    pub(crate) async fn call_peer(
        &self,
        ctx: &CallContext,
        environment_id: &str,
        tool: &str,
        input: Value,
    ) -> Result<Value> {
        let request = self.peer_request(ctx, tool, input).await?;
        let outcome = self.peers()?.call_tool(environment_id, tool, request).await;
        self.peer_liveness.record(environment_id, &outcome);
        outcome.map_err(peer_error)
    }

    /// The links calls can use now: not revoked, not expired.
    pub(crate) async fn active_links(&self) -> Result<Vec<PeerLinkSummary>> {
        let now = now_ms();
        let links = self.peers()?.links().await.map_err(peer_error)?;
        Ok(links
            .into_iter()
            .filter(|l| !l.revoked && l.expires_at.timestamp_millis() > now)
            .collect())
    }

    /// The linked-computers note for an agent's prompt: what other
    /// computers it can reach and how, with a live roster. `None` when no
    /// link is wired or active, so a lone computer's prompt carries none.
    pub async fn linked_machines_note(&self) -> Option<String> {
        let peers = self.peer_links.get()?;
        let links = match self.active_links().await {
            Ok(links) => links,
            Err(error) => {
                tracing::debug!(%error, "linked computers unreadable; prompt note left out");
                return None;
            }
        };
        if links.is_empty() {
            return None;
        }
        let roles = match self.devices().await {
            Ok(devices) => devices.map(|devices| devices.roles).unwrap_or_default(),
            Err(error) => {
                tracing::debug!(%error, "roles unreadable; the roster marks none");
                DeviceRoles::default()
            }
        };
        let (here_id, here) = match peers.local_environment().await {
            Ok((id, label)) => (id.into_inner(), label),
            Err(_) => (String::new(), "this computer".to_string()), // silent-ok: a label only
        };
        let mut roster = format!(
            "This computer: {here}{}{}.\nLinked:",
            device_text(&peers.local_device()),
            part_text(&roles, &here_id)
        );
        for link in &links {
            let seen = match self.peer_liveness.known(&link.environment_id) {
                Some(true) => ", online",
                Some(false) => ", offline (did not answer lately)",
                None => "",
            };
            roster.push_str(&format!(
                "\n- {}{}{}: {} access{seen}",
                link.label,
                device_text(&link.device),
                part_text(&roles, &link.environment_id),
                link.access.as_str()
            ));
        }
        Some(format!("{}\n\n{roster}", LINKED_MACHINES_PROMPT.trim()))
    }
}

/// How agents see the network of linked computers (only when one is linked).
const LINKED_MACHINES_PROMPT: &str = include_str!("../prompts/linked_machines.md");

/// `, where Nova runs`, or nothing for a computer without a part.
fn part_text(roles: &DeviceRoles, environment_id: &str) -> &'static str {
    match (roles.is_coo(environment_id), roles.is_shell(environment_id)) {
        (true, true) => ", where Nova runs and the person works from",
        (true, false) => ", where Nova runs",
        (false, true) => ", the one the person works from",
        (false, false) => "",
    }
}

/// ` (macos aarch64, host mbp)`, or nothing when the facts are unknown.
fn device_text(device: &DeviceFacts) -> String {
    let mut parts: Vec<&str> = [device.os.as_deref(), device.arch.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    let host = device.hostname.as_deref().map(|h| format!("host {h}"));
    if let Some(host) = host.as_deref() {
        parts.push(host);
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join(", "))
    }
}
