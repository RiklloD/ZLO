//! Headless fixture states for the workspace's scenes (`scenes.rs`): an
//! inbox with every shelf, subagents, a context-heavy thread, the ⌘K menu,
//! the new-thread screen and the settings nav. No gateway is involved.

use chrono::Utc;
use zlo_client::history::{
    HistoryHighlight, HistoryHit, HistorySearchRole, HistoryThreadOrigin, HistoryThreadResult,
};
use zlo_client::inbox::{
    InboxEngine, InboxListResponse, InboxProfile, InboxRow, InboxState, InboxStatus,
};
use zlo_client::usage::{ThreadContextReport, ThreadTelemetry};

use crate::state::{Conn, Page, State};

pub(crate) fn row(
    id: &str,
    title: &str,
    profile: &str,
    state: InboxState,
    minutes_ago: i64,
) -> InboxRow {
    InboxRow {
        thread_id: id.into(),
        title: Some(title.into()),
        profile_id: profile.into(),
        state,
        status: None,
        engines: vec![InboxEngine {
            runtime_id: "ironclaw".into(),
            provider: Some("anthropic".into()),
            model: Some("claude-opus-5-5".into()),
        }],
        last_activity_at: Utc::now().timestamp_millis() - minutes_ago * 60_000,
        snooze_until: None,
        settled_at: None,
        limit_reset_at: None,
        working_since: None,
        parent_thread_id: None,
        automation: false,
        worktree_branch: None,
        title_pending: false,
        imported: None,
        imported_app: None,
        side_chat_of: None,
        moved_to: None,
    }
}

fn base(s: &mut State) {
    s.fixture = true;
    s.conn = Conn::Ready;
    s.page = Page::Chat;
    s.workspace.timers = Default::default();
    // Scenes start from the person's prefs file; show the shell's parts.
    s.prefs.status_bar_hidden = false;
    super::set_sidebar_open(s, true);
}

fn inbox() -> InboxListResponse {
    let now = Utc::now().timestamp_millis();
    let mut working = row(
        "t-work",
        "Run the integration suite",
        "work",
        InboxState::Working,
        2,
    );
    working.status = Some(InboxStatus::Working);
    working.working_since = Some(now - 153_000);
    let mut needs = row(
        "t-needs",
        "Approve the deploy plan",
        "default",
        InboxState::Inbox,
        4,
    );
    needs.status = Some(InboxStatus::NeedsInput);
    let mut done = row(
        "t-done",
        "Summarise yesterday's PRs",
        "default",
        InboxState::Inbox,
        35,
    );
    done.status = Some(InboxStatus::Done);
    let mut pinned = row(
        "t-pin",
        "Port the frontend to Rune",
        "work",
        InboxState::Pinned,
        90,
    );
    pinned.worktree_branch = Some("feature/rune/workspace-port".into());
    let mut snoozed = row(
        "t-snooze",
        "Reply to the design review",
        "default",
        InboxState::Snoozed,
        300,
    );
    snoozed.snooze_until = Some(now + 3 * 3_600_000);
    let mut settled = row(
        "t-settled",
        "Fix the flaky integration test",
        "work",
        InboxState::Settled,
        2000,
    );
    settled.settled_at = Some(now - 86_400_000);
    InboxListResponse {
        rows: vec![
            pinned,
            needs,
            done,
            row(
                "t-plain",
                "Draft the release notes",
                "default",
                InboxState::Inbox,
                180,
            ),
            working,
            snoozed,
            settled,
        ],
        profiles: vec![
            InboxProfile {
                profile_id: "default".into(),
                display_name: "Default".into(),
                git_branch: None,
                last_used_at: None,
                folder: None,
                icon_revision: None,
                section: None,
            },
            InboxProfile {
                profile_id: "work".into(),
                display_name: "IronClaw".into(),
                git_branch: Some("main".into()),
                last_used_at: None,
                folder: None,
                icon_revision: None,
                section: None,
            },
        ],
        last_used_profile_id: Some("work".into()),
    }
}

fn open(s: &mut State, id: &str) {
    s.chat = Some(crate::chat::ChatState::new(id.into()));
}

/// The bench scenes' window (`crate::bench`): the shell with the bench's
/// inbox rows, nothing open yet.
pub(crate) fn bench_shell(s: &mut State) {
    base(s);
    s.workspace.inbox.list = InboxListResponse {
        rows: crate::bench::inbox_rows(),
        profiles: inbox().profiles,
        last_used_profile_id: Some("default".into()),
    };
}

/// A bench run starts or ends in `id`, as a send and the next inbox read
/// would show it: Working claims the card for the shelf at once, and the
/// new list lands through the same path a gateway read takes.
pub(crate) fn bench_set_status(s: &mut State, id: &str, status: Option<InboxStatus>) {
    if status == Some(InboxStatus::Working) {
        super::inbox::note_sent(s, id);
    }
    let mut list = s.workspace.inbox.list.clone();
    if let Some(row) = list.rows.iter_mut().find(|r| r.thread_id == id) {
        row.status = status;
        row.last_activity_at = Utc::now().timestamp_millis();
        // The gateway lists a running thread on the Working shelf.
        if status == Some(InboxStatus::Working) {
            row.state = InboxState::Working;
            row.working_since = Some(row.last_activity_at);
        } else {
            row.state = InboxState::Inbox;
            row.working_since = None;
        }
    }
    if status != Some(InboxStatus::Working) {
        super::run_ended(s, id.to_string(), false);
    }
    super::inbox::apply(s, list);
}

/// A first run: no threads, the new-thread screen (setup's backdrop).
pub fn fixture_empty(s: &mut State) {
    base(s);
    s.chat = None;
    s.page = Page::Draft;
    super::draft::open(s);
}

/// The window with the inbox and a thread open.
pub fn fixture_shell(s: &mut State) {
    base(s);
    s.workspace.inbox.list = inbox();
    s.workspace.inbox.show_snoozed = true;
    s.workspace.inbox.show_settled = true;
    open(s, "t-pin");
    s.workspace.telemetry = Some(ThreadTelemetry {
        context_used: Some(51_200),
        context_max: Some(200_000),
        tps: Some(84.),
        cache_hit_rate: Some(0.91),
        ..ThreadTelemetry::default()
    });
}

/// "New thread in…" (⌘K, as the new-thread button opens it) on a long
/// profile list: the current profile first, two pinned, then by last use,
/// each with the folder it works in.
pub fn fixture_profile_menu(s: &mut State) {
    fixture_shell(s);
    let now = Utc::now().timestamp_millis();
    let home = dirs::home_dir().unwrap_or_default();
    let profile = |id: &str, name: &str, folder: Option<&str>, mins: Option<i64>| InboxProfile {
        profile_id: id.into(),
        display_name: name.into(),
        git_branch: None,
        last_used_at: mins.map(|m| now - m * 60_000),
        folder: folder.map(|f| home.join(f).to_string_lossy().into_owned()),
        icon_revision: None,
        section: None,
    };
    s.workspace.inbox.list.profiles = vec![
        profile("default", "Default", Some(".zlo/default"), Some(0)),
        profile("avallon", "Avallon Case", Some("Documents/avallon"), None),
        profile(
            "flat",
            "Flat Finder",
            Some("Dev/flat-finder"),
            Some(60 * 30),
        ),
        profile("futur", "Futurchoices", Some("Dev/futurchoices"), None),
        profile("work", "IronClaw Builder", Some("ironclaw"), Some(3)),
        profile("verpin", "Verpin", Some("Dev/verpin"), Some(190)),
        profile("thesis", "Thesis", Some("Documents/thesis"), None),
        profile("notion", "Notion Manager", None, None),
        profile("finance", "Financial Advisor", None, Some(60 * 24 * 3)),
        profile("cyber", "Cyberzen", Some("Dev/CyberZen"), None),
        profile("network", "Network Manager", None, None),
        profile("club", "Techclub", Some("Dev/techclub"), None),
    ];
    s.workspace.inbox.list.last_used_profile_id = Some("work".into());
    s.prefs.pinned_profiles = vec!["this-mac/verpin".into(), "this-mac/thesis".into()];
    // Verpin's folder has its own logo (t3code's favicon in place of the
    // letters); the rest draw their monograms.
    super::profile_icons::fixture_logo(
        s,
        "verpin",
        "image/svg+xml",
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect width="32" height="32" rx="7" fill="#0f172a"/><path d="M8 9l8 15 8-15" fill="none" stroke="#38bdf8" stroke-width="4" stroke-linecap="round" stroke-linejoin="round"/></svg>"##,
    );
    super::inbox::picker::new_thread(s, false);
}

/// "New thread in…" once profiles name sections: the tab strip, on Work.
pub fn fixture_profile_menu_sections(s: &mut State) {
    fixture_profile_menu(s);
    for p in &mut s.workspace.inbox.list.profiles {
        p.section = match p.profile_id.as_str() {
            "work" | "verpin" | "flat" | "cyber" => Some("Work".into()),
            "thesis" | "avallon" => Some("School".into()),
            "finance" | "notion" => Some("Life".into()),
            _ => None,
        };
    }
    if let Some(menu) = s.workspace.command.as_mut() {
        menu.fixture_section("Work");
    }
}

/// The new-thread screen's heading and its profile combobox, filtered by
/// typing, the second match highlighted.
pub fn fixture_profile_menu_search(s: &mut State) {
    fixture_profile_menu(s);
    s.workspace.command = None;
    s.chat = None;
    super::draft::start_in_profile(s, "work".into());
    super::inbox::picker::toggle_draft_menu(s);
    s.workspace.inbox.picker.search.replace_text("man");
    s.workspace.inbox.picker.fixture_select(1);
}

/// The new-thread screen's combobox, open on the whole list.
pub fn fixture_profile_combobox(s: &mut State) {
    fixture_profile_menu_search(s);
    s.workspace.inbox.picker.search.replace_text("");
    s.workspace.inbox.picker.fixture_select(2);
}

/// The shell with one card hovered and its details card open (t3code's
/// sidebar hover card).
pub fn fixture_inbox_details(s: &mut State) {
    fixture_shell(s);
    let id = s
        .workspace
        .inbox
        .list
        .rows
        .iter()
        .find(|r| r.parent_thread_id.is_none())
        .map(|r| super::inbox::RowId::focused(s, &r.thread_id));
    s.workspace.inbox.hover.row = id.clone();
    s.workspace.inbox.hover.open = id;
}

/// Threads imported from other apps beside the app's own: T3 Code's icon,
/// Claude's and OpenAI's logos in place of the profile letters, and one
/// card's details naming where it came from.
pub fn fixture_inbox_imported(s: &mut State) {
    use zlo_client::session_import::ImportedApp;
    fixture_shell(s);
    let apps = [
        ("claude_code", Some(ImportedApp::T3Code)),
        ("codex", Some(ImportedApp::T3Code)),
        ("claude_code", Some(ImportedApp::Terminal)),
        ("codex", Some(ImportedApp::Desktop)),
    ];
    let mut first = None;
    let mut apps = apps.into_iter();
    for row in s.workspace.inbox.list.rows.iter_mut() {
        if row.parent_thread_id.is_some() {
            continue;
        }
        let Some((source, app)) = apps.next() else {
            break;
        };
        row.imported = Some(source.into());
        row.imported_app = app;
        first.get_or_insert_with(|| row.thread_id.clone());
    }
    if let Some(id) = first {
        let id = super::inbox::RowId::focused(s, &id);
        s.workspace.inbox.hover.row = Some(id.clone());
        s.workspace.inbox.hover.open = Some(id);
    }
}

/// Every inbox shelf unfolded, ⌘ held (jump badges), one snooze menu open
/// and the filters panel.
pub fn fixture_inbox(s: &mut State) {
    fixture_shell(s);
    s.workspace.inbox.cmd_held = true;
    s.workspace.inbox.filters_open = true;
    s.workspace.inbox.snooze_menu = Some(super::inbox::RowId::focused(s, "t-plain"));
    s.workspace
        .inbox
        .unread
        .insert(super::inbox::RowId::focused(s, "t-plain"));
    s.workspace
        .drafts_fixture("Sketch the onboarding flow", Some("work"));
}

/// The inbox with T3's "Custom snooze" dialog open on the first card:
/// date mode with its calendar out, or duration mode with an error.
pub fn fixture_inbox_custom_snooze(s: &mut State, duration: bool) {
    fixture_shell(s);
    let id = super::inbox::RowId::focused(s, "t-plain");
    super::inbox::custom_snooze::open(s, id);
    let cs = &mut s.workspace.inbox.custom_snooze;
    if duration {
        cs.mode = super::inbox::custom_snooze::Mode::Duration;
        cs.error = Some("Enter a positive duration.");
    } else {
        cs.calendar_open = true;
    }
}

/// A long history: 20 inbox cards, 30 snoozed and 950 settled threads,
/// every settled one shown (Show more pressed until the end).
pub fn fixture_inbox_long(s: &mut State) {
    fixture_shell(s);
    let now = Utc::now().timestamp_millis();
    let profiles = ["default", "work"];
    let mut rows = Vec::new();
    for i in 0..1000usize {
        let (state, ago) = match i {
            0..20 => (InboxState::Inbox, 5 + i as i64 * 7),
            20..50 => (InboxState::Snoozed, 300 + i as i64),
            _ => (InboxState::Settled, 2000 + i as i64 * 30),
        };
        let mut r = row(
            &format!("t-long-{i}"),
            &format!(
                "Thread {i}: tidy the {} module",
                ["chat", "inbox", "shell", "picker"][i % 4]
            ),
            profiles[i % 2],
            state,
            ago,
        );
        match state {
            InboxState::Snoozed => r.snooze_until = Some(now + 3_600_000),
            InboxState::Settled => r.settled_at = Some(r.last_activity_at),
            _ => {}
        }
        rows.push(r);
    }
    s.workspace.inbox.list.rows = rows;
    s.workspace.inbox.settled_limit = 1000;
}

/// One card per status, each with t3code's status icon: working, needs
/// you, done, failed, interrupted, usage limit, woke, paused, subagents.
pub fn fixture_inbox_statuses(s: &mut State) {
    fixture_shell(s);
    let now = Utc::now().timestamp_millis();
    let cases = [
        ("Run the integration suite", InboxStatus::Working),
        ("Approve the deploy plan", InboxStatus::NeedsInput),
        ("Summarise yesterday's PRs", InboxStatus::Done),
        ("Migrate the settings store", InboxStatus::Failed),
        ("Rebuild the search index", InboxStatus::Interrupted),
        ("Refactor the composer", InboxStatus::Limited),
        ("Reply to the design review", InboxStatus::Woke),
        ("Tidy the shell module", InboxStatus::Stopped),
        ("Audit the proposal sources", InboxStatus::Background),
    ];
    let rows = cases
        .into_iter()
        .enumerate()
        .map(|(i, (title, status))| {
            let mut r = row(
                &format!("t-status-{i}"),
                title,
                ["default", "work"][i % 2],
                InboxState::Inbox,
                3 + i as i64 * 20,
            );
            r.status = Some(status);
            if status == InboxStatus::Working {
                r.working_since = Some(now - 153_000);
            }
            if status == InboxStatus::Limited {
                r.limit_reset_at = Some(now + 2 * 3_600_000);
            }
            r
        })
        .collect();
    s.workspace.inbox.list.rows = rows;
    s.workspace.inbox.show_snoozed = false;
    s.workspace.inbox.show_settled = false;
}

/// A short inbox over a folded Settled shelf: the shelf sits at the
/// sidebar's bottom, not under the last card.
pub fn fixture_inbox_short(s: &mut State) {
    fixture_shell(s);
    let mut rows: Vec<_> = [
        "Port the sidebar",
        "Review the deploy plan",
        "Draft the notes",
    ]
    .into_iter()
    .enumerate()
    .map(|(i, title)| {
        row(
            &format!("t-short-{i}"),
            title,
            "default",
            InboxState::Inbox,
            5 + i as i64,
        )
    })
    .collect();
    for i in 0..12usize {
        let mut r = row(
            &format!("t-short-settled-{i}"),
            &format!("Settled thread {i}"),
            "default",
            InboxState::Settled,
            900 + i as i64,
        );
        r.settled_at = Some(r.last_activity_at);
        rows.push(r);
    }
    s.workspace.inbox.list.rows = rows;
    s.workspace.inbox.show_settled = false;
}

/// A parent with nested subagents, its list unfolded.
pub fn fixture_inbox_subagents(s: &mut State) {
    fixture_shell(s);
    let mut parent = row(
        "t-parent",
        "Ship the workspace port",
        "work",
        InboxState::Inbox,
        1,
    );
    parent.status = Some(InboxStatus::Background);
    let kid = |id: &str, title: &str, status: Option<InboxStatus>, parent: &str| {
        let mut r = row(id, title, "work", InboxState::Inbox, 1);
        r.status = status;
        r.parent_thread_id = Some(parent.into());
        r
    };
    let mut rows = vec![
        parent,
        kid(
            "t-a",
            "Port inbox.rs",
            Some(InboxStatus::Working),
            "t-parent",
        ),
        kid(
            "t-b",
            "Port command.rs",
            Some(InboxStatus::NeedsInput),
            "t-parent",
        ),
        kid(
            "t-a1",
            "Write the subagent tests",
            Some(InboxStatus::Failed),
            "t-a",
        ),
        kid(
            "t-c",
            "Port context.rs",
            Some(InboxStatus::Done),
            "t-parent",
        ),
    ];
    // Finished, and a failed attempt that was retried: both settled, folded
    // behind one line while the others are open.
    for (id, title, status) in [
        ("t-d", "Port merged.rs", None),
        ("t-e", "Port context.rs", Some(InboxStatus::Failed)),
    ] {
        let mut r = kid(id, title, status, "t-parent");
        r.state = InboxState::Settled;
        r.settled_at = Some(r.last_activity_at);
        rows.push(r);
    }
    rows.append(&mut s.workspace.inbox.list.rows);
    s.workspace.inbox.list.rows = rows;
    let p_id = super::inbox::RowId::focused(s, "t-parent");
    let a_id = super::inbox::RowId::focused(s, "t-a");
    s.workspace.inbox.expanded.insert(p_id);
    s.workspace.inbox.expanded.insert(a_id);
    open(s, "t-b");
}

/// The ⌘K menu over the shell, with a query and message hits.
pub fn fixture_command_menu(s: &mut State) {
    fixture_shell(s);
    s.workspace.command = Some(super::command::CommandMenu::root("port", 1, 1));
    s.workspace.message_search.fixture(
        "port",
        vec![HistoryThreadResult {
            thread_id: "t-old".into(),
            title: Some("Rune evaluation".into()),
            updated_at: None,
            origin: HistoryThreadOrigin::Own,
            lineage_root_thread_id: None,
            related_thread_ids: Vec::new(),
            hits: vec![HistoryHit {
                thread_id: "t-old".into(),
                message_id: "m1".into(),
                sequence: 3,
                role: HistorySearchRole::User,
                created_at: None,
                snippet: "…we should port the sidebar first, then the status bar…".into(),
                highlights: vec![HistoryHighlight { start: 13, end: 17 }],
            }],
        }],
    );
}

/// The new-thread screen with a draft and a staged file.
pub fn fixture_draft(s: &mut State) {
    fixture_shell(s);
    s.chat = None;
    s.workspace
        .drafts_fixture("Plan the Rune port of the settings pages", Some("work"));
    super::draft::open(s);
    let caret = s.workspace.draft.as_ref().map_or(0, |d| d.input.text.len());
    if let Some(d) = s.workspace.draft.as_mut() {
        d.input.set_caret(caret);
        d.input.insert(" using ");
    }
    super::draft::place(s, vec![fixture_file(1, "PLAN.md")]);
}

/// The new-thread screen with the Local / New worktree menu open.
pub fn fixture_draft_worktree_menu(s: &mut State) {
    fixture_draft(s);
    if let Some(d) = s.workspace.draft.as_mut() {
        d.worktree_open = true;
    }
}

fn fixture_file(key: u64, name: &str) -> zlo_client::attachments::StagedFile {
    zlo_client::attachments::StagedFile {
        key,
        filename: name.into(),
        mime_type: "text/markdown".into(),
        size: 4_210,
        body: zlo_client::attachments::Body::Bytes(Vec::new()),
    }
}

/// The new-thread screen with two inline file cards between the words.
pub fn fixture_draft_files(s: &mut State) {
    fixture_shell(s);
    s.chat = None;
    s.workspace.drafts_fixture("Compare ", Some("work"));
    super::draft::open(s);
    let end = |s: &mut State| {
        if let Some(d) = s.workspace.draft.as_mut() {
            let len = d.input.text.len();
            d.input.set_caret(len);
        }
    };
    end(s);
    super::draft::place(s, vec![fixture_file(1, "PLAN.md")]);
    if let Some(d) = s.workspace.draft.as_mut() {
        d.input.insert("with ");
    }
    super::draft::place(s, vec![fixture_file(2, "PARITY_REVIEW.md")]);
    if let Some(d) = s.workspace.draft.as_mut() {
        d.input.insert("and list what is left.");
    }
}

/// The new-thread screen's `@` menu on the last project folder's files.
pub fn fixture_draft_mention(s: &mut State) {
    fixture_shell(s);
    s.chat = None;
    s.workspace.drafts_fixture("Look at @men", Some("work"));
    super::draft::open(s);
    let root = std::path::PathBuf::from("/Users/zlo/src/ironclaw");
    if let Some(d) = s.workspace.draft.as_mut() {
        let len = d.input.text.len();
        d.input.set_caret(len);
        let files = [
            "tools/ironclaw_rune/app/src/chat/menu.rs",
            "tools/ironclaw_rune/app/src/chat/composer.rs",
            "crates/product/ironclaw_webui/frontend/src/menu.ts",
            "docs/internal/menus.md",
        ];
        d.menu
            .fixture_files(&root, files.iter().map(|f| f.to_string()).collect(), "men");
    }
}

/// The new-thread `@` menu offering profiles to hand work to.
pub fn fixture_draft_mention_profile(s: &mut State) {
    fixture_shell(s);
    s.chat = None;
    s.workspace.drafts_fixture("Have @re", Some("work"));
    super::draft::open(s);
    if let Some(d) = s.workspace.draft.as_mut() {
        let len = d.input.text.len();
        d.input.set_caret(len);
        let profile = |id: &str, name: &str, folder: &str| zlo_client::mentions::ProfileEntry {
            profile_id: id.into(),
            display_name: name.into(),
            folder: Some(folder.into()),
        };
        d.menu.sources = std::rc::Rc::new(zlo_client::commands::MenuSources {
            profiles: vec![
                profile("research", "Research", "/Users/zlo/research"),
                profile("release", "Release manager", "/Users/zlo/src/ironclaw"),
                profile("work", "Work", "/Users/zlo/work"),
            ],
            ..Default::default()
        });
    }
}

/// A sidebar thread dragged over the new-thread composer.
pub fn fixture_thread_drag_draft(s: &mut State) {
    fixture_draft(s);
    super::thread_drag::fixture(
        s,
        "t-pin",
        "Rune port plan",
        [790., 440.],
        [424., 380., 720., 130.],
    );
}

/// A sidebar thread dragged over the open chat.
pub fn fixture_thread_drag(s: &mut State) {
    crate::chat::fixtures::chat(s);
    super::thread_drag::fixture(
        s,
        "t-pin",
        "Rune port plan",
        [760., 380.],
        [250., 0., 1030., 790.],
    );
}

/// The status bar with a filling context window and its banner.
pub fn fixture_status_bar(s: &mut State) {
    fixture_shell(s);
    s.workspace.telemetry = Some(ThreadTelemetry {
        context_used: Some(171_000),
        context_max: Some(200_000),
        tps: Some(62.),
        cache_hit_rate: Some(0.74),
        ..ThreadTelemetry::default()
    });
}

/// The context meter's popover open on a measured report.
pub fn fixture_context_meter(s: &mut State) {
    fixture_status_bar(s);
    let report: Result<ThreadContextReport, _> = serde_json::from_value(serde_json::json!({
        "threadId": "t-pin", "runtimeId": "ironclaw", "used": 171000, "max": 200000,
        "level": "warning", "source": "provider",
        "categories": [
            {"category": "system_prompt", "tokens": 9000},
            {"category": "tool_definitions", "tokens": 22000},
            {"category": "user_messages", "tokens": 18000},
            {"category": "assistant_messages", "tokens": 41000},
            {"category": "tool_results", "tokens": 80000},
            {"category": "attachments", "tokens": 1000}
        ],
        "toolOwners": [
            {"owner": {"kind": "builtin"}, "tools": 24, "tokens": 15000},
            {"owner": {"kind": "mcp", "name": "notion"}, "tools": 9, "tokens": 7000}
        ],
        "compactPrompt": "/compact", "autoCompacts": false, "updatedAt": null
    }));
    match report {
        Ok(report) => s.workspace.context.fixture(report),
        Err(e) => tracing::warn!(error = %e, "context fixture did not parse"),
    }
}

/// The settings pages' sidebar nav, Notifications with a badge.
pub fn fixture_settings_nav(s: &mut State) {
    fixture_shell(s);
    s.page = Page::Appearance;
    s.workspace.unread = 3;
}

/// The settings nav searching for a setting by name ("work"): pages that
/// hold a match, each found setting under its page.
pub fn fixture_settings_search(s: &mut State) {
    fixture_settings_nav(s);
    s.workspace.settings_search = rune::TextEdit::new("work");
}

/// The connection error screen.
pub fn fixture_disconnected(s: &mut State) {
    base(s);
    s.conn = Conn::Failed {
        message: "error sending request: connection refused\n\nIronClaw starts its service when the app opens. If this persists, run `zlo service install` once, then try again.".into(),
        retry_in: Some(10),
    };
}

/// The quick composer's card (it is its own window; headless tools draw the
/// primary window, so the scene shows the card over the shell), dictating:
/// the voice controls with the Listening pill, the mic on.
pub fn fixture_quick(s: &mut State) {
    fixture_shell(s);
    s.workspace.quick_fixture = true;
    s.workspace.quick.input = rune::TextEdit::new("Summarise yesterday's failed runs");
    let quick = crate::voice::Composer::Quick;
    crate::voice::fixtures::with_status(s, &["click", "words"], Some(quick));
}

/// The sidebar footer's update button (`shell::update_button`): `available`
/// (This Mac behind), `confirm` (its dialog open), `confirm-many` (two
/// computers behind), `running` (This Mac building), `failed`.
pub fn fixture_update(s: &mut State, which: &str) {
    use crate::pages::computers::fixtures::{STUDIO, base};
    use crate::remote::updates::{Pending, RowState};
    use zlo_client::environments::THIS_MAC;
    fixture_shell(s);
    let pending = |behind: u32| Pending {
        behind,
        from: Some("68d1df2e7c0ffee0000000000000000000000000".into()),
        to: "a4f19b3d2e0000000000000000000000000000000".into(),
        subjects: [
            "feat(rune): update button in the sidebar footer",
            "fix(webui): pin the storage key for setLang",
            "test(trace-commons): one mkdtemp dir per call",
            "chore(deps): pin TypeScript to 6.0.3 for the WebUI frontend",
            "fix(rune): the Working shelf keeps its fold across switches",
        ]
        .into_iter()
        .take(behind as usize)
        .map(String::from)
        .collect(),
    };
    let u = &mut s.remote.updates;
    match which {
        "running" => {
            u.updating = true;
            u.rows.insert(
                THIS_MAC.into(),
                RowState::Updating("Building ZLO.app".into()),
            );
        }
        "failed" => {
            u.failed_run = true;
            u.rows.insert(
                THIS_MAC.into(),
                RowState::Failed("The checkout has local changes".into()),
            );
        }
        "downloading" => {
            u.downloading = true;
            u.rows.insert(
                THIS_MAC.into(),
                RowState::Downloading("Building a4f19b3d2".into()),
            );
        }
        "available" | "preview" => {
            u.rows.insert(THIS_MAC.into(), RowState::Behind(pending(7)));
        }
        // downloaded, downloaded-preview, toast, confirm, confirm-many
        _ => {
            u.rows
                .insert(THIS_MAC.into(), RowState::Downloaded(pending(7)));
        }
    }
    s.remote.updates.downloaded_toast = which == "toast";
    s.workspace.update_preview.open = which.ends_with("preview");
    if which == "confirm-many" {
        base(s);
        s.remote
            .updates
            .rows
            .insert(STUDIO.into(), RowState::Downloaded(pending(3)));
    }
    s.workspace.confirm_update = which
        .starts_with("confirm")
        .then(|| crate::remote::updates::installable_keys(&s.remote.updates));
}

/// "Update everything" (`shell::update_everything`): `offer` (This Mac's
/// download, Studio behind, CLIs behind on both), `dialog`, `dialog-skipped`
/// (Mini's updates off and a CLI ZLO cannot update, listed open), `capsule`
/// (a run, 1 of 3 updated), `card` (with the run card), `slow`,
/// `countdown`, `failed`, `outcome`, `settings` (General's Updates card).
pub fn fixture_update_all(s: &mut State, which: &str) {
    use std::time::{Duration, Instant};

    use crate::pages::computers::fixtures::{MINI, STUDIO, base};
    use crate::remote::everything::{self, CliRead, MachineStatus, Outcome, Phase, Run};
    use crate::remote::updates::{Pending, RowState};
    use zlo_client::cli_updates::{
        CliAgentId, CliAgentStatus, CliInstall, CliUpdatePhase, CliUpdateRun, CliUpdatesView,
        CliVersionState,
    };
    use zlo_client::environments::THIS_MAC;
    fixture_shell(s);
    base(s);
    let pending = |behind: u32| Pending {
        behind,
        from: Some("68d1df2e7c0ffee0000000000000000000000000".into()),
        to: "a4f19b3d2e0000000000000000000000000000000".into(),
        subjects: Vec::new(),
    };
    let agent = |id: &str, label: &str, version: &str, latest: &str, can_update: bool| {
        let behind = version != latest;
        Some(CliAgentStatus {
            agent: CliAgentId::try_from(id.to_string()).ok()?,
            label: label.into(),
            installed: true,
            version: Some(version.into()),
            latest: Some(latest.into()),
            state: if behind {
                CliVersionState::Behind
            } else {
                CliVersionState::Current
            },
            install: Some(if can_update {
                CliInstall::Native
            } else {
                CliInstall::Bundled
            }),
            update_command: can_update.then(|| format!("{id} update")),
            can_update,
            manual_reason: (!can_update)
                .then(|| "It came with an app; that app updates it.".to_string()),
            blocked_reason: None,
            running_threads: 0,
            update: None,
        })
    };
    let view = |agents: Vec<Option<CliAgentStatus>>| CliUpdatesView {
        agents: agents.into_iter().flatten().collect(),
        checked_at: None,
    };
    let u = &mut s.remote.updates;
    u.rows
        .insert(THIS_MAC.into(), RowState::Downloaded(pending(7)));
    u.rows.insert(STUDIO.into(), RowState::Behind(pending(3)));
    let mut mac_clis = vec![
        agent("claude_code", "Claude Code", "2.1.344", "2.1.346", true),
        agent("codex", "Codex", "0.177.4", "0.177.4", true),
        agent("antigravity", "Antigravity", "1.5.28", "1.5.30", true),
    ];
    let mut studio_clis = vec![agent("codex", "Codex", "0.176.0", "0.177.4", true)];
    if which == "dialog-skipped" || which == "settings" {
        u.rows
            .insert(MINI.into(), RowState::NotSetUp { can_enable: true });
        studio_clis.push(agent(
            "claude_code",
            "Claude Code",
            "2.1.300",
            "2.1.346",
            false,
        ));
    }
    if which == "settings"
        && let Some(Some(agy)) = mac_clis.get_mut(2)
    {
        agy.update = Some(CliUpdateRun {
            id: "run-1".into(),
            phase: CliUpdatePhase::Queued,
            started_at: chrono::Utc::now(),
            finished_at: None,
            message: "Waiting for 1 running thread on Antigravity to finish".into(),
            from_version: Some("1.5.28".into()),
            to_version: None,
            output: None,
        });
    }
    let e = &mut s.remote.everything;
    e.clis
        .insert(THIS_MAC.into(), CliRead::Known(view(mac_clis)));
    e.clis
        .insert(STUDIO.into(), CliRead::Known(view(studio_clis)));
    e.confirming = which.starts_with("dialog");
    e.skipped_open = which == "dialog-skipped";
    let plan = everything::plan_of(s);
    let mut run = Run {
        phase: Phase::Running,
        machines: plan
            .rows
            .iter()
            .filter(|r| r.updates_anything())
            .map(everything::new_machine)
            .collect(),
        generation: 1,
    };
    let now = Instant::now();
    match which {
        "capsule" | "card" | "slow" => {
            if let Some(m) = run.machine(STUDIO) {
                m.status = if which == "slow" {
                    MachineStatus::Downloading
                } else {
                    MachineStatus::Done
                };
                m.clis_updated = 1;
                m.zlo_updated = which != "slow";
                m.since = now - Duration::from_secs(if which == "slow" { 260 } else { 40 });
            }
            if let Some(m) = run.machine(THIS_MAC) {
                m.since = now - Duration::from_secs(70);
            }
        }
        "countdown" => {
            for m in &mut run.machines {
                m.status = if m.key == THIS_MAC {
                    MachineStatus::Waiting
                } else {
                    MachineStatus::Done
                };
            }
            run.phase = Phase::Countdown {
                at: now + Duration::from_millis(4_500),
            };
        }
        "failed" => {
            run.phase = Phase::Finished;
            for m in &mut run.machines {
                if m.key == STUDIO {
                    m.status = MachineStatus::Failed;
                    m.failures
                        .push("ZLO: the checkout there has local changes".into());
                } else {
                    m.status = MachineStatus::Done;
                }
            }
        }
        _ => {}
    }
    if matches!(which, "capsule" | "card" | "slow" | "countdown" | "failed") {
        s.remote.everything.run = Some(run);
    }
    s.workspace.update_preview.open = which == "card";
    if which == "outcome" {
        s.remote.everything.outcome = Some(Outcome {
            this_mac: true,
            computers: 1,
            clis: 3,
            failures: Vec::new(),
        });
    }
    if which == "settings" {
        s.page = crate::state::Page::Settings;
        crate::pages::settings::fixture(s);
    }
}

/// New-thread screen with two connected computers ("Runs on" next to worktree).
pub fn fixture_draft_runs_on(s: &mut State) {
    use crate::onboarding::gateway::Computer;
    use crate::pages::computers::fixtures::{MINI, STUDIO};
    use crate::remote::peers::{Peer, PeerConn};
    fixture_draft(s);
    s.remote.peers.insert_fixture(Peer::fixture(
        Computer::remote(STUDIO, "Studio"),
        PeerConn::Ready,
    ));
    s.remote.peers.insert_fixture(Peer::fixture(
        Computer::remote(MINI, "Mac mini"),
        PeerConn::Asleep,
    ));
}

/// New-thread screen with the "Runs on" computer menu open.
pub fn fixture_draft_runs_on_menu(s: &mut State) {
    fixture_draft_runs_on(s);
    if let Some(d) = s.workspace.draft.as_mut() {
        d.runs_on_open = true;
    }
}

/// Settings → Computers with "New threads start on" set to a named computer.
pub fn fixture_computers_default_pref(s: &mut State) {
    use crate::pages::computers::fixtures::STUDIO;
    crate::pages::computers::fixtures::computers(s);
    s.prefs.default_computer = Some(STUDIO.into());
}

// ── Stage 2a: one sidebar across computers ───────────────────────────────

/// Two computers connected (This Mac focused, Studio as a ready peer): rows
/// merged by recency across Pinned, Inbox, Working, Snoozed and Settled, with
/// quiet computer tags on Studio's rows.
pub fn fixture_inbox_two_computers(s: &mut State) {
    use crate::onboarding::gateway::Computer;
    use crate::pages::computers::fixtures::STUDIO;
    use crate::remote::peers::{Peer, PeerConn};
    fixture_shell(s);
    let now = Utc::now().timestamp_millis();
    let mut studio_pin = row(
        "s-pin",
        "Benchmark the CUDA runner",
        "infra",
        InboxState::Pinned,
        15,
    );
    studio_pin.worktree_branch = Some("feat/cuda-runner".into());
    let mut studio_needs = row(
        "s-needs",
        "Review the Linux release build",
        "infra",
        InboxState::Inbox,
        3,
    );
    studio_needs.status = Some(InboxStatus::NeedsInput);
    let mut studio_work = row(
        "s-work",
        "Index the monorepo symbols",
        "infra",
        InboxState::Working,
        1,
    );
    studio_work.status = Some(InboxStatus::Working);
    studio_work.working_since = Some(now - 92_000);
    let mut studio_done = row(
        "s-done",
        "Run the nightly fuzz targets",
        "default",
        InboxState::Inbox,
        20,
    );
    studio_done.status = Some(InboxStatus::Done);
    let mut studio_settled = row(
        "s-settled",
        "Upgrade the staging Postgres image",
        "infra",
        InboxState::Settled,
        1400,
    );
    studio_settled.settled_at = Some(now - 43_200_000);
    let mut peer = Peer::fixture(Computer::remote(STUDIO, "Studio"), PeerConn::Ready);
    peer.inbox = Some(InboxListResponse {
        rows: vec![
            studio_pin,
            studio_needs,
            studio_done,
            studio_work,
            studio_settled,
        ],
        profiles: vec![
            InboxProfile {
                profile_id: "default".into(),
                display_name: "Default".into(),
                git_branch: None,
                last_used_at: None,
                folder: None,
                icon_revision: None,
                section: None,
            },
            InboxProfile {
                profile_id: "infra".into(),
                display_name: "Infra".into(),
                git_branch: Some("main".into()),
                last_used_at: None,
                folder: None,
                icon_revision: None,
                section: None,
            },
        ],
        last_used_profile_id: Some("infra".into()),
    });
    s.remote.peers.insert_fixture(peer);
}

/// One computer connected, one peer asleep: quiet status line at the sidebar's
/// foot ("Studio is asleep"), no computer tags on the focused rows.
pub fn fixture_inbox_peer_asleep(s: &mut State) {
    use crate::onboarding::gateway::Computer;
    use crate::pages::computers::fixtures::STUDIO;
    use crate::remote::peers::{Peer, PeerConn};
    fixture_shell(s);
    s.remote.peers.insert_fixture(Peer::fixture(
        Computer::remote(STUDIO, "Studio"),
        PeerConn::Asleep,
    ));
}
