//! The identity source a runtime without a local storage root uses: no
//! `SYSTEM.md` candidates.

use ironclaw_loop_contracts::{LoopRunContext, PromptMode};
use ironclaw_loop_host::{
    HostIdentityContextBuildError, HostIdentityContextCandidate, HostIdentityContextSource,
};

#[derive(Default)]
pub(super) struct EmptyIdentityContextSource;

#[async_trait::async_trait]
impl HostIdentityContextSource for EmptyIdentityContextSource {
    async fn load_identity_candidates(
        &self,
        _run_context: &LoopRunContext,
        _mode: PromptMode,
    ) -> Result<Vec<HostIdentityContextCandidate>, HostIdentityContextBuildError> {
        Ok(Vec::new())
    }
}
