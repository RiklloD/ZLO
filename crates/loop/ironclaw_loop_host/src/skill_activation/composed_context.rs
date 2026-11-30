//! The standalone filesystem skill context a Reborn runtime assembles, and its
//! env-driven selector configuration (`IRONCLAW_REBORN_SKILL_INJECTION` /
//! `_ACTIVATION`).
//!
//! Moved out of `ironclaw_composition` (`runtime/skill_context.rs`): the
//! selector policy and the source recipe are skill-activation behavior, so they
//! live with the activation machinery. Composition supplies the handles.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use ironclaw_filesystem::{RootFilesystem, ScopedFilesystem};
use ironclaw_host_api::ids::TenantId;
use ironclaw_skills::activation_strategy::ActivationStrategy;
use thiserror::Error;

use crate::{FilesystemSkillBundleSource, HostSkillContextSource};

use super::{
    FirstPartySkillsExtension, FirstPartySkillsExtensionError, FirstPartySkillsExtensionHandles,
    SelectableSkillContextSource, SkillActivationSelectorConfig, SkillExecutionAdapter,
    SkillInjectionMode,
};

/// A skill selector env switch held a value the runtime refuses to guess at.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{reason}")]
pub struct SkillSelectorEnvError {
    reason: String,
}

impl SkillSelectorEnvError {
    fn new(reason: String) -> Self {
        Self { reason }
    }
}

const MAX_SKILL_CONTEXT_TOKENS: usize = 6000;

const SKILL_INJECTION_MODE_ENV_KEY: &str = "IRONCLAW_REBORN_SKILL_INJECTION";

/// Binding for the `skill.activation.v1` profile.
const SKILL_ACTIVATION_ENV_KEY: &str = "IRONCLAW_REBORN_SKILL_ACTIVATION";

/// Default stays `CriteriaOnly` — behavior-preserving.
///
/// `name_and_description` is the opt-in (`IRONCLAW_REBORN_SKILL_ACTIVATION=name_and_description`):
/// a skill matches on name and description, not only `activation.keywords`/`tags`/`patterns`. On
/// nearai/benchmarks#287, 0 of 30 agent-authored skills carried an `activation` block, so under
/// criteria scoring they never auto-activate.
///
/// A floor-score strategy (`always_available`) was tried and REMOVED: listing membership is decided
/// by visibility, not selection, so the floor only reordered a listing the model already saw.
pub(super) const DEFAULT_SKILL_ACTIVATION: ActivationStrategy = ActivationStrategy::CriteriaOnly;

/// Default skill-injection mode. `Listing` shows a one-line menu and loads a body only on `$name`
/// or `builtin.skill_activate`; `Full` injects scored bodies.
///
/// On the 31-task subset in nearai/benchmarks#287 (`deepseek-v4-flash`), `Listing` leaves skills
/// nearly inert -- `skill_list` called in 30/30 runs, `skill_activate` in 3/30, a body read in
/// 0/30 -- and scores 79.8% against 78.5% for no skills at all, where `Full` scores 85.6%.
///
/// **Left at `Listing` anyway**: three `local_dev_*` tests drive a mock expecting the listing
/// candidate and HANG under `Full`, so flipping the product default needs those updated first. Opt
/// in with `IRONCLAW_REBORN_SKILL_INJECTION=full`.
pub(super) const DEFAULT_SKILL_INJECTION_MODE: SkillInjectionMode = SkillInjectionMode::Listing;

/// Build the [`SkillActivationSelectorConfig`] the standalone filesystem skill
/// context uses. A separate seam so the propagation of every input is covered
/// by a unit test: an accidental `..SkillActivationSelectorConfig::default()`
/// regression would otherwise slip through the full runtime build silently.
pub fn skill_activation_selector_config(
    regex_skill_activation_enabled: bool,
    injection_mode: SkillInjectionMode,
    activation_strategy: ActivationStrategy,
    process_execution_available: bool,
) -> SkillActivationSelectorConfig {
    SkillActivationSelectorConfig {
        max_context_tokens: MAX_SKILL_CONTEXT_TOKENS,
        // `selection_mode` is deliberately NOT set here: it inherits
        // `SkillActivationSelectorConfig`'s default, `ExplicitOnly`.
        //
        // The model decides which skill applies. It sees every installed skill in
        // the one-line listing and calls `skill_activate` for the one it wants;
        // the host does not keyword-match on its behalf. A scoring function
        // guessing from the user's wording is strictly worse at this than the
        // model reading the same listing, and a wrong guess spends the skill
        // budget on the wrong body.
        //
        // Pinning `ExplicitAndCriteria` here previously made that default
        // unreachable on the Reborn path. `reborn_skill_selection_is_model_decided`
        // fails if it is re-pinned. Criteria selection is still available to
        // callers that opt in via `set_selection_mode`, and explicit `$name` /
        // `/name` mentions force-activate under either mode.
        regex_activation_enabled: regex_skill_activation_enabled,
        injection_mode,
        activation_strategy,
        process_execution_available,
        ..SkillActivationSelectorConfig::default()
    }
}

/// The selector settings read from the process environment, failing closed on
/// an unknown or unreadable value.
pub fn skill_selector_env()
-> Result<(SkillInjectionMode, ActivationStrategy), SkillSelectorEnvError> {
    Ok((
        skill_injection_mode_from_env_value(std::env::var(SKILL_INJECTION_MODE_ENV_KEY))?,
        skill_activation_from_env_value(std::env::var(SKILL_ACTIVATION_ENV_KEY))?,
    ))
}

/// The injection decision, split from the lookup so every branch is testable.
/// `remove_var` is not an option: tests run in-process and in parallel, so
/// unsetting the key races every other test reading it.
pub(super) fn skill_injection_mode_from_env_value(
    value: Result<String, std::env::VarError>,
) -> Result<SkillInjectionMode, SkillSelectorEnvError> {
    match value {
        Ok(value) => skill_injection_mode_from(&value),
        Err(std::env::VarError::NotPresent) => Ok(DEFAULT_SKILL_INJECTION_MODE),
        Err(error) => Err(SkillSelectorEnvError::new(format!(
            "could not read {SKILL_INJECTION_MODE_ENV_KEY}: {error}"
        ))),
    }
}

fn skill_activation_from_env_value(
    value: Result<String, std::env::VarError>,
) -> Result<ActivationStrategy, SkillSelectorEnvError> {
    match value {
        Ok(value) => ActivationStrategy::parse(&value).map_err(|error| {
            SkillSelectorEnvError::new(format!("{SKILL_ACTIVATION_ENV_KEY}: {error}"))
        }),
        Err(std::env::VarError::NotPresent) => Ok(DEFAULT_SKILL_ACTIVATION),
        Err(error) => Err(SkillSelectorEnvError::new(format!(
            "could not read {SKILL_ACTIVATION_ENV_KEY}: {error}"
        ))),
    }
}

pub(super) fn skill_injection_mode_from(
    value: &str,
) -> Result<SkillInjectionMode, SkillSelectorEnvError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "listing" => Ok(SkillInjectionMode::Listing),
        "full" => Ok(SkillInjectionMode::Full),
        other => Err(SkillSelectorEnvError::new(format!(
            "{SKILL_INJECTION_MODE_ENV_KEY} must be \"listing\" or \"full\", got {other:?}"
        ))),
    }
}

/// The handles a standalone runtime lends its first-party skill context.
pub struct FilesystemSkillContextInput<F, W, S>
where
    F: RootFilesystem + 'static,
    W: RootFilesystem + 'static,
    S: RootFilesystem + 'static,
{
    pub skill_filesystem: Arc<ScopedFilesystem<F>>,
    pub tenant_id: TenantId,
    pub selector_config: SkillActivationSelectorConfig,
    /// Read-only: backs setup-marker reads.
    pub workspace_filesystem: Arc<ScopedFilesystem<W>>,
    /// READ-WRITE workspace handle for bundle staging. `None` (no writable
    /// workspace, hosted multi-tenant today): skills still activate, and a
    /// body that promises execution gets the "cannot execute processes" note
    /// instead of a staged path.
    pub staging_filesystem: Option<Arc<ScopedFilesystem<S>>>,
    pub auto_activate_flag: Arc<AtomicBool>,
    pub skill_usage: ironclaw_skills::usage::SharedSkillUsage,
}

/// The standalone skill context: the bundle source, the loop-facing context
/// source, and the activation/execution handles the WebUI hooks drive.
pub struct FilesystemSkillContext<F>
where
    F: RootFilesystem + 'static,
{
    pub bundle_source: Arc<FilesystemSkillBundleSource<F>>,
    pub source: Arc<dyn HostSkillContextSource>,
    pub activation_source: Arc<SelectableSkillContextSource<FilesystemSkillBundleSource<F>>>,
    pub execution_adapter: Arc<SkillExecutionAdapter<FilesystemSkillBundleSource<F>>>,
}

/// Assemble the standalone first-party skill context over the user and system
/// skill roots (no tenant-shared root).
pub fn filesystem_skill_context<F, W, S>(
    input: FilesystemSkillContextInput<F, W, S>,
) -> Result<FilesystemSkillContext<F>, FirstPartySkillsExtensionError>
where
    F: RootFilesystem + 'static,
    W: RootFilesystem + 'static,
    S: RootFilesystem + 'static,
{
    let extension = FirstPartySkillsExtension::new(
        input.skill_filesystem,
        FirstPartySkillsExtensionHandles::without_tenant_shared()?,
        input.tenant_id,
    )?;
    let selectable_skills = match input.staging_filesystem {
        Some(staging_filesystem) => extension.selectable_skill_runtime_with_staging(
            input.selector_config,
            input.workspace_filesystem,
            staging_filesystem,
            input.auto_activate_flag,
            input.skill_usage,
        ),
        None => extension.selectable_skill_runtime_with_setup_markers(
            input.selector_config,
            input.workspace_filesystem,
            input.auto_activate_flag,
            input.skill_usage,
        ),
    };
    Ok(FilesystemSkillContext {
        source: selectable_skills.host_skill_context_source(),
        activation_source: selectable_skills.activation_source(),
        execution_adapter: selectable_skills.execution_adapter(),
        bundle_source: extension.bundle_source(),
    })
}

#[cfg(test)]
#[path = "composed_context_tests.rs"]
mod tests;
