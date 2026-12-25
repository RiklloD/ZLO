//! What a script reaches through ZLO itself (`ironclaw_host_api::script`):
//! the plugin tools its thread has, the person's inbox, and a note to them.
//!
//! The orchestrator has checked the script's declared uses before it asks
//! here, and the person approved the program with them; what stays out of
//! their reach is decided again behind each call: `PluginHost::call` applies
//! disabled tools and hard floors, the product surface the caller's own scope.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::Utc;
use ironclaw_host_api::capability::CapabilityDescriptor;
use ironclaw_host_api::ids::{ActivityId, CapabilityId, ProviderToolName, RunId};
use ironclaw_host_api::script::{
    MAX_SCRIPT_REPLY_BYTES, ScriptCallError, ScriptCaller, ScriptOps, ScriptTool,
};
use ironclaw_notifications::{
    NotificationAction, NotificationId, NotificationInboxError, NotificationInboxStorePort,
    NotificationInitialState, NotificationKind, NotificationNote, NotificationRecipient,
    NotificationSeverity, NotificationSource, PublishNotificationRequest,
};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::ThreadRecord;
use ironclaw_product_contracts::inbox::{
    INBOX_MUTATE_COMMAND_ID, INBOX_VIEW, InboxAction, InboxMutationRequest,
};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceQueryRequest,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::nova_tools::NovaSurfaceHandle;
use super::plugins::{
    PluginCall, PluginCallOutcome, PluginHost, ThreadPlugins, always_asks, cli_can_run,
};
use super::workspace::WorkspaceFolders;

const INBOX_LIST: &str = "inbox.list";
const INBOX_MARK: &str = "inbox.mark";
const NOTIFY: &str = "notify";

/// Notes one run may leave.
const MAX_NOTES_PER_RUN: u32 = 20;
/// How long a run's count is remembered. A turn's id covers every script it
/// runs, so this is longer than any turn.
const NOTE_COUNT_TTL: Duration = Duration::from_secs(24 * 60 * 60);

type Answer = Result<Value, ScriptCallError>;

struct NoteCount {
    last: Instant,
    notes: u32,
}

/// [`ScriptOps`] over the plugins, the product surface and the notification
/// inbox. The engine holds this, so the engine and the surface are held
/// weakly.
pub struct ProductScriptOps {
    engine: Weak<Engine>,
    plugins: Arc<dyn PluginHost>,
    surface: Arc<NovaSurfaceHandle>,
    notifications: Arc<dyn NotificationInboxStorePort>,
    folders: Arc<dyn WorkspaceFolders>,
    notes: Mutex<HashMap<RunId, NoteCount>>,
}

impl ProductScriptOps {
    /// `surface` is the runtime's handle on its finished product surface.
    pub fn new(
        engine: &Arc<Engine>,
        plugins: Arc<dyn PluginHost>,
        surface: Arc<NovaSurfaceHandle>,
        notifications: Arc<dyn NotificationInboxStorePort>,
        folders: Arc<dyn WorkspaceFolders>,
    ) -> Self {
        Self {
            engine: Arc::downgrade(engine),
            plugins,
            surface,
            notifications,
            folders,
            notes: Mutex::new(HashMap::new()),
        }
    }

    // ── plugin tools ───────────────────────────────────────────────────

    /// The caller's thread and its plugins.
    async fn thread_plugins(
        &self,
        caller: &ScriptCaller,
    ) -> Result<(ThreadRecord, ThreadPlugins), ScriptCallError> {
        let unreadable = |error: &dyn std::fmt::Display| {
            tracing::debug!(%error, "script: plugins unreadable");
            ScriptCallError::unavailable("plugins are temporarily unavailable")
        };
        let engine = self.engine.upgrade().ok_or_else(closing)?;
        let store = engine.store();
        let thread = store
            .thread(&caller.thread_id)
            .await
            .map_err(|e| unreadable(&e))?
            .filter(|t| t.scope.tenant_id == caller.tenant_id && t.scope.user_id == caller.user_id)
            .ok_or_else(|| ScriptCallError::unavailable("this script's thread is not there"))?;
        let settings = store
            .thread_profile(&thread.thread_id)
            .await
            .map_err(|e| unreadable(&e))?
            .map(|p| p.settings);
        let loaded = store
            .thread_plugins(&thread.thread_id)
            .await
            .map_err(|e| unreadable(&e))?;
        let plugins = self
            .plugins
            .plugins(&thread.scope)
            .await
            .map_err(|e| unreadable(&e))?;
        let plugins = ThreadPlugins::classify(settings.as_ref(), &loaded, plugins);
        Ok((thread, plugins))
    }

    async fn run_plugin_tool(
        &self,
        caller: &ScriptCaller,
        name: &str,
        input: Value,
    ) -> Option<Answer> {
        let (thread, plugins) = match self.thread_plugins(caller).await {
            Ok(found) => found,
            Err(error) => return Some(Err(error)),
        };
        // `None`: not a plugin's tool, another provider may have it.
        let (tool, _) = all_tools(&plugins).find(|(tool, _)| is_named(&tool.id, name))?;
        let id = tool.id.clone();
        // One plugin can be listed for its loaded and its unloaded tools.
        if !all_tools(&plugins).any(|(tool, has)| has && tool.id == id) {
            return Some(Err(ScriptCallError::unavailable(format!(
                "`{id}` belongs to a plugin this thread does not have: turn it on in the thread's \
                 profile, or load it with the `plugins` tool first"
            ))));
        }
        if always_asks(tool) {
            return Some(Err(asks_each_time(&id)));
        }
        let input = if input.is_null() { json!({}) } else { input };
        let call = PluginCall {
            scope: thread.scope,
            thread_id: thread.thread_id,
            run_id: caller.run_id,
            capability: id.clone(),
            input,
        };
        Some(match self.plugins.call(call).await {
            PluginCallOutcome::Completed(output) => bounded(output),
            PluginCallOutcome::NeedsAuth => Err(ScriptCallError::new(
                "needs_auth",
                format!(
                    "`{id}` needs the person to sign in or add its key first (Settings → Plugins)"
                ),
            )),
            PluginCallOutcome::NeedsApproval => Err(asks_each_time(&id)),
            PluginCallOutcome::Unavailable(text) => Err(ScriptCallError::unavailable(text)),
            PluginCallOutcome::Failed(text) => Err(ScriptCallError::new("tool_failed", text)),
        })
    }

    // ── the inbox ──────────────────────────────────────────────────────

    fn surface(&self) -> Result<Arc<dyn ProductSurface>, ScriptCallError> {
        self.surface.upgrade().ok_or_else(closing)
    }

    async fn inbox_list(&self, caller: &ScriptCaller) -> Answer {
        let page = self
            .surface()?
            // safety: ProductSurface::query is a read-only view fetch, not a DB transaction
            .query(
                product_caller(caller),
                ProductSurfaceQueryRequest {
                    view_id: INBOX_VIEW.id.to_string(),
                    input: json!({}),
                    cursor: None,
                    limit: None,
                },
            )
            .await
            .map_err(|error| refused(INBOX_LIST, error))?;
        let inbox =
            page.items.into_iter().next().ok_or_else(|| {
                ScriptCallError::unavailable("the inbox could not be read just now")
            })?;
        bounded(document(INBOX_LIST, inbox)?)
    }

    async fn inbox_mark(&self, caller: &ScriptCaller, args: Value) -> Answer {
        let mark: MarkArgs = parse(INBOX_MARK, args)?;
        let action = InboxAction::from(mark.action);
        match (action, mark.until) {
            (InboxAction::Snooze, None) => {
                return Err(ScriptCallError::invalid(
                    "`snooze` needs `until`, a time in the future (unix ms)",
                ));
            }
            (InboxAction::Snooze, Some(_)) | (_, None) => {}
            (_, Some(_)) => {
                return Err(ScriptCallError::invalid("only `snooze` takes `until`"));
            }
        }
        let request = InboxMutationRequest {
            thread_id: mark.thread,
            action,
            until: mark.until,
            side_chat_of: None,
        };
        let operation_id = CapabilityId::new(INBOX_MUTATE_COMMAND_ID).map_err(internal)?;
        let response = self
            .surface()?
            .invoke(
                product_caller(caller),
                ProductSurfaceInvokeRequest {
                    operation_id,
                    input: serde_json::to_value(request).map_err(internal)?,
                    activity_id: ActivityId::new(),
                },
            )
            .await
            .map_err(|error| refused(INBOX_MARK, error))?;
        document(INBOX_MARK, response.output)?;
        Ok(json!({"ok": true}))
    }

    // ── a note to the person ───────────────────────────────────────────

    /// The number of this run's next note.
    fn count_note(&self, run: RunId) -> Result<u32, ScriptCallError> {
        let now = Instant::now();
        let mut notes = self.notes.lock().unwrap_or_else(PoisonError::into_inner);
        notes.retain(|_, count| now.duration_since(count.last) < NOTE_COUNT_TTL);
        let count = notes.entry(run).or_insert(NoteCount {
            last: now,
            notes: 0,
        });
        if count.notes >= MAX_NOTES_PER_RUN {
            return Err(ScriptCallError::new(
                "too_many",
                format!("a run leaves at most {MAX_NOTES_PER_RUN} notes: put them in one"),
            ));
        }
        count.last = now;
        count.notes += 1;
        Ok(count.notes)
    }

    async fn notify(&self, caller: &ScriptCaller, args: Value) -> Answer {
        let words: NoteArgs = parse(NOTIFY, args)?;
        let body = words.body.unwrap_or_default();
        let note = NotificationNote::new(words.title, body).map_err(not_published)?;
        let number = self.count_note(caller.run_id)?;
        let kind = NotificationKind::AutomationNote;
        // The store tells a note by the last segment of its id.
        let id = format!("script:{}:{number}:{}", caller.run_id, kind.stable_key());
        let request = PublishNotificationRequest {
            id: NotificationId::new(id).map_err(not_published)?,
            recipient: NotificationRecipient {
                tenant_id: caller.tenant_id.clone(),
                user_id: caller.user_id.clone(),
            },
            kind,
            severity: NotificationSeverity::Info,
            source: NotificationSource {
                thread_id: Some(caller.thread_id.clone()),
                // An automation's run is no turn of the thread.
                turn_run_id: None,
                lifecycle_ref: None,
                credential_providers: Vec::new(),
            },
            action: NotificationAction::OpenThread {
                thread_id: caller.thread_id.clone(),
            },
            note: Some(note),
            initial_state: NotificationInitialState::Resolved,
            occurred_at: Utc::now(),
        };
        self.notifications
            .publish(request)
            .await
            .map_err(not_published)?;
        Ok(json!({}))
    }
}

#[async_trait]
impl ScriptOps for ProductScriptOps {
    fn id(&self) -> &'static str {
        "product"
    }

    fn handles(&self, op: &str) -> bool {
        matches!(op, INBOX_LIST | INBOX_MARK | NOTIFY)
    }

    async fn call(&self, caller: &ScriptCaller, op: &str, args: Value) -> Answer {
        match op {
            INBOX_LIST => self.inbox_list(caller).await,
            INBOX_MARK => self.inbox_mark(caller, args).await,
            NOTIFY => self.notify(caller, args).await,
            _ => Err(ScriptCallError::unavailable(format!(
                "`{op}` is not available here"
            ))),
        }
    }

    async fn tools(&self, caller: &ScriptCaller) -> Result<Vec<ScriptTool>, ScriptCallError> {
        let (_, plugins) = self.thread_plugins(caller).await?;
        Ok(all_tools(&plugins)
            .filter(|(tool, has)| *has && cli_can_run(tool))
            .map(|(tool, _)| ScriptTool {
                name: tool.id.to_string(),
                description: tool.description.clone(),
                input_schema: tool.parameters_schema.clone(),
            })
            .collect())
    }

    async fn shared_folder(&self, caller: &ScriptCaller) -> Option<PathBuf> {
        match self.folders.project_folder(&caller.thread_id).await {
            Some(folder) => Some(folder),
            None => self.folders.host_folder(&product_caller(caller)),
        }
    }

    async fn call_tool(&self, caller: &ScriptCaller, name: &str, input: Value) -> Option<Answer> {
        // Every plugin tool is named after its plugin.
        if !name.contains('.') && !name.contains("__") {
            return None;
        }
        self.run_plugin_tool(caller, name, input).await
    }
}

/// Every plugin tool the caller could reach, and whether its thread has it:
/// autoloaded by its profile, or of a plugin loaded into it.
fn all_tools(plugins: &ThreadPlugins) -> impl Iterator<Item = (&CapabilityDescriptor, bool)> {
    let loaded = plugins
        .loaded
        .iter()
        .flat_map(|plugin| &plugin.tools)
        .map(|tool| (tool, true));
    let others = plugins
        .autoloaded
        .iter()
        .chain(&plugins.on_demand)
        .flat_map(|plugin| &plugin.tools)
        .map(move |tool| (tool, plugins.picked.contains(&tool.id)));
    loaded.chain(others)
}

/// `name` is the tool's capability id, or that id as model providers see it.
fn is_named(id: &CapabilityId, name: &str) -> bool {
    id.as_str() == name || ProviderToolName::encode_capability_str(id.as_str()) == name
}

fn asks_each_time(id: &CapabilityId) -> ScriptCallError {
    ScriptCallError::new(
        "needs_approval",
        format!(
            "`{id}` asks the person every time, so a script cannot run it: call that tool directly"
        ),
    )
}

/// An answer the runner will hand on, or why it is too large.
fn bounded(output: Value) -> Answer {
    let bytes = output.to_string().len();
    if bytes > MAX_SCRIPT_REPLY_BYTES {
        return Err(ScriptCallError::new(
            "too_large",
            format!(
                "the answer is {bytes} bytes, more than {MAX_SCRIPT_REPLY_BYTES}: ask for less"
            ),
        ));
    }
    Ok(output)
}

fn product_caller(caller: &ScriptCaller) -> ProductSurfaceCaller {
    ProductSurfaceCaller::new(
        caller.tenant_id.clone(),
        caller.user_id.clone(),
        caller.agent_id.clone(),
        caller.project_id.clone(),
    )
}

/// The orchestrator's operations answer a refusal as a document.
fn document(op: &str, output: Value) -> Answer {
    if output.get("ok") != Some(&Value::Bool(false)) {
        return Ok(output);
    }
    let code = output["error"].as_str().unwrap_or("refused");
    let why = output["message"].as_str().unwrap_or("ZLO refused it");
    Err(ScriptCallError::new(code, format!("{op}: {why}")))
}

fn refused(op: &str, error: ProductSurfaceError) -> ScriptCallError {
    tracing::debug!(?error, op, "script: product operation refused");
    match error.status_code {
        404 => ScriptCallError::new("not_found", format!("{op}: it is not there")),
        400..=499 => ScriptCallError::invalid(format!("{op}: ZLO refused it")),
        _ => ScriptCallError::unavailable(format!("{op}: ZLO could not do it just now")),
    }
}

fn not_published(error: NotificationInboxError) -> ScriptCallError {
    match error {
        NotificationInboxError::InvalidRequest { reason } => {
            ScriptCallError::invalid(format!("notify: {reason}"))
        }
        error => {
            tracing::debug!(?error, "script: note not published");
            ScriptCallError::unavailable("notify: the note could not be saved just now")
        }
    }
}

fn internal(error: impl std::fmt::Display) -> ScriptCallError {
    tracing::debug!(%error, "script: product operation could not be prepared");
    ScriptCallError::new("internal", "the call could not be prepared")
}

fn closing() -> ScriptCallError {
    ScriptCallError::unavailable("ZLO is starting or shutting down")
}

fn parse<T: DeserializeOwned>(op: &str, args: Value) -> Result<T, ScriptCallError> {
    serde_json::from_value(args).map_err(|error| ScriptCallError::invalid(format!("{op}: {error}")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MarkArgs {
    thread: String,
    action: MarkAction,
    #[serde(default)]
    until: Option<i64>,
}

/// What a script may do to a thread in the inbox. Opening one ("visit") says
/// that the person looked, which a script cannot say for them.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MarkAction {
    Pin,
    Unpin,
    Snooze,
    Wake,
    Settle,
    Unsettle,
}

impl From<MarkAction> for InboxAction {
    fn from(action: MarkAction) -> Self {
        match action {
            MarkAction::Pin => Self::Pin,
            MarkAction::Unpin => Self::Unpin,
            MarkAction::Snooze => Self::Snooze,
            MarkAction::Wake => Self::Wake,
            MarkAction::Settle => Self::Settle,
            MarkAction::Unsettle => Self::Unsettle,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoteArgs {
    title: String,
    #[serde(default)]
    body: Option<String>,
}
