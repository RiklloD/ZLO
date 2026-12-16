//! `config` domain handler: portable sections of `config.toml`.
//!
//! Machine-local sections (`[boot]`, `[identity]`, `[storage]`, `[webui]`,
//! `[remote]`, `[update]`, `[runner]`, `[drivers]`, `[harness]`) and the
//! `[llm.default]` slot are never exported and never overwritten on apply.
//! A section that became machine-local keeps no stamp here, so no dated
//! removal of it reaches an older peer (which would drop its own copy).
//! Each portable section is one item: a section edited on either computer
//! moves to the other, the later edit wins, and a removed section is
//! removed on the other side too (`stamps`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use ironclaw_config::{
    PortableConfigSections, RebornConfigFile, apply_portable_config_file,
    extract_portable_sections, is_machine_local_section, validate_portable_sections,
};
use ironclaw_product_contracts::config_sync::{
    ConfigDomainPayload, ConfigSyncDomain, ConfigSyncDomainDigest, ConfigSyncDomainPayload,
    DomainApplyOutcome, DomainApplyStatus,
};
use serde_json::Value;

use super::stamps::{self, Ledger};
use super::{
    ConfigSyncContext, ConfigSyncDomainHandler, ConfigSyncError, DomainApplyResult,
    canonical_json_sha256, rewrite_json_strings,
};

const DOMAIN: ConfigSyncDomain = ConfigSyncDomain::Config;

pub struct ConfigDomainHandler {
    config_path: PathBuf,
}

impl ConfigDomainHandler {
    pub fn new(config_path: PathBuf) -> Self {
        Self { config_path }
    }

    fn read_portable_sections(
        &self,
    ) -> Result<(PortableConfigSections, Option<DateTime<Utc>>), ConfigSyncError> {
        let updated_at = std::fs::metadata(&self.config_path)
            .ok()
            .and_then(|meta| meta.modified().ok())
            .map(DateTime::<Utc>::from);
        let file =
            RebornConfigFile::load(&self.config_path).map_err(|error| ConfigSyncError::Store {
                domain: ConfigSyncDomain::Config,
                reason: error.to_string(),
            })?;
        let portable = match file.as_ref() {
            Some(file) => {
                extract_portable_sections(file).map_err(|error| ConfigSyncError::Store {
                    domain: ConfigSyncDomain::Config,
                    reason: error.to_string(),
                })?
            }
            None => PortableConfigSections::default(),
        };
        Ok((portable, updated_at))
    }

    fn portable_to_normalized_map(
        portable: &PortableConfigSections,
        ctx: &ConfigSyncContext,
    ) -> Result<BTreeMap<String, Value>, ConfigSyncError> {
        let value =
            serde_json::to_value(portable).map_err(|source| ConfigSyncError::Serialization {
                domain: ConfigSyncDomain::Config,
                source,
            })?;
        let rewritten = rewrite_json_strings(&value, &ctx.to_tokens_rewrite());
        let Some(obj) = rewritten.as_object() else {
            return Ok(BTreeMap::new());
        };
        let mut out = BTreeMap::new();
        for (k, v) in obj {
            // Drop null or empty tables so absent vs empty compare identically.
            if v.is_null() || matches!(v, Value::Object(m) if m.is_empty()) {
                continue;
            }
            out.insert(k.clone(), v.clone());
        }
        Ok(out)
    }

    /// True when the raw `config.toml` still has an `[llm]` table (for
    /// example `[llm.default]` alone). Used so upgrading a default-only node
    /// drops its legacy `llm` stamp instead of turning it into a removal
    /// tombstone that would wipe another computer's `[llm]` section.
    fn has_local_llm_table(&self) -> bool {
        let Ok(raw) = std::fs::read_to_string(&self.config_path) else {
            return false;
        };
        toml::from_str::<toml::Table>(&raw)
            .ok()
            .is_some_and(|table| table.contains_key("llm"))
    }

    /// This domain's record, brought up to date with `held`. Records of a
    /// machine-local section (left from when it still travelled) are
    /// dropped instead of turning into a dated removal.
    async fn ledger(
        &self,
        ctx: &ConfigSyncContext,
        held: &BTreeMap<String, String>,
    ) -> Result<Ledger, ConfigSyncError> {
        let mut ledger = Ledger::observed(ctx, DOMAIN, held, &BTreeMap::new(), true).await?;
        let drop_llm = !held.contains_key("llm") && self.has_local_llm_table();
        ledger.forget_where(|k| is_machine_local_section(k) || (drop_llm && k == "llm"));
        Ok(ledger)
    }

    fn sections_map_to_portable(
        sections: &BTreeMap<String, Value>,
        ctx: Option<&ConfigSyncContext>,
    ) -> Result<PortableConfigSections, ConfigSyncError> {
        let mut value =
            serde_json::to_value(sections).map_err(|source| ConfigSyncError::Serialization {
                domain: ConfigSyncDomain::Config,
                source,
            })?;
        if let Some(ctx) = ctx {
            value = rewrite_json_strings(&value, &ctx.from_tokens_rewrite());
        }
        serde_json::from_value(value).map_err(|error| {
            ConfigSyncError::validation(
                "config.sections",
                format!("invalid or non-portable config section: {error}"),
            )
        })
    }
}

#[async_trait]
impl ConfigSyncDomainHandler for ConfigDomainHandler {
    fn domain(&self) -> ConfigSyncDomain {
        ConfigSyncDomain::Config
    }

    async fn manifest(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainDigest, ConfigSyncError> {
        let (portable, updated_at) = self.read_portable_sections()?;
        let sections = Self::portable_to_normalized_map(&portable, ctx)?;
        let value =
            serde_json::to_value(&sections).map_err(|source| ConfigSyncError::Serialization {
                domain: ConfigSyncDomain::Config,
                source,
            })?;
        let hash = canonical_json_sha256(ConfigSyncDomain::Config, &value)?;
        Ok(ConfigSyncDomainDigest {
            hash,
            updated_at,
            item_count: sections.len() as u64,
        })
    }

    async fn export(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainPayload, ConfigSyncError> {
        let (portable, _) = self.read_portable_sections()?;
        let sections = Self::portable_to_normalized_map(&portable, ctx)?;
        let value =
            serde_json::to_value(&sections).map_err(|source| ConfigSyncError::Serialization {
                domain: ConfigSyncDomain::Config,
                source,
            })?;
        let hash = canonical_json_sha256(ConfigSyncDomain::Config, &value)?;
        let held = stamps::hashes(DOMAIN, &sections)?;
        let mut ledger = self.ledger(ctx, &held).await?;
        ledger.save(ctx).await?;
        Ok(ConfigSyncDomainPayload::Config(ConfigDomainPayload {
            hash,
            sections,
            stamps: ledger.stamps(),
        }))
    }

    fn validate(&self, payload: &ConfigSyncDomainPayload) -> Result<(), ConfigSyncError> {
        let ConfigSyncDomainPayload::Config(config_payload) = payload else {
            return Err(ConfigSyncError::validation(
                "config",
                "expected config payload",
            ));
        };
        let portable = Self::sections_map_to_portable(&config_payload.sections, None)?;
        validate_portable_sections(&portable)
            .map_err(|error| ConfigSyncError::validation("config.sections", error.to_string()))
    }

    async fn apply(
        &self,
        ctx: &ConfigSyncContext,
        payload: &ConfigSyncDomainPayload,
    ) -> Result<DomainApplyResult, ConfigSyncError> {
        let ConfigSyncDomainPayload::Config(config_payload) = payload else {
            return Err(ConfigSyncError::validation(
                "config",
                "expected config payload",
            ));
        };
        let (portable, _) = self.read_portable_sections()?;
        let local = Self::portable_to_normalized_map(&portable, ctx)?;
        let held = stamps::hashes(DOMAIN, &local)?;
        let mut ledger = self.ledger(ctx, &held).await?;
        let prior = ledger.clone();
        // An older peer still stamps sections that are machine-local here:
        // its stamps (removals included) say nothing about this computer.
        let their_stamps: BTreeMap<String, i64> = config_payload
            .stamps
            .iter()
            .filter(|(section, _)| !is_machine_local_section(section))
            .map(|(section, at)| (section.clone(), *at))
            .collect();
        let merge = stamps::merge(&mut ledger, &local, &config_payload.sections, &their_stamps)?;
        if merge.changes.is_empty() {
            ledger.save(ctx).await?;
            return Ok(DomainApplyResult::unchanged(
                config_payload.sections.len() as u64
            ));
        }
        stamps::keep_replaced(ctx, DOMAIN, &merge.replaced).await?;
        let mut merged = local;
        for (section, value) in merge.changes.clone() {
            match value {
                Some(value) => merged.insert(section, value),
                None => merged.remove(&section),
            };
        }
        let incoming = Self::sections_map_to_portable(&merged, Some(ctx))?;
        let result = apply_portable_config_file(&self.config_path, &incoming).map_err(|error| {
            ConfigSyncError::Store {
                domain: ConfigSyncDomain::Config,
                reason: error.to_string(),
            }
        })?;

        // A section this side refused (a loopback address, a sign-in) keeps
        // its own text, and its record stays as it was: what stayed is not
        // an edit made here.
        let (after, _) = self.read_portable_sections()?;
        let after = stamps::hashes(DOMAIN, &Self::portable_to_normalized_map(&after, ctx)?)?;
        for (section, value) in &merge.changes {
            let wanted = value
                .as_ref()
                .map(|v| stamps::item_hash(DOMAIN, v))
                .transpose()?;
            if after.get(section) != wanted.as_ref() {
                ledger.restore(&prior, section);
            }
        }
        ledger.save(ctx).await?;
        if !result.changed {
            let mut unchanged = DomainApplyResult::unchanged(config_payload.sections.len() as u64);
            unchanged.outcome.warnings = result.warnings;
            return Ok(unchanged);
        }

        let applied_count =
            (result.changes.live.len() + result.changes.restart_required.len()) as u64;
        Ok(DomainApplyResult {
            outcome: DomainApplyOutcome {
                status: DomainApplyStatus::Applied,
                reason: None,
                applied_count: applied_count.max(1),
                skipped_count: 0,
                warnings: result.warnings,
            },
            restart_required: result.changes.restart_required,
        })
    }
}
