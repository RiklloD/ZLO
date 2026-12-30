//! A profile's engine. A profile names a default provider and model; when
//! that provider belongs to a registered runtime (a CLI driver), the
//! profile's threads and delegations run there instead of on IronClaw's loop.
//! Providers no runtime advertises (IronClaw's own LLM providers) keep the
//! IronClaw loop and pass the model as a per-turn hint.
//!
//! A thread on another runtime has no IronClaw transcript: the product
//! surface sends its user turns, Stop and timeline here.

use ironclaw_host_api::ids::ThreadId;
use serde_json::{Value, json};

use crate::delegation::Target;
use crate::engine::{CallContext, Engine, Result};
use crate::error::OrchestratorError;
use crate::model::*;
use crate::profiles::{ProfileOwner, ProfileRecord};
use crate::runtime::*;
use ironclaw_product_contracts::profiles::ProfileSettings;

/// What a user turn on an external-runtime thread did (t3code's delivery:
/// started / steered / queued / restarted).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "delivery", rename_all = "snake_case")]
pub enum UserTurn {
    /// The thread was idle (or its turn had just ended): a new turn runs
    /// this message.
    Started { run_id: Option<String> },
    /// The runtime stopped the running turn and started over with it.
    Restarted { run_id: Option<String> },
    /// The message is part of the running turn. `steer_id` keys its read
    /// state in the steer ledger. `waiting_for_turn`: the turn could not
    /// take input yet, so the message waits in the queue (`queued_id`) and
    /// is steered once the turn is ready, or runs next if the turn ends.
    Steered {
        active_run_id: Option<String>,
        steer_id: Option<SteerId>,
        waiting_for_turn: bool,
        queued_id: Option<QueueItemId>,
    },
    /// The message waits in the thread's queue (`queued_id`). `steerable`
    /// is false when the runtime cannot take input mid-turn at all.
    Queued {
        active_run_id: Option<String>,
        steerable: bool,
        queued_id: QueueItemId,
    },
}

impl Engine {
    /// The provider `settings` default to when a runtime here advertises it
    /// but it is not signed in on this computer (a profile synced from a
    /// computer that is). `None` when it is ready, or no runtime knows it.
    pub async fn signed_out_provider(
        &self,
        settings: &ProfileSettings,
        scope: &ThreadScope,
    ) -> Option<String> {
        let provider = settings
            .default_provider
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())?;
        self.catalog(scope)
            .await
            .into_iter()
            .any(|(_, p)| p.provider == provider && !p.authenticated)
            .then(|| provider.to_string())
    }

    /// `(runtime, provider, model)` for a profile's defaults. `None` when the
    /// profile names no provider, one no runtime advertises, or one not
    /// signed in on this computer: its threads (scheduled runs too) then
    /// take this computer's own default instead of failing.
    pub async fn profile_route(
        &self,
        profile: &ProfileRecord,
        scope: &ThreadScope,
    ) -> Result<Option<(RuntimeId, Option<String>, Option<String>)>> {
        let settings = &profile.settings;
        let Some(provider) = settings
            .default_provider
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        else {
            return Ok(None);
        };
        let catalog = self.catalog(scope).await;
        let Some((rt, p)) = catalog.into_iter().find(|(_, p)| p.provider == provider) else {
            return Ok(None);
        };
        if !p.authenticated {
            tracing::debug!(
                profile = %profile.profile_id,
                %provider,
                "profile provider not signed in here: using this computer's default"
            );
            return Ok(None);
        }
        let wanted = settings
            .default_model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty());
        let model = match wanted {
            Some(m) if p.models.is_empty() || p.models.iter().any(|x| x == m) => {
                Some(m.to_string())
            }
            _ => p.models.first().cloned(),
        };
        Ok(Some((rt, Some(p.provider), model)))
    }

    /// The provider and model the person means by `said` ("opus 5.6",
    /// "codex"), among what they can pick here. A provider alone keeps its
    /// own default model.
    pub async fn named_model(
        &self,
        scope: &ThreadScope,
        said: &str,
    ) -> Result<(String, Option<String>)> {
        fn words(text: &str) -> Vec<String> {
            text.to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .map(str::to_string)
                .collect()
        }
        let wanted = words(said);
        let catalog = self.routable_catalog(scope).await?;
        let mut exact = Vec::new();
        let mut providers = Vec::new();
        let mut models = Vec::new();
        for (_, p) in &catalog {
            let own = words(&format!("{} {}", p.name, p.provider));
            if !wanted.is_empty() && wanted.iter().all(|w| own.contains(w)) {
                providers.push((p.provider.clone(), None));
            }
            for model in &p.models {
                let found = (p.provider.clone(), Some(model.clone()));
                let mut all = own.clone();
                all.extend(words(model));
                if model.eq_ignore_ascii_case(said)
                    || format!("{}/{model}", p.provider).eq_ignore_ascii_case(said)
                {
                    exact.push(found);
                } else if !wanted.is_empty() && wanted.iter().all(|w| all.contains(w)) {
                    models.push(found);
                }
            }
        }
        let mut hits = [exact, providers, models]
            .into_iter()
            .find(|hits| !hits.is_empty())
            .unwrap_or_default();
        if hits.len() == 1 {
            return Ok(hits.remove(0));
        }
        let shown = |(provider, model): &(String, Option<String>)| match model {
            Some(model) => format!("{provider}/{model}"),
            None => provider.clone(),
        };
        let (code, why, among) = if hits.is_empty() {
            let all = catalog.iter().map(|(_, p)| p.provider.clone()).collect();
            (
                "unknown_model",
                "Nothing here is called that. There is",
                all,
            )
        } else {
            let hits: Vec<String> = hits.iter().map(shown).collect();
            ("ambiguous", "That could be any of", hits)
        };
        let among: Vec<String> = among.into_iter().take(12).collect();
        Err(OrchestratorError::request(
            code,
            format!("{why}: {}.", among.join(", ")),
        ))
    }

    /// Reject defaults no runtime offers, so a saved profile never falls
    /// back to another model without a word. An empty catalog (no runtime
    /// answered) checks nothing, and neither does a save that leaves the
    /// defaults of `profile_id` as they are: they may name an account only a
    /// linked computer has, which is no reason to refuse a new soul here.
    pub async fn check_profile_defaults(
        &self,
        profile_id: &ProfileId,
        settings: &ProfileSettings,
        scope: &ThreadScope,
    ) -> Result<()> {
        let owner = ProfileOwner::from(scope);
        let kept = self.store.profile(&owner, profile_id, false).await?;
        if kept.is_some_and(|p| {
            p.settings.default_provider == settings.default_provider
                && p.settings.default_model == settings.default_model
        }) {
            return Ok(());
        }
        let Some(provider) = settings
            .default_provider
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        else {
            return Ok(());
        };
        let catalog = self.catalog(scope).await;
        if catalog.is_empty() {
            return Ok(());
        }
        let Some((_, p)) = catalog.iter().find(|(_, p)| p.provider == provider) else {
            return Err(OrchestratorError::request(
                "unknown_provider",
                format!("ZLO has no provider '{provider}'."),
            ));
        };
        match settings.default_model.as_deref().map(str::trim) {
            Some(m)
                if !m.is_empty() && !p.models.is_empty() && !p.models.iter().any(|x| x == m) =>
            {
                Err(OrchestratorError::request(
                    "unknown_model",
                    format!("Provider '{provider}' has no model '{m}'."),
                ))
            }
            _ => Ok(()),
        }
    }

    /// Put a new thread on its own profile's default route — the profile it
    /// was created in, else the person's default profile — exactly as the
    /// new-thread screen shows it. Plain and profile thread creation call
    /// this (and a message to a thread that never got it), so a thread
    /// created without a route never reaches IronClaw's loop carrying a
    /// provider that lives on another runtime. A thread that already has a
    /// provider or model (picked, or bound before) keeps it, so a replayed
    /// create never undoes a pick; Nova's, which no picker reaches, follows
    /// the model she was given (`crate::nova_model`). Returns whether the route changed.
    pub async fn bind_thread_profile_route(&self, thread_id: &ThreadId) -> Result<bool> {
        let Some(thread) = self.store.thread(thread_id).await? else {
            return Ok(false);
        };
        if thread.host_tools_only() && (thread.provider.is_some() || !is_fresh(&thread)) {
            return self.follow_novas_model(&thread).await;
        }
        if thread.host_tools_only() {
            return self.start_novas_thread(&thread).await;
        }
        if thread.provider.is_some() || thread.model.is_some() {
            return Ok(false);
        }
        match self.store.thread_profile(thread_id).await? {
            Some(profile) => self.bind_profile_runtime(thread_id, &profile).await,
            None => Ok(false),
        }
    }

    /// Put a new, idle thread on its profile's provider and model (or the
    /// one standing in for them, [`Self::starting_route`]), moving it to that
    /// runtime when it lives elsewhere. A thread that has already run a turn
    /// keeps its route. Returns whether the route changed.
    pub async fn bind_profile_runtime(
        &self,
        thread_id: &ThreadId,
        profile: &ProfileRecord,
    ) -> Result<bool> {
        let Some(thread) = self.store.thread(thread_id).await? else {
            return Ok(false);
        };
        if thread.turn_started_at.is_some() || thread.is_running() {
            return Ok(false);
        }
        let Some((runtime_id, provider, model)) = self.starting_route(profile, &thread).await?
        else {
            return Ok(false);
        };
        // IronClaw's loop serves several providers: without the pin the
        // thread would run on the loop's own default model.
        if runtime_id == thread.runtime_id {
            self.store
                .set_thread_route(thread_id, provider.as_deref(), model.as_deref(), None)
                .await?;
            return Ok(true);
        }
        let runtime = self.runtime(&runtime_id)?;
        // As in `switch_route`: the target may not know this thread's id.
        runtime.adopt_thread(&thread).await?;
        // IronClaw's loop keys turns by the thread's own id (adopted just
        // now); a new thread there would only be an empty one beside it.
        let (provider, model, session) = if runtime_id == self.default_runtime {
            (provider, model, None)
        } else {
            let created = runtime
                .create_thread(CreateThread {
                    scope: thread.scope.clone(),
                    title: thread.title.clone(),
                    provider: provider.clone(),
                    model: model.clone(),
                    idempotency_key: format!("profile-bind:{thread_id}"),
                })
                .await?;
            (
                created.provider.or(provider),
                created.model.or(model),
                created.native_session_id,
            )
        };
        self.store
            .set_thread_runtime(
                thread_id,
                &runtime_id,
                provider.as_deref(),
                model.as_deref(),
                session.as_deref(),
            )
            .await?;
        Ok(true)
    }

    /// The thread, when it runs on a runtime other than IronClaw's loop.
    pub async fn external_thread(&self, thread_id: &ThreadId) -> Result<Option<ThreadRecord>> {
        Ok(self
            .store
            .thread(thread_id)
            .await?
            .filter(|t| t.runtime_id != self.default_runtime))
    }

    /// Stop on an external-runtime thread: the usual Stop (hold, cancel the
    /// subtree) plus cancelling the thread's own turn, which IronClaw's run
    /// cancel cannot reach.
    pub async fn user_stop_external(&self, thread: &ThreadRecord) -> Result<()> {
        self.on_user_stop(&thread.thread_id).await?;
        // Idle threads too: a runtime may run background work for them (the
        // Claude driver's idle compaction). Cancel is a no-op otherwise.
        if let Some(current) = self.store.thread(&thread.thread_id).await? {
            self.runtime(&current.runtime_id)?
                .cancel(&current, "user stop")
                .await?;
        }
        Ok(())
    }

    /// Before an external-runtime thread is deleted: end anything its
    /// runtime still runs for it, idle or not.
    pub async fn forget_external(&self, thread: &ThreadRecord) -> Result<()> {
        self.runtime(&thread.runtime_id)?
            .cancel(thread, "thread deleted")
            .await?;
        Ok(())
    }

    /// The whole transcript of an external-runtime thread, from its runtime:
    /// not capped, so a row's position (and the timeline id derived from
    /// it) never shifts as the thread grows. Carried context is stripped.
    pub async fn external_history(&self, thread: &ThreadRecord) -> Result<Vec<HistoryMessage>> {
        let mut messages = self
            .runtime(&thread.runtime_id)?
            .history(thread, usize::MAX)
            .await?;
        crate::handoff::strip_carried_context(&mut messages);
        Ok(messages)
    }

    /// The thread's route and every provider it could switch to.
    pub async fn route_view(&self, thread: &ThreadRecord) -> Result<Value> {
        let mut view = self.providers_view(&thread.scope).await?;
        view["threadId"] = json!(thread.thread_id.as_str());
        view["runtime"] = json!(thread.runtime_id.as_str());
        view["provider"] = json!(thread.provider);
        view["model"] = json!(thread.model);
        view["effort"] = json!(self.store.thread_effort(&thread.thread_id).await?);
        view["fresh"] = json!(is_fresh(thread));
        if let Some(note) = self.signed_out_note(thread).await? {
            view["note"] = json!(note);
        }
        Ok(view)
    }

    /// What the person sees when the thread's profile wants a provider not
    /// signed in on this computer, so the thread runs on another route:
    /// `Using <route>; <provider> is not signed in on this computer.`
    pub async fn signed_out_note(&self, thread: &ThreadRecord) -> Result<Option<String>> {
        let Some(profile) = self.store.thread_profile(&thread.thread_id).await? else {
            return Ok(None);
        };
        let Some(wanted) = self
            .signed_out_provider(&profile.settings, &thread.scope)
            .await
        else {
            return Ok(None);
        };
        if thread.provider.as_deref() == Some(wanted.as_str()) {
            return Ok(None);
        }
        let using = thread
            .model
            .as_deref()
            .or(thread.provider.as_deref())
            .unwrap_or("this computer's default");
        Ok(Some(format!(
            "Using {using}; {wanted} is not signed in on this computer."
        )))
    }

    /// Every provider a thread of this scope can run on, and the user's
    /// model-picker preferences: `{providers, picker}`. Needs no thread.
    pub async fn providers_view(&self, scope: &ThreadScope) -> Result<Value> {
        let settings = self.store.settings().await?;
        let providers: Vec<Value> = self
            .catalog(scope)
            .await
            .into_iter()
            .map(|(rt, p)| {
                // A thread on this provider can start in its own worktree.
                let worktrees = self
                    .runtime(&rt)
                    .is_ok_and(|runtime| runtime.supports_work_dir());
                json!({
                    "provider": p.provider, "name": p.name, "runtime": rt.as_str(),
                    "authenticated": p.authenticated, "models": p.models,
                    "efforts": p.efforts, "modelEfforts": p.model_efforts,
                    "brand": p.brand, "launch": p.launch, "worktrees": worktrees,
                    // Removed in Settings → Providers: no agent may use it.
                    "removed": settings.model_picker.hides(&p.provider),
                })
            })
            .collect();
        Ok(json!({
            "providers": providers,
            "picker": settings.model_picker,
            "idleCompact": settings.idle_compact_claude,
            "ownWorktrees": settings.own_worktrees,
        }))
    }

    /// Run a runtime-native operation (review, revert, compact) on `thread`.
    /// A running thread answers `Busy` without asking the runtime: those
    /// operations need the session to themselves. A review runs as a turn
    /// the runtime reports like any other.
    pub async fn thread_action(
        &self,
        thread: &ThreadRecord,
        action: ironclaw_product_contracts::orchestration::ThreadAction,
    ) -> Result<ironclaw_product_contracts::orchestration::ThreadActionOutcome> {
        use ironclaw_product_contracts::orchestration::ThreadActionOutcome;
        self.refuse_moved(&thread.thread_id).await?;
        let current = self.store.thread(&thread.thread_id).await?;
        // Its program is being replaced (a CLI update): nothing starts it.
        if current.as_ref().unwrap_or(thread).is_running() || self.runtime_held(&thread.runtime_id)
        {
            return Ok(ThreadActionOutcome::Busy);
        }
        tracing::debug!(thread = %thread.thread_id, action = action.label(), "thread action");
        Ok(self
            .runtime(&thread.runtime_id)?
            .thread_action(thread, action)
            .await?)
    }

    /// Turn idle compaction of Claude CLI threads on or off (engine-wide).
    pub async fn set_idle_compact(&self, enabled: bool) -> Result<Value> {
        let settings = self
            .store
            .set_settings(&json!({ "idle_compact_claude": enabled }))
            .await?;
        Ok(json!({ "ok": true, "idleCompact": settings.idle_compact_claude }))
    }

    /// Whether new projects in a git repository start in their own worktree
    /// (engine-wide).
    pub async fn set_own_worktrees(&self, enabled: bool) -> Result<Value> {
        let settings = self
            .store
            .set_settings(&json!({ "own_worktrees": enabled }))
            .await?;
        Ok(json!({ "ok": true, "ownWorktrees": settings.own_worktrees }))
    }

    /// Replace the model picker's preferences (the whole document).
    pub async fn set_model_picker(&self, picker: Value) -> Result<Value> {
        let prefs: crate::model::ModelPickerPrefs = serde_json::from_value(picker)
            .map_err(|e| OrchestratorError::invalid(format!("invalid picker: {e}")))?;
        let prefs = prefs.validated().map_err(OrchestratorError::invalid)?;
        let settings = self
            .store
            .set_settings(&json!({ "model_picker": prefs }))
            .await?;
        Ok(json!({ "ok": true, "picker": settings.model_picker }))
    }

    /// Switch the provider/model and reasoning effort of a thread's next
    /// turns. An effort alone (`default` clears it) changes nothing else; a
    /// switch keeps only the effort it carries.
    pub async fn set_route(&self, thread: &ThreadRecord, target: &Target) -> Result<Value> {
        let pick = crate::delegation::EffortPick::of(target);
        if target.reasoning_effort.is_some() && target.provider.is_none() && target.model.is_none()
        {
            let effort = pick.or_route(None);
            self.store
                .set_thread_effort(&thread.thread_id, effort.as_deref())
                .await?;
            return Ok(json!({
                "ok": true, "threadId": thread.thread_id.as_str(), "moved": "in_place",
                "forkThreadId": null, "provider": thread.provider, "model": thread.model,
                "effort": effort,
            }));
        }
        let (mut out, route_effort) = self.switch_route(thread, target).await?;
        // A `<model>-<level>` id carries its level when none is explicit;
        // `default` clears even that.
        let effort = pick.or_route(route_effort);
        if out["ok"] == json!(true) {
            // Hers is a setting: one picked on her chat is that setting.
            if thread.host_tools_only()
                && let Some(now) = self.store.thread(&thread.thread_id).await?
            {
                self.take_novas_model_from(&now).await?;
            }
            self.store
                .set_thread_effort(&thread.thread_id, effort.as_deref())
                .await?;
            out["effort"] = json!(effort);
        }
        Ok(out)
    }

    /// Switch the provider/model of a thread's next turns. An unused thread
    /// moves to the new runtime; a thread with history stays the same thread
    /// and opens a new segment (`crate::segments`), whose first turn carries
    /// a context handoff when the runtime changed.
    /// Model `default` clears the pick (IronClaw's loop then uses the
    /// profile's model).
    async fn switch_route(
        &self,
        thread: &ThreadRecord,
        target: &Target,
    ) -> Result<(Value, Option<String>)> {
        if thread.is_running() {
            return Err(OrchestratorError::request(
                "thread_busy",
                "Stop or wait for the running turn before switching model.",
            ));
        }
        let ctx = CallContext {
            thread_id: thread.thread_id.clone(),
            scope: thread.scope.clone(),
            provider: thread.provider.clone(),
            model: thread.model.clone(),
            run_id: None,
            unattended: false,
        };
        let wants_default = target.model.as_deref().map(str::trim) == Some("default");
        // "Default" exists only on IronClaw's loop.
        let (runtime_id, provider, model, route_effort) = if wants_default {
            if let Some(provider) = target.provider.as_deref() {
                self.refuse_removed(provider.trim()).await?;
            }
            (
                self.default_runtime.clone(),
                target.provider.clone(),
                None,
                None,
            )
        } else {
            let probe = Target {
                model: target.model.clone().filter(|_| !wants_default),
                ..target.clone()
            };
            let route = self
                .resolve_target(&probe, &ctx, &thread.runtime_id)
                .await?;
            (route.runtime, route.provider, route.model, route.effort)
        };
        self.refuse_open_tools(thread, &runtime_id)?;
        // A thread in a worktree stays on runtimes that run turns there.
        if self.thread_work_dir(&thread.thread_id).await?.is_some() {
            let runtime = self.runtime(&runtime_id)?;
            if !runtime.supports_work_dir() {
                return Err(crate::worktree::runtime_refused(runtime.as_ref()));
            }
        }
        // A thread born on another runtime (a CLI's thread, a delegated
        // child) may be unknown to the target under its id: IronClaw's loop
        // has no conversation for it, so its history read and first turn
        // would answer `thread_not_found`. Make it known before moving in.
        if runtime_id != thread.runtime_id {
            self.runtime(&runtime_id)?.adopt_thread(thread).await?;
        }
        let id = &thread.thread_id;
        let done =
            |moved: &str, fork: Option<&str>, provider: Option<&str>, model: Option<&str>| {
                json!({
                    "ok": true, "threadId": id.as_str(), "moved": moved,
                    "forkThreadId": fork, "provider": provider, "model": model,
                })
            };
        // A thread with history keeps its id: the switch opens a segment.
        if !is_fresh(thread) {
            return Ok((
                self.switch_in_place(thread, runtime_id, provider, model)
                    .await?,
                route_effort,
            ));
        }
        if runtime_id == thread.runtime_id {
            self.store
                .set_thread_runtime(
                    id,
                    &runtime_id,
                    provider.as_deref(),
                    model.as_deref(),
                    thread.native_session_id.as_deref(),
                )
                .await?;
            return Ok((
                done("in_place", None, provider.as_deref(), model.as_deref()),
                route_effort,
            ));
        }
        let (provider, model, session) = if runtime_id == self.default_runtime {
            (provider, model, None)
        } else {
            let created = self
                .runtime(&runtime_id)?
                .create_thread(CreateThread {
                    scope: thread.scope.clone(),
                    title: thread.title.clone(),
                    provider: provider.clone(),
                    model: model.clone(),
                    idempotency_key: format!("route:{id}:{runtime_id}"),
                })
                .await?;
            (
                created.provider.or(provider),
                created.model.or(model),
                created.native_session_id,
            )
        };
        self.store
            .set_thread_runtime(
                id,
                &runtime_id,
                provider.as_deref(),
                model.as_deref(),
                session.as_deref(),
            )
            .await?;
        Ok((
            done("rebound", None, provider.as_deref(), model.as_deref()),
            route_effort,
        ))
    }
}

/// No user turn has reached the thread yet.
fn is_fresh(thread: &ThreadRecord) -> bool {
    thread.last_user_at.is_none() && thread.turn_started_at.is_none()
}
