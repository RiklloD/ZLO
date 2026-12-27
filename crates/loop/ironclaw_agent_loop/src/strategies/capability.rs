use async_trait::async_trait;
use ironclaw_host_api::ids::CapabilityId;
use serde::{Deserialize, Serialize};

use crate::state::LoopExecutionState;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CapabilityFilter {
    /// Allow everything the host would otherwise expose.
    #[default]
    All,
    /// Only the capabilities whose IDs appear in the set.
    AllowOnly(Vec<CapabilityId>),
    /// Everything except the capabilities whose IDs appear in the set.
    Deny(Vec<CapabilityId>),
}

impl CapabilityFilter {
    pub(crate) fn permits(&self, capability_id: &CapabilityId) -> bool {
        match self {
            Self::All => true,
            Self::AllowOnly(allowed) => allowed.contains(capability_id),
            Self::Deny(denied) => !denied.contains(capability_id),
        }
    }
}

/// Decides which capabilities are visible to the model this iteration.
///
/// Pure policy: returns a filter the executor passes to the host when
/// requesting the visible capability surface. Does NOT mutate state.
///
/// The host is the source of truth for the catalog and applies its own
/// scope/grant/auth filters AFTER the strategy filter; the strategy can only
/// narrow, never expand.
#[async_trait]
pub(crate) trait CapabilityStrategy: Send + Sync {
    async fn filter(&self, state: &LoopExecutionState) -> CapabilityFilter;
}

/// Reference baseline `CapabilityStrategy`: never narrow the host surface.
///
/// The host applies its own scope/grant/auth filters on top — this default
/// strategy declines to filter further, leaving capability visibility entirely
/// to the host's authoritative policy.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct DefaultCapabilityStrategy;

#[async_trait]
impl CapabilityStrategy for DefaultCapabilityStrategy {
    async fn filter(&self, _state: &LoopExecutionState) -> CapabilityFilter {
        CapabilityFilter::All
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::test_run_context;
    use ironclaw_host_api::ids::CapabilityId;

    use super::{CapabilityFilter, CapabilityStrategy, DefaultCapabilityStrategy};
    use crate::state::LoopExecutionState;

    #[tokio::test]
    async fn default_capability_strategy_returns_all() {
        let strategy = DefaultCapabilityStrategy;
        let state = LoopExecutionState::initial_for_run(&test_run_context("default-cap"));

        assert_eq!(strategy.filter(&state).await, CapabilityFilter::All);
    }

    #[test]
    fn default_filter_allows_all() {
        assert_eq!(CapabilityFilter::default(), CapabilityFilter::All);
    }

    #[test]
    fn filter_round_trips_through_json() {
        let capability_id = CapabilityId::new("test.echo").expect("valid capability id");
        let filters = vec![
            CapabilityFilter::All,
            CapabilityFilter::AllowOnly(vec![capability_id.clone()]),
            CapabilityFilter::Deny(vec![capability_id]),
        ];

        for filter in filters {
            let encoded = serde_json::to_string(&filter).expect("serialize filter");
            let decoded: CapabilityFilter =
                serde_json::from_str(&encoded).expect("deserialize filter");
            assert_eq!(decoded, filter);
        }
    }

    #[test]
    fn filter_serializes_with_snake_case_wire_form() {
        let capability_id = CapabilityId::new("test.echo").expect("valid capability id");

        assert_eq!(
            serde_json::to_string(&CapabilityFilter::All).expect("serialize all"),
            "\"all\""
        );
        assert_eq!(
            serde_json::to_string(&CapabilityFilter::AllowOnly(vec![capability_id.clone()]))
                .expect("serialize allow_only"),
            "{\"allow_only\":[\"test.echo\"]}"
        );
        assert_eq!(
            serde_json::to_string(&CapabilityFilter::Deny(vec![capability_id]))
                .expect("serialize deny"),
            "{\"deny\":[\"test.echo\"]}"
        );
    }
}
