//! Per-provider "did the operator configure this instance's backend at all"
//! readiness.
//!
//! This is a third readiness axis alongside static package requirements and
//! per-user account setup. It answers whether the host can offer a provider
//! flow at all; it does not answer whether a package needs credentials or a
//! user has connected an account.
//!
//! The unified extension runtime keeps extension-owned setup in manifests and
//! account-setup descriptors. Concrete-provider detection and remediation are
//! supplied by the composition root; this module only applies the generic
//! configured-or-remediate rule.
//!
//! Readiness is resolved through [`ProviderInstanceReadinessPort`] **per
//! activation**, not snapshotted at composition time. A deployment whose
//! operator supplies vendor client credentials through administrator
//! configuration writes them long after boot, and the OAuth engine already
//! resolves that source per request — a boot-time snapshot would answer
//! "unconfigured" for a vendor the engine can, right now, start a flow for.

use std::fmt;

use async_trait::async_trait;
use ironclaw_host_api::ids::VendorId;

/// Whether a vendor's host-level instance configuration exists, keeping a
/// configuration store that could not be read apart from confirmed absence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderInstanceReadiness {
    /// The host can offer this vendor's flow now.
    Ready,
    /// Confirmed absent: the operator must configure the vendor first.
    NotConfigured { remediation: String },
    /// The configuration could not be read; nothing is known about it. The
    /// implementor keeps the cause in its own logs.
    Unavailable,
}

/// Resolve whether a vendor's host-level instance configuration exists,
/// returning the operator remediation when it does not.
///
/// `None` means configured: the host can offer this vendor's flow now.
#[async_trait]
pub trait ProviderInstanceReadinessPort: Send + Sync + fmt::Debug {
    /// Fail-closed answer for gates that must refuse when in doubt
    /// (activation): an unreadable configuration reads as "not configured".
    async fn remediation_for(&self, provider: &VendorId) -> Option<String>;

    /// The three-way answer for callers that must not tell a user to
    /// configure something merely because a store read failed. Implementors
    /// that can tell an outage from absence override this; the default can
    /// only see the fail-closed answer.
    async fn readiness_for(&self, provider: &VendorId) -> ProviderInstanceReadiness {
        match self.remediation_for(provider).await {
            Some(remediation) => ProviderInstanceReadiness::NotConfigured { remediation },
            None => ProviderInstanceReadiness::Ready,
        }
    }
}
