//! Core skill types.
//!
//! Contains the data structures for skill manifests, activation criteria,
//! trust levels, and loaded skills.

use std::path::PathBuf;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// Maximum number of keywords allowed per skill to prevent scoring manipulation.
const MAX_KEYWORDS_PER_SKILL: usize = 20;

/// Maximum number of regex patterns allowed per skill.
const MAX_PATTERNS_PER_SKILL: usize = 5;

/// Maximum number of tags allowed per skill to prevent scoring manipulation.
const MAX_TAGS_PER_SKILL: usize = 10;

/// Maximum number of companion skill declarations in `requires.skills`.
/// Maximum length for `setup_marker` paths (bytes). Prevents untrusted
/// skills from injecting excessively long marker strings.
const MAX_SETUP_MARKER_LENGTH: usize = 256;

/// Mirrors `MAX_CHAIN_DEPS` in the host crate's skill_install tool to keep
/// the chain installer's queue size bounded from hostile manifests.
pub const MAX_REQUIRED_SKILLS_PER_MANIFEST: usize = 10;

/// Minimum length for keywords and tags. Short tokens like "a" or "is"
/// match too broadly and can be used to game the scoring system.
const MIN_KEYWORD_TAG_LENGTH: usize = 3;

/// Maximum file size for SKILL.md (64 KiB).
pub const MAX_PROMPT_FILE_SIZE: u64 = 64 * 1024;

/// Trust state for a skill.
///
/// What it gates is **content exposure**, not tool access: the consuming side is
/// `ironclaw_loop_contracts::skill_context::SkillTrustLevel`, which decides
/// whether the model sees a skill's prompt body or only its safe description.
/// Tool authority is owned by `ironclaw_authorization` / `ironclaw_capabilities`
/// and has nothing to do with this enum.
///
/// SAFETY: Variant ordering matters. `Ord` is derived from discriminant values
/// and the security model relies on `Installed < Trusted`. Do NOT reorder
/// variants or change discriminant values without auditing all `min()` /
/// comparison call-sites that take a trust ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillTrust {
    /// Registry/external skill. Lower trust: safe description only.
    Installed = 0,
    /// User-placed skill (local or workspace). Full trust: prompt body visible.
    Trusted = 1,
}

impl std::fmt::Display for SkillTrust {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Installed => write!(f, "installed"),
            Self::Trusted => write!(f, "trusted"),
        }
    }
}

/// Where a skill was loaded from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSource {
    /// Workspace skills directory (<workspace>/skills/).
    Workspace(PathBuf),
    /// User skills directory (~/.ironclaw/skills/).
    User(PathBuf),
    /// Registry-installed skills directory (~/.ironclaw/installed_skills/).
    Installed(PathBuf),
    /// Bundled with the application.
    Bundled(PathBuf),
}

/// Activation criteria parsed from SKILL.md frontmatter `activation` section.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ActivationCriteria {
    /// Keywords that trigger this skill (exact and substring match).
    /// Capped at `MAX_KEYWORDS_PER_SKILL` during loading.
    #[serde(default)]
    pub keywords: Vec<String>,
    /// Keywords that veto this skill — if any match, score is 0 regardless of
    /// keyword/pattern matches. Prevents cross-skill interference.
    #[serde(default)]
    pub exclude_keywords: Vec<String>,
    /// Regex patterns for more complex matching.
    /// Capped at `MAX_PATTERNS_PER_SKILL` during loading.
    #[serde(default)]
    pub patterns: Vec<String>,
    /// Tags for broad category matching.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Maximum context tokens this skill's prompt should consume.
    #[serde(default = "default_max_context_tokens")]
    pub max_context_tokens: usize,
    /// Workspace path that, when present, marks this skill's setup as
    /// complete. The selector excludes the skill from candidates if the
    /// workspace already contains this path.
    ///
    /// Used by **one-time setup skills** (the `*-setup` persona bundles)
    /// so they activate once during onboarding, write the marker as part
    /// of their setup steps, and then never compete for the activation
    /// budget again. Reactive operational skills (commitment-triage,
    /// decision-capture, etc.) leave this field unset and continue to
    /// activate on every matching message.
    ///
    /// To re-trigger setup, delete the marker file from the workspace.
    /// Typical markers are paths the setup skill itself creates as part
    /// of its first run (e.g. `commitments/.developer-setup-complete`
    /// for the developer setup).
    #[serde(default)]
    pub setup_marker: Option<String>,
}

impl ActivationCriteria {
    /// Enforce limits on keywords, patterns, and tags to prevent scoring manipulation.
    ///
    /// Filters out short keywords/tags (< 3 chars) that match too broadly,
    /// then truncates to per-field caps.
    pub fn enforce_limits(&mut self) {
        self.keywords.retain(|k| k.len() >= MIN_KEYWORD_TAG_LENGTH);
        self.keywords.truncate(MAX_KEYWORDS_PER_SKILL);
        self.exclude_keywords
            .retain(|k| k.len() >= MIN_KEYWORD_TAG_LENGTH);
        self.exclude_keywords.truncate(MAX_KEYWORDS_PER_SKILL);
        self.patterns.truncate(MAX_PATTERNS_PER_SKILL);
        self.tags.retain(|t| t.len() >= MIN_KEYWORD_TAG_LENGTH);
        self.tags.truncate(MAX_TAGS_PER_SKILL);

        // Sanitize setup_marker: reject path traversal and enforce length.
        if let Some(ref marker) = self.setup_marker
            && (marker.len() > MAX_SETUP_MARKER_LENGTH || marker.contains(".."))
        {
            self.setup_marker = None;
        }
    }
}

fn default_max_context_tokens() -> usize {
    2000
}

/// Parsed skill manifest from SKILL.md YAML frontmatter.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillManifest {
    /// Skill name (validated against SKILL_NAME_PATTERN).
    pub name: String,
    /// Skill version.
    #[serde(default = "default_version")]
    pub version: String,
    /// Whether this skill participates in automatic (keyword/criteria)
    /// activation. When `false`, the selector excludes it from auto-selection,
    /// but it can still be force-activated by an explicit `$name` / `/name`
    /// mention. Defaults to `true` so existing skills are unaffected.
    #[serde(default = "default_auto_activate")]
    pub auto_activate: bool,
    /// Short description of the skill.
    #[serde(default)]
    pub description: String,
    /// Activation criteria.
    #[serde(default)]
    pub activation: ActivationCriteria,
    /// Gating requirements (binaries, env vars, config files, companion skills).
    #[serde(default)]
    pub requires: GatingRequirements,
}

fn default_version() -> String {
    "0.0.0".to_string()
}

fn default_auto_activate() -> bool {
    true
}

/// Requirements that must be satisfied for a skill to load.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GatingRequirements {
    /// Required binaries that must be on PATH.
    #[serde(default)]
    pub bins: Vec<String>,
    /// Required environment variables that must be set.
    #[serde(default)]
    pub env: Vec<String>,
    /// Required config file paths that must exist.
    #[serde(default)]
    pub config: Vec<String>,
    /// Companion skills that should be installed alongside this one.
    ///
    /// Unlike bins/env/config, these entries are advisory metadata only and do
    /// not currently prevent the skill from loading when missing. This allows
    /// bundle/setup skills to declare which sub-skills they are intended to be
    /// used with (e.g., a `ceo-setup` bundle references
    /// `commitment-triage`, `commitment-digest`, `decision-capture`, etc.).
    ///
    /// Capped at `MAX_REQUIRED_SKILLS_PER_MANIFEST` during parsing via
    /// [`GatingRequirements::enforce_limits`] to keep the chain installer's
    /// queue size bounded from hostile manifests.
    #[serde(default)]
    pub skills: Vec<String>,
}

impl GatingRequirements {
    /// Enforce per-manifest limits on `requires.skills`.
    ///
    /// Called from the parser so hostile or buggy manifests with hundreds of
    /// companion-skill declarations can't cause unbounded queue growth in
    /// the chain installer before the downstream `MAX_CHAIN_DEPS` cap kicks
    /// in.
    pub fn enforce_limits(&mut self) {
        self.skills.truncate(MAX_REQUIRED_SKILLS_PER_MANIFEST);
    }
}

/// A fully loaded skill ready for activation.
#[derive(Debug, Clone)]
pub struct LoadedSkill {
    /// Parsed manifest from YAML frontmatter.
    pub manifest: SkillManifest,
    /// Raw prompt content (markdown body after frontmatter).
    pub prompt_content: String,
    /// Trust state (determined by source location).
    pub trust: SkillTrust,
    /// Where this skill was loaded from.
    pub source: SkillSource,
    /// Pre-compiled regex patterns from activation criteria (compiled at load time).
    pub compiled_patterns: Vec<Regex>,
    /// Pre-computed lowercased keywords for scoring (avoids per-message allocation).
    /// Derived from `manifest.activation.keywords` at load time — do not mutate independently.
    pub lowercased_keywords: Vec<String>,
    /// Pre-computed lowercased exclude keywords for veto scoring.
    /// Derived from `manifest.activation.exclude_keywords` at load time.
    pub lowercased_exclude_keywords: Vec<String>,
    /// Pre-computed lowercased tags for scoring (avoids per-message allocation).
    /// Derived from `manifest.activation.tags` at load time — do not mutate independently.
    pub lowercased_tags: Vec<String>,
}

impl LoadedSkill {
    /// Get the skill name.
    pub fn name(&self) -> &str {
        &self.manifest.name
    }

    /// Compile regex patterns from activation criteria. Invalid or oversized patterns
    /// are logged and skipped. A size limit of 64 KiB is imposed on compiled regex
    /// state to prevent ReDoS via pathological patterns.
    pub fn compile_patterns(patterns: &[String]) -> Vec<Regex> {
        /// Maximum compiled regex size (64 KiB) to prevent ReDoS.
        const MAX_REGEX_SIZE: usize = 1 << 16;

        patterns
            .iter()
            .filter_map(|p| {
                match regex::RegexBuilder::new(p)
                    .size_limit(MAX_REGEX_SIZE)
                    .build()
                {
                    Ok(re) => Some(re),
                    Err(e) => {
                        tracing::warn!("Invalid activation regex pattern '{}': {}", p, e);
                        None
                    }
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_skill_trust_ordering() {
        assert!(SkillTrust::Installed < SkillTrust::Trusted);
    }

    #[test]
    fn test_skill_trust_display() {
        assert_eq!(SkillTrust::Installed.to_string(), "installed");
        assert_eq!(SkillTrust::Trusted.to_string(), "trusted");
    }

    #[test]
    fn test_enforce_limits_filters_short_keywords() {
        let mut criteria = ActivationCriteria {
            keywords: vec!["a".into(), "be".into(), "cat".into(), "dog".into()],
            tags: vec!["x".into(), "foo".into(), "ab".into(), "bar".into()],
            ..Default::default()
        };
        criteria.enforce_limits();
        assert_eq!(criteria.keywords, vec!["cat", "dog"]);
        assert_eq!(criteria.tags, vec!["foo", "bar"]);
    }

    #[test]
    fn test_activation_criteria_enforce_limits() {
        let mut keywords: Vec<String> = vec!["a".into(), "bb".into()];
        keywords.extend((0..25).map(|i| format!("keyword{}", i)));

        let patterns: Vec<String> = (0..8).map(|i| format!("pattern{}", i)).collect();

        let mut tags: Vec<String> = vec!["x".into(), "ab".into()];
        tags.extend((0..15).map(|i| format!("tag{}", i)));

        let mut criteria = ActivationCriteria {
            keywords,
            patterns,
            tags,
            ..Default::default()
        };

        criteria.enforce_limits();

        assert!(
            !criteria
                .keywords
                .iter()
                .any(|k| k.len() < MIN_KEYWORD_TAG_LENGTH),
            "keywords shorter than {} chars should be filtered out",
            MIN_KEYWORD_TAG_LENGTH
        );
        assert_eq!(
            criteria.keywords.len(),
            MAX_KEYWORDS_PER_SKILL,
            "keywords should be capped at {}",
            MAX_KEYWORDS_PER_SKILL
        );

        assert_eq!(
            criteria.patterns.len(),
            MAX_PATTERNS_PER_SKILL,
            "patterns should be capped at {}",
            MAX_PATTERNS_PER_SKILL
        );
        for (i, pattern) in criteria.patterns.iter().enumerate() {
            assert_eq!(pattern, &format!("pattern{i}"));
        }

        assert!(
            !criteria
                .tags
                .iter()
                .any(|t| t.len() < MIN_KEYWORD_TAG_LENGTH),
            "tags shorter than {} chars should be filtered out",
            MIN_KEYWORD_TAG_LENGTH
        );
        assert_eq!(
            criteria.tags.len(),
            MAX_TAGS_PER_SKILL,
            "tags should be capped at {}",
            MAX_TAGS_PER_SKILL
        );
    }

    #[test]
    fn test_compile_patterns() {
        let patterns = vec![
            r"(?i)\bwrite\b".to_string(),
            "[invalid".to_string(),
            r"(?i)\bedit\b".to_string(),
        ];
        let compiled = LoadedSkill::compile_patterns(&patterns);
        assert_eq!(compiled.len(), 2);
    }

    #[test]
    fn test_parse_requires() {
        let yaml = r#"
name: test-skill
requires:
  bins: ["vale"]
  env: ["VALE_CONFIG"]
  config: ["/etc/vale.ini"]
  skills: ["commitment-triage", "commitment-digest"]
"#;
        let manifest: SkillManifest = serde_norway::from_str(yaml).expect("parse failed");
        assert_eq!(manifest.requires.bins, vec!["vale"]);
        assert_eq!(manifest.requires.env, vec!["VALE_CONFIG"]);
        assert_eq!(manifest.requires.config, vec!["/etc/vale.ini"]);
        assert_eq!(
            manifest.requires.skills,
            vec!["commitment-triage", "commitment-digest"]
        );
    }

    /// Files written for the removed skill sign-in feature still load.
    #[test]
    fn test_parse_manifest_ignores_a_credentials_block() {
        let yaml = r#"
name: old-skill
description: Declares credentials nothing reads
credentials:
  - name: github_token
    provider: github
"#;
        let manifest: SkillManifest = serde_norway::from_str(yaml).expect("parse failed");
        assert_eq!(manifest.name, "old-skill");
    }

    #[test]
    fn enforce_limits_rejects_setup_marker_with_path_traversal() {
        let mut criteria = ActivationCriteria {
            setup_marker: Some("../etc/passwd".into()),
            ..Default::default()
        };
        criteria.enforce_limits();
        assert!(criteria.setup_marker.is_none());
    }

    #[test]
    fn enforce_limits_rejects_oversized_setup_marker() {
        let mut criteria = ActivationCriteria {
            setup_marker: Some("a".repeat(MAX_SETUP_MARKER_LENGTH + 1)),
            ..Default::default()
        };
        criteria.enforce_limits();
        assert!(criteria.setup_marker.is_none());
    }

    #[test]
    fn enforce_limits_preserves_valid_setup_marker() {
        let mut criteria = ActivationCriteria {
            setup_marker: Some("commitments/.developer-setup-complete".into()),
            ..Default::default()
        };
        criteria.enforce_limits();
        assert_eq!(
            criteria.setup_marker.as_deref(),
            Some("commitments/.developer-setup-complete")
        );
    }
}
