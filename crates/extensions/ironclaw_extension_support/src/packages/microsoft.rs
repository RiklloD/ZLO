//! Microsoft 365 package family: Outlook, OneDrive and Teams, each a WASM guest
//! over Microsoft Graph. They share the `microsoft` account and the Entra app
//! an operator adds; each asks only for the scopes of its own tools.

use std::borrow::Cow;

use ironclaw_host_api::capability::EffectKind;

use super::{PackageAsset, PackageBundle, PackageOnboarding, bytes_asset};

pub(super) const OUTLOOK_ID: &str = "outlook";
pub(super) const ONEDRIVE_ID: &str = "onedrive";
pub(super) const TEAMS_ID: &str = "microsoft-teams";

macro_rules! microsoft_package {
    ($id:literal, $wasm:literal, [$($tool:literal),+ $(,)?]) => {{
        const MANIFEST: &str = include_str!(concat!("../../../packages/", $id, "/manifest.toml"));
        (MANIFEST, vec![
            bytes_asset("manifest.toml", MANIFEST.as_bytes()),
            bytes_asset(
                concat!("wasm/", $wasm),
                include_bytes!(concat!("../../../packages/", $id, "/wasm/", $wasm)),
            ),
            $(
                bytes_asset(
                    concat!("schemas/", $id, "/", $tool, ".input.v1.json"),
                    include_bytes!(concat!("../../../packages/", $id, "/schemas/", $id, "/", $tool, ".input.v1.json")),
                ),
                bytes_asset(
                    concat!("prompts/", $id, "/", $tool, ".md"),
                    include_bytes!(concat!("../../../packages/", $id, "/prompts/", $id, "/", $tool, ".md")),
                ),
            )+
        ])
    }};
}

fn bundle(
    id: &'static str,
    display_name: &'static str,
    (manifest, assets): (&'static str, Vec<PackageAsset>),
) -> PackageBundle {
    PackageBundle {
        id,
        display_name,
        manifest_toml: Cow::Borrowed(manifest),
        assets,
        onboarding: Some(PackageOnboarding {
            instructions: format!("Sign in to Microsoft to use {display_name}."),
            credential_instructions: Some(format!(
                "Sign in to the Microsoft account ZLO should use for {display_name}."
            )),
            setup_url: None,
            credential_next_step: format!(
                "{display_name}'s tools are ready as soon as you have signed in."
            ),
        }),
        // OAuth-backed Graph access with writes, as the Google family has.
        trust_effects: Some(vec![
            EffectKind::DispatchCapability,
            EffectKind::Network,
            EffectKind::UseSecret,
            EffectKind::ExternalWrite,
        ]),
    }
}

pub(super) fn outlook_bundle() -> PackageBundle {
    bundle(
        OUTLOOK_ID,
        "Outlook",
        microsoft_package!(
            "outlook",
            "outlook_tool.wasm",
            [
                "list_messages",
                "get_message",
                "create_draft",
                "send_message",
                "reply_to_message",
                "trash_message",
                "list_events",
                "create_event",
                "update_event",
                "delete_event",
                "search_people"
            ]
        ),
    )
}

pub(super) fn onedrive_bundle() -> PackageBundle {
    bundle(
        ONEDRIVE_ID,
        "OneDrive",
        microsoft_package!(
            "onedrive",
            "onedrive_tool.wasm",
            [
                "search_files",
                "list_folder",
                "get_file",
                "download_file",
                "upload_file",
                "create_folder",
                "update_file",
                "share_file",
                "delete_file"
            ]
        ),
    )
}

pub(super) fn teams_bundle() -> PackageBundle {
    bundle(
        TEAMS_ID,
        "Microsoft Teams",
        microsoft_package!(
            "microsoft-teams",
            "microsoft_teams_tool.wasm",
            [
                "list_chats",
                "list_chat_messages",
                "send_chat_message",
                "list_teams",
                "list_channels",
                "send_channel_message"
            ]
        ),
    )
}
