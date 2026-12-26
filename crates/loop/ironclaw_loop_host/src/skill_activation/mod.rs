//! Skill activation, selection, context and execution adapters.
//!
//! ## What lives here
//!
//! Loop-facing adapters over the crate's own skill-bundle vocabulary
//! (`skill_bundle_source`, `skill_bundle_context_source`, `skill_context`):
//! activation selection and its observer seam, the `ironclaw.skill.activate`
//! capability, the bundle asset reader, and the scoped handles granted to
//! bundled skill-context implementations. Concrete tool behavior stays in the
//! userland implementation crates below.

mod activation;
mod assets;
mod bundle_staging;
mod composed_context;
mod error;
mod execution;
mod execution_plan;
mod setup_markers;
mod skill_activation_capability;
mod skills;
mod usage;

pub use activation::{
    DEFAULT_MAX_ACTIVE_SKILLS, DEFAULT_MAX_SKILL_CONTEXT_TOKENS, SelectableSkillContextSource,
    SkillActivationMode, SkillActivationObservedEvent, SkillActivationObserver,
    SkillActivationPlan, SkillActivationRequest, SkillActivationSelection,
    SkillActivationSelectionError, SkillActivationSelectionMode, SkillActivationSelectorConfig,
    SkillInjectionMode,
};
pub use assets::{SkillBundleAsset, SkillBundleAssetReadError, SkillBundleAssetReader};
pub use bundle_staging::{SkillBundleStager, StagedBundleFile, WorkspaceSkillBundleStager};
pub use composed_context::{
    FilesystemSkillContext, FilesystemSkillContextInput, SkillSelectorEnvError,
    filesystem_skill_context, skill_activation_selector_config, skill_selector_env,
};
pub use error::FirstPartySkillsExtensionError;
pub use execution::{SkillExecutionAdapter, SkillExecutionAdapterError, SkillExecutionPlan};
pub use execution_plan::{
    RebornSkillActivation, RebornSkillActivationMode, RebornSkillActivationSource,
    RebornSkillAsset, RebornSkillBundle, RebornSkillExecutionPlan,
};
pub use skill_activation_capability::{SKILL_ACTIVATE_CAPABILITY_ID, skill_activation_capability};
pub use skills::{
    FirstPartySelectableSkillsRuntime, FirstPartySkillsExtension, FirstPartySkillsExtensionHandles,
};
