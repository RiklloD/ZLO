//! What a linked environment's tool calls may do here ([`PeerReceiver`],
//! `crate::peer`): the access fence per tool and action, the link's hidden
//! parent, and each calling thread's own share of the link's task cap.

use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::environment_access::PeerLinkAccess;
use ironclaw_product_contracts::peer::PeerCaller;
use serde_json::Value;

use crate::delegation::DelegateRequest;
use crate::engine::{CallContext, Engine, Result};
use crate::error::OrchestratorError;
use crate::model::*;
use crate::peer::{LinkOrigin, PeerReceiver, link_thread_id};

/// How many calling threads' worth of tasks one link carries at once: each
/// calling thread gets the per-parent cap, the link this many times it.
const LINK_CALLERS_MAX: usize = 4;

/// `t3_thread` actions that only read.
fn thread_read(action: &str) -> bool {
    matches!(
        action,
        "runs" | "lineage" | "worktree_status" | "read" | "list"
    )
}

impl Engine {
    /// Room for one more task of `origin`'s calling thread under a link's
    /// hidden parent: every calling thread there gets `cap` live tasks of
    /// its own, so one busy thread never starves another; the link as a
    /// whole carries [`LINK_CALLERS_MAX`] times that.
    pub(crate) async fn link_task_room(
        &self,
        active: &[TaskRecord],
        origin: &LinkOrigin,
        cap: u32,
    ) -> Result<()> {
        let cap = cap as usize;
        let total = cap.saturating_mul(LINK_CALLERS_MAX);
        if active.len() >= total {
            return Err(OrchestratorError::request(
                "too_many_tasks",
                format!(
                    "{} tasks from {} are already active on this computer.",
                    active.len(),
                    origin.label
                ),
            ));
        }
        let mut mine = 0;
        for task in active {
            let Some(child) = &task.child_thread else {
                continue;
            };
            let key = self
                .store
                .link_origin(child)
                .await?
                .and_then(|o| o.caller_key);
            if key.is_some() && key == origin.caller_key {
                mine += 1;
            }
        }
        if mine >= cap {
            return Err(OrchestratorError::request(
                "too_many_tasks",
                format!("{mine} delegated tasks are already active for this thread."),
            ));
        }
        Ok(())
    }
}

impl PeerReceiver {
    pub(crate) async fn run(&self, caller: &PeerCaller, tool: &str, input: Value) -> Result<Value> {
        let engine = &self.engine;
        let link_thread = link_thread_id(caller.device_id.as_str())?;
        let origin = LinkOrigin {
            device_id: caller.device_id.as_str().to_string(),
            label: caller.label.clone(),
            access: caller.access,
            caller_key: None,
        };
        let mut parent = ThreadRecord::new(
            link_thread.clone(),
            self.scope.clone(),
            engine.default_runtime.clone(),
        );
        parent.title = Some(format!("Linked from {}", caller.label));
        engine.store.ensure_thread(&parent).await?;
        engine.store.put_link_origin(&link_thread, &origin).await?;
        let ctx = CallContext {
            thread_id: link_thread.clone(),
            scope: self.scope.clone(),
            provider: None,
            run_id: None,
            // A call an unattended run made on the other side (a schedule
            // or automation there, or what one started) runs unattended
            // here too: what it delegates, sends or queues is marked.
            unattended: caller.unattended,
            model: None,
        };
        let operate = caller.access >= PeerLinkAccess::Operate;
        let full = caller.access == PeerLinkAccess::Full;
        let refuse = |what: &str| {
            Err(OrchestratorError::request(
                "peer_refused",
                format!(
                    "The link from {} has {} access here, which does not allow {what}.",
                    caller.label,
                    caller.access.as_str()
                ),
            ))
        };
        let action = input["action"].as_str().unwrap_or_default().to_string();
        match tool {
            "t3_capabilities" => engine.capabilities(&ctx).await,
            crate::mission_desk::MISSION_PEER_TOOL => {
                engine.answer_mission(&self.scope, caller, input).await
            }
            "t3_task" => {
                if action == "cancel" && !operate {
                    return refuse("stopping tasks");
                }
                engine.call_tool_checked(tool, &ctx, &input).await
            }
            "t3_delegate" => {
                if !operate {
                    return refuse("starting tasks");
                }
                let mut req: DelegateRequest = serde_json::from_value(input.clone())
                    .map_err(|e| OrchestratorError::invalid(format!("invalid arguments: {e}")))?;
                // The sender's conversation rides in the brief (`handoff_context`).
                if let Some(context) = input["handoff_context"]
                    .as_str()
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                {
                    req.task = format!("{context}\n\nTask:\n{}", req.task);
                }
                req.context = Some("brief".into());
                req.peer_origin = Some(LinkOrigin {
                    caller_key: Some(caller.caller_key.clone()),
                    ..origin
                });
                engine.delegate(&ctx, req).await
            }
            "t3_thread" if matches!(action.as_str(), "list" | "search") => {
                // Below full access: only the threads this link started.
                let fence = (!full).then_some(&link_thread);
                let query = match action.as_str() {
                    "search" => Some(
                        input["query"]
                            .as_str()
                            .filter(|q| !q.trim().is_empty())
                            .ok_or_else(|| OrchestratorError::invalid("query is required"))?,
                    ),
                    _ => None,
                };
                let limit = crate::thread_reads::limit_arg(&input);
                engine.thread_list(&self.scope, fence, limit, query).await
            }
            // Host filesystem access requires at least `operate` link access
            // (`read_only` is restricted to capabilities, tasks, and link threads).
            "t3_files" => {
                if !operate {
                    return refuse("accessing host files");
                }
                crate::peer_files::serve(&input).await
            }
            // Moving a thread away from this computer is not fenced to the
            // link's own threads: only a full link may ask it.
            "t3_thread" if action == "move" => {
                if !full {
                    return refuse("moving threads from another computer (that needs full access)");
                }
                engine.call_tool_checked(tool, &ctx, &input).await
            }
            "t3_thread" | "t3_queue" => {
                let reading = match tool {
                    "t3_thread" => thread_read(&action),
                    _ => action == "list",
                };
                if !reading && !operate {
                    return refuse("changing threads");
                }
                let Some(thread) = input["thread"].as_str().filter(|t| !t.trim().is_empty()) else {
                    return Err(OrchestratorError::invalid(
                        "Name the thread: a linked environment has no thread of its own here.",
                    ));
                };
                let thread = ThreadId::new(thread)?;
                // Linked work may always write back to the thread it works for.
                let fenced = !full
                    && !engine.under_link(&thread, &link_thread).await?
                    && !(tool == "t3_thread"
                        && action == "send"
                        && engine.delegated_to(&thread, &caller.caller_key).await?);
                if fenced {
                    return refuse("threads it did not start");
                }
                engine.call_tool_checked(tool, &ctx, &input).await
            }
            "t3_schedule" => {
                if !full {
                    if action != "list" {
                        return refuse("changing schedules");
                    }
                    // Listing only: webhook URLs (which fire a run) stay masked.
                    return engine.schedule_list_for(&self.scope).await;
                }
                // A program is approved on the computer it runs on.
                if ["script", "uses", "input"]
                    .iter()
                    .any(|field| input.get(field).is_some_and(|given| !given.is_null()))
                {
                    return Err(OrchestratorError::invalid(
                        "A script automation is made on the computer it runs on: hand that to an \
                         agent there (t3_delegate with environment).",
                    ));
                }
                engine.call_tool_checked(tool, &ctx, &input).await
            }
            // `zlo_script` too, at any access: a script acts as a thread and in
            // its folder, and a link has neither here.
            other => Err(OrchestratorError::invalid(format!(
                "{other} cannot run through a link."
            ))),
        }
    }
}
