//! What new work of a profile starts with on this computer, read for Nova
//! before she hands it out: its access, and the provider and model a new
//! thread really gets ([`Engine::starting_route`]). Read-only: it picks no
//! route and starts nothing.

use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::profiles::ProfileSettings;
use serde::{Deserialize, Serialize};

use crate::engine::{Engine, Result};
use crate::model::{ThreadRecord, ThreadScope};
use crate::profiles::{ProfileOwner, ProfileRecord};
use crate::standin_route::signed_out;

/// Preferences only, before admission and the live provider checks. `code`
/// and `review` hold on this computer, and hosted when `cloud_model` lets a
/// task choose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GardenModels {
    pub runtime: String,
    pub code: Option<String>,
    pub review: Option<String>,
    #[serde(default)]
    pub cloud_model: crate::placement::CloudModel,
}

/// Travels to a linked computer's Nova, so new fields need a default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileReach {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub garden: Option<GardenModels>,
    /// Its provider has a cloud the person has not allowed it yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_offer: Option<String>,
    /// Its tool calls that would ask the person run without asking.
    #[serde(default)]
    pub full_access: bool,
    /// The provider's name; `None` when nothing here says it.
    #[serde(default)]
    pub provider: Option<String>,
    /// `None`: the provider's own default.
    #[serde(default)]
    pub model: Option<String>,
    /// Whether that provider is signed in; `None` when it is not known.
    #[serde(default)]
    pub ready: Option<bool>,
    /// The provider the profile names, when it is signed out here and
    /// `provider` stands in for it.
    #[serde(default)]
    pub stands_in_for: Option<String>,
    /// The agent program reads and writes this computer's files itself.
    #[serde(default)]
    pub host_files: bool,
    /// It can work in a worktree of its own.
    #[serde(default)]
    pub worktrees: bool,
    /// Every provider signed in here that work may use, by name.
    #[serde(default)]
    pub signed_in: Vec<String>,
}

impl Engine {
    /// Whether a profile's gated tool calls run without asking.
    pub(crate) async fn runs_unasked(
        &self,
        settings: &ProfileSettings,
        scope: &ThreadScope,
    ) -> bool {
        match settings.approval_mode {
            Some(_) => settings.auto_approve(false),
            None => match self.store.global_auto_approve.get() {
                Some(global) => global.enabled(&ProfileOwner::from(scope)).await,
                None => false,
            },
        }
    }

    /// [`ProfileReach`] of `profile` for `scope`'s person.
    pub async fn profile_reach(
        &self,
        profile: &ProfileRecord,
        scope: &ThreadScope,
    ) -> Result<ProfileReach> {
        let settings = &profile.settings;
        // Never stored: only what a route is chosen for.
        let mut thread = ThreadRecord::new(
            ThreadId::new("profile-reach")?,
            scope.clone(),
            self.default_runtime.clone(),
        );
        thread.profile_id = Some(profile.profile_id.clone());
        let route = self.starting_route(profile, &thread).await?;
        let stands_in_for = self.signed_out_provider(settings, scope).await;
        let catalog = self.catalog(scope).await;
        let picker = self.store.settings().await?.model_picker;
        let name_of = |provider: &str| {
            let known = catalog.iter().find(|(_, p)| p.provider == provider);
            known.map_or_else(|| provider.to_string(), |(_, p)| p.name.clone())
        };

        let (runtime_id, provider, model, ready) = match route {
            Some((runtime, provider, model)) => {
                (runtime, provider.as_deref().map(name_of), model, Some(true))
            }
            None => {
                let home = &self.default_runtime;
                let own = catalog
                    .iter()
                    .find(|(rt, p)| rt == home && p.provider == home.as_str());
                // One of the loop's own providers, which no runtime lists.
                let named = settings.default_provider.as_deref().map(str::trim);
                let named = named.filter(|p| !p.is_empty() && stands_in_for.is_none());
                (
                    home.clone(),
                    named
                        .map(name_of)
                        .or_else(|| own.map(|(_, p)| p.name.clone())),
                    // A model of the signed-out provider says nothing here.
                    settings
                        .default_model
                        .clone()
                        .filter(|_| stands_in_for.is_none()),
                    own.map(|_| !signed_out(&catalog, home)),
                )
            }
        };
        let runtime = self.runtime(&runtime_id).ok(); // silent-ok: without it neither ability is claimed
        let full_access = self.runs_unasked(settings, scope).await;
        let garden = full_access
            .then(|| self.garden_models(scope, profile))
            .flatten();
        let cloud_offer = match garden {
            Some(_) => None,
            None => self.cloud_offer(profile, scope).await,
        };
        Ok(ProfileReach {
            garden,
            cloud_offer,
            full_access,
            provider,
            model,
            ready,
            stands_in_for: stands_in_for.as_deref().map(name_of),
            host_files: runtime
                .as_ref()
                .is_some_and(|rt| rt.capabilities().host_files),
            worktrees: runtime.as_ref().is_some_and(|rt| rt.supports_work_dir()),
            signed_in: catalog
                .iter()
                .filter(|(_, p)| p.authenticated && !picker.hides(&p.provider))
                .map(|(_, p)| p.name.clone())
                .collect(),
        })
    }
}
