//! `providers` domain handler: the custom LLM provider catalog
//! (`$ZLO_HOME/providers.json`, the overlay on top of the built-in
//! providers). Keys never live in it; they travel in `keys`.
//!
//! Each definition is an item keyed by its `id`. A definition added,
//! edited or removed on either computer reaches the other; the later
//! change wins (`stamps`). A definition whose address is this computer's
//! own (`localhost`, `127.0.0.1`) is not taken: it would point at the
//! receiver, not at the sender's server; the status names it. One that
//! carries a key inline is refused the same way. The file is written as
//! the operator writes it: under its `.lock` sidecar, whole, by rename.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use ironclaw_config::{is_loopback_base_url, reject_inline_secret};
use ironclaw_product_contracts::config_sync::{
    ConfigSyncDomain, ConfigSyncDomainDigest, ConfigSyncDomainPayload, DomainApplyOutcome,
    DomainApplyStatus, ProvidersDomainPayload,
};
use serde_json::Value;
use uuid::Uuid;

use super::stamps::{self, Ledger};
use super::{
    ConfigSyncContext, ConfigSyncDomainHandler, ConfigSyncError, DomainApplyResult,
    canonical_json_sha256,
};

const DOMAIN: ConfigSyncDomain = ConfigSyncDomain::Providers;
/// Larger than any real catalog; a bigger file is not carried.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

pub struct ProvidersDomainHandler {
    path: PathBuf,
}

fn io_error(source: std::io::Error) -> ConfigSyncError {
    ConfigSyncError::Io {
        domain: DOMAIN,
        source,
    }
}

fn store_error(reason: impl Into<String>) -> ConfigSyncError {
    ConfigSyncError::Store {
        domain: DOMAIN,
        reason: reason.into(),
    }
}

/// Why a definition cannot be taken on `here`, if it cannot.
fn refused(id: &str, definition: &Value, here: &str) -> Option<String> {
    let Some(fields) = definition.as_object() else {
        return Some(format!("provider {id} is not a definition"));
    };
    if fields.get("id").and_then(Value::as_str) != Some(id) {
        return Some(format!("provider {id} names another id"));
    }
    if fields
        .get("default_base_url")
        .and_then(Value::as_str)
        .is_some_and(is_loopback_base_url)
    {
        return Some(format!(
            "provider {id} points at the computer it runs on (localhost): set it up on {here} too to use it there"
        ));
    }
    let inline = fields.iter().any(|(name, value)| {
        value
            .as_str()
            .is_some_and(|text| reject_inline_secret(name.clone(), text).is_err())
    });
    inline.then(|| format!("provider {id} holds a key inline; keys travel on their own"))
}

impl ProvidersDomainHandler {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// The catalog as items, by id (a file that is not there is empty).
    fn read(&self) -> Result<BTreeMap<String, Value>, ConfigSyncError> {
        let text = match std::fs::metadata(&self.path) {
            Ok(meta) if meta.len() > MAX_FILE_BYTES => {
                return Err(store_error("providers.json is larger than sync carries"));
            }
            Ok(_) => std::fs::read_to_string(&self.path).map_err(io_error)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BTreeMap::new());
            }
            Err(error) => return Err(io_error(error)),
        };
        let list: Vec<Value> =
            serde_json::from_str(&text).map_err(|source| ConfigSyncError::Serialization {
                domain: DOMAIN,
                source,
            })?;
        let mut out = BTreeMap::new();
        for definition in list {
            let Some(id) = definition.get("id").and_then(Value::as_str) else {
                return Err(store_error("a provider in providers.json has no id"));
            };
            out.insert(id.to_string(), definition.clone());
        }
        Ok(out)
    }

    /// Write the catalog whole, in id order, by rename.
    fn write(&self, catalog: &BTreeMap<String, Value>) -> Result<(), ConfigSyncError> {
        let list: Vec<&Value> = catalog.values().collect();
        let text = serde_json::to_string_pretty(&list).map_err(|source| {
            ConfigSyncError::Serialization {
                domain: DOMAIN,
                source,
            }
        })?;
        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent).map_err(io_error)?;
        let tmp = parent.join(format!(".providers.json.sync.{}.tmp", Uuid::new_v4()));
        let written = (|| -> std::io::Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&tmp, &self.path)
        })();
        if let Err(error) = written {
            if let Err(cleanup) = std::fs::remove_file(&tmp) {
                tracing::debug!(error = %cleanup, "temporary providers.json not removed");
            }
            return Err(io_error(error));
        }
        Ok(())
    }

    /// The operator's lock on the catalog, held while a pass reads and
    /// rewrites it.
    fn lock(&self) -> Result<std::fs::File, ConfigSyncError> {
        let mut name = self
            .path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        name.push(".lock");
        let lock_path = self.path.with_file_name(name);
        if let Some(parent) = lock_path.parent() {
            std::fs::create_dir_all(parent).map_err(io_error)?;
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(io_error)?;
        file.lock().map_err(io_error)?;
        Ok(file)
    }

    fn hash(catalog: &BTreeMap<String, Value>) -> Result<String, ConfigSyncError> {
        let value =
            serde_json::to_value(catalog).map_err(|source| ConfigSyncError::Serialization {
                domain: DOMAIN,
                source,
            })?;
        canonical_json_sha256(DOMAIN, &value)
    }
}

#[async_trait]
impl ConfigSyncDomainHandler for ProvidersDomainHandler {
    fn domain(&self) -> ConfigSyncDomain {
        DOMAIN
    }

    async fn manifest(
        &self,
        _ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainDigest, ConfigSyncError> {
        let catalog = self.read()?;
        Ok(ConfigSyncDomainDigest {
            hash: Self::hash(&catalog)?,
            updated_at: None,
            item_count: catalog.len() as u64,
        })
    }

    async fn export(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainPayload, ConfigSyncError> {
        let providers = self.read()?;
        let held = stamps::hashes(DOMAIN, &providers)?;
        let mut ledger = Ledger::observed(ctx, DOMAIN, &held, &BTreeMap::new(), true).await?;
        ledger.save(ctx).await?;
        Ok(ConfigSyncDomainPayload::Providers(ProvidersDomainPayload {
            hash: Self::hash(&providers)?,
            providers,
            stamps: ledger.stamps(),
        }))
    }

    fn validate(&self, payload: &ConfigSyncDomainPayload) -> Result<(), ConfigSyncError> {
        let ConfigSyncDomainPayload::Providers(p) = payload else {
            return Err(ConfigSyncError::validation(
                "providers",
                "expected providers payload",
            ));
        };
        for (id, definition) in &p.providers {
            if id.is_empty() || definition.get("id").and_then(Value::as_str) != Some(id.as_str()) {
                return Err(ConfigSyncError::validation(
                    "providers.providers",
                    format!("provider `{id}` must carry its own id"),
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
        let ConfigSyncDomainPayload::Providers(p) = payload else {
            return Err(ConfigSyncError::validation(
                "providers",
                "expected providers payload",
            ));
        };
        let _lock = self.lock()?;
        let local = self.read()?;
        let held = stamps::hashes(DOMAIN, &local)?;
        let mut ledger = Ledger::observed(ctx, DOMAIN, &held, &BTreeMap::new(), true).await?;
        // A definition this side cannot take is left out of the merge, so
        // its own (if any) is not mistaken for a newer edit.
        let mut warnings = Vec::new();
        let mut incoming = BTreeMap::new();
        let mut stamps_in = p.stamps.clone();
        for (id, definition) in &p.providers {
            match refused(id, definition, &ctx.here) {
                Some(why) => {
                    warnings.push(why);
                    stamps_in.remove(id);
                }
                None => {
                    incoming.insert(id.clone(), definition.clone());
                }
            }
        }
        let merge = stamps::merge(&mut ledger, &local, &incoming, &stamps_in)?;
        if merge.changes.is_empty() {
            ledger.save(ctx).await?;
            let mut result = DomainApplyResult::unchanged(p.providers.len() as u64);
            result.outcome.warnings = warnings;
            return Ok(result);
        }
        stamps::keep_replaced(ctx, DOMAIN, &merge.replaced).await?;
        let mut catalog = local;
        for (id, definition) in &merge.changes {
            match definition {
                Some(definition) => catalog.insert(id.clone(), definition.clone()),
                None => catalog.remove(id),
            };
        }
        self.write(&catalog)?;
        ledger.save(ctx).await?;
        Ok(DomainApplyResult {
            outcome: DomainApplyOutcome {
                status: DomainApplyStatus::Applied,
                reason: None,
                applied_count: merge.changes.len() as u64,
                skipped_count: 0,
                warnings,
            },
            // The provider registry is built when IronClaw starts.
            restart_required: vec!["providers".to_string()],
        })
    }
}
