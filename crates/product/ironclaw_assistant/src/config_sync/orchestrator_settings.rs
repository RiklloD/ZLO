//! `orchestrator_settings` domain handler (`orch_settings`).
//!
//! Every setting travels except `model_picker.hiddenProviders`: which CLIs
//! the person removed is about what is installed on each computer, so it is
//! never sent, and a received document never overwrites this computer's.

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::Settings;
use ironclaw_product_contracts::config_sync::{
    ConfigSyncDomain, ConfigSyncDomainDigest, ConfigSyncDomainPayload,
    OrchestratorSettingsDomainPayload,
};

use std::collections::BTreeMap;

use super::stamps::{self, Ledger};
use super::{
    ConfigSyncContext, ConfigSyncDomainHandler, ConfigSyncError, DomainApplyResult,
    canonical_json_sha256,
};

const DOMAIN: ConfigSyncDomain = ConfigSyncDomain::OrchestratorSettings;

/// The setting of `model_picker` that stays on its computer
/// (`ModelPickerPrefs::hidden_providers`, camelCase on the wire).
const LOCAL_PICKER_FIELD: &str = "hiddenProviders";

/// `snapshot` without its machine-local fields.
fn portable(mut snapshot: serde_json::Value) -> serde_json::Value {
    if let Some(picker) = snapshot
        .get_mut("model_picker")
        .and_then(serde_json::Value::as_object_mut)
    {
        picker.remove(LOCAL_PICKER_FIELD);
    }
    snapshot
}

pub struct OrchestratorSettingsDomainHandler {
    engine: Arc<Engine>,
}

impl OrchestratorSettingsDomainHandler {
    pub fn new(engine: Arc<Engine>) -> Self {
        Self { engine }
    }

    /// The settings as their portable document.
    fn to_snapshot(settings: Settings) -> Result<serde_json::Value, ConfigSyncError> {
        serde_json::to_value(settings)
            .map(portable)
            .map_err(|source| ConfigSyncError::Serialization {
                domain: ConfigSyncDomain::OrchestratorSettings,
                source,
            })
    }

    /// A received document as settings: the orchestrator's own decoding and
    /// its picker validation decide what is acceptable.
    fn from_snapshot(snapshot: &serde_json::Value) -> Result<Settings, ConfigSyncError> {
        let mut settings: Settings = serde_json::from_value(snapshot.clone()).map_err(|error| {
            ConfigSyncError::validation("orchestrator_settings", error.to_string())
        })?;
        settings.model_picker = settings.model_picker.validated().map_err(|reason| {
            ConfigSyncError::validation("orchestrator_settings.model_picker", reason)
        })?;
        Ok(settings)
    }

    /// The settings as items: one per top-level setting.
    fn items(snapshot: &serde_json::Value) -> BTreeMap<String, serde_json::Value> {
        snapshot
            .as_object()
            .map(|fields| fields.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default()
    }

    /// Settings still at what a new installation starts with.
    fn stock_hints(
        items: &BTreeMap<String, serde_json::Value>,
    ) -> Result<BTreeMap<String, i64>, ConfigSyncError> {
        let stock = Self::items(&Self::to_snapshot(Settings::default())?);
        Ok(items
            .iter()
            .filter(|(key, value)| stock.get(*key) == Some(*value))
            .map(|(key, _)| (key.clone(), stamps::STOCK))
            .collect())
    }

    fn hash_snapshot(snapshot: &serde_json::Value) -> Result<String, ConfigSyncError> {
        canonical_json_sha256(ConfigSyncDomain::OrchestratorSettings, snapshot)
    }
}

#[async_trait]
impl ConfigSyncDomainHandler for OrchestratorSettingsDomainHandler {
    fn domain(&self) -> ConfigSyncDomain {
        ConfigSyncDomain::OrchestratorSettings
    }

    async fn manifest(
        &self,
        _ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainDigest, ConfigSyncError> {
        let current =
            self.engine
                .store()
                .settings()
                .await
                .map_err(|error| ConfigSyncError::Store {
                    domain: ConfigSyncDomain::OrchestratorSettings,
                    reason: error.to_string(),
                })?;
        let snapshot = Self::to_snapshot(current)?;
        let hash = Self::hash_snapshot(&snapshot)?;
        Ok(ConfigSyncDomainDigest {
            hash,
            updated_at: None,
            item_count: 1,
        })
    }

    async fn export(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainPayload, ConfigSyncError> {
        let current =
            self.engine
                .store()
                .settings()
                .await
                .map_err(|error| ConfigSyncError::Store {
                    domain: ConfigSyncDomain::OrchestratorSettings,
                    reason: error.to_string(),
                })?;
        let settings = Self::to_snapshot(current)?;
        let hash = Self::hash_snapshot(&settings)?;
        let items = Self::items(&settings);
        let held = stamps::hashes(DOMAIN, &items)?;
        let mut ledger =
            Ledger::observed(ctx, DOMAIN, &held, &Self::stock_hints(&items)?, false).await?;
        ledger.save(ctx).await?;
        Ok(ConfigSyncDomainPayload::OrchestratorSettings(
            OrchestratorSettingsDomainPayload {
                hash,
                settings,
                stamps: ledger.stamps(),
            },
        ))
    }

    fn validate(&self, payload: &ConfigSyncDomainPayload) -> Result<(), ConfigSyncError> {
        let ConfigSyncDomainPayload::OrchestratorSettings(p) = payload else {
            return Err(ConfigSyncError::validation(
                "orchestrator_settings",
                "expected orchestrator_settings payload",
            ));
        };
        let _ = Self::from_snapshot(&p.settings)?;
        Ok(())
    }

    async fn apply(
        &self,
        ctx: &ConfigSyncContext,
        payload: &ConfigSyncDomainPayload,
    ) -> Result<DomainApplyResult, ConfigSyncError> {
        let ConfigSyncDomainPayload::OrchestratorSettings(p) = payload else {
            return Err(ConfigSyncError::validation(
                "orchestrator_settings",
                "expected orchestrator_settings payload",
            ));
        };
        let current =
            self.engine
                .store()
                .settings()
                .await
                .map_err(|error| ConfigSyncError::Store {
                    domain: ConfigSyncDomain::OrchestratorSettings,
                    reason: error.to_string(),
                })?;
        let hidden_here = current.model_picker.hidden_providers.clone();
        let local = Self::items(&Self::to_snapshot(current)?);
        let held = stamps::hashes(DOMAIN, &local)?;
        let mut ledger =
            Ledger::observed(ctx, DOMAIN, &held, &Self::stock_hints(&local)?, false).await?;
        // An older peer may still send its own hidden list: dropped here.
        let incoming = Self::items(&portable(p.settings.clone()));
        let merge = stamps::merge(&mut ledger, &local, &incoming, &p.stamps)?;
        if merge.changes.is_empty() {
            ledger.save(ctx).await?;
            return Ok(DomainApplyResult::unchanged(1));
        }
        stamps::keep_replaced(ctx, DOMAIN, &merge.replaced).await?;
        let mut merged = serde_json::Map::new();
        merged.extend(local);
        for (key, value) in merge.changes {
            if let Some(value) = value {
                merged.insert(key, value);
            }
        }
        let mut desired = Self::from_snapshot(&serde_json::Value::Object(merged))?;
        desired.model_picker.hidden_providers = hidden_here;

        let patch =
            serde_json::to_value(&desired).map_err(|source| ConfigSyncError::Serialization {
                domain: ConfigSyncDomain::OrchestratorSettings,
                source,
            })?;
        self.engine
            .store()
            .set_settings(&patch)
            .await
            .map_err(|error| ConfigSyncError::Store {
                domain: ConfigSyncDomain::OrchestratorSettings,
                reason: error.to_string(),
            })?;
        ledger.save(ctx).await?;
        Ok(DomainApplyResult::applied(1, 0))
    }
}
