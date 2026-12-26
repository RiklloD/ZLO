//! The open desktop app's own preferences (theme, wallpaper, text size, …).
//!
//! The app keeps them in a file of its own on the computer it runs on; the
//! engine holds none of them. So it asks: a question goes out on the mission
//! stream ([`AppSettingsAsk`], in a `MissionHintEvent`), the app that is
//! connected makes the change through its Settings page's own code, if one is
//! asked for, and answers with what it has now ([`AppSettingsAnswer`]).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::descriptors::ProductSurfaceCommandDescriptor;
use crate::mission::MissionAck;

/// One preference, set to `value`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettingChange {
    pub key: String,
    pub value: Value,
}

/// What to ask the app; no change: only what it has.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettingsRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<AppSettingChange>,
}

/// [`AppSettingsRequest`] as it reaches the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettingsAsk {
    pub ask_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<AppSettingChange>,
}

/// One preference as the app has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSetting {
    pub key: String,
    pub value: Value,
    #[serde(default)]
    pub about: String,
    /// The values it may have; empty: what it may be is in `about`.
    #[serde(default)]
    pub options: Vec<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettingsAnswer {
    pub ask_id: String,
    #[serde(default)]
    pub settings: Vec<AppSetting>,
    /// Why the change was not made, in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

pub const APP_SETTINGS_ASK_COMMAND_ID: &str = "app.settings.ask";
/// Asks the person's open app and waits a moment for it. No route leads here.
pub const APP_SETTINGS_ASK_COMMAND: ProductSurfaceCommandDescriptor<
    AppSettingsRequest,
    AppSettingsAnswer,
> = ProductSurfaceCommandDescriptor::new(APP_SETTINGS_ASK_COMMAND_ID);

pub const APP_SETTINGS_ANSWER_COMMAND_ID: &str = "app.settings.answer";
/// `POST /api/webchat/v2/app/settings/answer`: the app's answer.
pub const APP_SETTINGS_ANSWER_COMMAND: ProductSurfaceCommandDescriptor<
    AppSettingsAnswer,
    MissionAck,
> = ProductSurfaceCommandDescriptor::new(APP_SETTINGS_ANSWER_COMMAND_ID);
