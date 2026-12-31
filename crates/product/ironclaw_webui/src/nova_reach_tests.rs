//! Nova can manage the app, and stays able to: every operation that changes
//! something and that a page of the app can call is listed here with the way
//! she has to it, or with why it is not hers.
//!
//! The game sky is not here: its one route plays and changes a game, which is
//! the work of the game's own project (`zlo_game`).
//!
//! A new route fails this test until it has a line. Give it a way first: a
//! setting is a key (`ironclaw_assistant::orchestration::settings_tools`),
//! anything else a deed (`nova_tools::app`). [`Reach::Person`] is for what
//! only they can give: a secret, a sign-in, a consent, a permission. Nova
//! then opens the page (`mission_present` show=settings).

use std::collections::{BTreeMap, BTreeSet};

use ironclaw_host_api::action::NetworkMethod;

use Reach::{Page, Person, Plumbing, Tool, Work};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// Nova does it: with this tool, and by this name of it.
    Tool(&'static str, &'static str),
    /// Only the person can give it, and why.
    Person(&'static str),
    /// It could be hers and is not yet, and why. She opens the page.
    Page(&'static str),
    /// The inside of one project: its agent's, or part of how the person
    /// reads and writes there.
    Work,
    /// Between an app and its engine, or two computers: nobody's to press.
    Plumbing,
}

const SETTING: &str = "mission_settings";
const APP: &str = "mission_app";
const PROFILE: &str = "mission_profile";
const ROUTINE: &str = "mission_schedule";
const TIDY: &str = "mission_tidy";

const REACH: &[(&str, Reach)] = &[
    // Settings: models and providers.
    (
        "webui.v2.upsert_llm_provider",
        Tool(SETTING, "llm.provider."),
    ),
    (
        "webui.v2.delete_llm_provider",
        Tool(SETTING, "llm.provider."),
    ),
    ("webui.v2.set_active_llm", Tool(SETTING, "llm.default")),
    (
        "webui.v2.set_user_model_policy",
        Tool(SETTING, "llm.model_policy"),
    ),
    (
        "webui.v2.set_user_model_preference",
        Tool(SETTING, "llm.model_preference"),
    ),
    ("webui.v2.task_models.set", Tool(SETTING, "llm.task.")),
    (
        "webui.v2.mission.nova_model_set",
        Tool(SETTING, "nova.model"),
    ),
    (
        "webui.v2.orchestrator.thread_route_set",
        Tool(APP, "project_model"),
    ),
    ("webui.v2.list_llm_models", Plumbing),
    ("webui.v2.test_llm_connection", Plumbing),
    ("webui.v2.start_codex_login", Person("a sign-in")),
    ("webui.v2.start_nearai_login", Person("a sign-in")),
    ("webui.v2.complete_nearai_wallet_login", Person("a sign-in")),
    // Agent programs, and this installation.
    (
        "webui.v2.orchestrator.providers_rescan",
        Tool(APP, "find_agents"),
    ),
    ("webui.v2.cli_updates.check", Tool(APP, "update_agent")),
    ("webui.v2.cli_updates.start", Tool(APP, "update_agent")),
    (
        "webui.v2.cli_updates.cancel",
        Page("it is over before it is said"),
    ),
    ("webui.operator.update_check", Tool(APP, "check_updates")),
    ("webui.operator.update_start", Tool(APP, "update_zlo")),
    ("webui.operator.update_install", Tool(APP, "update_zlo")),
    ("webui.operator.update_download", Tool(APP, "update_zlo")),
    ("webui.operator.update_enable", Tool(APP, "updates_on")),
    ("webui.operator.update_disable", Tool(APP, "updates_off")),
    (
        "webui.v2.operator.service_lifecycle",
        Page("stopping it would stop her"),
    ),
    ("webui.v2.operator.set_config_key", Tool(SETTING, "tool.")),
    ("webui.v2.operator.validate_config", Plumbing),
    (
        "webui.v2.operator.run_setup",
        Page("the first setup, before she is there"),
    ),
    ("webui.v2.app.settings_answer", Plumbing),
    // Profiles.
    ("webui.v2.profiles.create", Tool(PROFILE, "create")),
    ("webui.v2.profiles.create_fresh", Tool(PROFILE, "create")),
    ("webui.v2.profiles.update", Tool(SETTING, "profile.")),
    ("webui.v2.profiles.delete", Tool(PROFILE, "delete")),
    (
        "webui.v2.profiles.import_hermes",
        Tool(APP, "import_profiles"),
    ),
    (
        "webui.v2.profiles.thread_create",
        Tool("mission_start", "profile"),
    ),
    (
        "webui.v2.profiles.cloud_set",
        Person("a consent to upload a folder"),
    ),
    // Permissions and keys.
    (
        "webui.v2.settings.set_tools_auto_approve",
        Tool(SETTING, "agent.auto_approve_tools"),
    ),
    (
        "webui.v2.settings.set_tool_permission",
        Tool(SETTING, "tool."),
    ),
    ("webui.v2.service_keys.set", Person("a secret")),
    ("webui.v2.service_keys.import", Tool(APP, "import_key")),
    ("webui.v2.service_keys.remove", Tool(APP, "remove_key")),
    // Skills.
    ("webui.v2.search_skills", Tool(APP, "skills")),
    ("webui.v2.install_skill", Tool(APP, "install_skill")),
    ("webui.v2.remove_skill", Tool(APP, "remove_skill")),
    (
        "webui.v2.update_skill",
        Page("a skill's text is written by an agent of a profile"),
    ),
    ("webui.v2.set_skill_auto_activate", Tool(SETTING, "skill.")),
    (
        "webui.v2.set_auto_activate_learned",
        Tool(SETTING, "skills.auto_activate_learned"),
    ),
    ("webui.v2.set_skill_listing_pin", Tool(SETTING, "skill.")),
    // Plugins.
    ("webui.v2.install_extension", Tool(APP, "install_plugin")),
    ("webui.v2.remove_extension", Tool(APP, "remove_plugin")),
    (
        "webui.v2.register_hosted_mcp_extension",
        Tool(APP, "add_mcp_server"),
    ),
    (
        "webui.v2.extensions.settings.set",
        Tool(SETTING, "extension."),
    ),
    ("webui.v2.setup_extension", Person("a secret or a sign-in")),
    ("webui.v2.grant_extension_consent", Person("a consent")),
    (
        "webui.v2.import_extension",
        Page("a file of theirs is chosen"),
    ),
    ("webui.v2.ironhub_deliver_install", Plumbing),
    (
        "webui.v2.operator.replace_extension_configuration",
        Person("a secret"),
    ),
    (
        "webui.v2.computer_use.plugin_action",
        Person("control of their screen"),
    ),
    ("webui.v2.plugin_ui.render", Plumbing),
    (
        "webui.v2.plugin_ui.event",
        Page("a page of the plugin's own"),
    ),
    // Notifications.
    (
        "webui.v2.set_notification_channels",
        Tool(SETTING, "notifications.channels"),
    ),
    (
        "webui.v2.notification_setup_enable",
        Page("it is confirmed on the other service"),
    ),
    (
        "webui.v2.notification_setup_disable",
        Page("beside the switch that turns it on"),
    ),
    (
        "webui.v2.mark_all_notifications_read",
        Tool(APP, "mark_notices_read"),
    ),
    (
        "webui.v2.mark_notification_read",
        Tool(APP, "mark_notices_read"),
    ),
    ("webui.v2.archive_notification", Page("one line of a list")),
    // Memory.
    ("webui.v2.memory.wiki.init", Tool(APP, "start_wiki")),
    (
        "webui.v2.memory.write",
        Page("memory is written by the agents it is for"),
    ),
    (
        "webui.v2.memory.archive",
        Page("memory is written by the agents it is for"),
    ),
    (
        "webui.v2.memory.supermemory.delete_document",
        Page("it is gone for good"),
    ),
    (
        "webui.v2.memory.supermemory.forget",
        Page("it is gone for good"),
    ),
    // Routines.
    ("webui.v2.schedules.create", Tool(ROUTINE, "create")),
    ("webui.v2.schedules.update", Tool(ROUTINE, "change")),
    ("webui.v2.schedules.delete", Tool(ROUTINE, "remove")),
    ("webui.v2.schedules.run", Tool(ROUTINE, "run_now")),
    ("webui.v2.schedules.preview", Plumbing),
    ("webui.v2.schedules.rotate_secret", Person("a secret")),
    ("webui.v2.rename_automation", Tool(ROUTINE, "change")),
    ("webui.v2.pause_automation", Tool(ROUTINE, "pause")),
    ("webui.v2.resume_automation", Tool(ROUTINE, "resume")),
    ("webui.v2.run_automation", Tool(ROUTINE, "run_now")),
    ("webui.v2.delete_automation", Tool(ROUTINE, "remove")),
    (
        "webui.v2.automation_screen_reads",
        Person("a permission to look at the screen"),
    ),
    // The garden.
    ("webui.v2.mission.start", Tool("mission_start", "profile")),
    ("webui.v2.mission.keep", Tool("mission_keep", "keep")),
    ("webui.v2.mission.present", Tool("mission_present", "show")),
    ("webui.v2.mission.project_read", Tool(TIDY, "mark_read")),
    ("webui.v2.mission.project_settle", Tool(TIDY, "put_away")),
    ("webui.v2.inbox.mutate", Tool(TIDY, "look_after")),
    ("webui.v2.mission.attention_mark", Plumbing),
    ("webui.v2.mission.nova_thread", Plumbing),
    ("webui.v2.suggestions.generate", Plumbing),
    (
        "webui.v2.suggestions.start",
        Tool("mission_start", "profile"),
    ),
    ("webui.v2.suggestions.dismiss", Page("one line of a list")),
    ("webui.v2.session_import.run", Tool(APP, "import_sessions")),
    // Computers.
    ("webui.environment.rename", Tool(APP, "rename_computer")),
    ("webui.peer.link_preference", Tool(APP, "prefer_computer")),
    ("webui.peer.link_forget", Tool(APP, "forget_computer")),
    ("webui.peer.link", Person("a pairing code")),
    ("webui.environment.pairing_codes", Person("a pairing code")),
    ("webui.environment.pair", Person("a pairing code")),
    ("webui.environment.pair_tailnet", Person("a sign-in")),
    ("webui.environment.device_revoke", Person("who may come in")),
    (
        "webui.peer.link_limits_set",
        Page("how much another computer may do here"),
    ),
    (
        "webui.v2.operator.device_roles_offer",
        Tool(SETTING, "devices.nova_runs_on"),
    ),
    (
        "webui.agent_requests.answer",
        Person("a secret or a pairing"),
    ),
    ("webui.peer.link_task_end", Tool("mission_stop", "project")),
    ("webui.peer.tool", Plumbing),
    ("webui.peer.self_forget", Plumbing),
    ("webui.peer.config_sync_export", Plumbing),
    ("webui.peer.config_sync_apply", Plumbing),
    ("webui.peer.thread_arrival", Plumbing),
    ("webui.v2.operator.config_sync_apply", Plumbing),
    ("webui.v2.operator.config_sync_export", Plumbing),
    // Other people on this ZLO, and what is given to the public.
    ("webui.v2.admin.create_user", Person("who may come in")),
    ("webui.v2.admin.update_user", Person("who may come in")),
    ("webui.v2.admin.delete_user", Person("who may come in")),
    ("webui.v2.admin.set_user_status", Person("who may come in")),
    ("webui.v2.admin.set_user_role", Person("who may come in")),
    ("webui.v2.admin.put_user_secret", Person("a secret")),
    ("webui.v2.admin.delete_user_secret", Person("a secret")),
    (
        "webui.v2.create_project",
        Page("shared folders, which the app does not show"),
    ),
    (
        "webui.v2.update_project",
        Page("shared folders, which the app does not show"),
    ),
    (
        "webui.v2.delete_project",
        Page("shared folders, which the app does not show"),
    ),
    ("webui.v2.add_project_member", Person("who may come in")),
    ("webui.v2.update_project_member", Person("who may come in")),
    ("webui.v2.remove_project_member", Person("who may come in")),
    (
        "webui.v2.authorize_trace_hold",
        Person("a consent to publish"),
    ),
    ("webui.v2.trace_account_login_link", Person("a sign-in")),
    // Inside one project.
    ("webui.v2.create_thread", Work),
    ("webui.v2.delete_thread", Work),
    ("webui.v2.session_channel_message", Work),
    ("webui.v2.attachment_chunk", Work),
    ("webui.v2.cancel_run", Work),
    ("webui.v2.retry_run", Work),
    ("webui.v2.resolve_gate", Person("an approval")),
    ("webui.v2.execute_command", Work),
    ("webui.v2.goals.set", Work),
    ("webui.v2.computer_use.control", Work),
    ("webui.v2.orchestrator.queue_mutate", Work),
    ("webui.v2.orchestrator.task_cancel", Work),
    ("webui.v2.orchestrator.thread_action", Work),
    ("webui.v2.orchestrator.thread_console_control", Work),
    ("webui.v2.orchestrator.thread_fork", Work),
    ("webui.v2.orchestrator.thread_git_change", Work),
    ("webui.v2.orchestrator.thread_merge_back", Work),
    ("webui.v2.orchestrator.thread_move_done", Plumbing),
    ("webui.v2.orchestrator.thread_move_export", Plumbing),
    ("webui.v2.orchestrator.thread_move_import", Plumbing),
    ("webui.v2.orchestrator.thread_offload", Work),
    ("webui.v2.thread_move_to_peer", Tool(APP, "move_project")),
    (
        "webui.v2.orchestrator.thread_worktree",
        Tool(APP, "clean_worktrees"),
    ),
];

/// Every route of the app that changes something.
fn changing() -> BTreeSet<String> {
    let mut all = crate::webui_v2::webui_v2_routes_with_artifact_flags(true, true);
    all.extend(crate::environment_access::route_descriptors());
    all.extend(crate::peer_routes::route_descriptors());
    all.extend(crate::peer_sync_routes::descriptors());
    all.extend(crate::peer_move_routes::routes().1);
    all.extend(crate::self_update::route_descriptors());
    all.into_iter()
        .filter(|route| route.method() != NetworkMethod::Get)
        .map(|route| route.route_id().as_str().to_string())
        .collect()
}

#[test]
fn nova_reaches_whatever_the_app_can_change_or_it_says_why_not() {
    let known: BTreeMap<&str, Reach> = REACH.iter().copied().collect();
    assert_eq!(known.len(), REACH.len(), "a route stands here once");
    let routes = changing();
    let new: Vec<_> = routes
        .iter()
        .filter(|route| !known.contains_key(route.as_str()))
        .collect();
    assert!(
        new.is_empty(),
        "no way for Nova to {new:?}: give her one (a settings key or a `nova_tools::app` deed), \
         then a line in REACH"
    );
    let gone: Vec<_> = known.keys().filter(|id| !routes.contains(**id)).collect();
    assert!(gone.is_empty(), "no such routes any more: {gone:?}");
}

/// What is said to be a tool's is one its words speak of.
#[test]
fn the_ways_named_here_are_there() {
    let prompts = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let prompts = prompts.join("../ironclaw_assistant/prompts");
    let read = |file: &str| std::fs::read_to_string(prompts.join(file)).unwrap();
    let settings = read("mission_settings_tool.md");
    let app = read("mission_app_tool.md");
    for (route, reach) in REACH {
        let Tool(tool, name) = reach else { continue };
        let words = match *tool {
            SETTING => &settings,
            APP => &app,
            _ => continue,
        };
        assert!(
            words.contains(name),
            "{route}: {tool} does not tell of {name}"
        );
    }
}

/// Of what is the person's to manage and needs nothing only they have, she
/// does nearly all.
#[test]
fn most_of_the_app_is_hers_to_manage() {
    let count = |is: fn(&Reach) -> bool| REACH.iter().filter(|(_, reach)| is(reach)).count();
    let (hers, not_yet) = (
        count(|r| matches!(r, Tool(..))),
        count(|r| matches!(r, Page(_))),
    );
    assert!(
        hers * 100 >= (hers + not_yet) * 75,
        "{hers} of {} operations are hers",
        hers + not_yet
    );
}
