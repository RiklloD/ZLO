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
//! marks read-only runs without asking unless the thread owner's per-tool
//! setting says otherwise (read through the same settings provider and gate
//! precedence as in-app, [`approval_gate_verdict`]: Disabled refuses, Ask
//! each time asks, unreadable settings refuse), and an acting one on a
//! thread set to read-only is refused at once, nobody asked
//! ([`BridgeToolProvider::call_approval`]); the CLI only ever names the tool.
//! An acting tool on a read-only thread is refused `read_only` before its
//! setting is read, as in-app. A CLI that lets a refused call through to
//! read its reason (Codex) gains nothing by it: the bridge holds each
//! ask's decision for that very call (its tool and arguments) and answers
//! the call by it, whatever changed since the ask, and refuses a call no
//! ask decided (`ironclaw_cli_providers`' decision ledger). Every call that
//! does reach this provider is checked again
//! ([`BridgeToolProvider::call_in_run`]).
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
use std::time::{Duration, Instant};

use async_trait::async_trait;

use ironclaw_approvals::{
    ApprovalGateQuery, ApprovalGateVerdict, ApprovalSettingsProvider, approval_gate_verdict,
};

use ironclaw_cli_providers::bridge::{CliBridge, SESSION_TOKEN_TTL, SessionGrant};
use ironclaw_cli_providers::bridge_tools::{BridgeCallApproval, BridgeToolProvider};
use ironclaw_host_api::ids::{CapabilityId, InvocationId};
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_host_api::scope::Principal;
use ironclaw_loop_host::{SETTINGS_UNAVAILABLE_REFUSAL, TOOL_DISABLED_REFUSAL};
use ironclaw_orchestrator::model::ThreadRecord;
use ironclaw_orchestrator::unattended::{DeclaredReads, UnattendedRuns};
use ironclaw_product_contracts::computer_use::{
    COMPUTER_USE_RESULT_FRAME, COMPUTER_USE_TOOL_NAME_PREFIX, ComputerUseEngineBinding,
    ComputerUseSession, ComputerUseSessions, ComputerUseToolSpec,
};
use serde_json::{Value, json};

/// Offer this host's computer-use tools to CLI runs on `bridge`'s MCP route,
/// except to the runs `unattended` (the orchestrator's) says nobody started
/// by hand. `settings` is the approval settings provider the in-app gate
/// reads (the thread owner's per-tool settings, under the thread's profile).
pub fn register_computer_use_bridge_tools<S: ComputerUseSessions + 'static>(
    bridge: &CliBridge,
    sessions: Arc<S>,
    unattended: Option<Arc<UnattendedRuns>>,
    settings: Arc<dyn ApprovalSettingsProvider>,
) {
    bridge.add_tool_provider(Arc::new(ComputerUseBridgeTools {
        sessions,
        unattended,
        settings,
    }));
}

struct ComputerUseBridgeTools<S> {
    sessions: Arc<S>,
    unattended: Option<Arc<UnattendedRuns>>,
    settings: Arc<dyn ApprovalSettingsProvider>,
}

/// How long a reading tool's settings may take to read: longer is read as
/// unreadable (refused). The CLI's ask waits on it.
const SETTINGS_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// What the thread owner's settings say about one reading call.
#[derive(Debug, PartialEq, Eq)]
enum ReadSetting {
    Run,
    /// The person set it to ask each time.
    Ask,
    /// Disabled, or the settings could not be read: the refusal the model
    /// reads.
    Refuse(String),
}

fn settings_refusal(code: &str, message: &str) -> String {
    json!({"ok": false, "code": code, "error": message}).to_string()
}

/// The answer to a computer-use call from a run nobody started by hand.
const UNATTENDED_REFUSAL: &str = "{\"ok\":false,\"code\":\"unattended\",\"error\":\"Computer use is off in a scheduled turn beyond the reading tools its schedule allows: nobody started it, so nobody is watching this computer's screen. Do the task without it, or say in your answer what needs the screen.\"}";

/// CLI sessions remembered at most. A binding is never dropped while its
/// session's token can still be live; a new session finding the store full
/// of live ones is shown no computer-use tools.
const LISTED_SESSIONS: usize = 4096;

/// Each CLI session's binding (one run of a thread, by its session grant):
/// the engine build it was first shown tools of (`None`: none was
/// attached), when, and its thread's scope (owner, profile, thread; when
/// the thread record could be read).
type ListedEngines = std::collections::HashMap<
    SessionGrant,
    (
        Option<ComputerUseEngineBinding>,
        Instant,
        Option<ResourceScope>,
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

    /// The thread owner's per-tool setting for a reading tool, decided like
    /// the in-app private-read gate (`SyntheticCapabilityEffect::PrivateRead`):
    /// the same settings provider, capability id (`computer_use.<engine>.<tool>`),
    /// grantee and precedence. Never runs on a global auto-approve (nor a Full
    /// access only inherited from it); an explicit Full-access profile runs it.
    async fn read_setting(&self, scope: &ResourceScope, spec: &ComputerUseToolSpec) -> ReadSetting {
        let unreadable = || {
            ReadSetting::Refuse(settings_refusal(
                "settings_unavailable",
                SETTINGS_UNAVAILABLE_REFUSAL,
            ))
        };
        let capability = match CapabilityId::new(super::capability_id(spec)) {
            Ok(capability) => capability,
            Err(error) => {
                tracing::debug!(%error, "computer use: tool has no valid capability id");
                return unreadable();
            }
        };
        let grantee = match crate::outbound_delivery_synthetic_provider() {
            Ok(provider) => Principal::Extension(provider),
            Err(error) => {
                tracing::debug!(%error, "computer use: synthetic grantee is invalid");
                return unreadable();
            }
        };
        let mut scope = scope.clone();
        scope.invocation_id = InvocationId::new();
        let verdict = approval_gate_verdict(
            self.settings.as_ref(),
            ApprovalGateQuery {
                scope: &scope,
                capability_id: &capability,
                grantee: &grantee,
                approved_for_this_invocation: false,
                force_approval: false,
                exempt_from_approval: true,
                global_auto_approve_eligible: false,
                inherited_full_access_eligible: false,
                always_allow_eligible: true,
                approved_for_this_task: false,
                policy_requires_approval: true,
            },
        );
        match tokio::time::timeout(SETTINGS_READ_TIMEOUT, verdict).await {
            Ok(ApprovalGateVerdict::Allow) => ReadSetting::Run,
            Ok(ApprovalGateVerdict::RequireApproval) => ReadSetting::Ask,
            Ok(ApprovalGateVerdict::Deny) => {
                ReadSetting::Refuse(settings_refusal("disabled", TOOL_DISABLED_REFUSAL))
            }
            Ok(ApprovalGateVerdict::SettingsUnavailable) => unreadable(),
            Err(_elapsed) => {
                tracing::debug!("computer use: tool approval settings read timed out");
                unreadable()
            }
        }
    }

    /// The catalog entry of `tool` in the engine build `bound`, while that
    /// build is still attached.
    fn bound_spec(
        &self,
        bound: &ComputerUseEngineBinding,
        tool: &str,
    ) -> Option<ComputerUseToolSpec> {
        self.sessions
            .tools()
            .iter()
            .find(|spec| spec.name == tool && spec.binding().as_ref() == Some(bound))
            .cloned()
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
        let scope = thread.map(thread_scope);
        let owner = scope.as_ref().and_then(ComputerUseSession::from_scope);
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
            (Some((bound, _, bound_scope)), _) => {
                if bound_scope.is_none() {
                    bound_scope.clone_from(&scope);
                }
                bound.is_some() && *bound == current
            }
            (None, Some(_)) => {
                listed.insert(
                    grant.clone(),
                    (current.clone(), Instant::now(), scope.clone()),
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
    /// besides the tool's name: a read-only tool runs without asking unless
    /// the thread owner's setting for it says otherwise (Disabled and
    /// unreadable settings refuse, Ask each time asks; [`Self::read_setting`]);
    /// an acting one the lane would refuse now (its owner set the thread to
    /// read-only) is refused with the lane's own answer; anything else asks.
    /// In a run nobody started by hand every call is refused at once but a
    /// reading tool its schedule declared, which then follows the same
    /// per-tool setting as any other read.
    async fn call_approval(&self, grant: &SessionGrant, name: &str) -> BridgeCallApproval {
        let Some(tool) = name.strip_prefix(COMPUTER_USE_TOOL_NAME_PREFIX) else {
            return BridgeCallApproval::Ask;
        };
        let declared = self.unattended(grant);
        let refuse = || BridgeCallApproval::Refuse(UNATTENDED_REFUSAL.to_string());
        let unbound = || match declared {
            Some(_) => refuse(),
            None => BridgeCallApproval::Ask,
        };
        let Some((Some(bound), _, scope)) = listed_engines().get(grant).cloned() else {
            return unbound();
        };
        let Some(spec) = self.bound_spec(&bound, tool) else {
            return unbound();
        };
        // A declared read is a reading tool: the settings below decide it.
        if declared
            .as_ref()
            .is_some_and(|declared| !declared_read(declared, &spec))
        {
            return refuse();
        }
        if spec.reads_only() {
            // A thread whose record could not be read has no owner to read
            // settings for: its owner is asked (an unattended run's refused).
            let Some(scope) = scope else {
                return unbound();
            };
            return match self.read_setting(&scope, &spec).await {
                ReadSetting::Run => BridgeCallApproval::Allow,
                ReadSetting::Ask => BridgeCallApproval::Ask,
                ReadSetting::Refuse(refusal) => BridgeCallApproval::Refuse(refusal),
            };
        }
        // An acting tool on a thread set to read-only is refused with the
        // lane's answer first (`read_only`, as in-app and whatever its
        // setting); one the owner disabled (or whose settings cannot be
        // read) is refused, as in-app, where Disabled wins over Full access;
        // anything else is the CLI gate's to ask.
        let owner = scope.as_ref().and_then(ComputerUseSession::from_scope);
        if let Some(refusal) =
            owner.and_then(|owner| self.sessions.refusal_before_approval(&owner, tool))
        {
            return BridgeCallApproval::Refuse(refusal.to_string());
        }
        match scope.as_ref() {
            Some(scope) => match self.read_setting(scope, &spec).await {
                ReadSetting::Refuse(refusal) => BridgeCallApproval::Refuse(refusal),
                ReadSetting::Run | ReadSetting::Ask => BridgeCallApproval::Ask,
            },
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
        let spec = self.bound_spec(&engine, &tool);
        if let Some(declared) = declared {
            let allowed = spec
                .as_ref()
                .is_some_and(|spec| declared_read(&declared, spec));
            if !allowed {
                return text_result(UNATTENDED_REFUSAL.to_string(), true);
            }
        }
        if !arguments.is_object() {
            return text_result("computer-use arguments must be an object".into(), true);
        }
        let scope = thread_scope(thread);
        let session = ComputerUseSession::from_scope(&scope);
        // Checked again now, in the ask's order: an acting tool on a
        // read-only thread gets the lane's answer (`read_only`) before its
        // setting is read; a tool the person disabled (or whose settings
        // cannot be read) is refused, so a CLI whose gate this provider
        // cannot answer (Antigravity asks the owner) never reaches the
        // engine with it. Ask each time was the CLI gate's to ask. A refusal
        // Codex accepted at the ask never gets here: the route answered it.
        if let Some(spec) = spec {
            let read_only = session
                .as_ref()
                .filter(|_| !spec.reads_only())
                .and_then(|session| self.sessions.refusal_before_approval(session, &tool));
            if let Some(refusal) = read_only {
                return text_result(refusal.to_string(), true);
            }
            if let ReadSetting::Refuse(refusal) = self.read_setting(&scope, &spec).await {
                return text_result(refusal, true);
            }
        }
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
#[path = "cli_bridge_tests.rs"]
mod tests;
