//! Delegation: `t3_delegate`, task status/list/cancel, and Stop propagation
//! through the whole task tree (grandchildren of finished children included).

use std::collections::HashSet;
use std::time::Duration;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::mission::MissionWork;
use ironclaw_product_contracts::profiles::NOVA_PROFILE_ID;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::engine::{CallContext, Engine, Result, clip_title, json_ok};
use crate::error::OrchestratorError;
use crate::model::*;
use crate::profiles::{ProfileOwner, ProfileRecord, parse_profile_slug};
use crate::runtime::*;
use crate::store::TaskPatch;

/// `t3_delegate` / route input.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct DelegateRequest {
    pub task: String,
    pub title: Option<String>,
    pub role: Option<String>,
    /// Safe to do from the pushed checkout, with the task alone.
    pub remote_checkout: bool,
    pub target: Option<Target>,
    pub mode: Option<String>,
    pub timeout_s: Option<f64>,
    pub client_request_id: Option<String>,
    /// `inherit` (a subagent: this conversation rides along, same profile)
    /// or `brief` (the default: the child sees only `task`).
    pub context: Option<String>,
    /// `shared` (the default: the parent's folder) or `worktree` (a git
    /// worktree and branch of its own, from the parent folder's HEAD).
    pub isolation: Option<String>,
    /// Another environment to run on (`crate::peer`); handled before here.
    pub environment: Option<String>,
    /// The caller's folder, from a linked computer (`crate::peer_arrive`):
    /// its pushed base and a patch of what is only there.
    pub workspace: Option<Value>,
    /// Files that travel with the task from a linked computer: `{name,
    /// data}` with base64 contents.
    pub attachments: Option<Value>,
    /// Set by the receiving side of a peer link: the child is that link's
    /// work, its result is read over the link (never delivered as a turn).
    #[serde(skip)]
    pub peer_origin: Option<crate::peer::LinkOrigin>,
}

/// Where a delegated child works.
enum ChildFolder {
    /// A new worktree of its own (`isolation='worktree'`).
    Own(crate::worktree::WorktreePlan),
    /// This worktree instance (a `shared` child of a worktree thread).
    Share(Box<crate::worktree::WorktreeBinding>),
    /// The parent's ordinary folder.
    Parent,
    /// A new worktree holding a folder that came from another computer.
    Arrived(Box<crate::peer_arrive::Arrival>),
}

/// What a child starts with besides its task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChildContext {
    /// Only the brief: a side task, possibly as another profile.
    Brief,
    /// The parent's conversation so far, then the brief. Same profile.
    Inherit,
}

impl ChildContext {
    fn parse(raw: Option<&str>) -> Result<Self> {
        match raw.map(str::trim) {
            None | Some("") | Some("brief") => Ok(Self::Brief),
            Some("inherit") => Ok(Self::Inherit),
            Some(_) => Err(OrchestratorError::invalid(
                "context must be inherit or brief",
            )),
        }
    }
}

/// Provider/model (and, from stage 3, profile) for a child or fork.
#[derive(Debug, Clone, Default, Deserialize, serde::Serialize, PartialEq)]
#[serde(default)]
pub struct Target {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub profile: Option<String>,
}

/// Where a target resolved to. `effort` is the reasoning level a
/// `<model>-<level>` id carried, split off at the routing boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Route {
    pub(crate) runtime: RuntimeId,
    pub(crate) provider: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
}

/// `model` as `p` advertises it: the id itself, or a `<model>-<level>` id
/// (some agents put the thinking level in the model name, t3code #39413)
/// split into an advertised model and one of that model's reasoning levels.
fn advertised(p: &CatalogProvider, model: &str) -> Option<(String, Option<String>)> {
    if p.models.iter().any(|m| m == model) {
        return Some((model.to_string(), None));
    }
    let (family, level) = model.rsplit_once('-')?;
    if !p.models.iter().any(|m| m == family) {
        return None;
    }
    let levels = p.model_efforts.get(family).unwrap_or(&p.efforts);
    levels
        .iter()
        .any(|l| l == level)
        .then(|| (family.to_string(), Some(level.to_string())))
}

/// How a delegated child starts: the parent's conversation it inherits, its
/// folder, and its reasoning level.
struct ChildSetup<'a> {
    context: Option<&'a str>,
    worktree: &'a ChildFolder,
    effort: Option<&'a str>,
    /// The delegating run was started with nobody present: so is the child.
    unattended: bool,
    /// Files that came with the task, staged here.
    attachments: &'a [std::path::PathBuf],
}

/// What a target says about the reasoning level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EffortPick {
    /// Nothing said: a `<model>-<level>` id's level applies.
    Unset,
    /// `default`: no level, not even the one a model id carries.
    Clear,
    Level(String),
}

impl EffortPick {
    pub(crate) fn of(target: &Target) -> Self {
        match trimmed(&target.reasoning_effort) {
            None => Self::Unset,
            Some(e) if e == "default" => Self::Clear,
            Some(e) => Self::Level(e),
        }
    }

    /// The level to use, given the one the route's model id carried.
    pub(crate) fn or_route(self, route: Option<String>) -> Option<String> {
        match self {
            Self::Unset => route,
            Self::Clear => None,
            Self::Level(level) => Some(level),
        }
    }
}

fn removed_provider(provider: &str) -> OrchestratorError {
    OrchestratorError::request(
        "provider_unavailable",
        format!(
            "Provider '{provider}' was removed by the user in Settings → Providers. \
             Do not use it; t3_capabilities lists the providers you can use."
        ),
    )
}

fn trimmed(v: &Option<String>) -> Option<String> {
    v.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

impl Engine {
    /// The live catalog for `scope`, merged across registered runtimes.
    pub(crate) async fn catalog(&self, scope: &ThreadScope) -> Vec<(RuntimeId, CatalogProvider)> {
        // Side by side: a cold list starts that agent's program, and one slow
        // CLI must not hold up the others.
        let read = self
            .all_runtimes()
            .into_iter()
            .filter(|runtime| runtime.garden_policy().is_none())
            .map(|runtime| async move {
                let list = runtime.catalog(scope).await;
                (runtime, list)
            });
        let mut out = Vec::new();
        for (runtime, list) in futures::future::join_all(read).await {
            match list {
                Ok(list) => out.extend(list.into_iter().map(|p| (runtime.id(), p))),
                Err(error) => tracing::debug!(%error, "orchestrator catalog read failed"),
            }
        }
        out
    }

    /// The catalog an agent may route to: the live catalog minus the
    /// providers the user removed in Settings → Providers. The Settings
    /// screen itself reads [`Self::catalog`], so a removed agent can be
    /// added back.
    pub(crate) async fn routable_catalog(
        &self,
        scope: &ThreadScope,
    ) -> Result<Vec<(RuntimeId, CatalogProvider)>> {
        let picker = self.store.settings().await?.model_picker;
        let mut catalog = self.catalog(scope).await;
        catalog.retain(|(_, p)| !picker.hides(&p.provider));
        Ok(catalog)
    }

    /// Refuse a provider the user removed in Settings → Providers.
    pub(crate) async fn refuse_removed(&self, provider: &str) -> Result<()> {
        let settings = self.store.settings().await?;
        if settings.model_picker.hides(provider) {
            return Err(removed_provider(provider));
        }
        Ok(())
    }

    /// An active profile of the caller's user, for `target.profile`.
    async fn delegation_profile(&self, raw: &str, scope: &ThreadScope) -> Result<ProfileRecord> {
        let id = parse_profile_slug(raw)?;
        match self
            .store
            .profile(&ProfileOwner::from(scope), &id, false)
            .await?
        {
            // Nova works for the person, never for another agent.
            Some(record) if record.profile_id.as_str() != NOVA_PROFILE_ID => Ok(record),
            _ => Err(OrchestratorError::request(
                "profile_unavailable",
                format!("Unknown profile '{raw}'. t3_capabilities lists the available profiles."),
            )),
        }
    }

    /// Resolve a target to a [`Route`]. An empty target inherits the
    /// caller's route on the default runtime.
    pub(crate) async fn resolve_target(
        &self,
        target: &Target,
        ctx: &CallContext,
        inherit_runtime: &RuntimeId,
    ) -> Result<Route> {
        let provider = trimmed(&target.provider);
        let model = trimmed(&target.model);
        if provider.is_none() && model.is_none() {
            if ctx.provider.is_none() && ctx.model.is_none() {
                // E.g. a peer-link or outside-agent call that omitted target:
                // if the inherited runtime's own provider is signed out here,
                // pick an authenticated provider instead of failing with
                // `model_not_configured`.
                let catalog = self.catalog(&ctx.scope).await;
                if crate::standin_route::signed_out(&catalog, inherit_runtime) {
                    let picker = self.store.settings().await?.model_picker;
                    if let Some((rt, p)) = catalog
                        .iter()
                        .find(|(_, p)| p.authenticated && !picker.hides(&p.provider))
                    {
                        return Ok(Route {
                            runtime: rt.clone(),
                            provider: Some(p.provider.clone()),
                            model: p.models.first().cloned(),
                            effort: None,
                        });
                    }
                }
            }
            return Ok(Route {
                runtime: inherit_runtime.clone(),
                provider: ctx.provider.clone(),
                model: ctx.model.clone(),
                effort: None,
            });
        }
        // A provider the user removed is refused, and never picked.
        let picker = self.store.settings().await?.model_picker;
        if let Some(provider) = provider.as_deref().filter(|p| picker.hides(p)) {
            return Err(removed_provider(provider));
        }
        let mut catalog = self.catalog(&ctx.scope).await;
        if catalog.is_empty() {
            // The runtime advertises no catalog: pass the hint through.
            return Ok(Route {
                runtime: inherit_runtime.clone(),
                provider,
                model,
                effort: None,
            });
        }
        catalog.retain(|(_, p)| !picker.hides(&p.provider));
        if let Some(provider) = provider {
            let Some((rt, p)) = catalog.iter().find(|(_, p)| p.provider == provider) else {
                let names: Vec<&str> = catalog.iter().map(|(_, p)| p.provider.as_str()).collect();
                return Err(OrchestratorError::request(
                    "provider_unavailable",
                    format!(
                        "Unknown provider '{provider}'. Available: {}",
                        names.join(", ")
                    ),
                ));
            };
            if !p.authenticated {
                return Err(OrchestratorError::request(
                    "provider_unavailable",
                    format!("Provider '{provider}' is not authenticated."),
                ));
            }
            let (model, effort) = match model {
                Some(m) if p.models.is_empty() => (m, None),
                Some(m) => advertised(p, &m).ok_or_else(|| {
                    let sample: Vec<&str> = p.models.iter().take(12).map(String::as_str).collect();
                    OrchestratorError::request(
                        "model_unavailable",
                        format!(
                            "Model '{m}' is not advertised by '{provider}'. Try: {}",
                            sample.join(", ")
                        ),
                    )
                })?,
                None => (
                    p.models.first().cloned().ok_or_else(|| {
                        OrchestratorError::request(
                            "model_unavailable",
                            format!("Provider '{provider}' advertises no models."),
                        )
                    })?,
                    None,
                ),
            };
            return Ok(Route {
                runtime: rt.clone(),
                provider: Some(provider),
                model: Some(model),
                effort,
            });
        }
        // Model only: prefer the caller's provider, then the current one.
        let model = model.unwrap_or_default();
        let mut ordered: Vec<&(RuntimeId, CatalogProvider)> = catalog.iter().collect();
        ordered.sort_by_key(|(_, p)| (Some(&p.provider) != ctx.provider.as_ref(), !p.current));
        ordered
            .into_iter()
            .filter(|(_, p)| p.authenticated)
            .find_map(|(rt, p)| {
                advertised(p, &model).map(|(model, effort)| Route {
                    runtime: rt.clone(),
                    provider: Some(p.provider.clone()),
                    model: Some(model),
                    effort,
                })
            })
            .ok_or_else(|| {
                OrchestratorError::request(
                    "model_unavailable",
                    format!("No authenticated provider advertises model '{model}'."),
                )
            })
    }

    pub async fn capabilities(&self, ctx: &CallContext) -> Result<Value> {
        let settings = self.store.settings().await?;
        let profiles: Vec<Value> = self
            .store
            .profiles(&ProfileOwner::from(&ctx.scope))
            .await?
            .into_iter()
            .map(|p| json!({"name": p.profile_id.as_str(), "displayName": p.settings.display_name}))
            .collect();
        let providers: Vec<Value> = self
            .routable_catalog(&ctx.scope)
            .await?
            .into_iter()
            .map(|(rt, p)| {
                json!({
                    "provider": p.provider, "name": p.name, "runtime": rt.as_str(),
                    "authenticated": p.authenticated, "current": p.current,
                    "canDelegate": p.authenticated && !p.models.is_empty(),
                    "models": p.models.iter().take(40).collect::<Vec<_>>(),
                    "modelCount": p.models.len(),
                })
            })
            .collect();
        let native_fork: Vec<String> = self
            .all_runtimes()
            .iter()
            .filter(|r| r.capabilities().native_fork)
            .map(|r| r.id().to_string())
            .collect();
        let environments = self.environments_view().await;
        let mut output = json!({
            "inherited": {"provider": ctx.provider, "model": ctx.model, "threadId": ctx.thread_id.as_str()},
            "profiles": profiles,
            "providers": providers,
            "environments": environments,
            "features": {
                "delegation": true, "asyncWait": true, "cancel": true, "fork": true,
                "nativeForkRuntimes": native_fork, "mergeBack": true, "durableQueue": true,
                "steer": true, "restart": true,
                "continueAfterRestart": settings.continue_after_restart,
                "resumeOnUsageLimit": settings.resume_on_usage_limit,
                "schedules": "ZLO automations (routines)",
                "linkedEnvironments": !environments.is_null(),
                "secretRequests": self.secret_vault.get().is_some(),
            },
            "limits": {"maxDepth": settings.max_depth, "maxRunningPerParent": settings.max_running_per_parent},
        });
        if let Some(route) = self.remote_checkout_for(ctx).await? {
            output["remoteCheckout"] = serde_json::to_value(route)?;
        }
        Ok(output)
    }

    fn brief(
        &self,
        task: &TaskRecord,
        parent_title: &str,
        max_depth: u32,
        context: Option<&str>,
    ) -> String {
        let knows = match context {
            Some(_) => {
                "The parent's conversation so far is below as context, then your task. Use it, but re-check \
                 files and state before relying on them."
            }
            None => {
                "You only know what is in this brief: the parent's conversation is not available to you."
            }
        };
        let context = context.map(|c| format!("{c}\n\n")).unwrap_or_default();
        let delegate_more = if task.depth < max_depth {
            "Do the work yourself. Start no subagents unless your task says to, and then only with t3_delegate.\n"
        } else {
            "Do the work yourself: you cannot start subagents.\n"
        };
        format!(
            "You are a delegated child agent (T3 orchestrator task {id}, role: {role}) working for a parent agent \
             in the thread \"{parent}\". {knows} Work autonomously. No one will answer questions during the task, so make reasonable \
             assumptions and state them.\n{hint}\nYour final message is returned to the parent verbatim, so end \
             with a self-contained report: what you did, the results or findings, files changed, commands/tests \
             run with outcomes, and open issues.\n{delegate_more}\n{context}Task:\n{prompt}",
            id = task.id,
            role = task.role,
            parent = if parent_title.is_empty() {
                "untitled"
            } else {
                parent_title
            },
            hint = task.role.hint(),
            prompt = task.prompt,
        )
    }

    pub async fn delegate(&self, ctx: &CallContext, req: DelegateRequest) -> Result<Value> {
        let text = req.task.trim().to_string();
        if text.is_empty() {
            return Err(OrchestratorError::invalid("task is required"));
        }
        let role = match req.role.as_deref() {
            None | Some("") => TaskRole::General,
            Some(raw) => TaskRole::parse(raw).map_err(|_| {
                OrchestratorError::invalid(
                    "role must be one of implementation, research, review, design, test, general",
                )
            })?,
        };
        let wait = match req.mode.as_deref() {
            None | Some("async") => false,
            Some("wait") => true,
            Some(_) => return Err(OrchestratorError::invalid("mode must be async or wait")),
        };
        let timeout = req.timeout_s.unwrap_or(600.0).clamp(1.0, 3600.0);
        let child_context = ChildContext::parse(req.context.as_deref())?;
        let isolation = crate::worktree::Isolation::parse(req.isolation.as_deref())?;
        let parent = self.ensure_thread(&ctx.thread_id, &ctx.scope, None).await?;
        let request_id = trimmed(&req.client_request_id);
        if let Some(rid) = &request_id
            && let Some(existing) = self.store.task_by_request(&parent.thread_id, rid).await?
        {
            return self.maybe_wait(existing, wait, timeout).await;
        }
        let settings = self.store.settings().await?;
        let parent_task = self.store.task_for_child(&parent.thread_id).await?;
        let depth = parent_task.as_ref().map_or(1, |t| t.depth + 1);
        if depth > settings.max_depth {
            return Err(OrchestratorError::request(
                "depth_exceeded",
                format!("Delegation depth limit ({}) reached.", settings.max_depth),
            ));
        }
        let active = self.store.tasks_for_parent(&parent.thread_id, true).await?;
        match &req.peer_origin {
            // A link's hidden parent carries many calling threads.
            Some(origin) => {
                self.link_task_room(&active, origin, settings.max_running_per_parent)
                    .await?
            }
            None if active.len() as u32 >= settings.max_running_per_parent => {
                return Err(OrchestratorError::request(
                    "too_many_tasks",
                    format!(
                        "{} delegated tasks are already active for this thread.",
                        active.len()
                    ),
                ));
            }
            None => {}
        }
        let target = req.target.clone().unwrap_or_default();
        let profile = match trimmed(&target.profile) {
            Some(raw) => Some(self.delegation_profile(&raw, &parent.scope).await?),
            None => None,
        };
        let parent_profile = parent.profile_id.as_ref().map_or(
            ironclaw_product_contracts::profiles::DEFAULT_PROFILE_ID,
            |p| p.as_str(),
        );
        if child_context == ChildContext::Inherit
            && profile
                .as_ref()
                .is_some_and(|p| p.profile_id.as_str() != parent_profile)
        {
            return Err(OrchestratorError::request(
                "profile_unavailable",
                "A subagent with context='inherit' keeps this thread's profile; use context='brief' to run as another profile.",
            ));
        }
        // Read before the task exists: a failed read starts nothing.
        let inherited = match child_context {
            ChildContext::Inherit => self.inherited_context(&parent, &settings).await?,
            ChildContext::Brief => None,
        };
        // A named profile without an engine override runs on its own engine.
        let profile_route = match &profile {
            Some(p) if trimmed(&target.provider).is_none() && trimmed(&target.model).is_none() => {
                if let Some(provider) = trimmed(&p.settings.default_provider) {
                    self.refuse_removed(&provider).await?;
                }
                self.profile_route(p, &parent.scope).await?
            }
            _ => None,
        };
        let (runtime_id, provider, model, route_effort) = match profile_route {
            Some((rt, provider, model)) => (rt, provider, model, None),
            None => {
                let route = self
                    .resolve_target(&target, ctx, &parent.runtime_id)
                    .await?;
                // On IronClaw's loop the profile's model is a per-turn hint,
                // unless it is a model of a provider not signed in here (the
                // child then runs on this computer's default).
                let hint = match profile.as_ref() {
                    Some(p)
                        if trimmed(&target.model).is_none()
                            && route.runtime == self.default_runtime
                            && self
                                .signed_out_provider(&p.settings, &parent.scope)
                                .await
                                .is_none() =>
                    {
                        p.settings.default_model.clone()
                    }
                    _ => None,
                };
                (
                    route.runtime,
                    route.provider,
                    hint.or(route.model),
                    route.effort,
                )
            }
        };
        let (runtime_id, provider, model) = if req.remote_checkout {
            let work = match role {
                TaskRole::Implementation | TaskRole::Test => MissionWork::Code,
                TaskRole::Review => MissionWork::Review,
                _ => {
                    return Err(OrchestratorError::invalid(
                        "remote_checkout requires implementation, test or review",
                    ));
                }
            };
            if child_context != ChildContext::Brief
                || isolation != crate::worktree::Isolation::Shared
                || req.target.is_some()
                || req.peer_origin.is_some()
                || req.environment.is_some()
                || req.workspace.is_some()
                || req.attachments.is_some()
                || self.caller_unattended(ctx)
                || self.store.link_origin(&parent.thread_id).await?.is_some()
                || parent.host_tools_only()
                || text.contains("[@")
                || !brief_paths(&text).is_empty()
                || self.thread_work_dir(&parent.thread_id).await?.is_some()
                || self
                    .store
                    .arrival_folder(&parent.thread_id)
                    .await?
                    .is_some()
                || crate::peer::is_outside_agent_thread_id(parent.thread_id.as_str())
            {
                return Err(OrchestratorError::invalid(
                    "remote_checkout needs a self-contained brief from the current profile without a target, worktree or files",
                ));
            }
            match self.choose_for_profile(&parent, work).await? {
                Some(choice) if choice.queued => {
                    return Err(OrchestratorError::request(
                        "cloud_busy",
                        "Cloud slots are in use. No child started.",
                    ));
                }
                Some(choice) => (
                    RuntimeId::new(&choice.runtime)?,
                    Some(choice.runtime),
                    choice.model,
                ),
                None => {
                    return Err(OrchestratorError::request(
                        "garden_placement",
                        "This profile has no approved subscription route for remote checkout. No task started.",
                    ));
                }
            }
        } else {
            (runtime_id, provider, model)
        };
        // Inherited from a parent on a removed provider, or reached by any
        // other way: a child never starts on one.
        if let Some(provider) = &provider {
            self.refuse_removed(provider).await?;
        }
        // The child's reasoning level: an explicit one, else the level its
        // model id carried.
        let child_effort = EffortPick::of(&target).or_route(route_effort);
        let profile_id = profile
            .map(|p| p.profile_id)
            .or_else(|| parent.profile_id.clone());
        let runtime = self.runtime(&runtime_id)?;
        // Checked before the task exists: a cwd outside git starts nothing.
        let worktree = match isolation {
            crate::worktree::Isolation::Worktree => {
                ChildFolder::Own(self.worktree_preflight(&parent, None, &runtime).await?)
            }
            // A shared child of a worktree thread works in that worktree.
            crate::worktree::Isolation::Shared
                if self.thread_work_dir(&parent.thread_id).await?.is_some() =>
            {
                if !runtime.supports_work_dir() {
                    return Err(crate::worktree::runtime_refused(runtime.as_ref()));
                }
                match self.worktree_of(&parent.thread_id).await? {
                    Some(binding) => ChildFolder::Share(Box::new(binding)),
                    None => ChildFolder::Parent,
                }
            }
            crate::worktree::Isolation::Shared => ChildFolder::Parent,
        };
        // A folder from another computer: its own worktree here, or a
        // refusal (`workspace_unsupported`) that starts nothing.
        let worktree = match (&req.peer_origin, &req.workspace) {
            (Some(origin), Some(workspace)) => match self
                .arriving_workspace(&parent, &runtime, workspace, origin)
                .await?
            {
                Some(arrival) => ChildFolder::Arrived(Box::new(arrival)),
                None => worktree,
            },
            _ => worktree,
        };
        let title = clip_title(
            req.title
                .as_deref()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or(&text),
        );
        let title = match &req.peer_origin {
            Some(origin) => clip_title(&format!("From {}: {title}", origin.label)),
            None => title,
        };
        let mut task = TaskRecord {
            id: TaskId::generate(),
            parent_thread: parent.thread_id.clone(),
            child_thread: None,
            root_thread: parent_task
                .as_ref()
                .map_or_else(|| parent.thread_id.clone(), |t| t.root_thread.clone()),
            depth,
            profile_id,
            parent_profile_id: parent.profile_id.clone(),
            title: title.clone(),
            role,
            runtime_id: runtime_id.clone(),
            provider: provider.clone(),
            model: model.clone(),
            prompt: text,
            status: TaskStatus::Starting,
            result: None,
            error: None,
            progress: None,
            usage: None,
            created_at: now_ms(),
            started_at: None,
            finished_at: None,
            client_request_id: request_id,
            delivery: Delivery::None,
            delivered_at: None,
            cancel_requested: false,
            limit_reset_at: None,
            // A caller that does not name its run: the parent's running turn.
            parent_run_id: ctx.run_id.clone().or_else(|| parent.active_run_id.clone()),
        };
        // Files from another computer: staged before the task exists, so a
        // refusal starts nothing.
        let attachments = match (&req.peer_origin, &req.attachments) {
            (Some(_), Some(raw)) => self.stage_attachments(&task.id, raw).await?,
            _ => Vec::new(),
        };
        self.store.insert_task(&task).await?;
        if let Err(error) = self.settle_earlier_attempts(&task).await {
            tracing::debug!(%error, "could not settle the earlier attempts of a retried task");
        }
        if req.peer_origin.is_some()
            || crate::peer::is_outside_agent_thread_id(parent.thread_id.as_str())
        {
            // The linking side or outside MCP agent reads results via `t3_task`;
            // neither parent thread takes turns of its own.
            self.store
                .set_delivery(&task.id, Delivery::None, Delivery::Skipped, now_ms())
                .await?;
            task.delivery = Delivery::Skipped;
        }
        self.store.set_hold(&parent.thread_id, None).await?;
        if let Err(error) = self
            .start_child(
                &mut task,
                &parent,
                &runtime,
                &settings,
                ChildSetup {
                    context: inherited.as_deref(),
                    worktree: &worktree,
                    effort: child_effort.as_deref(),
                    unattended: self.caller_unattended(ctx),
                    attachments: &attachments,
                },
            )
            .await
        {
            let message = error.to_string();
            if !attachments.is_empty() {
                self.cleanup_staged_attachments(&task.id).await;
            }
            // A worktree made before the failure holds no work yet.
            if let Some(child) = &task.child_thread
                && let Err(error) = self.settle_worktree(child).await
            {
                tracing::debug!(%error, "worktree of a child that never started not settled");
            }
            self.store
                .move_task(
                    &task.id,
                    &[],
                    false,
                    TaskStatus::Failed,
                    TaskPatch {
                        error: Some(Some(clip(
                            &format!("could not start child: {message}"),
                            2000,
                        ))),
                        finished_at: Some(now_ms()),
                        delivery: Some(Delivery::Skipped),
                        ..TaskPatch::default()
                    },
                )
                .await?;
            return Err(OrchestratorError::StartFailed {
                code: "orchestration_error",
                message: format!("Could not start the child agent: {message}"),
                task_id: task.id.clone(),
            });
        }
        if let (Some(origin), Some(child)) = (&req.peer_origin, &task.child_thread) {
            self.store.put_link_origin(child, origin).await?;
        }
        let current = self.require_task(&task.id).await?;
        self.maybe_wait(current, wait, timeout).await
    }

    /// The parent's conversation as a portable handoff, for a subagent that
    /// inherits it. `None` when the parent has no messages yet.
    pub(crate) async fn inherited_context(
        &self,
        parent: &ThreadRecord,
        settings: &Settings,
    ) -> Result<Option<String>> {
        let messages = self.history(parent).await?;
        if messages.is_empty() {
            return Ok(None);
        }
        let route = format!(
            "{} / {}",
            parent.provider.as_deref().unwrap_or("default provider"),
            parent.model.as_deref().unwrap_or("default model")
        );
        Ok(Some(crate::handoff::portable_context(
            &messages,
            parent.title.as_deref().unwrap_or("untitled"),
            parent.thread_id.as_str(),
            &route,
            "subagent",
            settings.handoff_bytes,
        )))
    }

    async fn start_child(
        &self,
        task: &mut TaskRecord,
        parent: &ThreadRecord,
        runtime: &std::sync::Arc<dyn TurnRuntime>,
        settings: &Settings,
        setup: ChildSetup<'_>,
    ) -> Result<()> {
        let ChildSetup {
            context,
            worktree,
            effort,
            unattended,
            attachments,
        } = setup;
        let created = runtime
            .create_thread(CreateThread {
                scope: parent.scope.clone(),
                title: Some(format!("↳ {}", task.title)),
                provider: task.provider.clone(),
                model: task.model.clone(),
                idempotency_key: format!("t3o:{}", task.id),
            })
            .await?;
        let mut child = ThreadRecord::new(
            created.thread_id.clone(),
            parent.scope.clone(),
            runtime.id(),
        );
        child.profile_id = task.profile_id.clone();
        child.provider = created.provider.clone().or_else(|| task.provider.clone());
        child.model = created.model.clone().or_else(|| task.model.clone());
        child.title = Some(format!("↳ {}", task.title));
        child.native_session_id = created.native_session_id.clone();
        self.store.ensure_thread(&child).await?;
        if effort.is_some() {
            // Read by the child's first turn.
            self.store
                .set_thread_effort(&child.thread_id, effort)
                .await?;
        }
        self.store
            .set_task_child(
                &task.id,
                &child.thread_id,
                child.provider.as_deref(),
                child.model.as_deref(),
            )
            .await?;
        task.child_thread = Some(child.thread_id.clone());
        self.store
            .insert_transfer(&TransferRecord {
                id: TransferId::generate(),
                kind: TransferKind::SubagentSpawn,
                source_thread: parent.thread_id.clone(),
                target_thread: Some(child.thread_id.clone()),
                source_point: None,
                base_point: None,
                strategy: TransferStrategy::PromptOnly,
                status: TransferStatus::Consumed,
                delivery: TransferDelivery::Now,
                handoff: None,
                created_by: Author::Agent,
                created_at: now_ms(),
                consumed_at: Some(now_ms()),
                unattended: false,
            })
            .await?;
        let brief = if runtime.garden_policy().is_some() {
            task.prompt.clone()
        } else {
            self.brief(
                task,
                parent.title.as_deref().unwrap_or(""),
                settings.max_depth,
                context,
            )
        };
        let brief = match worktree {
            ChildFolder::Own(plan) => {
                let binding = self
                    .create_worktree(
                        &child.thread_id,
                        plan,
                        &task.title,
                        Some(parent.thread_id.clone()),
                        Some(task.id.clone()),
                    )
                    .await?;
                format!("{}\n\n{brief}", Self::worktree_brief_note(&binding))
            }
            ChildFolder::Share(owner) => {
                // Recorded before its first turn; cleanup stays the owner's.
                self.store
                    .share_worktree(&child.thread_id, owner, now_ms())
                    .await?;
                brief
            }
            ChildFolder::Arrived(arrival) => {
                let binding = self
                    .create_worktree(
                        &child.thread_id,
                        &arrival.plan,
                        &task.title,
                        Some(parent.thread_id.clone()),
                        Some(task.id.clone()),
                    )
                    .await?;
                self.seed_arrival(&child.thread_id, &binding.path, arrival)
                    .await?;
                format!("{}\n\n{brief}", Self::worktree_brief_note(&binding))
            }
            ChildFolder::Parent => brief,
        };
        let arrived = match worktree {
            ChildFolder::Arrived(arrival) => Some(arrival.as_ref()),
            _ => None,
        };
        let brief = match crate::peer_arrive::arrival_note(arrived, attachments) {
            Some(note) => format!("{note}\n\n{brief}"),
            None => brief,
        };
        {
            // Stop / cancel may have landed while the child was being created.
            let current = self.require_task(&task.id).await?;
            if current.cancel_requested || current.status.is_terminal() {
                let reason = current
                    .error
                    .clone()
                    .unwrap_or_else(|| "cancelled before start".into());
                self.finalize(&current, TaskStatus::Cancelled, None, Some(reason))
                    .await?;
                return Ok(());
            }
        }
        // A parent that reads host files may pass the ones its brief names;
        // the child's runtime attaches them, since host paths reach a
        // sandboxed model redacted.
        let mut files = if self.runtime(&parent.runtime_id)?.capabilities().host_files {
            brief_paths(&brief)
        } else {
            Vec::new()
        };
        files.extend(attachments.iter().cloned());
        // A subagent of a turn nobody started by hand runs unattended too,
        // marked before its brief reaches the runtime.
        let unattended = unattended
            || self
                .unattended
                .run_unattended(&task.parent_thread, task.parent_run_id.as_deref());
        // The child is a fresh thread: no hold applies to it yet.
        if !self
            .deliver_with_files(
                &child.thread_id,
                brief,
                TurnOrigin::DelegatedBrief,
                false,
                files,
                unattended,
            )
            .await?
        {
            return Err(OrchestratorError::request(
                "runtime_rejected",
                "the child thread did not accept its brief",
            ));
        }
        // The child runs its brief: a failed write must not mark it as
        // never started. The task stays `starting` until its turn ends.
        if let Err(error) = self
            .store
            .move_task(
                &task.id,
                &[TaskStatus::Starting],
                false,
                TaskStatus::Running,
                TaskPatch {
                    started_at: Some(now_ms()),
                    ..TaskPatch::default()
                },
            )
            .await
        {
            tracing::warn!(%error, task = %task.id, "child started; running state not saved");
        }
        Ok(())
    }

    pub(crate) async fn require_task(&self, id: &TaskId) -> Result<TaskRecord> {
        self.store
            .task(id)
            .await?
            .ok_or_else(|| OrchestratorError::not_found("task_not_found", format!("No task {id}.")))
    }

    pub(crate) async fn maybe_wait(
        &self,
        task: TaskRecord,
        wait: bool,
        timeout_s: f64,
    ) -> Result<Value> {
        if !wait {
            return self.task_view(&task, None, Some(&task.parent_thread)).await;
        }
        if task.status.is_terminal() {
            let view = self
                .task_view(&task, Some(false), Some(&task.parent_thread))
                .await?;
            return self.answered(&task, view).await;
        }
        // Held to the end: the tick keeps the result card back while this
        // call can still answer inline (`deliver_results`).
        let (_registration, notify) = self.register_waiter(&task.id)?;
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        // Re-check after registering: the child may have finished in between.
        let done = if self.require_task(&task.id).await?.status.is_terminal() {
            true
        } else {
            tokio::time::timeout(Duration::from_secs_f64(timeout_s), notified.as_mut())
                .await
                .is_ok()
        };
        let current = self.require_task(&task.id).await?;
        let view = self
            .task_view(&current, Some(!done), Some(&current.parent_thread))
            .await?;
        self.answered(&current, view).await
    }

    /// The parent's answer `view` carries `task`'s finished result: only
    /// now, with the answer built, does it stand in for the result card
    /// (Pending → Read). Anything that fails first leaves the card due.
    async fn answered(&self, task: &TaskRecord, mut view: Value) -> Result<Value> {
        if task.status.is_terminal()
            && self
                .store
                .set_delivery(&task.id, Delivery::Pending, Delivery::Read, now_ms())
                .await?
        {
            view["delivery"] = json!(Delivery::Read.as_str());
        }
        Ok(view)
    }

    /// `viewer` is the thread reading the view: only the result's recipient
    /// gets `next` ([`Self::next_step`]).
    pub async fn task_view(
        &self,
        t: &TaskRecord,
        wait_timed_out: Option<bool>,
        viewer: Option<&ThreadId>,
    ) -> Result<Value> {
        let end = t.finished_at.unwrap_or_else(now_ms);
        let duration = t.started_at.map_or(0.0, |s| (end - s) as f64 / 1000.0);
        let pending_children = match &t.child_thread {
            Some(child) => self.store.tasks_for_parent(child, true).await?.len(),
            None => 0,
        };
        // The child waits on the person (an approval, a sign-in, a question).
        let awaiting = match &t.child_thread {
            Some(child) if !t.status.is_terminal() => self.store.awaiting_kind(child).await?,
            _ => None,
        };
        let work_state = if t.status.is_terminal() {
            "result_available"
        } else if t.status == TaskStatus::Waiting {
            "waiting_for_limit_reset"
        } else if awaiting.is_some() {
            "waiting_for_input"
        } else {
            "working"
        };
        let progress = match &t.child_thread {
            Some(child) if !t.status.is_terminal() => self
                .live_progress(&t.id, child)
                .await?
                .or_else(|| t.progress.clone()),
            _ => t.progress.clone(),
        };
        let mut view = json!({
            "taskId": t.id.as_str(), "title": t.title, "role": t.role.as_str(), "status": t.status.as_str(),
            "workState": work_state, "runtime": t.runtime_id.as_str(), "provider": t.provider, "model": t.model,
            "parentThreadId": t.parent_thread.as_str(),
            "childThreadId": t.child_thread.as_ref().map(|c| c.as_str()),
            "profile": t.profile_id.as_ref().map(|p| p.as_str()),
            "depth": t.depth, "createdAt": t.created_at, "startedAt": t.started_at, "finishedAt": t.finished_at,
            "durationSeconds": (duration * 10.0).round() / 10.0,
            "progress": progress, "usage": t.usage,
            "summary": if t.status.is_terminal() { t.result.clone() } else { None },
            "error": t.error, "delivery": t.delivery.as_str(), "limitResetAt": t.limit_reset_at,
            "cancelRequested": t.cancel_requested, "pendingChildren": pending_children,
            "parentRunId": t.parent_run_id,
            "awaiting": awaiting,
        });
        self.remote_task_fields(t, &mut view).await?;
        // Work done in a folder another computer sent: it reads it back.
        if let Some(work) = self.arrived_work(t).await {
            view["work"] = work;
        }
        if let Some(timed_out) = wait_timed_out {
            view["waitTimedOut"] = json!(timed_out);
        }
        if let Some(next) = self.next_step(t, viewer).await? {
            view["next"] = json!(next);
        }
        if let Some(child) = &t.child_thread
            && let Some(b) = self.store.worktree(child).await?
        {
            view["worktree"] = json!({
                "path": b.path, "branch": b.branch.as_str(), "baseCommit": b.base_commit.as_str(),
                "state": b.state.as_str(), "archiveRef": b.archive_ref,
            });
        }
        Ok(view)
    }

    /// What the reader of a task view should do now, said at the moment the
    /// model decides (t3code's `next`): the prompt alone is too far back.
    /// Only the thread the result is delivered to is told to end its turn;
    /// a finished task needs no step.
    async fn next_step(
        &self,
        t: &TaskRecord,
        viewer: Option<&ThreadId>,
    ) -> Result<Option<&'static str>> {
        let recipient = viewer == Some(&t.parent_thread) && t.delivery != Delivery::Skipped;
        if t.status.is_terminal() || !recipient {
            return Ok(None);
        }
        if t.cancel_requested {
            return Ok(Some(PENDING_CANCEL_NEXT));
        }
        if t.status == TaskStatus::Waiting {
            return Ok(Some(
                if self.store.settings().await?.resume_on_usage_limit {
                    PARKED_TASK_NEXT
                } else {
                    STUCK_TASK_NEXT
                },
            ));
        }
        Ok(Some(RUNNING_TASK_NEXT))
    }

    /// What a running child is doing right now, read from its transcript:
    /// tool calls in the current run, the last one, and how long the child
    /// has been silent (a hung provider call shows as a growing
    /// `silentSeconds` instead of nothing). Stored on the task as well.
    async fn live_progress(&self, id: &TaskId, child: &ThreadId) -> Result<Option<Value>> {
        let Some(thread) = self.store.thread(child).await? else {
            return Ok(None);
        };
        let messages = match self.history(&thread).await {
            Ok(messages) => messages,
            Err(error) => {
                tracing::debug!(%error, "task progress: child history unreadable");
                return Ok(None);
            }
        };
        let run = thread
            .active_run_id
            .clone()
            .or_else(|| messages.iter().rev().find_map(|m| m.run_id.clone()));
        let current: Vec<_> = messages
            .iter()
            .filter(|m| run.is_none() || m.run_id == run)
            .collect();
        let tools: Vec<&String> = current.iter().flat_map(|m| &m.tool_calls).collect();
        let last_at = current
            .iter()
            .filter_map(|m| m.at)
            .max()
            .or(thread.turn_started_at);
        // The child's newest words, whichever run said them, bounded: the
        // parent's subagent row flattens them to one line.
        let latest_output = messages
            .iter()
            .rev()
            .filter(|m| m.role == crate::runtime::HistoryRole::Assistant && !m.hidden)
            .map(|m| m.text.trim())
            .find(|text| !text.is_empty())
            .map(|text| clip(text, LATEST_OUTPUT_CHARS));
        let progress = json!({
            "running": thread.is_running(),
            "toolCount": tools.len(),
            "lastTool": tools.last(),
            "latestOutput": latest_output,
            "lastActivityAt": last_at,
            "silentSeconds": last_at.map(|at| (now_ms() - at).max(0) / 1000),
        });
        self.store.set_task_progress(id, &progress).await?;
        Ok(Some(progress))
    }

    /// What a stopped child had done, read from its transcript: how many
    /// tool calls its last run made and its newest words. `None` when it
    /// did nothing or its history cannot be read (another computer's).
    pub(crate) async fn work_so_far(&self, task: &TaskRecord) -> Option<String> {
        let child = task.child_thread.as_ref()?;
        let thread = match self.store.thread(child).await {
            Ok(thread) => thread?,
            Err(error) => {
                tracing::debug!(%error, task = %task.id, "work so far: child unreadable");
                return None;
            }
        };
        let messages = match self.history(&thread).await {
            Ok(messages) => messages,
            Err(error) => {
                tracing::debug!(%error, task = %task.id, "work so far: child history unreadable");
                return None;
            }
        };
        let run = messages.iter().rev().find_map(|m| m.run_id.as_deref());
        let tools = messages
            .iter()
            .filter(|m| run.is_none() || m.run_id.as_deref() == run)
            .map(|m| m.tool_calls.len())
            .sum::<usize>();
        let words = messages
            .iter()
            .rev()
            .filter(|m| m.role == crate::runtime::HistoryRole::Assistant && !m.hidden)
            .map(|m| m.text.trim())
            .find(|text| !text.is_empty());
        let calls = match tools {
            1 => "1 tool call".to_string(),
            n => format!("{n} tool calls"),
        };
        match (tools, words) {
            (0, None) => None,
            (_, None) => Some(format!("Work so far: {calls}, nothing written yet.")),
            (_, Some(words)) => Some(format!(
                "Work so far ({calls}), its last words:\n\n{}",
                clip(words, WORK_SO_FAR_CHARS)
            )),
        }
    }

    /// Task visible from `thread`: its own child, or one in its subtree.
    pub(crate) async fn visible_task(&self, id: &TaskId, thread: &ThreadId) -> Result<TaskRecord> {
        match self.store.task(id).await? {
            Some(t) if &t.parent_thread == thread || &t.root_thread == thread => Ok(t),
            _ => Err(OrchestratorError::not_found(
                "task_not_found",
                format!("No task {id} for this thread."),
            )),
        }
    }

    pub async fn task_status(&self, ctx: &CallContext, id: &TaskId) -> Result<Value> {
        let task = self.visible_task(id, &ctx.thread_id).await?;
        let view = self.task_view(&task, None, Some(&ctx.thread_id)).await?;
        // Only the parent's read stands in for its result card: an ancestor
        // looking in must not take the result from the child it belongs to.
        if task.parent_thread == ctx.thread_id {
            return self.answered(&task, view).await;
        }
        Ok(view)
    }

    pub async fn task_list(&self, thread: &ThreadId) -> Result<Value> {
        let mut views = Vec::new();
        for t in self.store.tasks_for_parent(thread, false).await? {
            views.push(self.task_view(&t, None, Some(thread)).await?);
        }
        Ok(json!({"threadId": thread.as_str(), "tasks": views}))
    }

    pub async fn cancel_task(&self, ctx: &CallContext, id: &TaskId, reason: &str) -> Result<Value> {
        let task = self.visible_task(id, &ctx.thread_id).await?;
        let by_unattended = self.caller_unattended(ctx);
        {
            // Checked and marked under `dispatch`, which every start takes:
            // no turn starts in the subtree between the check and the mark.
            let _guard = self.dispatch.lock().await;
            if by_unattended && let Some(child) = &task.child_thread {
                self.refuse_unattended_cancel(child).await?;
            }
            self.mark_cancel(&task, reason, by_unattended).await?;
            if let Some(child) = &task.child_thread {
                self.mark_cancel_tree(child, reason, by_unattended).await?;
            }
        }
        self.enforce_cancel(&self.require_task(id).await?).await?;
        if let Some(child) = &task.child_thread {
            self.stop_descendants(child).await?;
        }
        let current = self.require_task(id).await?;
        self.task_view(&current, None, Some(&ctx.thread_id))
            .await
            .map(json_ok)
    }

    /// An unattended caller's `t3_task cancel` never cuts a person's turn
    /// nor overrides their hold anywhere it reaches: the child thread and
    /// every thread beneath it (the cancel marks and stops them all). A
    /// running turn there that is not surely unattended
    /// (`UnattendedRuns::run_surely_unattended`: it may be the person's),
    /// a hold the person put (a hold, a Stop), or a quit's hold
    /// (`Interrupted`) over a thread that is not surely an unattended run's
    /// (`Engine::thread_surely_unattended`: the quit may have cut the
    /// person's turn) refuses it. Called under `dispatch`.
    async fn refuse_unattended_cancel(&self, child: &ThreadId) -> Result<()> {
        let mut stack = vec![child.clone()];
        let mut seen = HashSet::new();
        while let Some(key) = stack.pop() {
            if !seen.insert(key.clone()) {
                continue;
            }
            let record = self.store.thread(&key).await?;
            if let Some(record) = &record
                && record.is_running()
                && !self
                    .unattended
                    .run_surely_unattended(&key, record.active_run_id.as_deref())
            {
                return Err(OrchestratorError::request(
                    "cancel_refused",
                    "A person may be running a turn in this task's thread or one beneath it; a \
                     run nobody started by hand can't cancel it. Wait for the task instead.",
                ));
            }
            let persons = match self.store.hold(&key).await? {
                Some(HoldReason::User | HoldReason::Stopped) => true,
                Some(HoldReason::Interrupted) => match &record {
                    Some(record) => !self.thread_surely_unattended(record).await?,
                    None => true,
                },
                _ => false,
            };
            if persons {
                return Err(OrchestratorError::request(
                    "cancel_refused",
                    "A person (or a quit) holds this task's thread or one beneath it; a run \
                     nobody started by hand can't cancel it. Wait for the task instead.",
                ));
            }
            for task in self.store.tasks_for_parent(&key, false).await? {
                if let Some(child) = task.child_thread {
                    stack.push(child);
                }
            }
        }
        Ok(())
    }

    /// Cancel intent on one task: its remote side is told who asked
    /// (`by_unattended`), and its child thread is held `Cancelled`, except
    /// over a hold the person put, which stays theirs.
    async fn mark_cancel(
        &self,
        task: &TaskRecord,
        reason: &str,
        by_unattended: bool,
    ) -> Result<()> {
        self.store.mark_task_cancel(&task.id, reason).await?;
        self.mark_remote_cancel(&task.id, reason, by_unattended)
            .await?;
        if let Some(child) = &task.child_thread {
            self.store.hold_cancelled(child).await?;
            self.store.cancel_armed_recoveries(child).await?;
        }
        Ok(())
    }

    /// Durable cancel intent across the whole tree under `thread`, asked by
    /// an unattended caller or not (`by_unattended`, carried to remote
    /// children).
    pub(crate) async fn mark_cancel_tree(
        &self,
        thread: &ThreadId,
        reason: &str,
        by_unattended: bool,
    ) -> Result<()> {
        let mut stack = vec![thread.clone()];
        let mut seen = HashSet::new();
        while let Some(key) = stack.pop() {
            if !seen.insert(key.clone()) {
                continue;
            }
            for task in self.store.tasks_for_parent(&key, false).await? {
                if !task.status.is_terminal() {
                    self.mark_cancel(&task, reason, by_unattended).await?;
                }
                if let Some(child) = task.child_thread {
                    stack.push(child);
                }
            }
        }
        Ok(())
    }

    /// Enforce cancel intent on every live task beneath `thread`.
    pub(crate) async fn stop_descendants(&self, thread: &ThreadId) -> Result<usize> {
        let mut stack = vec![thread.clone()];
        let mut seen = HashSet::new();
        let mut targets = Vec::new();
        while let Some(key) = stack.pop() {
            if !seen.insert(key.clone()) {
                continue;
            }
            for task in self.store.tasks_for_parent(&key, false).await? {
                if !task.status.is_terminal() && task.cancel_requested {
                    targets.push(task.clone());
                }
                if let Some(child) = task.child_thread {
                    stack.push(child);
                }
            }
        }
        for task in &targets {
            self.enforce_cancel(task).await?;
        }
        Ok(targets.len())
    }

    /// Interrupt a cancel-requested task's running child, or finalize it now
    /// when the child is idle. A running child finalizes on its terminal
    /// event; the tick finalizes it after a grace period otherwise.
    async fn enforce_cancel(&self, task: &TaskRecord) -> Result<()> {
        if task.status.is_terminal() || !task.cancel_requested {
            return Ok(());
        }
        let child = match &task.child_thread {
            Some(id) => self.store.thread(id).await?,
            None => None,
        };
        match child {
            Some(child) if child.is_running() => {
                let reason = task.error.clone().unwrap_or_else(|| "cancelled".into());
                if let Err(error) = self
                    .runtime(&child.runtime_id)?
                    .cancel(&child, &reason)
                    .await
                {
                    tracing::debug!(%error, task = %task.id, "orchestrator child cancel failed; tick will finalize");
                }
            }
            // A remote task whose cancel the other computer may refuse
            // ends when its follower hears it accepted.
            _ if self.awaits_remote_cancel(task).await? => {}
            _ => {
                let reason = task.error.clone().unwrap_or_else(|| "cancelled".into());
                self.finalize(task, TaskStatus::Cancelled, None, Some(reason))
                    .await?;
            }
        }
        Ok(())
    }
}

/// Paths a brief names: absolute or `~/`, whole inside quotes or backticks
/// (so spaces survive), else one whitespace-separated word without its
/// surrounding punctuation. Syntax only; the runtime vets each one.
pub(crate) fn brief_paths(text: &str) -> Vec<std::path::PathBuf> {
    const MAX: usize = 8;
    let quoted = ['`', '"', '\''].into_iter().flat_map(|q| {
        text.split(q)
            .enumerate()
            .filter(|(i, _)| i % 2 == 1)
            .map(|(_, part)| part.trim())
    });
    let wrap = |c: char| "()[]<>{},;:!?\"'`*".contains(c);
    let words = text
        .split_whitespace()
        .map(|w| w.trim_start_matches(wrap))
        .map(|w| w.trim_end_matches(|c: char| wrap(c) || c == '.'));
    let mut out: Vec<std::path::PathBuf> = Vec::new();
    for candidate in quoted.chain(words) {
        let is_path = (std::path::Path::new(candidate).has_root() || candidate.starts_with("~/"))
            && candidate.len() > 2
            && !candidate.contains('\n');
        // A word cut from a quoted path with spaces is not a path of its own.
        let inside_quoted = out
            .iter()
            .any(|p| p.to_string_lossy().starts_with(candidate));
        let path = std::path::PathBuf::from(candidate);
        if is_path && !inside_quoted {
            out.push(path);
        }
        if out.len() == MAX {
            break;
        }
    }
    out
}

/// How much of a stopped child's last words its parent is handed.
const WORK_SO_FAR_CHARS: usize = 4_000;

/// How much of a child's newest words its progress carries.
const LATEST_OUTPUT_CHARS: usize = 400;

/// `next` on a task that is still running.
const RUNNING_TASK_NEXT: &str = "Completion wakes this thread with the result. \
Do not wait on it or poll it (no t3_task status, sleep or watcher). Continue \
other work, and end your turn when none is left.";

/// `next` on a task asked to stop that has not stopped yet.
const PENDING_CANCEL_NEXT: &str = "Cancel requested, not confirmed: the child \
may still be working (another machine can refuse). Its end wakes this thread. \
Start nothing that edits the same files until then; end your turn when no \
other work is left.";

/// `next` on a task parked on a usage limit that resumes by itself.
const PARKED_TASK_NEXT: &str = "The child is parked on a usage limit and \
resumes by itself after limitResetAt; its result then wakes this thread. Do \
not poll. Tell the person about the delay if it matters, continue other \
work, and end your turn when none is left.";

/// `next` on a task parked on a usage limit with automatic resume off.
const STUCK_TASK_NEXT: &str = "The child is parked on a usage limit and will \
not resume by itself (automatic resume is off). Tell the person, or cancel \
it with t3_task and delegate to another provider.";

impl crate::store::Store {
    /// A task's launching run (`parent_run_id`), added to older databases.
    pub(crate) async fn upgrade_tasks_schema(&self) -> Result<()> {
        self.add_column_once("orch_tasks", "parent_run_id", "TEXT")
            .await
    }
}
