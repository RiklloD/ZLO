//! Stage 3 profiles on the product side: the `profiles.*` views and
//! commands answered by the orchestrating decorator, the one-time Hermes
//! importer, and the two turn decorators that make a profile matter at run
//! time: its SOUL.md joins the identity context, and its capability allowlist
//! and enabled MCP servers narrow the visible surface. Records live in `ironclaw_orchestrator`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_host_api::capability_surface::CapabilitySurfacePolicy;
use ironclaw_host_api::ids::{CapabilityId, ThreadId};
use ironclaw_loop_contracts::{LoopRunContext, PromptMode};
use ironclaw_loop_host::{
    CapabilityResolveError, CapabilitySurfaceProfileResolver, HostIdentityContextBuildError,
    HostIdentityContextCandidate, HostIdentityContextSource, HostIdentityMessageContent,
    IdentityApplicability, IdentityFileName, identity_message_ref,
};
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::ThreadScope;
use ironclaw_orchestrator::profiles::{
    ProfileOwner, ProfileRecord, parse_profile_slug, profile_not_found,
};
use ironclaw_product_contracts::inbox::GoalStatus;
use ironclaw_product_contracts::profiles::*;
use ironclaw_turns::LoopMessageRef;
use serde::Deserialize;

type Result<T> = std::result::Result<T, OrchestratorError>;

const SOUL_FILE: &str = "SOUL.md";
/// Hermes profiles that never come over.
const HERMES_EXCLUDED: &[&str] = &["hermes-builder"];

/// Where profile folders and the Hermes source live on this machine.
#[derive(Debug, Clone)]
pub struct ProfileHome {
    user_home: PathBuf,
}

impl ProfileHome {
    pub fn new(user_home: PathBuf) -> Self {
        Self { user_home }
    }

    /// `$HOME`, when set.
    pub fn from_env() -> Option<Self> {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|v| Self::new(PathBuf::from(v)))
    }

    fn expand(&self, folder: &str) -> PathBuf {
        match folder.strip_prefix("~/") {
            Some(rest) => self.user_home.join(rest),
            None => PathBuf::from(folder),
        }
    }

    /// The folder CLI agents run in: the configured one or
    /// `~/.ironclaw/profiles/<id>/`.
    pub fn folder(&self, record: &ProfileRecord) -> PathBuf {
        match record.settings.working_folder.as_deref() {
            Some(folder) => self.expand(folder),
            None => self
                .user_home
                .join(".ironclaw/profiles")
                .join(record.profile_id.as_str()),
        }
    }

    /// The folder the person chose for the profile, if they did.
    pub fn chosen_folder(&self, record: &ProfileRecord) -> Option<PathBuf> {
        let folder = record.settings.working_folder.as_deref()?;
        Some(self.expand(folder))
    }

    /// The user's home folder.
    pub(crate) fn user_home(&self) -> &Path {
        &self.user_home
    }

    /// Where files sent to CLI-engine threads land (see `cli_attachments`).
    pub(crate) fn attachments(&self) -> PathBuf {
        self.user_home.join(".ironclaw/attachments")
    }

    /// Where each profile's skills are mirrored for CLI agents.
    pub(crate) fn cli_skills(&self) -> PathBuf {
        self.user_home.join(".ironclaw/cli-skills")
    }

    fn hermes_profiles(&self) -> PathBuf {
        self.hermes_root().join("profiles")
    }

    pub(crate) fn hermes_root(&self) -> PathBuf {
        self.user_home.join(".hermes")
    }
}

/// Current branch of the git checkout `folder` is in (short sha when
/// detached): the nearest `.git` at or above it, either a directory or a
/// linked worktree's `gitdir:` file.
fn git_branch(folder: &Path) -> Option<String> {
    let dot_git = folder
        .ancestors()
        .map(|dir| dir.join(".git"))
        .find(|candidate| candidate.exists())?; // silent-ok: not a git repo is the common case
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let pointer = std::fs::read_to_string(&dot_git).ok()?; // silent-ok: an unreadable `.git` file reads as no branch
        let target = PathBuf::from(pointer.trim().strip_prefix("gitdir:")?.trim());
        match dot_git.parent() {
            Some(base) if target.is_relative() => base.join(target),
            _ => target,
        }
    };
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?; // silent-ok: not a git repo is the common case
    let head = head.trim();
    match head.strip_prefix("ref: refs/heads/") {
        Some(branch) => Some(branch.to_string()),
        None => head.get(..7).map(str::to_string),
    }
}

pub(crate) fn info(home: &ProfileHome, record: ProfileRecord) -> ProfileInfo {
    let folder = home.folder(&record);
    ProfileInfo {
        is_default: record.is_default(),
        git_branch: git_branch(&folder),
        effective_folder: folder.to_string_lossy().into_owned(),
        profile_id: record.profile_id.to_string(),
        settings: record.settings,
        thread_count: record.thread_count,
        last_used_at: record.last_used_at,
        created_at: record.created_at,
        updated_at: record.updated_at,
    }
}

pub(crate) async fn list(
    engine: &Engine,
    home: &ProfileHome,
    scope: &ThreadScope,
) -> Result<ProfileListResponse> {
    let records = engine.store().profiles(&ProfileOwner::from(scope)).await?;
    let last_used_profile_id = records
        .first()
        .filter(|r| r.last_used_at.is_some())
        .map(|r| r.profile_id.to_string());
    Ok(ProfileListResponse {
        profiles: records.into_iter().map(|r| info(home, r)).collect(),
        last_used_profile_id,
    })
}

pub(crate) async fn get(
    engine: &Engine,
    home: &ProfileHome,
    scope: &ThreadScope,
    raw: &str,
) -> Result<ProfileInfo> {
    let owner = ProfileOwner::from(scope);
    let id = parse_profile_slug(raw)?;
    engine.store().ensure_default_profile(&owner).await?;
    let record = engine
        .store()
        .profile(&owner, &id, false)
        .await?
        .ok_or_else(|| profile_not_found(&id))?;
    Ok(info(home, record))
}

/// `profiles.cloud`: how every active profile stands with its provider's
/// cloud, looked at side by side (each may ask a CLI who is signed in).
pub(crate) async fn clouds(
    engine: &Engine,
    scope: &ThreadScope,
) -> Result<ProfileCloudListResponse> {
    let records = engine.store().profiles(&ProfileOwner::from(scope)).await?;
    let looks = records
        .iter()
        .filter(|r| r.profile_id.as_str() != NOVA_PROFILE_ID)
        .map(|r| engine.profile_cloud(r, scope));
    Ok(ProfileCloudListResponse {
        profiles: futures::future::join_all(looks).await,
    })
}

/// `profiles.cloud_set`: the person's answer for one profile.
pub(crate) async fn set_cloud(
    engine: &Engine,
    scope: &ThreadScope,
    request: ProfileCloudSetRequest,
) -> Result<ProfileCloud> {
    let id = parse_profile_slug(&request.profile_id)?;
    let record = engine
        .store()
        .profile(&ProfileOwner::from(scope), &id, false)
        .await?
        .ok_or_else(|| profile_not_found(&id))?;
    engine.set_profile_cloud(&record, scope, &request).await
}

/// `profiles.icon`: the logo in the profile's folder (`profile_icon`), or
/// the correctable `no_profile_icon` when it has none.
pub(crate) async fn icon(
    engine: &Engine,
    home: &ProfileHome,
    scope: &ThreadScope,
    raw: &str,
) -> Result<ProfileIcon> {
    let folder = PathBuf::from(get(engine, home, scope, raw).await?.effective_folder);
    let icon = tokio::task::spawn_blocking(move || super::profile_icon::read(&folder))
        .await
        .map_err(|e| OrchestratorError::Store(format!("profile icon read failed: {e}")))?;
    icon.ok_or_else(|| {
        OrchestratorError::request("no_profile_icon", "This profile's folder has no logo.")
    })
}

pub(crate) async fn write(
    engine: &Engine,
    home: &ProfileHome,
    scope: &ThreadScope,
    request: ProfileWriteRequest,
    create: bool,
) -> Result<ProfileInfo> {
    let owner = ProfileOwner::from(scope);
    let id = parse_profile_slug(&request.profile_id)?;
    engine
        .check_profile_defaults(&id, &request.settings, scope)
        .await?;
    let record = if create && request.fresh {
        engine
            .store()
            .create_new_profile(&owner, &id, &request.settings)
            .await?
    } else if create {
        engine
            .store()
            .create_profile(&owner, &id, &request.settings)
            .await?
    } else {
        engine
            .store()
            .update_profile(&owner, &id, &request.settings)
            .await?
    };
    if record.settings.working_folder.is_none() {
        let folder = home.folder(&record);
        if let Err(error) = std::fs::create_dir_all(&folder) {
            tracing::debug!(%error, "profile folder could not be created");
        }
    }
    Ok(info(home, record))
}

pub(crate) async fn delete(engine: &Engine, scope: &ThreadScope, raw: &str) -> Result<()> {
    let id = parse_profile_slug(raw)?;
    engine
        .store()
        .archive_profile(&ProfileOwner::from(scope), &id)
        .await?;
    // A profile that comes back under this id is asked about again.
    if let Err(error) = engine.forbid_cloud(scope, &id).await {
        tracing::debug!(%error, "cloud permission of an archived profile not taken back");
    }
    Ok(())
}

/// The profile a new thread joins, validated before the thread exists.
pub(crate) async fn require_active(
    engine: &Engine,
    scope: &ThreadScope,
    raw: &str,
) -> Result<ironclaw_orchestrator::model::ProfileId> {
    let owner = ProfileOwner::from(scope);
    let id = parse_profile_slug(raw)?;
    engine.store().ensure_default_profile(&owner).await?;
    match engine.store().profile(&owner, &id, false).await? {
        Some(record) => Ok(record.profile_id),
        None => Err(profile_not_found(&id)),
    }
}

/// Default `(provider, model)` of the thread's profile, for submits that
/// pick none. The provider must travel with the model: a GLM default sent
/// alone runs on the active provider, which rejects it.
pub(crate) async fn default_model(
    engine: &Engine,
    thread: &ThreadId,
) -> Result<Option<(Option<String>, String)>> {
    Ok(engine.store().thread_profile(thread).await?.and_then(|p| {
        let s = p.settings;
        s.default_model.map(|m| (s.default_provider, m))
    }))
}

// ── Hermes import ───────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
struct HermesConfig {
    #[serde(default)]
    model: Option<HermesModel>,
}

#[derive(Debug, Default, Deserialize)]
struct HermesModel {
    #[serde(default)]
    default: Option<String>,
    #[serde(default)]
    provider: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct HermesSupermemory {
    #[serde(default)]
    container_tag: Option<String>,
    #[serde(default)]
    enable_custom_container_tags: bool,
    #[serde(default)]
    custom_containers: Vec<String>,
    #[serde(default)]
    custom_container_instructions: Option<String>,
}

/// Hermes name → (IronClaw id, display name, working folder).
fn hermes_identity(name: &str) -> (String, String, Option<String>) {
    if name == "ironclaw" {
        return (
            "ironclaw-builder".into(),
            "IronClaw Builder".into(),
            Some("~/ironclaw".into()),
        );
    }
    let display = name
        .split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        })
        .collect::<Vec<_>>()
        .join(" ");
    (name.to_string(), display, None)
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Hermes provider and model ids as IronClaw names them: `openai-codex` is
/// IronClaw's own loop on the ChatGPT plan, `zai` is `glm`, and the `-900k`
/// context variants run as their base model.
fn hermes_route(
    provider: Option<String>,
    model: Option<String>,
) -> (Option<String>, Option<String>) {
    let provider = provider.map(|p| match p.as_str() {
        "openai-codex" => "ironclaw".to_string(),
        "zai" => "glm".to_string(),
        _ => p,
    });
    let model = model.map(|m| match m.strip_suffix("-900k") {
        Some(base) => base.to_string(),
        None => m,
    });
    (provider, model)
}

/// Read one Hermes profile directory into settings. Never writes there.
fn read_hermes_profile(
    dir: &Path,
    display_name: String,
    folder: Option<String>,
) -> std::result::Result<ProfileSettings, String> {
    let soul = match std::fs::read_to_string(dir.join(SOUL_FILE)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("SOUL.md unreadable: {error}")),
    };
    let config: HermesConfig = match std::fs::read_to_string(dir.join("config.yaml")) {
        Ok(text) => serde_yaml::from_str(&text).map_err(|e| format!("config.yaml: {e}"))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => HermesConfig::default(),
        Err(error) => return Err(format!("config.yaml unreadable: {error}")),
    };
    let memory: Option<HermesSupermemory> =
        match std::fs::read_to_string(dir.join("supermemory.json")) {
            Ok(text) => {
                Some(serde_json::from_str(&text).map_err(|e| format!("supermemory.json: {e}"))?)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(format!("supermemory.json unreadable: {error}")),
        };
    let model = config.model.unwrap_or_default();
    let (default_provider, default_model) =
        hermes_route(non_empty(model.provider), non_empty(model.default));
    let supermemory = memory.and_then(|m| {
        let container = non_empty(m.container_tag)?;
        let custom = m.enable_custom_container_tags;
        Some(ProfileSupermemory {
            read_containers: if custom {
                m.custom_containers
                    .into_iter()
                    .filter(|c| !c.trim().is_empty() && *c != container)
                    .collect()
            } else {
                Vec::new()
            },
            instructions: if custom {
                non_empty(m.custom_container_instructions)
            } else {
                None
            },
            container,
        })
    });
    Ok(ProfileSettings {
        display_name,
        soul,
        default_provider,
        default_model,
        working_folder: folder,
        supermemory,
        ..ProfileSettings::default()
    })
}

/// Copy every Hermes profile (but `hermes-builder`) that is not already
/// here. Existing profiles, archived ones included, are left untouched, so a
/// second run imports nothing.
pub(crate) async fn import_hermes(
    engine: &Engine,
    home: &ProfileHome,
    scope: &ThreadScope,
) -> Result<HermesImportResponse> {
    let owner = ProfileOwner::from(scope);
    let root = home.hermes_profiles();
    let entries = std::fs::read_dir(&root).map_err(|error| {
        tracing::debug!(%error, "hermes profiles folder unreadable");
        OrchestratorError::request(
            "hermes_not_found",
            "No Hermes profiles found in ~/.hermes/profiles.",
        )
    })?;
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok()) // silent-ok: an unreadable entry is reported as absent
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    let mut out = HermesImportResponse::default();
    let mut skip = |source: &str, reason: String| {
        out.skipped.push(ProfileImportSkipped {
            source: source.to_string(),
            reason,
        })
    };
    let mut imported = Vec::new();
    for name in &names {
        if HERMES_EXCLUDED.contains(&name.as_str()) {
            skip(name, "excluded".into());
            continue;
        }
        let (raw_id, display, folder) = hermes_identity(name);
        let Ok(id) = parse_profile_slug(&raw_id) else {
            skip(name, "name is not a valid profile id".into());
            continue;
        };
        if engine.store().profile(&owner, &id, true).await?.is_some() {
            skip(name, format!("profile '{id}' already exists"));
            continue;
        }
        let settings = match read_hermes_profile(&root.join(name), display, folder) {
            Ok(settings) => settings,
            Err(reason) => {
                skip(name, reason);
                continue;
            }
        };
        match engine.store().create_profile(&owner, &id, &settings).await {
            Ok(_) => imported.push(id.to_string()),
            Err(error) if error.is_correctable() => skip(name, error.to_string()),
            Err(error) => return Err(error),
        }
    }
    out.imported = imported;
    Ok(out)
}

// ── turn decorators ─────────────────────────────────────────────────────

/// Adds the thread's profile SOUL.md after the inner identity files.
pub struct ProfileIdentityContextSource {
    inner: Arc<dyn HostIdentityContextSource>,
    engine: Arc<Engine>,
    /// The state of things a run of Nova's thread started with: read once,
    /// as a run's identity files are listed and then resolved by their text.
    briefings: std::sync::Mutex<std::collections::HashMap<ThreadId, (String, Option<String>)>>,
    /// The prompts listed last, newest at the end. Between listing and
    /// resolving one, a linked computer may come or go and the person may
    /// change the soul or the goal; the run still gets what it was listed.
    listed: std::sync::Mutex<std::collections::VecDeque<(LoopMessageRef, OwnPrompt)>>,
}

/// More than run at once; a prompt beyond it is written anew.
const LISTED_PROMPTS: usize = 128;

impl ProfileIdentityContextSource {
    pub fn new(inner: Arc<dyn HostIdentityContextSource>, engine: Arc<Engine>) -> Self {
        Self {
            inner,
            engine,
            briefings: Default::default(),
            listed: Default::default(),
        }
    }

    fn keep_listed(&self, own: &OwnPrompt) {
        let mut listed = self.listed.lock().unwrap_or_else(|e| e.into_inner());
        // The ref is made of the text, so the same one says the same.
        listed.retain(|(of, _)| *of != own.message_ref);
        if listed.len() >= LISTED_PROMPTS {
            listed.pop_front();
        }
        listed.push_back((own.message_ref.clone(), own.clone()));
    }

    fn listed(&self, message_ref: &LoopMessageRef) -> Option<OwnPrompt> {
        let listed = self.listed.lock().unwrap_or_else(|e| e.into_inner());
        let mut newest = listed.iter().rev();
        newest
            .find(|(of, _)| of == message_ref)
            .map(|(_, own)| own.clone())
    }

    /// The state of things for `run` of Nova's thread; `None` elsewhere.
    async fn briefing(&self, run: &LoopRunContext) -> Option<String> {
        let id = &run.thread_id;
        let run_id = run.run_id.to_string();
        let kept = |map: &std::collections::HashMap<ThreadId, (String, Option<String>)>| {
            map.get(id)
                .filter(|(of, _)| *of == run_id)
                .map(|(_, briefing)| briefing.clone())
        };
        if let Some(briefing) = kept(&self.briefings.lock().unwrap_or_else(|e| e.into_inner())) {
            return briefing;
        }
        let thread = match self.engine.store().thread(id).await {
            Ok(thread) => thread?,
            Err(error) => {
                tracing::debug!(%error, "thread unreadable; turn runs without a briefing");
                return None; // silent-ok: additive context, Nova can read it with her tool
            }
        };
        let unattended = self
            .engine
            .unattended_runs()
            .run_unattended(id, Some(&run_id));
        let briefing = self.engine.mission_briefing(&thread, unattended).await;
        self.briefings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), (run_id, briefing.clone()));
        briefing
    }

    /// The thread's SOUL.md and its message ref, when it has one. The
    /// thread's active goal rides in the same file, after the soul, so the
    /// model sees it on every turn without a second identity file name.
    async fn soul(
        &self,
        run: &LoopRunContext,
    ) -> std::result::Result<Option<OwnPrompt>, HostIdentityContextBuildError> {
        let thread = &run.thread_id;
        let store = self.engine.store();
        let profile = match store.thread_profile(thread).await {
            Ok(profile) => profile,
            Err(error) => {
                tracing::debug!(%error, "profile lookup failed; turn runs without SOUL.md");
                None // silent-ok: SYSTEM.md still applies; the soul is additive
            }
        };
        let goal = match store.goal(thread).await {
            Ok(goal) => goal.filter(|g| g.status == GoalStatus::Active),
            Err(error) => {
                tracing::debug!(%error, "goal lookup failed; turn runs without its goal");
                None // silent-ok: the goal is additive context, the turn still runs
            }
        };
        let nova = profile
            .as_ref()
            .is_some_and(|p| p.profile_id.as_str() == NOVA_PROFILE_ID);
        let soul = profile.map(|p| p.settings.soul);
        let content = if nova {
            // Who she is and how things stand: nothing about tools she does
            // not have (as on a CLI, `closed_note`).
            let briefing = self.briefing(run).await;
            let parts: Vec<String> = soul.into_iter().chain(briefing).collect();
            (!parts.is_empty()).then(|| parts.join("\n\n"))
        } else {
            // Read per turn: a computer linked or unlinked shows on the next one.
            let linked = self.engine.linked_machines_note().await;
            let holds = match store.thread(thread).await {
                Ok(Some(of)) => self.engine.holds_note(&of).await,
                Ok(None) => None,
                Err(error) => {
                    tracing::debug!(%error, "thread unreadable; turn runs without what holds");
                    None // silent-ok: additive context, the turn still runs
                }
            };
            profile_context(
                soul.as_deref(),
                goal.map(|g| g.objective).as_deref(),
                linked.as_deref(),
                holds.as_deref(),
            )
        };
        let Some(content) = content else {
            return Ok(None);
        };
        let name = IdentityFileName::new(SOUL_FILE)?;
        let message_ref = identity_message_ref(&name, &content)
            .map_err(|_error| HostIdentityContextBuildError::Internal)?;
        Ok(Some(OwnPrompt {
            name,
            message_ref,
            content,
            whole: nova,
        }))
    }
}

/// What a thread's profile adds to its turns' prompt.
#[derive(Clone)]
struct OwnPrompt {
    name: IdentityFileName,
    message_ref: LoopMessageRef,
    content: String,
    /// It stands alone: the runtime's shared prompt is left out.
    whole: bool,
}

/// SOUL.md as the turn sees it: the profile soul, the orchestrator's
/// subagent rules (the same ones the CLI runtimes get), the linked
/// computers when any is linked, what the person said holds there, then the
/// thread goal.
fn profile_context(
    soul: Option<&str>,
    goal: Option<&str>,
    linked: Option<&str>,
    holds: Option<&str>,
) -> Option<String> {
    let soul = soul.map(str::trim).filter(|s| !s.is_empty());
    let delegation = Some(ironclaw_orchestrator::tools::DELEGATION_PROMPT.trim());
    let goal = goal.map(str::trim).filter(|g| !g.is_empty()).map(|g| {
        format!(
            "## Thread goal\n\nThe user set this goal for the thread; keep working toward it:\n{g}"
        )
    });
    let linked = linked.map(str::trim).filter(|l| !l.is_empty());
    let parts: Vec<&str> = [soul, delegation, linked, holds, goal.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

#[async_trait]
impl HostIdentityContextSource for ProfileIdentityContextSource {
    async fn load_identity_candidates(
        &self,
        run_context: &LoopRunContext,
        mode: PromptMode,
    ) -> std::result::Result<Vec<HostIdentityContextCandidate>, HostIdentityContextBuildError> {
        let own = self.soul(run_context).await?;
        if let Some(own) = &own {
            self.keep_listed(own);
        }
        // Nova's prompt is whole. The shared one is for agents with tools: it
        // speaks of files, memories and progress notes, against hers.
        let mut candidates = if own.as_ref().is_some_and(|own| own.whole) {
            Vec::new()
        } else {
            self.inner
                .load_identity_candidates(run_context, mode)
                .await?
        };
        if let Some(OwnPrompt {
            name,
            message_ref,
            content: soul,
            ..
        }) = own
        {
            candidates.push(HostIdentityContextCandidate::new_trusted(
                name,
                message_ref,
                format!("profile identity file {SOUL_FILE} available"),
                IdentityApplicability::Always,
                soul.len(),
            ));
        }
        Ok(candidates)
    }

    async fn resolve_identity_message_content(
        &self,
        run_context: &LoopRunContext,
        message_ref: &LoopMessageRef,
    ) -> std::result::Result<Option<HostIdentityMessageContent>, HostIdentityContextBuildError>
    {
        if let Some(found) = self
            .inner
            .resolve_identity_message_content(run_context, message_ref)
            .await?
        {
            return Ok(Some(found));
        }
        let own = match self.listed(message_ref) {
            Some(own) => Some(own),
            // Listed before a restart: as it reads now, if that is the same.
            None => self
                .soul(run_context)
                .await?
                .filter(|own| own.message_ref == *message_ref),
        };
        Ok(own.map(|own| HostIdentityMessageContent {
            name: own.name,
            content: own.content,
        }))
    }
}

/// Narrows the inner surface to the thread profile's capability allowlist.
/// Plugin capabilities stay permitted here: a profile autoloads the plugins it
/// picks and keeps the rest on demand, and the run's capability port drops the
/// grants of on-demand plugins the thread has not loaded on every refresh
/// (`plugins::apply_to_grants`), so a load takes effect mid-run. The loop's
/// own `spawn_subagent` is always hidden: in an orchestrated thread every
/// subagent is an orchestrator thread (`t3_delegate`) the person can see and
/// steer. `builtin.plan_update` stays on every tool list: a list saved
/// before it existed must not hide the run's Tasks row.
pub struct ProfileCapabilitySurfaceResolver {
    inner: Arc<dyn CapabilitySurfaceProfileResolver>,
    engine: Arc<Engine>,
    plugins: Arc<dyn super::plugins::PluginHost>,
}

/// `ironclaw_host_runtime::PLAN_UPDATE_CAPABILITY_ID`, which this crate
/// only has as a dev-dependency.
const PLAN_UPDATE_CAPABILITY_ID: &str = "builtin.plan_update";

impl ProfileCapabilitySurfaceResolver {
    pub fn new(
        inner: Arc<dyn CapabilitySurfaceProfileResolver>,
        engine: Arc<Engine>,
        plugins: Arc<dyn super::plugins::PluginHost>,
    ) -> Self {
        Self {
            inner,
            engine,
            plugins,
        }
    }
}

#[async_trait]
impl CapabilitySurfaceProfileResolver for ProfileCapabilitySurfaceResolver {
    async fn resolve(
        &self,
        run_context: &LoopRunContext,
    ) -> std::result::Result<CapabilitySurfacePolicy, CapabilityResolveError> {
        let hidden_subagents =
            CapabilityId::new(ironclaw_loop_host::DEFAULT_SPAWN_SUBAGENT_CAPABILITY_ID)
                .map_err(|error| CapabilityResolveError::unavailable(error.to_string()))?;
        let mut policy = self
            .inner
            .resolve(run_context)
            .await?
            .deny_capability_ids([hidden_subagents]);
        // Fail closed: an unreadable profile must not widen the surface.
        let profile = self
            .engine
            .store()
            .thread_profile(&run_context.thread_id)
            .await
            .map_err(|error| CapabilityResolveError::unavailable(error.to_string()))?;
        let Some(settings) = profile.map(|p| p.settings) else {
            return Ok(policy);
        };
        if let Some(allowed) = &settings.allowed_capabilities {
            let mut ids = allowed
                .iter()
                .map(|raw| {
                    CapabilityId::new(raw.as_str())
                        .map_err(|error| CapabilityResolveError::unavailable(error.to_string()))
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            // The discovery tool and the run's own checklist (it only draws
            // the Tasks row), whatever the list holds.
            for always in [
                super::plugins::PLUGINS_CAPABILITY_ID,
                PLAN_UPDATE_CAPABILITY_ID,
            ] {
                ids.push(
                    CapabilityId::new(always)
                        .map_err(|error| CapabilityResolveError::unavailable(error.to_string()))?,
                );
            }
            // Active plugins stay permitted; on failure they stay off.
            match self.plugins.plugin_capability_ids().await {
                Ok(plugin_ids) => ids.extend(plugin_ids),
                Err(error) => tracing::debug!(%error, "plugin ids unreadable: plugins stay off"),
            }
            policy = policy.narrow_to_capability_ids(ids);
        }
        Ok(policy)
    }
}

/// Wrap the runtime's identity source with profile SOUL.md injection.
pub fn profile_identity_source(
    inner: Arc<dyn HostIdentityContextSource>,
    engine: &Arc<Engine>,
) -> Arc<dyn HostIdentityContextSource> {
    Arc::new(ProfileIdentityContextSource::new(inner, Arc::clone(engine)))
}

/// Wrap the runtime's capability surface with profile allowlists.
pub fn profile_surface_resolver(
    inner: Arc<dyn CapabilitySurfaceProfileResolver>,
    engine: &Arc<Engine>,
    plugins: Arc<dyn super::plugins::PluginHost>,
) -> Arc<dyn CapabilitySurfaceProfileResolver> {
    Arc::new(ProfileCapabilitySurfaceResolver::new(
        inner,
        Arc::clone(engine),
        plugins,
    ))
}

/// Supermemory containers per profile: the `supermemory` block of the
/// caller's thread profile, else the env binding.
pub struct ProfileSupermemoryBindings {
    engine: Arc<Engine>,
    fallback: Arc<dyn ironclaw_supermemory::SupermemoryBindingSource>,
}

impl ProfileSupermemoryBindings {
    pub fn new(
        engine: Arc<Engine>,
        fallback: Arc<dyn ironclaw_supermemory::SupermemoryBindingSource>,
    ) -> Self {
        Self { engine, fallback }
    }
}

#[async_trait]
impl ironclaw_supermemory::SupermemoryBindingSource for ProfileSupermemoryBindings {
    async fn binding_for(
        &self,
        caller: &ironclaw_supermemory::SupermemoryCaller,
    ) -> std::result::Result<
        Option<ironclaw_supermemory::SupermemoryBinding>,
        ironclaw_supermemory::SupermemoryError,
    > {
        if let Some(thread) = &caller.thread_id {
            let profile = self
                .engine
                .store()
                .thread_profile(thread)
                .await
                .map_err(
                    |error| ironclaw_supermemory::SupermemoryError::InvalidConfig {
                        reason: format!("thread profile unreadable: {error}"),
                    },
                )?;
            if let Some(sm) = profile.and_then(|p| p.settings.supermemory)
                && !sm.container.trim().is_empty()
            {
                return Ok(Some(ironclaw_supermemory::SupermemoryBinding {
                    primary_container: sm.container,
                    read_containers: sm.read_containers,
                    instructions: sm.instructions,
                }));
            }
        }
        self.fallback.binding_for(caller).await
    }
}

/// How long putting a thread on its profile's route may take: the bind can
/// open a session in a CLI runtime, and a slow one must not hold up thread
/// creation or a message.
const BIND_ROUTE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// [`Engine::bind_thread_profile_route`], bounded by [`BIND_ROUTE_TIMEOUT`].
pub(super) async fn bind_default_route(
    engine: &Engine,
    id: &ThreadId,
) -> std::result::Result<bool, OrchestratorError> {
    tokio::time::timeout(BIND_ROUTE_TIMEOUT, engine.bind_thread_profile_route(id))
        .await
        .unwrap_or_else(|_elapsed| {
            Err(OrchestratorError::request(
                "timeout",
                "putting the thread on its profile's route took too long",
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A profile folder inside a git checkout reports its branch whether it
    /// is the checkout's root, a subfolder of it, or a linked worktree
    /// (whose `.git` is a file naming its git dir).
    #[test]
    fn git_branch_reads_subfolders_and_linked_worktrees() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/feat/x\n").unwrap();
        assert_eq!(git_branch(&repo).as_deref(), Some("feat/x"));
        let sub = repo.join("app/src");
        std::fs::create_dir_all(&sub).unwrap();
        assert_eq!(git_branch(&sub).as_deref(), Some("feat/x"));
        let linked_git = repo.join(".git/worktrees/wt");
        std::fs::create_dir_all(&linked_git).unwrap();
        std::fs::write(linked_git.join("HEAD"), "ref: refs/heads/zlo/wt\n").unwrap();
        let wt = dir.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(
            wt.join(".git"),
            format!("gitdir: {}\n", linked_git.display()),
        )
        .unwrap();
        assert_eq!(git_branch(&wt).as_deref(), Some("zlo/wt"));
        let plain = dir.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        // `dir` itself is not a checkout, so a folder outside `repo` has none
        // (unless the temp dir sits inside one, which it does not).
        assert_eq!(git_branch(&plain), None);
    }

    struct NoIdentityFiles;

    #[async_trait]
    impl HostIdentityContextSource for NoIdentityFiles {
        async fn load_identity_candidates(
            &self,
            _run_context: &LoopRunContext,
            _mode: PromptMode,
        ) -> std::result::Result<Vec<HostIdentityContextCandidate>, HostIdentityContextBuildError>
        {
            Ok(Vec::new())
        }

        async fn resolve_identity_message_content(
            &self,
            _run_context: &LoopRunContext,
            _message_ref: &LoopMessageRef,
        ) -> std::result::Result<Option<HostIdentityMessageContent>, HostIdentityContextBuildError>
        {
            Ok(None)
        }
    }

    /// The runtime's `SYSTEM.md`: what every other agent starts from.
    struct SharedPrompt;

    #[async_trait]
    impl HostIdentityContextSource for SharedPrompt {
        async fn load_identity_candidates(
            &self,
            _run_context: &LoopRunContext,
            _mode: PromptMode,
        ) -> std::result::Result<Vec<HostIdentityContextCandidate>, HostIdentityContextBuildError>
        {
            let name = IdentityFileName::new("SYSTEM.md")?;
            let text = "Write one sentence before your first tool call.";
            let message_ref = identity_message_ref(&name, text)
                .map_err(|_error| HostIdentityContextBuildError::Internal)?;
            Ok(vec![HostIdentityContextCandidate::new_trusted(
                name,
                message_ref,
                "identity file SYSTEM.md available".into(),
                IdentityApplicability::Always,
                text.len(),
            )])
        }

        async fn resolve_identity_message_content(
            &self,
            _run_context: &LoopRunContext,
            _message_ref: &LoopMessageRef,
        ) -> std::result::Result<Option<HostIdentityMessageContent>, HostIdentityContextBuildError>
        {
            Ok(None)
        }
    }

    /// The turn's identity context always carries the orchestrator's
    /// subagent rules, carries the active goal, and drops the goal once done.
    #[tokio::test]
    async fn active_goal_and_subagent_rules_reach_the_native_loop_prompt() {
        use ironclaw_host_api::ids::TenantId;
        use ironclaw_loop_contracts::{
            InMemoryRunProfileResolver, RunProfileResolutionRequest, RunProfileResolver,
        };
        use ironclaw_turns::{TurnId, TurnRunId, TurnScope};

        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(
            libsql::Builder::new_local(dir.path().join("o.db"))
                .build()
                .await
                .unwrap(),
        );
        let runtime =
            Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(Arc::clone(&db)).unwrap());
        let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
        let thread = ThreadId::new("goal-thread").unwrap();
        let source = profile_identity_source(Arc::new(NoIdentityFiles), &engine);
        let profile = InMemoryRunProfileResolver::default()
            .resolve_run_profile(RunProfileResolutionRequest::interactive_default())
            .await
            .unwrap();
        let run = LoopRunContext::new(
            TurnScope::new(TenantId::new("t1").unwrap(), None, None, thread.clone()),
            TurnId::new(),
            TurnRunId::new(),
            profile,
        );
        let context = || async {
            let candidates = source
                .load_identity_candidates(&run, PromptMode::TextOnly)
                .await
                .unwrap();
            let candidate = candidates.first()?;
            let message_ref = candidate.message_ref.clone().unwrap();
            source
                .resolve_identity_message_content(&run, &message_ref)
                .await
                .unwrap()
                .map(|c| c.content)
        };
        let rules = "## Subagents (T3 orchestrator)";
        let bare = context().await.expect("the subagent rules ride every turn");
        assert!(bare.contains(rules), "{bare}");

        engine
            .store()
            .set_goal(&thread, Some("Ship stage 5"), None, 1)
            .await
            .unwrap();
        let content = context()
            .await
            .expect("the goal is in the identity context");
        assert!(
            content.contains("Ship stage 5") && content.contains(rules),
            "{content}"
        );

        engine
            .store()
            .set_goal(&thread, None, Some(GoalStatus::Done), 2)
            .await
            .unwrap();
        let done = context().await.unwrap_or_default();
        assert!(
            !done.contains("Ship stage 5"),
            "a done goal is not sent: {done}"
        );
        assert!(done.contains(rules), "{done}");

        // A lone computer's prompt has no linked-computers note; once one is
        // linked, the very next turn carries it with the live roster.
        let linked = "## Linked computers";
        assert!(!done.contains(linked), "{done}");
        engine.set_peer_links(Arc::new(OneLink));
        let with_link = context().await.unwrap();
        assert!(
            with_link.contains(linked)
                && with_link.contains("- fedora (linux, x86_64): read_only access"),
            "{with_link}"
        );

        // What changes once it is listed is for the next turn: this one gets
        // what it was listed, where it used to fail whole.
        let candidates = source.load_identity_candidates(&run, PromptMode::TextOnly);
        let candidates = candidates.await.unwrap();
        let listed = candidates[0].message_ref.clone().unwrap();
        engine
            .store()
            .set_goal(&thread, Some("Ship stage 6"), None, 3)
            .await
            .unwrap();
        let given = source
            .resolve_identity_message_content(&run, &listed)
            .await
            .unwrap()
            .expect("what was listed");
        assert_eq!(given.content, with_link);
        assert!(context().await.unwrap().contains("Ship stage 6"));
    }

    /// Nova's prompt on IronClaw's loop is who she is and the state of
    /// things: the same words for the whole run (an identity file is listed,
    /// then found again by its text), new ones for the next, and none of the
    /// rules for tools she does not have. On an API or local model she used to
    /// get every other agent's prompt first, which told her the opposite.
    #[tokio::test]
    async fn novas_loop_prompt_is_her_soul_and_the_state_of_this_run() {
        use ironclaw_host_api::ids::{TenantId, UserId};
        use ironclaw_loop_contracts::{
            InMemoryRunProfileResolver, RunProfileResolutionRequest, RunProfileResolver,
        };
        use ironclaw_orchestrator::mission_desk::MissionDesk;
        use ironclaw_orchestrator::model::ThreadRecord;
        use ironclaw_turns::{TurnId, TurnRunId, TurnScope};

        /// A state that differs at every reading.
        #[derive(Default)]
        struct Counting(std::sync::atomic::AtomicU64);

        #[async_trait]
        impl MissionDesk for Counting {
            async fn briefing(&self, _: &ThreadRecord, unattended: bool) -> Option<String> {
                let n = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Some(format!("reading {n}, unattended {unattended}"))
            }
            async fn answer(
                &self,
                _: &ThreadScope,
                _: bool,
                _: serde_json::Value,
            ) -> Result<serde_json::Value> {
                Err(OrchestratorError::invalid("not asked here"))
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(
            libsql::Builder::new_local(dir.path().join("o.db"))
                .build()
                .await
                .unwrap(),
        );
        let runtime =
            Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(Arc::clone(&db)).unwrap());
        let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
        engine.set_mission_desk(Arc::new(Counting::default()));
        let scope = ThreadScope {
            tenant_id: TenantId::new("t1").unwrap(),
            user_id: UserId::new("u1").unwrap(),
            agent_id: None,
            project_id: None,
        };
        let thread = ThreadId::new("nova-thread").unwrap();
        let store = engine.store();
        store
            .ensure_nova_profile(&ProfileOwner::from(&scope))
            .await
            .unwrap();
        engine.ensure_thread(&thread, &scope, None).await.unwrap();
        store
            .set_thread_profile(
                &thread,
                &ironclaw_orchestrator::model::ProfileId::new(NOVA_PROFILE_ID).unwrap(),
            )
            .await
            .unwrap();
        let source = profile_identity_source(Arc::new(SharedPrompt), &engine);
        for expected in ["reading 0, unattended false", "reading 1, unattended false"] {
            let profile = InMemoryRunProfileResolver::default()
                .resolve_run_profile(RunProfileResolutionRequest::interactive_default())
                .await
                .unwrap();
            let run = LoopRunContext::new(
                TurnScope::new(TenantId::new("t1").unwrap(), None, None, thread.clone()),
                TurnId::new(),
                TurnRunId::new(),
                profile,
            );
            for _ in 0..2 {
                let candidates = source
                    .load_identity_candidates(&run, PromptMode::TextOnly)
                    .await
                    .unwrap();
                assert_eq!(candidates.len(), 1, "her own words, and no others");
                let message_ref = candidates[0].message_ref.clone().unwrap();
                let content = source
                    .resolve_identity_message_content(&run, &message_ref)
                    .await
                    .unwrap()
                    .expect("the file listed is the file found")
                    .content;
                assert!(content.starts_with("You are Nova"), "{content}");
                assert!(content.ends_with(expected), "{content}");
                assert!(!content.contains("t3_delegate"), "{content}");
            }
        }
    }

    /// One active `read_only` link to a Fedora box.
    struct OneLink;

    #[async_trait]
    impl ironclaw_product_contracts::peer::PeerLinkService for OneLink {
        async fn local_environment(
            &self,
        ) -> std::result::Result<
            (
                ironclaw_product_contracts::environment_access::EnvironmentId,
                String,
            ),
            ironclaw_product_contracts::peer::PeerLinkError,
        > {
            Ok((
                ironclaw_product_contracts::environment_access::EnvironmentId::new(
                    "2d9e3b80-3c4d-4e5f-a0b1-223344556677",
                )
                .unwrap(),
                "laptop".into(),
            ))
        }
        async fn links(
            &self,
        ) -> std::result::Result<
            Vec<ironclaw_product_contracts::peer::PeerLinkSummary>,
            ironclaw_product_contracts::peer::PeerLinkError,
        > {
            Ok(vec![
                serde_json::from_value(serde_json::json!({
                    "environment_id": "0b7c1f6e-1a2b-4c3d-8e9f-001122334455",
                    "label": "fedora", "urls": [], "access": "read_only",
                    "linked_at": "2026-12-01T00:00:00Z", "expires_at": "2099-01-01T00:00:00Z",
                    "os": "linux", "arch": "x86_64",
                }))
                .unwrap(),
            ])
        }
        async fn link(
            &self,
            _: ironclaw_product_contracts::peer::LinkEnvironmentRequest,
        ) -> std::result::Result<
            ironclaw_product_contracts::peer::PeerLinkSummary,
            ironclaw_product_contracts::peer::PeerLinkError,
        > {
            Err(ironclaw_product_contracts::peer::PeerLinkError::Unavailable)
        }
        async fn forget(
            &self,
            _: &str,
        ) -> std::result::Result<bool, ironclaw_product_contracts::peer::PeerLinkError> {
            Ok(false)
        }
        async fn set_preference(
            &self,
            _: &str,
            _: ironclaw_product_contracts::peer::BalancePreference,
        ) -> std::result::Result<
            ironclaw_product_contracts::peer::PeerLinkSummary,
            ironclaw_product_contracts::peer::PeerLinkError,
        > {
            Err(ironclaw_product_contracts::peer::PeerLinkError::Unavailable)
        }
        async fn call_tool(
            &self,
            _: &str,
            _: &str,
            _: ironclaw_product_contracts::peer::PeerToolRequest,
        ) -> std::result::Result<serde_json::Value, ironclaw_product_contracts::peer::PeerLinkError>
        {
            Err(ironclaw_product_contracts::peer::PeerLinkError::Unavailable)
        }
        async fn resources(
            &self,
            _: &str,
        ) -> std::result::Result<
            ironclaw_product_contracts::peer::EnvironmentResources,
            ironclaw_product_contracts::peer::PeerLinkError,
        > {
            Err(ironclaw_product_contracts::peer::PeerLinkError::Unavailable)
        }
    }

    struct AllowAll;

    #[async_trait]
    impl CapabilitySurfaceProfileResolver for AllowAll {
        async fn resolve(
            &self,
            _run_context: &LoopRunContext,
        ) -> std::result::Result<CapabilitySurfacePolicy, CapabilityResolveError> {
            Ok(CapabilitySurfacePolicy::allow_all())
        }
    }

    /// A profile's tool list narrows builtins, but every plugin capability
    /// stays permitted: plugins it leaves out are on demand, and the run's
    /// capability port hides those per refresh until the thread loads one
    /// (`plugins_tests::grants_follow_the_profile_and_the_threads_loads`).
    /// The loop's own `spawn_subagent` is hidden everywhere.
    #[tokio::test]
    async fn profile_narrows_builtins_and_leaves_plugins_to_the_port() {
        use ironclaw_host_api::ids::{TenantId, UserId};
        use ironclaw_loop_contracts::{
            InMemoryRunProfileResolver, RunProfileResolutionRequest, RunProfileResolver,
        };
        use ironclaw_turns::{TurnId, TurnRunId, TurnScope};

        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(
            libsql::Builder::new_local(dir.path().join("o.db"))
                .build()
                .await
                .unwrap(),
        );
        let runtime =
            Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(Arc::clone(&db)).unwrap());
        let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
        let scope = ThreadScope {
            tenant_id: TenantId::new("t1").unwrap(),
            user_id: UserId::new("u1").unwrap(),
            agent_id: None,
            project_id: None,
        };
        let owner = ProfileOwner::from(&scope);
        let work = parse_profile_slug("work").unwrap();
        let settings = ProfileSettings {
            display_name: "Work".into(),
            allowed_capabilities: Some(vec!["builtin.read_file".into()]),
            enabled_mcp_servers: Some(vec!["notion".into()]),
            ..ProfileSettings::default()
        };
        engine
            .store()
            .create_profile(&owner, &work, &settings)
            .await
            .unwrap();
        let (on_work, on_default) = (
            ThreadId::new("work-thread").unwrap(),
            ThreadId::new("default-thread").unwrap(),
        );
        engine.ensure_thread(&on_work, &scope, None).await.unwrap();
        engine
            .ensure_thread(&on_default, &scope, None)
            .await
            .unwrap();
        engine
            .store()
            .set_thread_profile(&on_work, &work)
            .await
            .unwrap();

        let id = |raw: &str| CapabilityId::new(raw).unwrap();
        struct TwoPlugins;
        #[async_trait]
        impl super::super::plugins::PluginHost for TwoPlugins {
            async fn plugins(
                &self,
                _scope: &ThreadScope,
            ) -> std::result::Result<
                Vec<super::super::plugins::PluginInfo>,
                super::super::plugins::PluginHostError,
            > {
                Ok(Vec::new())
            }
            async fn plugin_capability_ids(
                &self,
            ) -> std::result::Result<Vec<CapabilityId>, super::super::plugins::PluginHostError>
            {
                Ok(vec![
                    CapabilityId::new("notion.search").unwrap(),
                    CapabilityId::new("linear.issues").unwrap(),
                ])
            }
            async fn call(
                &self,
                _call: super::super::plugins::PluginCall,
            ) -> super::super::plugins::PluginCallOutcome {
                super::super::plugins::PluginCallOutcome::Failed("unused".into())
            }
        }
        let resolver = profile_surface_resolver(Arc::new(AllowAll), &engine, Arc::new(TwoPlugins));
        let run_profile = InMemoryRunProfileResolver::default()
            .resolve_run_profile(RunProfileResolutionRequest::interactive_default())
            .await
            .unwrap();
        let policy_for = |thread: &ThreadId| {
            let run = LoopRunContext::new(
                TurnScope::new(TenantId::new("t1").unwrap(), None, None, thread.clone()),
                TurnId::new(),
                TurnRunId::new(),
                run_profile.clone(),
            );
            let resolver = Arc::clone(&resolver);
            async move { resolver.resolve(&run).await.unwrap() }
        };

        let work_policy = policy_for(&on_work).await;
        assert!(work_policy.permits_capability_id(&id("notion.search")));
        assert!(work_policy.permits_capability_id(&id("linear.issues")));
        assert!(work_policy.permits_capability_id(&id("builtin.read_file")));
        assert!(!work_policy.permits_capability_id(&id("builtin.shell")));
        // The discovery tool survives any tool list.
        assert!(work_policy.permits_capability_id(&id("ironclaw.plugins")));
        // So does the run's own checklist: a tool list saved before it
        // existed must not hide the Tasks row.
        assert!(
            work_policy
                .permits_capability_id(&id(ironclaw_host_runtime::PLAN_UPDATE_CAPABILITY_ID))
        );
        assert_eq!(
            PLAN_UPDATE_CAPABILITY_ID,
            ironclaw_host_runtime::PLAN_UPDATE_CAPABILITY_ID
        );

        let default_policy = policy_for(&on_default).await;
        assert!(default_policy.permits_capability_id(&id("linear.issues")));

        // The loop's own subagents are hidden on every thread, with or
        // without a profile: subagents are orchestrator threads.
        for policy in [&work_policy, &default_policy] {
            assert!(!policy.permits_capability_id(&id("builtin.spawn_subagent")));
        }
    }

    #[test]
    fn hermes_routes_map_to_ironclaw_ids() {
        let route = |p: &str, m: &str| hermes_route(Some(p.into()), Some(m.into()));
        assert_eq!(
            route("openai-codex", "gpt-6.1-sol-900k"),
            (Some("ironclaw".into()), Some("gpt-6.1-sol".into()))
        );
        assert_eq!(
            route("zai", "glm-5.3"),
            (Some("glm".into()), Some("glm-5.3".into()))
        );
        assert_eq!(
            route("claude-cli-2", "claude-opus-5-5"),
            (Some("claude-cli-2".into()), Some("claude-opus-5-5".into()))
        );
    }

    #[test]
    fn hermes_names_map_to_profiles() {
        assert_eq!(
            hermes_identity("ironclaw"),
            (
                "ironclaw-builder".to_string(),
                "IronClaw Builder".to_string(),
                Some("~/ironclaw".to_string())
            )
        );
        assert_eq!(hermes_identity("financial-advisor").1, "Financial Advisor");
    }

    #[test]
    fn hermes_profile_reads_soul_model_and_memory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("SOUL.md"), "be kind").unwrap();
        std::fs::write(
            dir.path().join("config.yaml"),
            "model:\n  default: claude-opus-5-5\n  provider: claude-cli-2\nplugins: {}\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("supermemory.json"),
            r#"{"container_tag":"finance","enable_custom_container_tags":true,"custom_containers":["hermes","finance"],"custom_container_instructions":"x"}"#,
        )
        .unwrap();
        let settings = read_hermes_profile(dir.path(), "Finance".into(), None).unwrap();
        assert_eq!(settings.soul, "be kind");
        assert_eq!(settings.default_model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(settings.default_provider.as_deref(), Some("claude-cli-2"));
        let memory = settings.supermemory.unwrap();
        assert_eq!(memory.container, "finance");
        assert_eq!(memory.read_containers, vec!["hermes".to_string()]);
        assert_eq!(memory.instructions.as_deref(), Some("x"));
    }

    /// The pickers' "Add profile" creates fresh: a write naming an archived
    /// profile's id is refused instead of giving that profile's threads new
    /// settings; the Settings form's plain create still restores it.
    #[tokio::test]
    async fn a_fresh_write_refuses_an_archived_id() {
        use ironclaw_host_api::ids::{TenantId, UserId};

        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(
            libsql::Builder::new_local(dir.path().join("o.db"))
                .build()
                .await
                .unwrap(),
        );
        let runtime =
            Arc::new(ironclaw_libsql_runtime::LibSqlRuntime::new(Arc::clone(&db)).unwrap());
        let engine = Engine::open_libsql(runtime, "ironclaw").await.unwrap();
        let scope = ThreadScope {
            tenant_id: TenantId::new("t1").unwrap(),
            user_id: UserId::new("u1").unwrap(),
            agent_id: None,
            project_id: None,
        };
        let home = ProfileHome::new(dir.path().to_path_buf());
        let request = |fresh: bool, name: &str| ProfileWriteRequest {
            profile_id: "site".into(),
            settings: ProfileSettings {
                display_name: name.into(),
                ..ProfileSettings::default()
            },
            fresh,
        };
        write(&engine, &home, &scope, request(true, "Site"), true)
            .await
            .expect("a new id is created");
        delete(&engine, &scope, "site").await.unwrap();

        let refused = write(&engine, &home, &scope, request(true, "Other"), true).await;
        assert_eq!(refused.unwrap_err().code(), "profile_exists");

        let restored = write(&engine, &home, &scope, request(false, "Restored"), true)
            .await
            .expect("a plain create restores it");
        assert_eq!(restored.settings.display_name, "Restored");
    }
}
