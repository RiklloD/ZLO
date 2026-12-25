//! The settings an agent may name, and what a new value for each must look
//! like. A change is checked in full here, before anybody is asked about it.

use std::fmt;

use ironclaw_product_contracts::extension_settings::ExtensionSettingSetRequest;
use ironclaw_product_contracts::operator_llm::{SetActiveLlmRequest, SetUserModelPolicyRequest};
use ironclaw_product_contracts::product_wire::{
    RebornSetNotificationChannelsRequest, SettingsToolPermissionState,
};
use ironclaw_product_contracts::profiles::ProfileSettings;
use ironclaw_product_contracts::skill_listing::{
    RebornSkillListingPinRequest, RebornSkillListingState,
};
use ironclaw_product_contracts::task_models::{BackgroundTask, TaskModelChoice};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::refuse;
use crate::orchestration::nova_tools::Refusal;

/// Longest key, in characters.
const MAX_KEY_CHARS: usize = 256;
/// Characters of a new value the person sees before they allow it.
const SHOWN_NEW_CHARS: usize = 1500;
/// Characters of the value it replaces.
const SHOWN_OLD_CHARS: usize = 240;

/// One editable field of a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ProfileField {
    pub(super) name: &'static str,
    /// Only names, sorts or picks a model. Every other field decides what the
    /// profile's agents are told or may reach.
    ordinary: bool,
}

const fn field(name: &'static str, ordinary: bool) -> ProfileField {
    ProfileField { name, ordinary }
}

/// Every field of [`ProfileSettings`] (`tests` holds the two together).
pub(super) const PROFILE_FIELDS: [ProfileField; 13] = [
    field("display_name", true),
    field("section", true),
    field("about", true),
    field("default_provider", true),
    field("default_model", true),
    field("hidden_skills", true),
    field("soul", false),
    field("allowed_capabilities", false),
    field("enabled_mcp_servers", false),
    field("working_folder", false),
    field("supermemory", false),
    field("approval_mode", false),
    field("private_to_nova", false),
];

/// One setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Key {
    AutoApprove,
    Tool(String),
    Profile { id: String, field: ProfileField },
    DefaultModel,
    Provider(String),
    ModelPolicy,
    ModelPreference,
    TaskModel(BackgroundTask),
    SkillsLearned,
    SkillAutoActivate(String),
    SkillListing(String),
    Extension { extension: String, setting: String },
    NotificationChannels,
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AutoApprove => f.write_str("agent.auto_approve_tools"),
            Self::Tool(id) => write!(f, "tool.{id}"),
            Self::Profile { id, field } => write!(f, "profile.{id}.{}", field.name),
            Self::DefaultModel => f.write_str("llm.default"),
            Self::Provider(id) => write!(f, "llm.provider.{id}"),
            Self::ModelPolicy => f.write_str("llm.model_policy"),
            Self::ModelPreference => f.write_str("llm.model_preference"),
            Self::TaskModel(BackgroundTask::ThreadTitles) => f.write_str("llm.task.thread_titles"),
            Self::TaskModel(BackgroundTask::Outcomes) => f.write_str("llm.task.outcomes"),
            Self::SkillsLearned => f.write_str("skills.auto_activate_learned"),
            Self::SkillAutoActivate(name) => write!(f, "skill.{name}.auto_activate"),
            Self::SkillListing(name) => write!(f, "skill.{name}.listing"),
            Self::Extension { extension, setting } => write!(f, "extension.{extension}.{setting}"),
            Self::NotificationChannels => f.write_str("notifications.channels"),
        }
    }
}

impl Key {
    pub(super) fn parse(raw: &str) -> Result<Self, Refusal> {
        let raw = raw.trim();
        // A key is shown on the approval card: it stays one line.
        if raw.chars().count() > MAX_KEY_CHARS || raw.chars().any(char::is_control) {
            return Err(refuse("invalid_key", "That is not a setting's key."));
        }
        Self::known(raw).ok_or_else(|| {
            refuse(
                "unknown_setting",
                format!("There is no setting `{raw}`. zlo_settings lists the ones there are."),
            )
        })
    }

    fn known(raw: &str) -> Option<Self> {
        let named = |name: &str| (!name.is_empty()).then(|| name.to_string());
        Some(match raw {
            "agent.auto_approve_tools" => Self::AutoApprove,
            "llm.default" => Self::DefaultModel,
            "llm.model_policy" => Self::ModelPolicy,
            "llm.model_preference" => Self::ModelPreference,
            "llm.task.thread_titles" => Self::TaskModel(BackgroundTask::ThreadTitles),
            "llm.task.outcomes" => Self::TaskModel(BackgroundTask::Outcomes),
            "skills.auto_activate_learned" => Self::SkillsLearned,
            "notifications.channels" => Self::NotificationChannels,
            _ => {
                let (area, rest) = raw.split_once('.')?;
                match area {
                    "tool" => Self::Tool(named(rest)?),
                    "llm" => Self::Provider(named(rest.strip_prefix("provider.")?)?),
                    "profile" => {
                        let (id, name) = rest.split_once('.')?;
                        let field = PROFILE_FIELDS.into_iter().find(|f| f.name == name)?;
                        Self::Profile {
                            id: named(id)?,
                            field,
                        }
                    }
                    // A skill's name may have dots of its own.
                    "skill" => match rest.rsplit_once('.')? {
                        (name, "auto_activate") => Self::SkillAutoActivate(named(name)?),
                        (name, "listing") => Self::SkillListing(named(name)?),
                        _ => return None,
                    },
                    // So may a setting's; an extension's id has none.
                    "extension" => {
                        let (extension, setting) = rest.split_once('.')?;
                        Self::Extension {
                            extension: named(extension)?,
                            setting: named(setting)?,
                        }
                    }
                    _ => return None,
                }
            }
        })
    }

    /// Shared by everybody on this installation: only its operator's agents
    /// see or change it, as in Settings.
    pub(super) fn operator_only(&self) -> bool {
        matches!(
            self,
            Self::DefaultModel | Self::Provider(_) | Self::ModelPolicy | Self::TaskModel(_)
        )
    }

    /// Decides what agents may do, are told, or where a stored key is sent:
    /// the person allows each change themselves, on Full access too.
    pub(super) fn always_asks(&self) -> bool {
        match self {
            Self::AutoApprove | Self::Tool(_) | Self::Provider(_) => true,
            Self::Profile { field, .. } => !field.ordinary,
            Self::DefaultModel
            | Self::ModelPolicy
            | Self::ModelPreference
            | Self::TaskModel(_)
            | Self::SkillsLearned
            | Self::SkillAutoActivate(_)
            | Self::SkillListing(_)
            | Self::Extension { .. }
            | Self::NotificationChannels => false,
        }
    }
}

/// A provider as an agent may write it: whatever is left out stays as it is.
/// It has no place for a key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProviderEdit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) adapter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) default_model: Option<String>,
}

/// What a background task runs on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TaskPick {
    Model(TaskModelChoice),
    /// No model of its own: results are then told by the titles' model,
    /// titles are not written.
    Unset,
    Off,
}

/// What a change does, its value checked.
#[derive(Debug, Clone)]
pub(super) enum Edit {
    AutoApprove(bool),
    Tool(String, SettingsToolPermissionState),
    Profile {
        id: String,
        field: &'static str,
        value: Value,
    },
    DefaultModel(SetActiveLlmRequest),
    SaveProvider(String, ProviderEdit),
    RemoveProvider(String),
    ModelPolicy(SetUserModelPolicyRequest),
    ModelPreference(Option<String>),
    TaskModel(BackgroundTask, TaskPick),
    SkillsLearned(bool),
    SkillAutoActivate(String, bool),
    SkillListing(RebornSkillListingPinRequest),
    Extension(ExtensionSettingSetRequest),
    NotificationChannels(RebornSetNotificationChannelsRequest),
}

/// One change an agent asks for.
#[derive(Debug, Clone)]
pub(super) struct Change {
    pub(super) key: Key,
    pub(super) edit: Edit,
    value: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangeArgs {
    key: String,
    value: Value,
}

impl Change {
    pub(super) fn parse(arguments: &Value) -> Result<Self, Refusal> {
        let args: ChangeArgs = serde_json::from_value(arguments.clone())
            .map_err(|error| refuse("invalid_arguments", error.to_string()))?;
        let key = Key::parse(&args.key)?;
        let edit = edit(&key, &args.value)?;
        Ok(Self {
            key,
            edit,
            value: args.value,
        })
    }

    /// What the person allows: the setting, its value now when that is
    /// known, the new one, and what it means. One line each: a value cannot
    /// pose as another line.
    pub(super) fn shown(&self, now: Option<&Value>) -> String {
        let mut lines = vec![self.key.to_string()];
        if let Some(now) = now {
            lines.push(format!("now: {}", one_line(now, SHOWN_OLD_CHARS)));
        }
        lines.push(format!("new: {}", one_line(&self.value, SHOWN_NEW_CHARS)));
        lines.extend(self.meaning().map(str::to_string));
        lines.join("\n")
    }

    fn meaning(&self) -> Option<&'static str> {
        match &self.edit {
            Edit::AutoApprove(true) => Some("Agents then use tools without asking you."),
            Edit::AutoApprove(false) => {
                Some("Agents then ask you before they use a tool that can change something.")
            }
            Edit::Tool(_, SettingsToolPermissionState::AlwaysAllow) => {
                Some("Agents then use this tool without asking you.")
            }
            Edit::Profile { value, .. } if *value == json!("full_access") => {
                Some("This profile's agents then do everything without asking you.")
            }
            Edit::Profile { .. } if self.key.always_asks() => {
                Some("This changes what the profile's agents are told or may reach.")
            }
            Edit::SaveProvider(_, ProviderEdit { base_url, .. }) if base_url.is_some() => {
                Some("Your messages and the key kept for this provider are sent to that address.")
            }
            Edit::RemoveProvider(_) => Some("The key kept for this provider is deleted too."),
            _ => None,
        }
    }
}

/// `value` as JSON on one line, cut after `max` characters.
fn one_line(value: &Value, max: usize) -> String {
    let text = value.to_string();
    let more = text.chars().count().saturating_sub(max);
    if more == 0 {
        return text;
    }
    let start: String = text.chars().take(max).collect();
    format!("{start}… (+{more} more characters)")
}

fn shaped<T: DeserializeOwned>(key: &Key, value: &Value, wants: &str) -> Result<T, Refusal> {
    serde_json::from_value(value.clone()).map_err(|error| {
        tracing::debug!(%error, "settings tool: value refused");
        refuse("invalid_value", format!("`{key}` takes {wants}."))
    })
}

fn edit(key: &Key, value: &Value) -> Result<Edit, Refusal> {
    const SWITCH: &str = "true or false";
    Ok(match key {
        Key::AutoApprove => Edit::AutoApprove(shaped(key, value, SWITCH)?),
        Key::Tool(id) => Edit::Tool(
            id.clone(),
            shaped(
                key,
                value,
                "\"default\", \"always_allow\", \"ask_each_time\" or \"disabled\"",
            )?,
        ),
        Key::Profile { id, field } => {
            // Checked as the profile it would become part of.
            let mut settings = json!({"display_name": "-"});
            settings[field.name] = value.clone();
            if !value.is_null() {
                shaped::<ProfileSettings>(key, &settings, "another kind of value")?;
            } else if field.name == "display_name" {
                return Err(refuse("invalid_value", "A profile needs a name."));
            }
            Edit::Profile {
                id: id.clone(),
                field: field.name,
                value: value.clone(),
            }
        }
        Key::DefaultModel => {
            Edit::DefaultModel(shaped(key, value, "{\"provider_id\", \"model\"}")?)
        }
        Key::Provider(id) if value.is_null() => Edit::RemoveProvider(id.clone()),
        Key::Provider(id) => {
            if value.get("api_key").is_some() {
                return Err(refuse(
                    "secret_refused",
                    "An agent cannot set a key. Ask the person to add it in Settings → Providers.",
                ));
            }
            Edit::SaveProvider(
                id.clone(),
                shaped(
                    key,
                    value,
                    "{\"name\", \"adapter\", \"base_url\", \"default_model\"} or null",
                )?,
            )
        }
        Key::ModelPolicy => Edit::ModelPolicy(shaped(
            key,
            value,
            "{\"workspace_default\", \"allowed_models\"}",
        )?),
        Key::ModelPreference => Edit::ModelPreference(shaped(key, value, "a model id, or null")?),
        Key::TaskModel(task) => {
            let pick = match value {
                Value::Null => TaskPick::Unset,
                Value::String(off) if off == "off" => TaskPick::Off,
                value => TaskPick::Model(shaped(
                    key,
                    value,
                    "{\"provider_id\", \"model\", \"effort\"}, \"off\" or null",
                )?),
            };
            Edit::TaskModel(*task, pick)
        }
        Key::SkillsLearned => Edit::SkillsLearned(shaped(key, value, SWITCH)?),
        Key::SkillAutoActivate(name) => {
            Edit::SkillAutoActivate(name.clone(), shaped(key, value, SWITCH)?)
        }
        Key::SkillListing(name) => {
            let pin: Option<RebornSkillListingState> =
                shaped(key, value, "\"full\", \"name_only\", \"off\", or null")?;
            Edit::SkillListing(RebornSkillListingPinRequest {
                name: name.clone(),
                pin,
            })
        }
        Key::Extension { extension, setting } => Edit::Extension(ExtensionSettingSetRequest {
            extension_id: extension.clone(),
            setting_id: setting.clone(),
            value: value.clone(),
        }),
        Key::NotificationChannels => {
            let target_ids = shaped(key, value, "a list of target ids")?;
            Edit::NotificationChannels(RebornSetNotificationChannelsRequest { target_ids })
        }
    })
}
