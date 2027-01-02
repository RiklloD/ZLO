//! What Nova runs on (`ironclaw_product_contracts::nova_model`): hers alone,
//! kept per person on this computer. A profile's model, the everyday one's
//! included, and the provider ZLO's own loop is set to never change it.
//!
//! Until she is given one she runs where a thread of a bare profile would
//! ([`Engine::starting_route`]); the first message fixes that as hers, and
//! [`Engine::keep_novas_models`] does so at a start for a Nova from before
//! she had a model of her own. A choice that cannot run now stays chosen:
//! something stands in, and she is back on it with the first message after
//! it can.

use ironclaw_product_contracts::nova_model::{NovaModelChoice, NovaModelOption, NovaModelView};
use ironclaw_product_contracts::profiles::NOVA_PROFILE_ID;

use crate::engine::{Engine, Result};
use crate::error::OrchestratorError;
use crate::model::*;
use crate::profiles::ProfileOwner;
use crate::runtime::CatalogProvider;
use crate::standin_route::StartRoute;
use crate::store::Store;

/// The agents ZLO runs that Nova cannot run on: no switch of theirs for
/// their own tools is known to hold (`ironclaw_cli_providers` checks the
/// list against its agents).
pub const CANNOT_HOLD_HER: [&str; 6] = [
    "Copilot CLI",
    "Cursor",
    "Grok Build",
    "Kiro",
    "Muse Code",
    "Qwen Code",
];

fn key(owner: &ProfileOwner) -> String {
    format!(
        "nova_model:{}:{}",
        owner.tenant_id.as_str(),
        owner.user_id.as_str()
    )
}

impl Store {
    pub async fn nova_model(&self, owner: &ProfileOwner) -> Result<Option<NovaModelChoice>> {
        match self.meta(&key(owner)).await? {
            Some(kept) => Ok(Some(serde_json::from_str(&kept)?)),
            None => Ok(None),
        }
    }

    pub(crate) async fn set_nova_model(
        &self,
        owner: &ProfileOwner,
        choice: &NovaModelChoice,
    ) -> Result<()> {
        self.set_meta(&key(owner), &serde_json::to_string(choice)?)
            .await
    }
}

impl Engine {
    /// The vendor's id of a catalog entry: ZLO's own loop is listed under
    /// its runtime's name, whichever provider it is on today.
    fn vendor_of<'a>(&self, p: &'a CatalogProvider) -> &'a str {
        match &p.brand {
            Some(brand) if p.provider == self.default_runtime.as_str() => brand,
            _ => &p.provider,
        }
    }

    /// Where `choice` runs here now; `None` when it cannot.
    fn novas_route(
        &self,
        choice: &NovaModelChoice,
        catalog: &[(RuntimeId, CatalogProvider)],
        hidden: impl Fn(&str) -> bool,
    ) -> Option<StartRoute> {
        let (rt, p) = catalog.iter().find(|(rt, p)| {
            self.vendor_of(p) == choice.provider
                && p.authenticated
                && !hidden(&p.provider)
                && self.closes(rt)
        })?;
        // A model the provider no longer lists: its first, as for a profile.
        let model = match &choice.model {
            Some(m) if p.models.is_empty() || p.models.contains(m) => Some(m.clone()),
            _ => p.models.first().cloned(),
        };
        Some((rt.clone(), Some(p.provider.clone()), model))
    }

    fn closes(&self, runtime: &RuntimeId) -> bool {
        self.runtime(runtime)
            .is_ok_and(|rt| rt.runs_host_tools_only())
    }

    /// The route of the model she was given, when it can run here now.
    pub(crate) async fn novas_own_route(&self, scope: &ThreadScope) -> Result<Option<StartRoute>> {
        let owner = ProfileOwner::from(scope);
        let Some(choice) = self.store.nova_model(&owner).await? else {
            return Ok(None);
        };
        let picker = self.store.settings().await?.model_picker;
        let catalog = self.catalog(scope).await;
        Ok(self.novas_route(&choice, &catalog, |p| picker.hides(p)))
    }

    /// The model her decisions are made on, by the vendor's id: hers, when
    /// it can run here.
    pub async fn novas_judgement(&self, scope: &ThreadScope) -> Result<Option<NovaModelChoice>> {
        let Some((_, _, model)) = self.novas_own_route(scope).await? else {
            return Ok(None);
        };
        let kept = self.store.nova_model(&ProfileOwner::from(scope)).await?;
        Ok(kept.map(|kept| NovaModelChoice { model, ..kept }))
    }

    pub async fn nova_model_view(&self, scope: &ThreadScope) -> Result<NovaModelView> {
        self.refuse_nova_elsewhere().await?;
        let chosen = self.store.nova_model(&ProfileOwner::from(scope)).await?;
        let picker = self.store.settings().await?.model_picker;
        let catalog = self.catalog(scope).await;
        let mut options: Vec<NovaModelOption> = Vec::new();
        for (rt, p) in &catalog {
            let vendor = self.vendor_of(p);
            // The provider the loop is on is listed once more when it has a key.
            if !p.authenticated
                || picker.hides(&p.provider)
                || !self.closes(rt)
                || options.iter().any(|o| o.provider == vendor)
            {
                continue;
            }
            options.push(NovaModelOption {
                provider: vendor.to_string(),
                name: p.name.clone(),
                brand: p.brand.clone().unwrap_or_else(|| vendor.to_string()),
                models: p.models.clone(),
            });
        }
        options.sort_by_key(|option| option.name.to_lowercase());
        let standing_in = chosen
            .as_ref()
            .is_some_and(|c| self.novas_route(c, &catalog, |p| picker.hides(p)).is_none());
        Ok(NovaModelView {
            chosen,
            standing_in,
            options,
            left_out: CANNOT_HOLD_HER.map(str::to_string).to_vec(),
        })
    }

    /// The person gave her a model: one that can run here, from her next
    /// message on.
    pub async fn choose_nova_model(
        &self,
        scope: &ThreadScope,
        wanted: &NovaModelChoice,
    ) -> Result<NovaModelView> {
        let view = self.nova_model_view(scope).await?;
        let mut provider = wanted.provider.trim().to_string();
        // Clients list the loop under its runtime's name.
        if provider == self.default_runtime.as_str()
            && let Some((_, p)) = self
                .catalog(scope)
                .await
                .iter()
                .find(|(_, p)| p.provider == provider)
        {
            provider = self.vendor_of(p).to_string();
        }
        let option = view
            .options
            .iter()
            .find(|o| o.provider == provider)
            .ok_or_else(|| {
                let among: Vec<&str> = view.options.iter().map(|o| o.provider.as_str()).collect();
                OrchestratorError::request(
                    "unknown_provider",
                    format!(
                        "Nova cannot run on '{provider}' on this computer. She can on: {}.",
                        match among.is_empty() {
                            true => "nothing yet, sign in to one first".to_string(),
                            false => among.join(", "),
                        }
                    ),
                )
            })?;
        let model = wanted
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty());
        if let Some(m) = model
            && !option.models.is_empty()
            && !option.models.iter().any(|x| x == m)
        {
            return Err(OrchestratorError::request(
                "unknown_model",
                format!("{} has no model '{m}'.", option.name),
            ));
        }
        let choice = NovaModelChoice {
            provider,
            model: model
                .map(str::to_string)
                .or_else(|| option.models.first().cloned()),
        };
        self.store
            .set_nova_model(&ProfileOwner::from(scope), &choice)
            .await?;
        Ok(NovaModelView {
            chosen: Some(choice),
            standing_in: false,
            ..view
        })
    }

    /// A thread's route as a choice of hers that holds still: by the
    /// vendor's id, with a model. `None` when that is not known.
    async fn as_novas_choice(
        &self,
        scope: &ThreadScope,
        (runtime, provider, model): (&RuntimeId, Option<&str>, Option<&str>),
    ) -> Option<NovaModelChoice> {
        let provider = provider.unwrap_or(runtime.as_str());
        let catalog = self.catalog(scope).await;
        let (_, p) = catalog
            .iter()
            .find(|(rt, p)| rt == runtime && p.provider == provider && p.authenticated)?;
        let vendor = self.vendor_of(p);
        // The loop did not say whose models it runs on.
        if vendor == self.default_runtime.as_str() && model.is_none() {
            return None;
        }
        Some(NovaModelChoice {
            provider: vendor.to_string(),
            model: model
                .filter(|m| *m != "default")
                .map(str::to_string)
                .or_else(|| p.models.first().cloned()),
        })
    }

    /// Without a choice, what `thread` runs on becomes hers. Returns whether
    /// she has one.
    pub(crate) async fn fix_novas_model(&self, thread: &ThreadRecord) -> Result<bool> {
        let owner = ProfileOwner::from(&thread.scope);
        if self.store.nova_model(&owner).await?.is_some() {
            return Ok(true);
        }
        self.take_novas_model_from(thread).await
    }

    /// What `thread` runs on becomes hers.
    pub(crate) async fn take_novas_model_from(&self, thread: &ThreadRecord) -> Result<bool> {
        let on = (
            &thread.runtime_id,
            thread.provider.as_deref(),
            thread.model.as_deref(),
        );
        let Some(choice) = self.as_novas_choice(&thread.scope, on).await else {
            return Ok(false);
        };
        self.store
            .set_nova_model(&ProfileOwner::from(&thread.scope), &choice)
            .await?;
        Ok(true)
    }

    /// At a start: a Nova from before she had a model of her own keeps the
    /// one she runs on now. Returns whether all of them have one.
    pub async fn keep_novas_models(&self) -> Result<bool> {
        if !self.nova_lives_here().await? {
            return Ok(true);
        }
        let mut done = true;
        for owner in self.store.owners_with_nova().await? {
            if self.store.nova_model(&owner).await?.is_some() {
                continue;
            }
            let Some(id) = self.store.nova_thread_id(&owner).await? else {
                continue;
            };
            let Some(thread) = self.store.thread(&id).await? else {
                continue;
            };
            done &= self.fix_novas_model(&thread).await?;
        }
        Ok(done)
    }

    /// Nova's thread before its first message.
    pub(crate) async fn start_novas_thread(&self, thread: &ThreadRecord) -> Result<bool> {
        let bound = match self.store.thread_profile(&thread.thread_id).await? {
            Some(profile) => {
                self.bind_profile_runtime(&thread.thread_id, &profile)
                    .await?
            }
            None => false,
        };
        if let Some(now) = self.store.thread(&thread.thread_id).await? {
            self.fix_novas_model(&now).await?;
        }
        Ok(bound)
    }

    /// Before the next message of Nova's thread, which no picker reaches: it
    /// goes where her model runs, its conversation with it. When that cannot
    /// run here now, it stays while what it is on works, and else goes to
    /// what stands in. Returns whether it moved.
    pub(crate) async fn follow_novas_model(&self, thread: &ThreadRecord) -> Result<bool> {
        if thread.is_running() {
            return Ok(false);
        }
        let Some((runtime, provider, model)) = self.novas_own_route(&thread.scope).await? else {
            let moved = self.keep_on_a_working_route(thread).await?;
            let now = self.store.thread(&thread.thread_id).await?;
            if let Some(now) = now
                && self.closes(&now.runtime_id)
            {
                self.fix_novas_model(&now).await?;
            }
            return Ok(moved);
        };
        if runtime == thread.runtime_id && provider == thread.provider && model == thread.model {
            return Ok(false);
        }
        let named = thread.provider.is_some() || thread.model.is_some();
        if runtime == thread.runtime_id && !named {
            // The same loop, now by name: nothing the chat should tell of.
            self.store
                .set_thread_route(
                    &thread.thread_id,
                    provider.as_deref(),
                    model.as_deref(),
                    None,
                )
                .await?;
            return Ok(true);
        }
        if runtime != thread.runtime_id {
            self.runtime(&runtime)?.adopt_thread(thread).await?;
        }
        self.switch_in_place(thread, runtime, provider, model)
            .await?;
        Ok(true)
    }
}

/// Whether `profile` is the one she runs in.
pub(crate) fn is_hers(profile: &ProfileId) -> bool {
    profile.as_str() == NOVA_PROFILE_ID
}
