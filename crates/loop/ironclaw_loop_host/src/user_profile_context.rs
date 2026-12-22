//! Host source for the per-user agent-context profile, read at loop start.
//!
//! Mirrors `HostIdentityContextSource`: the trait lives here so the loop driver
//! depends only on a neutral port, while the concrete implementation (which
//! reads `context/profile.json` from the memory backend) lives in
//! `ironclaw_host_runtime`, keeping `ironclaw_memory` out of `ironclaw_turn_runner`.

use std::sync::Arc;

use async_trait::async_trait;
use chrono_tz::Tz;
use ironclaw_loop_contracts::{LoopRunContext, UserProfileContext};

/// Resolves the per-user agent-context profile for a run. Returns the validated
/// `UserProfileContext` (timezone/locale/location), or `None` when no profile is
/// set or it cannot be resolved. Implementations must never fabricate values
/// (e.g. a guessed timezone) — fail to `None` instead.
#[async_trait]
pub trait HostUserProfileSource: Send + Sync {
    async fn resolve_user_profile(
        &self,
        run_context: &LoopRunContext,
    ) -> Option<UserProfileContext>;
}

/// Default no-op source: always `None`. Used when no profile source is wired.
#[derive(Debug, Default, Clone)]
pub struct EmptyUserProfileSource;

#[async_trait]
impl HostUserProfileSource for EmptyUserProfileSource {
    async fn resolve_user_profile(
        &self,
        _run_context: &LoopRunContext,
    ) -> Option<UserProfileContext> {
        None
    }
}

/// The profile of the person whose own computer this backend runs on: where
/// they have saved no timezone, theirs is the computer's. Never for a hosted
/// backend, whose clock says nothing about where its people are.
pub struct OwnComputerProfileSource {
    inner: Arc<dyn HostUserProfileSource>,
    /// Read at each start: a laptop travels.
    zone: fn() -> Option<Tz>,
}

impl OwnComputerProfileSource {
    pub fn new(inner: Arc<dyn HostUserProfileSource>) -> Self {
        Self {
            inner,
            zone: computers_zone,
        }
    }
}

fn computers_zone() -> Option<Tz> {
    let name = iana_time_zone::get_timezone()
        .inspect_err(|error| tracing::debug!(%error, "this computer names no timezone"))
        .ok()?;
    name.parse()
        .inspect_err(|error| tracing::debug!(%error, name, "unknown timezone name"))
        .ok()
}

#[async_trait]
impl HostUserProfileSource for OwnComputerProfileSource {
    async fn resolve_user_profile(
        &self,
        run_context: &LoopRunContext,
    ) -> Option<UserProfileContext> {
        let saved = self.inner.resolve_user_profile(run_context).await;
        if saved.as_ref().is_some_and(|p| p.timezone.is_some()) {
            return saved;
        }
        let Some(zone) = (self.zone)() else {
            return saved;
        };
        Some(UserProfileContext {
            timezone: Some(zone),
            ..saved.unwrap_or_default()
        })
    }
}

#[cfg(test)]
mod tests {
    use ironclaw_host_api::ids::{TenantId, ThreadId};
    use ironclaw_loop_contracts::{
        InMemoryRunProfileResolver, RunProfileResolutionRequest, RunProfileResolver,
    };
    use ironclaw_turns::{TurnId, TurnRunId, TurnScope};

    use super::*;

    /// Build a sample `LoopRunContext` the same way `identity_context.rs` tests do —
    /// using `InMemoryRunProfileResolver` and constructing a minimal `TurnScope`.
    async fn sample_run_context() -> LoopRunContext {
        let resolved_run_profile = InMemoryRunProfileResolver::default()
            .resolve_run_profile(RunProfileResolutionRequest::interactive_default())
            .await
            .unwrap();
        let scope = TurnScope::new(
            TenantId::new("tenant-user-profile-test").unwrap(),
            None,
            None,
            ThreadId::new("thread-user-profile-test").unwrap(),
        );
        LoopRunContext::new(scope, TurnId::new(), TurnRunId::new(), resolved_run_profile)
    }

    #[tokio::test]
    async fn empty_source_returns_none() {
        let run_context = sample_run_context().await;
        assert!(
            EmptyUserProfileSource
                .resolve_user_profile(&run_context)
                .await
                .is_none()
        );
    }

    struct Saved(Option<Tz>);

    #[async_trait]
    impl HostUserProfileSource for Saved {
        async fn resolve_user_profile(&self, _: &LoopRunContext) -> Option<UserProfileContext> {
            Some(UserProfileContext {
                timezone: self.0,
                location: Some("Lausanne".into()),
                ..UserProfileContext::default()
            })
        }
    }

    #[tokio::test]
    async fn on_their_own_computer_its_timezone_is_the_persons_until_they_say_otherwise() {
        let run = sample_run_context().await;
        let of = |inner: Arc<dyn HostUserProfileSource>, zone: fn() -> Option<Tz>| {
            OwnComputerProfileSource { inner, zone }
        };
        let zurich: fn() -> Option<Tz> = || Some(chrono_tz::Europe::Zurich);

        let nothing_saved = of(Arc::new(EmptyUserProfileSource), zurich);
        let profile = nothing_saved.resolve_user_profile(&run).await.unwrap();
        assert_eq!(profile.timezone, Some(chrono_tz::Europe::Zurich));

        let place_saved = of(Arc::new(Saved(None)), zurich);
        let profile = place_saved.resolve_user_profile(&run).await.unwrap();
        assert_eq!(profile.timezone, Some(chrono_tz::Europe::Zurich));
        assert_eq!(profile.location.as_deref(), Some("Lausanne"));

        let zone_saved = of(Arc::new(Saved(Some(chrono_tz::Asia::Tokyo))), zurich);
        let profile = zone_saved.resolve_user_profile(&run).await.unwrap();
        assert_eq!(profile.timezone, Some(chrono_tz::Asia::Tokyo));

        let unknown = of(Arc::new(EmptyUserProfileSource), || None);
        assert!(unknown.resolve_user_profile(&run).await.is_none());
    }
}
