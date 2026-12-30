//! The stream-json control side of one bridged turn: the PreToolUse hook
//! registration, its answers, the prompt that follows the CLI's ack, live
//! reply text, and closing stdin once the result is in.
//!
//! Every hook callback is answered with an explicit allow or deny. Never an
//! error response: the CLI treats a failed hook as "no opinion" and goes on
//! with its own permission rules, which auto-approve reads.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use ironclaw_host_api::ids::ThreadId;
use serde_json::{Value, json};

use super::input::Input;
use super::steer::SteerLedger;
use super::tasks::TaskRefresher;
use super::updates::{Said, UpdateSplitter};
use crate::bridge::{CallClaim, CliBridge, Receipt, ToolDecision};
use crate::interaction;

const INIT_REQUEST_ID: &str = "ironclaw-init";
const HOOK_CALLBACK_ID: &str = "ironclaw-approval";
/// The id of a request to move a command aside: this, then its call's id.
const MOVE_REQUEST_PREFIX: &str = "ironclaw-move:";
/// The CLI shows a command a moment before it can move it: how often it is
/// asked, and how long the driver waits in between.
const MOVE_ATTEMPTS: u8 = 5;
const MOVE_RETRY: std::time::Duration = std::time::Duration::from_secs(1);

pub(super) type SharedSteers = Arc<std::sync::Mutex<SteerLedger>>;

/// The `initialize` request that routes every tool call through our hook.
/// The CLI gives a hook ten minutes unless told otherwise and then drops the
/// call; one that waits for the person has `wait`, and a little for the way.
pub(super) fn initialize_request(wait: std::time::Duration) -> String {
    let timeout = wait.as_secs().saturating_add(60);
    json!({
        "type": "control_request",
        "request_id": INIT_REQUEST_ID,
        "request": {
            "subtype": "initialize",
            "hooks": {"PreToolUse": [{
                "matcher": null, "hookCallbackIds": [HOOK_CALLBACK_ID], "timeout": timeout,
            }]},
        },
    })
    .to_string()
}

/// The user message; its `uuid` (the run id) lands in the session journal,
/// which is how history rows find their run.
pub(super) fn prompt_message(run_id: &str, text: &str) -> String {
    user_line(run_id, json!(text))
}

/// [`prompt_with_images`] with the turn's recalled memories as their own
/// text block at the head (the transcript drops that block).
pub(super) async fn prompt_with_recalled(
    run_id: &str,
    text: &str,
    recalled: Option<&str>,
) -> String {
    let line = prompt_with_images(run_id, text).await;
    let Some(recalled) = recalled else {
        return line;
    };
    match serde_json::from_str::<serde_json::Value>(&line) {
        Ok(mut frame) => {
            let content = &mut frame["message"]["content"];
            let mut blocks = match content.take() {
                serde_json::Value::String(text) => vec![json!({"type": "text", "text": text})],
                serde_json::Value::Array(blocks) => blocks,
                other => vec![other],
            };
            blocks.insert(0, json!({"type": "text", "text": recalled}));
            *content = json!(blocks);
            frame.to_string()
        }
        Err(error) => {
            tracing::debug!(%error, "claude cli: prompt frame unreadable; sent without memory");
            line
        }
    }
}

/// [`prompt_message`] plus the attached pictures as image blocks ahead of
/// the text (T3 Code's order), so the model sees them without a tool call.
pub(super) async fn prompt_with_images(run_id: &str, text: &str) -> String {
    let images = crate::attachments::inline_images(text).await;
    if images.is_empty() {
        return prompt_message(run_id, text);
    }
    let mut content: Vec<serde_json::Value> = images
        .iter()
        .map(|image| {
            json!({
                "type": "image",
                "source": {"type": "base64", "media_type": image.mime, "data": image.base64},
            })
        })
        .collect();
    content.push(json!({"type": "text", "text": text}));
    user_line(run_id, json!(content))
}

fn user_line(run_id: &str, content: serde_json::Value) -> String {
    json!({
        "type": "user",
        "uuid": run_id,
        "session_id": "",
        "parent_tool_use_id": null,
        "message": {"role": "user", "content": content},
    })
    .to_string()
}

/// A steer as a user message, read as soon as the calls in flight have
/// returned (`priority: "next"`, see `steer.rs`). The CLI holds a message
/// that starts with a slash back as a command of its own; one that starts
/// with a path is marked as composed here, so it is read as words.
pub(super) async fn steer_message(uuid: &str, text: &str) -> String {
    let line = prompt_with_images(uuid, text).await;
    match serde_json::from_str::<Value>(&line) {
        Ok(mut frame) => {
            frame["priority"] = json!("next");
            if starts_with_path(text) {
                frame["client_composed"] = json!(true);
            }
            frame.to_string()
        }
        Err(error) => {
            tracing::debug!(%error, "claude cli: steer frame left without a priority");
            line
        }
    }
}

/// `/usr/bin/x …`: a second slash in the first word, unlike `/compact`.
fn starts_with_path(text: &str) -> bool {
    text.split_whitespace()
        .next()
        .filter(|_| text.starts_with('/'))
        .and_then(|word| word.strip_prefix('/'))
        .is_some_and(|rest| rest.contains('/'))
}

fn move_request(call: &str) -> String {
    json!({
        "type": "control_request",
        "request_id": format!("{MOVE_REQUEST_PREFIX}{call}"),
        "request": {"subtype": "background_tasks", "tool_use_id": call},
    })
    .to_string()
}

pub(super) fn with_ledger<T>(steers: &SharedSteers, f: impl FnOnce(&mut SteerLedger) -> T) -> T {
    match steers.lock() {
        Ok(mut ledger) => f(&mut ledger),
        // A poisoned ledger only follows a panic elsewhere; its data is intact.
        Err(poisoned) => f(&mut poisoned.into_inner()),
    }
}

fn hook_answer(request_id: &str, decision: &ToolDecision) -> String {
    // A rejection's feedback rides the hook's own reason field: Claude Code
    // hands `permissionDecisionReason` to the model as the denied call's
    // result, so "no, do X instead" reaches it without a separate steer.
    let (verdict, reason) = match decision.denial_message() {
        None => ("allow", "Approved in ZLO.".to_string()),
        Some(reason) => ("deny", reason),
    };
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": {"hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": verdict,
                "permissionDecisionReason": reason,
            }},
        },
    })
    .to_string()
}

fn success(request_id: &str, response: Value) -> String {
    json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": request_id, "response": response},
    })
    .to_string()
}

fn error(request_id: &str, message: &str) -> String {
    json!({
        "type": "control_response",
        "response": {"subtype": "error", "request_id": request_id, "error": message},
    })
    .to_string()
}

/// What the turn loop should do after a line.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    Continue,
    /// The CLI refused the hook registration: tools would run unchecked.
    InitRefused,
}

/// The live handles one bridged turn shares with the runtime.
pub(super) struct TurnIo {
    pub bridge: Arc<CliBridge>,
    pub input: Input,
    pub thread: ThreadId,
    pub run_id: String,
    pub steers: SharedSteers,
    /// How long an unanswered tool call counts as work (see `busy`).
    pub tool_bound: std::time::Duration,
}

pub(super) struct BridgedTurn {
    pub bridge: Arc<CliBridge>,
    /// The turn's input owner: every frame to the CLI goes through it.
    pub input: Input,
    pub thread: ThreadId,
    pub run_id: String,
    /// Sent once the CLI acknowledged the hook registration.
    pub prompt: Option<String>,
    /// What the CLI has read of the prompt and the steers.
    steers: SharedSteers,
    /// The session's task store; a finished task tool call re-reads it into
    /// the thread's plan. `None` leaves the plan alone.
    tasks: Option<TaskRefresher>,
    /// Tool use ids of task-tool calls let through in this turn.
    task_calls: HashSet<String>,
    /// The next text delta opens a new text block.
    new_block: bool,
    new_thinking_block: bool,
    /// Which thinking of the message in flight is a line for the person.
    updates: UpdateSplitter,
    /// Commands the CLI was asked to move aside, and how often.
    moves: std::collections::HashMap<String, u8>,
    /// Tool calls the model made whose results are not back yet, and when
    /// each was seen; one older than `tool_bound` no longer counts as work.
    inflight: std::collections::HashMap<String, std::time::Instant>,
    tool_bound: std::time::Duration,
    /// Hook and elicitation answers still waiting (on a person, mostly).
    answering: Arc<Answers>,
}

/// Hook and elicitation answers in flight, and a wake-up for the read loop
/// when one finishes (it may then start counting silence).
#[derive(Default)]
pub(super) struct Answers {
    count: std::sync::atomic::AtomicUsize,
    finished: tokio::sync::Notify,
}

impl Answers {
    /// Resolves once an answer in flight has finished since the last call.
    pub(super) async fn finished(&self) {
        self.finished.notified().await;
    }
}

/// Counts one answer in flight until dropped.
struct Answering(Arc<Answers>);

impl Answering {
    fn new(answers: &Arc<Answers>) -> Self {
        answers
            .count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(Arc::clone(answers))
    }
}

impl Drop for Answering {
    fn drop(&mut self) {
        self.0
            .count
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        self.0.finished.notify_one();
    }
}

/// A call of ZLO's own route, by how it is answered. Only the route's own
/// server can match: Claude runs with `--strict-mcp-config`.
enum RouteTool {
    /// It asks about the exact call itself (`plugin_call` gates the plugin
    /// tool and its input, the route a script; asking here too would show the
    /// person the same call twice): allowed at once.
    SelfGated,
    /// The route's provider decides (`BridgeToolProvider::call_approval`),
    /// by this MCP tool name.
    Provider(String),
}

fn route_tool(tool: &str, input: &Value) -> Option<RouteTool> {
    let name = tool.strip_prefix(&format!("mcp__{}__", crate::bridge::MCP_SERVER_NAME))?;
    Some(
        if crate::bridge_tools::is_self_gated(crate::bridge::MCP_SERVER_NAME, name, input) {
            RouteTool::SelfGated
        } else {
            RouteTool::Provider(name.to_string())
        },
    )
}

/// One hook call answered off the read loop.
struct HookCall {
    bridge: Arc<CliBridge>,
    input: Input,
    thread: ThreadId,
    run: String,
    request_id: String,
    tool: String,
    tool_input: Value,
    reason: Option<String>,
}

impl HookCall {
    /// A route call its provider allows or refuses outright (computer use:
    /// a reading tool the person did not set to ask or disable, an acting
    /// one on a thread set to read-only, or a disabled one, decided from the
    /// bridge's own state and the person's settings for this run; the deny
    /// carries the refusal as the model's reason). `None`: the gate asks.
    async fn route_decision(&self, name: &str) -> Option<ToolDecision> {
        let grant = crate::bridge::SessionGrant {
            thread_id: self.thread.clone(),
            run_id: self.run.clone(),
        };
        match self.bridge.call_approval(&grant, name).await {
            crate::bridge_tools::BridgeCallApproval::Allow => Some(ToolDecision::Allow),
            crate::bridge_tools::BridgeCallApproval::Refuse(reason) => {
                Some(ToolDecision::Deny(reason))
            }
            crate::bridge_tools::BridgeCallApproval::Ask => None,
        }
    }

    async fn answer(&self, decision: &ToolDecision) -> bool {
        let written = self
            .input
            .frame(hook_answer(&self.request_id, decision))
            .await;
        if !written {
            tracing::debug!("claude cli: hook answer not delivered");
        }
        written
    }

    /// The ordinary gate: the thread's owner (or its profile) decides a
    /// call claimed in stream order; an unknown hook is denied.
    async fn decide_and_answer(self, claim: Option<CallClaim>) {
        let (mut decision, mut receipt) = match claim {
            Some(claim) => {
                let reason = self.reason.clone();
                self.bridge
                    .decide_call_receipted(
                        &self.thread,
                        &self.run,
                        &self.tool,
                        &self.tool_input,
                        reason,
                        claim,
                    )
                    .await
            }
            None => (ToolDecision::Deny("Unknown hook.".into()), Receipt::none()),
        };
        // A steer that gave up waiting sends its words itself: the denial
        // then goes plain, or they would arrive twice.
        if !receipt.claim() {
            decision = ToolDecision::Deny(crate::bridge::PLAIN_DECLINE.into());
        }
        // The receipt says whether the answer (a steer's words as its deny
        // reason, maybe) is on the CLI's stdin.
        let written = self.answer(&decision).await;
        receipt.delivered(written);
    }
}

impl BridgedTurn {
    pub(super) fn new(turn: TurnIo, prompt: String, task_store: Option<PathBuf>) -> Self {
        Self {
            bridge: turn.bridge,
            input: turn.input,
            thread: turn.thread,
            run_id: turn.run_id,
            prompt: Some(prompt),
            steers: turn.steers,
            tasks: task_store.map(TaskRefresher::new),
            task_calls: HashSet::new(),
            new_block: false,
            new_thinking_block: false,
            updates: UpdateSplitter::default(),
            moves: std::collections::HashMap::new(),
            inflight: std::collections::HashMap::new(),
            tool_bound: turn.tool_bound,
            answering: Arc::default(),
        }
    }

    pub(super) fn awaiting_ack(&self) -> bool {
        self.prompt.is_some()
    }

    /// The result is in and only unacknowledged steers hold stdin open.
    pub(super) fn waiting_for_steer_ack(&self) -> bool {
        with_ledger(&self.steers, |l| l.waiting_for_ack())
    }

    /// The result is in and commands the CLI acknowledged keep stdin open.
    pub(super) fn holding_open(&self) -> bool {
        with_ledger(&self.steers, |l| l.held_open())
    }

    /// Until when silence is work, not a stuck CLI: `None` when nothing
    /// runs. A hook waiting on a person has no end of its own (its finish
    /// wakes the loop, see [`Self::answers`]); a tool call counts until
    /// `tool_bound` after it was seen, so one whose result never comes
    /// cannot hold the turn open forever.
    pub(super) fn busy_until(&self) -> Option<tokio::time::Instant> {
        let now = std::time::Instant::now();
        if self
            .answering
            .count
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
        {
            return Some(tokio::time::Instant::now() + self.tool_bound);
        }
        self.inflight
            .values()
            .map(|seen| *seen + self.tool_bound)
            .filter(|until| *until > now)
            .max()
            .map(tokio::time::Instant::from_std)
    }

    /// Answers in flight, for the read loop to wait on their finish.
    pub(super) fn answers(&self) -> Arc<Answers> {
        Arc::clone(&self.answering)
    }

    /// A frame that arrived once input was closed for good: nothing may be
    /// asked or answered any more, but whether the CLI started a steer
    /// still counts, so a steer it read is not sent again.
    pub(super) fn observe_only(&self, line: &str) {
        if let Ok(frame) = serde_json::from_str::<Value>(line.trim()) {
            with_ledger(&self.steers, |l| l.observe(&frame));
        }
    }

    /// The CLI ignored a steer for [`super::steer::ACK_TIMEOUT`], or went
    /// silent on what it owed: end its input so it can finish, unless a
    /// background command still runs; the steer is reported unread.
    pub(super) fn give_up_on_steers(&self) {
        with_ledger(&self.steers, SteerLedger::abandon);
        self.input.close(false);
    }

    /// The bounds on background work passed: end the input, and with it
    /// what still runs.
    pub(super) fn give_up_on_background(&self) {
        with_ledger(&self.steers, |l| l.background.give_up());
        self.input.close(false);
    }

    /// Ask the CLI to move every command a waiting steer has to wait for.
    fn move_commands_aside(&mut self) {
        for call in with_ledger(&self.steers, |l| l.commands_in_the_way()) {
            if let std::collections::hash_map::Entry::Vacant(first) = self.moves.entry(call) {
                self.input.frame_unawaited(move_request(first.key()));
                first.insert(1);
            }
        }
    }

    /// The CLI's answer to a move: "not yet" is asked again a little later.
    fn on_move_answer(&mut self, call: &str, response: &Value) {
        if response["response"]["backgrounded"] != false
            || !with_ledger(&self.steers, |l| l.background.is_movable(call))
        {
            return;
        }
        let Some(asked) = self.moves.get_mut(call).filter(|n| **n < MOVE_ATTEMPTS) else {
            return;
        };
        *asked += 1;
        let (input, line) = (self.input.clone(), move_request(call));
        tokio::spawn(async move {
            tokio::time::sleep(MOVE_RETRY).await;
            input.frame_unawaited(line);
        });
    }

    pub(super) async fn on_line(&mut self, line: &str) -> Step {
        let Ok(frame) = serde_json::from_str::<Value>(line.trim()) else {
            return Step::Continue;
        };
        with_ledger(&self.steers, |l| l.observe(&frame));
        self.move_commands_aside();
        match frame.get("type").and_then(Value::as_str) {
            Some("control_response") => return self.on_ack(&frame["response"]).await,
            Some("control_request") => self.on_request(&frame).await,
            Some("stream_event") if frame["parent_tool_use_id"].is_null() => {
                self.on_stream_event(&frame["event"])
            }
            Some("assistant") if frame["parent_tool_use_id"].is_null() => self.on_tool_uses(&frame),
            // Tool results come back as the user's turn: they finish the rows.
            Some("user") if frame["parent_tool_use_id"].is_null() => self.on_tool_results(&frame),
            // A result ends its native turn: no tool call of it still runs.
            // Input ends once every command written is done (see `steer.rs`):
            // the owner closes it; the read loop already treats a settled
            // ledger as closed, and the owner refuses steers from then on.
            Some("result") => {
                self.inflight.clear();
                self.input.close(false);
            }
            // The last background command may have ended with these.
            Some("command_lifecycle" | "system") => self.input.close(false),
            _ => {}
        }
        Step::Continue
    }

    async fn on_ack(&mut self, response: &Value) -> Step {
        let request = response["request_id"].as_str().unwrap_or_default();
        if let Some(call) = request.strip_prefix(MOVE_REQUEST_PREFIX) {
            self.on_move_answer(call, response);
            return Step::Continue;
        }
        if request != INIT_REQUEST_ID {
            return Step::Continue;
        }
        if response["subtype"].as_str() != Some("success") {
            self.input.close(true);
            return Step::InitRefused;
        }
        // The owner writes it, then the steers held for it, in order.
        if let Some(prompt) = self.prompt.take() {
            self.input.prompt(&self.run_id, prompt);
        }
        Step::Continue
    }

    async fn on_request(&mut self, frame: &Value) {
        let Some(request_id) = frame["request_id"].as_str().map(str::to_string) else {
            return;
        };
        let request = &frame["request"];
        match request["subtype"].as_str() {
            Some("hook_callback") => {
                let input = &request["input"];
                let tool = input["tool_name"].as_str().unwrap_or("tool").to_string();
                let tool_input = input["tool_input"].clone();
                // The hook payload has no reason field, but Bash and Task
                // inputs carry the model's own one-line `description`.
                let reason = crate::approval_reason::explicit(&tool_input, &["description"]);
                let known = request["callback_id"].as_str() == Some(HOOK_CALLBACK_ID);
                let use_id = input["tool_use_id"].as_str().map(str::to_string);
                // A computer use engine run around ZLO's route: refused
                // without asking, whatever the person's settings.
                if crate::desktop_cli::claude_side_door(&tool, &tool_input) {
                    let deny = ToolDecision::Deny(crate::desktop_cli::SIDE_DOOR_REASON.into());
                    self.input.frame_unawaited(hook_answer(&request_id, &deny));
                    return;
                }
                // ZLO's own route: answered off the read loop, since the
                // provider may read the person's settings (bounded at 5 s)
                // and the CLI keeps streaming meanwhile. Claimed here, in
                // stream order, like every other gate; a call the provider
                // allows or refuses outright leaves its claim unused.
                let route = known.then(|| route_tool(&tool, &tool_input)).flatten();
                if let Some(RouteTool::SelfGated) = route {
                    // It runs like any allowed call: cut, then its row.
                    self.bridge.claim_call(&self.thread, &self.run_id);
                    self.bridge.tool_started(
                        &self.thread,
                        &self.run_id,
                        &tool,
                        &tool_input,
                        use_id,
                    );
                    self.input
                        .frame_unawaited(hook_answer(&request_id, &ToolDecision::Allow));
                    return;
                }
                if route.is_none()
                    && known
                    && self
                        .on_interaction_tool(&request_id, &tool, &tool_input, use_id.as_deref())
                        .await
                {
                    return;
                }
                let hook = HookCall {
                    bridge: Arc::clone(&self.bridge),
                    input: self.input.clone(),
                    thread: self.thread.clone(),
                    run: self.run_id.clone(),
                    request_id,
                    tool,
                    tool_input,
                    reason,
                };
                // Claimed here, in stream order, before the answer is spawned.
                let claim = known.then(|| {
                    hook.bridge
                        .claim_call(&hook.thread, &hook.run)
                        .with_call_id(use_id.clone())
                });
                let answering = Answering::new(&self.answering);
                // Answered off the read loop: the CLI keeps streaming meanwhile.
                tokio::spawn(async move {
                    let _answering = answering;
                    if let Some(RouteTool::Provider(name)) = route
                        && let Some(decision) = hook.route_decision(&name).await
                    {
                        // Allowed without asking, it still runs: its row
                        // shows, and the CLI's result finishes it.
                        if decision == ToolDecision::Allow {
                            hook.bridge.tool_started(
                                &hook.thread,
                                &hook.run,
                                &hook.tool,
                                &hook.tool_input,
                                use_id,
                            );
                        }
                        hook.answer(&decision).await;
                        return;
                    }
                    hook.decide_and_answer(claim).await;
                });
            }
            // An MCP server asks the person for structured input.
            Some("elicitation") => self.on_elicitation(request_id, request),
            // Only reached if a call slips past the hook; nobody prompts here.
            Some("can_use_tool") => {
                let answer = success(
                    &request_id,
                    json!({"behavior": "deny", "message": "Tool calls are approved through ZLO."}),
                );
                self.input.frame_unawaited(answer);
            }
            _ => self
                .input
                .frame_unawaited(error(&request_id, "unsupported")),
        }
    }

    /// `TodoWrite` and `AskUserQuestion` are not approvals: the first
    /// updates the thread's plan and runs, the second becomes a form whose
    /// answer goes back as the hook's reason. `true` when handled here.
    async fn on_interaction_tool(
        &mut self,
        request_id: &str,
        tool: &str,
        input: &Value,
        call_id: Option<&str>,
    ) -> bool {
        match tool {
            // Bookkeeping in the session's own task store, or loading those
            // tools' schemas: no approval. The plan follows once a call ran.
            t if interaction::CLAUDE_TASK_TOOLS.contains(&t)
                || interaction::claude_task_tool_load(t, input) =>
            {
                if let Some(id) = call_id {
                    self.task_calls.insert(id.to_string());
                }
                self.input
                    .frame_unawaited(hook_answer(request_id, &ToolDecision::Allow));
                true
            }
            interaction::CLAUDE_TODO_TOOL => {
                if let Some(plan) = interaction::claude_todo_plan(input) {
                    self.bridge.plan_updated(&self.thread, &self.run_id, plan);
                }
                self.input
                    .frame_unawaited(hook_answer(request_id, &ToolDecision::Allow));
                true
            }
            interaction::CLAUDE_QUESTION_TOOL => {
                let Some(form) = interaction::claude_question_form(input) else {
                    return false; // not a shape we can draw: the ordinary gate asks
                };
                let (bridge, input) = (Arc::clone(&self.bridge), self.input.clone());
                let (thread, run) = (self.thread.clone(), self.run_id.clone());
                let claim = bridge.claim_call(&thread, &run);
                let request_id = request_id.to_string();
                let tool = tool.to_string();
                let answering = Answering::new(&self.answering);
                tokio::spawn(async move {
                    let _answering = answering;
                    let (mut outcome, mut receipt) = bridge
                        .ask_receipted(&thread, &run, &tool, form.clone(), claim)
                        .await;
                    // A steer that gave up waiting sends its words itself.
                    if !receipt.claim() {
                        outcome = crate::bridge::QuestionOutcome::Declined;
                    }
                    let replied = matches!(outcome, crate::bridge::QuestionOutcome::Replied(_));
                    let reply = match outcome.answer() {
                        Some(answer) => interaction::claude_question_reply(&form, Some(answer)),
                        None => outcome.note(),
                    };
                    // Denied with the answer as the reason: the tool itself
                    // never runs, so the model reads exactly this text (a
                    // steer's words included, when one answered it).
                    let answer = hook_answer(&request_id, &ToolDecision::Deny(reply));
                    let written = input.frame(answer).await;
                    if !written {
                        tracing::debug!("claude cli: question answer not delivered");
                    }
                    receipt.delivered(replied && written);
                });
                true
            }
            _ => false,
        }
    }

    /// An MCP server's elicitation, relayed by the CLI: a form-mode request
    /// becomes a question; anything else (URL mode, a schema we cannot draw)
    /// is declined.
    fn on_elicitation(&self, request_id: String, request: &Value) {
        let server = request["mcp_server_name"].as_str().map(str::to_string);
        let message = request["message"].as_str().map(str::to_string);
        let form = (request["mode"].as_str().unwrap_or("form") == "form")
            .then(|| interaction::elicitation_form(server, message, &request["requested_schema"]))
            .flatten();
        let (bridge, input) = (Arc::clone(&self.bridge), self.input.clone());
        let (thread, run) = (self.thread.clone(), self.run_id.clone());
        let claim = form.as_ref().map(|_| bridge.claim_call(&thread, &run));
        let answering = Answering::new(&self.answering);
        tokio::spawn(async move {
            let _answering = answering;
            let (reply, receipt) = match (form, claim) {
                (Some(form), Some(claim)) => {
                    let (outcome, receipt) = bridge
                        .ask_receipted(&thread, &run, "mcp_elicitation", form.clone(), claim)
                        .await;
                    (
                        interaction::elicitation_reply(&form, outcome.answer()),
                        receipt,
                    )
                }
                _ => (json!({"action": "decline"}), Receipt::none()),
            };
            // An elicitation reply carries no free text: a steer that
            // answered it sends its words itself, after this is written.
            if !input.frame(success(&request_id, reply)).await {
                tracing::debug!("claude cli: elicitation answer not delivered");
            }
            receipt.delivered(false);
        });
    }

    fn on_tool_uses(&mut self, frame: &Value) {
        let Some(blocks) = frame["message"]["content"].as_array() else {
            return;
        };
        for block in blocks.iter().filter(|b| b["type"] == "tool_use") {
            if let Some(id) = block["id"].as_str() {
                self.inflight
                    .insert(id.to_string(), std::time::Instant::now());
            }
        }
    }

    fn on_tool_results(&mut self, frame: &Value) {
        let Some(blocks) = frame["message"]["content"].as_array() else {
            return;
        };
        let mut tasks_changed = false;
        for block in blocks.iter().filter(|b| b["type"] == "tool_result") {
            if let Some(id) = block["tool_use_id"].as_str() {
                self.inflight.remove(id);
                let failed = block["is_error"].as_bool().unwrap_or(false);
                if self.task_calls.remove(id) {
                    tasks_changed |= !failed;
                    continue;
                }
                self.bridge
                    .tool_finished(&self.thread, &self.run_id, id, failed);
            }
        }
        if let (true, Some(tasks)) = (tasks_changed, &self.tasks) {
            let (bridge, thread, run) = (
                Arc::clone(&self.bridge),
                self.thread.clone(),
                self.run_id.clone(),
            );
            tasks.refresh(move |plan| bridge.plan_updated(&thread, &run, plan));
        }
    }

    fn on_stream_event(&mut self, event: &Value) {
        match self.updates.push(event) {
            Some(Said::Update(text)) => {
                self.bridge
                    .text_delta(&self.thread, &self.run_id, &text, true);
            }
            Some(Said::Thought(text)) => {
                self.bridge
                    .thinking_delta(&self.thread, &self.run_id, &text, true);
            }
            None => {}
        }
        match event["type"].as_str() {
            Some("content_block_start") if event["content_block"]["type"] == "text" => {
                self.new_block = true;
            }
            Some("content_block_start") if event["content_block"]["type"] == "thinking" => {
                self.new_thinking_block = true;
            }
            Some("content_block_delta")
                if event["delta"]["type"] == "thinking_delta" && !self.updates.holds() =>
            {
                if let Some(text) = event["delta"]["thinking"].as_str() {
                    self.bridge.thinking_delta(
                        &self.thread,
                        &self.run_id,
                        text,
                        self.new_thinking_block,
                    );
                    self.new_thinking_block = false;
                }
            }
            Some("content_block_delta") if event["delta"]["type"] == "text_delta" => {
                if let Some(text) = event["delta"]["text"].as_str() {
                    self.bridge
                        .text_delta(&self.thread, &self.run_id, text, self.new_block);
                    self.new_block = false;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironclaw_host_api::agent_plan::{QuestionAnswer, QuestionValue};
    use tokio::io::{AsyncBufReadExt, BufReader};

    /// A bridged turn whose stdin is a `cat` child, so every answer the
    /// driver writes can be read back from `cat`'s stdout.
    fn turn_over_cat(
        bridge: &Arc<CliBridge>,
    ) -> (
        BridgedTurn,
        tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
        tokio::process::Child,
    ) {
        turn_with_store(bridge, None)
    }

    fn turn_with_store(
        bridge: &Arc<CliBridge>,
        task_store: Option<PathBuf>,
    ) -> (
        BridgedTurn,
        tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
        tokio::process::Child,
    ) {
        let mut child = tokio::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let steers = SharedSteers::default();
        let input = Input::spawn(
            child.stdin.take().unwrap(),
            Arc::clone(&steers),
            super::super::input::DEFAULT_WRITE_TIMEOUT,
        );
        let out = BufReader::new(child.stdout.take().unwrap()).lines();
        let thread = ThreadId::new("claude-forms").unwrap();
        bridge.turn_started(&thread, "run-c");
        let turn = BridgedTurn::new(
            TurnIo {
                bridge: Arc::clone(bridge),
                input,
                thread,
                run_id: "run-c".into(),
                steers,
                tool_bound: std::time::Duration::from_secs(60),
            },
            String::new(),
            task_store,
        );
        (turn, out, child)
    }

    fn hook(request_id: &str, tool: &str, input: Value) -> String {
        json!({
            "type": "control_request",
            "request_id": request_id,
            "request": {
                "subtype": "hook_callback",
                "callback_id": HOOK_CALLBACK_ID,
                "input": {"tool_name": tool, "tool_input": input, "tool_use_id": "toolu_1"},
            },
        })
        .to_string()
    }

    async fn next_frame(
        out: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    ) -> Value {
        let line = tokio::time::timeout(std::time::Duration::from_secs(5), out.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[tokio::test]
    async fn todo_write_updates_the_plan_and_runs_without_a_gate() {
        let bridge = CliBridge::new(std::time::Duration::from_secs(5));
        let (mut turn, mut out, mut child) = turn_over_cat(&bridge);
        let todos = json!({"todos": [
            {"content": "Plan", "status": "completed", "activeForm": "Planning"},
            {"content": "Build", "status": "in_progress", "activeForm": "Building"}
        ]});
        turn.on_line(&hook("h1", "TodoWrite", todos)).await;
        let frame = next_frame(&mut out).await;
        assert_eq!(frame["response"]["request_id"], "h1");
        assert_eq!(
            frame["response"]["response"]["hookSpecificOutput"]["permissionDecision"],
            "allow"
        );
        let (_, _, plan) = bridge.plan_of(&turn.thread).unwrap();
        assert_eq!(plan.progress(), (1, 2));
        let snap = bridge.snapshot(&turn.thread).unwrap();
        assert!(
            snap.gates.is_empty() && snap.tools.is_empty(),
            "no gate, no raw tool row"
        );
        #[expect(
            clippy::let_underscore_must_use,
            reason = "test teardown; the child may already have exited"
        )]
        let _ = child.kill().await;
    }

    /// The route's computer-use provider: `list_windows` only reads (its
    /// own catalog says so), `click` acts, `type_text` is refused (the
    /// thread is read-only) and `screenshot` reads but its owner disabled it.
    /// Its answers are awaited, like the real provider's settings read.
    struct ReadingTools;

    const DISABLED: &str = r#"{"ok":false,"code":"disabled","error":"this tool is disabled by tool approval settings"}"#;

    #[async_trait::async_trait]
    impl crate::bridge_tools::BridgeToolProvider for ReadingTools {
        fn tools(&self) -> Vec<Value> {
            vec![
                json!({"name": "computer_use_list_windows", "description": "d", "inputSchema": {}}),
                json!({"name": "computer_use_click", "description": "d", "inputSchema": {}}),
            ]
        }
        fn handles(&self, name: &str) -> bool {
            name.starts_with("computer_use_")
        }
        async fn call_approval(
            &self,
            grant: &crate::bridge::SessionGrant,
            name: &str,
        ) -> crate::bridge_tools::BridgeCallApproval {
            use crate::bridge_tools::BridgeCallApproval;
            tokio::task::yield_now().await;
            match name {
                _ if grant.run_id != "run-c" => BridgeCallApproval::Ask,
                "computer_use_list_windows" => BridgeCallApproval::Allow,
                "computer_use_type_text" => BridgeCallApproval::Refuse("read-only thread".into()),
                "computer_use_screenshot" => BridgeCallApproval::Refuse(DISABLED.into()),
                _ => BridgeCallApproval::Ask,
            }
        }
        async fn call(
            &self,
            _: &ironclaw_orchestrator::model::ThreadRecord,
            _: &str,
            _: &Value,
        ) -> Value {
            Value::Null
        }
    }

    /// A read-only computer-use tool on ZLO's route runs without a gate; an
    /// acting one the route refuses (a read-only thread), and a read its
    /// owner disabled, are denied at once with the route's reason, nobody
    /// asked; any other acting one waits on the owner's approval.
    #[tokio::test]
    async fn a_reading_computer_use_tool_is_allowed_and_an_acting_one_asks() {
        let bridge = CliBridge::new(std::time::Duration::from_secs(5));
        bridge.add_tool_provider(Arc::new(ReadingTools));
        let (mut turn, mut out, mut child) = turn_over_cat(&bridge);
        let route = format!("mcp__{}__", crate::bridge::MCP_SERVER_NAME);
        turn.on_line(&hook(
            "h-read",
            &format!("{route}computer_use_list_windows"),
            json!({}),
        ))
        .await;
        let frame = next_frame(&mut out).await;
        assert_eq!(frame["response"]["request_id"], "h-read");
        assert_eq!(
            frame["response"]["response"]["hookSpecificOutput"]["permissionDecision"],
            "allow"
        );
        assert!(
            bridge
                .snapshot(&turn.thread)
                .is_none_or(|snap| snap.gates.is_empty()),
            "no gate for a read"
        );
        // Self-gated `plugin_call` runs without the outer gate, too.
        let plugin = hook("h-plugin", &format!("{route}plugin_call"), json!({}))
            .replace("toolu_1", "toolu_2");
        turn.on_line(&plugin).await;
        let frame = next_frame(&mut out).await;
        assert_eq!(frame["response"]["request_id"], "h-plugin");
        // Both calls run, so both draw a live row like any other tool.
        let rows: Vec<String> = bridge
            .snapshot(&turn.thread)
            .map(|snap| snap.tools.into_iter().map(|t| t.tool_name).collect())
            .unwrap_or_default();
        assert_eq!(
            rows,
            [
                format!("{route}computer_use_list_windows"),
                format!("{route}plugin_call")
            ]
        );

        turn.on_line(&hook(
            "h-refused",
            &format!("{route}computer_use_type_text"),
            json!({"text": "x"}),
        ))
        .await;
        let frame = next_frame(&mut out).await;
        let output = &frame["response"]["response"]["hookSpecificOutput"];
        assert_eq!(frame["response"]["request_id"], "h-refused");
        assert_eq!(output["permissionDecision"], "deny");
        assert_eq!(output["permissionDecisionReason"], "read-only thread");
        assert!(
            bridge
                .snapshot(&turn.thread)
                .is_none_or(|snap| snap.gates.is_empty()),
            "nobody is asked about a refused call"
        );

        // A read the owner disabled: denied with the setting's refusal.
        turn.on_line(&hook(
            "h-disabled",
            &format!("{route}computer_use_screenshot"),
            json!({}),
        ))
        .await;
        let frame = next_frame(&mut out).await;
        let output = &frame["response"]["response"]["hookSpecificOutput"];
        assert_eq!(frame["response"]["request_id"], "h-disabled");
        assert_eq!(output["permissionDecision"], "deny");
        assert_eq!(output["permissionDecisionReason"], DISABLED);

        // An engine run around the route (a global `cua-driver` through
        // Bash, or its skill) is denied at once, pointing at the route.
        for (id, tool, input) in [
            (
                "h-bash",
                "Bash",
                json!({"command": "cd /tmp && cua-driver click '{\"x\":1}'"}),
            ),
            ("h-skill", "Skill", json!({"skill": "cua-driver"})),
        ] {
            turn.on_line(&hook(id, tool, input)).await;
            let frame = next_frame(&mut out).await;
            let output = &frame["response"]["response"]["hookSpecificOutput"];
            assert_eq!(frame["response"]["request_id"], id);
            assert_eq!(output["permissionDecision"], "deny");
            assert_eq!(
                output["permissionDecisionReason"],
                crate::desktop_cli::SIDE_DOOR_REASON
            );
        }
        assert!(
            bridge
                .snapshot(&turn.thread)
                .is_none_or(|snap| snap.gates.is_empty()),
            "nobody is asked about a side door"
        );

        turn.on_line(&hook(
            "h-act",
            &format!("{route}computer_use_click"),
            json!({"x": 1}),
        ))
        .await;
        let gated = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if bridge
                    .snapshot(&turn.thread)
                    .is_some_and(|snap| !snap.gates.is_empty())
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(gated.is_ok(), "the click waits on the owner's gate");
        assert_eq!(
            bridge.snapshot(&turn.thread).map(|snap| snap.tools.len()),
            Some(2),
            "refused calls never ran: no row"
        );
        #[expect(
            clippy::let_underscore_must_use,
            reason = "test teardown; the child may already have exited"
        )]
        let _ = child.kill().await;
    }

    /// A route provider whose approval for `computer_use_screenshot` waits
    /// until the test releases it, like a slow settings read.
    struct SlowSettings(Arc<tokio::sync::Notify>);

    #[async_trait::async_trait]
    impl crate::bridge_tools::BridgeToolProvider for SlowSettings {
        fn tools(&self) -> Vec<Value> {
            vec![json!({"name": "computer_use_screenshot", "description": "d", "inputSchema": {}})]
        }
        fn handles(&self, name: &str) -> bool {
            name.starts_with("computer_use_")
        }
        async fn call_approval(
            &self,
            _: &crate::bridge::SessionGrant,
            _: &str,
        ) -> crate::bridge_tools::BridgeCallApproval {
            self.0.notified().await;
            crate::bridge_tools::BridgeCallApproval::Allow
        }
        async fn call(
            &self,
            _: &ironclaw_orchestrator::model::ThreadRecord,
            _: &str,
            _: &Value,
        ) -> Value {
            Value::Null
        }
    }

    /// A computer-use ask whose settings read is slow never stops the read
    /// loop: the next hook is answered while it waits, and it is answered
    /// once its read finishes.
    #[tokio::test]
    async fn a_slow_settings_read_never_stalls_the_read_loop() {
        let bridge = CliBridge::new(std::time::Duration::from_secs(5));
        let release = Arc::new(tokio::sync::Notify::new());
        bridge.add_tool_provider(Arc::new(SlowSettings(Arc::clone(&release))));
        let (mut turn, mut out, mut child) = turn_over_cat(&bridge);
        let route = format!("mcp__{}__", crate::bridge::MCP_SERVER_NAME);
        let read = hook(
            "h-slow",
            &format!("{route}computer_use_screenshot"),
            json!({}),
        );
        let returned =
            tokio::time::timeout(std::time::Duration::from_secs(2), turn.on_line(&read)).await;
        assert!(
            returned.is_ok(),
            "the read loop waited on the settings read"
        );
        let todos = json!({"todos": [{"content": "A", "status": "pending", "activeForm": "A"}]});
        turn.on_line(&hook("h-next", "TodoWrite", todos)).await;
        let frame = next_frame(&mut out).await;
        assert_eq!(frame["response"]["request_id"], "h-next");
        assert_eq!(
            turn.answers()
                .count
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        release.notify_one();
        let frame = next_frame(&mut out).await;
        assert_eq!(frame["response"]["request_id"], "h-slow");
        assert_eq!(
            frame["response"]["response"]["hookSpecificOutput"]["permissionDecision"],
            "allow"
        );
        #[expect(
            clippy::let_underscore_must_use,
            reason = "test teardown; the child may already have exited"
        )]
        let _ = child.kill().await;
    }

    #[tokio::test]
    async fn ask_user_question_waits_on_the_form_and_returns_the_answer() {
        let bridge = CliBridge::new(std::time::Duration::from_secs(5));
        let (mut turn, mut out, mut child) = turn_over_cat(&bridge);
        let mut events = bridge.subscribe();
        let input = json!({"questions": [{
            "question": "Which color?", "header": "Color", "multiSelect": false,
            "options": [{"label": "Red", "description": ""}, {"label": "Blue", "description": ""}]
        }]});
        turn.on_line(&hook("h2", "AskUserQuestion", input)).await;
        let gate_ref = loop {
            if let crate::bridge::LiveEvent::QuestionOpened { question, .. } =
                events.recv().await.unwrap()
            {
                break question.gate_ref;
            }
        };
        let mut answer = QuestionAnswer::default();
        answer.values.insert(
            "Which color?".into(),
            QuestionValue::Choices(vec!["Teal".into()]),
        );
        assert_eq!(
            bridge.answer_question(&turn.thread, &gate_ref, Some(answer)),
            Ok(true)
        );
        let frame = next_frame(&mut out).await;
        let output = &frame["response"]["response"]["hookSpecificOutput"];
        assert_eq!(frame["response"]["request_id"], "h2");
        assert_eq!(output["permissionDecision"], "deny");
        let reason = output["permissionDecisionReason"].as_str().unwrap();
        assert!(reason.contains("Which color?: Teal"), "{reason}");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "test teardown; the child may already have exited"
        )]
        let _ = child.kill().await;
    }

    #[tokio::test]
    async fn mcp_elicitation_is_a_form_and_a_dismissal_declines() {
        let bridge = CliBridge::new(std::time::Duration::from_secs(5));
        let (mut turn, mut out, mut child) = turn_over_cat(&bridge);
        let mut events = bridge.subscribe();
        let request = json!({
            "type": "control_request",
            "request_id": "e1",
            "request": {
                "subtype": "elicitation",
                "mcp_server_name": "github",
                "message": "Pick a repo",
                "requested_schema": {"type": "object", "properties": {"repo": {"type": "string"}}, "required": ["repo"]},
            },
        });
        turn.on_line(&request.to_string()).await;
        let question = loop {
            if let crate::bridge::LiveEvent::QuestionOpened { question, .. } =
                events.recv().await.unwrap()
            {
                break question;
            }
        };
        assert_eq!(question.form.source.as_deref(), Some("github"));
        assert_eq!(
            bridge.answer_question(&turn.thread, &question.gate_ref, None),
            Ok(true)
        );
        let frame = next_frame(&mut out).await;
        assert_eq!(frame["response"]["request_id"], "e1");
        assert_eq!(frame["response"]["response"], json!({"action": "decline"}));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "test teardown; the child may already have exited"
        )]
        let _ = child.kill().await;
    }

    /// A task-tool call let through by the hook, then its result: the turn
    /// re-reads the task store into the plan.
    async fn run_task_call(
        turn: &mut BridgedTurn,
        out: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
        request: &str,
        use_id: &str,
    ) {
        let hook = json!({
            "type": "control_request",
            "request_id": request,
            "request": {
                "subtype": "hook_callback",
                "callback_id": HOOK_CALLBACK_ID,
                "input": {"tool_name": "TaskUpdate", "tool_input": {"taskId": "1"}, "tool_use_id": use_id},
            },
        });
        turn.on_line(&hook.to_string()).await;
        let frame = next_frame(out).await;
        assert_eq!(
            frame["response"]["response"]["hookSpecificOutput"]["permissionDecision"],
            "allow"
        );
        let result = json!({
            "type": "user",
            "parent_tool_use_id": null,
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": use_id, "content": "Updated task #1"}
            ]},
        });
        turn.on_line(&result.to_string()).await;
    }

    async fn wait_for_plan(bridge: &CliBridge, thread: &ThreadId) -> Vec<String> {
        for _ in 0..250 {
            if let Some((_, _, plan)) = bridge.plan_of(thread) {
                return plan.entries.iter().map(|e| e.content.clone()).collect();
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("no plan published");
    }

    /// The task store is the CLI's: a linked entry (pointing outside the
    /// store), an oversize entry and a FIFO are all skipped, and the FIFO
    /// does not hang the refresh; a linked store folder is not read at all.
    #[cfg(unix)]
    #[tokio::test]
    async fn task_refresh_reads_only_bounded_regular_files_of_a_real_store() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("tasks").join("session-1");
        std::fs::create_dir_all(&store).unwrap();
        let task = |id: &str, subject: &str| {
            format!(r#"{{"id":"{id}","subject":"{subject}","status":"pending"}}"#)
        };
        std::fs::write(store.join("1.json"), task("1", "Plan")).unwrap();
        let outside = dir.path().join("secret.json");
        std::fs::write(&outside, task("2", "Linked")).unwrap();
        std::os::unix::fs::symlink(&outside, store.join("2.json")).unwrap();
        let padding = "x".repeat(usize::try_from(super::super::tasks::MAX_FILE_BYTES).unwrap());
        std::fs::write(
            store.join("3.json"),
            format!(r#"{{"id":"3","subject":"Huge","status":"pending","pad":"{padding}"}}"#),
        )
        .unwrap();
        nix::unistd::mkfifo(&store.join("4.json"), nix::sys::stat::Mode::S_IRWXU).unwrap();

        let bridge = CliBridge::new(std::time::Duration::from_secs(5));
        let (mut turn, mut out, mut child) = turn_with_store(&bridge, Some(store.clone()));
        run_task_call(&mut turn, &mut out, "h1", "toolu_t1").await;
        let plan = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            wait_for_plan(&bridge, &turn.thread),
        )
        .await
        .expect("the FIFO must not hang the refresh");
        assert_eq!(plan, ["Plan"]);

        // Deleting the last task clears the shown plan.
        let (seq, _, _) = bridge.plan_of(&turn.thread).unwrap();
        std::fs::remove_file(store.join("1.json")).unwrap();
        run_task_call(&mut turn, &mut out, "h2", "toolu_t2").await;
        let mut cleared = false;
        for _ in 0..250 {
            if let Some((next, _, plan)) = bridge.plan_of(&turn.thread)
                && next > seq
            {
                assert!(plan.entries.is_empty(), "{:?}", plan.entries);
                cleared = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(cleared, "the emptied store was never published");

        // A store folder that is itself a link is never followed.
        let linked = dir.path().join("tasks").join("session-2");
        std::os::unix::fs::symlink(&store, &linked).unwrap();
        assert!(super::super::tasks::read_plan(&linked).await.is_none());
        assert!(
            super::super::tasks::read_plan(&dir.path().join("missing"))
                .await
                .is_none()
        );
        #[expect(
            clippy::let_underscore_must_use,
            reason = "test teardown; the child may already have exited"
        )]
        let _ = child.kill().await;
    }

    /// Two task calls finish close together and the first re-read is the
    /// slower one: the plan ends on the second (newer) read, not the first.
    #[tokio::test]
    async fn a_slower_older_task_refresh_never_replaces_a_newer_plan() {
        use ironclaw_host_api::agent_plan::{AgentPlan, PlanEntry, PlanEntryStatus};
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reader: super::super::tasks::PlanReader = {
            let calls = Arc::clone(&calls);
            Arc::new(move |_store| {
                let call = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async move {
                    let (delay, subject) = if call == 0 { (300, "old") } else { (0, "new") };
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                    Some(AgentPlan::new(
                        [PlanEntry::new(
                            subject.to_string(),
                            PlanEntryStatus::Pending,
                        )],
                        None,
                        chrono::Utc::now(),
                    ))
                })
            })
        };
        let bridge = CliBridge::new(std::time::Duration::from_secs(5));
        let (turn, mut out, mut child) = turn_over_cat(&bridge);
        let mut turn = turn;
        turn.tasks = Some(super::super::tasks::TaskRefresher::with_reader(
            PathBuf::from("unused"),
            reader,
        ));
        run_task_call(&mut turn, &mut out, "h1", "toolu_a").await;
        // The first read has started (and sleeps) before the second call.
        for _ in 0..100 {
            if calls.load(std::sync::atomic::Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        run_task_call(&mut turn, &mut out, "h2", "toolu_b").await;
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(wait_for_plan(&bridge, &turn.thread).await, ["new"]);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "test teardown; the child may already have exited"
        )]
        let _ = child.kill().await;
    }

    #[test]
    fn hook_answers_are_success_frames_with_a_decision() {
        let deny: Value =
            serde_json::from_str(&hook_answer("r1", &ToolDecision::Deny("no".into()))).unwrap();
        assert_eq!(deny["response"]["subtype"], "success");
        assert_eq!(
            deny["response"]["response"]["hookSpecificOutput"]["permissionDecision"],
            "deny"
        );
        let allow: Value = serde_json::from_str(&hook_answer("r2", &ToolDecision::Allow)).unwrap();
        assert_eq!(
            allow["response"]["response"]["hookSpecificOutput"]["permissionDecision"],
            "allow"
        );
    }
}
