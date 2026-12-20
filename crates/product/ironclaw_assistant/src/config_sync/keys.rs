//! `keys` domain handler: the provider and service API keys in the
//! operator secret store, carried as values.
//!
//! Only two kinds of handle ever leave: a provider key
//! (`llm_provider_<id>_api_key`) and a key Settings → Keys manages (the
//! service key ids handed in). Everything else in the store stays: peer-link
//! tokens, device and identity secrets, leases, and the copies this domain
//! keeps of keys it replaced. A value is decrypted for the trip (over the
//! owner's authenticated connection) and stored again by the receiver, under
//! its own master key. A password-manager reference (`op://…`) is read and
//! carried as its text, never resolved. Coding-agent CLI sign-ins live in
//! each CLI's own home, not here, and are never carried.
//!
//! Each key is an item; the later change wins and a removed key is removed
//! on the other computer too (`stamps`). A key of this computer's that a
//! later one replaces is kept in the store under `sync_backup_<handle>`,
//! never in sync's plain records. No value is logged or put in an error.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_host_api::ids::SecretHandle;
use ironclaw_product_contracts::config_sync::{
    ConfigSyncDomain, ConfigSyncDomainDigest, ConfigSyncDomainPayload, KeysDomainPayload,
};
use ironclaw_product_contracts::operator_secrets::{
    OperatorSecretValueStore, OperatorSecretValueStoreError,
};
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;

use super::stamps::{self, Ledger};
use super::{ConfigSyncContext, ConfigSyncDomainHandler, ConfigSyncError, DomainApplyResult};

const DOMAIN: ConfigSyncDomain = ConfigSyncDomain::Keys;
const PROVIDER_PREFIX: &str = "llm_provider_";
const PROVIDER_SUFFIX: &str = "_api_key";
const BACKUP_PREFIX: &str = "sync_backup_";
/// A key longer than this is not a key.
const MAX_VALUE_BYTES: usize = 16 * 1024;

pub struct KeysDomainHandler {
    store: Arc<dyn OperatorSecretValueStore>,
    /// Settings → Keys ids (secret handles) that travel.
    service_keys: Vec<String>,
}

fn store_error(error: OperatorSecretValueStoreError) -> ConfigSyncError {
    ConfigSyncError::Store {
        domain: DOMAIN,
        reason: error.to_string(),
    }
}

impl KeysDomainHandler {
    pub fn new(store: Arc<dyn OperatorSecretValueStore>, service_keys: Vec<String>) -> Self {
        Self {
            store,
            service_keys,
        }
    }

    /// This host's keys: provider keys and the Settings → Keys service keys.
    pub fn for_host(store: Arc<dyn OperatorSecretValueStore>) -> Self {
        Self::new(
            store,
            vec![ironclaw_supermemory::supermemory_service_key().id],
        )
    }

    /// Whether a handle may travel.
    fn carried(&self, handle: &str) -> bool {
        let provider = handle
            .strip_prefix(PROVIDER_PREFIX)
            .and_then(|rest| rest.strip_suffix(PROVIDER_SUFFIX))
            .is_some_and(|id| !id.is_empty());
        (provider || self.service_keys.iter().any(|id| id == handle))
            && !handle.starts_with("peer_link_token_")
            && !handle.starts_with(BACKUP_PREFIX)
    }

    /// Every key that travels, by handle, as stored.
    async fn read(&self) -> Result<BTreeMap<String, Value>, ConfigSyncError> {
        let mut out = BTreeMap::new();
        for handle in self.store.handles().await.map_err(store_error)? {
            if !self.carried(handle.as_str()) {
                continue;
            }
            if let Some(value) = self.store.read_stored(&handle).await.map_err(store_error)? {
                out.insert(
                    handle.as_str().to_string(),
                    Value::String(value.expose_secret().to_string()),
                );
            }
        }
        Ok(out)
    }

    fn handle(&self, raw: &str) -> Result<SecretHandle, ConfigSyncError> {
        if !self.carried(raw) {
            return Err(ConfigSyncError::validation(
                "keys.keys",
                format!("`{raw}` is not a key that sync carries"),
            ));
        }
        SecretHandle::new(raw)
            .map_err(|error| ConfigSyncError::validation("keys.keys", format!("`{raw}`: {error}")))
    }

    fn hash(keys: &BTreeMap<String, Value>) -> Result<String, ConfigSyncError> {
        let digests = stamps::hashes(DOMAIN, keys)?;
        Ok(super::items::domain_hash(&digests))
    }
}

#[async_trait]
impl ConfigSyncDomainHandler for KeysDomainHandler {
    fn domain(&self) -> ConfigSyncDomain {
        DOMAIN
    }

    async fn manifest(
        &self,
        _ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainDigest, ConfigSyncError> {
        let keys = self.read().await?;
        Ok(ConfigSyncDomainDigest {
            hash: Self::hash(&keys)?,
            updated_at: None,
            item_count: keys.len() as u64,
        })
    }

    async fn export(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainPayload, ConfigSyncError> {
        let keys = self.read().await?;
        let held = stamps::hashes(DOMAIN, &keys)?;
        let mut ledger = Ledger::observed(ctx, DOMAIN, &held, &BTreeMap::new(), true).await?;
        ledger.save(ctx).await?;
        Ok(ConfigSyncDomainPayload::Keys(KeysDomainPayload {
            hash: Self::hash(&keys)?,
            keys: keys
                .into_iter()
                .filter_map(|(handle, value)| Some((handle, value.as_str()?.to_string())))
                .collect(),
            stamps: ledger.stamps(),
        }))
    }

    fn validate(&self, payload: &ConfigSyncDomainPayload) -> Result<(), ConfigSyncError> {
        let ConfigSyncDomainPayload::Keys(p) = payload else {
            return Err(ConfigSyncError::validation("keys", "expected keys payload"));
        };
        for handle in p.keys.keys().chain(p.stamps.keys()) {
            self.handle(handle)?;
        }
        if let Some((handle, _)) = p
            .keys
            .iter()
            .find(|(_, value)| value.trim().is_empty() || value.len() > MAX_VALUE_BYTES)
        {
            return Err(ConfigSyncError::validation(
                "keys.keys",
                format!("the value of `{handle}` is empty or too long"),
            ));
        }
        Ok(())
    }

    async fn apply(
        &self,
        ctx: &ConfigSyncContext,
        payload: &ConfigSyncDomainPayload,
    ) -> Result<DomainApplyResult, ConfigSyncError> {
        let ConfigSyncDomainPayload::Keys(p) = payload else {
            return Err(ConfigSyncError::validation("keys", "expected keys payload"));
        };
        let local = self.read().await?;
        let held = stamps::hashes(DOMAIN, &local)?;
        let mut ledger = Ledger::observed(ctx, DOMAIN, &held, &BTreeMap::new(), true).await?;
        let incoming: BTreeMap<String, Value> = p
            .keys
            .iter()
            .map(|(handle, value)| (handle.clone(), Value::String(value.clone())))
            .collect();
        let merge = stamps::merge(&mut ledger, &local, &incoming, &p.stamps)?;
        // This computer's own edit that lost: kept, encrypted, beside it.
        for (handle, value) in &merge.replaced {
            let Some(text) = value.as_str() else { continue };
            let backup =
                SecretHandle::new(format!("{BACKUP_PREFIX}{handle}")).map_err(|error| {
                    ConfigSyncError::validation("keys.keys", format!("`{handle}`: {error}"))
                })?;
            self.store
                .put(&backup, SecretString::from(text.to_string()))
                .await
                .map_err(store_error)?;
        }
        let mut applied = 0u64;
        for (raw, value) in &merge.changes {
            let handle = self.handle(raw)?;
            match value.as_ref().and_then(Value::as_str) {
                Some(text) => {
                    self.store
                        .put(&handle, SecretString::from(text.to_string()))
                        .await
                        .map_err(store_error)?;
                }
                None => {
                    self.store.delete(&handle).await.map_err(store_error)?;
                }
            }
            applied += 1;
        }
        ledger.save(ctx).await?;
        if applied == 0 {
            return Ok(DomainApplyResult::unchanged(p.keys.len() as u64));
        }
        let mut result = DomainApplyResult::applied(applied, 0);
        // A provider or service may hold the key it started with.
        result.restart_required = vec!["keys".to_string()];
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironclaw_host_api::ids::{TenantId, UserId};
    use ironclaw_product_contracts::surface::ProductSurfaceCaller;
    use ironclaw_product_contracts::test_support::fakes::FakeOperatorSecretValueStore;

    fn ctx() -> ConfigSyncContext {
        ConfigSyncContext {
            caller: ProductSurfaceCaller::new(
                TenantId::new("tenant-a").expect("tenant"),
                UserId::new("alice").expect("user"),
                None,
                None,
            ),
            data_folder: "/data".into(),
            home_dir: "/home/alice".into(),
            page: super::super::items::PageRequest::default(),
            fresh: false,
            merge_back: false,
            authority: crate::config_sync::stamps::Authority::Equal,
            peer_environment_id: Some("peer".into()),
            here: "studio".into(),
            notes: Arc::new(super::super::notes::SettingsNotes::new(Arc::new(
                ironclaw_filesystem::InMemoryBackend::new(),
            ))),
        }
    }

    /// Secrets a plugin (a consent-gated extension package) or a channel
    /// holds stay on their computer: only provider keys and the
    /// Settings → Keys service keys leave, and a snapshot naming any other
    /// handle is refused before anything is written.
    #[tokio::test]
    async fn plugin_and_channel_secrets_are_never_synced() {
        let store = Arc::new(FakeOperatorSecretValueStore::new());
        let local_only = [
            "computer_use_plugin_token",
            "plugin_github_token",
            "telegram_bot_token",
            "slack_bot_token",
            "mcp-docs_bearer_token",
            "llm_provider__api_key",
            "llm_provider_openai_api_key_backup",
            "peer_link_token_box",
            "sync_backup_llm_provider_openai_api_key",
        ];
        for handle in local_only
            .iter()
            .chain(["llm_provider_openai_api_key", "supermemory_api_key"].iter())
        {
            store
                .put(
                    &SecretHandle::new(*handle).expect("handle"),
                    SecretString::from(format!("value of {handle}")),
                )
                .await
                .expect("put");
        }
        let handler = KeysDomainHandler::new(store, vec!["supermemory_api_key".to_string()]);
        let ConfigSyncDomainPayload::Keys(payload) = handler.export(&ctx()).await.expect("export")
        else {
            panic!("keys payload");
        };
        assert_eq!(
            payload.keys.keys().map(String::as_str).collect::<Vec<_>>(),
            ["llm_provider_openai_api_key", "supermemory_api_key"]
        );
        for handle in local_only {
            assert!(!payload.stamps.contains_key(handle), "{handle}");
            let mut forged = payload.clone();
            forged.keys.insert(handle.to_string(), "x".into());
            assert!(
                handler
                    .validate(&ConfigSyncDomainPayload::Keys(forged))
                    .is_err(),
                "{handle} is refused on arrival"
            );
        }
    }
}
