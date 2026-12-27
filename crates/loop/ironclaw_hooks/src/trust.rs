//! Hook trust classes and the attenuation rules attached to them.
//!
//! Trust class is *fixed by source*, never declarable in a manifest. The
//! registry installer is the only thing that assigns trust class; everywhere
//! else in the code, it is read-only metadata.

use serde::{Deserialize, Serialize};

/// Where a hook came from. Determines what decision kinds the hook may produce
/// and what hook points it may register at.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookTrustClass {
    /// Compiled into IronClaw; identity is a canonical path + symbol. Full
    /// authority within the hook framework.
    Builtin,
    /// User-placed in `~/.ironclaw/hooks/` or workspace `hooks/`. Cannot
    /// register at `runtime`-class points (the inner side of capability
    /// attenuation); otherwise has the same decision authority as `Builtin`.
    Trusted,
    /// Loaded from the extension registry. Restricted to `Observer` and
    /// `Effect` kinds by default; `Gate` and `Mutator` require an explicit
    /// per-extension grant captured in the registry binding. The
    /// `InstalledHookSink` trait exposes only monotonic-restriction
    /// constructors so an Installed hook cannot mint `Allow`.
    Installed,
    /// Hook authored at runtime by the agent itself (e.g., in response to a
    /// near-miss or repetition). Same default kind permissions as
    /// `Installed` — `Observer` / `Effect` only by default; `Gate` / `Mutator`
    /// require an explicit grant. Because the agent cannot mint persistent
    /// grants for itself, self-authored gates and mutators are only ever
    /// authorized through the *run-scoped* registration path. Durable
    /// self-authored hooks require the unforgeable channel from #3564 and
    /// are not yet implemented.
    SelfAuthored,
}

/// Coarse-grained classification of what a hook returns. Used by the
/// dispatcher's failure policy. The fine
/// per-point decision types live in [`crate::kinds`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    /// Allows/denies/pauses a behavior. Fail-closed on protocol violation.
    Gate,
    /// Mutates context delivered to the model. Fail-closed on protocol
    /// violation. Always additive and envelope-wrapped for untrusted authors.
    Mutator,
    /// Observes a fact but does not change driver-visible outcomes.
    Observer,
    /// Enqueues a side effect after a durable event. Routes through normal
    /// capability dispatch; never gains ambient authority.
    ///
    /// NOT interchangeable with [`DecisionKind::Lifecycle`], though both are
    /// act-shaped: `Effect` is permitted for `Installed` / `SelfAuthored`
    /// tiers by default: it is the
    /// third-party-capable class for post-durable-fact event hooks.
    /// `Lifecycle` exists precisely because turn-completion must NOT carry
    /// that default: an installed extension observing (and acting on) every
    /// user's turn completions is a privacy surface, so the lifecycle class
    /// is privileged-only. Folding the two would silently widen who may react
    /// to a finished turn. (#7770 approach-audit disposition, 2026-08-20.)
    Effect,
    /// Runs once a lifecycle stage has already reached a terminal state
    /// (today: `after_turn`). Act-capable — a lifecycle hook may start
    /// follow-on work — but it can never change the stage that fired it, so
    /// failures fail *isolated* rather than closed. Privileged-only by
    /// default: `Installed` and `SelfAuthored` hooks cannot mint it, because
    /// starting host-side work off a terminal state is authority those tiers
    /// do not carry.
    Lifecycle,
}
