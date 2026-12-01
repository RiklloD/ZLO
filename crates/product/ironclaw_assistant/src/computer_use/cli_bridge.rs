//! Computer use for CLI runs (Claude, Codex) on the bridge's loopback MCP
//! route, beside the orchestrator tools and `history_search`.
//!
//! A CLI agent runs `claude -p` with `--strict-mcp-config`, so it never gets
//! a computer-use server of its own; without these tools a CLI thread has no
//! computer use even when this Mac's engine is ready. Each tool reaches the
//! same per-thread session the API-model agent uses, so the live view, Stop
//! and take over work the same way.
//!
//! Approval is the bridge's: an acting call waits on the CLI's PreToolUse
//! gate (Claude) or elicitation (Codex) for the thread's owner (or its "Full
//! access" profile) before it reaches this provider, exactly like the CLI's
//! own tools. A tool this provider's own catalog snapshot for the session
//! marks read-only runs without asking, and an acting one on a thread set to
//! read-only is refused at once, nobody asked
//! ([`BridgeToolProvider::call_approval`]); the CLI only ever names the tool.
//!
//! A run nobody started by hand — an orchestrator schedule's turn, or a
//! subagent such a turn delegated (the engine's
//! [`UnattendedRuns`](ironclaw_orchestrator::unattended::UnattendedRuns)) —
//! gets only the reading tools its schedule declared
//! (`computer_use_reads`, [`UnattendedRuns::declared_reads`]): those are
//! listed and run without asking; every other call, any acting one
//! included, is refused at once. A run with nothing declared gets no
//! computer use at all, as in-app.
//!
//! A thread that used computer use before (the same owner's session: tenant,
//! user, thread) gets its engine started when a new run of it lists tools,
//! so its first call does not wait for it.

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;

use ironclaw_cli_providers::bridge::{CliBridge, SESSION_TOKEN_TTL, SessionGrant};
use ironclaw_cli_providers::bridge_tools::{BridgeCallApproval, BridgeToolProvider};
use ironclaw_host_api::ids::InvocationId;
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_orchestrator::model::ThreadRecord;
use ironclaw_orchestrator::unattended::{DeclaredReads, UnattendedRuns};
use ironclaw_product_contracts::computer_use::{
    COMPUTER_USE_RESULT_FRAME, COMPUTER_USE_TOOL_NAME_PREFIX, ComputerUseEngineBinding,
    ComputerUseSession, ComputerUseSessions, ComputerUseToolSpec,
};
use serde_json::{Value, json};

/// Offer this host's computer-use tools to CLI runs on `bridge`'s MCP route,
/// except to the runs `unattended` (the orchestrator's) says nobody started
/// by hand.
pub fn register_computer_use_bridge_tools<S: ComputerUseSessions + 'static>(
    bridge: &CliBridge,
    sessions: Arc<S>,
    unattended: Option<Arc<UnattendedRuns>>,
) {
    bridge.add_tool_provider(Arc::new(ComputerUseBridgeTools {
        sessions,
        unattended,
    }));
}

struct ComputerUseBridgeTools<S> {
    sessions: Arc<S>,
    unattended: Option<Arc<UnattendedRuns>>,
}

/// The answer to a computer-use call from a run nobody started by hand.
const UNATTENDED_REFUSAL: &str = "{\"ok\":false,\"code\":\"unattended\",\"error\":\"Computer use is off in a scheduled turn beyond the reading tools its schedule allows: nobody started it, so nobody is watching this computer's screen. Do the task without it, or say in your answer what needs the screen.\"}";

/// CLI sessions remembered at most. A binding is never dropped while its
/// session's token can still be live; a new session finding the store full
/// of live ones is shown no computer-use tools.
const LISTED_SESSIONS: usize = 4096;

/// Each CLI session's binding (one run of a thread, by its session grant):
/// the engine build it was first shown tools of (`None`: none was
/// attached), when, and the computer-use session of its thread's owner
/// (when the thread record could be read).
type ListedEngines = std::collections::HashMap<
    SessionGrant,
    (
        Option<ComputerUseEngineBinding>,
        Instant,
        Option<ComputerUseSession>,
    ),
>;

/// The engine build each CLI session was first shown tools of. A call goes
/// to that build, so one approved in the CLI before an engine switch or
/// update is refused (`engine_changed`) instead of running on another; a
/// relisting, or a later run of the same thread, never rebinds it. One store
/// for the process: a provider registered again (a second product surface)
/// keeps the bindings.
fn listed_engines() -> std::sync::MutexGuard<'static, ListedEngines> {
    static LISTED: std::sync::OnceLock<std::sync::Mutex<ListedEngines>> =
        std::sync::OnceLock::new();
    LISTED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Threads whose CLI runs called computer use, at most this many (the
/// oldest forgotten first): a later run of one warms its engine.
const USED_THREADS: usize = 1024;

/// The sessions (tenant, user, thread) that called computer use from a CLI
/// run, oldest first.
type UsedThreads = std::collections::VecDeque<ComputerUseSession>;

fn used_threads() -> std::sync::MutexGuard<'static, UsedThreads> {
    static USED: std::sync::OnceLock<std::sync::Mutex<UsedThreads>> = std::sync::OnceLock::new();
    USED.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Remember that `session`'s thread used computer use.
fn remember_use(session: &ComputerUseSession) {
    let mut used = used_threads();
    used.retain(|known| known != session);
    if used.len() >= USED_THREADS {
        used.pop_front();
    }
    used.push_back(session.clone());
}

impl<S: ComputerUseSessions> ComputerUseBridgeTools<S> {
    /// The reads the CLI session's run declared, when it was started with
    /// nobody present; `None` for a run a person started.
    fn unattended(&self, grant: &SessionGrant) -> Option<DeclaredReads> {
        let runs = self.unattended.as_ref()?;
        let run = Some(grant.run_id.as_str());
        runs.run_unattended(&grant.thread_id, run)
            .then(|| runs.declared_reads(&grant.thread_id, run))
    }

    /// The engine's tool name behind an MCP name, when it is one of ours.
    fn engine_tool(&self, name: &str) -> Option<String> {
        let tool = name.strip_prefix(COMPUTER_USE_TOOL_NAME_PREFIX)?;
        self.sessions
            .tools()
            .iter()
            .any(|spec| spec.name == tool)
            .then(|| tool.to_string())
    }
}

fn thread_scope(thread: &ThreadRecord) -> ResourceScope {
    ResourceScope {
        tenant_id: thread.scope.tenant_id.clone(),
        user_id: thread.scope.user_id.clone(),
        agent_id: thread.scope.agent_id.clone(),
        project_id: thread.scope.project_id.clone(),
        mission_id: None,
        thread_id: Some(thread.thread_id.clone()),
        invocation_id: InvocationId::new(),
    }
}

/// The `tools/list` entries of a catalog snapshot.
fn tool_entries(
    snapshot: &[ironclaw_product_contracts::computer_use::ComputerUseToolSpec],
) -> Vec<Value> {
    snapshot
        .iter()
        .map(|spec| {
            json!({
                "name": format!("{COMPUTER_USE_TOOL_NAME_PREFIX}{}", spec.name),
                "description": spec.description,
                "inputSchema": spec.input_schema,
            })
        })
        .collect()
}

/// A reading tool an unattended run's schedule declared by capability id.
fn declared_read(declared: &DeclaredReads, spec: &ComputerUseToolSpec) -> bool {
    spec.reads_only() && declared.iter().any(|id| *id == super::capability_id(spec))
}

/// A call that cannot be tied to the engine build its tools came from.
fn unbound() -> Value {
    text_result(
        json!({"ok": false, "code": "engine_changed", "error": "This computer-use call cannot be tied to the engine your tools came from. Read the app's state again with the computer_use tools you are offered now."}).to_string(),
        true,
    )
}

fn text_result(text: String, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

#[async_trait]
impl<S: ComputerUseSessions + 'static> BridgeToolProvider for ComputerUseBridgeTools<S> {
    fn provider_id(&self) -> Option<&'static str> {
        Some("computer_use")
    }

    /// The engine's pointer while one is attached; its full guide comes
    /// with the first result of each session.
    fn instructions(&self) -> Option<String> {
        self.sessions.pointer()
    }

    /// One snapshot of the engine's catalog: its tools are what this CLI
    /// session is shown, and its engine build what the session is bound to.
    fn tools_for(&self, grant: &SessionGrant, thread: Option<&ThreadRecord>) -> Vec<Value> {
        let declared = self.unattended(grant);
        if declared
            .as_ref()
            .is_some_and(|declared| declared.is_empty())
        {
            return Vec::new();
        }
        let owner = thread.and_then(|thread| ComputerUseSession::from_scope(&thread_scope(thread)));
        // The catalog is read and the session's binding decided under one
        // lock, so two listings racing an engine switch can never show one
        // build's tools while pinning another.
        let mut listed = listed_engines();
        let snapshot = self.sessions.tools();
        let current = snapshot.first().and_then(ComputerUseToolSpec::binding);
        if listed.len() >= LISTED_SESSIONS && !listed.contains_key(grant) {
            // Only sessions whose token has certainly expired (it was minted
            // before their first listing) make room; a live one keeps its
            // binding, so it can never be bound again to another engine.
            listed.retain(|_, (_, first, _)| first.elapsed() < SESSION_TOKEN_TTL);
            if listed.len() >= LISTED_SESSIONS {
                return Vec::new();
            }
        }
        // Decided once for the session's life, by its first listing with an
        // engine attached: a listing made while one of its calls waits for
        // approval never moves that call to another build, and the session
        // is only ever shown tools of the build it is bound to (a later run
        // is shown the new one). A listing with none attached takes no slot.
        let shown = match (listed.get_mut(grant), &current) {
            (Some((bound, _, session)), _) => {
                if session.is_none() {
                    session.clone_from(&owner);
                }
                bound.is_some() && *bound == current
            }
            (None, Some(_)) => {
                listed.insert(
                    grant.clone(),
                    (current.clone(), Instant::now(), owner.clone()),
                );
                true
            }
            (None, None) => false,
        };
        drop(listed);
        if !shown {
            return Vec::new();
        }
        // The same owner's thread used computer use before: start its
        // engine now. Matched on the whole session, never the thread id
        // alone (another tenant or user may hold the same id).
        if let Some(owner) = owner
            && used_threads().contains(&owner)
        {
            self.sessions.prewarm(&owner, None);
        }
        match declared {
            // Nobody is present: only the reads its schedule declared.
            Some(declared) => {
                let shown: Vec<ComputerUseToolSpec> = snapshot
                    .iter()
                    .filter(|spec| declared_read(&declared, spec))
                    .cloned()
                    .collect();
                tool_entries(&shown)
            }
            None => tool_entries(&snapshot),
        }
    }

    /// By the catalog of the engine build this session was bound to when it
    /// listed tools (and still attached), never by anything the CLI sends
    /// besides the tool's name: a read-only tool runs without asking; an
    /// acting one the lane would refuse now (its owner set the thread to
    /// read-only) is refused with the lane's own answer; anything else asks.
    /// In a run nobody started by hand every call is refused at once but a
    /// reading tool its schedule declared.
    fn call_approval(&self, grant: &SessionGrant, name: &str) -> BridgeCallApproval {
        let Some(tool) = name.strip_prefix(COMPUTER_USE_TOOL_NAME_PREFIX) else {
            return BridgeCallApproval::Ask;
        };
        let declared = self.unattended(grant);
        let refuse = || BridgeCallApproval::Refuse(UNATTENDED_REFUSAL.to_string());
        let Some((Some(bound), _, owner)) = listed_engines().get(grant).cloned() else {
            return match declared {
                Some(_) => refuse(),
                None => BridgeCallApproval::Ask,
            };
        };
        let tools = self.sessions.tools();
        let Some(spec) = tools
            .iter()
            .find(|spec| spec.name == tool && spec.binding().as_ref() == Some(&bound))
        else {
            return match declared {
                Some(_) => refuse(),
                None => BridgeCallApproval::Ask,
            };
        };
        if let Some(declared) = declared {
            return if declared_read(&declared, spec) {
                BridgeCallApproval::Allow
            } else {
                refuse()
            };
        }
        if spec.reads_only() {
            return BridgeCallApproval::Allow;
        }
        match owner.and_then(|owner| self.sessions.refusal_before_approval(&owner, tool)) {
            Some(refusal) => BridgeCallApproval::Refuse(refusal.to_string()),
            None => BridgeCallApproval::Ask,
        }
    }

    fn tools(&self) -> Vec<Value> {
        tool_entries(&self.sessions.tools())
    }

    fn handles(&self, name: &str) -> bool {
        self.engine_tool(name).is_some()
    }

    /// Every call comes from a CLI session ([`Self::call_in_run`]); one with
    /// no session cannot be tied to an engine build.
    async fn call(&self, _thread: &ThreadRecord, _name: &str, _arguments: &Value) -> Value {
        unbound()
    }

    /// A call from the CLI session the route authenticated: the token's
    /// run of this thread, which is what [`Self::tools_for`] bound.
    async fn call_in_run(
        &self,
        thread: &ThreadRecord,
        run_id: &str,
        name: &str,
        arguments: &Value,
    ) -> Value {
        let grant = &SessionGrant {
            thread_id: thread.thread_id.clone(),
            run_id: run_id.to_string(),
        };
        let Some(tool) = self.engine_tool(name) else {
            return text_result(format!("{name} is not a computer-use tool"), true);
        };
        // The engine build this CLI session was shown (and approved the
        // call for). A call with no engine on record (never listed, or
        // listed while none was attached) is refused: it cannot be tied to
        // an engine.
        let declared = self.unattended(grant);
        let Some((Some(engine), _, _)) = listed_engines().get(grant).cloned() else {
            return match declared {
                Some(_) => text_result(UNATTENDED_REFUSAL.to_string(), true),
                None => unbound(),
            };
        };
        // Refused here too: a CLI whose gate this provider cannot answer
        // (Antigravity asks the owner) must still never reach the engine
        // with anything but a declared read.
        if let Some(declared) = declared {
            let tools = self.sessions.tools();
            let allowed = tools.iter().any(|spec| {
                spec.name == tool
                    && spec.binding().as_ref() == Some(&engine)
                    && declared_read(&declared, spec)
            });
            if !allowed {
                return text_result(UNATTENDED_REFUSAL.to_string(), true);
            }
        }
        if !arguments.is_object() {
            return text_result("computer-use arguments must be an object".into(), true);
        }
        let scope = thread_scope(thread);
        let session = ComputerUseSession::from_scope(&scope);
        if let Some(session) = &session {
            remember_use(session);
        }
        let mut output = self
            .sessions
            .call_tool(scope, Some(&engine), &tool, arguments.clone())
            .await;
        // The screenshot number is host bookkeeping; the picture itself goes
        // to the agent as an image block.
        let frame = output
            .as_object_mut()
            .and_then(|fields| fields.remove(COMPUTER_USE_RESULT_FRAME))
            .and_then(|seq| seq.as_u64());
        let ok = output.get("ok").and_then(Value::as_bool) == Some(true);
        let text = match output.get("result").and_then(Value::as_str) {
            Some(result) if ok => result.to_string(),
            _ => output.to_string(),
        };
        let mut content = vec![json!({"type": "text", "text": text})];
        if let (Some(seq), Some(session)) = (frame, &session) {
            let result_ref = format!("cli-bridge:{}", uuid::Uuid::new_v4());
            self.sessions.bind_result_frame(session, seq, &result_ref);
            if let Some(image) = self.sessions.result_image(session, &result_ref) {
                content.push(json!({
                    "type": "image",
                    "data": image.data,
                    "mimeType": image.mime_type,
                }));
            }
        }
        json!({"content": content, "isError": !ok})
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use ironclaw_cli_providers::bridge::{SessionGrant, serve_mcp};
    use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
    use ironclaw_orchestrator::engine::Engine;
    use ironclaw_orchestrator::model::{RuntimeId, ThreadScope};
    use ironclaw_product_contracts::computer_use::{
        ComputerUseControlAction, ComputerUseFrameRequest, ComputerUseImage, ComputerUseToolEffect,
        ComputerUseToolSpec,
    };

    use super::*;

    /// One recorded call: scope, engine build (`<engine>@<generation>`),
    /// tool, input.
    type RecordedCall = (ResourceScope, Option<String>, String, Value);

    /// Records each call's scope and input; answers like the engine, with a
    /// screenshot number, and keeps bound frames like the session does.
    #[derive(Default)]
    struct RecordingSessions {
        tools: Mutex<Vec<ComputerUseToolSpec>>,
        calls: Mutex<Vec<RecordedCall>>,
        bound: Mutex<Vec<(ComputerUseSession, u64, String)>>,
        warmed: Mutex<Vec<ComputerUseSession>>,
        /// Sessions set to read-only: their acting tools are refused.
        read_only: Mutex<Vec<ComputerUseSession>>,
    }

    #[async_trait]
    impl ComputerUseSessions for RecordingSessions {
        fn tools(&self) -> Arc<[ComputerUseToolSpec]> {
            self.tools.lock().unwrap().clone().into()
        }
        fn pointer(&self) -> Option<String> {
            (!self.tools.lock().unwrap().is_empty())
                .then(|| "Start with computer_use_get_app_state.".to_string())
        }
        async fn call_tool(
            &self,
            scope: ResourceScope,
            engine: Option<&ComputerUseEngineBinding>,
            tool: &str,
            input: Value,
        ) -> Value {
            self.calls.lock().unwrap().push((
                scope,
                engine.map(|binding| {
                    format!(
                        "{}@{}",
                        binding.engine,
                        binding.generation.as_deref().unwrap_or("any")
                    )
                }),
                tool.to_string(),
                input,
            ));
            if tool == "click" {
                json!({"ok": false, "code": "human_has_control", "error": "You have control."})
            } else {
                json!({"ok": true, "result": "Finder window tree", COMPUTER_USE_RESULT_FRAME: 3})
            }
        }
        fn bind_result_frame(&self, session: &ComputerUseSession, seq: u64, result_ref: &str) {
            self.bound
                .lock()
                .unwrap()
                .push((session.clone(), seq, result_ref.to_string()));
        }
        fn result_image(
            &self,
            session: &ComputerUseSession,
            result_ref: &str,
        ) -> Option<ComputerUseImage> {
            let bound = self.bound.lock().unwrap();
            bound
                .iter()
                .any(|(s, seq, r)| s == session && *seq == 3 && r == result_ref)
                .then(|| ComputerUseImage {
                    mime_type: "image/jpeg".into(),
                    data: "/9j/4A==".into(),
                })
        }
        fn session_view(&self, _: &ComputerUseSession, _: Option<u64>) -> Value {
            Value::Null
        }
        fn viewer_state(&self, _: &TenantId, _: &UserId, _: Option<&str>) -> Value {
            Value::Null
        }
        async fn window_frame(&self, _: &ComputerUseSession, _: &ComputerUseFrameRequest) -> Value {
            Value::Null
        }
        async fn control(
            &self,
            _: &ComputerUseSession,
            _: ComputerUseControlAction,
            _: Option<&str>,
        ) -> Value {
            Value::Null
        }
        fn prewarm(&self, session: &ComputerUseSession, _tool: Option<&str>) {
            self.warmed.lock().unwrap().push(session.clone());
        }
        fn refusal_before_approval(
            &self,
            session: &ComputerUseSession,
            tool: &str,
        ) -> Option<Value> {
            (tool != "get_app_state" && self.read_only.lock().unwrap().contains(session))
                .then(|| json!({"ok": false, "code": "read_only"}))
        }
        async fn thread_stopped(&self, _: &TenantId, _: &ThreadId) {}
        async fn turn_ended(&self, _: &TenantId, _: &ThreadId) {}
    }

    fn spec(name: &str) -> ComputerUseToolSpec {
        ComputerUseToolSpec {
            name: name.into(),
            description: format!("{name} desc"),
            input_schema: json!({"type": "object", "properties": {"app": {"type": "string"}}}),
            engine: Some("eng-a".into()),
            generation: Some("g1".into()),
            effect: if name == "get_app_state" {
                ComputerUseToolEffect::Read
            } else {
                ComputerUseToolEffect::Act
            },
        }
    }

    /// A CLI thread (Claude `-p`, `--strict-mcp-config`) gets this host's
    /// computer use on its MCP route: listed beside the orchestrator tools,
    /// run in the session of its own thread, the screenshot handed back as
    /// an image block, a refusal as a tool error.
    #[tokio::test]
    async fn cli_runs_reach_the_thread_computer_use_session_over_the_bridge() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(
            libsql::Builder::new_local(dir.path().join("o.db"))
                .build()
                .await
                .unwrap(),
        );
        let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
        let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
        let thread = ThreadId::new("cli-cu").unwrap();
        engine
            .store()
            .ensure_thread(&ThreadRecord::new(
                thread.clone(),
                ThreadScope {
                    tenant_id: TenantId::new("t").unwrap(),
                    user_id: UserId::new("u").unwrap(),
                    agent_id: None,
                    project_id: None,
                },
                RuntimeId::new("claude-cli-2").unwrap(),
            ))
            .await
            .unwrap();
        let sessions = Arc::new(RecordingSessions {
            tools: Mutex::new(vec![spec("get_app_state"), spec("click")]),
            ..RecordingSessions::default()
        });
        let bridge = CliBridge::new(Duration::from_secs(10));
        register_computer_use_bridge_tools(&bridge, Arc::clone(&sessions), None);
        let token = bridge.mint_token(
            SessionGrant {
                thread_id: thread.clone(),
                run_id: "r".into(),
            },
            Duration::from_secs(60),
        );
        let auth = format!("Bearer {token}");
        let send = |body: Value| {
            let (bridge, engine, auth) = (Arc::clone(&bridge), Arc::clone(&engine), auth.clone());
            async move {
                serve_mcp(
                    &bridge,
                    &engine,
                    true,
                    Some(&auth),
                    body.to_string().as_bytes(),
                )
                .await
                .unwrap()
                .unwrap()
            }
        };

        let list = send(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).await;
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(names.contains(&"computer_use_get_app_state"), "{names:?}");
        assert!(names.contains(&"computer_use_click"), "{names:?}");
        assert!(
            names.iter().any(|n| n.starts_with("t3_")),
            "orchestrator tools stay listed: {names:?}"
        );

        let state = send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
        .await;
        assert_eq!(state["result"]["isError"], false, "{state}");
        assert_eq!(
            state["result"]["content"],
            json!([
                {"type": "text", "text": "Finder window tree"},
                {"type": "image", "data": "/9j/4A==", "mimeType": "image/jpeg"}
            ])
        );
        {
            let calls = sessions.calls.lock().unwrap();
            let (scope, engine, tool, input) = &calls[0];
            assert_eq!(tool, "get_app_state");
            assert_eq!(
                engine.as_deref(),
                Some("eng-a@g1"),
                "the call goes to the engine build that offered the tool"
            );
            assert_eq!(input, &json!({"app": "Finder"}));
            assert_eq!(scope.thread_id.as_ref(), Some(&thread));
            assert_eq!(scope.user_id.as_str(), "u");
            assert_eq!(scope.tenant_id.as_str(), "t");
        }

        let click = send(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "computer_use_click", "arguments": {"app": "Finder"}}}))
        .await;
        assert_eq!(click["result"]["isError"], true, "{click}");
        let text = click["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("human_has_control"), "{text}");
        assert_eq!(click["result"]["content"].as_array().unwrap().len(), 1);

        // A name the engine does not serve is not ours.
        let unknown = send(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {"name": "computer_use_format_disk", "arguments": {}}}))
        .await;
        assert_ne!(unknown["result"]["isError"], false);
        assert_eq!(sessions.calls.lock().unwrap().len(), 2);

        // The engine is switched after this CLI was shown its tools (and
        // approved a call): the call still names the engine it was shown, so
        // the lane refuses it rather than running it on the new engine.
        for tool in sessions.tools.lock().unwrap().iter_mut() {
            tool.engine = Some("eng-b".into());
            tool.generation = Some("g7".into());
        }
        send(json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
        .await;
        assert_eq!(
            sessions.calls.lock().unwrap()[2].1.as_deref(),
            Some("eng-a@g1"),
            "the engine this CLI was shown, not the one attached now"
        );
        // A listing later in the same run (while that call could still wait
        // for approval) never moves the run to the new engine.
        let relisted = send(json!({"jsonrpc": "2.0", "id": 6, "method": "tools/list"})).await;
        let offered = |list: &Value| {
            list["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|tool| {
                    tool["name"]
                        .as_str()
                        .is_some_and(|name| name.starts_with(COMPUTER_USE_TOOL_NAME_PREFIX))
                })
                .count()
        };
        assert_eq!(
            offered(&relisted),
            0,
            "never shown another build's tools: {relisted}"
        );
        send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
        .await;
        assert_eq!(
            sessions.calls.lock().unwrap()[3].1.as_deref(),
            Some("eng-a@g1"),
            "pinned for the run"
        );

        // The thread's next run is shown, and bound to, the new engine.
        let next_run = format!(
            "Bearer {}",
            bridge.mint_token(
                SessionGrant {
                    thread_id: thread.clone(),
                    run_id: "r2".into(),
                },
                Duration::from_secs(60),
            )
        );
        let send_next = |body: Value| {
            let (bridge, engine, auth) =
                (Arc::clone(&bridge), Arc::clone(&engine), next_run.clone());
            async move {
                serve_mcp(
                    &bridge,
                    &engine,
                    true,
                    Some(&auth),
                    body.to_string().as_bytes(),
                )
                .await
                .unwrap()
                .unwrap()
            }
        };
        send_next(json!({"jsonrpc": "2.0", "id": 8, "method": "tools/list"})).await;
        send_next(json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call",
            "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
        .await;
        assert_eq!(
            sessions.calls.lock().unwrap()[4].1.as_deref(),
            Some("eng-b@g7")
        );

        // An update installs another build of the same engine: each run's
        // calls still name the build it was shown.
        for tool in sessions.tools.lock().unwrap().iter_mut() {
            tool.generation = Some("g8".into());
        }
        send_next(json!({"jsonrpc": "2.0", "id": 10, "method": "tools/list"})).await;
        send_next(json!({"jsonrpc": "2.0", "id": 11, "method": "tools/call",
            "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
        .await;
        send(json!({"jsonrpc": "2.0", "id": 12, "method": "tools/call",
            "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
        .await;
        let bound: Vec<Option<String>> = sessions
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| call.1.clone())
            .collect();
        assert_eq!(
            bound[5].as_deref(),
            Some("eng-b@g7"),
            "the build this run was shown, not the update"
        );
        assert_eq!(bound[6].as_deref(), Some("eng-a@g1"));

        // A run that listed while no engine was attached has no binding:
        // a call it makes is refused, never run unbound. Once an engine is
        // attached, its next listing binds it to that engine.
        sessions.tools.lock().unwrap().clear();
        let bare = format!(
            "Bearer {}",
            bridge.mint_token(
                SessionGrant {
                    thread_id: thread.clone(),
                    run_id: "r3".into(),
                },
                Duration::from_secs(60),
            )
        );
        let send_bare = |body: Value| {
            let (bridge, engine, auth) = (Arc::clone(&bridge), Arc::clone(&engine), bare.clone());
            async move {
                serve_mcp(
                    &bridge,
                    &engine,
                    true,
                    Some(&auth),
                    body.to_string().as_bytes(),
                )
                .await
                .unwrap()
                .unwrap()
            }
        };
        let empty = send_bare(json!({"jsonrpc": "2.0", "id": 13, "method": "tools/list"})).await;
        assert_eq!(offered(&empty), 0);
        sessions.tools.lock().unwrap().push(spec("get_app_state"));
        let refused = send_bare(json!({"jsonrpc": "2.0", "id": 14, "method": "tools/call",
            "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
        .await;
        assert_eq!(refused["result"]["isError"], true, "{refused}");
        assert!(
            refused["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("engine_changed")
        );
        assert_eq!(sessions.calls.lock().unwrap().len(), 7, "never dispatched");
        let listed = send_bare(json!({"jsonrpc": "2.0", "id": 15, "method": "tools/list"})).await;
        assert_eq!(offered(&listed), 1, "bound once an engine is attached");
        send_bare(json!({"jsonrpc": "2.0", "id": 16, "method": "tools/call",
            "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Finder"}}}))
        .await;
        assert_eq!(
            sessions.calls.lock().unwrap()[7].1.as_deref(),
            Some("eng-a@g1")
        );
    }

    /// How a CLI call is approved is this provider's call, from the catalog
    /// of the engine build the session was bound to: a reading tool of that
    /// build runs unasked; an acting one asks, or is refused at once on a
    /// thread its owner set to read-only; an unbound session, a name that is
    /// not ours, or a build no longer attached asks. A later run of a thread
    /// that used computer use warms its engine when it lists tools, for that
    /// owner's session only.
    #[tokio::test]
    async fn reads_skip_approval_by_the_bound_catalog_and_a_used_thread_warms_up() {
        let sessions = Arc::new(RecordingSessions {
            tools: Mutex::new(vec![spec("get_app_state"), spec("click")]),
            ..RecordingSessions::default()
        });
        let tools = ComputerUseBridgeTools {
            sessions: Arc::clone(&sessions),
            unattended: None,
        };
        let thread_id = ThreadId::new("cli-cu-reads").unwrap();
        let grant = |run: &str| SessionGrant {
            thread_id: thread_id.clone(),
            run_id: run.into(),
        };
        let record_of = |user: &str| {
            ThreadRecord::new(
                thread_id.clone(),
                ThreadScope {
                    tenant_id: TenantId::new("t").unwrap(),
                    user_id: UserId::new(user).unwrap(),
                    agent_id: None,
                    project_id: None,
                },
                RuntimeId::new("claude-cli-2").unwrap(),
            )
        };
        let record = record_of("u");
        let approval = |run: &str, name: &str| tools.call_approval(&grant(run), name);
        let read = "computer_use_get_app_state";
        let click = "computer_use_click";
        assert_eq!(
            approval("r1", read),
            BridgeCallApproval::Ask,
            "never listed"
        );
        assert!(!tools.tools_for(&grant("r1"), Some(&record)).is_empty());
        assert_eq!(approval("r1", read), BridgeCallApproval::Allow);
        assert_eq!(approval("r1", click), BridgeCallApproval::Ask);
        assert_eq!(approval("r1", "get_app_state"), BridgeCallApproval::Ask);
        assert!(
            sessions.warmed.lock().unwrap().is_empty(),
            "a thread that never used computer use is not warmed"
        );

        // Its owner sets the thread to read-only: the click is refused with
        // the lane's answer, nobody asked; reads still run.
        let owner = ComputerUseSession::from_scope(&thread_scope(&record)).unwrap();
        sessions.read_only.lock().unwrap().push(owner.clone());
        match approval("r1", click) {
            BridgeCallApproval::Refuse(reason) => assert!(reason.contains("read_only"), "{reason}"),
            other => panic!("refused at once, got {other:?}"),
        }
        assert_eq!(approval("r1", read), BridgeCallApproval::Allow);
        sessions.read_only.lock().unwrap().clear();

        tools
            .call_in_run(&record, "r1", read, &json!({"app": "Finder"}))
            .await;
        assert!(!tools.tools_for(&grant("r2"), Some(&record)).is_empty());
        let warmed = sessions.warmed.lock().unwrap().clone();
        assert_eq!(warmed, [owner], "the next run warms the owner's engine");

        // Another user's thread with the same id is not that session.
        assert!(
            !tools
                .tools_for(&grant("r3"), Some(&record_of("v")))
                .is_empty()
        );
        assert!(!tools.tools_for(&grant("r4"), None).is_empty());
        assert_eq!(
            sessions.warmed.lock().unwrap().len(),
            1,
            "never by id alone"
        );

        // Another build attached: run r1 is bound to the old one, so its
        // reads ask again (the lane would refuse them anyway).
        for tool in sessions.tools.lock().unwrap().iter_mut() {
            tool.generation = Some("g2".into());
        }
        assert_eq!(approval("r1", read), BridgeCallApproval::Ask);
    }

    /// A CLI runtime stand-in that starts each turn as the next pinned run.
    struct ScheduledCli;

    #[async_trait]
    impl ironclaw_orchestrator::runtime::TurnRuntime for ScheduledCli {
        fn id(&self) -> RuntimeId {
            RuntimeId::new("scheduled-cli").unwrap()
        }
        fn capabilities(&self) -> ironclaw_orchestrator::runtime::RuntimeCapabilities {
            ironclaw_orchestrator::runtime::RuntimeCapabilities::default()
        }
        async fn create_thread(
            &self,
            _request: ironclaw_orchestrator::runtime::CreateThread,
        ) -> Result<
            ironclaw_orchestrator::runtime::CreatedThread,
            ironclaw_orchestrator::runtime::RuntimeError,
        > {
            Err(ironclaw_orchestrator::runtime::RuntimeError::Unavailable(
                "unused".into(),
            ))
        }
        async fn start_turn(
            &self,
            _thread: &ThreadRecord,
            _input: ironclaw_orchestrator::runtime::TurnInput,
        ) -> Result<
            ironclaw_orchestrator::runtime::TurnAdmission,
            ironclaw_orchestrator::runtime::RuntimeError,
        > {
            Ok(ironclaw_orchestrator::runtime::TurnAdmission::Started {
                run_id: Some("scheduled-run".into()),
            })
        }
        async fn steer(
            &self,
            _thread: &ThreadRecord,
            _text: &str,
            _how: ironclaw_orchestrator::runtime::SteerHow,
        ) -> Result<
            ironclaw_orchestrator::runtime::SteerOutcome,
            ironclaw_orchestrator::runtime::RuntimeError,
        > {
            Ok(ironclaw_orchestrator::runtime::SteerOutcome::Steered)
        }
        async fn cancel(
            &self,
            _thread: &ThreadRecord,
            _reason: &str,
        ) -> Result<(), ironclaw_orchestrator::runtime::RuntimeError> {
            Ok(())
        }
        async fn history(
            &self,
            _thread: &ThreadRecord,
            _limit: usize,
        ) -> Result<
            Vec<ironclaw_orchestrator::runtime::HistoryMessage>,
            ironclaw_orchestrator::runtime::RuntimeError,
        > {
            Ok(Vec::new())
        }
    }

    /// An orchestrator schedule's prompt drains from the queue as a CLI
    /// turn: on the bridge that run is listed no computer use, and every
    /// call of it, a read included, is refused at once without reaching the
    /// engine. Another run of the same thread keeps it.
    #[tokio::test]
    async fn a_scheduled_cli_run_gets_no_computer_use_over_the_bridge() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(
            libsql::Builder::new_local(dir.path().join("o.db"))
                .build()
                .await
                .unwrap(),
        );
        let runtime = Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(db).unwrap());
        let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
        engine.register_runtime(Arc::new(ScheduledCli));
        let thread = ThreadId::new("cli-cu-scheduled").unwrap();
        engine
            .store()
            .ensure_thread(&ThreadRecord::new(
                thread.clone(),
                ThreadScope {
                    tenant_id: TenantId::new("t").unwrap(),
                    user_id: UserId::new("u").unwrap(),
                    agent_id: None,
                    project_id: None,
                },
                RuntimeId::new("scheduled-cli").unwrap(),
            ))
            .await
            .unwrap();
        engine
            .store()
            .queue_add(
                &thread,
                "[Scheduled: Mail]\n\nread my mail",
                ironclaw_orchestrator::model::Author::Schedule,
            )
            .await
            .unwrap();
        engine.tick().await;

        let sessions = Arc::new(RecordingSessions {
            tools: Mutex::new(vec![spec("get_app_state"), spec("click")]),
            ..RecordingSessions::default()
        });
        let bridge = CliBridge::new(Duration::from_secs(10));
        register_computer_use_bridge_tools(
            &bridge,
            Arc::clone(&sessions),
            Some(engine.unattended_runs()),
        );
        let grant = |run: &str| SessionGrant {
            thread_id: thread.clone(),
            run_id: run.into(),
        };
        let token = bridge.mint_token(grant("scheduled-run"), Duration::from_secs(60));
        let auth = format!("Bearer {token}");
        let send = |body: Value| {
            let (bridge, engine, auth) = (Arc::clone(&bridge), Arc::clone(&engine), auth.clone());
            async move {
                serve_mcp(
                    &bridge,
                    &engine,
                    true,
                    Some(&auth),
                    body.to_string().as_bytes(),
                )
                .await
                .unwrap()
                .unwrap()
            }
        };

        let list = send(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).await;
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(
            !names
                .iter()
                .any(|n| n.starts_with(COMPUTER_USE_TOOL_NAME_PREFIX)),
            "a scheduled run is listed no computer use: {names:?}"
        );
        let read = send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "computer_use_get_app_state", "arguments": {"app": "Mail"}}}))
        .await;
        assert_eq!(read["result"]["isError"], true, "{read}");
        assert!(read.to_string().contains("unattended"), "{read}");
        assert!(sessions.calls.lock().unwrap().is_empty(), "never reached");

        // The CLI's own gate (Claude's PreToolUse, Codex's elicitation) asks
        // the provider first: refused at once, a read included.
        let provider = ComputerUseBridgeTools {
            sessions: Arc::clone(&sessions),
            unattended: Some(engine.unattended_runs()),
        };
        for name in ["computer_use_get_app_state", "computer_use_click"] {
            match provider.call_approval(&grant("scheduled-run"), name) {
                BridgeCallApproval::Refuse(reason) => {
                    assert!(reason.contains("unattended"), "{reason}")
                }
                other => panic!("{name}: refused at once, got {other:?}"),
            }
        }
        // Another run of the thread (the person's) keeps computer use.
        assert!(!provider.tools_for(&grant("person-run"), None).is_empty());
        assert_eq!(
            provider.call_approval(&grant("person-run"), "computer_use_get_app_state"),
            BridgeCallApproval::Allow
        );

        // A schedule that declared reads: its run is listed and allowed
        // exactly the declared reading tools; an acting tool stays refused
        // even when declared.
        let declared = ThreadId::new("cli-cu-declared").unwrap();
        engine
            .store()
            .ensure_thread(&ThreadRecord::new(
                declared.clone(),
                ThreadScope {
                    tenant_id: TenantId::new("t").unwrap(),
                    user_id: UserId::new("u").unwrap(),
                    agent_id: None,
                    project_id: None,
                },
                RuntimeId::new("scheduled-cli").unwrap(),
            ))
            .await
            .unwrap();
        engine
            .store()
            .queue_add_scheduled(
                &declared,
                "[Scheduled: Chats]\n\nsummarize my chat list",
                &[
                    "computer_use.eng-a.get_app_state".to_string(),
                    "computer_use.eng-a.click".to_string(),
                ],
            )
            .await
            .unwrap();
        engine.tick().await;
        let run = SessionGrant {
            thread_id: declared.clone(),
            run_id: "scheduled-run".into(),
        };
        let listed: Vec<String> = provider
            .tools_for(&run, None)
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_string))
            .collect();
        assert_eq!(listed, vec!["computer_use_get_app_state".to_string()]);
        assert_eq!(
            provider.call_approval(&run, "computer_use_get_app_state"),
            BridgeCallApproval::Allow
        );
        assert!(matches!(
            provider.call_approval(&run, "computer_use_click"),
            BridgeCallApproval::Refuse(_)
        ));
        let record = engine.store().thread(&declared).await.unwrap().unwrap();
        let clicked = provider
            .call_in_run(&record, "scheduled-run", "computer_use_click", &json!({}))
            .await;
        assert_eq!(clicked["isError"], true, "{clicked}");
        assert!(
            sessions.calls.lock().unwrap().is_empty(),
            "an act never runs"
        );
        let read = provider
            .call_in_run(
                &record,
                "scheduled-run",
                "computer_use_get_app_state",
                &json!({"app": "WhatsApp"}),
            )
            .await;
        assert_eq!(read["isError"], false, "{read}");
        let calls = sessions.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].2, "get_app_state");
    }
}
