//! Allowing a profile's work into its provider's cloud: the [`CloudAccess`]
//! port the host implements over its own record of what the person allowed,
//! and what the profile's own settings say about it.
//!
//! The permission is the person's. It is asked for on the app's own routes
//! and is no profile setting: nothing that syncs and no agent's tool gives it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ironclaw_product_contracts::profiles::{
    NOVA_PROFILE_ID, ProfileCloud, ProfileCloudDestination, ProfileCloudRoute,
    ProfileCloudSetRequest,
};

use super::{Engine, Result};
use crate::error::OrchestratorError;
use crate::model::{ProfileId, ThreadScope};
use crate::placement::{chosen_folder, kept_here};
use crate::profiles::ProfileRecord;

/// One profile's work and the local CLI it is on.
#[derive(Debug, Clone)]
pub struct CloudAsk {
    pub scope: ThreadScope,
    pub profile_id: ProfileId,
    /// The runtime id of the profile's own provider.
    pub provider: String,
    pub folder: PathBuf,
}

/// What the host knows about a cloud for one [`CloudAsk`].
#[derive(Debug, Clone)]
pub struct CloudLook {
    pub route: ProfileCloudRoute,
    pub allowed: bool,
    pub blocked: Option<String>,
    pub terms: Vec<String>,
    pub destination: Option<ProfileCloudDestination>,
}

#[async_trait::async_trait]
pub trait CloudAccess: Send + Sync {
    /// The cloud `provider` has, if this host can use one.
    fn route(&self, provider: &str) -> Option<ProfileCloudRoute>;
    /// How things stand. `None` when the provider has no cloud here.
    async fn look(&self, ask: &CloudAsk) -> Option<CloudLook>;
    /// Record that the person agreed, after checking all it takes. The next
    /// placement goes by it.
    async fn allow(&self, ask: &CloudAsk, destination: Option<&str>) -> Result<()>;
    /// Take the permission back, in every cloud. Running work goes on.
    async fn forbid(&self, scope: &ThreadScope, profile_id: &ProfileId) -> Result<()>;
}

impl Engine {
    /// Wire the host's record of allowed clouds (first call wins).
    pub fn set_cloud_access(&self, access: Arc<dyn CloudAccess>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "first call wins: the host wires one record per process"
        )]
        let _ = self.cloud_access.set(access);
    }

    /// Why the profile itself cannot work in any cloud.
    async fn cloud_barrier(&self, profile: &ProfileRecord, scope: &ThreadScope) -> Option<String> {
        if let Some(why) = kept_here(&profile.settings) {
            return Some(why.into());
        }
        (!self.runs_unasked(&profile.settings, scope).await).then(|| {
            "It asks before it acts, and nobody could answer in the cloud. Set Approvals to Full access to allow it.".into()
        })
    }

    /// How `profile` stands with its provider's cloud.
    pub async fn profile_cloud(
        &self,
        profile: &ProfileRecord,
        scope: &ThreadScope,
    ) -> ProfileCloud {
        let settings = &profile.settings;
        let folder = chosen_folder(settings);
        let mut said = ProfileCloud {
            profile_id: profile.profile_id.to_string(),
            folder: folder.as_deref().map(|f| f.display().to_string()),
            ..ProfileCloud::default()
        };
        let access = self.cloud_access.get();
        let provider = settings.default_provider.as_deref().unwrap_or_default();
        let Some(access) = access else {
            said.blocked = Some("ZLO cannot use a cloud from this computer.".into());
            return said;
        };
        let Some(route) = access.route(provider) else {
            said.blocked = Some(
                "Its model has no cloud ZLO can use. Give it one of Claude Code, Codex or Antigravity.".into(),
            );
            return said;
        };
        said.cloud = Some(route);
        let Some(folder) = folder else {
            said.blocked =
                Some("It has no working folder. Choose the project's repository first.".into());
            return said;
        };
        let ask = CloudAsk {
            scope: scope.clone(),
            profile_id: profile.profile_id.clone(),
            provider: provider.to_string(),
            folder,
        };
        let barrier = self.cloud_barrier(profile, scope).await;
        if let Some(look) = access.look(&ask).await {
            said.allowed = look.allowed;
            said.blocked = look.blocked;
            said.terms = look.terms;
            said.destination = look.destination;
        }
        if barrier.is_some() {
            said.blocked = barrier;
        }
        if !settings.hidden_skills.is_empty() {
            said.terms.push("The skills you hid from it are a choice for this computer: the cloud has its own skills and those of the repository.".into());
        }
        said
    }

    /// The person's answer for one profile.
    pub async fn set_profile_cloud(
        &self,
        profile: &ProfileRecord,
        scope: &ThreadScope,
        request: &ProfileCloudSetRequest,
    ) -> Result<ProfileCloud> {
        let refused = |why: String| OrchestratorError::request("cloud_not_allowed", why);
        let access = self
            .cloud_access
            .get()
            .ok_or_else(|| refused("This backend cannot run work in a cloud.".into()))?;
        if !request.allow {
            access.forbid(scope, &profile.profile_id).await?;
            return Ok(self.profile_cloud(profile, scope).await);
        }
        if profile.profile_id.as_str() == NOVA_PROFILE_ID {
            return Err(refused("Nova works on this computer only.".into()));
        }
        if let Some(why) = self.cloud_barrier(profile, scope).await {
            return Err(refused(why));
        }
        let provider = profile.settings.default_provider.as_deref();
        let provider = provider.unwrap_or_default();
        let cloud = access.route(provider).map(|route| route.id);
        let folder = chosen_folder(&profile.settings);
        let (Some(folder), true) = (folder, cloud.is_some() && cloud == request.cloud) else {
            return Err(changed());
        };
        if request.folder.as_deref().map(Path::new) != Some(folder.as_path()) {
            return Err(changed());
        }
        let ask = CloudAsk {
            scope: scope.clone(),
            profile_id: profile.profile_id.clone(),
            provider: provider.to_string(),
            folder,
        };
        let destination = request.destination.as_deref().map(str::trim);
        access
            .allow(&ask, destination.filter(|d| !d.is_empty()))
            .await?;
        Ok(self.profile_cloud(profile, scope).await)
    }

    /// Take back whatever `profile_id` was allowed.
    pub async fn forbid_cloud(&self, scope: &ThreadScope, profile_id: &ProfileId) -> Result<()> {
        match self.cloud_access.get() {
            Some(access) => access.forbid(scope, profile_id).await,
            None => Ok(()),
        }
    }

    /// The cloud a profile could use if the person allowed it, for Nova to
    /// say. Goes by the settings alone: no program is asked.
    pub(crate) async fn cloud_offer(
        &self,
        profile: &ProfileRecord,
        scope: &ThreadScope,
    ) -> Option<String> {
        let access = self.cloud_access.get()?;
        let route = access.route(profile.settings.default_provider.as_deref()?)?;
        let folder = chosen_folder(&profile.settings)?;
        if !folder.join(".git").exists() || self.cloud_barrier(profile, scope).await.is_some() {
            return None;
        }
        Some(route.name)
    }
}

/// What the person agreed to is not what is there now.
fn changed() -> OrchestratorError {
    OrchestratorError::request(
        "cloud_changed",
        "Its model or folder changed since you were asked. Look again and allow it once more.",
    )
}
