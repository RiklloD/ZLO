//! Headless scenes: named fixture states for `--snap out.png --scene NAME`
//! (and `--tree`, `--script`). Every area adds scenes for its views here, so
//! each port is checked by rendering, not only by compiling. A scene sets
//! `s.conn = Conn::Ready` and fills the state with fixture data; no gateway
//! is needed. Keep fixture builders in the owning module
//! (e.g. `chat::fixtures`) and list them here, one line each, sorted.

use crate::design::gallery;
use crate::mission::desk::{Place, scenes as desk};
use crate::mission::nova_fixtures;
use crate::state::{Conn, Page, State};
use crate::workspace::fixtures as ws;

/// One scene: its name and the fixture that fills the state.
pub type Scene = (&'static str, fn(&mut State));

/// The UI font size the `*-large-type` scenes ask for (default 16).
const LARGE_TYPE: f32 = 20.;

pub const SCENES: &[Scene] = &[
    // Frame-time bench scenes (`bench.rs`, `bench/run.py`).
    ("bench-dock", crate::bench::dock),
    ("bench-mission", crate::bench::mission),
    ("bench-mission-18", crate::bench::mission_18),
    ("bench-mission-60", crate::bench::mission_60),
    ("bench-mission-8", crate::bench::mission_8),
    ("bench-scroll", crate::bench::scroll),
    ("bench-shelf", crate::bench::shelf),
    ("bench-sidebar", crate::bench::sidebar),
    ("bench-stream", crate::bench::stream),
    ("bench-switch", crate::bench::switch),
    ("bench-tools", crate::bench::tools),
    ("bench-typing", crate::bench::typing),
    ("chat-context-banner", crate::chat::fixtures::context_banner),
    ("chat-long-draft", crate::chat::fixtures::long_draft),
    ("chat-wallpaper-alpenglow", |s| {
        crate::chat::fixtures::wallpaper_window(s, "alpenglow", 0.25)
    }),
    ("chat-wallpaper-conversation", |s| {
        crate::chat::fixtures::wallpaper_area(s, "conversation")
    }),
    ("chat-wallpaper-galaxy", |s| {
        crate::chat::fixtures::wallpaper_window(s, "galaxy", 0.25)
    }),
    ("chat-wallpaper-nebula", |s| {
        crate::chat::fixtures::wallpaper_window(s, "nebula", 0.25)
    }),
    ("chat-wallpaper-pane", |s| {
        crate::chat::fixtures::wallpaper_area(s, "pane")
    }),
    ("chat-wallpaper-window", |s| {
        crate::chat::fixtures::wallpaper_window(s, "dusk", 0.35)
    }),
    // A reconnect's loading screen (the caption shows late).
    ("loading", |s| {
        s.fixture = true;
        s.conn = crate::state::Conn::Connecting;
    }),
    // The launch intro frozen at chosen seconds (`workspace::intro`).
    ("launch-0.15", |s| launch(s, 0.15)),
    ("launch-0.3", |s| launch(s, 0.3)),
    ("launch-0.45", |s| launch(s, 0.45)),
    ("launch-0.6", |s| launch(s, 0.6)),
    ("launch-0.75", |s| launch(s, 0.75)),
    ("launch-0.9", |s| launch(s, 0.9)),
    ("launch-1.05", |s| launch(s, 1.05)),
    ("launch-1.15", |s| launch(s, 1.15)),
    ("launch-1.25", |s| launch_reveal(s, 1.25)),
    ("launch-1.35", |s| launch_reveal(s, 1.35)),
    ("launch-1.5", |s| launch_reveal(s, 1.5)),
    ("launch-wait", |s| launch(s, 2.5)),
    ("launch-0.6-light", |s| {
        launch(s, 0.6);
        light_theme(s);
    }),
    ("launch-1.15-light", |s| {
        launch(s, 1.15);
        light_theme(s);
    }),
    ("launch-1.35-light", |s| {
        launch_reveal(s, 1.35);
        light_theme(s);
    }),
    ("launch-reduced", |s| {
        launch(s, 0.1);
        s.intro = crate::workspace::intro::Intro::frozen(0.1, None, true);
    }),
    ("appearance", |s| {
        page_with(s, Page::Appearance, crate::pages::settings::fixture)
    }),
    // Appearance with the dark-theme select open: its listbox sits under the field.
    ("appearance-select-open", |s| {
        page_with(s, Page::Appearance, crate::pages::settings::fixture);
        s.pages.settings.appearance_menu = Some("dark-theme");
    }),
    // Appearance → UI font size at 20 pt: every shared text style follows.
    ("appearance-large-type", |s| {
        page_with(s, Page::Appearance, crate::pages::settings::fixture);
        s.prefs.ui_font_size = LARGE_TYPE;
    }),
    ("appearance-translucent", |s| {
        page_with(s, Page::Appearance, crate::pages::settings::fixture);
        // Headless renders draw the shell's translucent fills (no material).
        s.prefs.translucent = true;
    }),
    ("computers", |s| {
        page_with(
            s,
            Page::Computers,
            crate::pages::computers::fixtures::computers,
        )
    }),
    ("computers-light", |s| {
        page_with(s, Page::Chat, crate::pages::computers::fixtures::light)
    }),
    ("computers-light-paired", |s| {
        page_with(
            s,
            Page::Computers,
            crate::pages::computers::fixtures::light_paired,
        )
    }),
    ("computers-pairing", |s| {
        page_with(
            s,
            Page::Computers,
            crate::pages::computers::fixtures::pairing,
        )
    }),
    ("computers-agent-links", |s| {
        page_with(
            s,
            Page::Computers,
            crate::pages::computers::fixtures::agent_links,
        )
    }),
    ("computers-linked", |s| {
        page_with(
            s,
            Page::Computers,
            crate::pages::computers::fixtures::linked,
        )
    }),
    ("computers-sync-notes", |s| {
        page_with(
            s,
            Page::Computers,
            crate::pages::computers::fixtures::synced_with_notes,
        )
    }),
    ("computers-linked-pairing", |s| {
        page_with(s, Page::Computers, |s| {
            crate::pages::computers::fixtures::linked(s);
            s.remote.page.pair_open = Some(true);
            s.remote.page.issued = Some(crate::remote::pairing::Issued::new(
                "7KQ2-M9XD-4TRA".into(),
                chrono::Utc::now() + chrono::Duration::minutes(5),
                "https://loriks-macbook-pro.tailabc123.ts.net/pair#code=7KQ2-M9XD-4TRA".into(),
                crate::remote::pairing::PairingScope::Full,
            ));
        })
    }),
    ("computers-remote", |s| {
        page_with(
            s,
            Page::Computers,
            crate::pages::computers::fixtures::remote,
        )
    }),
    ("automation-form", |s| {
        page_with(
            s,
            Page::Automations,
            crate::pages::automations::fixture_form,
        )
    }),
    ("automations", |s| {
        page_with(s, Page::Automations, crate::pages::automations::fixture)
    }),
    // Asked whether to delete the first one, with Studio linked.
    ("automations-remove", |s| {
        crate::pages::computers::fixtures::synced(s, false);
        page_with(s, Page::Automations, crate::pages::automations::fixture);
        let first = s.pages.automations.items.first();
        s.pages.automations.confirm_delete = first.map(|a| a.automation_id.to_string());
    }),
    ("chat", crate::chat::fixtures::chat),
    ("chat-offload", crate::chat::fixtures::offload),
    ("chat-plugin-offload", crate::chat::fixtures::plugin_offload),
    ("chat-gate", crate::chat::fixtures::gate),
    ("chat-sign-in", crate::chat::fixtures::sign_in),
    ("chat-long", crate::chat::fixtures::long),
    ("chat-diagram", crate::chat::fixtures::diagram),
    ("chat-charts", crate::chat::fixtures::charts),
    ("chat-notes", crate::chat::fixtures::notes),
    ("chat-notes-light", |s| {
        crate::chat::fixtures::notes(s);
        light_theme(s);
    }),
    ("chat-charts-light", |s| {
        crate::chat::fixtures::charts(s);
        light_theme(s);
    }),
    ("chat-viewer", crate::chat::viewer::fixture),
    ("chat-large-type", |s| {
        crate::chat::side::fixtures::activity(s);
        s.prefs.ui_font_size = LARGE_TYPE;
    }),
    ("chat-menu", crate::chat::fixtures::menu),
    ("chat-question", crate::chat::fixtures::question),
    ("chat-question-one", crate::chat::fixtures::ask),
    ("chat-question-one-light", |s| {
        crate::chat::fixtures::ask(s);
        light_theme(s);
    }),
    ("chat-running", crate::chat::fixtures::running),
    ("chat-cli-turn", crate::chat::fixtures::cli_turn_settled),
    ("chat-cli-turn-open", crate::chat::fixtures::cli_turn_open),
    ("chat-cli-turn-live", crate::chat::fixtures::cli_turn_live),
    (
        "chat-commentary-live",
        crate::chat::fixtures::commentary_live,
    ),
    ("chat-secret", |s| {
        crate::chat::fixtures::secret_request(s, false)
    }),
    ("chat-secret-fields", |s| {
        crate::chat::fixtures::secret_request(s, true)
    }),
    ("chat-steering", crate::chat::fixtures::steering),
    ("chat-steering-queue-default", |s| {
        crate::chat::fixtures::steering(s);
        s.prefs.follow_ups = crate::design::prefs::FollowUps::Queue;
    }),
    ("command-menu", ws::fixture_command_menu),
    ("computer", |s| crate::chat::computer::scene(s, false)),
    ("computer-big", |s| crate::chat::computer::scene(s, true)),
    ("context-meter", ws::fixture_context_meter),
    ("disconnected", ws::fixture_disconnected),
    ("draft", ws::fixture_draft),
    ("draft-light-theme", |s| {
        ws::fixture_draft(s);
        light_theme(s);
    }),
    ("chat-light-theme", |s| {
        crate::chat::fixtures::chat(s);
        light_theme(s);
    }),
    ("chat-lamplight", |s| {
        crate::chat::fixtures::chat(s);
        s.prefs.theme = "lamplight".into();
        s.set_palette(crate::design::resolve(&s.prefs, true));
    }),
    ("draft-files", ws::fixture_draft_files),
    ("draft-offload", |s| {
        ws::fixture_draft(s);
        crate::chat::fixtures::cloud_link(s);
    }),
    ("draft-mention", ws::fixture_draft_mention),
    ("draft-mention-profile", ws::fixture_draft_mention_profile),
    ("draft-runs-on", ws::fixture_draft_runs_on),
    ("draft-worktree-menu", ws::fixture_draft_worktree_menu),
    ("draft-runs-on-menu", ws::fixture_draft_runs_on_menu),
    ("computers-default-pref", |s| {
        page_with(s, Page::Computers, ws::fixture_computers_default_pref)
    }),
    ("extensions", crate::pages::extensions::fixtures::extensions),
    // Plugins: consent, a plugin's settings page, its side tab and badges.
    ("plugin-consent", |s| {
        crate::pages::extensions::fixtures::plugins_consent(s, false)
    }),
    ("plugin-consent-light", |s| {
        crate::pages::extensions::fixtures::plugins_consent(s, true)
    }),
    (
        "plugin-list",
        crate::pages::extensions::fixtures::plugins_list,
    ),
    ("plugin-settings", |s| {
        crate::pages::extensions::fixtures::plugin_settings(s, false)
    }),
    ("plugin-settings-light", |s| {
        crate::pages::extensions::fixtures::plugin_settings(s, true)
    }),
    ("plugin-panel", |s| {
        crate::plugins::fixtures::panel(s, false)
    }),
    ("plugin-panel-light", |s| {
        crate::plugins::fixtures::panel(s, true)
    }),
    ("plugin-panel-error", crate::plugins::fixtures::panel_error),
    ("files", |s| {
        page_with(s, Page::Files, crate::pages::files::fixture)
    }),
    ("goals", crate::chat::goals::scene),
    ("hooks", crate::pages::hooks::fixture_hooks),
    ("keys", crate::pages::keys::fixture_keys),
    ("inbox", ws::fixture_inbox),
    ("inbox-details", ws::fixture_inbox_details),
    ("inbox-imported", ws::fixture_inbox_imported),
    ("inbox-custom-snooze", |s| {
        ws::fixture_inbox_custom_snooze(s, false)
    }),
    ("inbox-custom-snooze-duration", |s| {
        ws::fixture_inbox_custom_snooze(s, true)
    }),
    ("inbox-long", ws::fixture_inbox_long),
    ("inbox-short", ws::fixture_inbox_short),
    ("inbox-short-large-type", |s| {
        ws::fixture_inbox_short(s);
        s.prefs.ui_font_size = LARGE_TYPE;
    }),
    ("inbox-statuses", ws::fixture_inbox_statuses),
    ("inbox-subagents", ws::fixture_inbox_subagents),
    ("kit-gallery", gallery::fixture_kit_gallery),
    ("kit-gallery-light", gallery::fixture_kit_gallery_light),
    ("look-wallpaper-ascii", gallery::fixture_wallpaper_ascii),
    ("look-wallpaper-dither", gallery::fixture_wallpaper_dither),
    (
        "look-wallpaper-dither-full",
        gallery::fixture_wallpaper_dither_full,
    ),
    (
        "look-wallpaper-halftone",
        gallery::fixture_wallpaper_halftone,
    ),
    (
        "look-wallpaper-scanlines",
        gallery::fixture_wallpaper_scanlines,
    ),
    ("look-wallpaper-scene", gallery::fixture_wallpaper_scene),
    ("memory", memory),
    ("memory-draft", memory_draft),
    ("memory-remove", memory_remove),
    ("memory-supermemory", memory_supermemory),
    // Mission control: the map at its distances, empty and crowded.
    ("mission-dense", crate::mission::dense::focused),
    ("mission-dense-overview", crate::mission::dense::overview),
    ("mission-empty", crate::mission::fixtures::first_run),
    ("mission-ledger", crate::mission::fixtures::ledger),
    ("mission-ledger-all", crate::mission::fixtures::ledger_all),
    ("mission-ledger-past", crate::mission::fixtures::ledger_past),
    ("mission-hover", crate::mission::demo::hover),
    ("mission-afar", crate::mission::demo::afar),
    ("mission-light", |s| {
        crate::mission::fixtures::overview(s);
        light_theme(s);
    }),
    ("mission-light-sheet", |s| {
        crate::mission::fixtures::sheet_decision(s);
        light_theme(s);
    }),
    ("mission-light-ledger", |s| {
        crate::mission::fixtures::ledger(s);
        light_theme(s);
    }),
    ("mission-keys", crate::mission::chrome_scenes::keys),
    ("mission-keys-light", |s| {
        crate::mission::chrome_scenes::keys(s);
        light_theme(s);
    }),
    ("mission-live", crate::mission::fixtures::live),
    ("mission-file", crate::mission::chrome_scenes::from_file),
    (
        "mission-live-profile",
        crate::mission::fixtures::live_profile,
    ),
    ("mission-many", crate::mission::fixtures::crowded),
    ("mission-nova", crate::mission::fixtures::nova),
    // Nova: every caption it can be saying.
    ("mission-talk", nova_fixtures::talk),
    ("mission-talk-busy", nova_fixtures::talk_busy),
    ("mission-talk-first", nova_fixtures::talk_first),
    ("mission-talk-fold", nova_fixtures::fold),
    ("mission-error", nova_fixtures::talk_failed),
    ("mission-talk-no-account", nova_fixtures::talk_no_account),
    ("mission-listen", nova_fixtures::listen),
    ("mission-listen-long", nova_fixtures::listen_long),
    ("mission-listen-who", nova_fixtures::listen_who),
    ("mission-listen-on", nova_fixtures::listen_on),
    ("mission-later", nova_fixtures::later),
    ("mission-ask-many", nova_fixtures::ask_many),
    ("mission-ask-approval", nova_fixtures::ask_approval),
    ("mission-ask-change", nova_fixtures::ask_change),
    ("mission-ask-write", nova_fixtures::ask_write),
    ("mission-ask-answered", nova_fixtures::ask_answered),
    ("mission-rest", nova_fixtures::rest),
    ("mission-rest-broken", nova_fixtures::rest_broken),
    ("mission-rest-broken-light", |s| {
        nova_fixtures::rest_broken(s);
        light_theme(s);
    }),
    ("mission-rest-point", nova_fixtures::rest_point),
    ("mission-stands", nova_fixtures::stands),
    ("mission-stands-point", nova_fixtures::stands_point),
    ("mission-could-come", nova_fixtures::could_come),
    ("mission-rest-still", nova_fixtures::rest_still),
    ("mission-rest-next", nova_fixtures::rest_next),
    ("mission-first-day", |s| {
        nova_fixtures::first_day(s, crate::onboarding::fixtures::connect);
    }),
    ("mission-first-day-light", |s| {
        nova_fixtures::first_day(s, crate::onboarding::fixtures::connect);
        light_theme(s);
    }),
    ("mission-first-day-agents", |s| {
        nova_fixtures::first_day(s, crate::onboarding::fixtures::agents);
    }),
    ("mission-first-day-providers", |s| {
        nova_fixtures::first_day(s, crate::onboarding::fixtures::providers);
    }),
    ("mission-first-day-memory", |s| {
        nova_fixtures::first_day(s, crate::onboarding::fixtures::memory);
    }),
    ("mission-first-day-projects", |s| {
        nova_fixtures::first_day(s, crate::onboarding::fixtures::projects);
    }),
    ("mission-first-day-no-projects", |s| {
        nova_fixtures::first_day(s, crate::onboarding::fixtures::projects_none);
    }),
    ("mission-mute", nova_fixtures::mute),
    ("mission-morning", crate::mission::desk::scenes::morning),
    ("mission-rest-away", nova_fixtures::rest_away),
    ("mission-rest-offline", nova_fixtures::rest_offline),
    ("mission-rest-empty", nova_fixtures::rest_empty),
    ("mission-refused", nova_fixtures::refused),
    ("mission-begun", nova_fixtures::begun),
    ("mission-talk-light", |s| {
        nova_fixtures::talk(s);
        light_theme(s);
    }),
    ("mission-ask-many-light", |s| {
        nova_fixtures::ask_many(s);
        light_theme(s);
    }),
    ("mission-listen-long-light", |s| {
        nova_fixtures::listen_long(s);
        light_theme(s);
    }),
    ("mission-rest-light", |s| {
        nova_fixtures::rest(s);
        light_theme(s);
    }),
    ("mission-error-light", |s| {
        nova_fixtures::talk_failed(s);
        light_theme(s);
    }),
    ("mission-overview", crate::mission::fixtures::overview),
    ("mission-profile", crate::mission::fixtures::focused),
    ("mission-research", crate::mission::demo::research),
    ("mission-planets", crate::mission::glaze::scene),
    (
        "mission-research-sheet",
        crate::mission::demo::research_sheet,
    ),
    // The sheet over the map; rendered at 780 pt wide it covers the map.
    (
        "mission-sheet-decision",
        crate::mission::fixtures::sheet_decision,
    ),
    (
        "mission-sheet-result",
        crate::mission::fixtures::sheet_result,
    ),
    // Its chrome: the right panel, the sidebar, the sheets of odd days.
    ("mission-dawn", crate::mission::chrome_scenes::dawn),
    (
        "mission-dawn-alone",
        crate::mission::chrome_scenes::dawn_alone,
    ),
    ("mission-now", crate::mission::chrome_scenes::now),
    (
        "mission-now-quiet",
        crate::mission::chrome_scenes::now_quiet,
    ),
    ("mission-sidebar", crate::mission::chrome_scenes::sidebar),
    (
        "mission-sidebar-many",
        crate::mission::chrome_scenes::sidebar_many,
    ),
    (
        "mission-sidebar-peek",
        crate::mission::chrome_scenes::sidebar_peek,
    ),
    // The left column: a working day in each of its places, a first day, the
    // others out of reach, and what its foot opens.
    ("mission-desk-activity", |s| desk::day(s, Place::Activity)),
    ("mission-sheet-long", crate::mission::fixtures::sheet_long),
    ("mission-ahead", |s| {
        desk::day(s, Place::Activity);
        desk::ahead(s);
    }),
    ("mission-ahead-quiet", |s| {
        desk::morning(s);
        desk::ahead(s);
    }),
    ("mission-ahead-calendar", |s| {
        desk::day(s, Place::Routines);
        desk::ahead(s);
    }),
    ("mission-ahead-planet", |s| {
        crate::mission::fixtures::focused(s);
        desk::ahead(s);
    }),
    ("mission-desk-agents", |s| desk::day(s, Place::Agents)),
    ("mission-desk-browser", |s| desk::day(s, Place::Browser)),
    ("mission-desk-browser-page", desk::page),
    ("mission-desk-routines", |s| desk::day(s, Place::Routines)),
    ("mission-desk-computers", |s| desk::day(s, Place::Computers)),
    ("mission-desk-agents-wide", |s| {
        desk::wide(s, Place::Agents, 460.)
    }),
    ("mission-desk-computers-wide", |s| {
        desk::wide(s, Place::Computers, 460.)
    }),
    ("mission-desk-computers-slim", |s| {
        desk::wide(s, Place::Computers, 220.)
    }),
    ("mission-desk-routines-slim", |s| {
        desk::wide(s, Place::Routines, 220.)
    }),
    ("mission-desk-bell", desk::bell),
    ("mission-desk-usage", desk::limits),
    ("mission-desk-activity-bare", |s| {
        desk::bare(s, Place::Activity)
    }),
    ("mission-desk-agents-bare", |s| desk::bare(s, Place::Agents)),
    ("mission-desk-browser-bare", |s| {
        desk::bare(s, Place::Browser)
    }),
    ("mission-desk-routines-bare", |s| {
        desk::bare(s, Place::Routines)
    }),
    ("mission-desk-computers-bare", |s| {
        desk::bare(s, Place::Computers)
    }),
    ("mission-desk-agents-alone", |s| {
        desk::alone(s, Place::Agents)
    }),
    ("mission-desk-routines-alone", |s| {
        desk::alone(s, Place::Routines)
    }),
    ("mission-desk-computers-alone", |s| {
        desk::alone(s, Place::Computers)
    }),
    ("mission-desk-activity-light", |s| {
        desk::day(s, Place::Activity);
        light_theme(s);
        desk::logos(s);
    }),
    ("mission-desk-agents-light", |s| {
        desk::day(s, Place::Agents);
        light_theme(s);
        desk::logos(s);
    }),
    ("mission-desk-browser-light", |s| {
        desk::day(s, Place::Browser);
        light_theme(s);
        desk::logos(s);
    }),
    ("mission-desk-routines-light", |s| {
        desk::day(s, Place::Routines);
        light_theme(s);
        desk::logos(s);
    }),
    ("mission-desk-computers-light", |s| {
        desk::day(s, Place::Computers);
        light_theme(s);
        desk::logos(s);
    }),
    ("mission-desk-usage-light", |s| {
        desk::limits(s);
        light_theme(s);
        desk::logos(s);
    }),
    ("mission-broken", crate::mission::chrome_scenes::broken),
    ("mission-drawer", crate::mission::chrome_scenes::drawer),
    ("mission-work", crate::mission::chrome_scenes::work),
    ("mission-plain", crate::mission::chrome_scenes::plain),
    ("mission-round", crate::mission::chrome_scenes::round),
    ("mission-look", crate::mission::chrome_scenes::look),
    ("mission-table", crate::mission::chrome_scenes::table),
    ("mission-change", crate::mission::chrome_scenes::change),
    ("mission-change-undone", |s| {
        crate::mission::chrome_scenes::change(s);
        crate::mission::chrome_scenes::undone(s);
    }),
    ("mission-change-light", |s| {
        crate::mission::chrome_scenes::change(s);
        light_theme(s);
    }),
    (
        "mission-changed",
        crate::mission::chrome_scenes::with_change,
    ),
    ("mission-read", crate::mission::chrome_scenes::read),
    ("mission-read-light", |s| {
        crate::mission::chrome_scenes::read(s);
        light_theme(s);
    }),
    (
        "mission-round-picture",
        crate::mission::chrome_scenes::round_picture,
    ),
    (
        "mission-sheet-picture",
        crate::mission::chrome_scenes::sheet_picture,
    ),
    (
        "mission-round-ask",
        crate::mission::chrome_scenes::round_ask,
    ),
    (
        "mission-round-end",
        crate::mission::chrome_scenes::round_end,
    ),
    (
        "mission-round-many",
        crate::mission::chrome_scenes::round_many,
    ),
    ("mission-round-many-light", |s| {
        crate::mission::chrome_scenes::round_many(s);
        light_theme(s);
    }),
    ("mission-one", crate::mission::chrome_scenes::one),
    ("mission-none", crate::mission::chrome_scenes::none),
    ("mission-light-now", |s| {
        crate::mission::chrome_scenes::now(s);
        light_theme(s);
    }),
    ("mission-light-sidebar", |s| {
        crate::mission::chrome_scenes::sidebar(s);
        light_theme(s);
    }),
    ("mission-light-sidebar-peek", |s| {
        crate::mission::chrome_scenes::sidebar_peek(s);
        light_theme(s);
    }),
    ("mission-light-result", |s| {
        crate::mission::fixtures::sheet_result(s);
        light_theme(s);
    }),
    ("model-picker", |s| {
        crate::chat::model_picker::scene(s, false)
    }),
    ("model-picker-large-type", |s| {
        crate::chat::model_picker::scene(s, false);
        s.prefs.ui_font_size = LARGE_TYPE;
    }),
    ("model-picker-effort", |s| {
        crate::chat::model_picker::scene(s, true)
    }),
    (
        "model-picker-matrix",
        crate::chat::model_picker::scene_matrix,
    ),
    ("model-picker-matrix-light", |s| {
        crate::chat::model_picker::scene_matrix(s);
        light_theme(s);
    }),
    ("notifications", |s| {
        page_with(s, Page::Notifications, crate::pages::notifications::fixture)
    }),
    ("operator", crate::pages::operator::fixtures::status),
    ("operator-config", crate::pages::operator::fixtures::config),
    (
        "operator-extensions",
        crate::pages::operator::fixtures::extension_config,
    ),
    (
        "operator-inspector",
        crate::pages::operator::fixtures::inspector,
    ),
    ("operator-logs", crate::pages::operator::fixtures::logs),
    ("operator-setup", crate::pages::operator::fixtures::setup),
    ("orchestration", crate::chat::orchestration::scene),
    ("permissions", |s| {
        page_with(s, Page::Permissions, crate::pages::settings::fixture)
    }),
    ("profile-editor", profile_editor),
    ("profile-soul-copy", profile_soul_copy),
    ("profile-unsaved", |s| {
        page(s, Page::Profiles);
        crate::pages::profiles::fixture_unsaved(s);
    }),
    ("profile-menu", ws::fixture_profile_menu),
    ("profile-menu-search", ws::fixture_profile_menu_search),
    ("profile-menu-sections", ws::fixture_profile_menu_sections),
    ("profile-combobox", ws::fixture_profile_combobox),
    ("profile-pickers", profile_pickers),
    ("profiles", profiles),
    ("profiles-holds", |s| {
        profile_editor(s);
        crate::pages::profiles::fixture_holds(s);
    }),
    ("projects", |s| {
        page_with(s, Page::Projects, crate::pages::projects::fixture)
    }),
    ("onboarding-agents", crate::onboarding::fixtures::agents),
    ("onboarding-memory", crate::onboarding::fixtures::memory),
    (
        "onboarding-agents-long",
        crate::onboarding::fixtures::agents_long,
    ),
    ("onboarding-connect", crate::onboarding::fixtures::connect),
    (
        "onboarding-connect-access",
        crate::onboarding::fixtures::connect_access,
    ),
    ("onboarding-pairing", crate::onboarding::fixtures::pairing),
    ("onboarding-projects", crate::onboarding::fixtures::projects),
    (
        "onboarding-projects-long",
        crate::onboarding::fixtures::projects_long,
    ),
    (
        "onboarding-projects-loading",
        crate::onboarding::fixtures::projects_loading,
    ),
    (
        "onboarding-providers",
        crate::onboarding::fixtures::providers,
    ),
    ("onboarding-toast", crate::onboarding::fixtures::toast),
    ("providers", crate::pages::providers::fixtures::providers),
    ("providers-large-type", |s| {
        crate::pages::providers::fixtures::providers(s);
        s.prefs.ui_font_size = LARGE_TYPE;
    }),
    (
        "providers-catalog",
        crate::pages::providers::fixtures::catalog,
    ),
    ("providers-cli", crate::pages::providers::fixtures::cli),
    (
        "providers-cli-install",
        crate::pages::providers::fixtures::cli_install,
    ),
    ("quick-composer", ws::fixture_quick),
    ("settings", |s| {
        page_with(s, Page::Settings, crate::pages::settings::fixture)
    }),
    ("settings-nav", ws::fixture_settings_nav),
    ("settings-search", ws::fixture_settings_search),
    // General's Updates card with two computers' states.
    ("settings-updates", |s| {
        crate::workspace::fixtures::fixture_update(s, "confirm-many");
        s.workspace.confirm_update = None;
        s.page = Page::Settings;
        crate::pages::settings::fixture(s);
    }),
    ("settings-threads", |s| {
        page_with(s, Page::Threads, crate::pages::settings::fixture)
    }),
    ("shell", ws::fixture_shell),
    ("side-activity", crate::chat::side::fixtures::activity),
    ("chat-place-local", crate::chat::side::fixtures::local_place),
    (
        "chat-place-worktree",
        crate::chat::side::fixtures::worktree_place,
    ),
    ("side-agents", crate::chat::side::fixtures::agents),
    ("side-agents-light", |s| {
        crate::chat::side::fixtures::agents(s);
        light_theme(s);
    }),
    (
        "side-agents-drawer",
        crate::chat::side::fixtures::agents_drawer,
    ),
    (
        "side-agents-results",
        crate::chat::side::fixtures::agents_results,
    ),
    ("side-agents-wide", crate::chat::side::fixtures::agents_wide),
    (
        "side-agents-empty",
        crate::chat::side::fixtures::agents_empty,
    ),
    ("side-browser", crate::chat::side::fixtures::browser),
    ("side-changes", crate::chat::side::fixtures::changes),
    (
        "side-changes-clean",
        crate::chat::side::fixtures::changes_clean,
    ),
    ("side-console", crate::chat::side::fixtures::console),
    (
        "side-console-empty",
        crate::chat::side::fixtures::console_empty,
    ),
    ("side-details", crate::chat::side::fixtures::details),
    ("side-details-light", |s| {
        crate::chat::side::fixtures::details(s);
        light_theme(s);
    }),
    // The wallpaper lies over the whole window: the card must stay opaque.
    ("side-details-wallpaper", |s| {
        crate::chat::side::fixtures::details(s);
        s.prefs.wallpaper = crate::design::prefs::Wallpaper::Scene {
            name: "dusk".into(),
        };
        s.prefs.wallpaper_effect = "none".into();
        s.prefs.wallpaper_area = "window".into();
        s.prefs.wallpaper_opacity = 0.35;
        crate::design::look::fixture_wallpaper(s, (1280, 820));
    }),
    ("side-expanded", crate::chat::side::fixtures::side_expanded),
    ("side-files", crate::chat::side::fixtures::files),
    ("side-computer", crate::chat::side::fixtures::computer),
    (
        "side-computer-solo",
        crate::chat::side::fixtures::computer_solo,
    ),
    (
        "side-computer-pressed",
        crate::chat::side::fixtures::computer_pressed,
    ),
    (
        "side-computer-wide",
        crate::chat::side::fixtures::computer_wide,
    ),
    ("side-computer-light", |s| {
        crate::chat::side::fixtures::computer(s);
        light_theme(s);
    }),
    ("side-machines", crate::chat::side::fixtures::machines),
    (
        "side-machines-solo",
        crate::chat::side::fixtures::machines_solo,
    ),
    (
        "side-machines-wide",
        crate::chat::side::fixtures::machines_wide,
    ),
    (
        "side-machines-blocked",
        crate::chat::side::fixtures::machines_blocked,
    ),
    ("side-machines-light", |s| {
        crate::chat::side::fixtures::machines(s);
        light_theme(s);
    }),
    ("side-history", crate::chat::side::fixtures::history),
    ("side-no-folder", crate::chat::side::fixtures::no_folder),
    ("side-outputs", crate::chat::side::fixtures::outputs),
    (
        "side-outputs-empty",
        crate::chat::side::fixtures::outputs_empty,
    ),
    (
        "side-outputs-diff",
        crate::chat::side::fixtures::outputs_diff,
    ),
    (
        "side-outputs-picture",
        crate::chat::side::fixtures::outputs_picture,
    ),
    (
        "side-outputs-table",
        crate::chat::side::fixtures::outputs_table,
    ),
    (
        "side-outputs-files",
        crate::chat::side::fixtures::outputs_files,
    ),
    (
        "side-outputs-filter",
        crate::chat::side::fixtures::outputs_filter,
    ),
    (
        "side-outputs-narrow",
        crate::chat::side::fixtures::outputs_narrow,
    ),
    ("side-outputs-light", |s| {
        crate::chat::side::fixtures::outputs_wide(s);
        light_theme(s);
    }),
    (
        "side-outputs-open",
        crate::chat::side::fixtures::outputs_open,
    ),
    (
        "side-outputs-wide",
        crate::chat::side::fixtures::outputs_wide,
    ),
    ("side-remote", crate::chat::side::fixtures::remote),
    ("side-routines", crate::chat::side::fixtures::routines),
    ("side-session", crate::chat::side::fixtures::session),
    (
        "side-work-expanded",
        crate::chat::side::fixtures::work_expanded,
    ),
    (
        "side-session-picker",
        crate::chat::side::fixtures::session_picker,
    ),
    ("skills", crate::pages::skills::fixtures::skills),
    (
        "skills-editor",
        crate::pages::skills::fixtures::skills_editor,
    ),
    ("snapshot-chip", snapshot_chip),
    ("status-bar", ws::fixture_status_bar),
    ("thread-drag", ws::fixture_thread_drag),
    ("thread-drag-draft", ws::fixture_thread_drag_draft),
    ("traces", |s| {
        page_with(s, Page::Traces, crate::pages::settings::fixture)
    }),
    ("continue-on-menu", |s| {
        crate::chat::side::fixtures::continue_on(s, false, false)
    }),
    ("continue-on-menu-blocked", |s| {
        crate::chat::side::fixtures::continue_on(s, true, false)
    }),
    ("continue-on-menu-failed", |s| {
        crate::chat::side::fixtures::continue_on(s, false, true)
    }),
    ("continue-on-moved", |s| {
        crate::chat::side::fixtures::moved(s, true)
    }),
    ("chat-moved", |s| {
        crate::chat::side::fixtures::moved(s, false)
    }),
    (
        "continue-on-failed-toast",
        crate::workspace::shell::thread_move::fixture,
    ),
    ("tailnet-offer", |s| {
        crate::workspace::shell::tailnet_offer::fixture(s, false)
    }),
    ("tailnet-offer-connecting", |s| {
        crate::workspace::shell::tailnet_offer::fixture(s, true)
    }),
    ("update-available", |s| {
        crate::workspace::fixtures::fixture_update(s, "available")
    }),
    ("update-preview", |s| {
        crate::workspace::fixtures::fixture_update(s, "preview")
    }),
    ("update-downloading", |s| {
        crate::workspace::fixtures::fixture_update(s, "downloading")
    }),
    ("update-downloaded", |s| {
        crate::workspace::fixtures::fixture_update(s, "downloaded")
    }),
    ("update-downloaded-preview", |s| {
        crate::workspace::fixtures::fixture_update(s, "downloaded-preview")
    }),
    ("update-toast", |s| {
        crate::workspace::fixtures::fixture_update(s, "toast")
    }),
    ("update-confirm", |s| {
        crate::workspace::fixtures::fixture_update(s, "confirm")
    }),
    ("update-confirm-many", |s| {
        crate::workspace::fixtures::fixture_update(s, "confirm-many")
    }),
    ("update-failed", |s| {
        crate::workspace::fixtures::fixture_update(s, "failed")
    }),
    ("update-running", |s| {
        crate::workspace::fixtures::fixture_update(s, "running")
    }),
    ("update-all-offer", |s| {
        crate::workspace::fixtures::fixture_update_all(s, "offer")
    }),
    ("update-all-dialog", |s| {
        crate::workspace::fixtures::fixture_update_all(s, "dialog")
    }),
    ("update-all-dialog-skipped", |s| {
        crate::workspace::fixtures::fixture_update_all(s, "dialog-skipped")
    }),
    ("update-all-capsule", |s| {
        crate::workspace::fixtures::fixture_update_all(s, "capsule")
    }),
    ("update-all-card", |s| {
        crate::workspace::fixtures::fixture_update_all(s, "card")
    }),
    ("update-all-slow", |s| {
        crate::workspace::fixtures::fixture_update_all(s, "slow")
    }),
    ("update-all-countdown", |s| {
        crate::workspace::fixtures::fixture_update_all(s, "countdown")
    }),
    ("update-all-failed", |s| {
        crate::workspace::fixtures::fixture_update_all(s, "failed")
    }),
    ("update-all-outcome", |s| {
        crate::workspace::fixtures::fixture_update_all(s, "outcome")
    }),
    ("update-all-settings", |s| {
        crate::workspace::fixtures::fixture_update_all(s, "settings")
    }),
    ("usage", usage),
    ("usage-compactions", usage_compactions),
    ("usage-history", usage_history),
    ("voice-dictating", voice_dictating),
    ("voice-hud", voice_hud),
    ("voice-settings", voice_settings),
    ("voice-talk", voice_talk),
    // Stage 2a: one sidebar across computers.
    ("computers-both-connected", |s| {
        page_with(
            s,
            Page::Computers,
            crate::pages::computers::fixtures::both_connected,
        )
    }),
    ("computers-sync", |s| {
        page_with(s, Page::Computers, |s| {
            crate::pages::computers::fixtures::synced(s, false)
        })
    }),
    ("computers-sync-restart", |s| {
        page_with(s, Page::Computers, |s| {
            crate::pages::computers::fixtures::synced(s, true)
        })
    }),
    ("inbox-peer-asleep", ws::fixture_inbox_peer_asleep),
    ("inbox-two-computers", ws::fixture_inbox_two_computers),
    ("inbox-two-computers-light", |s| {
        ws::fixture_inbox_two_computers(s);
        light_theme(s);
    }),
];

/// The launch intro at `t` seconds, still connecting.
fn launch(s: &mut State, t: f64) {
    s.fixture = true;
    s.prefs = Default::default();
    s.set_palette(crate::design::resolve(&s.prefs, true));
    s.conn = Conn::Connecting;
    s.intro = crate::workspace::intro::Intro::frozen(t, None, false);
}

/// The launch intro at `t` seconds, irising open onto the shell (the
/// connection landed before the assembly ended).
fn launch_reveal(s: &mut State, t: f64) {
    ws::fixture_shell(s);
    s.prefs = Default::default();
    s.set_palette(crate::design::resolve(&s.prefs, true));
    s.intro =
        crate::workspace::intro::Intro::frozen(t, Some(crate::workspace::intro::ASSEMBLE), false);
}

/// A page scene: the shell, then `fill` puts the page's fixture data in.
fn page_with(s: &mut State, page: Page, fill: fn(&mut State)) {
    shell(s);
    // Default preferences, not the user's file: scenes look the same anywhere.
    s.prefs = Default::default();
    s.set_palette(crate::design::resolve(&s.prefs, true));
    s.page = page;
    fill(s);
}

/// The window with a few threads and nothing open.
fn shell(s: &mut State) {
    s.fixture = true;
    s.conn = Conn::Ready;
    s.page = Page::Chat;
    s.workspace
        .titles
        .remember("t1", "Port the frontend to Rune");
    s.workspace
        .titles
        .remember("t2", "Fix the flaky integration test");
}

fn page(s: &mut State, page: Page) {
    s.fixture = true;
    s.conn = Conn::Ready;
    s.page = page;
}

/// Usage, Limits: live providers with pace ticks, idle ones collapsed.
fn usage(s: &mut State) {
    page(s, Page::Usage);
    crate::pages::usage::fixture_limits(s);
}

/// Usage, Cost over 30 days: overview, chart, totals, breakdown.
fn usage_history(s: &mut State) {
    page(s, Page::Usage);
    crate::pages::usage::fixture_history(s, crate::pages::usage::Metric::Cost);
}

/// Usage, Tokens, scrolled to the idle compactions.
fn usage_compactions(s: &mut State) {
    page(s, Page::Usage);
    crate::pages::usage::fixture_history(s, crate::pages::usage::Metric::Tokens);
}

/// Memory, Local: documents, a search with a hit, MEMORY.md open.
fn memory(s: &mut State) {
    page(s, Page::Memory);
    crate::pages::memory::fixture_local(s);
}

/// Memory, Local: MEMORY.md in the editor after a conflicting save.
fn memory_draft(s: &mut State) {
    page(s, Page::Memory);
    crate::pages::memory::fixture_draft(s);
}

/// Memory, Local: asked whether to remove the document, with Studio linked.
fn memory_remove(s: &mut State) {
    crate::pages::computers::fixtures::synced(s, false);
    memory(s);
    s.pages.memory.confirm_archive = true;
}

/// Memory, Supermemory: a profile's container, hits and documents.
fn memory_supermemory(s: &mut State) {
    page(s, Page::Memory);
    crate::pages::memory::fixture_supermemory(s);
}

/// Profiles: the list, recently used first, with an import notice.
fn profiles(s: &mut State) {
    page(s, Page::Profiles);
    crate::pages::profiles::fixture_list(s);
}

/// Profiles: the editor on one profile.
fn profile_editor(s: &mut State) {
    page(s, Page::Profiles);
    crate::pages::profiles::fixture_editor(s);
}

/// Profiles: the editor with "Copy from…" open beside SOUL.md.
fn profile_soul_copy(s: &mut State) {
    profile_editor(s);
    crate::pages::profiles::fixture_soul_copy(s);
}

/// Profiles: the editor with the tools checklist open.
fn profile_pickers(s: &mut State) {
    page(s, Page::Profiles);
    crate::pages::profiles::fixture_pickers(s);
}

/// Settings → Voice with the saved defaults.
fn voice_settings(s: &mut State) {
    shell(s);
    s.page = Page::Voice;
}

/// A reply read aloud: the Speaking pill, and a notice with its Settings link.
fn voice_hud(s: &mut State) {
    voice_settings(s);
    crate::voice::fixtures::with_status(s, &["read"], None);
    let (text, pane) = crate::voice::fixtures::dictation_off();
    crate::voice::fixtures::notice(s, text, pane);
    crate::voice::fixtures::preview(s, crate::voice::Composer::Chat("t1".into()), Vec::new());
}

/// Dictating into the open chat's composer: the Listening pill, mic on.
fn voice_dictating(s: &mut State) {
    voice_settings(s);
    let composer = crate::voice::Composer::Chat("t1".into());
    crate::voice::fixtures::with_status(s, &["click", "words"], Some(composer.clone()));
    crate::voice::fixtures::preview(s, composer, Vec::new());
}

/// Talk mode waiting for the reply: the Thinking pill, talk button on.
fn voice_talk(s: &mut State) {
    voice_settings(s);
    let composer = crate::voice::Composer::Chat("t1".into());
    crate::voice::fixtures::with_status(s, &["talk", "words", "tick"], Some(composer.clone()));
    crate::voice::fixtures::preview(s, composer, Vec::new());
}

/// A staged SnapShot: one chip for the picture and its text part.
fn snapshot_chip(s: &mut State) {
    voice_settings(s);
    let staged = crate::snapshot::fixtures::staged_pair(s);
    crate::voice::fixtures::preview(s, crate::voice::Composer::Draft, staged);
}

/// The shell with thread `t1` open as an empty chat: the base of the chat
/// extras' scenes (area H).
pub fn chat(s: &mut State) {
    shell(s);
    s.chat = Some(crate::chat::ChatState::new("t1".into()));
}

/// The light scheme on IronClaw's light theme, for the light renders.
fn light_theme(s: &mut State) {
    s.prefs.scheme = "light".into();
    s.set_palette(crate::design::resolve(&s.prefs, false));
}
