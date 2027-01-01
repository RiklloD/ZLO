//! ZLO's own settings as two tools, for both kinds of agent: IronClaw's loop
//! ([`settings_capabilities`]) and the coding-agent CLIs ([`bridge`]).
//!
//! - [`keys`]: which settings there are, and what a value must look like.
//! - [`store`]: reading and changing them, through the operations the
//!   Settings pages use.
//!
//! Boundaries:
//! - [`SETTINGS_TOOL_NAME`] only reads; [`SETTINGS_CHANGE_TOOL_NAME`] asks
//!   like any tool that changes something.
//! - What decides what agents may do ([`keys::Key::always_asks`]) is asked
//!   about every time, on Full access and auto-approve too: an agent may
//!   widen its own permissions, never without the person seeing it.
//! - Keys and sign-ins are not settings here: they are neither shown nor
//!   taken.
//! - Settings everybody here shares are the operator's alone
//!   ([`NovaSurfaceHandle::is_operator`]); a thread carries no such right,
//!   so it is checked here and not assumed.
//! - What a wrong value could keep from starting is not offered
//!   (`ironclaw_config::SETTABLE_FIELDS`), and the open app's preferences are
//!   asked of the app, which alone has them.
//! - A run nobody started by hand may read, and changes nothing.
//! - Nova has tools of her own over the same [`Desk`] (`nova_tools::app`):
//!   what the person tells her in their own message is their word already,
//!   except for the little in [`store::by_hand`].

mod bridge;
mod keys;
pub(super) mod store;

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_host_api::{
    ids::{InvocationId, UserId},
    resolution::Resolution,
};
use ironclaw_loop_contracts::{
    AgentLoopHostError, AgentLoopHostErrorKind, CapabilityProgress, resolution,
};
use ironclaw_loop_host::{
    CapabilityResultWrite, DurablePersistence, SyntheticApproval, SyntheticCapability,
    SyntheticCapabilityDescriptor, SyntheticCapabilityEffect, SyntheticCapabilityHandler,
    SyntheticCapabilityInvocation,
};
use ironclaw_product_contracts::surface::{BoundProductSurface, ProductSurfaceCaller};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) use self::bridge::register_settings_bridge_tools;
use self::keys::{Change, Key};
use self::store::Entry;
use super::nova_tools::{NovaSurfaceHandle, Refusal};

/// Lists and reads settings.
pub const SETTINGS_TOOL_NAME: &str = "zlo_settings";
/// Changes one setting.
pub const SETTINGS_CHANGE_TOOL_NAME: &str = "zlo_settings_change";

const DESCRIPTION: &str = include_str!("../../../prompts/settings_tool.md");
const CHANGE_DESCRIPTION: &str = include_str!("../../../prompts/settings_change_tool.md");

/// Settings one list answers with; the rest is counted.
const LIST_MAX: usize = 120;
/// Characters of one value in a list; `get` has it whole.
const LIST_VALUE_CHARS: usize = 200;

fn refuse(code: &str, message: impl Into<String>) -> Refusal {
    Refusal {
        code: code.to_string(),
        message: message.into(),
    }
}

/// Each tool's name, description and input schema.
fn specs() -> [(&'static str, &'static str, Value); 2] {
    [
        (
            SETTINGS_TOOL_NAME,
            DESCRIPTION.trim(),
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "get"]},
                    "query": {"type": "string", "description": "action=list: only settings with this in their key or description."},
                    "key": {"type": "string", "description": "action=get: the setting's key."},
                },
                "required": ["action"],
                "additionalProperties": false,
            }),
        ),
        (
            SETTINGS_CHANGE_TOOL_NAME,
            CHANGE_DESCRIPTION.trim(),
            json!({
                "type": "object",
                "properties": {
                    "key": {"type": "string", "description": "The setting's key, from zlo_settings."},
                    "value": {"description": "The new value: a string, number, boolean, list, object or null, as the setting takes it."},
                },
                "required": ["key", "value"],
                "additionalProperties": false,
            }),
        ),
    ]
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReadAction {
    List,
    Get,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    action: ReadAction,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    key: Option<String>,
}

/// The settings of one person, on the surface they click through.
pub(super) struct Desk {
    pub(super) surface: BoundProductSurface,
    pub(super) operator: bool,
    config_file: Option<PathBuf>,
}

impl Desk {
    pub(super) fn open(
        handle: &NovaSurfaceHandle,
        caller: ProductSurfaceCaller,
    ) -> Result<Self, Refusal> {
        let surface = handle
            .upgrade()
            .ok_or_else(|| refuse("unavailable", "ZLO is not ready yet. Try again."))?;
        let operator = handle.is_operator(&caller.user_id);
        Ok(Self {
            surface: BoundProductSurface::new(surface, caller.with_operator_config(operator)),
            operator,
            config_file: handle.config_file().cloned(),
        })
    }

    fn allows(&self, key: &Key) -> Result<(), Refusal> {
        if key.operator_only() && !self.operator {
            return Err(refuse(
                "operator_only",
                "Everybody on this ZLO shares this setting: only its operator can see or change it.",
            ));
        }
        Ok(())
    }

    pub(super) async fn read(&self, arguments: &Value) -> Result<Value, Refusal> {
        let args: ReadArgs = serde_json::from_value(arguments.clone())
            .map_err(|error| refuse("invalid_arguments", error.to_string()))?;
        match args.action {
            ReadAction::List => Ok(self.list(args.query.as_deref().unwrap_or_default()).await),
            ReadAction::Get => {
                let raw = args
                    .key
                    .ok_or_else(|| refuse("invalid_arguments", "action=get needs a `key`."))?;
                let key = Key::parse(&raw)?;
                self.allows(&key)?;
                let entry = store::one(self, &key).await?.ok_or_else(|| missing(&key))?;
                let mut answer = said(&entry);
                answer["ok"] = json!(true);
                Ok(answer)
            }
        }
    }

    async fn list(&self, query: &str) -> Value {
        let query = query.trim().to_lowercase();
        let (entries, silent) = store::every(self).await;
        let mut tools = 0usize;
        let mut settings = Vec::new();
        for entry in &entries {
            if query.is_empty() {
                // Hundreds of tools, and what is not set, would bury the rest.
                if matches!(entry.key, Key::Tool(_)) {
                    tools += 1;
                    continue;
                }
                let unset = entry.value.is_null() || entry.value == json!("");
                if unset && matches!(entry.key, Key::Profile { .. } | Key::SkillListing(_)) {
                    continue;
                }
            } else if !entry.key.to_string().to_lowercase().contains(&query)
                && !entry
                    .about
                    .as_deref()
                    .is_some_and(|about| about.to_lowercase().contains(&query))
            {
                continue;
            }
            settings.push(entry);
        }
        let more = settings.len().saturating_sub(LIST_MAX);
        let settings: Vec<Value> = settings
            .into_iter()
            .take(LIST_MAX)
            .map(|entry| {
                let mut said = said(entry);
                said["value"] = shortened(&entry.value);
                said
            })
            .collect();
        let mut answer = json!({"ok": true, "settings": settings});
        if more > 0 {
            answer["more"] = json!(format!("{more} more: narrow it with `query`."));
        }
        if tools > 0 {
            answer["tool_permissions"] =
                json!(format!("{tools} tools: list them with `query`: \"tool.\"."));
        }
        if !silent.is_empty() {
            answer["not_read"] = json!(silent);
        }
        answer
    }

    /// The setting's value now, for the person to compare with.
    async fn now(&self, key: &Key) -> Option<Value> {
        match store::one(self, key).await {
            Ok(entry) => entry.map(|entry| entry.value),
            Err(refusal) => {
                tracing::debug!(%key, code = %refusal.code, "settings tool: value not read");
                None
            }
        }
    }

    /// Make a change that was allowed, and read it back.
    async fn change(&self, change: Change) -> Result<Value, Refusal> {
        self.allows(&change.key)?;
        let before = self.now(&change.key).await;
        store::apply(self, change.edit).await?;
        let mut answer = json!({"ok": true, "key": change.key.to_string(), "before": before});
        match store::one(self, &change.key).await {
            Ok(entry) => answer["now"] = json!(entry.map(|entry| entry.value)),
            Err(refusal) => {
                answer["unverified"] =
                    json!(format!("Saved, but not read back: {}", refusal.message));
            }
        }
        if change.key.needs_restart() {
            answer["takes_effect"] = json!("When ZLO is started again: tell the person.");
        }
        Ok(answer)
    }
}

/// Nova's way to the settings: what she may read, and a change the person
/// asked for in their own message, which nobody has to allow again.
impl Desk {
    /// Without what a profile that is private to her says inside.
    pub(super) async fn read_for_nova(&self, arguments: &Value) -> Result<Value, Refusal> {
        let mut answer = self.read(arguments).await?;
        let closed = store::private_profiles(self).await?;
        let hidden = |said: &Value| {
            let key = said["key"].as_str().and_then(|key| Key::parse(key).ok()); // silent-ok: no key, nothing to hide
            matches!(key, Some(Key::Profile { id, field })
                if closed.contains(&id) && PRIVATE_FIELDS.contains(&field.name))
        };
        if hidden(&answer) {
            return Err(refuse(
                "private",
                "This profile is private: you know its name and what it is for.",
            ));
        }
        if let Some(settings) = answer["settings"].as_array_mut() {
            settings.retain(|said| !hidden(said));
        }
        Ok(answer)
    }

    pub(super) async fn change_for_nova(&self, arguments: &Value) -> Result<Value, Refusal> {
        let change = Change::parse(arguments)?;
        self.allows(&change.key)?;
        store::by_hand(self, &change.edit).await?;
        if store::is_disabled(self, SETTINGS_CHANGE_TOOL_NAME).await? {
            return Err(refuse(
                "disabled",
                "The person switched off changing settings in Settings → Permissions.",
            ));
        }
        let private = match &change.key {
            Key::Profile { id, field } if PRIVATE_FIELDS.contains(&field.name) => {
                store::private_profiles(self).await?.contains(id)
            }
            _ => false,
        };
        let mut answer = self.change(change).await?;
        if private {
            answer["before"] = Value::Null;
        }
        Ok(answer)
    }
}

/// What a private profile does not tell Nova.
const PRIVATE_FIELDS: [&str; 2] = ["soul", "working_folder"];

/// Whether `key` decides what agents may do or are told, or where a kept key
/// is sent. One that is no setting counts as well.
pub(super) fn decides_what_agents_may(key: &str) -> bool {
    Key::parse(key).map_or(true, |key| key.always_asks())
}

fn missing(key: &Key) -> Refusal {
    refuse("not_found", format!("There is nothing at `{key}` here."))
}

fn said(entry: &Entry) -> Value {
    let mut said = json!({"key": entry.key.to_string(), "value": entry.value});
    if let Some(about) = &entry.about {
        said["about"] = json!(about);
    }
    if let Some(options) = &entry.options {
        said["options"] = options.clone();
    }
    if entry.key.always_asks() {
        said["always_asks"] = json!(true);
    }
    if entry.key.needs_restart() {
        said["needs_restart"] = json!(true);
    }
    said
}

fn shortened(value: &Value) -> Value {
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Array(_) | Value::Object(_) => value.to_string(),
        value => return value.clone(),
    };
    if text.chars().count() <= LIST_VALUE_CHARS {
        return value.clone();
    }
    let start: String = text.chars().take(LIST_VALUE_CHARS).collect();
    json!(format!("{start}… (action=get has it whole)"))
}

/// Run `name` for `caller`; a change was allowed by whoever calls this.
async fn run(
    handle: &NovaSurfaceHandle,
    caller: ProductSurfaceCaller,
    name: &str,
    arguments: &Value,
) -> Result<Value, Refusal> {
    let desk = Desk::open(handle, caller)?;
    if name == SETTINGS_CHANGE_TOOL_NAME {
        desk.change(Change::parse(arguments)?).await
    } else {
        desk.read(arguments).await
    }
}

fn refused(refusal: &Refusal) -> Value {
    json!({"ok": false, "error": refusal.code, "message": refusal.message})
}

// --- IronClaw's own loop ---

/// Fixed, interpolation-free approval gate text.
const APPROVAL_SUMMARY: &str = "changing a ZLO setting requires approval";

/// What the person is asked: the label and what follows it are the card's
/// exact words (`ApprovalAsk::for_request`).
fn asked(input: &Value) -> String {
    let shown = match Change::parse(input) {
        Ok(change) => change.shown(None),
        Err(refusal) => refusal.message,
    };
    format!(
        "Change one of ZLO's settings.\n\nSetting:\n{}",
        ironclaw_safety::sanitize_display_text(&shown)
    )
}

/// The settings tools for one run of IronClaw's loop.
pub(super) fn settings_capabilities(
    handle: Arc<NovaSurfaceHandle>,
    fallback_user_id: UserId,
) -> Result<Vec<SyntheticCapability>, AgentLoopHostError> {
    specs()
        .into_iter()
        .map(|(name, description, schema)| {
            let effect = if name == SETTINGS_CHANGE_TOOL_NAME {
                SyntheticCapabilityEffect::Mutating(
                    SyntheticApproval::with_input_reason(APPROVAL_SUMMARY, asked)
                        .always_asking_when(|input| {
                            Change::parse(input).map_or(true, |change| change.key.always_asks())
                        })
                        .attended_only(),
                )
            } else {
                SyntheticCapabilityEffect::ReadOnly
            };
            Ok(SyntheticCapability::new(
                SyntheticCapabilityDescriptor::new(
                    &format!("builtin.{name}"),
                    name,
                    description,
                    schema,
                    effect,
                )?,
                Arc::new(SettingsHandler {
                    name,
                    handle: Arc::clone(&handle),
                    fallback_user_id: fallback_user_id.clone(),
                }),
            ))
        })
        .collect()
}

struct SettingsHandler {
    name: &'static str,
    handle: Arc<NovaSurfaceHandle>,
    fallback_user_id: UserId,
}

impl SettingsHandler {
    fn caller(&self, invocation: &SyntheticCapabilityInvocation) -> ProductSurfaceCaller {
        let run = &invocation.run_context;
        ProductSurfaceCaller::new(
            run.scope.tenant_id.clone(),
            run.acting_user_id(&self.fallback_user_id),
            run.scope.agent_id.clone(),
            run.scope.project_id.clone(),
        )
    }

    async fn answer(
        &self,
        invocation: &SyntheticCapabilityInvocation,
        result: Result<Value, Refusal>,
    ) -> Result<Resolution, AgentLoopHostError> {
        let (output, summary) = match result {
            Ok(output) => (output, format!("{} done", self.name)),
            Err(refusal) => (
                refused(&refusal),
                format!("{} failed: {}", self.name, refusal.code),
            ),
        };
        let write = invocation
            .result_writer
            .write_capability_result(CapabilityResultWrite {
                run_context: &invocation.run_context,
                // A resumed call writes against the input it was approved for.
                input_ref: invocation
                    .request
                    .approval_resume
                    .as_ref()
                    .map_or(&invocation.request.input_ref, |resume| &resume.input_ref),
                invocation_id: InvocationId::from_uuid(invocation.request.activity_id.as_uuid()),
                capability_id: &invocation.request.capability_id,
                display_preview: None,
                output,
                durable_persistence: DurablePersistence::Persist,
            })
            .await?;
        Ok(resolution::completed(
            write.result_ref,
            summary,
            CapabilityProgress::MadeProgress,
            false,
            write.byte_len,
            write.output_digest,
            write.model_observation,
        ))
    }
}

#[async_trait]
impl SyntheticCapabilityHandler for SettingsHandler {
    fn validate_provider_arguments(&self, arguments: &Value) -> Result<(), AgentLoopHostError> {
        if arguments.is_object() {
            Ok(())
        } else {
            Err(AgentLoopHostError::new(
                AgentLoopHostErrorKind::InvalidInvocation,
                "settings tool arguments must be a JSON object",
            ))
        }
    }

    /// Nobody is asked about a change that cannot be made.
    async fn refusal_before_approval(
        &self,
        invocation: &SyntheticCapabilityInvocation,
    ) -> Result<Option<Resolution>, AgentLoopHostError> {
        if self.name != SETTINGS_CHANGE_TOOL_NAME {
            return Ok(None);
        }
        let checked = Change::parse(&invocation.input).and_then(|change| {
            Desk::open(&self.handle, self.caller(invocation))?.allows(&change.key)
        });
        match checked {
            Ok(()) => Ok(None),
            Err(refusal) => self.answer(invocation, Err(refusal)).await.map(Some),
        }
    }

    async fn invoke(
        &self,
        invocation: SyntheticCapabilityInvocation,
    ) -> Result<Resolution, AgentLoopHostError> {
        let caller = self.caller(&invocation);
        let result = run(&self.handle, caller, self.name, &invocation.input).await;
        self.answer(&invocation, result).await
    }
}

#[cfg(test)]
mod tests;
