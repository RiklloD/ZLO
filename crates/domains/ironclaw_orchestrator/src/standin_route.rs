//! A route that can run here, for a thread whose own cannot.
//!
//! A profile that names no provider (or one not signed in on this computer)
//! starts its threads on IronClaw's loop, on the provider that loop is set
//! to. When that one is signed out too, the first message could only fail:
//! the thread starts on what the person's default profile runs on instead,
//! else on any provider signed in here.

use ironclaw_product_contracts::profiles::DEFAULT_PROFILE_ID;

use crate::engine::{Engine, Result};
use crate::error::OrchestratorError;
use crate::model::*;
use crate::profiles::{ProfileOwner, ProfileRecord};
use crate::runtime::CatalogProvider;

/// `(runtime, provider, model)`.
pub(crate) type StartRoute = (RuntimeId, Option<String>, Option<String>);

impl Engine {
    /// Where a new `thread` of `profile` starts. `None`: on this computer's
    /// default, IronClaw's loop on its own provider.
    pub(crate) async fn starting_route(
        &self,
        profile: &ProfileRecord,
        thread: &ThreadRecord,
    ) -> Result<Option<StartRoute>> {
        let scope = &thread.scope;
        if crate::nova_model::is_hers(&profile.profile_id)
            && let Some(route) = self.novas_own_route(scope).await?
        {
            return Ok(Some(route));
        }
        if let Some(route) = self.profile_route(profile, scope).await?
            && self.may_run(thread, &route.0)
        {
            return Ok(Some(route));
        }
        let catalog = self.catalog(scope).await;
        if !signed_out(&catalog, &self.default_runtime) {
            return Ok(None);
        }
        let picker = self.store.settings().await?.model_picker;
        let everyday = ProfileId::new(DEFAULT_PROFILE_ID)?;
        if profile.profile_id != everyday
            && let Some(everyday) = self
                .store
                .profile(&ProfileOwner::from(scope), &everyday, false)
                .await?
            && let Some(route) = self.profile_route(&everyday, scope).await?
            && self.may_run(thread, &route.0)
            && !route.1.as_deref().is_some_and(|p| picker.hides(p))
        {
            return Ok(Some(route));
        }
        Ok(catalog
            .into_iter()
            .find(|(rt, p)| {
                p.authenticated && !picker.hides(&p.provider) && self.may_run(thread, rt)
            })
            .map(|(rt, p)| {
                let model = p.models.first().cloned();
                (rt, Some(p.provider), model)
            }))
    }

    /// Before the next message of a thread no model picker reaches (Nova's):
    /// when what it runs on is gone, signed out here or removed in Settings,
    /// it moves to a route that works, its conversation with it. Returns whether it moved.
    pub(crate) async fn keep_on_a_working_route(&self, thread: &ThreadRecord) -> Result<bool> {
        if thread.is_running() {
            return Ok(false);
        }
        let on = thread
            .provider
            .as_deref()
            .unwrap_or(self.default_runtime.as_str());
        let works = self.may_run(thread, &thread.runtime_id)
            && !self.store.settings().await?.model_picker.hides(on)
            && self
                .catalog(&thread.scope)
                .await
                .iter()
                .any(|(rt, p)| *rt == thread.runtime_id && p.provider == on && p.authenticated);
        if works {
            return Ok(false);
        }
        let Some(profile) = self.store.thread_profile(&thread.thread_id).await? else {
            return Ok(false);
        };
        let (runtime_id, provider, model) = self
            .starting_route(&profile, thread)
            .await?
            .unwrap_or_else(|| (self.default_runtime.clone(), None, None));
        if runtime_id == thread.runtime_id && provider == thread.provider {
            return Ok(false);
        }
        if runtime_id != thread.runtime_id {
            self.runtime(&runtime_id)?.adopt_thread(thread).await?;
        }
        self.switch_in_place(thread, runtime_id, provider, model)
            .await?;
        Ok(true)
    }

    /// Refuse to put `thread` on, or start it on, a `runtime` that cannot hold
    /// its agent to the tools it may have.
    pub(crate) fn refuse_open_tools(
        &self,
        thread: &ThreadRecord,
        runtime: &RuntimeId,
    ) -> Result<()> {
        if thread.host_tools_only() && !self.runtime(runtime)?.runs_host_tools_only() {
            return Err(OrchestratorError::request(
                "tools_not_closed",
                "This thread's agent may only use ZLO's own tools, and the program it is set to \
                 cannot be held to that.",
            ));
        }
        Ok(())
    }

    /// `runtime` is here and can hold `thread`'s agent to the tools it may
    /// have.
    fn may_run(&self, thread: &ThreadRecord, runtime: &RuntimeId) -> bool {
        self.runtime(runtime)
            .is_ok_and(|rt| !thread.host_tools_only() || rt.runs_host_tools_only())
    }
}

/// The provider `runtime` runs on by itself is not signed in on this
/// computer. A runtime that names none cannot tell, so it is not.
pub(crate) fn signed_out(catalog: &[(RuntimeId, CatalogProvider)], runtime: &RuntimeId) -> bool {
    catalog
        .iter()
        .any(|(rt, p)| rt == runtime && p.provider == runtime.as_str() && !p.authenticated)
}
