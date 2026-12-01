//! On-demand plugins: what a profile leaves out stays findable.
//!
//! A profile's tool and MCP-server pickers decide which installed plugins
//! (extensions) a thread *autoloads*. Every other installed plugin is on
//! demand: off the tool surface, so it costs no context, until the agent
//! finds it with the `plugins` tool and loads it into the thread. A load is
//! durable for the thread (`orch_thread_plugins`), bounded by
//! [`MAX_THREAD_PLUGINS`].
//!
//! - **IronClaw's agent loop** ([`apply_to_grants`] + [`plugins_capability`]):
//!   each refresh of the run's capability surface drops the grants of
//!   on-demand plugins the thread has not loaded, and offers `plugins` while
//!   there is anything to load. A loaded plugin's grants stay, so its tools
//!   reach the model on the next step through the normal authorization and
//!   approval path.
//! - **CLI agents** ([`register_plugin_bridge_tools`]): their tool list is
//!   fixed per session, so the loopback MCP route offers `plugins` (search,
//!   load, schemas) and `plugin_call`, which runs a tool of an autoloaded or
//!   loaded plugin through the host runtime once the person approved the
//!   call at the CLI's own gate ([`PluginHost::call`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use ironclaw_host_api::{
    capability::CapabilityDescriptor,
    capability::CapabilityGrant,
    ids::{CapabilityId, ExtensionId, InvocationId, RunId, ThreadId},
    resolution::Resolution,
    result_meta::FailureKind,
    runtime::RuntimeKind,
};
use ironclaw_loop_contracts::{
    AgentLoopHostError, CapabilityFailureDetail, CapabilityProgress, LoopRunContext, resolution,
};
use ironclaw_loop_host::{
    CapabilityResultWrite, DurablePersistence, SyntheticCapability, SyntheticCapabilityDescriptor,
    SyntheticCapabilityEffect, SyntheticCapabilityHandler, SyntheticCapabilityInvocation,
};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::{ThreadRecord, ThreadScope};
use ironclaw_orchestrator::thread_plugins::{MAX_THREAD_PLUGINS, ThreadPluginLoad};
use ironclaw_product_contracts::profiles::ProfileSettings;
use serde::Deserialize;
use serde_json::{Value, json};

/// Capability id and tool name of the agent loop's `plugins` tool.
pub const PLUGINS_CAPABILITY_ID: &str = "ironclaw.plugins";
pub const PLUGINS_TOOL_NAME: &str = "plugins";
/// The CLI-only tool that runs a plugin tool.
pub const PLUGIN_CALL_TOOL_NAME: &str = "plugin_call";

const DESCRIPTION: &str = include_str!("../../prompts/plugins_tool.md");
const BRIDGE_DESCRIPTION: &str = include_str!("../../prompts/plugins_bridge_tool.md");
const PLUGIN_CALL_DESCRIPTION: &str = "Run a tool of a ZLO plugin: tool = a tool name from a `plugins` load result, arguments = its input. Works for plugins this thread loaded and plugins its profile autoloads.";

/// Plugin ids the `plugins` description names; the rest are counted.
const DESCRIPTION_MAX_PLUGINS: usize = 30;
const DEFAULT_RESULTS: usize = 5;
const MAX_RESULTS: usize = 10;
const LIST_MAX_PLUGINS: usize = 50;
const MATCHING_TOOLS: usize = 5;
const ABOUT_MAX_CHARS: usize = 200;
const SIGNATURE_MAX_PARAMS: usize = 12;
/// Bound on a plugin tool's output handed back to a CLI agent.
const CALL_OUTPUT_MAX_CHARS: usize = 64 * 1024;

/// One installed, active plugin the caller can reach, with its model-visible
/// tools.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginInfo {
    pub id: ExtensionId,
    pub name: String,
    pub description: String,
    pub tools: Vec<CapabilityDescriptor>,
}

#[derive(Debug, thiserror::Error)]
pub enum PluginHostError {
    #[error("plugins are unavailable: {reason}")]
    Unavailable { reason: String },
}

/// One plugin tool call a CLI agent made and the person approved.
#[derive(Clone)]
pub struct PluginCall {
    pub scope: ThreadScope,
    pub thread_id: ThreadId,
    pub run_id: RunId,
    pub capability: CapabilityId,
    pub input: Value,
    /// Whether the turn still acts (no Stop asked for). The host checks it
    /// last thing before dispatch, after its own lookups.
    pub still_live: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl std::fmt::Debug for PluginCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginCall")
            .field("thread_id", &self.thread_id)
            .field("run_id", &self.run_id)
            .field("capability", &self.capability)
            .finish_non_exhaustive()
    }
}

/// How a [`PluginCall`] ended, in words the agent can act on.
#[derive(Debug, Clone, PartialEq)]
pub enum PluginCallOutcome {
    Completed(Value),
    /// The plugin needs the person to sign in or add a key first.
    NeedsAuth,
    /// The tool always asks the person; it runs only in a ZLO agent thread.
    NeedsApproval,
    /// Not run: the tool is not installed, active or visible to this user.
    Unavailable(String),
    Failed(String),
}

/// Plugins as the host runs them. Implemented by composition over the
/// extension registry, the active-extension surface and the host runtime.
#[async_trait]
pub trait PluginHost: Send + Sync {
    /// Active plugins the thread's owner can reach, with the tools the host
    /// would show them: authorized (a tool disabled in Settings is gone) and
    /// with their input schemas resolved.
    async fn plugins(&self, scope: &ThreadScope) -> Result<Vec<PluginInfo>, PluginHostError>;
    /// Every active plugin capability (any owner): the ids a profile's tool
    /// list may leave on demand rather than off. Builtins are never in it.
    async fn plugin_capability_ids(&self) -> Result<Vec<CapabilityId>, PluginHostError>;
    /// Run one plugin tool for a CLI agent turn. The person has already
    /// approved this exact call at the CLI's gate (or the profile runs with
    /// full access); the host issues that consent as a one-shot grant, so
    /// per-tool `disabled` settings and hard floors still apply.
    async fn call(&self, call: PluginCall) -> PluginCallOutcome;
}

// ── which plugins a thread has ─────────────────────────────────────────

/// Whether `settings` autoloads one plugin tool: picked in the tool list
/// (or no list) and, for an MCP tool, its server is enabled (or no list).
pub fn profile_autoloads(settings: &ProfileSettings, tool: &CapabilityDescriptor) -> bool {
    let picked = settings
        .allowed_capabilities
        .as_ref()
        .is_none_or(|ids| ids.iter().any(|id| id == tool.id.as_str()));
    let server_on = tool.runtime != RuntimeKind::Mcp
        || settings
            .enabled_mcp_servers
            .as_ref()
            .is_none_or(|servers| servers.iter().any(|s| s == tool.provider.as_str()));
    picked && server_on
}

/// A thread's plugins, sorted by how they reach its tool surface.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadPlugins {
    /// Every tool autoloaded by the profile (or the thread has no profile
    /// lists).
    pub autoloaded: Vec<PluginInfo>,
    /// Some tools left out by the profile, not loaded: findable.
    pub on_demand: Vec<PluginInfo>,
    /// Loaded into this thread on demand: every tool available.
    pub loaded: Vec<PluginInfo>,
    /// Every tool the profile autoloads, in any of the lists above (a plugin
    /// the profile picks only some tools of is on demand for the rest).
    pub picked: BTreeSet<CapabilityId>,
}

impl ThreadPlugins {
    pub fn classify(
        settings: Option<&ProfileSettings>,
        loaded: &[String],
        plugins: Vec<PluginInfo>,
    ) -> Self {
        let mut out = Self::default();
        for plugin in plugins {
            out.picked.extend(
                plugin
                    .tools
                    .iter()
                    .filter(|t| settings.is_none_or(|s| profile_autoloads(s, t)))
                    .map(|t| t.id.clone()),
            );
            if loaded.iter().any(|id| id == plugin.id.as_str()) {
                out.loaded.push(plugin);
            } else if plugin.tools.iter().all(|t| out.picked.contains(&t.id)) {
                out.autoloaded.push(plugin);
            } else {
                out.on_demand.push(plugin);
            }
        }
        out
    }

    /// Plugins the agent can search and load (on demand and loaded).
    fn findable(&self) -> impl Iterator<Item = &PluginInfo> {
        self.on_demand.iter().chain(&self.loaded)
    }

    fn all(&self) -> impl Iterator<Item = &PluginInfo> {
        self.autoloaded.iter().chain(self.findable())
    }

    fn find(&self, id: &str) -> Option<&PluginInfo> {
        self.all().find(|p| p.id.as_str() == id)
    }

    fn is_loaded(&self, id: &str) -> bool {
        self.loaded.iter().any(|p| p.id.as_str() == id)
    }
}

/// What the agent loop's surface needs for one refresh.
#[derive(Debug, Clone)]
pub struct RunPlugins {
    thread: ThreadId,
    plugins: ThreadPlugins,
    /// False on a run nobody can approve for (scheduled, unattended): it may
    /// search, but a load would enable tools for later turns unasked.
    can_load: bool,
}

impl RunPlugins {
    /// `plugins` of `thread`, loadable. Built by [`apply_to_grants`] in
    /// production.
    pub fn new(thread: ThreadId, plugins: ThreadPlugins) -> Self {
        Self {
            thread,
            plugins,
            can_load: true,
        }
    }

    /// Search only, no load (see [`Self::can_load`](RunPlugins)).
    pub fn search_only(mut self) -> Self {
        self.can_load = false;
        self
    }

    /// Tools the agent could find or has loaded: what the host must vet
    /// before they are offered ([`Self::offer_only`]).
    pub fn candidate_tools(&self) -> BTreeSet<CapabilityId> {
        self.plugins
            .findable()
            .flat_map(|p| &p.tools)
            .map(|t| t.id.clone())
            .collect()
    }

    /// Offer only `visible`: the candidates the host shows this run (its
    /// policy, authorization, resolved schemas). A plugin with none left is
    /// not offered. Hidden grants stay hidden whatever this keeps.
    pub fn offer_only(mut self, visible: Vec<CapabilityDescriptor>) -> Self {
        let by_id: BTreeMap<CapabilityId, CapabilityDescriptor> =
            visible.into_iter().map(|d| (d.id.clone(), d)).collect();
        for list in [&mut self.plugins.on_demand, &mut self.plugins.loaded] {
            for plugin in list.iter_mut() {
                plugin.tools = plugin
                    .tools
                    .iter()
                    .filter_map(|t| by_id.get(&t.id).cloned())
                    .collect();
            }
            list.retain(|plugin| !plugin.tools.is_empty());
        }
        // An on-demand plugin whose only tools left are ones the profile
        // already picks has nothing to load: a load would spend a slot.
        let picked = &self.plugins.picked;
        self.plugins
            .on_demand
            .retain(|plugin| plugin.tools.iter().any(|t| !picked.contains(&t.id)));
        self
    }

    /// Whether anything is left to offer.
    pub fn is_empty(&self) -> bool {
        self.plugins.on_demand.is_empty() && self.plugins.loaded.is_empty()
    }
}

/// Drop the grants of on-demand plugins `run`'s thread has not loaded.
/// `plugins` builds the caller's plugin list from the same grants; it runs
/// only when the thread's profile narrows plugins. `None` (grants untouched)
/// for a thread whose profile autoloads everything and loaded nothing.
///
/// Fails closed: when the profile or the loaded set cannot be read, every
/// plugin grant the profile might hide is dropped.
pub async fn apply_to_grants(
    engine: &Engine,
    run: &LoopRunContext,
    grants: &mut Vec<CapabilityGrant>,
    plugins: impl FnOnce(&[CapabilityGrant]) -> Vec<PluginInfo>,
) -> Option<RunPlugins> {
    let thread = run.thread_id.clone();
    let settings = match engine.store().thread_profile(&thread).await {
        Ok(profile) => profile.map(|p| p.settings),
        Err(error) => {
            tracing::debug!(%error, "thread profile unreadable: plugins stay off");
            let ids: BTreeSet<CapabilityId> = plugins(grants)
                .into_iter()
                .flat_map(|p| p.tools.into_iter().map(|t| t.id))
                .collect();
            grants.retain(|grant| !ids.contains(&grant.capability));
            return None;
        }
    };
    let narrows = settings
        .as_ref()
        .is_some_and(|s| s.allowed_capabilities.is_some() || s.enabled_mcp_servers.is_some());
    let loaded = match engine.store().thread_plugins(&thread).await {
        Ok(loaded) => loaded,
        Err(error) => {
            tracing::debug!(%error, "loaded plugins unreadable: none count as loaded");
            Vec::new()
        }
    };
    if !narrows && loaded.is_empty() {
        return None;
    }
    let plugins = ThreadPlugins::classify(settings.as_ref(), &loaded, plugins(grants));
    let hidden: BTreeSet<&CapabilityId> = plugins
        .on_demand
        .iter()
        .flat_map(|p| &p.tools)
        .filter(|t| !plugins.picked.contains(&t.id))
        .map(|t| &t.id)
        .collect();
    grants.retain(|grant| !hidden.contains(&grant.capability));
    if plugins.on_demand.is_empty() && plugins.loaded.is_empty() {
        return None;
    }
    Some(RunPlugins {
        thread,
        plugins,
        can_load: true,
    })
}

// ── search and load, shared by both tools ──────────────────────────────

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginsRequest {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    load: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

fn plugins_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "query": {"type": "string", "description": "What you need, in a few words. Omit to list the plugins."},
            "load": {"type": "string", "description": "Plugin id to load into this thread."},
            "limit": {"type": "integer", "minimum": 1, "maximum": MAX_RESULTS, "description": "Search results (default 5)."}
        }
    })
}

fn plugin_call_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "tool": {"type": "string", "description": "Tool name from a plugins load result."},
            "arguments": {"type": "object", "description": "The tool's input."}
        },
        "required": ["tool"]
    })
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Score each term by the strongest field it appears in: the plugin's id or
/// name (3), a tool id (2), any description (1). Long queries must match at
/// least half their known terms, so one shared word is not a hit.
fn search<'a>(
    plugins: impl Iterator<Item = &'a PluginInfo>,
    query: &str,
    limit: usize,
) -> Vec<(&'a PluginInfo, Vec<&'a CapabilityId>)> {
    let terms: BTreeSet<String> = words(query).into_iter().take(32).collect();
    let plugins: Vec<&PluginInfo> = plugins.collect();
    let fields: Vec<[BTreeSet<String>; 3]> = plugins
        .iter()
        .map(|p| {
            let mut name: BTreeSet<String> = words(p.id.as_str()).into_iter().collect();
            name.extend(words(&p.name));
            let tools = p.tools.iter().flat_map(|t| words(t.id.as_str())).collect();
            let mut prose: BTreeSet<String> = words(&p.description).into_iter().collect();
            prose.extend(p.tools.iter().flat_map(|t| words(&t.description)));
            [name, tools, prose]
        })
        .collect();
    let known = terms
        .iter()
        .filter(|term| fields.iter().flatten().any(|f| f.contains(*term)))
        .count();
    let needed = if known >= 3 { known.div_ceil(2) } else { 1 };
    let mut hits: Vec<(usize, &PluginInfo, Vec<&CapabilityId>)> = plugins
        .iter()
        .zip(&fields)
        .filter_map(|(plugin, [name, tools, prose])| {
            let mut score = 0;
            let mut matched = 0;
            for term in &terms {
                let weight = if name.contains(term) {
                    3
                } else if tools.contains(term) {
                    2
                } else if prose.contains(term) {
                    1
                } else {
                    0
                };
                score += weight;
                matched += usize::from(weight > 0);
            }
            (matched >= needed && score > 0).then(|| {
                let matching = plugin
                    .tools
                    .iter()
                    .filter(|t| {
                        // The plugin's own name prefixes every tool id; a
                        // term that only names the plugin picks no tool.
                        let mut bag: BTreeSet<String> = words(t.id.as_str()).into_iter().collect();
                        bag.extend(words(&t.description));
                        terms
                            .iter()
                            .any(|term| !name.contains(term) && bag.contains(term))
                    })
                    .map(|t| &t.id)
                    .take(MATCHING_TOOLS)
                    .collect();
                (score, *plugin, matching)
            })
        })
        .collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
    hits.into_iter()
        .take(limit)
        .map(|(_, plugin, matching)| (plugin, matching))
        .collect()
}

fn about(text: &str) -> String {
    let first = text
        .trim()
        .split_inclusive(". ")
        .next()
        .unwrap_or("")
        .trim_end();
    if first.chars().count() <= ABOUT_MAX_CHARS {
        return first.to_string();
    }
    let mut cut: String = first.chars().take(ABOUT_MAX_CHARS).collect();
    cut.push('…');
    cut
}

/// `name: type, other?: type` from a JSON schema's properties.
fn signature(schema: &Value) -> String {
    let required: BTreeSet<&str> = schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let Some(props) = schema["properties"].as_object() else {
        return String::new();
    };
    let mut parts: Vec<String> = props
        .iter()
        .take(SIGNATURE_MAX_PARAMS)
        .map(|(name, prop)| {
            let kind = prop["type"].as_str().unwrap_or("any");
            let optional = if required.contains(name.as_str()) {
                ""
            } else {
                "?"
            };
            format!("{name}{optional}: {kind}")
        })
        .collect();
    if props.len() > SIGNATURE_MAX_PARAMS {
        parts.push("…".into());
    }
    parts.join(", ")
}

fn search_answer(plugins: &ThreadPlugins, set: Set, request: &PluginsRequest) -> Value {
    let pool = || -> Box<dyn Iterator<Item = &PluginInfo>> {
        match set {
            Set::Findable => Box::new(plugins.findable()),
            Set::All => Box::new(plugins.all()),
        }
    };
    let summary = |plugin: &PluginInfo, matching: Option<Vec<&CapabilityId>>| {
        let mut row = json!({
            "plugin": plugin.id.as_str(),
            "name": plugin.name,
            "about": about(&plugin.description),
            "tools": plugin.tools.len(),
            "loaded": plugins.is_loaded(plugin.id.as_str())
                || plugins.autoloaded.iter().any(|p| p.id == plugin.id),
        });
        if let Some(matching) = matching.filter(|m| !m.is_empty()) {
            row["matching_tools"] =
                json!(matching.iter().map(|id| id.as_str()).collect::<Vec<_>>());
        }
        row
    };
    match request
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
    {
        Some(query) => {
            let limit = request
                .limit
                .unwrap_or(DEFAULT_RESULTS)
                .clamp(1, MAX_RESULTS);
            let hits = search(pool(), query, limit);
            let rows: Vec<Value> = hits.into_iter().map(|(p, m)| summary(p, Some(m))).collect();
            let note = if rows.is_empty() {
                "No plugin matches. Try other words, or omit query to list them; plugins not installed in ZLO are found with extension_search."
            } else {
                "Load one with load=<plugin id>."
            };
            json!({"query": query, "plugins": rows, "note": note})
        }
        None => {
            let total = pool().count();
            let rows: Vec<Value> = pool()
                .take(LIST_MAX_PLUGINS)
                .map(|p| summary(p, None))
                .collect();
            json!({"plugins": rows, "total": total, "note": "Search with query, load with load=<plugin id>."})
        }
    }
}

#[derive(Clone, Copy)]
enum Set {
    /// The agent loop: plugins already on the surface are not listed.
    Findable,
    /// CLI agents: every plugin, since none is on their tool list.
    All,
}

/// How tools are described in a load result.
#[derive(Clone, Copy)]
enum Detail {
    /// The agent loop has `tool_describe`.
    Signature,
    /// CLI agents need the full input schema to call through `plugin_call`.
    Schema,
}

fn tool_rows(plugin: &PluginInfo, detail: Detail) -> Vec<Value> {
    plugin
        .tools
        .iter()
        .map(|t| {
            let mut row = json!({"name": t.id.as_str(), "about": about(&t.description)});
            match detail {
                Detail::Signature => row["parameters"] = json!(signature(&t.parameters_schema)),
                Detail::Schema => row["input_schema"] = t.parameters_schema.clone(),
            }
            row
        })
        .collect()
}

/// Load `id` into the thread. `Err` is a correctable failure for the agent.
async fn load(
    engine: &Engine,
    thread: &ThreadId,
    plugins: &ThreadPlugins,
    id: &str,
    detail: Detail,
    next: &str,
) -> Result<Value, String> {
    let mut output = describe(plugins, id, detail)?;
    let Some(plugin) = plugins.find(id) else {
        return Err(no_plugin(id));
    };
    let status = if plugins.autoloaded.iter().any(|p| p.id == plugin.id) {
        "already_available"
    } else {
        match engine
            .store()
            .load_thread_plugin(thread, plugin.id.as_str())
            .await
        {
            Ok(ThreadPluginLoad::Loaded) => "loaded",
            Ok(ThreadPluginLoad::AlreadyLoaded) => "already_loaded",
            Ok(ThreadPluginLoad::Full) => {
                return Err(format!(
                    "plugins: this thread already holds {MAX_THREAD_PLUGINS} loaded plugins; work with those or start a new thread"
                ));
            }
            Err(error) => {
                tracing::debug!(%error, "plugin load not recorded");
                return Err("plugins: the load could not be saved; try again".into());
            }
        }
    };
    output["status"] = json!(status);
    output["next"] = json!(next);
    Ok(output)
}

fn no_plugin(id: &str) -> String {
    format!(
        "plugins: no plugin '{id}' here; search first (plugins not installed in ZLO are found with extension_search)"
    )
}

/// A plugin and its tools, read-only.
fn describe(plugins: &ThreadPlugins, id: &str, detail: Detail) -> Result<Value, String> {
    let plugin = plugins.find(id).ok_or_else(|| no_plugin(id))?;
    Ok(json!({
        "plugin": plugin.id.as_str(),
        "name": plugin.name,
        "tools": tool_rows(plugin, detail),
    }))
}

// ── the agent loop's `plugins` tool ────────────────────────────────────

/// The `plugins` description: what it does, then the plugins it can load.
fn plugins_description(run: &RunPlugins) -> String {
    let names = |plugins: &[PluginInfo]| -> String {
        let mut ids: Vec<&str> = plugins.iter().map(|p| p.id.as_str()).collect();
        ids.sort_unstable();
        let more = ids.len().saturating_sub(DESCRIPTION_MAX_PLUGINS);
        let mut text = ids
            .into_iter()
            .take(DESCRIPTION_MAX_PLUGINS)
            .collect::<Vec<_>>()
            .join(", ");
        if more > 0 {
            text.push_str(&format!(" (+{more} more)"));
        }
        text
    };
    let mut description = DESCRIPTION.trim().to_string();
    if !run.plugins.on_demand.is_empty() {
        description.push_str(&format!(
            "\n\nOn demand: {}.",
            names(&run.plugins.on_demand)
        ));
    }
    if !run.plugins.loaded.is_empty() {
        description.push_str(&format!("\nLoaded: {}.", names(&run.plugins.loaded)));
    }
    description
}

/// The `plugins` tool for one refresh of a run's surface. Its description
/// names the plugins it can load, so the agent knows to reach for it.
///
/// Mediation exception (`.claude/rules/tools.md`, "Direct access
/// exceptions"): like the other synthetic loop tools it is not dispatched
/// through `CapabilityHost`. It reads the caller's own plugin list and
/// writes only the thread's loaded set; the loaded plugins' tools are then
/// granted and run through the normal authorization and approval path.
pub fn plugins_capability(
    engine: Arc<Engine>,
    run: RunPlugins,
) -> Result<SyntheticCapability, AgentLoopHostError> {
    let description = plugins_description(&run);
    Ok(SyntheticCapability::new(
        SyntheticCapabilityDescriptor::new(
            PLUGINS_CAPABILITY_ID,
            PLUGINS_TOOL_NAME,
            &description,
            plugins_schema(),
            // Reads the caller's own plugins and records a load on its own
            // thread; the loaded tools keep their own approvals.
            SyntheticCapabilityEffect::ReadOnly,
        )?,
        Arc::new(PluginsToolHandler { engine, run }),
    ))
}

struct PluginsToolHandler {
    engine: Arc<Engine>,
    run: RunPlugins,
}

fn model_failure(text: &str) -> Resolution {
    resolution::failed(
        FailureKind::OperationFailed,
        text.to_string(),
        CapabilityFailureDetail::Diagnostic {
            text: text.to_string(),
        },
    )
}

#[async_trait]
impl SyntheticCapabilityHandler for PluginsToolHandler {
    fn validate_provider_arguments(&self, _arguments: &Value) -> Result<(), AgentLoopHostError> {
        // Malformed arguments are answered by `invoke` as a correctable
        // failure, never a turn-ending registration error.
        Ok(())
    }

    async fn invoke(
        &self,
        invocation: SyntheticCapabilityInvocation,
    ) -> Result<Resolution, AgentLoopHostError> {
        let input = if invocation.input.is_null() {
            json!({})
        } else {
            invocation.input.clone()
        };
        let request: PluginsRequest = match serde_json::from_value(input) {
            Ok(request) => request,
            Err(error) => {
                tracing::debug!(%error, "plugins arguments rejected");
                return Ok(model_failure(
                    "plugins arguments are invalid: use query, load, limit",
                ));
            }
        };
        let (output, summary) = match request.load.as_deref().map(str::trim) {
            Some(_) if !self.run.can_load => {
                return Ok(model_failure(
                    "plugins: this run cannot load plugins (nobody can approve here); search only",
                ));
            }
            Some(id) if !id.is_empty() => {
                let next = "These tools are callable from your next step by these names; use tool_call(name=..., arguments={...}) for any that is not in your tool list, or tool_describe(name=...) for its full schema.";
                match load(
                    &self.engine,
                    &self.run.thread,
                    &self.run.plugins,
                    id,
                    Detail::Signature,
                    next,
                )
                .await
                {
                    Ok(output) => (output, format!("plugins loaded {id}")),
                    Err(text) => return Ok(model_failure(&text)),
                }
            }
            _ => (
                search_answer(&self.run.plugins, Set::Findable, &request),
                "plugins searched".to_string(),
            ),
        };
        let write = invocation
            .result_writer
            .write_capability_result(CapabilityResultWrite {
                run_context: &invocation.run_context,
                input_ref: &invocation.request.input_ref,
                invocation_id: InvocationId::new(),
                capability_id: &invocation.request.capability_id,
                output,
                display_preview: None,
                durable_persistence: DurablePersistence::Persist,
            })
            .await?;
        Ok(resolution::completed(
            write.result_ref,
            summary,
            CapabilityProgress::MadeProgress,
            false,
            write.byte_len,
            write.output_digest,
            write.model_observation,
        ))
    }
}

// ── CLI agents: `plugins` and `plugin_call` on the loopback MCP route ──

struct PluginBridgeTools {
    engine: Weak<Engine>,
    /// Asks the person about each `plugin_call` (the provider lives inside
    /// the bridge, hence weak).
    bridge: Weak<ironclaw_cli_providers::bridge::CliBridge>,
    host: Arc<dyn PluginHost>,
}

/// Effects the approval hard floor gates on every call: such a tool asks in
/// the agent loop's own approval flow, so CLI agents cannot run it.
const HARD_FLOOR_EFFECTS: [ironclaw_host_api::capability::EffectKind; 3] = [
    ironclaw_host_api::capability::EffectKind::Financial,
    ironclaw_host_api::capability::EffectKind::ModifyApproval,
    ironclaw_host_api::capability::EffectKind::ModifyBudget,
];

/// Whether a CLI agent's `plugin_call` (a loop-run origin) could run `tool`.
fn cli_can_run(tool: &CapabilityDescriptor) -> bool {
    !always_asks(tool)
        && tool.origin_gate_matrix.as_ref().is_some_and(|m| {
            m.loop_run != ironclaw_host_api::capability::OriginGatePolicy::Forbidden
        })
}

/// Whether `tool` always asks in the agent loop (hard-floor effect or an
/// `ask_always` loop-run gate).
pub fn always_asks(tool: &CapabilityDescriptor) -> bool {
    tool.effects.iter().any(|e| HARD_FLOOR_EFFECTS.contains(e))
        || tool.origin_gate_matrix.as_ref().is_some_and(|m| {
            m.loop_run == ironclaw_host_api::capability::OriginGatePolicy::AskAlways
        })
}

fn bridge_result(text: String, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

fn bridge_json(value: &Value) -> Value {
    match serde_json::to_string(value) {
        Ok(text) => bridge_result(text, false),
        Err(error) => {
            tracing::debug!(%error, "plugins bridge output did not encode");
            bridge_result("plugins: the answer could not be encoded".into(), true)
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginCallRequest {
    tool: String,
    #[serde(default)]
    arguments: Option<Value>,
}

impl PluginBridgeTools {
    async fn thread_plugins(
        &self,
        engine: &Engine,
        thread: &ThreadRecord,
    ) -> Result<ThreadPlugins, String> {
        let unavailable = |error: &dyn std::fmt::Display| {
            tracing::debug!(%error, "plugins bridge state unavailable");
            "plugins are temporarily unavailable".to_string()
        };
        let settings = engine
            .store()
            .thread_profile(&thread.thread_id)
            .await
            .map_err(|e| unavailable(&e))?
            .map(|p| p.settings);
        let loaded = engine
            .store()
            .thread_plugins(&thread.thread_id)
            .await
            .map_err(|e| unavailable(&e))?;
        let plugins = self
            .host
            .plugins(&thread.scope)
            .await
            .map_err(|e| unavailable(&e))?;
        // Tools a CLI agent could never run are not offered: ones that
        // always ask in the agent loop, and ones whose loop-run gate forbids
        // a model caller (or that declare no gate: denied fail-closed).
        let plugins = plugins
            .into_iter()
            .map(|mut plugin| {
                plugin.tools.retain(cli_can_run);
                plugin
            })
            .filter(|plugin| !plugin.tools.is_empty())
            .collect();
        Ok(ThreadPlugins::classify(settings.as_ref(), &loaded, plugins))
    }

    async fn search_or_load(
        &self,
        engine: &Engine,
        thread: &ThreadRecord,
        arguments: &Value,
    ) -> Value {
        let request: PluginsRequest = match serde_json::from_value(arguments.clone()) {
            Ok(request) => request,
            Err(error) => {
                tracing::debug!(%error, "plugins bridge arguments rejected");
                return bridge_result(
                    "plugins arguments are invalid: use query, load, limit".into(),
                    true,
                );
            }
        };
        let plugins = match self.thread_plugins(engine, thread).await {
            Ok(plugins) => plugins,
            Err(text) => return bridge_result(text, true),
        };
        match request.load.as_deref().map(str::trim) {
            // CLI agents never record a load: every plugin_call is gated
            // anyway, and a recorded load would carry into the agent loop if
            // the thread later moved there (where loaded tools may run under
            // auto-approve). Loading is describing here.
            Some(id) if !id.is_empty() => match describe(&plugins, id, Detail::Schema) {
                Ok(mut output) => {
                    output["status"] = json!("ready");
                    output["next"] = json!(
                        "Run a tool with plugin_call(tool=<name>, arguments={...}) matching its input_schema."
                    );
                    bridge_json(&output)
                }
                Err(text) => bridge_result(text, true),
            },
            _ => bridge_json(&search_answer(&plugins, Set::All, &request)),
        }
    }

    async fn run_tool(
        &self,
        engine: &Engine,
        thread: &ThreadRecord,
        run_id: &str,
        arguments: &Value,
    ) -> Value {
        let request: PluginCallRequest = match serde_json::from_value(arguments.clone()) {
            Ok(request) => request,
            Err(error) => {
                tracing::debug!(%error, "plugin_call arguments rejected");
                return bridge_result(
                    "plugin_call arguments are invalid: use tool, arguments".into(),
                    true,
                );
            }
        };
        let plugins = match self.thread_plugins(engine, thread).await {
            Ok(plugins) => plugins,
            Err(text) => return bridge_result(text, true),
        };
        // Any tool the thread can find: each call is asked about anyway.
        let Some(tool) = plugins
            .all()
            .flat_map(|p| &p.tools)
            .find(|t| t.id.as_str() == request.tool)
        else {
            return bridge_result(
                format!(
                    "plugin_call: no tool '{}' in this thread's plugins; find it with plugins(query=...)",
                    request.tool
                ),
                true,
            );
        };
        if always_asks(tool) {
            return call_result(PluginCallOutcome::NeedsApproval);
        }
        // The run the route's token was minted for, never the thread's
        // current one: a call from an ended turn must not act for the next.
        let Ok(typed_run) = RunId::parse(run_id) else {
            return bridge_result(
                "plugin_call: this turn cannot run plugin tools".into(),
                true,
            );
        };
        let input = match request.arguments {
            None | Some(Value::Null) => json!({}),
            Some(value) => value,
        };
        // The gate for this exact call: the plugin tool and its input, held
        // for the person (or allowed on a Full access profile), denied when
        // the turn is gone. The outer MCP call is not asked about (see
        // `ironclaw_cli_providers::bridge_tools::SELF_GATED_BRIDGE_TOOLS`), so
        // this is the one approval, and the one-shot grant the host issues
        // stands for it.
        let Some(bridge) = self.bridge.upgrade() else {
            return bridge_result("plugin_call: approvals are unavailable".into(), true);
        };
        let decision = bridge
            .request_approval(
                &thread.thread_id,
                run_id,
                tool.id.as_str(),
                &approval_view(&input),
            )
            .await;
        if let Some(denied) = decision.denial_message() {
            return bridge_result(format!("plugin_call: not run. {denied}"), true);
        }
        // Stop may have landed while the approval was answered: the turn's
        // end is watched from here on, and checked once more before the
        // effect starts. An end mid-call abandons the call.
        let mut events = bridge.subscribe();
        if !bridge.is_live(&thread.thread_id, run_id) {
            return bridge_result("plugin_call: not run. The turn ended.".into(), true);
        }
        // Its own task: once admitted, the call runs to its end so the host
        // settles it (reservations, invocation records) even when the turn
        // stops waiting for it.
        let host = Arc::clone(&self.host);
        let still_live = {
            let (bridge, thread, run) = (
                Arc::downgrade(&bridge),
                thread.thread_id.clone(),
                run_id.to_string(),
            );
            Arc::new(move || bridge.upgrade().is_some_and(|b| b.is_live(&thread, &run)))
        };
        let call = PluginCall {
            scope: thread.scope.clone(),
            thread_id: thread.thread_id.clone(),
            run_id: typed_run,
            capability: tool.id.clone(),
            input,
            still_live,
        };
        let call = tokio::spawn(async move { host.call(call).await });
        let ended = async {
            loop {
                match events.recv().await {
                    Ok(ironclaw_cli_providers::bridge::LiveEvent::Ended {
                        thread: ended,
                        run_id: ended_run,
                        ..
                    }) if ended == thread.thread_id && ended_run == run_id => return,
                    Ok(_) => {}
                    // Lagged: whether the turn ended is unknown; ask the bridge.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if !bridge.is_live(&thread.thread_id, run_id) {
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        std::future::pending::<()>().await
                    }
                }
            }
        };
        tokio::select! {
            // A turn already over wins a tie.
            biased;
            () = ended => bridge_result(
                "plugin_call: the turn ended while the tool ran; it may or may not have completed".into(),
                true,
            ),
            joined = call => match joined {
                Ok(outcome) => call_result(outcome),
                Err(error) => {
                    tracing::debug!(%error, "plugin_call task did not finish");
                    bridge_result("plugin_call: the tool could not finish".into(), true)
                }
            },
        }
    }
}

/// Field values longer than this are shortened on the approval card.
const APPROVAL_FIELD_MAX_CHARS: usize = 240;

/// What the person approves: one line per value of the input — nested
/// objects and arrays flattened to their path (`message.to[0]`) — newlines
/// shown as `\n`, long values shortened, shortest lines first. A long body
/// can then neither push a recipient past the gate's own length cap nor
/// pose as another field. The call carries the exact input.
fn approval_view(input: &Value) -> Value {
    fn one_line(text: &str) -> String {
        text.replace('\r', "\\r").replace('\n', "\\n")
    }
    fn leaves(path: String, value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(fields) if !fields.is_empty() => {
                for (key, value) in fields {
                    let key = one_line(key);
                    let path = if path.is_empty() {
                        key
                    } else {
                        format!("{path}.{key}")
                    };
                    leaves(path, value, out);
                }
            }
            Value::Array(items) if !items.is_empty() => {
                for (i, value) in items.iter().enumerate() {
                    leaves(format!("{path}[{i}]"), value, out);
                }
            }
            other => {
                let text = match other {
                    Value::String(text) => one_line(text),
                    other => other.to_string(),
                };
                let total = text.chars().count();
                let shown = if total <= APPROVAL_FIELD_MAX_CHARS {
                    text
                } else {
                    let head: String = text.chars().take(APPROVAL_FIELD_MAX_CHARS).collect();
                    format!("{head}… (+{} more chars)", total - APPROVAL_FIELD_MAX_CHARS)
                };
                let path = if path.is_empty() {
                    "input".to_string()
                } else {
                    path
                };
                out.push(format!("{path}: {shown}"));
            }
        }
    }
    let mut lines = Vec::new();
    leaves(String::new(), input, &mut lines);
    lines.sort_by_key(|line| line.chars().count());
    Value::String(lines.join("\n"))
}

fn call_result(outcome: PluginCallOutcome) -> Value {
    match outcome {
        PluginCallOutcome::Completed(output) => {
            let text = match output {
                Value::String(text) => text,
                other => serde_json::to_string(&other).unwrap_or_else(|_| other.to_string()),
            };
            if text.chars().count() <= CALL_OUTPUT_MAX_CHARS {
                bridge_result(text, false)
            } else {
                let mut cut: String = text.chars().take(CALL_OUTPUT_MAX_CHARS).collect();
                cut.push_str("\n… (output cut)");
                bridge_result(cut, false)
            }
        }
        PluginCallOutcome::NeedsAuth => bridge_result(
            "plugin_call: this plugin needs the person to sign in or add its key first (Settings → Plugins)".into(),
            true,
        ),
        PluginCallOutcome::NeedsApproval => bridge_result(
            "plugin_call: this tool always asks the person and runs only in a ZLO agent thread; ask the person to run it there".into(),
            true,
        ),
        PluginCallOutcome::Unavailable(text) | PluginCallOutcome::Failed(text) => {
            bridge_result(format!("plugin_call: {text}"), true)
        }
    }
}

#[async_trait]
impl ironclaw_cli_providers::bridge_tools::BridgeToolProvider for PluginBridgeTools {
    fn tools(&self) -> Vec<Value> {
        vec![
            json!({"name": PLUGINS_TOOL_NAME, "description": BRIDGE_DESCRIPTION.trim(), "inputSchema": plugins_schema()}),
            json!({"name": PLUGIN_CALL_TOOL_NAME, "description": PLUGIN_CALL_DESCRIPTION, "inputSchema": plugin_call_schema()}),
        ]
    }

    fn handles(&self, name: &str) -> bool {
        name == PLUGINS_TOOL_NAME || name == PLUGIN_CALL_TOOL_NAME
    }

    async fn call(&self, _thread: &ThreadRecord, _name: &str, _arguments: &Value) -> Value {
        bridge_result("plugins need a running turn".into(), true)
    }

    async fn call_in_run(
        &self,
        thread: &ThreadRecord,
        run_id: &str,
        name: &str,
        arguments: &Value,
    ) -> Value {
        let Some(engine) = self.engine.upgrade() else {
            return bridge_result("plugins are unavailable".into(), true);
        };
        if name == PLUGIN_CALL_TOOL_NAME {
            self.run_tool(&engine, thread, run_id, arguments).await
        } else {
            self.search_or_load(&engine, thread, arguments).await
        }
    }
}

/// Offer `plugins` and `plugin_call` to CLI runs through the bridge's MCP route.
pub fn register_plugin_bridge_tools(
    bridge: &Arc<ironclaw_cli_providers::bridge::CliBridge>,
    engine: &Arc<Engine>,
    host: Arc<dyn PluginHost>,
) {
    bridge.add_tool_provider(Arc::new(PluginBridgeTools {
        engine: Arc::downgrade(engine),
        bridge: Arc::downgrade(bridge),
        host,
    }));
}

/// Group plugin tools by their extension, with the package's name and
/// description, in id order. `describe` answers one capability's descriptor
/// and package (name, description); capabilities it does not know (builtins)
/// are skipped.
pub fn group_plugins<'a>(
    capabilities: impl IntoIterator<Item = &'a CapabilityId>,
    describe: impl Fn(&CapabilityId) -> Option<(CapabilityDescriptor, String, String)>,
) -> Vec<PluginInfo> {
    let mut by_plugin: BTreeMap<ExtensionId, PluginInfo> = BTreeMap::new();
    let mut seen: BTreeSet<&CapabilityId> = BTreeSet::new();
    for id in capabilities {
        if !seen.insert(id) {
            continue;
        }
        let Some((descriptor, name, description)) = describe(id) else {
            continue;
        };
        by_plugin
            .entry(descriptor.provider.clone())
            .or_insert_with(|| PluginInfo {
                id: descriptor.provider.clone(),
                name,
                description,
                tools: Vec::new(),
            })
            .tools
            .push(descriptor);
    }
    by_plugin.into_values().collect()
}

#[cfg(test)]
#[path = "plugins_tests.rs"]
mod tests;
