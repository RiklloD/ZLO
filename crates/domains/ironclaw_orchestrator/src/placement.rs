//! Garden chooses an owner and describes work. Only a host-approved CLI
//! pair may act on that hint. Location sticks to the thread for its life.
//!
//! Several hosted runtimes can serve one owner, each paired with one local
//! CLI. A profile only ever uses the one paired with its own default
//! provider: a full, limited or missing lane never moves work to another
//! provider or account.
use std::collections::HashMap;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_product_contracts::mission::{MissionPlacement, MissionWork};
use ironclaw_product_contracts::peer::EnvironmentResources;
use ironclaw_product_contracts::profiles::ProfileSettings;

use serde::{Deserialize, Serialize};

use crate::engine::{Engine, Result};
use crate::error::OrchestratorError;
use crate::model::{ModelPickerPrefs, ProfileId, ThreadRecord, ThreadScope, now_ms};
use crate::profiles::ProfileRecord;
use crate::runtime::{CreateThread, TurnRuntime};
use crate::store::{Cols, s};

/// Read only from the CLI driver's trusted machine configuration. A profile
/// synced from another machine cannot authorize sending work to this account.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GardenPolicy {
    tenant_id: TenantId,
    user_id: UserId,
    local_slots: NonZeroU16,
    cloud_slots: NonZeroU16,
    profiles: Vec<Planet>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Planet {
    profile_id: ProfileId,
    root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    code_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review_model: Option<String>,
    /// One busy planet need not occupy all the hosted slots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cloud_slots: Option<NonZeroU16>,
    /// The person was told that the profile's choice of skills does not
    /// reach the cloud. Without it, hidden skills keep the profile here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    skills_stay_here: bool,
}

/// Turns on this computer, of every provider, from which new work spills: three.
const LOCAL_SLOTS: NonZeroU16 = NonZeroU16::MIN.saturating_add(2);
/// Hosted turns of one cloud at a time: two.
const CLOUD_SLOTS: NonZeroU16 = NonZeroU16::MIN.saturating_add(1);

/// The folder the person chose for a profile, as a real path.
pub(crate) fn chosen_folder(settings: &ProfileSettings) -> Option<PathBuf> {
    let folder = settings.working_folder.as_deref()?;
    let path = match folder.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None => PathBuf::from(folder),
    };
    // silent-ok: a folder that is not there is said to be missing by who uses it
    Some(std::fs::canonicalize(&path).unwrap_or(path))
}

/// What a profile asks for that no cloud can keep to.
pub(crate) fn kept_here(settings: &ProfileSettings) -> Option<&'static str> {
    if settings.private_to_nova {
        return Some(
            "It is kept from Nova, who hands work to the cloud. Turn that off to allow it.",
        );
    }
    if settings.allowed_capabilities.is_some() {
        return Some("It may use only some tools, and a cloud agent cannot be held to that list.");
    }
    if settings.enabled_mcp_servers.is_some() {
        return Some("It picks its MCP servers, and a cloud agent cannot be held to that list.");
    }
    None
}

impl GardenPolicy {
    /// Nothing allowed yet, for `scope`'s person.
    pub fn new(scope: &ThreadScope) -> Self {
        Self {
            tenant_id: scope.tenant_id.clone(),
            user_id: scope.user_id.clone(),
            local_slots: LOCAL_SLOTS,
            cloud_slots: CLOUD_SLOTS,
            profiles: Vec::new(),
        }
    }

    /// Allow `profile_id` in the repository at `root`, as the person agreed
    /// to it. Models and slots set for the profile before stay.
    pub fn allow(&mut self, profile_id: &ProfileId, root: &Path) {
        let before = self.profiles.iter().find(|p| p.profile_id == *profile_id);
        let planet = Planet {
            profile_id: profile_id.clone(),
            root: root.to_path_buf(),
            code_model: before.and_then(|p| p.code_model.clone()),
            review_model: before.and_then(|p| p.review_model.clone()),
            cloud_slots: before.and_then(|p| p.cloud_slots),
            skills_stay_here: true,
        };
        self.forbid(profile_id);
        self.profiles.push(planet);
    }

    /// Whether there was a permission to take back.
    pub fn forbid(&mut self, profile_id: &ProfileId) -> bool {
        let before = self.profiles.len();
        self.profiles.retain(|p| p.profile_id != *profile_id);
        self.profiles.len() != before
    }

    /// Keep the planets whose repository still stands.
    pub fn retain(&mut self, stands: impl Fn(&Path) -> bool) {
        self.profiles.retain(|p| stands(&p.root));
    }

    pub fn roots(&self) -> impl Iterator<Item = &Path> {
        self.profiles.iter().map(|p| p.root.as_path())
    }

    pub fn owns(&self, scope: &ThreadScope) -> bool {
        self.tenant_id == scope.tenant_id && self.user_id == scope.user_id
    }

    fn planet(&self, id: &str, folder: &Path) -> Option<&Planet> {
        let mut matches = self.profiles.iter().filter(|p| p.profile_id.as_str() == id);
        let p = matches.next()?;
        (matches.next().is_none() && folder.is_absolute() && p.root == folder).then_some(p)
    }

    pub fn allows(&self, profile_id: &str, folder: &Path) -> bool {
        self.planet(profile_id, folder).is_some()
    }

    fn eligible(&self, profile: &ProfileRecord) -> Option<&Planet> {
        let settings = &profile.settings;
        if kept_here(settings).is_some() {
            return None;
        }
        let folder = chosen_folder(settings)?;
        self.planet(profile.profile_id.as_str(), &folder)
            .filter(|p| p.skills_stay_here || settings.hidden_skills.is_empty())
    }
}

/// Who picks the model of a hosted turn.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudModel {
    /// The task's own model is passed on.
    #[default]
    PerTask,
    /// The provider runs what is set there, whatever the task asks for.
    /// `configured` names it only when the host really knows it.
    Provider { configured: Option<String> },
}

impl CloudModel {
    /// What a hosted turn that wants `wanted` is known to run on.
    fn runs(self, wanted: Option<&String>) -> Option<String> {
        match self {
            Self::PerTask => wanted.cloned(),
            Self::Provider { configured } => configured,
        }
    }
}

/// Snapshot for Nova. Only live observations drive a placement decision.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GardenCapacity {
    /// Turns running on this computer, of every provider and none hosted.
    pub local_active: u32,
    /// The computer itself is short of CPU, memory, disk or cooling.
    pub pressure: bool,
    /// By runtime id.
    pub lanes: Vec<GardenLane>,
}

/// One hosted runtime and the local CLI whose subscription it shares.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GardenLane {
    pub runtime: String,
    pub local_provider: String,
    /// New work of this provider leaves from this many local turns on.
    pub local_slots: u16,
    pub cloud_active: u32,
    pub cloud_slots: u16,
    /// This lane takes new work: the computer is short, or `local_slots`
    /// are in use.
    pub pressure: bool,
    /// Its subscription is on cooldown, here and hosted.
    pub quota_wait: bool,
}

fn busy(r: &EnvironmentResources) -> bool {
    r.is_full()
        || r.cpu_usage.is_some_and(|share| share >= 0.95)
        || (r.disk_total_bytes > 0 && r.disk_available_bytes < 1024 * 1024 * 1024)
        || r.cpu_temperature_c.is_some_and(|c| c >= 95.0)
}

/// Running turns, read at one moment.
struct Running {
    local: u32,
    hosted: HashMap<String, u32>,
}

/// A hosted runtime with everything a placement asks of it.
struct Destination {
    rt: Arc<dyn TurnRuntime>,
    local: String,
    policy: Arc<GardenPolicy>,
}

impl Destination {
    fn of(rt: Arc<dyn TurnRuntime>, scope: &ThreadScope) -> Option<Self> {
        let policy = rt.garden_policy().filter(|p| p.owns(scope))?;
        let local = rt.garden_local_provider()?.to_owned();
        Some(Self { rt, local, policy })
    }

    fn serves(&self, profile: &ProfileRecord) -> bool {
        profile.settings.default_provider.as_deref() == Some(self.local.as_str())
    }
}

/// The one of `mapped` on the profile's own subscription. Two that claim it
/// are a mistake in the host's setup: neither is guessed.
fn paired(mapped: Vec<Destination>, profile: &ProfileRecord) -> Result<Destination> {
    let mut own = mapped.into_iter().filter(|d| d.serves(profile));
    match (own.next(), own.next()) {
        (Some(one), None) => Ok(one),
        (None, _) => Err(refused(
            "The approved subscription CLI is unavailable for this profile.",
        )),
        (Some(_), Some(_)) => Err(refused(
            "More than one cloud route is set up for this profile's subscription.",
        )),
    }
}

fn refused(message: &'static str) -> OrchestratorError {
    OrchestratorError::request("garden_placement", message)
}

fn check_picker(picker: &ModelPickerPrefs, provider: &str, model: Option<&str>) -> Result<()> {
    if picker.hides(provider)
        || picker
            .hidden_models
            .iter()
            .any(|m| m.provider == provider && Some(m.model.as_str()) == model)
    {
        return Err(refused("This profile's subscription route is hidden."));
    }
    Ok(())
}

impl Engine {
    /// The hosted runtimes of `scope`'s person, by id.
    fn destinations(&self, scope: &ThreadScope) -> Vec<Destination> {
        let mut found: Vec<Destination> = self
            .all_runtimes()
            .into_iter()
            .filter_map(|rt| Destination::of(rt, scope))
            .collect();
        found.sort_by_cached_key(|d| d.rt.id().as_str().to_owned());
        found
    }

    /// Those the host mapped `profile` and its exact folder to, on the
    /// profile's own provider. A permission left from a provider it had
    /// before does nothing.
    fn mapped(&self, scope: &ThreadScope, profile: &ProfileRecord) -> Vec<Destination> {
        let mut found = self.destinations(scope);
        found.retain(|d| d.serves(profile) && d.policy.eligible(profile).is_some());
        found
    }

    /// Per-role preferences are advisory for Nova. Check availability again
    /// at launch so an old snapshot cannot grant access.
    pub(crate) fn garden_models(
        &self,
        scope: &ThreadScope,
        profile: &ProfileRecord,
    ) -> Option<crate::profile_reach::GardenModels> {
        let to = paired(self.mapped(scope, profile), profile).ok()?; // silent-ok: no lane to offer; a launch says why
        let planet = to.policy.eligible(profile)?;
        Some(crate::profile_reach::GardenModels {
            runtime: to.rt.id().as_str().into(),
            code: planet.code_model.clone(),
            review: planet.review_model.clone(),
            cloud_model: to.rt.garden_model(),
        })
    }

    /// Only the parent profile can offer its own hosted lane. This is
    /// advisory, not a reservation or permission to send a prompt.
    pub(crate) async fn remote_checkout_for(
        &self,
        ctx: &crate::engine::CallContext,
    ) -> Result<Option<crate::profile_reach::GardenModels>> {
        let id = &ctx.thread_id;
        if self.destinations(&ctx.scope).is_empty()
            || self.caller_unattended(ctx)
            || crate::peer::is_outside_agent_thread_id(id.as_str())
            || self.store.link_origin(id).await?.is_some()
            || self.thread_work_dir(id).await?.is_some()
            || self.store.arrival_folder(id).await?.is_some()
            || !self.store.thread_full_access(id).await
        {
            return Ok(None);
        }
        let parent = self.owned_thread(id, &ctx.scope).await?;
        if parent.host_tools_only() || self.is_hosted(&parent)? {
            return Ok(None);
        }
        let Some(profile) = self.store.thread_profile(id).await? else {
            return Ok(None);
        };
        if profile.settings.default_provider.as_deref() != Some(parent.runtime_id.as_str()) {
            return Ok(None);
        }
        Ok(self.garden_models(&ctx.scope, &profile))
    }

    pub fn is_hosted(&self, thread: &ThreadRecord) -> Result<bool> {
        Ok(thread.runtime_id != self.default_runtime
            && self.runtime(&thread.runtime_id)?.is_hosted())
    }

    /// Count the shared subscription's known cooldown even on the other
    /// half of the pair, and no other provider's. Moving computation cannot buy another usage window.
    async fn quota_wait(&self, rt: &dyn TurnRuntime) -> Result<bool> {
        let local = rt
            .garden_local_provider()
            .ok_or_else(|| refused("No paired CLI."))?;
        // Cloud reports usage_limit without a reset time. Back off the
        // pair without fabricating a provider reset or arming a replay.
        const QUOTA_BACKOFF_MS: i64 = 15 * 60_000;
        let now = now_ms();
        let blocked = self
            .store
            .row(
                "SELECT 1 FROM orch_recoveries r JOIN orch_threads t ON t.thread_id = r.thread_id
             WHERE r.kind = 'usage_limit' AND r.status = 'armed' AND r.reset_at > ?1
             AND (t.runtime_id = ?2 OR t.runtime_id = ?3)
             UNION ALL
             SELECT 1 FROM orch_threads WHERE runtime_id = ?3 AND turn_state = 'error'
             AND last_error GLOB 'usage_limit:*' AND turn_ended_at > ?4 LIMIT 1",
                vec![
                    now.into(),
                    s(local),
                    s(rt.id().as_str()),
                    (now - QUOTA_BACKOFF_MS).into(),
                ],
                |r| Cols::new(r).int(),
            )
            .await?;
        Ok(blocked.is_some())
    }

    /// Every hosted runtime's turns stay out of the local count, whoever
    /// owns it: none of them runs on this computer.
    async fn running(&self) -> Result<Running> {
        let mut by_runtime = self.store.running_by_runtime().await?;
        let mut hosted = HashMap::new();
        for rt in self.all_runtimes() {
            if rt.is_hosted() {
                let id = rt.id().as_str().to_owned();
                let active = by_runtime.remove(&id).unwrap_or(0);
                hosted.insert(id, active);
            }
        }
        Ok(Running {
            local: by_runtime.values().sum(),
            hosted,
        })
    }

    /// Turns that run on this computer now.
    pub(crate) async fn local_turns(&self) -> Result<u32> {
        Ok(self.running().await?.local)
    }

    async fn lane(&self, to: &Destination, running: &Running, busy: bool) -> Result<GardenLane> {
        let runtime = to.rt.id().as_str().to_owned();
        let local_slots = to.policy.local_slots.get();
        Ok(GardenLane {
            cloud_active: running.hosted.get(&runtime).copied().unwrap_or(0),
            cloud_slots: to.policy.cloud_slots.get(),
            pressure: busy || running.local >= u32::from(local_slots),
            quota_wait: self.quota_wait(to.rt.as_ref()).await?,
            local_provider: to.local.clone(),
            local_slots,
            runtime,
        })
    }

    pub async fn garden_capacity(
        &self,
        scope: &ThreadScope,
        sample: &EnvironmentResources,
    ) -> Result<Option<GardenCapacity>> {
        // A cloud whose last profile was switched off is no room for anyone.
        let mut destinations = self.destinations(scope);
        destinations.retain(|d| d.policy.roots().next().is_some());
        if destinations.is_empty() {
            return Ok(None);
        }
        let running = self.running().await?;
        let pressure = busy(sample);
        let mut lanes = Vec::with_capacity(destinations.len());
        for to in &destinations {
            lanes.push(self.lane(to, &running, pressure).await?);
        }
        Ok(Some(GardenCapacity {
            local_active: running.local,
            pressure,
            lanes,
        }))
    }

    /// A cloud project never borrows another profile's access. Revalidate
    /// before every turn under the same dispatch gate as running markers.
    pub(crate) async fn hosted_folder(
        &self,
        thread: &ThreadRecord,
        rt: &dyn TurnRuntime,
        policy: &GardenPolicy,
    ) -> Result<Option<PathBuf>> {
        let profile = self
            .store
            .thread_profile(&thread.thread_id)
            .await?
            .ok_or_else(|| refused("This cloud project's profile is unavailable."))?;
        if !policy.owns(&thread.scope)
            || !self.store.thread_full_access(&thread.thread_id).await
            || thread.host_tools_only()
            || thread.profile_id.as_ref() != Some(&profile.profile_id)
            || profile.settings.default_provider.as_deref() != rt.garden_local_provider()
            || !self
                .store
                .pending_next_message(&thread.thread_id)
                .await?
                .is_empty()
            || self
                .store
                .arrival_folder(&thread.thread_id)
                .await?
                .is_some()
        {
            return Err(refused(
                "This project is no longer eligible for cloud execution.",
            ));
        }
        let picker = self.store.settings().await?.model_picker;
        let local = rt
            .garden_local_provider()
            .ok_or_else(|| refused("No paired CLI."))?;
        check_picker(&picker, local, thread.model.as_deref())?;
        check_picker(&picker, rt.id().as_str(), thread.model.as_deref())?;
        let planet = policy
            .eligible(&profile)
            .ok_or_else(|| refused("Cloud placement is disabled for this profile."))?;
        let running = self.store.running_threads_on(&[rt.id()]).await?;
        Ok((running < u32::from(policy.cloud_slots.get())
            && self.profile_room(planet, rt).await?
            && !self.quota_wait(rt).await?)
            .then(|| planet.root.clone()))
    }

    async fn profile_room(&self, planet: &Planet, rt: &dyn TurnRuntime) -> Result<bool> {
        let Some(limit) = planet.cloud_slots else {
            return Ok(true);
        };
        let sql = "SELECT COUNT(*) FROM orch_threads
                   WHERE runtime_id = ?1 AND profile_id = ?2 AND turn_state = 'running'";
        let running = self
            .store
            .row(
                sql,
                vec![s(rt.id().as_str()), s(planet.profile_id.as_str())],
                |r| Cols::new(r).int(),
            )
            .await?
            .unwrap_or(0);
        Ok(running < i64::from(limit.get()))
    }

    pub(crate) async fn choose_for_profile(
        &self,
        parent: &ThreadRecord,
        work: MissionWork,
    ) -> Result<Option<MissionPlacement>> {
        if self.destinations(&parent.scope).is_empty() {
            return Ok(None);
        }
        let Some(profile) = self.store.thread_profile(&parent.thread_id).await? else {
            return Ok(None);
        };
        let choice = self.choose(parent, &profile, work).await?;
        Ok(choice.map(|(_, placement)| placement))
    }

    /// Here or on the one cloud paired with the profile's own provider. The
    /// other destinations are not looked at, whatever room they have.
    async fn choose(
        &self,
        thread: &ThreadRecord,
        profile: &ProfileRecord,
        work: MissionWork,
    ) -> Result<Option<(Destination, MissionPlacement)>> {
        let scope = &thread.scope;
        let mapped = self.mapped(scope, profile);
        if mapped.is_empty() || !self.store.thread_full_access(&thread.thread_id).await {
            return Ok(None);
        }
        let to = paired(mapped, profile)?;
        let Some(planet) = to.policy.eligible(profile) else {
            return Ok(None);
        };
        let (rt, local) = (to.rt.as_ref(), to.local.as_str());
        if thread.runtime_id.as_str() != local
            || thread.provider.as_deref() != Some(local)
            || thread.profile_id.as_ref() != Some(&profile.profile_id)
        {
            return Err(refused(
                "The approved subscription CLI is unavailable for this profile.",
            ));
        }
        if !rt.garden_subscription().await? {
            // Another account than the one allowed: the work stays here.
            return Ok(None);
        }
        let sample = crate::resources::probe().await;
        let running = self.running().await?;
        let lane = self.lane(&to, &running, busy(&sample)).await?;
        if lane.quota_wait {
            return Err(refused(
                "Subscription quota is exhausted. Cloud uses the same quota.",
            ));
        }
        let wanted = match work {
            MissionWork::Code => planet.code_model.as_ref(),
            MissionWork::Review => planet.review_model.as_ref(),
            MissionWork::Local => None,
        }
        .or(thread.model.as_ref());
        let picker = self.store.settings().await?.model_picker;
        let hosted = rt.garden_model();
        let own_model = matches!(hosted, CloudModel::Provider { .. });
        let cloud_model = hosted.runs(wanted);
        let cloud = lane.pressure
            && !self.runtime_held(&rt.id())
            && check_picker(&picker, &lane.runtime, cloud_model.as_deref()).is_ok();
        let model = if cloud { cloud_model } else { wanted.cloned() };
        check_picker(&picker, local, model.as_deref())?;
        // A model set at the provider is not one of the local CLI's.
        let listed = model.as_ref().filter(|_| !(cloud && own_model));
        let catalog = self.runtime(&thread.runtime_id)?.catalog(scope).await?;
        if !catalog.iter().any(|p| {
            p.authenticated
                && p.provider == local
                && listed.is_none_or(|model| p.models.contains(model))
        }) {
            return Err(refused(
                "The requested model is unavailable on this subscription.",
            ));
        }
        let queued = cloud
            && (lane.cloud_active >= u32::from(lane.cloud_slots)
                || !self.profile_room(planet, rt).await?);
        let placement = MissionPlacement {
            cloud,
            model,
            runtime: if cloud {
                lane.runtime
            } else {
                local.to_owned()
            },
            queued,
        };
        Ok(Some((to, placement)))
    }

    /// Bind a new project before the first submission. The placement hint
    /// cannot override a picked route or move a live or queued thread.
    pub async fn place_project(
        &self,
        id: &ThreadId,
        scope: &ThreadScope,
        work: MissionWork,
    ) -> Result<Option<MissionPlacement>> {
        let destinations = self.destinations(scope);
        if destinations.is_empty() {
            return Ok(None);
        }
        let thread = self.owned_thread(id, scope).await?;
        if destinations.iter().any(|d| d.rt.id() == thread.runtime_id) {
            return Ok(Some(receipt(&thread, true)));
        }
        if work == MissionWork::Local
            || thread.host_tools_only()
            || thread.turn_started_at.is_some()
            || thread.last_user_at.is_some()
            || thread.is_running()
            || self.thread_work_dir(id).await?.is_some()
            || !self.store.pending_next_message(id).await?.is_empty()
            || self.store.arrival_folder(id).await?.is_some()
        {
            return Ok(None);
        }
        let Some(profile) = self.store.thread_profile(id).await? else {
            return Ok(None);
        };
        let Some((to, choice)) = self.choose(&thread, &profile, work).await? else {
            return Ok(None);
        };
        let cloud = choice.cloud;
        let mut next = thread.clone();
        next.model = choice.model;
        if cloud {
            next.runtime_id = to.rt.id();
            next.provider = Some(next.runtime_id.as_str().into());
            let created = to
                .rt
                .create_thread(CreateThread {
                    scope: thread.scope.clone(),
                    title: thread.title.clone(),
                    provider: next.provider.clone(),
                    model: next.model.clone(),
                    idempotency_key: format!("garden:{id}"),
                })
                .await?;
            next.native_session_id = created.native_session_id;
        }
        let sql = "UPDATE orch_threads
                   SET runtime_id = ?2, provider = ?3, model = ?4, native_session_id = ?5, updated_at = ?6
                   WHERE thread_id = ?1 AND runtime_id = ?7 AND updated_at = ?8
                     AND turn_started_at IS NULL AND last_user_at IS NULL AND turn_state != 'running'
                     AND native_session_id IS ?9 AND provider IS ?10 AND model IS ?11
                     AND NOT EXISTS (SELECT 1 FROM orch_queue WHERE thread_id = ?1)";
        let changed = self
            .store
            .exec(
                sql,
                vec![
                    s(id.as_str()),
                    s(next.runtime_id.as_str()),
                    crate::store::opt(next.provider.as_deref()),
                    crate::store::opt(next.model.as_deref()),
                    crate::store::opt(next.native_session_id.as_deref()),
                    now_ms().into(),
                    s(thread.runtime_id.as_str()),
                    thread.updated_at.into(),
                    crate::store::opt(thread.native_session_id.as_deref()),
                    crate::store::opt(thread.provider.as_deref()),
                    crate::store::opt(thread.model.as_deref()),
                ],
            )
            .await?;
        if changed == 0 {
            return Err(refused("The project changed while choosing where to run."));
        }
        Ok(Some(receipt(&next, cloud)))
    }
}

fn receipt(thread: &ThreadRecord, cloud: bool) -> MissionPlacement {
    MissionPlacement {
        runtime: thread.runtime_id.as_str().into(),
        model: thread.model.clone(),
        cloud,
        queued: false,
    }
}
