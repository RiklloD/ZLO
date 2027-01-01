//! Model-facing tools: `t3_capabilities`, `t3_delegate`, `t3_task`,
//! `t3_thread`, `t3_queue`, `t3_schedule` — the T3 orchestrator surface, same semantics as
//! the t3code plugin — `zlo_script` (`crate::scripts`) and `zlo_game` (`crate::games`). Hosts register each [`ToolSpec`] with their tool
//! system and route calls to [`Engine::call_tool`]. Every call returns a
//! JSON document; correctable failures come back as `{ok: false, error,
//! message}` so the model can adapt instead of the run ending.

use ironclaw_host_api::ids::ThreadId;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::admission::Sender;
use crate::delegation::{DelegateRequest, Target};
use crate::engine::{CallContext, Engine, Result};
use crate::error::OrchestratorError;
use crate::model::*;
use crate::runtime::SteerHow;
use crate::worktree::{MergeStrategy, OnConflict};

/// How agents in orchestrated threads start subagents: only through these
/// tools. Runtimes whose agent has its own subagent tools add it to the
/// system prompt next to switching those tools off.
pub const DELEGATION_PROMPT: &str = include_str!("../prompts/delegation.md");

pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: fn() -> Value,
}

fn target_schema() -> Value {
    json!({
        "type": "object",
        "description": "Provider/model for the child. Omit to inherit this thread's. Pick from t3_capabilities.",
        "properties": {
            "provider": {"type": "string", "description": "Provider slug from t3_capabilities."},
            "model": {"type": "string", "description": "A model advertised by that provider. Provider alone picks its first model."},
            "reasoning_effort": {"type": "string", "description": "Optional effort, e.g. low, medium, high."},
            "profile": {"type": "string", "description": "t3_delegate with context='brief' only: run the child as this profile (name from t3_capabilities). Omit to keep this thread's profile."}
        }
    })
}

/// `environment` on every tool that can run on a linked machine.
fn environment_prop() -> Value {
    json!({"type": "string", "description": "Run on a linked machine (id or label from t3_capabilities' environments); omit for this machine. t3_delegate also takes 'auto': the machine with the most headroom. On another machine, context='inherit' sends this conversation along as text, and this thread's git folder travels too where the environment supports it (Verpin cloud): its pushed base plus the unpushed commits, uncommitted and untracked files (secrets like .env are left out). When such a task completes, the changes made there are applied back to this folder as uncommitted changes (the result says so, or names the branch when the folder changed meanwhile), so a follow-up is simply the next delegation. Use another machine for heavy work this one should not carry: long builds and test suites (Rust especially), parallel tasks, work that should go on while this computer sleeps. A cloud environment picks its machine from the folder; a line `machine: large|xlarge|max` in the task asks for more."})
}

/// Add `environment` to a tool schema's properties.
fn with_environment(mut schema: Value) -> Value {
    if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        props.insert("environment".into(), environment_prop());
    }
    schema
}

pub const TOOLS: [ToolSpec; 11] = [
    ToolSpec {
        name: "t3_capabilities",
        description: "T3 orchestrator: list the providers and models this thread can delegate to, the inherited provider/model, and orchestration features and limits. Call before choosing a target for t3_delegate.",
        schema: || with_environment(json!({"type": "object", "properties": {}})),
    },
    ToolSpec {
        name: "t3_delegate",
        description: "T3 orchestrator: start one subagent, the only way to start one (never a built-in subagent/agent/task tool). It runs in a thread the user can see and steer. context='brief' (default): the child knows only `task`. async (default) returns a taskId with `next`: the result arrives here as a new turn, so end your turn instead of polling. Each review round is a new call with the full brief, prior findings and objections. Parallel code editors: isolation='worktree'.",
        schema: || {
            with_environment(json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "The child's task. With context='brief' it is all the child knows, so make it self-contained."},
                    "context": {"type": "string", "enum": ["inherit", "brief"], "description": "inherit: the child also gets this conversation so far (same profile; on another environment it travels as text with the same provider/model). brief (default): only the task."},
                    "isolation": {"type": "string", "enum": ["shared", "worktree"], "description": "shared (default): the child works in this thread's folder (its worktree, when it has one). worktree: its own git worktree on a new zlo/<slug> branch from this folder's committed HEAD; uncommitted edits here are not in it; needs a git repo; .zlo/worktree.toml setup runs after the person approves. The child commits what should merge; a clean worktree is removed when it ends, one with changes is kept for t3_thread merge_worktree."},
                    "title": {"type": "string", "description": "Short label shown in the UI."},
                    "remote_checkout": {"type":"boolean","description":"Set true only for a self-contained implementation, test or review of pushed repository content. No local files, parent history, local tools, target or worktree. The scheduler may run it on the profile’s approved subscription cloud under pressure."},
                    "role": {"type": "string", "enum": ["implementation", "research", "review", "design", "test", "general"]},
                    "target": target_schema(),
                    "machine": {"type": "string", "description": "With environment= a cloud that offers machine sizes (its t3_capabilities lists them, what each is for and costs): the size to run on, picked for the work (e.g. a Rust build bigger than a docs edit). Its owner may cap it; a bigger ask runs on the cap. Ignored elsewhere."},
                    "mode": {"type": "string", "enum": ["async", "wait"], "description": "async (default). wait only when this turn needs the result; it blocks until done or timeout_s."},
                    "timeout_s": {"type": "number", "description": "Wait budget for mode=wait (default 600). A timeout does not stop the child."},
                    "client_request_id": {"type": "string", "description": "Stable per logical request; retries return the same task."}
                },
                "required": ["task"]
            }))
        },
    },
    ToolSpec {
        name: "t3_task",
        description: "T3 orchestrator: delegated tasks of this thread. status: one task (workState, provider/model, usage, summary = result or error); do not call it on a running task, its completion wakes you; reading a finished result marks it delivered. list: this thread's tasks. cancel: asks the child and the tasks it delegated to stop, e.g. a task you replace; cancelRequested on a live task means not stopped yet (another machine can refuse). land: apply a completed task's changes from another machine to this folder, when its result says they are waiting. A task whose child waits on the person there reads workState=waiting_for_input with awaiting (approval, auth, question).",
        schema: || {
            with_environment(json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["status", "list", "cancel", "land", "changes"]},
                    "task_id": {"type": "string"},
                    "reason": {"type": "string"}
                },
                "required": ["action"]
            }))
        },
    },
    ToolSpec {
        name: "t3_thread",
        description: "T3 orchestrator thread operations. action=search finds threads whose title or starting brief matches query (same fence and fields as list; environment='all' searches this computer and every linked one, each result naming its environment). action=list returns the newest threads you may see (on another environment: those its link started, unless it has full access), each with threadId, title, state and parentThreadId; limit (default 20, max 50). action=read returns a thread's latest messages, tool calls and tool results included, oldest first; limit (default 20, max 100). Use list then read to find and follow threads on another environment, then send to message or drive one (over a full link any thread, not only those you started). action=runs lists a thread's runs (turns) with status and token usage. action=fork branches a thread from a run (default: latest) into a new thread that receives a portable context handoff; target may pick a different provider/model. action=merge_back brings a fork's work since the fork point back into its source thread (or target_thread). action=lineage shows forks and merges. action=send messages another thread: mode auto (start idle / steer active), queue (durable follow-up), steer (inject into the active turn) or restart (redirect the active turn). action=worktree_status shows a thread's git worktree (branch, path, ahead/behind this checkout, dirty files). action=merge_worktree brings a finished child's worktree branch into the checkout it was made from (strategy merge|squash|cherry_pick). It refuses a worktree with uncommitted changes (nothing is committed for anyone) or whose HEAD left its branch with work on it, and a checkout with uncommitted tracked changes or a merge/rebase in progress; a merge that does not finish is rolled back (conflicts too, unless on_conflict='leave') and comes back as an error listing the files. action=remove_worktree removes the folder: refused while it has uncommitted changes; a branch with unmerged commits is kept and archived. action=move carries thread (its conversation, files and git state) to the linked computer to_environment (label or id), where it continues; refused while it is working, and a thread cannot move itself during its own turn. Omit thread to act on this thread.",
        schema: || {
            with_environment(json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["search", "list", "read", "runs", "fork", "merge_back", "lineage", "send", "worktree_status", "merge_worktree", "remove_worktree", "move"]},
                    "limit": {"type": "integer", "description": "search/list/read: how many threads or messages."},
                    "query": {"type": "string", "description": "search: words to find in thread titles and briefs."},
                    "thread": {"type": "string", "description": "Thread id; defaults to this thread."},
                    "run": {"type": "integer", "description": "Run ordinal (1-based) for fork/merge_back; default latest."},
                    "title": {"type": "string"},
                    "target": target_schema(),
                    "target_thread": {"type": "string", "description": "merge_back destination; default the fork's source."},
                    "message": {"type": "string"},
                    "mode": {"type": "string", "enum": ["auto", "queue", "steer", "restart"]},
                    "strategy": {"type": "string", "enum": ["merge", "squash", "cherry_pick"], "description": "merge_worktree: how the branch lands (default merge, a --no-ff merge commit)."},
                    "on_conflict": {"type": "string", "enum": ["abort", "leave"], "description": "merge_worktree: abort (default) restores the checkout; leave keeps the conflicted merge there."},
                    "to_environment": {"type": "string", "description": "move: the linked computer (label or id) the thread goes to. Not `environment`, which runs this call on another computer."}
                },
                "required": ["action"]
            }))
        },
    },
    ToolSpec {
        name: "t3_queue",
        description: "T3 orchestrator durable message queue for a thread: follow-ups that survive restarts and run in order when the thread is idle. Actions: list, add (text), edit (id, text), reorder (id, before_id or null = end), remove (id), clear, hold / release (pause or resume draining), promote (id; deliver into the active turn as a steer, or how='restart' to redirect it). A user Stop holds the queue until the next message.",
        schema: || {
            with_environment(json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "add", "edit", "reorder", "remove", "clear", "hold", "release", "promote"]},
                    "thread": {"type": "string"},
                    "id": {"type": "string"},
                    "text": {"type": "string"},
                    "before_id": {"type": ["string", "null"]},
                    "how": {"type": "string", "enum": ["steer", "restart"]}
                },
                "required": ["action"]
            }))
        },
    },
    ToolSpec {
        name: "t3_schedule",
        description: "Automations that run even when no turn is active. Asked to watch, poll, remind or change something on a clock? Give it a `script` first: it runs by itself and costs no tokens, and wakes you (zlo.wake) only when there is something to do. Use `prompt` only when every run needs a model. action=create with script (a zlo_script program; read zlo_script action=guide topic=automations first; uses and input as there) or prompt, and schedule as an OBJECT: {type:'interval', everyMs:3600000} (at least 60000; scripts 5000), {type:'fixed_time', timeOfDay:'09:00', weekdays:[1,2,3,4,5], timezone:'Europe/Zurich'} (0=Sunday; timezone defaults to the backend's local zone), {type:'cron', expression:'0 9 * * MON-FRI', timezone:'Europe/Zurich'} (5-field cron; write weekdays as names, numbers count 1=Sunday), {type:'event', on:'turn_completed'|'turn_stopped', thread?:id} (when a turn a person started ends), {type:'manual'} (run_now, or zlo.again from its script) or {type:'webhook'} (runs per request to the returned loopback webhookUrl; a script reads the request in zlo.input().at('webhook'), a prompt through {{body.path}}, {{headers.name}}, {{query.name}}, {{body}}, {{request}}; optional signature {header, encoding:'hex'|'base64', prefix, secret} for HMAC-SHA256, or generate:true instead of secret to have the backend make one the user reveals on the Automations page). A script that does not compile is refused with its diagnostics; one that fails 3 times in a row pauses and wakes this thread. Prompts and wakes post into THIS thread by default as a queued message (bind_to_current_thread=true; it waits while the thread is busy or stopped); false starts a fresh thread each time. Report nextRunAt. Also: list, update (id + fields; enabled=false pauses; create also takes enabled; an existing webhook signature can only be changed by the user on the Automations page), delete (id), run_now (id). Runs happen with nobody watching, so they get no computer use unless the person turned on Allow reading the screen for a prompt schedule on the Automations page (computerUseReads in its view). You cannot turn it on: computer_use_reads only takes [] (off). Changing a reading schedule's prompt, schedule or thread turns it off; ask the person to turn it on again.",
        schema: || {
            with_environment(json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["create", "list", "update", "delete", "run_now"]},
                    "id": {"type": "string"},
                    "script": {"type": "string", "description": "A zlo_script program that runs in place of a prompt. Not together with prompt."},
                    "uses": {"type": "array", "items": {"type": "string"}, "description": "script: what it reaches beyond what its text spells out, as in zlo_script."},
                    "input": {"description": "script: any JSON; its runs read it as zlo.input().at('args')."},
                    "prompt": {"type": "string"},
                    "title": {"type": "string"},
                    "schedule": {"type": "object"},
                    "bind_to_current_thread": {"type": "boolean"},
                    "enabled": {"type": "boolean"},
                    "signature": {"type": ["object", "null"]},
                    "client_request_id": {"type": "string"},
                    "computer_use_reads": {"type": "array", "items": {"type": "string"}}
                },
                "required": ["action"]
            }))
        },
    },
    ToolSpec {
        name: "t3_files",
        description: "Files on a linked computer (environment is required): action=list a folder's entries; read a text file's lines (offset 1-based, limit up to 2000; at most 256 KiB of text); fetch copies a file there (up to 8 MiB) to a new dest_path here; send copies a file here (path, up to 8 MiB) to a new dest_path there. list/read/fetch work at any link access, send needs operate or full. Paths are absolute or start with ~/ (that computer's home). Files are only created, never overwritten. Keys, tokens, .env files, credentials, databases and ZLO's own data are refused on both ends. To change files there, t3_delegate.",
        schema: || {
            with_environment(json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "read", "fetch", "send"]},
                    "path": {"type": "string", "description": "Absolute path on that computer, or ~/... (send: the file on this computer)."},
                    "offset": {"type": "integer", "description": "read: first line (1-based, default 1)."},
                    "limit": {"type": "integer", "description": "read: how many lines (default 400, max 2000)."},
                    "dest_path": {"type": "string", "description": "fetch: path on this computer for the copy; send: path on that computer. Must not exist yet."}
                },
                "required": ["action", "path", "environment"]
            }))
        },
    },
    ToolSpec {
        name: "t3_request_secret",
        description: "Ask the person for one secret (token, password, key) in a private card they can answer from any of their devices, instead of in the chat. One secret per call; never combine values. The value never enters the conversation. delivery='secretRef' (default): returns a one-use secretRef to pass to a tool that accepts one (e.g. t3_schedule signature {secret_ref}); you never see the value. delivery='file': returns an owner-only file path for commands, e.g. `sudo -S -p '' cmd < \"$file\"` or `$(cat \"$file\")` inside the command; never print it; it is deleted after 24 hours. Values that belong together (an email and a password) go in one card with fields (up to 8, each {name, label, placeholder?, secret?}; secret:false shows the typed value); the answer then has secretRefs or files keyed by field name. Blocks until answered, declined or timeout_ms (default 10 minutes). If the person already pasted the value in this thread, pass it as value instead (no card).",
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "label": {"type": "string", "description": "Card title, e.g. 'Deploy token'."},
                    "reason": {"type": "string", "description": "What it is for and where to get it."},
                    "url": {"type": "string", "description": "Sign-in or setup page for the value, shown as a button."},
                    "placeholder": {"type": "string"},
                    "delivery": {"type": "string", "enum": ["secretRef", "file"]},
                    "value": {"type": "string", "description": "Only a value the person pasted in this thread."},
                    "timeout_ms": {"type": "integer", "description": "1000..3600000, default 600000."},
                    "fields": {
                        "type": "array",
                        "maxItems": 8,
                        "description": "Several values in one card. Omit for one value.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string", "description": "Key in the answer: a-z, 0-9, '_' or '-'."},
                                "label": {"type": "string"},
                                "placeholder": {"type": "string"},
                                "secret": {"type": "boolean", "description": "false shows the typed value, e.g. an email. Default true."}
                            },
                            "required": ["name", "label"]
                        }
                    }
                },
                "required": ["label", "reason"]
            })
        },
    },
    ToolSpec {
        name: "t3_environment_link",
        description: "Ask the person to link another of their machines (e.g. 'delegate this to my vps') so tools can run there with environment. Shows a card where they pick the machine and the access (read_only, operate, full) and paste a pairing code from it when needed; blocks until they answer or timeout_ms. Pass hint with their words for the machine; pass url only for an address they gave you (https, Tailscale, LAN or loopback), never a guess. Returns {status:'linked', environmentId, label, access}.",
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "hint": {"type": "string", "description": "The person's words for the machine, e.g. 'vps'."},
                    "environment_id": {"type": "string", "description": "A known machine's id, when mentioned."},
                    "url": {"type": "string", "description": "Only an address the person gave."},
                    "access": {"type": "string", "enum": ["read_only", "operate", "full"], "description": "Access to ask for; the person may lower it."},
                    "timeout_ms": {"type": "integer"}
                }
            })
        },
    },
    ToolSpec {
        name: "zlo_script",
        description: "Run one short program in place of many tool calls: it calls tools, commands and web pages, filters and joins the answers, and only what it hands over reaches you. Use it for several calls in a row, loops, or large output you need little of. `code` is the body of a program in Blood:\n\
let prs = zlo.sh_json(\"gh pr list --json number,title,isDraft\")?\n\
let open = zlo.list()\n\
for pr in prs.items() {\n    if !pr.bool(\"isDraft\") { open.push(pr.str(\"title\")) }\n}\n\
zlo.out(open)\n\
Read action=guide once before your first script (topics: api, json, language, examples, automations). action=check compiles without running, action=tools finds tools a script can call. To run a script on a clock or an event, give it to t3_schedule.",
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["run", "check", "tools", "guide"], "description": "Default run."},
                    "code": {"type": "string", "description": "run, check: the program."},
                    "input": {"description": "run: any JSON, read with zlo.input()."},
                    "uses": {"type": "array", "items": {"type": "string"}, "description": "What the program reaches beyond the commands, tools and hosts written out in it: http:<host>, http:*, tool:<name>, sh, inbox, notify."},
                    "timeout_s": {"type": "number", "description": "run: default 120, at most 600."},
                    "query": {"type": "string", "description": "tools: words to look for."},
                    "limit": {"type": "integer", "description": "tools: default 10, at most 50."},
                    "topic": {"type": "string", "description": "guide: omit for the overview."}
                }
            })
        },
    },
    ToolSpec {
        name: ironclaw_product_contracts::games::GAME_TOOL,
        description: crate::games::DESCRIPTION,
        schema: crate::games::schema,
    },
];

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct TaskArgs {
    action: String,
    task_id: Option<String>,
    reason: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ThreadArgs {
    action: String,
    thread: Option<String>,
    run: Option<usize>,
    title: Option<String>,
    target: Option<Target>,
    target_thread: Option<String>,
    message: Option<String>,
    mode: Option<String>,
    strategy: Option<String>,
    on_conflict: Option<String>,
    limit: Option<usize>,
    query: Option<String>,
    to_environment: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct QueueArgs {
    action: String,
    thread: Option<String>,
    id: Option<String>,
    text: Option<String>,
    before_id: Option<String>,
    how: Option<String>,
}

fn args<T: serde::de::DeserializeOwned + Default>(raw: &Value) -> Result<T> {
    if raw.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(raw.clone())
        .map_err(|e| OrchestratorError::invalid(format!("invalid arguments: {e}")))
}

fn thread_arg(raw: Option<&str>, ctx: &CallContext) -> Result<ThreadId> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => Ok(ThreadId::new(id)?),
        None => Ok(ctx.thread_id.clone()),
    }
}

fn required<'a>(value: &'a Option<String>, field: &str) -> Result<&'a str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| OrchestratorError::invalid(format!("{field} is required")))
}

impl Engine {
    /// Run one tool call. Never fails: errors become the T3 error document.
    pub async fn call_tool(&self, name: &str, ctx: &CallContext, input: &Value) -> Value {
        match self.dispatch_tool(name, ctx, input).await {
            Ok(value) => value,
            Err(error) => {
                if !error.is_correctable() {
                    tracing::warn!(tool = name, %error, "orchestrator tool failed");
                }
                error.to_tool_json()
            }
        }
    }

    /// Run one tool call that arrived over a peer link: never forwarded
    /// again (linked work cannot use this machine's own links).
    pub(crate) async fn call_tool_checked(
        &self,
        name: &str,
        ctx: &CallContext,
        input: &Value,
    ) -> Result<Value> {
        let mut input = input.clone();
        if let Some(map) = input.as_object_mut() {
            map.remove("environment");
        }
        self.dispatch_local(name, ctx, &input).await
    }

    async fn dispatch_tool(&self, name: &str, ctx: &CallContext, input: &Value) -> Result<Value> {
        // A linked machine can send the working copy before delegate()
        // runs. A pushed-checkout brief must never take that path.
        if name == "t3_delegate"
            && input["remote_checkout"] == true
            && !input["environment"].is_null()
        {
            return Err(OrchestratorError::invalid(
                "Omit environment for remote_checkout.",
            ));
        }
        if let Some(forwarded) = self.forward_tool(name, ctx, input).await {
            return forwarded;
        }
        self.dispatch_local(name, ctx, input).await
    }

    async fn dispatch_local(&self, name: &str, ctx: &CallContext, input: &Value) -> Result<Value> {
        self.ensure_thread(&ctx.thread_id, &ctx.scope, None).await?;
        match name {
            "t3_capabilities" => self.capabilities(ctx).await,
            "t3_delegate" => self.delegate(ctx, args::<DelegateRequest>(input)?).await,
            "t3_task" => {
                let a: TaskArgs = args(input)?;
                match a.action.as_str() {
                    "list" => self.task_list(&ctx.thread_id).await,
                    "status" => {
                        self.task_status(ctx, &TaskId::new(required(&a.task_id, "task_id")?)?)
                            .await
                    }
                    "cancel" => {
                        let reason = a.reason.as_deref().unwrap_or("cancelled by parent agent");
                        self.cancel_task(
                            ctx,
                            &TaskId::new(required(&a.task_id, "task_id")?)?,
                            reason,
                        )
                        .await
                    }
                    "land" => {
                        let id = TaskId::new(required(&a.task_id, "task_id")?)?;
                        let task = self.require_task(&id).await?;
                        self.owned_thread(&task.parent_thread, &ctx.scope).await?;
                        self.land_task(&task).await
                    }
                    "changes" => {
                        let id = TaskId::new(required(&a.task_id, "task_id")?)?;
                        let task = self.visible_task(&id, &ctx.thread_id).await?;
                        self.task_changes(&task).await
                    }
                    _ => Err(OrchestratorError::invalid(
                        "action must be status, list, cancel, land or changes",
                    )),
                }
            }
            "t3_thread" => {
                let a: ThreadArgs = args(input)?;
                let thread_id = thread_arg(a.thread.as_deref(), ctx)?;
                let limit = a.limit.filter(|n| *n > 0);
                match a.action.as_str() {
                    "list" => self.thread_list_for(ctx, limit, None).await,
                    "search" => {
                        let query = required(&a.query, "query")?;
                        self.thread_list_for(ctx, limit, Some(query)).await
                    }
                    "read" => self.thread_read(ctx, &thread_id, limit).await,
                    "runs" => {
                        self.runs(&self.owned_thread(&thread_id, &ctx.scope).await?)
                            .await
                    }
                    "lineage" => {
                        self.owned_thread(&thread_id, &ctx.scope).await?;
                        self.lineage(&thread_id).await
                    }
                    "fork" => {
                        let source = self.owned_thread(&thread_id, &ctx.scope).await?;
                        self.fork(
                            ctx,
                            &source,
                            a.run,
                            a.title.as_deref(),
                            a.target.as_ref(),
                            Author::Agent,
                        )
                        .await
                    }
                    "merge_back" => {
                        let fork = self.owned_thread(&thread_id, &ctx.scope).await?;
                        let target = a.target_thread.as_deref().map(ThreadId::new).transpose()?;
                        self.merge_back(ctx, &fork, target.as_ref(), a.run, None, Author::Agent)
                            .await
                    }
                    "send" => {
                        let mode = match a.mode.as_deref() {
                            None | Some("") => SendMode::Auto,
                            Some(m) => SendMode::parse(m).map_err(|_| {
                                OrchestratorError::invalid(
                                    "mode must be auto, queue, steer or restart",
                                )
                            })?,
                        };
                        self.send(ctx, &thread_id, a.message.as_deref().unwrap_or(""), mode)
                            .await
                    }
                    "worktree_status" => {
                        let thread = self.owned_thread(&thread_id, &ctx.scope).await?;
                        self.worktree_status(&thread).await
                    }
                    "merge_worktree" => {
                        let thread = self.owned_thread(&thread_id, &ctx.scope).await?;
                        self.refuse_unattended_worktree(ctx, &thread).await?;
                        let strategy = MergeStrategy::parse(a.strategy.as_deref())?;
                        let on_conflict = OnConflict::parse(a.on_conflict.as_deref())?;
                        self.merge_worktree(&thread, strategy, on_conflict, Some(&ctx.thread_id))
                            .await
                    }
                    "remove_worktree" => {
                        let thread = self.owned_thread(&thread_id, &ctx.scope).await?;
                        self.refuse_unattended_worktree(ctx, &thread).await?;
                        self.remove_worktree(&thread).await
                    }
                    "move" => {
                        let to = required(&a.to_environment, "to_environment")?;
                        self.carry_thread(ctx, &thread_id, to).await
                    }
                    _ => Err(OrchestratorError::invalid(
                        "action must be search, list, read, runs, fork, merge_back, lineage, send, worktree_status, merge_worktree, remove_worktree or move",
                    )),
                }
            }
            "t3_queue" => {
                let a: QueueArgs = args(input)?;
                let thread_id = thread_arg(a.thread.as_deref(), ctx)?;
                let thread = self.owned_thread(&thread_id, &ctx.scope).await?;
                let item = || -> Result<QueueItemId> { QueueItemId::new(required(&a.id, "id")?) };
                match a.action.as_str() {
                    "list" => self.queue_list(&thread_id).await,
                    "add" => {
                        let text = a.text.as_deref().unwrap_or("");
                        let unattended = self.caller_unattended(ctx);
                        self.queue_add_from_agent(&thread_id, text, unattended)
                            .await
                    }
                    "clear" => {
                        self.queue_clear_by(&thread_id, self.caller_unattended(ctx))
                            .await
                    }
                    "hold" | "release" => {
                        let held = a.action == "hold";
                        self.queue_hold_by(&thread_id, held, self.caller_unattended(ctx))
                            .await
                    }
                    "edit" => {
                        let text = a.text.as_deref().unwrap_or("");
                        let unattended = self.caller_unattended(ctx);
                        self.queue_edit_by_agent(&thread_id, &item()?, text, unattended)
                            .await
                    }
                    "remove" => {
                        let unattended = self.caller_unattended(ctx);
                        self.queue_remove_by(&thread_id, &item()?, unattended).await
                    }
                    "reorder" => {
                        let before = a.before_id.as_deref().map(QueueItemId::new).transpose()?;
                        let unattended = self.caller_unattended(ctx);
                        self.queue_reorder_by(&thread_id, &item()?, before.as_ref(), unattended)
                            .await
                    }
                    "promote" => {
                        let how = match a.how.as_deref() {
                            Some("restart") => SteerHow::Restart,
                            _ => SteerHow::Steer,
                        };
                        // An unattended caller restarts only a turn it may join.
                        let by = if self.caller_unattended(ctx) {
                            Sender {
                                author: Author::Agent,
                                unattended: true,
                                declared_reads: self
                                    .unattended
                                    .declared_reads(&ctx.thread_id, ctx.run_id.as_deref()),
                            }
                        } else {
                            Sender::of(Author::Agent)
                        };
                        self.queue_promote_by(&thread, &item()?, how, &by).await
                    }
                    other => Err(OrchestratorError::invalid(format!(
                        "unknown action {other}"
                    ))),
                }
            }
            "t3_schedule" => {
                let authority = crate::schedules::ScheduleAuthority::Model;
                self.schedule_tool(ctx, args(input)?, authority).await
            }
            "t3_files" => Err(OrchestratorError::invalid(
                "t3_files reads another computer: pass environment (a linked computer's label or id).",
            )),
            "t3_request_secret" => self.request_secret_tool(ctx, input).await,
            "t3_environment_link" => self.environment_link_tool(ctx, input).await,
            "zlo_script" => self.script_tool(ctx, args(input)?).await,
            ironclaw_product_contracts::games::GAME_TOOL => self.game_tool(ctx, input).await,
            other => Err(OrchestratorError::invalid(format!("unknown tool {other}"))),
        }
    }
}
