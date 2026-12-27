//! Notion MCP package — Notion workspace tools over a hosted MCP server, OAuth
//! credential, host-mediated egress. The tools come from the server once a
//! person has signed in.

use std::borrow::Cow;

use ironclaw_host_api::capability::EffectKind;

use super::{PackageBundle, PackageOnboarding, bytes_asset};

pub(super) const ID: &str = "notion";

const MANIFEST: &str = include_str!("../../../packages/notion-mcp/manifest.toml");

pub(super) fn bundle() -> PackageBundle {
    PackageBundle {
        id: ID,
        display_name: "Notion MCP",
        manifest_toml: Cow::Borrowed(MANIFEST),
        assets: vec![bytes_asset("manifest.toml", MANIFEST.as_bytes())],
        onboarding: Some(PackageOnboarding {
            instructions: "Notion needs OAuth authorization before MCP tools can run.".to_string(),
            credential_instructions: Some(
                "Authorize the Notion workspace that ZLO should access.".to_string(),
            ),
            setup_url: None,
            credential_next_step: "After authorization completes, ZLO finishes Notion \
                installation automatically and publishes its MCP tools."
                .to_string(),
        }),
        // MCP OAuth extension: Dispatch + Network + UseSecret + ExternalWrite.
        trust_effects: Some(vec![
            EffectKind::DispatchCapability,
            EffectKind::Network,
            EffectKind::UseSecret,
            EffectKind::ExternalWrite,
        ]),
    }
}
