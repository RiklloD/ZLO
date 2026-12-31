//! Nova's tools (`mission_*`), as synthetic capabilities on IronClaw's own
//! loop. A CLI agent running Nova gets the same ones over the bridge
//! (`nova_bridge`).
//!
//! - [`tools`]: what each tool does with its arguments, and its answer.
//! - [`garden`]: every computer's work, and which one a reference is on.
//! - [`desk`]: a request carried out where the work is, here or for a linked
//!   computer's Nova. The boundaries live there.
//! - [`app`], [`app_calls`]: ZLO itself, its settings and what else it can do.
//! - [`areas`]: profiles made, moved and deleted, set up as the person's others.
//! - [`code`]: what a result changed in the code.
//! - [`files`]: the files of the person's message, handed on with work.
//! - [`digest`]: the state of things put before each message.
//! - [`routing`]: what speaks for each profile when work has to go somewhere.
//! - [`promises`]: what she owes the person, and waking her for it.
//! - [`care`], [`shipping`]: projects seen through, and brought out in line.
//! - [`kept`]: how each linked computer last was, for when it is away.
//!
//! Boundaries:
//! - Offered only to the thread of the built-in `nova` profile.
//! - Nothing here approves, signs in, answers a secret or resolves a gate.
//! - What agents wrote is marked as a report once per block, and a profile
//!   with `private_to_nova` gives up none of it.
//! - A run the person did not start reads, shows and proposes, unless ZLO
//!   woke her for something she owes them ([`promises`]). What the
//!   person asks for in their own message runs as if they had done it
//!   themselves, at the target profile's own access mode.

mod app;
mod app_calls;
mod areas;
pub(super) mod care;
mod code;
mod desk;
mod desk_changes;
mod desk_reads;
pub(super) mod digest;
mod files;
mod garden;
mod kept;
mod promises;
mod routines;
mod routing;
mod shipping;
mod tools;
pub(super) mod words;

use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, OnceLock, PoisonError, Weak};

use async_trait::async_trait;
use ironclaw_host_api::{
    ids::{InvocationId, ThreadId, UserId},
    resolution::Resolution,
};
use ironclaw_loop_contracts::{
    AgentLoopHostError, AgentLoopHostErrorKind, CapabilityProgress, resolution,
};
use ironclaw_loop_host::{
    CapabilityResultWrite, DurablePersistence, SyntheticCapability, SyntheticCapabilityDescriptor,
    SyntheticCapabilityEffect, SyntheticCapabilityHandler, SyntheticCapabilityInvocation,
};
use ironclaw_orchestrator::efforts::NOVA_EFFORTS;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::{ThreadRecord, now_ms};
use ironclaw_product_contracts::environment_access::EnvironmentAccessService;
use ironclaw_product_contracts::mission::SettingsPage;
use ironclaw_product_contracts::self_update::SelfUpdateService;
use ironclaw_product_contracts::surface::{ProductSurface, ProductSurfaceCaller};
use serde_json::{Value, json};

use self::desk::Desk;
use self::garden::Garden;
pub(super) use self::garden::Refusal;
use self::kept::Memory;
use super::ProfileHome;

pub const MISSION_READ_TOOL: &str = "mission_read";
pub const MISSION_START_TOOL: &str = "mission_start";
pub const MISSION_TELL_TOOL: &str = "mission_tell";
pub const MISSION_STOP_TOOL: &str = "mission_stop";
pub const MISSION_TIDY_TOOL: &str = "mission_tidy";
pub const MISSION_SCHEDULE_TOOL: &str = "mission_schedule";
pub const MISSION_KEEP_TOOL: &str = "mission_keep";
pub const MISSION_PROMISE_TOOL: &str = "mission_promise";
pub const MISSION_PROFILE_TOOL: &str = "mission_profile";
pub const MISSION_PRESENT_TOOL: &str = "mission_present";
pub const MISSION_SETTINGS_TOOL: &str = "mission_settings";
pub const MISSION_APP_TOOL: &str = "mission_app";

fn nova_capability_id(tool_name: &str) -> String {
    format!("builtin.{tool_name}")
}

/// Weak handle binding the composed `ProductSurface` into Nova's tools and
/// the settings tools (`super::settings_tools`) without creating an `Arc`
/// cycle.
#[derive(Default)]
pub struct NovaSurfaceHandle {
    slot: StdMutex<Option<Weak<dyn ProductSurface>>>,
    memory: Memory,
    /// Whoever this installation belongs to. A thread does not say whether
    /// its person is the operator, so the settings only an operator may
    /// change compare with this. `None`: nobody is.
    operator: Option<UserId>,
    /// This installation's `config.toml`, once composition has said where.
    config_file: OnceLock<PathBuf>,
    /// Whose attachments folder is read, where that is not `$HOME`'s.
    home: OnceLock<ProfileHome>,
    host: OnceLock<HostControls>,
}

/// What no product operation does: updating this installation, naming it.
pub(super) struct HostControls {
    pub updates: Arc<dyn SelfUpdateService>,
    pub access: Arc<dyn EnvironmentAccessService>,
}

impl NovaSurfaceHandle {
    pub fn new() -> Self {
        Self::default()
    }

    /// The handle of an installation that belongs to `operator`.
    pub fn owned_by(operator: UserId) -> Self {
        Self {
            operator: Some(operator),
            ..Self::default()
        }
    }

    /// The settings tools read and change the `config.toml` at `path`.
    pub fn keeps_config_at(&self, path: PathBuf) {
        if self.config_file.set(path).is_err() {
            tracing::debug!("the config file's place was said before");
        }
    }

    pub(super) fn config_file(&self) -> Option<&PathBuf> {
        self.config_file.get()
    }

    /// Files sent to Nova are read back from `home` instead of `$HOME`.
    pub fn lives_in(&self, home: ProfileHome) {
        if self.home.set(home).is_err() {
            tracing::debug!("the home folder was said before");
        }
    }

    /// The host this runs on can be updated and named through these.
    pub fn controls_host(
        &self,
        updates: Arc<dyn SelfUpdateService>,
        access: Arc<dyn EnvironmentAccessService>,
    ) {
        if self.host.set(HostControls { updates, access }).is_err() {
            tracing::debug!("the host's controls were given before");
        }
    }

    fn host(&self) -> Option<&HostControls> {
        self.host.get()
    }

    fn home(&self) -> Option<ProfileHome> {
        self.home.get().cloned().or_else(ProfileHome::from_env)
    }

    pub(super) fn is_operator(&self, user: &UserId) -> bool {
        self.operator.as_ref() == Some(user)
    }

    pub fn bind(&self, surface: &Arc<dyn ProductSurface>) {
        *self.slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::downgrade(surface));
    }

    pub fn upgrade(&self) -> Option<Arc<dyn ProductSurface>> {
        self.slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(Weak::upgrade)
    }

    fn memory(&self) -> &Memory {
        &self.memory
    }
}

/// Give the engine Mission Control: the state of things before each of
/// Nova's messages, and the requests of Nova on linked computers.
pub(super) fn open_desk(engine: &Arc<Engine>, handle: &Arc<NovaSurfaceHandle>) {
    engine.set_mission_desk(Arc::new(Desk {
        engine: Arc::downgrade(engine),
        handle: Arc::clone(handle),
    }));
}

/// Which question goes to a side chat stands here and not in Nova's prompt:
/// that one is synced as a profile's soul, which has a limit.
const MISSION_PRESENT_WORDS: &str = include_str!("../../../prompts/mission_present_tool.md");
const MISSION_SETTINGS_WORDS: &str = include_str!("../../../prompts/mission_settings_tool.md");
const MISSION_APP_WORDS: &str = include_str!("../../../prompts/mission_app_tool.md");

/// Each tool's name, description and input schema.
pub(super) fn nova_tool_specs() -> [(&'static str, &'static str, Value); 12] {
    let reference = "Its reference, as in the state of things: 3f2a9c1e or 3f2a9c1e@mac.";
    let effort = json!({"type": "string", "enum": NOVA_EFFORTS, "description": "How hard it thinks. Leave it out for medium, which fits most work; high or xhigh for hard work, such as a design, a stubborn bug or a decision with much at stake."});
    let files = json!({"type": "array", "items": {"type": "integer", "minimum": 1}, "description": "Which files (pictures too) of the person's message go with it, counted from 1 in the order they sent them. Leave it out and all of them go. [] sends none. With no files in this message, the numbers are of the last ones they sent."});
    [
        (
            MISSION_READ_TOOL,
            "Look something up beyond the state of things you already have. what=project: one project in detail (goal, tasks, last answer). what=change: what its last result changed in the code, file by file, with the lines. what=search: find projects by words, time or profile, on every computer, put away or not, with when each was last opened. what=state: the state of things again, or one profile's in full. what=place: where a piece of work belongs: which profiles share its words, in what (their purpose, work out or put away, what holds there), and what new work there has: its tools, access and model on each computer.",
            json!({
                "type": "object",
                "properties": {
                    "what": {"type": "string", "enum": ["project", "change", "search", "state", "place"]},
                    "project": {"type": "string", "description": format!("what=project or change. {reference}")},
                    "file": {"type": "string", "description": "what=change: only files with this in their path."},
                    "query": {"type": "string", "description": "what=search: a word or two from titles, goals or results, in the language they are likely in. what=place: the names and subject words of the work, from their message and what you spoke of before; the same in another language when their work may be in it."},
                    "since": {"type": "string", "description": "what=search: only work active since then: 24h, 7d, yesterday or 2026-12-20."},
                    "profile": {"type": "string", "description": "what=search, state or place: only this profile (its id)."}
                },
                "required": ["what"],
                "additionalProperties": false
            }),
        ),
        (
            MISSION_START_TOOL,
            "Start a new project in a profile, or in a new one it opens for it. It begins at once, with that profile's own tools and access; on a computer that is away it waits and begins once that is back.",
            json!({
                "type": "object",
                "properties": {
                    "profile": {"type": "string", "description": "Profile id. Leave it out with new_profile."},
                    "work": {"type":"string", "enum":["local","code","review"], "description":"Default local. Use code or review only for a self-contained task on a pushed repository, safe to run without any local tools, context, approvals or files. Placement is decided by the host."},
                    "new_profile": {
                        "type": "object",
                        "description": "Opens a profile for something none of them is for.",
                        "properties": {
                            "name": {"type": "string", "description": "What the person calls it, in a word or three."},
                            "about": {"type": "string", "description": "What it is for, in one line of their words, under 160 characters."},
                            "soul": {"type": "string", "description": "Written to the agent there, in 3 to 6 plain sentences: its field, what the person is after and why, and what they said about how they want things done. Nothing they did not say, and no tools or rules."},
                            "folder": {"type": "string", "description": "Only when the person said where its files are."}
                        },
                        "required": ["name", "about", "soul"],
                        "additionalProperties": false
                    },
                    "goal": {"type": "string", "description": "The project's name: what will be true when it is done, under 60 characters."},
                    "prompt": {"type": "string", "description": "The brief. The agent sees only this, so it must stand alone."},
                    "effort": effort,
                    "own_worktree": {"type": "boolean", "description": "In a git repository a project gets a worktree and branch of its own. false only when the person wants it done in the folder itself."},
                    "files": files,
                    "computer": {"type": "string", "description": "Leave out unless the person named one, or what it needs is on one alone."}
                },
                "required": ["goal", "prompt"],
                "additionalProperties": false
            }),
        ),
        (
            MISSION_TELL_TOOL,
            "Send words to a project or task that exists: they steer it while it works, go on with it when it is over, put away or not, and answer the question it asked the person. When its computer is away they wait and go out once it is back.",
            json!({
                "type": "object",
                "properties": {
                    "project": {"type": "string", "description": reference},
                    "message": {"type": "string", "description": "What to tell it, complete in itself. To a question: the person's own answer (the choice they named, or their words), nothing added."},
                    "when": {"type": "string", "enum": ["now", "after"], "description": "now (default), or after: once its current turn is over."},
                    "files": files
                },
                "required": ["project", "message"],
                "additionalProperties": false
            }),
        ),
        (
            MISSION_STOP_TOOL,
            "Stop a project or task that is working. Its work so far is kept, and mission_tell goes on with it.",
            json!({
                "type": "object",
                "properties": {"project": {"type": "string", "description": reference}},
                "required": ["project"],
                "additionalProperties": false
            }),
        ),
        (
            MISSION_TIDY_TOOL,
            "Tidy the garden: mark projects read, put them away, bring them back, keep them out for good, or let them go again. Name projects, or say all: read (everything already looked at) or finished (everything over, looked at or not). Work that runs or waits for the person stays out. look_after: you see these projects through until they are finished (merged and pushed, for code); leave_to_person: you no longer do.",
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["mark_read", "put_away", "bring_back", "keep", "unkeep", "look_after", "leave_to_person"]},
                    "projects": {"type": "array", "items": {"type": "string"}, "description": "References."},
                    "all": {"type": "string", "enum": ["read", "finished"], "description": "With mark_read or put_away, instead of projects."},
                    "profile": {"type": "string", "description": "With all: only this profile (its id)."}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        ),
        (
            MISSION_SCHEDULE_TOOL,
            "Routines: work a profile does by itself, again and again, at set times. list them, create one, change one (its title, prompt or time: give what is to be new), pause, resume, run_now or remove one. create wakes an agent for every run: only for work that takes thought each time. To watch or check something, have a project make a script automation instead (mission_start or mission_tell); those are listed here too, and paused, resumed, run or removed the same way.",
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "create", "change", "pause", "resume", "run_now", "remove"]},
                    "routine": {"type": "string", "description": "change, pause, resume, run_now, remove: its reference from list."},
                    "profile": {"type": "string", "description": "create: who does it (id). list: only this profile."},
                    "title": {"type": "string", "description": "create: its name, under 60 characters."},
                    "prompt": {"type": "string", "description": "create: the brief for every run, complete in itself."},
                    "effort": effort,
                    "at": {"type": "string", "description": "create: time of day, HH:MM, 24 h, local time."},
                    "days": {"type": "array", "items": {"type": "string", "enum": ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]}, "description": "create, with at: leave out for every day."},
                    "every_minutes": {"type": "integer", "minimum": 1, "description": "create, instead of at."},
                    "cron": {"type": "string", "description": "create, instead of at, for anything else: 0 9 1 * * is the 1st of each month at 9."},
                    "computer": {"type": "string", "description": "create: leave out unless the person named one."}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        ),
        (
            MISSION_KEEP_TOOL,
            "What the person wants kept. With a day: a day ahead, which they have to keep or have something ready by (most are found in the work by themselves, under COMING UP). Without one: a word of theirs that holds from now on for all work of a profile, or everywhere; every agent there is told at each turn. drop what is off or holds no longer.",
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["keep", "drop"]},
                    "profile": {"type": "string", "description": "keep: the profile it belongs to (its id). For a word that is meant everywhere, leave it out."},
                    "day": {"type": "string", "description": "keep: the day, as 2027-01-14. Leave it out for a word that holds."},
                    "what": {"type": "string", "description": "keep: what is on that day, as in a calendar, at most six words, with the time when they said one (Statistics exam, 9:00). Else what holds, in one sentence of their words, said to an agent that heard nothing of it (The club's texts are in German)."},
                    "known": {"type": "string", "description": "The reference of one that is kept, like d-1a2b3c or w-1a2b3c: the one to drop, or that this takes the place of."},
                    "computer": {"type": "string", "description": "keep: leave out unless the person named one."}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        ),
        (
            MISSION_PROMISE_TOOL,
            "What you owe the person. promise: you say you will do something once something else has happened; ZLO watches for that and wakes you, and you do it then, with no new message of theirs. Use it whenever you would otherwise tell them to ask you again. kept: it is done (what: what came of it). drop: they no longer want it. That you will say what came of a project you start is kept by itself.",
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["promise", "kept", "drop"]},
                    "what": {"type": "string", "description": "promise: what you will do then, complete in itself, in one sentence (Move Luft to the Games garden). kept: what came of it."},
                    "once": {"type": "string", "enum": ["project_over", "updated", "computer_back", "at"], "description": "promise: what has to happen first. updated: ZLO itself runs a newer version here."},
                    "project": {"type": "string", "description": format!("once=project_over. {reference}")},
                    "computer": {"type": "string", "description": "once=computer_back: which one."},
                    "at": {"type": "string", "description": "once=at: the time, as 2027-01-14 09:00."},
                    "known": {"type": "string", "description": "kept, drop: its reference, like p-1a2b3c."}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        ),
        (
            MISSION_PROFILE_TOOL,
            "The person's profiles themselves. create a new one without starting work in it, move one to another garden, or delete one. What they did not say about a new one is set up as in their other profiles (agent and model, access, tools, skills); the answer says what it got. delete takes a profile off the garden, on every computer unless one is named, and pauses its routines; its projects and files are kept. There are two gardens: the main one, and Games (the Games view, also called the gaming garden or game sky). move changes only where its planet stands, on every computer; its projects, files, settings, routines and running work stay as they are. The tabs in the main garden are sections, not gardens.",
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["create", "move", "delete"]},
                    "profile": {"type": "string", "description": "move, delete: its id."},
                    "garden": {"type": "string", "description": "move: where it goes, main or games; if they named anything else, their word for it."},
                    "name": {"type": "string", "description": "create: what the person calls it, in a word or three."},
                    "about": {"type": "string", "description": "create: what it is for, in one line of their words, under 160 characters."},
                    "soul": {"type": "string", "description": "create: written to the agent there, in 3 to 6 plain sentences, from what they said: its field, what they are after, how they want things done. Leave it out when they said nothing of that."},
                    "folder": {"type": "string", "description": "create: only when they said where its files are."},
                    "section": {"type": "string", "description": "create: the section it goes under, when they named one or it plainly belongs in one that is there."},
                    "like": {"type": "string", "description": "create: only when they want it set up like one certain profile: its id."},
                    "model": {"type": "string", "description": "create: only when they named an agent or model, as they said it."},
                    "access": {"type": "string", "enum": ["full_access", "ask_first"], "description": "create: only when they said whether it may act without asking them."},
                    "computer": {"type": "string", "description": "Leave out unless the person named one."}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        ),
        (
            MISSION_PRESENT_TOOL,
            MISSION_PRESENT_WORDS,
            json!({
                "type": "object",
                "properties": {
                    "show": {"type": "string", "enum": ["project", "file", "change", "profile", "decision", "history", "catch_up", "side_chat", "activity", "agents", "browser", "routines", "computers", "settings"]},
                    "project": {"type": "string", "description": format!("show=project, file, change or side_chat. {reference}")},
                    "file": {"type": "string", "description": "show=file: which of the documents it made, by name; leave out for the first."},
                    "open": {"type": "boolean", "description": "show=project: also open it to read."},
                    "profile": {"type": "string", "description": "show=profile: its id. show=history: its id, or leave out for everybody's."},
                    "decision": {"type": "string", "description": "show=decision: its reference, like !7c1e02."},
                    "suggestion": {"type": "string", "description": "show=decision, for a question only: the choice you would make."},
                    "page": {"type": "string", "enum": SettingsPage::NAMES, "description": "show=settings: which page."},
                    "item": {"type": "string", "description": "show=settings: what to open there: a profile's id, a model provider's (its key), a plugin's (its setup)."}
                },
                "required": ["show"],
                "additionalProperties": false
            }),
        ),
        (
            MISSION_SETTINGS_TOOL,
            MISSION_SETTINGS_WORDS,
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "get", "set"]},
                    "query": {"type": "string", "description": "list: words from a key or what it does."},
                    "key": {"type": "string", "description": "get, set: the setting's key."},
                    "value": {"description": "set: a string, number, true or false, a list, an object or null, as the setting takes it."},
                    "computer": {"type": "string", "description": "Leave out unless the person named one; all for every linked one."}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        ),
        (
            MISSION_APP_TOOL,
            MISSION_APP_WORDS,
            json!({
                "type": "object",
                "properties": {
                    "do": {"type": "string", "enum": app::Deed::NAMES},
                    "query": {"type": "string", "description": "plugins, skills: what it should be good for."},
                    "name": {"type": "string", "description": "The plugin, skill, key or agent program; or the new name."},
                    "url": {"type": "string", "description": "add_mcp_server: its address."},
                    "project": {"type": "string", "description": reference},
                    "model": {"type": "string", "description": "project_model: an agent or a model, in the person's words."},
                    "preference": {"type": "string", "enum": ["prefer", "normal", "less_often", "manual_only"]},
                    "computer": {"type": "string", "description": "Where, or which one. Leave out unless the person named one."}
                },
                "required": ["do"],
                "additionalProperties": false
            }),
        ),
    ]
}

/// Build Nova's capabilities for a run on the `nova` profile.
pub fn nova_capabilities(
    engine: Arc<Engine>,
    surface_handle: Arc<NovaSurfaceHandle>,
    fallback_user_id: UserId,
    unattended: bool,
) -> Result<Vec<SyntheticCapability>, AgentLoopHostError> {
    nova_tool_specs()
        .into_iter()
        .map(|(name, desc, schema)| {
            Ok(SyntheticCapability::new(
                SyntheticCapabilityDescriptor::new(
                    &nova_capability_id(name),
                    name,
                    desc,
                    schema,
                    // Nothing here opens an approval card: what changes
                    // something runs only on the person's own message
                    // (`desk`), through the operations their clicks use.
                    SyntheticCapabilityEffect::ReadOnly,
                )?,
                Arc::new(NovaToolHandler {
                    name,
                    engine: Arc::clone(&engine),
                    surface_handle: Arc::clone(&surface_handle),
                    fallback_user_id: fallback_user_id.clone(),
                    unattended,
                }),
            ))
        })
        .collect()
}

struct NovaToolHandler {
    name: &'static str,
    engine: Arc<Engine>,
    surface_handle: Arc<NovaSurfaceHandle>,
    fallback_user_id: UserId,
    unattended: bool,
}

#[async_trait]
impl SyntheticCapabilityHandler for NovaToolHandler {
    fn validate_provider_arguments(&self, arguments: &Value) -> Result<(), AgentLoopHostError> {
        if arguments.is_object() || arguments.is_null() {
            Ok(())
        } else {
            Err(AgentLoopHostError::new(
                AgentLoopHostErrorKind::InvalidInvocation,
                "mission tool arguments must be a JSON object",
            ))
        }
    }

    async fn invoke(
        &self,
        invocation: SyntheticCapabilityInvocation,
    ) -> Result<Resolution, AgentLoopHostError> {
        let run = &invocation.run_context;
        let caller = ProductSurfaceCaller::new(
            run.scope.tenant_id.clone(),
            run.acting_user_id(&self.fallback_user_id),
            run.scope.agent_id.clone(),
            run.scope.project_id.clone(),
        );
        // Defense in depth: the calling thread is checked, not assumed.
        let said = if is_nova_thread(&self.engine, &run.thread_id).await {
            run_nova_tool(
                &self.engine,
                &self.surface_handle,
                run.thread_id.clone(),
                caller,
                (self.name, &invocation.input),
                self.unattended,
            )
            .await
        } else {
            Err(Refusal::new("not_nova", "Only Nova has the mission tools."))
        };
        let (output, summary) = match said {
            Ok(text) => (json!({"result": text}), format!("{} done", self.name)),
            Err(refusal) => (
                json!({"ok": false, "error": refusal.code, "message": refusal.message}),
                format!("{} failed: {}", self.name, refusal.message),
            ),
        };
        let write = invocation
            .result_writer
            .write_capability_result(CapabilityResultWrite {
                run_context: &invocation.run_context,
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

/// Run one of Nova's tools as `caller`, who the calling code has checked is
/// on Nova's thread (`thread`). `unattended`: the run did not come from the
/// person's own message, so it may read, show and propose, nothing else.
pub(super) async fn run_nova_tool(
    engine: &Arc<Engine>,
    handle: &NovaSurfaceHandle,
    thread: ThreadId,
    caller: ProductSurfaceCaller,
    (name, input): (&str, &Value),
    unattended: bool,
) -> Result<String, Refusal> {
    let garden = Garden {
        engine,
        handle,
        thread,
        caller,
        unattended,
    };
    // ZLO woke her for something she owes: the person asked for it then.
    let acts = unattended && engine.store().nova_acts(&garden.owner(), now_ms()).await?;
    if acts && promises::takes_their_word(name, input) {
        return Err(Refusal::new(
            "not_the_persons_message",
            "Nothing was done: this takes a message of the person's own. Say what you would do.",
        ));
    }
    Garden {
        unattended: unattended && !acts,
        ..garden
    }
    .run(name, input)
    .await
}

async fn is_nova_thread(engine: &Engine, thread_id: &ThreadId) -> bool {
    match engine.store().thread(thread_id).await {
        Ok(thread) => thread.as_ref().is_some_and(ThreadRecord::host_tools_only),
        Err(error) => {
            tracing::debug!(%error, "thread unreadable; it gets no mission tools");
            false
        }
    }
}

/// Build the synthetic capabilities for an orchestrated thread: Nova's scoped
/// `mission_*` set when `thread_id` belongs to the Nova profile, or the
/// ordinary `t3_*` orchestrator set and the settings tools otherwise.
pub async fn orchestrator_or_nova_capabilities(
    engine: Arc<Engine>,
    nova_surface: Option<&Arc<NovaSurfaceHandle>>,
    thread_id: &ThreadId,
    fallback_user_id: UserId,
    unattended: bool,
) -> Result<Vec<SyntheticCapability>, AgentLoopHostError> {
    if is_nova_thread(&engine, thread_id).await {
        match nova_surface {
            Some(surface) => {
                nova_capabilities(engine, Arc::clone(surface), fallback_user_id, unattended)
            }
            None => Ok(Vec::new()),
        }
    } else {
        let mut tools =
            super::tools::orchestrator_capabilities(engine, fallback_user_id.clone(), unattended)?;
        if let Some(surface) = nova_surface {
            tools.extend(super::settings_tools::settings_capabilities(
                Arc::clone(surface),
                fallback_user_id,
            )?);
        }
        Ok(tools)
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
