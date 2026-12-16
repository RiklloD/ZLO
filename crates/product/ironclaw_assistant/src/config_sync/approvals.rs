//! `approvals` domain handler: global auto-approve toggle and per-tool
//! permission overrides (`always_allow`, `ask_each_time`, `disabled`).
//!
//! Never reads or writes `orch_cli_approvals` (runtime audit history).
//!
//! Each setting is one item (`auto_approve`, `tool/<id>`); a change on
//! either computer moves to the other, the later one wins, and an override
//! reset to the default on one computer is reset on the other too
//! (`stamps`). A locked tool is never changed by sync.
//!
//! Computer-use tools (`computer_use.*`) are left out both ways: they act on
//! one computer's own screen, so whether they ask, run or are off is that
//! computer's choice.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use ironclaw_approvals::{
    AutoApproveSettingInput, AutoApproveSettingKey, AutoApproveSettingStorePort,
    CapabilityPermissionOverride, CapabilityPermissionOverrideInput,
    CapabilityPermissionOverrideKey, CapabilityPermissionOverrideStorePort,
    PersistentApprovalAction, PersistentApprovalPolicyError, PersistentApprovalPolicyInput,
    PersistentApprovalPolicyKey, PersistentApprovalPolicyStorePort,
};
use ironclaw_host_api::capability::GrantConstraints;
use ironclaw_host_api::capability::{EffectKind, PermissionMode};
use ironclaw_host_api::ids::CapabilityId;
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_host_api::scope::Principal;
use ironclaw_product_contracts::computer_use::COMPUTER_USE_CAPABILITY_PREFIX;
use ironclaw_product_contracts::config_sync::{
    ApprovalsDomainPayload, ConfigSyncDomain, ConfigSyncDomainDigest, ConfigSyncDomainPayload,
    DomainApplyOutcome, DomainApplyStatus, ToolApprovalOverrideEntry, ToolApprovalSyncState,
};
use ironclaw_product_contracts::operator_tools::{
    RebornOperatorToolCatalog, RebornOperatorToolInfo,
};

use serde_json::Value;

use super::stamps::{self, Ledger};
use super::{
    ConfigSyncContext, ConfigSyncDomainHandler, ConfigSyncError, DomainApplyResult,
    canonical_json_sha256,
};

const DOMAIN: ConfigSyncDomain = ConfigSyncDomain::Approvals;
const AUTO_APPROVE: &str = "auto_approve";
const TOOL: &str = "tool/";

pub struct ApprovalsDomainHandler {
    auto_approve: Arc<dyn AutoApproveSettingStorePort>,
    overrides: Arc<dyn CapabilityPermissionOverrideStorePort>,
    persistent_policies: Arc<dyn PersistentApprovalPolicyStorePort>,
    tool_catalog: Arc<dyn RebornOperatorToolCatalog>,
}

fn store_error(error: impl std::fmt::Display) -> ConfigSyncError {
    ConfigSyncError::Store {
        domain: DOMAIN,
        reason: error.to_string(),
    }
}

/// The approval settings as items: the global toggle, and one per tool
/// override (`tool/<id>`; a removed one is a reset to the default).
fn as_items(
    global_auto_approve: bool,
    tool_overrides: &[ToolApprovalOverrideEntry],
) -> BTreeMap<String, Value> {
    let mut items = BTreeMap::from([(AUTO_APPROVE.to_string(), Value::Bool(global_auto_approve))]);
    for entry in tool_overrides
        .iter()
        .filter(|entry| travels(&entry.capability_id))
    {
        items.insert(
            format!("{TOOL}{}", entry.capability_id),
            Value::String(entry.state.as_str().to_string()),
        );
    }
    items
}

/// Whether a tool's approval setting syncs: not a computer-use tool.
fn travels(capability_id: &str) -> bool {
    !capability_id.starts_with(COMPUTER_USE_CAPABILITY_PREFIX)
}

fn parse_state(value: &Value) -> Option<ToolApprovalSyncState> {
    serde_json::from_value(value.clone()).ok()
}

impl ApprovalsDomainHandler {
    pub fn new(
        auto_approve: Arc<dyn AutoApproveSettingStorePort>,
        overrides: Arc<dyn CapabilityPermissionOverrideStorePort>,
        persistent_policies: Arc<dyn PersistentApprovalPolicyStorePort>,
        tool_catalog: Arc<dyn RebornOperatorToolCatalog>,
    ) -> Self {
        Self {
            auto_approve,
            overrides,
            persistent_policies,
            tool_catalog,
        }
    }

    async fn local(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<
        (
            bool,
            Vec<ToolApprovalOverrideEntry>,
            BTreeMap<String, Value>,
            Ledger,
        ),
        ConfigSyncError,
    > {
        let (auto, overrides, _) = self.read_state(ctx).await?;
        let items = as_items(auto, &overrides);
        let held = stamps::hashes(DOMAIN, &items)?;
        let hints = self.changed_at(ctx).await?;
        let ledger = Ledger::observed(ctx, DOMAIN, &held, &hints, true).await?;
        Ok((auto, overrides, items, ledger))
    }

    fn settings_scope(ctx: &ConfigSyncContext) -> ResourceScope {
        // As the operator tool-permission routes scope them: by tenant and
        // user, never by run axes.
        ResourceScope {
            tenant_id: ctx.caller.tenant_id.clone(),
            user_id: ctx.caller.user_id.clone(),
            agent_id: None,
            project_id: None,
            mission_id: None,
            thread_id: None,
            invocation_id: ironclaw_host_api::ids::InvocationId::new(),
        }
    }

    fn is_locked(tool: &RebornOperatorToolInfo) -> bool {
        tool.default_permission == PermissionMode::Deny
            || tool.effects.iter().any(|effect| {
                matches!(
                    effect,
                    EffectKind::Financial | EffectKind::ModifyApproval | EffectKind::ModifyBudget
                )
            })
    }

    /// When the record behind each item was last written, as the stores
    /// say (ms since the epoch).
    async fn changed_at(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<BTreeMap<String, i64>, ConfigSyncError> {
        let scope = Self::settings_scope(ctx);
        let mut out = BTreeMap::new();
        if let Some(record) = self
            .auto_approve
            .get(&AutoApproveSettingKey::from_resource_scope(&scope))
            .await
            .map_err(store_error)?
        {
            out.insert(
                AUTO_APPROVE.to_string(),
                record.updated_at.timestamp_millis(),
            );
        }
        if self.persistent_policies.supports_scope_listing() {
            for policy in self
                .persistent_policies
                .list_for_scope_action(&scope, PersistentApprovalAction::Dispatch)
                .await
                .map_err(store_error)?
            {
                if policy.active_grant().is_some() {
                    out.insert(
                        format!("{TOOL}{}", policy.key.capability_id.as_str()),
                        policy.updated_at.timestamp_millis(),
                    );
                }
            }
        }
        if self.overrides.supports_scope_listing() {
            for record in self
                .overrides
                .list_for_scope(&scope)
                .await
                .map_err(store_error)?
            {
                out.insert(
                    format!("{TOOL}{}", record.key.capability_id.as_str()),
                    record.updated_at.timestamp_millis(),
                );
            }
        }
        Ok(out)
    }

    async fn read_state(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<(bool, Vec<ToolApprovalOverrideEntry>, Option<DateTime<Utc>>), ConfigSyncError>
    {
        let scope = Self::settings_scope(ctx);
        let auto_key = AutoApproveSettingKey::from_resource_scope(&scope);
        let auto_record =
            self.auto_approve
                .get(&auto_key)
                .await
                .map_err(|error| ConfigSyncError::Store {
                    domain: ConfigSyncDomain::Approvals,
                    reason: error.to_string(),
                })?;
        let mut latest_updated = auto_record.as_ref().map(|r| r.updated_at);
        let global_auto_approve = auto_record
            .as_ref()
            .map_or(ironclaw_approvals::AUTO_APPROVE_DEFAULT_ENABLED, |r| {
                r.enabled
            });

        let mut map: BTreeMap<String, ToolApprovalSyncState> = BTreeMap::new();

        // Persistent `always_allow` grants first; explicit overrides (`ask_each_time` /
        // `disabled`) take precedence if both exist.
        if self.persistent_policies.supports_scope_listing() {
            let policies = self
                .persistent_policies
                .list_for_scope_action(&scope, PersistentApprovalAction::Dispatch)
                .await
                .map_err(|error| ConfigSyncError::Store {
                    domain: ConfigSyncDomain::Approvals,
                    reason: error.to_string(),
                })?;
            for policy in policies {
                if policy.active_grant().is_some() {
                    latest_updated = max_ts(latest_updated, Some(policy.updated_at));
                    map.insert(
                        policy.key.capability_id.as_str().to_string(),
                        ToolApprovalSyncState::AlwaysAllow,
                    );
                }
            }
        }

        if self.overrides.supports_scope_listing() {
            let records = self
                .overrides
                .list_for_scope(&scope)
                .await
                .map_err(|error| ConfigSyncError::Store {
                    domain: ConfigSyncDomain::Approvals,
                    reason: error.to_string(),
                })?;
            for record in records {
                latest_updated = max_ts(latest_updated, Some(record.updated_at));
                let state = match record.state {
                    CapabilityPermissionOverride::AskEachTime => ToolApprovalSyncState::AskEachTime,
                    CapabilityPermissionOverride::Disabled => ToolApprovalSyncState::Disabled,
                };
                map.insert(record.key.capability_id.as_str().to_string(), state);
            }
        }

        let tool_overrides = map
            .into_iter()
            .filter(|(capability_id, _)| travels(capability_id))
            .map(|(capability_id, state)| ToolApprovalOverrideEntry {
                capability_id,
                state,
            })
            .collect();
        Ok((global_auto_approve, tool_overrides, latest_updated))
    }

    fn hash_state(
        global_auto_approve: bool,
        tool_overrides: &[ToolApprovalOverrideEntry],
    ) -> Result<String, ConfigSyncError> {
        let mut sorted = tool_overrides.to_vec();
        sorted.sort();
        let value = serde_json::json!({
            "global_auto_approve": global_auto_approve,
            "tool_overrides": sorted,
        });
        canonical_json_sha256(ConfigSyncDomain::Approvals, &value)
    }
}

fn max_ts(a: Option<DateTime<Utc>>, b: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[async_trait]
impl ConfigSyncDomainHandler for ApprovalsDomainHandler {
    fn domain(&self) -> ConfigSyncDomain {
        ConfigSyncDomain::Approvals
    }

    async fn manifest(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainDigest, ConfigSyncError> {
        let (global_auto_approve, tool_overrides, updated_at) = self.read_state(ctx).await?;
        let hash = Self::hash_state(global_auto_approve, &tool_overrides)?;
        Ok(ConfigSyncDomainDigest {
            hash,
            updated_at,
            item_count: 1 + tool_overrides.len() as u64,
        })
    }

    async fn export(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainPayload, ConfigSyncError> {
        let (global_auto_approve, tool_overrides, _, mut ledger) = self.local(ctx).await?;
        ledger.save(ctx).await?;
        let hash = Self::hash_state(global_auto_approve, &tool_overrides)?;
        Ok(ConfigSyncDomainPayload::Approvals(ApprovalsDomainPayload {
            hash,
            global_auto_approve,
            tool_overrides,
            stamps: ledger.stamps(),
        }))
    }

    fn validate(&self, payload: &ConfigSyncDomainPayload) -> Result<(), ConfigSyncError> {
        let ConfigSyncDomainPayload::Approvals(p) = payload else {
            return Err(ConfigSyncError::validation(
                "approvals",
                "expected approvals payload",
            ));
        };
        let mut seen = BTreeSet::new();
        for entry in &p.tool_overrides {
            CapabilityId::new(entry.capability_id.as_str()).map_err(|error| {
                ConfigSyncError::validation(
                    "approvals.tool_overrides",
                    format!("invalid capability_id `{}`: {error}", entry.capability_id),
                )
            })?;
            if !seen.insert(entry.capability_id.as_str()) {
                return Err(ConfigSyncError::validation(
                    "approvals.tool_overrides",
                    format!("duplicate capability_id `{}`", entry.capability_id),
                ));
            }
        }
        Ok(())
    }

    async fn apply(
        &self,
        ctx: &ConfigSyncContext,
        payload: &ConfigSyncDomainPayload,
    ) -> Result<DomainApplyResult, ConfigSyncError> {
        let ConfigSyncDomainPayload::Approvals(p) = payload else {
            return Err(ConfigSyncError::validation(
                "approvals",
                "expected approvals payload",
            ));
        };
        let (_, _, local, mut ledger) = self.local(ctx).await?;
        let prior = ledger.clone();
        let incoming = as_items(p.global_auto_approve, &p.tool_overrides);
        let merge = stamps::merge(&mut ledger, &local, &incoming, &p.stamps)?;
        stamps::keep_replaced(ctx, DOMAIN, &merge.replaced).await?;
        let scope = Self::settings_scope(ctx);
        let tools = self
            .tool_catalog
            .list_operator_tools(&ctx.caller.user_id)
            .await;
        let tools_by_id: BTreeMap<&str, &RebornOperatorToolInfo> = tools
            .iter()
            .map(|t| (t.capability_id.as_str(), t))
            .collect();

        let mut applied_count: u64 = 0;
        let mut warnings = Vec::new();
        for (key, value) in &merge.changes {
            if key == AUTO_APPROVE {
                let Some(enabled) = value.as_ref().and_then(Value::as_bool) else {
                    ledger.restore(&prior, key);
                    continue;
                };
                self.auto_approve
                    .set(AutoApproveSettingInput {
                        scope: scope.clone(),
                        enabled,
                        updated_by: Principal::User(ctx.caller.user_id.clone()),
                    })
                    .await
                    .map_err(store_error)?;
                applied_count += 1;
                continue;
            }
            let Some(cap_id) = key.strip_prefix(TOOL) else {
                ledger.restore(&prior, key);
                continue;
            };
            let capability_id = CapabilityId::new(cap_id).map_err(|error| {
                ConfigSyncError::validation(
                    "approvals.tool_overrides",
                    format!("invalid capability_id `{cap_id}`: {error}"),
                )
            })?;
            let tool = tools_by_id.get(cap_id).copied();
            if tool.is_some_and(Self::is_locked) {
                warnings.push(format!("skipped locked tool `{cap_id}`"));
                ledger.restore(&prior, key);
                continue;
            }
            let state = value.as_ref().and_then(parse_state);
            if state == Some(ToolApprovalSyncState::AlwaysAllow) && tool.is_none() {
                warnings.push(format!(
                    "skipped always_allow for `{cap_id}`: tool not registered here"
                ));
                ledger.restore(&prior, key);
                continue;
            }
            // Whatever stood before goes first: a grant, then an override.
            if let Some(tool) = tool
                && state != Some(ToolApprovalSyncState::AlwaysAllow)
            {
                let policy_key = PersistentApprovalPolicyKey::new(
                    &scope,
                    PersistentApprovalAction::Dispatch,
                    tool.capability_id.clone(),
                    Principal::Extension(tool.provider.clone()),
                );
                match self.persistent_policies.revoke(&policy_key).await {
                    Ok(_) | Err(PersistentApprovalPolicyError::UnknownPolicy) => {}
                    Err(error) => return Err(store_error(error)),
                }
            }
            match state {
                Some(ToolApprovalSyncState::AskEachTime | ToolApprovalSyncState::Disabled) => {
                    let override_state = if state == Some(ToolApprovalSyncState::Disabled) {
                        CapabilityPermissionOverride::Disabled
                    } else {
                        CapabilityPermissionOverride::AskEachTime
                    };
                    self.overrides
                        .set(CapabilityPermissionOverrideInput {
                            scope: scope.clone(),
                            capability_id,
                            state: override_state,
                            updated_by: Principal::User(ctx.caller.user_id.clone()),
                        })
                        .await
                        .map_err(store_error)?;
                }
                Some(ToolApprovalSyncState::AlwaysAllow) => {
                    let Some(tool) = tool else { continue };
                    self.persistent_policies
                        .allow(PersistentApprovalPolicyInput {
                            scope: scope.clone(),
                            action: PersistentApprovalAction::Dispatch,
                            capability_id: tool.capability_id.clone(),
                            grantee: Principal::Extension(tool.provider.clone()),
                            approved_by: Principal::User(ctx.caller.user_id.clone()),
                            constraints: GrantConstraints {
                                allowed_effects: tool.effects.as_ref().to_vec(),
                                mounts: Default::default(),
                                network: Default::default(),
                                secrets: Vec::new(),
                                resource_ceiling: None,
                                expires_at: None,
                                max_invocations: None,
                            },
                            source_approval_request_id: None,
                        })
                        .await
                        .map_err(store_error)?;
                    self.overrides
                        .clear(&CapabilityPermissionOverrideKey::new(&scope, capability_id))
                        .await
                        .map_err(store_error)?;
                }
                // Reset on the other computer: back to the default here.
                None => {
                    self.overrides
                        .clear(&CapabilityPermissionOverrideKey::new(&scope, capability_id))
                        .await
                        .map_err(store_error)?;
                }
            }
            applied_count += 1;
        }
        ledger.save(ctx).await?;

        let status = if applied_count > 0 {
            DomainApplyStatus::Applied
        } else {
            DomainApplyStatus::SkippedUnchanged
        };
        Ok(DomainApplyResult {
            outcome: DomainApplyOutcome {
                status,
                reason: None,
                applied_count,
                skipped_count: incoming.len() as u64 - applied_count.min(incoming.len() as u64),
                warnings,
            },
            restart_required: Vec::new(),
        })
    }
}
