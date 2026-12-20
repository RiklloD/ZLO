//! `config` domain handler: portable sections of `config.toml`.
//!
//! Machine-local sections (`[boot]`, `[identity]`, `[storage]`, `[webui]`,
//! `[remote]`, `[update]`, `[runner]`, `[drivers]`, `[harness]`) are never
//! exported and never overwritten on apply. The `[llm.default]` slot travels
//! as its own item (`llm.default`), and the receiver takes it only when the
//! provider it names is ready there; otherwise it keeps its own default.
//! A section that became machine-local keeps no stamp here, so no dated
//! removal of it reaches an older peer (which would drop its own copy).
//! Each portable section is one item: a section edited on either computer
//! moves to the other, the later edit wins, and a removed section is
//! removed on the other side too (`stamps`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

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
use ironclaw_product_contracts::operator_llm::NativeModelRoutes;
use serde_json::{Map, Value};

use super::stamps::{self, Ledger};
use super::{
    ConfigSyncContext, ConfigSyncDomainHandler, ConfigSyncError, DomainApplyResult,
    canonical_json_sha256, rewrite_json_strings,
};

const DOMAIN: ConfigSyncDomain = ConfigSyncDomain::Config;
/// `[llm.default]` as an item of its own: stamped apart from the rest of
/// `[llm]`, so a receiver that keeps its own default does not hold an
/// `[llm]` that reads as an edit made there (and send it back).
const LLM_DEFAULT_ITEM: &str = "llm.default";

/// Sections to items: the `[llm.default]` slot becomes [`LLM_DEFAULT_ITEM`].
fn to_items(mut sections: BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    if let Some(Value::Object(llm)) = sections.get_mut("llm")
        && let Some(slot) = llm.remove("default")
    {
        if llm.is_empty() {
            sections.remove("llm");
        }
        sections.insert(LLM_DEFAULT_ITEM.to_string(), slot);
    }
    sections
}

/// Items back to sections (the inverse of [`to_items`]).
fn to_sections(mut items: BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    if let Some(slot) = items.remove(LLM_DEFAULT_ITEM)
        && let Value::Object(llm) = items
            .entry("llm".to_string())
            .or_insert_with(|| Value::Object(Map::new()))
    {
        llm.insert("default".to_string(), slot);
    }
    items
}

pub struct ConfigDomainHandler {
    config_path: PathBuf,
    /// Says whether a provider is set up here; without it no incoming
    /// default model is taken.
    routes: Option<Arc<dyn NativeModelRoutes>>,
}

impl ConfigDomainHandler {
    pub fn new(config_path: PathBuf) -> Self {
        Self {
            config_path,
            routes: None,
        }
    }

    pub fn with_provider_routes(mut self, routes: Arc<dyn NativeModelRoutes>) -> Self {
        self.routes = Some(routes);
        self
    }

    async fn provider_ready(&self, provider_id: &str) -> bool {
        match &self.routes {
            Some(routes) => routes.provider_ready(provider_id).await,
            None => false,
        }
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
        let held = stamps::hashes(DOMAIN, &to_items(sections.clone()))?;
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
        let local = to_items(Self::portable_to_normalized_map(&portable, ctx)?);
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
        let incoming = to_items(config_payload.sections.clone());
        let mut merge = stamps::merge(&mut ledger, &local, &incoming, &their_stamps)?;
        let mut warnings = Vec::new();
        if let Some(slot) = merge.changes.get(LLM_DEFAULT_ITEM) {
            let provider = slot
                .as_ref()
                .and_then(|slot| slot.get("provider_id"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let ready = match &provider {
                Some(id) => self.provider_ready(id).await,
                None => false,
            };
            if !ready {
                merge.changes.remove(LLM_DEFAULT_ITEM);
                merge.replaced.retain(|(key, _)| key != LLM_DEFAULT_ITEM);
                ledger.restore(&prior, LLM_DEFAULT_ITEM);
                warnings.push(format!(
                    "kept this computer's default model: {} is not set up here",
                    provider
                        .as_deref()
                        .unwrap_or("the other computer's provider")
                ));
            }
        }
        if merge.changes.is_empty() {
            ledger.save(ctx).await?;
            let mut unchanged = DomainApplyResult::unchanged(config_payload.sections.len() as u64);
            unchanged.outcome.warnings = warnings;
            return Ok(unchanged);
        }
        stamps::keep_replaced(ctx, DOMAIN, &merge.replaced).await?;
        let mut merged = local;
        for (section, value) in merge.changes.clone() {
            match value {
                Some(value) => merged.insert(section, value),
                None => merged.remove(&section),
            };
        }
        let incoming = Self::sections_map_to_portable(&to_sections(merged), Some(ctx))?;
        let mut result =
            apply_portable_config_file(&self.config_path, &incoming).map_err(|error| {
                ConfigSyncError::Store {
                    domain: ConfigSyncDomain::Config,
                    reason: error.to_string(),
                }
            })?;

        // A section this side refused (a loopback address, a sign-in) keeps
        // its own text, and its record stays as it was: what stayed is not
        // an edit made here.
        let (after, _) = self.read_portable_sections()?;
        let after = stamps::hashes(
            DOMAIN,
            &to_items(Self::portable_to_normalized_map(&after, ctx)?),
        )?;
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
        result.warnings.extend(warnings);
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

#[cfg(test)]
mod tests {
    use super::*;
    use ironclaw_host_api::ids::{TenantId, UserId};
    use ironclaw_product_contracts::operator_llm::NativeModelRoute;
    use ironclaw_product_contracts::surface::ProductSurfaceCaller;

    /// Only `openai_codex` is set up on this computer.
    struct CodexOnly;

    #[async_trait]
    impl NativeModelRoutes for CodexOnly {
        async fn routes(&self) -> Vec<NativeModelRoute> {
            Vec::new()
        }
        async fn provider_ready(&self, provider_id: &str) -> bool {
            provider_id == "openai_codex"
        }
    }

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
            here: "this computer".into(),
            notes: Arc::new(super::super::notes::SettingsNotes::new(Arc::new(
                ironclaw_filesystem::InMemoryBackend::new(),
            ))),
        }
    }

    fn handler(dir: &tempfile::TempDir, name: &str, text: &str) -> ConfigDomainHandler {
        let path = dir.path().join(name);
        std::fs::write(&path, text).expect("write config");
        ConfigDomainHandler::new(path).with_provider_routes(Arc::new(CodexOnly))
    }

    fn default_provider(handler: &ConfigDomainHandler) -> Option<String> {
        RebornConfigFile::load(&handler.config_path)
            .expect("load")
            .and_then(|file| file.llm)
            .and_then(|llm| llm.get("default").and_then(|s| s.provider_id.clone()))
    }

    /// The other computer's `[llm.default]` is taken when its provider is
    /// ready here, and kept out (the own one stays, with a warning) when it
    /// is not; the other `[llm]` slots arrive either way, and a kept default
    /// is not sent back as an edit made here.
    #[tokio::test]
    async fn an_incoming_default_model_is_taken_only_for_a_provider_ready_here() {
        let dir = tempfile::tempdir().expect("tempdir");
        let here = "[llm.default]\nprovider_id = \"antigravity\"\n";
        for (provider, taken) in [("openai_codex", true), ("anthropic", false)] {
            // Both start on the same default; then the Mac picks another.
            let mac = handler(&dir, "mac.toml", here);
            let fedora = handler(&dir, "fedora.toml", here);
            let (mac_ctx, fedora_ctx) = (ctx(), ctx());
            mac.export(&mac_ctx).await.expect("mac first look");
            fedora.export(&fedora_ctx).await.expect("fedora first look");
            std::fs::write(
                &mac.config_path,
                format!(
                    "[llm.default]\nprovider_id = \"{provider}\"\nmodel = \"m\"\n\n\
                     [llm.mission]\nprovider_id = \"anthropic\"\n"
                ),
            )
            .expect("edit mac");
            let payload = mac.export(&mac_ctx).await.expect("export");
            let result = fedora.apply(&fedora_ctx, &payload).await.expect("apply");

            let expected = if taken { provider } else { "antigravity" };
            assert_eq!(default_provider(&fedora).as_deref(), Some(expected));
            let mission = RebornConfigFile::load(&fedora.config_path)
                .expect("load")
                .and_then(|f| f.llm)
                .and_then(|l| l.get("mission").and_then(|s| s.provider_id.clone()));
            assert_eq!(mission.as_deref(), Some("anthropic"), "other slots arrive");
            assert_eq!(
                result
                    .outcome
                    .warnings
                    .iter()
                    .any(|w| w.contains("default model")),
                !taken,
                "{:?}",
                result.outcome.warnings
            );

            // Back to the Mac: its default is never replaced by Fedora's.
            let back = fedora.export(&fedora_ctx).await.expect("export back");
            mac.apply(&mac_ctx, &back).await.expect("apply back");
            assert_eq!(default_provider(&mac).as_deref(), Some(provider));
        }
    }
}
