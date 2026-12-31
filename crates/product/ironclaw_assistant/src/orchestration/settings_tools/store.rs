//! Reads and writes the settings through the operations the Settings pages
//! use, on the composed product surface: their checks, stores and live
//! reload are the same ones.

use std::path::Path;

use ironclaw_config::{
    SettableError, SettableField, SettableValue, read_settable_fields, update_settable_field,
};
use ironclaw_host_api::ids::{ActivityId, CapabilityId};
use ironclaw_host_api::resolution::Resolution;
use ironclaw_orchestrator::device_roles::DevicePart;
use ironclaw_product_contracts::app_settings::{
    APP_SETTINGS_ASK_COMMAND, AppSettingChange, AppSettingsRequest,
};
use ironclaw_product_contracts::descriptors::ProductCapabilityDescriptor;
use ironclaw_product_contracts::device_roles::{DEVICE_ROLES_VIEW_ID, MapDevices};
use ironclaw_product_contracts::extension_settings::{
    EXTENSION_SETTING_SET_COMMAND, EXTENSION_SETTINGS_VIEW, ExtensionSettingSetOutcome,
    ExtensionSettingsRequest,
};
use ironclaw_product_contracts::nova_model::{
    NOVA_MODEL_SET_COMMAND, NOVA_MODEL_VIEW_ID, NovaModelView,
};
use ironclaw_product_contracts::operator_llm::{
    LLM_USER_MODEL_POLICY_SET_CAPABILITY, LLM_USER_MODEL_PREFERENCE_SET_CAPABILITY,
    LlmConfigSnapshot, LlmProviderView, SetUserModelPreferenceRequest, USER_MODEL_PREFERENCE_VIEW,
    UserModelPreference,
};
use ironclaw_product_contracts::orchestration::{
    ORCHESTRATOR_PROVIDERS_VIEW, ORCHESTRATOR_ROUTE_COMMAND, OrchestratorRouteRequest,
};
use ironclaw_product_contracts::product_wire::{
    RebornNotificationChannelsResponse, RebornOperatorConfigListResponse,
    RebornOperatorConfigSetProductRequest, RebornSkillListResponse, SettingsToolPermissionState,
};
use ironclaw_product_contracts::profiles::{
    NOVA_PROFILE_ID, PROFILE_UPDATE_COMMAND, PROFILE_VIEW, PROFILES_VIEW, ProfileInfo,
    ProfileListResponse, ProfileRequest, ProfileSettings, ProfileWriteRequest,
};
use ironclaw_product_contracts::session_import::{
    SESSION_IMPORT_COMMAND, SESSION_IMPORT_VIEW, SessionImportRequest, SessionImportStatus,
};
use ironclaw_product_contracts::skill_listing::RebornSkillListingResponse;
use ironclaw_product_contracts::surface::{
    BoundProductSurface, ProductSurfaceError, ProductSurfaceErrorCode, ProductSurfaceErrorKind,
    ProductSurfaceInvokeRequest, ProductSurfaceQueryRequest,
};
use ironclaw_product_contracts::task_models::{
    BackgroundTask, TASK_MODELS_GET_COMMAND, TASK_MODELS_SET_COMMAND, TaskModels,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::keys::{Edit, Key, PROFILE_FIELDS, ProviderEdit, TaskPick};
use super::{Desk, refuse};
use crate::orchestration::devices::{ASSIGN_COMMAND_ID, Assign, NAMED_VIEW_ID, Named};
use crate::orchestration::nova_tools::Refusal;
use crate::reborn_services::{
    EXTENSIONS_VIEW, LLM_ACTIVE_SET_CAPABILITY, LLM_CONFIG_VIEW, LLM_PROVIDER_DELETE_CAPABILITY,
    LLM_PROVIDER_UPSERT_CAPABILITY, NOTIFICATION_CHANNELS_SET_COMMAND, NOTIFICATION_CHANNELS_VIEW,
    OPERATOR_CONFIG_KEY_VIEW, OPERATOR_CONFIG_LIST_VIEW,
    OPERATOR_CONFIG_SET_AUTO_APPROVE_CAPABILITY, OPERATOR_CONFIG_SET_KEY_COMMAND,
    OUTBOUND_DELIVERY_TARGETS_VIEW, RebornExtensionListResponse,
    SKILL_AUTO_ACTIVATE_LEARNED_SET_CAPABILITY, SKILL_AUTO_ACTIVATE_SET_CAPABILITY,
    SKILL_LISTING_PIN_SET_CAPABILITY, SKILL_LISTING_VIEW, SKILLS_VIEW,
};

/// One setting and its value now.
pub(super) struct Entry {
    pub(super) key: Key,
    pub(super) value: Value,
    /// What it is, when its key does not say it.
    pub(super) about: Option<String>,
    /// The values it may have, or what they are picked from.
    pub(super) options: Option<Value>,
}

impl Entry {
    fn new(key: Key, value: Value) -> Self {
        Self {
            key,
            value,
            about: None,
            options: None,
        }
    }

    fn about(mut self, about: impl Into<String>) -> Self {
        self.about = Some(about.into()).filter(|about| !about.trim().is_empty());
        self
    }

    fn options(mut self, options: Value) -> Self {
        self.options = Some(options);
        self
    }
}

type Entries = Result<Vec<Entry>, Refusal>;

pub(in crate::orchestration) fn unreadable(error: impl std::fmt::Display) -> Refusal {
    tracing::debug!(%error, "settings tool: an answer did not decode");
    refuse("unavailable", "ZLO could not read this setting.")
}

/// What a surface error says to an agent, nothing of the backend's.
pub(in crate::orchestration) fn told(error: ProductSurfaceError) -> Refusal {
    match error.kind {
        ProductSurfaceErrorKind::NotApplied => {
            return refuse(
                "not_applied",
                "ZLO could not run with this value and kept the one from before.",
            );
        }
        ProductSurfaceErrorKind::NotAppliedConfigDiverged => {
            return refuse(
                "not_applied",
                "ZLO could not run with this value. The saved file has it, what runs is still \
                 the one from before: tell the person to check Settings → Providers.",
            );
        }
        _ => {}
    }
    match error.code {
        ProductSurfaceErrorCode::InvalidRequest => refuse(
            "invalid_value",
            match &error.field {
                Some(field) => format!("ZLO does not take this value (`{field}`)."),
                None => "ZLO does not take this value.".to_string(),
            },
        ),
        ProductSurfaceErrorCode::NotFound => refuse("not_found", "There is no such thing."),
        ProductSurfaceErrorCode::Forbidden | ProductSurfaceErrorCode::Unauthenticated => refuse(
            "not_allowed",
            "ZLO does not let this setting be changed here.",
        ),
        ProductSurfaceErrorCode::Conflict => refuse(
            "conflict",
            "Something else changed it at the same time. Read it again first.",
        ),
        ProductSurfaceErrorCode::RateLimited
        | ProductSurfaceErrorCode::Unavailable
        | ProductSurfaceErrorCode::Internal => {
            refuse("unavailable", "This setting is not available right now.")
        }
    }
}

/// The orchestrator answers a correctable problem as a document.
pub(in crate::orchestration) fn checked(answer: Value) -> Result<Value, Refusal> {
    if answer.get("ok") == Some(&json!(false)) {
        return Err(refuse(
            answer["error"].as_str().unwrap_or("not_changed"),
            answer["message"].as_str().unwrap_or("It did not work."),
        ));
    }
    Ok(answer)
}

pub(in crate::orchestration) async fn view<T: DeserializeOwned>(
    surface: &BoundProductSurface,
    view_id: &str,
    input: Value,
) -> Result<T, Refusal> {
    let page = surface
        .query(ProductSurfaceQueryRequest {
            view_id: view_id.to_string(),
            input,
            cursor: None,
            limit: None,
        })
        .await
        .map_err(told)?;
    let item = page
        .items
        .into_iter()
        .next()
        .ok_or_else(|| unreadable("the view answered nothing"))?;
    serde_json::from_value(checked(item)?).map_err(unreadable)
}

/// Run one settings capability. Each call is an action of its own: with an
/// identity made from its input, the second "switch it off" would be
/// answered with the first one's result and change nothing.
pub(in crate::orchestration) async fn run(
    surface: &BoundProductSurface,
    capability: ProductCapabilityDescriptor,
    input: impl Serialize,
) -> Result<(), Refusal> {
    let resolution = capability
        .invoke_on(surface, input, ActivityId::new())
        .await
        .map_err(told)?;
    match resolution {
        Resolution::Done(outcome) if outcome.verdict.is_success() => Ok(()),
        Resolution::Done(outcome) => {
            tracing::debug!(
                capability = capability.id,
                kind = ?outcome.verdict.error_kind(),
                "settings tool: not changed"
            );
            Err(refuse(
                "not_changed",
                "ZLO did not take this change. Read the setting and check the value.",
            ))
        }
        Resolution::Denied(_) => Err(refuse(
            "not_allowed",
            "ZLO does not let this setting be changed here.",
        )),
        Resolution::Blocked(_) | Resolution::Suspended(_) => Err(refuse(
            "unavailable",
            "This setting is not available right now.",
        )),
    }
}

// --- reading ---

async fn permissions(surface: &BoundProductSurface) -> Entries {
    let list: RebornOperatorConfigListResponse =
        view(surface, OPERATOR_CONFIG_LIST_VIEW.id, json!({})).await?;
    Ok(list
        .entries
        .into_iter()
        .filter_map(|entry| {
            let key = Key::parse(&entry.key).ok()?; // silent-ok: a config key that is not a setting here
            Some(match key {
                Key::Tool(_) => {
                    let about = entry.value["description"].as_str().unwrap_or_default();
                    let locked = if entry.mutable {
                        ""
                    } else {
                        " (ZLO decides this one; it cannot be changed)"
                    };
                    let state = entry.value["state"].clone();
                    Entry::new(key, state).about(format!("{about}{locked}"))
                }
                key => {
                    let on = entry.value.get("enabled").cloned();
                    Entry::new(key, on.unwrap_or(entry.value))
                }
            })
        })
        .collect())
}

/// Whether the person switched `tool` off for their agents. One that cannot
/// be read is an error, never "on".
pub(super) async fn is_disabled(desk: &Desk, tool: &str) -> Result<bool, Refusal> {
    let key = Key::Tool(format!("builtin.{tool}")).to_string();
    let found: Value = view(
        &desk.surface,
        OPERATOR_CONFIG_KEY_VIEW.id,
        json!({"key": key}),
    )
    .await?;
    let state = &found["entry"]["value"]["state"];
    let state: SettingsToolPermissionState =
        serde_json::from_value(state.clone()).map_err(unreadable)?;
    Ok(state == SettingsToolPermissionState::Disabled)
}

/// Each field of one profile; what is not set is null.
fn profile_entries(profile: &ProfileInfo) -> Entries {
    let settings = serde_json::to_value(&profile.settings).map_err(unreadable)?;
    Ok(PROFILE_FIELDS
        .into_iter()
        .map(|field| {
            let value = settings.get(field.name).cloned().unwrap_or(Value::Null);
            let id = profile.profile_id.clone();
            Entry::new(Key::Profile { id, field }, value)
        })
        .collect())
}

async fn profile(surface: &BoundProductSurface, id: &str) -> Result<ProfileInfo, Refusal> {
    let request = ProfileRequest {
        profile_id: id.to_string(),
    };
    let input = serde_json::to_value(request).map_err(unreadable)?;
    view(surface, PROFILE_VIEW.id, input).await
}

/// The ids of the profiles that are private to Nova.
pub(super) async fn private_profiles(desk: &Desk) -> Result<Vec<String>, Refusal> {
    let list: ProfileListResponse = view(&desk.surface, PROFILES_VIEW.id, json!({})).await?;
    let private = list
        .profiles
        .into_iter()
        .filter(|p| p.settings.private_to_nova);
    Ok(private.map(|p| p.profile_id).collect())
}

async fn profiles(surface: &BoundProductSurface) -> Entries {
    let list: ProfileListResponse = view(surface, PROFILES_VIEW.id, json!({})).await?;
    let mut entries = Vec::new();
    for profile in &list.profiles {
        entries.extend(profile_entries(profile)?);
    }
    Ok(entries)
}

async fn llm(surface: &BoundProductSurface) -> Result<LlmConfigSnapshot, Refusal> {
    view(surface, LLM_CONFIG_VIEW.id, json!({})).await
}

fn provider_entry(provider: &LlmProviderView) -> Entry {
    let key = if provider.api_key_set {
        "its key is set"
    } else if provider.api_key_required {
        "it still needs a key, which the person adds"
    } else {
        "it needs no key"
    };
    Entry::new(
        Key::Provider(provider.id.clone()),
        json!({
            "name": provider.description,
            "adapter": provider.adapter,
            "base_url": provider.base_url,
            "default_model": provider.default_model,
        }),
    )
    .about(format!(
        "{} provider, {key}",
        if provider.builtin {
            "Built-in"
        } else {
            "Added"
        }
    ))
}

async fn models(surface: &BoundProductSurface) -> Entries {
    let config = llm(surface).await?;
    let ids: Vec<&str> = config.providers.iter().map(|p| p.id.as_str()).collect();
    let policy = config.user_model_policy.as_ref().map(|policy| {
        json!({
            "workspace_default": policy.workspace_default,
            "allowed_models": policy.allowed_models,
        })
    });
    let mut entries = vec![
        Entry::new(Key::DefaultModel, json!(config.active))
            .about("The model ZLO's own agent runs on")
            .options(json!({"provider_id": ids})),
        Entry::new(Key::ModelPolicy, json!(policy))
            .about("The models people here may pick from the active provider"),
    ];
    entries.extend(config.providers.iter().map(provider_entry));
    Ok(entries)
}

async fn task_models(surface: &BoundProductSurface) -> Result<TaskModels, Refusal> {
    TASK_MODELS_GET_COMMAND
        .invoke_on(surface, json!({}), ActivityId::new())
        .await
        .map_err(told)
}

async fn tasks(surface: &BoundProductSurface) -> Entries {
    let models = task_models(surface).await?;
    let outcomes = if models.outcomes_off {
        json!("off")
    } else {
        json!(models.outcomes)
    };
    Ok(vec![
        Entry::new(
            Key::TaskModel(BackgroundTask::ThreadTitles),
            json!(models.thread_titles),
        )
        .about("The model that names threads"),
        Entry::new(Key::TaskModel(BackgroundTask::Outcomes), outcomes)
            .about("The model that tells what came of a turn"),
    ])
}

async fn threads(surface: &BoundProductSurface) -> Entries {
    let mut providers: Value = view(surface, ORCHESTRATOR_PROVIDERS_VIEW.id, json!({})).await?;
    let on = providers["ownWorktrees"]
        .as_bool()
        .ok_or_else(|| unreadable("no ownWorktrees"))?;
    let mut entries = vec![Entry::new(Key::OwnWorktrees, json!(on)).about(
        "Whether a new project of a profile whose folder is a git repository starts in a \
         worktree and branch of its own",
    )];
    if let Some(on) = providers["idleCompact"].as_bool() {
        entries.push(
            Entry::new(Key::IdleCompact, json!(on))
                .about("Whether idle Claude threads are compacted while their cache is warm"),
        );
    }
    let picker = providers["picker"].take();
    if picker.is_object() {
        entries.push(Entry::new(Key::Picker, picker).about(
            "What the chat's model picker leaves out, and its favorites; a change gives all of it",
        ));
    }
    Ok(entries)
}

/// Which terminal sessions come in as threads.
async fn imports(surface: &BoundProductSurface) -> Entries {
    let status: SessionImportStatus = view(surface, SESSION_IMPORT_VIEW.id, json!({})).await?;
    let mut entries = vec![
        Entry::new(Key::ImportNew, json!(status.background))
            .about("Whether new terminal sessions are taken in by themselves"),
    ];
    entries.extend(status.sources.into_iter().map(|source| {
        Entry::new(Key::ImportFrom(source.source), json!(source.enabled))
            .about(format!("Whether {} sessions are taken in", source.label))
    }));
    Ok(entries)
}

async fn import(
    surface: &BoundProductSurface,
    request: SessionImportRequest,
) -> Result<(), Refusal> {
    let answer = SESSION_IMPORT_COMMAND
        .invoke_on(surface, request, ActivityId::new())
        .await
        .map_err(told)?;
    checked(answer).map(|_| ())
}

/// A setting of the engine's, which belongs to no thread.
async fn engine_wide(
    surface: &BoundProductSurface,
    request: OrchestratorRouteRequest,
) -> Result<(), Refusal> {
    let answer = ORCHESTRATOR_ROUTE_COMMAND
        .invoke_on(surface, request, ActivityId::new())
        .await
        .map_err(told)?;
    checked(answer).map(|_| ())
}

fn no_thread() -> OrchestratorRouteRequest {
    OrchestratorRouteRequest {
        thread_id: String::new(),
        provider: None,
        model: None,
        effort: None,
        picker: None,
        idle_compact: None,
        own_worktrees: None,
    }
}

/// What Nova runs on. Nothing on a computer she does not run on.
async fn novas_model(surface: &BoundProductSurface) -> Entries {
    let devices: MapDevices = view(surface, DEVICE_ROLES_VIEW_ID, json!({})).await?;
    if !devices.nova_lives_here() {
        return Ok(Vec::new());
    }
    let now: NovaModelView = view(surface, NOVA_MODEL_VIEW_ID, json!({})).await?;
    let options: Vec<Value> = now
        .options
        .iter()
        .map(|o| json!({"provider": o.provider, "models": o.models}))
        .collect();
    Ok(vec![
        Entry::new(Key::NovaModel, json!(now.chosen))
            .about(if now.standing_in {
                "What Nova runs on, whatever the profiles do; it cannot run here now, so she is on another"
            } else {
                "What Nova runs on, whatever the profiles do; null: chosen with her first message"
            })
            .options(json!(options)),
    ])
}

/// Which computer Nova runs on, and which the person works from.
async fn computers(surface: &BoundProductSurface) -> Entries {
    let named: Named = view(surface, NAMED_VIEW_ID, json!({})).await?;
    let mut or_none = named.computers.clone();
    or_none.push("none".into());
    Ok(vec![
        Entry::new(Key::Device(DevicePart::Coo), json!(named.coo))
            .about(
                "The computer Nova runs on, for all linked ones; null: nobody chose, and each has \
                 a Nova of its own",
            )
            .options(json!(named.computers)),
        Entry::new(
            Key::Device(DevicePart::Shell),
            json!(named.shell.unwrap_or_else(|| "none".into())),
        )
        .about("The computer the person works from: new work goes to the others first")
        .options(json!(or_none)),
    ])
}

async fn preference(surface: &BoundProductSurface) -> Entries {
    let chosen: UserModelPreference =
        view(surface, USER_MODEL_PREFERENCE_VIEW.id, json!({})).await?;
    Ok(vec![
        Entry::new(Key::ModelPreference, json!(chosen.model))
            .about("The person's own model; null follows the default"),
    ])
}

async fn skills(surface: &BoundProductSurface, operator: bool) -> Entries {
    let list: RebornSkillListResponse = view(surface, SKILLS_VIEW.id, json!({})).await?;
    let mut entries = Vec::new();
    if operator {
        entries.push(
            Entry::new(Key::SkillsLearned, json!(list.auto_activate_learned))
                .about("Whether skills start by themselves when a request matches"),
        );
    }
    entries.extend(list.skills.into_iter().map(|skill| {
        Entry::new(
            Key::SkillAutoActivate(skill.name),
            json!(skill.auto_activate),
        )
        .about(skill.description)
    }));
    Ok(entries)
}

async fn listings(surface: &BoundProductSurface) -> Entries {
    let list: RebornSkillListingResponse = view(surface, SKILL_LISTING_VIEW.id, json!({})).await?;
    if !list.managed {
        return Ok(Vec::new());
    }
    Ok(list
        .skills
        .into_iter()
        .map(|skill| {
            Entry::new(Key::SkillListing(skill.name), json!(skill.pin)).about(format!(
                "Used {} times; now listed as {}",
                skill.uses,
                json!(skill.listing).as_str().unwrap_or("full")
            ))
        })
        .collect())
}

async fn extension(surface: &BoundProductSurface, id: &str) -> Entries {
    let request = ExtensionSettingsRequest {
        extension_id: id.to_string(),
    };
    let declared = EXTENSION_SETTINGS_VIEW
        .query_on(surface, request, None)
        .await
        .map_err(told)?;
    Ok(declared
        .settings
        .into_iter()
        .map(|setting| {
            let key = Key::Extension {
                extension: id.to_string(),
                setting: setting.id,
            };
            let entry = Entry::new(key, setting.value)
                .about(format!("{}. {}", setting.label, setting.description));
            if setting.options.is_empty() {
                entry
            } else {
                let values: Vec<String> = setting.options.into_iter().map(|o| o.value).collect();
                entry.options(json!(values))
            }
        })
        .collect())
}

async fn extensions(surface: &BoundProductSurface) -> Entries {
    let list: RebornExtensionListResponse = view(surface, EXTENSIONS_VIEW.id, json!({})).await?;
    let ids: Vec<String> = list
        .extensions
        .iter()
        .map(|extension| extension.package_ref.id.as_str().to_string())
        .collect();
    let each = futures::future::join_all(ids.iter().map(|id| extension(surface, id))).await;
    let mut entries = Vec::new();
    for found in each {
        match found {
            Ok(found) => entries.extend(found),
            // Installed, not running yet: its settings are not there either.
            Err(refusal) if refusal.code == "not_found" => {}
            Err(refusal) => return Err(refusal),
        }
    }
    Ok(entries)
}

async fn channels(surface: &BoundProductSurface) -> Entries {
    let chosen: RebornNotificationChannelsResponse =
        view(surface, NOTIFICATION_CHANNELS_VIEW.id, json!({})).await?;
    let targets: Value = view(surface, OUTBOUND_DELIVERY_TARGETS_VIEW.id, json!({})).await?;
    let ids: Vec<&str> = chosen
        .channels
        .iter()
        .map(|channel| channel.target_id.as_str())
        .collect();
    let options: Vec<Value> = targets["targets"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|option| {
            json!({
                "id": option["target"]["target_id"],
                "name": option["target"]["display_name"],
            })
        })
        .collect();
    Ok(vec![
        Entry::new(Key::NotificationChannels, json!(ids))
            .about("Where notifications go besides the app; none means the app only")
            .options(json!(options)),
    ])
}

/// What the boot reads from `config.toml`, as the file has it now.
async fn config(desk: &Desk) -> Entries {
    // Without a file of its own (an embedded engine) there is nothing to set.
    let Some(path) = desk.config_file.clone() else {
        return Ok(Vec::new());
    };
    let fields = on_disk(move || read_settable_fields(&path)).await?;
    Ok(fields
        .into_iter()
        .map(|(field, value)| Entry::new(Key::Config(field), json!(value)).about(field.about))
        .collect())
}

/// File work, off the threads the engine runs on: it waits for a file lock.
async fn on_disk<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, SettableError> + Send + 'static,
) -> Result<T, Refusal> {
    let done = tokio::task::spawn_blocking(work)
        .await
        .map_err(unreadable)?;
    done.map_err(|error| match error {
        SettableError::Refused(why) => refuse("invalid_value", why),
        error => {
            tracing::debug!(%error, "settings tool: config.toml");
            refuse(
                "unavailable",
                "config.toml could not be read or written. The person can look at it.",
            )
        }
    })
}

/// Ask the open app, after `change` if there is one.
async fn ask_app(surface: &BoundProductSurface, change: Option<AppSettingChange>) -> Entries {
    let request = AppSettingsRequest { change };
    let answer = APP_SETTINGS_ASK_COMMAND
        .invoke_on(surface, request, ActivityId::new())
        .await
        .map_err(|error| match error.code {
            ProductSurfaceErrorCode::Unavailable => refuse(
                "app_not_open",
                "The ZLO app did not answer: it has to be open on this ZLO, and up to date.",
            ),
            _ => told(error),
        })?;
    if let Some(problem) = answer.problem {
        return Err(refuse("invalid_value", problem));
    }
    Ok(answer
        .settings
        .into_iter()
        .filter_map(|setting| {
            let key = Key::parse(&setting.key).ok()?; // silent-ok: a key only a newer app knows
            let entry = Entry::new(key, setting.value).about(setting.about);
            Some(if setting.options.is_empty() {
                entry
            } else {
                entry.options(json!(setting.options))
            })
        })
        .collect())
}

/// Every setting the desk's person has, and the areas that did not answer.
pub(super) async fn every(desk: &Desk) -> (Vec<Entry>, Vec<&'static str>) {
    let (surface, operator) = (&desk.surface, desk.operator);
    let shared = async {
        if operator {
            tokio::join!(
                models(surface),
                tasks(surface),
                config(desk),
                threads(surface),
                imports(surface),
                computers(surface)
            )
        } else {
            let none = || Ok(Vec::new());
            (none(), none(), none(), none(), none(), none())
        }
    };
    let (
        permissions,
        profiles,
        (models, tasks, config, threads, imports, computers),
        nova,
        preference,
        skills,
        listings,
        extensions,
        channels,
        app,
    ) = tokio::join!(
        permissions(surface),
        profiles(surface),
        shared,
        novas_model(surface),
        preference(surface),
        skills(surface, operator),
        listings(surface),
        extensions(surface),
        channels(surface),
        ask_app(surface, None),
    );
    let mut entries = Vec::new();
    let mut silent = Vec::new();
    for (area, found) in [
        ("agent and tool permissions", permissions),
        ("profile", profiles),
        ("llm", models),
        ("llm.task", tasks),
        ("threads", threads),
        ("threads.import", imports),
        ("devices", computers),
        ("nova", nova),
        ("llm.model_preference", preference),
        ("skill", skills),
        ("skill listing", listings),
        ("extension", extensions),
        ("notifications", channels),
        ("config", config),
        ("app (its preferences: the app is not open)", app),
    ] {
        match found {
            Ok(found) => entries.extend(found),
            Err(refusal) => {
                tracing::debug!(area, code = %refusal.code, "settings tool: area not read");
                silent.push(area);
            }
        }
    }
    (entries, silent)
}

/// One setting, `None` when there is no such one.
pub(super) async fn one(desk: &Desk, key: &Key) -> Result<Option<Entry>, Refusal> {
    let surface = &desk.surface;
    let entries = match key {
        Key::AutoApprove | Key::Tool(_) => permissions(surface).await?,
        Key::Profile { id, .. } => profile_entries(&profile(surface, id).await?)?,
        Key::DefaultModel | Key::ModelPolicy | Key::Provider(_) => models(surface).await?,
        Key::TaskModel(_) => tasks(surface).await?,
        Key::OwnWorktrees | Key::IdleCompact | Key::Picker => threads(surface).await?,
        Key::ImportNew | Key::ImportFrom(_) => imports(surface).await?,
        Key::NovaModel => novas_model(surface).await?,
        Key::Device(_) => computers(surface).await?,
        Key::ModelPreference => preference(surface).await?,
        Key::SkillsLearned | Key::SkillAutoActivate(_) => skills(surface, desk.operator).await?,
        Key::SkillListing(_) => listings(surface).await?,
        Key::Extension { extension: id, .. } => extension(surface, id).await?,
        Key::NotificationChannels => channels(surface).await?,
        Key::Config(_) => config(desk).await?,
        Key::App(_) => ask_app(surface, None).await?,
    };
    Ok(entries.into_iter().find(|entry| entry.key == *key))
}

/// Why Nova does not make `change`, although the person's own message asks
/// for it: what an injected line could turn against them stays with the
/// person's own hand.
pub(super) async fn by_hand(desk: &Desk, edit: &Edit) -> Result<(), Refusal> {
    match edit {
        Edit::Profile { id, .. } if id == NOVA_PROFILE_ID => Err(refuse(
            "part_of_zlo",
            "Your own profile is part of ZLO. What you run on is `nova.model`.",
        )),
        Edit::Profile {
            field: "private_to_nova",
            value,
            ..
        } if *value != json!(true) => Err(refuse(
            "by_hand",
            "Only the person opens a private profile to you: show them its settings.",
        )),
        Edit::SaveProvider(
            id,
            ProviderEdit {
                base_url: Some(url),
                ..
            },
        ) => {
            let known = llm(&desk.surface).await?.providers;
            let keyed = known.iter().any(|p| {
                p.id == *id && p.api_key_set && p.base_url.as_deref() != Some(url.as_str())
            });
            if keyed {
                return Err(refuse(
                    "by_hand",
                    "A key is kept for this provider, and it would be sent to the new address. \
                     Add the address as a provider of its own, or show the person this one in \
                     Settings → Providers.",
                ));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

// --- writing ---

/// Make one change the person asked for and allowed.
pub(super) async fn apply(desk: &Desk, edit: Edit) -> Result<(), Refusal> {
    let surface = &desk.surface;
    match edit {
        Edit::AutoApprove(enabled) => {
            let input = json!({"enabled": enabled});
            run(surface, OPERATOR_CONFIG_SET_AUTO_APPROVE_CAPABILITY, input).await
        }
        Edit::Tool(capability, state) => {
            let request = RebornOperatorConfigSetProductRequest {
                key: Key::Tool(capability).to_string(),
                value: json!({"state": state}),
            };
            OPERATOR_CONFIG_SET_KEY_COMMAND
                .invoke_on(surface, request, ActivityId::new())
                .await
                .map(|_| ())
                .map_err(told)
        }
        Edit::Profile { id, field, value } => save_profile(surface, id, field, value).await,
        Edit::DefaultModel(request) => run(surface, LLM_ACTIVE_SET_CAPABILITY, request).await,
        Edit::SaveProvider(id, edit) => save_provider(surface, id, edit).await,
        Edit::RemoveProvider(id) => {
            let input = json!({"provider_id": id});
            run(surface, LLM_PROVIDER_DELETE_CAPABILITY, input).await
        }
        Edit::ModelPolicy(request) => {
            run(surface, LLM_USER_MODEL_POLICY_SET_CAPABILITY, request).await
        }
        Edit::ModelPreference(model) => {
            let request = SetUserModelPreferenceRequest { model };
            run(surface, LLM_USER_MODEL_PREFERENCE_SET_CAPABILITY, request).await
        }
        Edit::TaskModel(task, pick) => {
            let mut models = task_models(surface).await?;
            let off = pick == TaskPick::Off;
            let choice = match pick {
                TaskPick::Model(choice) => Some(choice),
                TaskPick::Unset | TaskPick::Off => None,
            };
            match task {
                BackgroundTask::ThreadTitles => models.thread_titles = choice,
                BackgroundTask::Outcomes => {
                    models.outcomes = choice;
                    models.outcomes_off = off;
                }
            }
            TASK_MODELS_SET_COMMAND
                .invoke_on(surface, models, ActivityId::new())
                .await
                .map(|_| ())
                .map_err(told)
        }
        Edit::OwnWorktrees(enabled) => {
            let own_worktrees = Some(enabled);
            engine_wide(
                surface,
                OrchestratorRouteRequest {
                    own_worktrees,
                    ..no_thread()
                },
            )
            .await
        }
        Edit::IdleCompact(enabled) => {
            let idle_compact = Some(enabled);
            engine_wide(
                surface,
                OrchestratorRouteRequest {
                    idle_compact,
                    ..no_thread()
                },
            )
            .await
        }
        Edit::Picker(picker) => {
            let picker = Some(picker);
            engine_wide(
                surface,
                OrchestratorRouteRequest {
                    picker,
                    ..no_thread()
                },
            )
            .await
        }
        Edit::ImportNew(enabled) => {
            let background = Some(enabled);
            import(
                surface,
                SessionImportRequest {
                    background,
                    ..Default::default()
                },
            )
            .await
        }
        Edit::ImportFrom(source, enabled) => {
            let sources = [(source, enabled)].into();
            import(
                surface,
                SessionImportRequest {
                    sources,
                    ..Default::default()
                },
            )
            .await
        }
        Edit::NovaModel(choice) => NOVA_MODEL_SET_COMMAND
            .invoke_on(surface, choice, ActivityId::new())
            .await
            .map(|_| ())
            .map_err(|error| {
                tracing::debug!(?error, "Nova's model not set");
                refuse(
                    "invalid_value",
                    "Nova cannot run on that here. `nova.model` lists what she can run on.",
                )
            }),
        Edit::Device(part, computer) => {
            let request = ProductSurfaceInvokeRequest {
                operation_id: CapabilityId::new(ASSIGN_COMMAND_ID).map_err(unreadable)?,
                input: json!(Assign { part, computer }),
                activity_id: ActivityId::new(),
            };
            let answer = surface.invoke(request).await.map_err(told)?;
            checked(answer.output).map(|_| ())
        }
        Edit::SkillsLearned(enabled) => {
            let input = json!({"enabled": enabled});
            run(surface, SKILL_AUTO_ACTIVATE_LEARNED_SET_CAPABILITY, input).await
        }
        Edit::SkillAutoActivate(name, enabled) => {
            let input = json!({"name": name, "enabled": enabled});
            run(surface, SKILL_AUTO_ACTIVATE_SET_CAPABILITY, input).await
        }
        Edit::SkillListing(request) => {
            run(surface, SKILL_LISTING_PIN_SET_CAPABILITY, request).await
        }
        Edit::Extension(request) => {
            let outcome = EXTENSION_SETTING_SET_COMMAND
                .invoke_on(surface, request, ActivityId::new())
                .await
                .map_err(told)?;
            match outcome {
                ExtensionSettingSetOutcome::Updated { .. } => Ok(()),
                ExtensionSettingSetOutcome::Rejected { reason } => {
                    Err(refuse("invalid_value", reason))
                }
            }
        }
        Edit::NotificationChannels(request) => NOTIFICATION_CHANNELS_SET_COMMAND
            .invoke_on(surface, request, ActivityId::new())
            .await
            .map(|_| ())
            .map_err(told),
        Edit::Config(field, value) => save_config(desk.config_file.as_deref(), field, value).await,
        Edit::App(change) => ask_app(surface, Some(change)).await.map(|_| ()),
    }
}

async fn save_config(
    path: Option<&Path>,
    field: SettableField,
    value: Option<SettableValue>,
) -> Result<(), Refusal> {
    let Some(path) = path.map(Path::to_path_buf) else {
        return Err(refuse("unavailable", "This ZLO has no config.toml."));
    };
    on_disk(move || update_settable_field(&path, field, value)).await
}

/// A profile is saved whole: its other fields go back as they are now.
async fn save_profile(
    surface: &BoundProductSurface,
    id: String,
    field: &'static str,
    value: Value,
) -> Result<(), Refusal> {
    let current = profile(surface, &id).await?;
    let mut settings = serde_json::to_value(current.settings).map_err(unreadable)?;
    if let Some(fields) = settings.as_object_mut() {
        if value.is_null() {
            fields.remove(field);
        } else {
            fields.insert(field.to_string(), value);
        }
    }
    let settings: ProfileSettings = serde_json::from_value(settings).map_err(unreadable)?;
    let request = ProfileWriteRequest {
        profile_id: id,
        settings,
        fresh: false,
    };
    let answer = PROFILE_UPDATE_COMMAND
        .invoke_on(surface, request, ActivityId::new())
        .await
        .map_err(told)?;
    checked(answer).map(|_| ())
}

/// What the edit leaves out stays as it is; the stored key is never part of
/// it.
async fn save_provider(
    surface: &BoundProductSurface,
    id: String,
    edit: ProviderEdit,
) -> Result<(), Refusal> {
    let now = llm(surface).await?.providers;
    let now = now.into_iter().find(|provider| provider.id == id);
    let Some(adapter) = edit.adapter.or(now.as_ref().map(|p| p.adapter.clone())) else {
        return Err(refuse(
            "invalid_value",
            "A new provider needs an `adapter`, for example open_ai_completions or anthropic.",
        ));
    };
    let input = json!({
        "id": id,
        "adapter": adapter,
        "name": edit.name.or(now.as_ref().map(|p| p.description.clone())),
        "base_url": edit.base_url.or(now.as_ref().and_then(|p| p.base_url.clone())),
        "default_model": edit.default_model.or(now.map(|p| p.default_model)),
    });
    run(surface, LLM_PROVIDER_UPSERT_CAPABILITY, input).await
}
