//! First-run setup, ported from t3code's onboarding (`FirstRunGate` and
//! `WelcomeWizard`): the first time ZLO connects to a workspace with no
//! threads, a wizard walks through three steps before the app:
//!
//! 1. **Connect** — the computer to work on: this Mac's gateway, or another
//!    computer's, found on the tailnet or added with a pairing link or code
//!    (`crate::remote`). ZLO talks to one gateway at a time, so picking a
//!    computer switches to it.
//! 2. **Agents** — coding-agent CLIs (Codex, Claude Code, Antigravity, and
//!    Muse Code once found) with Install and Sign in run in Terminal, as
//!    t3code runs them in its terminal; or,
//!    instead of a CLI, a provider (ChatGPT plan, an API key) that
//!    IronClaw's own agent runs on (`agents.rs`).
//! 3. **Memory** — where agents remember: a Supermemory key (tested,
//!    or the one Hermes holds) or a local knowledge wiki (`memory.rs`);
//!    one of the two is required.
//! 4. **Projects** — folders Claude Code and Codex sessions ran in, the
//!    every one picked, imported as threads (`projects.rs`); the
//!    pick limits the session import to those folders.
//!
//! The gate (t3code `resolveFirstRunDecision`): setup done before (the
//! record in `onboarding.json`) or a workspace that already has threads
//! goes straight to the app, and the second case records setup as done.
//! Setup shows only over the home screen (the chat or the new-thread
//! screen); a page opened from the menu shows as asked, so setup never locks
//! anyone out. Closing it finishes setup without importing (ZLO's usual
//! import of every folder then runs, as before setup existed).

pub(crate) mod agents;
pub mod fixtures;
pub mod gateway;
#[cfg(test)]
mod layout_tests;
mod memory;
#[cfg(test)]
mod motion_tests;
mod projects;
mod stepper;
pub(crate) mod tailnet_access;
mod view;

use std::path::PathBuf;

use rune::El;
use rune_kit::Kit;
use serde::{Deserialize, Serialize};

use crate::state::{Page, State};

pub use agents::AgentsState;
pub use memory::MemoryStepState;
pub use projects::ProjectsState;

/// t3code's `FirstRunDecision`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Decision {
    /// Not connected yet, or the inbox not read.
    #[default]
    Pending,
    App,
    Wizard,
}

/// The wizard's steps (t3code `ONBOARDING_STAGES`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
    #[default]
    Connect,
    Agents,
    Memory,
    Projects,
}

pub const STEPS: [(Step, &str); 4] = [
    (Step::Connect, "Connect"),
    (Step::Agents, "Agents"),
    (Step::Memory, "Memory"),
    (Step::Projects, "Projects"),
];

impl Step {
    pub fn index(self) -> usize {
        match self {
            Step::Connect => 0,
            Step::Agents => 1,
            Step::Memory => 2,
            Step::Projects => 3,
        }
    }
}

#[derive(Default)]
pub struct OnboardingState {
    pub decision: Decision,
    /// The computer ZLO is connected to (the saved ones are
    /// `State::remote`).
    pub computer: gateway::Computer,
    pub step: Step,
    /// Bumped each time setup enters a step: each visit gets its own scroll
    /// viewport, opening at its top, even when it comes back before the
    /// last visit's body finished fading out.
    pub entry: crate::jobs::Generation,
    /// Which way the last step change went: `1` forward, `-1` back, `0`
    /// none yet. The new step's body arrives from that side.
    pub direction: i8,
    /// When setup first showed this launch: the claw mark draws itself in
    /// once, within [`view::MARK_ENTRANCE`] of it, and never again.
    pub shown_at: Option<std::time::Instant>,
    pub connect: ConnectState,
    pub agents: AgentsState,
    pub memory: MemoryStepState,
    pub projects: ProjectsState,
    /// Finishing: the record is being written.
    pub finishing: bool,
    pub finish_error: Option<String>,
    /// The note shown after setup ("Imported 12 threads").
    pub toast: Option<Toast>,
    /// A scene's record is in memory only.
    pub fixture_completed: bool,
    /// The copy button that last copied, and when: it shows a check for
    /// `kit::COPIED_FOR`.
    pub copied: Option<(String, std::time::Instant)>,
}

pub struct Toast {
    pub title: String,
    pub description: Option<String>,
    pub warning: bool,
    pub generation: crate::jobs::Generation,
}

#[derive(Default)]
pub struct ConnectState {
    /// "Add a computer" is unfolded (its form is `remote::pairing`'s).
    pub pairing_open: bool,
    /// This computer's name, as the person edits it; starts from the name
    /// its backend reports (the host name until renamed).
    pub name: rune::TextEdit,
    /// What [`ConnectState::name`] was filled with: until the person types,
    /// a newer report replaces it.
    name_filled: String,
    pub name_saving: bool,
    /// "Saved", or why not.
    pub name_note: Option<String>,
}

/// The saved record (t3code's `onboardingCompletedAt` client setting).
#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    completed_at: Option<String>,
}

fn record_file() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("ZLO").join("onboarding.json"))
}

/// Setup was finished (or skipped) on this Mac before.
fn completed(s: &State) -> bool {
    if s.fixture {
        return s.onboarding.fixture_completed;
    }
    let Some(file) = record_file() else {
        return false;
    };
    match std::fs::read(&file) {
        Ok(bytes) => serde_json::from_slice::<Record>(&bytes)
            .map(|r| r.completed_at.is_some())
            .unwrap_or_else(|e| {
                // A damaged record must not lock anyone into setup again
                // and again; it counts as done.
                tracing::warn!(error = %e, "onboarding record unreadable");
                true
            }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            tracing::warn!(error = %e, "onboarding record unreadable");
            true
        }
    }
}

/// Write the record; `Err` keeps the wizard open with the error.
fn write_record() -> Result<(), String> {
    let file = record_file().ok_or(zlo_client::mac_or!(
        "No settings folder on this Mac.",
        "No settings folder on this computer."
    ))?;
    let record = Record {
        completed_at: Some(chrono::Utc::now().to_rfc3339()),
    };
    let bytes = serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?;
    crate::persist::atomic_write(&file, &bytes).map_err(|e| {
        tracing::warn!(error = %e, "onboarding record not saved");
        "Your settings could not be saved. Try again.".to_string()
    })
}

/// t3code `resolveFirstRunDecision` for ZLO's one gateway: done before, or
/// threads exist (persist), goes to the app; an empty workspace gets the
/// wizard.
pub fn resolve(completed: bool, thread_count: usize) -> (Decision, bool) {
    if completed {
        (Decision::App, false)
    } else if thread_count > 0 {
        (Decision::App, true)
    } else {
        (Decision::Wizard, false)
    }
}

/// The gateway answered and the inbox is read: decide once per launch.
/// Called by `workspace::connect` before polling starts.
pub fn decide(s: &mut State) {
    if s.onboarding.decision != Decision::Pending {
        return;
    }
    let (decision, persist) = resolve(completed(s), s.workspace.inbox.list.rows.len());
    s.onboarding.decision = decision;
    if persist && !s.fixture {
        jobs_write_record(s);
    }
    if decision == Decision::Wizard {
        s.onboarding.shown_at = Some(std::time::Instant::now());
        tracing::debug!("first run: setup opens");
    } else if !persist && s.workspace.inbox.list.rows.is_empty() {
        // Set up, and nothing was ever done: perhaps nothing can.
        agents::look(s);
    }
}

fn jobs_write_record(s: &State) {
    crate::jobs::blocking(s, write_record, |_, result, _| {
        if let Err(e) = result {
            tracing::warn!(error = %e, "onboarding record not saved");
        }
    });
}

/// While setup is open, the launch-time session import waits: the
/// Projects step decides what it imports.
pub fn holds_launch_import(s: &State) -> bool {
    s.onboarding.decision == Decision::Wizard
}

/// Setup shows (t3code: the wizard owns only the home route).
/// A CLI was installed from the app: setup's agent list looks again and
/// says so under the agents, and any cached project scan is cleared so the
/// Projects step picks up sessions from the newly installed CLI.
pub fn agents_catalog_changed(s: &mut State, notice: String) {
    s.onboarding.agents.agent_notice = Some(notice);
    agents::request_catalog(s, true);
    projects::invalidate_scan(s);
}

pub fn wizard_shown(s: &State) -> bool {
    let home = matches!(s.page, Page::Mission | Page::Chat | Page::Draft);
    s.onboarding.decision == Decision::Wizard && home
}

/// Setup switched computers: what it learned about the old one is gone.
/// This computer's backend reported its name: the name field shows it,
/// unless the person has typed another.
pub fn this_computer_named(s: &mut State, label: &str) {
    let c = &mut s.onboarding.connect;
    if c.name.text == c.name_filled {
        c.name = rune::TextEdit::new(label);
        c.name_filled = label.to_string();
    }
}

/// Save the name field as this computer's name, on its own backend (which
/// every other computer reads it from). Only while this computer is the
/// one in use, so the call reaches its backend.
pub(crate) fn save_name(s: &mut State) {
    let c = &s.onboarding.connect;
    let name = c.name.text.trim().to_string();
    if name.is_empty()
        || c.name_saving
        || !matches!(s.onboarding.computer, gateway::Computer::ThisMac)
    {
        return;
    }
    let c = &mut s.onboarding.connect;
    c.name_saving = true;
    c.name_note = None;
    crate::jobs::run(
        s,
        "onboarding-name",
        move |client| async move { client.rename_environment(&name).await },
        |s, result, tx| {
            tx.animated();
            s.onboarding.connect.name_saving = false;
            match result {
                Ok(saved) => name_saved(s, saved.label),
                Err(e) => s.onboarding.connect.name_note = Some(format!("Not saved: {e}")),
            }
        },
    );
}

/// The backend saved `label` as this computer's name.
fn name_saved(s: &mut State, label: String) {
    crate::system::set_this_computer_label(&label);
    let c = &mut s.onboarding.connect;
    c.name = rune::TextEdit::new(label.clone());
    c.name_filled = label.clone();
    c.name_note = Some("Saved.".into());
    // Switching back to this computer reads the cached descriptor: keep it
    // on the new name.
    if let (gateway::Computer::ThisMac, Some(d)) =
        (&s.onboarding.computer, s.remote.descriptor.as_mut())
    {
        d.label = label;
    }
}

/// The person changed the name field and has not saved it.
pub(crate) fn name_unsaved(s: &State) -> bool {
    let c = &s.onboarding.connect;
    !c.name.text.trim().is_empty() && c.name.text.trim() != c.name_filled
}

pub fn computer_switched(s: &mut State) {
    // A save asked of the computer left behind answers nobody.
    s.onboarding.connect.name_saving = false;
    projects::reset(s);
    agents::reset(s);
    memory::reset(s);
}

pub fn go_to(s: &mut State, step: Step) {
    if s.onboarding.projects.importing {
        return;
    }
    let o = &mut s.onboarding;
    let from = o.step;
    o.direction = match step.index().cmp(&from.index()) {
        std::cmp::Ordering::Greater => 1,
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => o.direction,
    };
    o.step = step;
    if step != from {
        // A fresh scroll viewport per visit (`view::scroll_key`).
        o.entry.bump();
        if from == Step::Agents {
            agents::left(s);
        }
    }
    match step {
        Step::Connect => {}
        Step::Agents => agents::entered(s),
        Step::Memory => memory::entered(s),
        Step::Projects => projects::entered(s),
    }
}

/// The window came back to the front: an agent set up in Terminal may be
/// ready now.
pub fn window_focus(s: &mut State, focused: bool) {
    if focused && wizard_shown(s) && s.onboarding.step == Step::Agents {
        agents::refresh(s);
    } else if focused && s.page == Page::Mission && mute(s) {
        agents::look(s);
    }
}

/// Whether the copy button keyed `key` still shows its check.
pub(crate) fn copied(s: &State, key: &str) -> bool {
    s.onboarding
        .copied
        .as_ref()
        .is_some_and(|(k, at)| k == key && at.elapsed() < crate::design::kit::glyphs::COPIED_FOR)
}

/// The copy button keyed `key` copied: its glyph pops to a check, and pops
/// back after `kit::COPIED_FOR` with one timer.
pub(crate) fn flash_copied(s: &mut State, key: String, tx: &mut rune::Tx) {
    let at = std::time::Instant::now();
    s.onboarding.copied = Some((key.clone(), at));
    tx.animated();
    crate::jobs::after(s, crate::design::kit::glyphs::COPIED_FOR, move |s, tx| {
        if s.onboarding
            .copied
            .as_ref()
            .is_some_and(|(k, t)| *k == key && *t == at)
        {
            s.onboarding.copied = None;
            // The person's own confirmation going back, not a poll.
            tx.animated();
        }
    });
}

/// How setup ends: what the Projects step brought in.
pub struct Finish {
    pub imported: u32,
    pub warning: Option<String>,
}

/// t3code `finish`: save the record, close the wizard, let the session
/// import run (the launch tick setup held back), and say what came in.
pub fn finish(s: &mut State, how: Finish) {
    if s.onboarding.finishing {
        return;
    }
    s.onboarding.finishing = true;
    s.onboarding.finish_error = None;
    if s.fixture {
        land(s, how);
        return;
    }
    crate::jobs::blocking(s, write_record, move |s, result, tx| {
        // The person's own Close or Import ending: setup leaves (or says
        // why it can't) as they watch, not in one cut.
        tx.animated();
        match result {
            Ok(()) => land(s, how),
            Err(e) => {
                s.onboarding.finishing = false;
                s.onboarding.finish_error = Some(e);
            }
        }
    });
}

fn land(s: &mut State, how: Finish) {
    let o = &mut s.onboarding;
    o.finishing = false;
    o.decision = Decision::App;
    if o.step == Step::Agents {
        agents::left(s);
    }
    let o = &mut s.onboarding;
    o.step = Step::Connect;
    o.direction = 0;
    let toast = match (&how.warning, how.imported) {
        (Some(w), _) => Some((
            "Some history was not imported".to_string(),
            Some(w.clone()),
            true,
        )),
        (None, 0) => None,
        (None, n) => Some((
            format!("Imported {n} {}", if n == 1 { "thread" } else { "threads" }),
            Some("They wait in Settled, ready to continue.".to_string()),
            false,
        )),
    };
    if let Some((title, description, warning)) = toast {
        show_toast(s, title, description, warning);
    }
    // The launch import setup held back runs now. Closed without a pick, it
    // covers every folder, as before setup existed; after a pick it keeps
    // to the picked folders (or imports nothing), and after an import it is
    // no longer due.
    crate::workspace::release_session_import(s);
    crate::workspace::refresh_inbox(s);
}

const TOAST_FOR: std::time::Duration = std::time::Duration::from_secs(8);

fn show_toast(s: &mut State, title: String, description: Option<String>, warning: bool) {
    let generation = crate::jobs::Generation::unique();
    s.onboarding.toast = Some(Toast {
        title,
        description,
        warning,
        generation,
    });
    // A warning stays until closed (t3code `timeout: 0`).
    if !warning {
        crate::jobs::after(s, TOAST_FOR, move |s, tx| {
            if s.onboarding.toast.as_ref().map(|t| t.generation) == Some(generation) {
                s.onboarding.toast = None;
                // A note leaving on its own slides away as it came; a cut
                // would read as a glitch.
                tx.animated();
            }
        });
    }
}

pub(crate) use stepper::steps as stepper;
pub(crate) use view::close;

/// The step the person is at and what it offers to do next, for where setup
/// has no card of its own: the garden's pane (`mission/setup.rs`).
pub(crate) fn step(s: &State, k: &Kit, pad: f32) -> (El, Vec<El>) {
    view::step(s, k, pad, true)
}

/// The last step found nothing to bring in.
pub(crate) fn nothing_to_import(s: &State) -> bool {
    projects::nothing_to_import(s)
}

/// Nothing on this computer can run a turn, as far as it was asked: no agent
/// signed in, no provider active.
pub(crate) fn mute(s: &State) -> bool {
    agents::nothing_can_answer(s)
}

/// Something here can run a turn, and that is known.
pub(crate) fn thinks(s: &State) -> bool {
    let a = &s.onboarding.agents;
    let known = a.catalog.is_some() && a.catalog_error.is_none() && s.pages.providers.llm.is_some();
    known && !mute(s)
}

/// The wizard over the home screen and the note after it, into `layer`. In
/// the garden it stands on the garden's own pane.
pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) {
    if wizard_shown(s) && s.page != Page::Mission {
        view::wizard(s, k, layer);
    }
    if let Some(toast) = &s.onboarding.toast {
        layer.push(view::toast(s, k, toast));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{App, AppSpec, el};

    fn state() -> State {
        let spec = AppSpec::new("test", (100., 100.), unreachable_main, |_: &State, _| el());
        let handle = App::new(spec).handle();
        let mut s = State::new(crate::jobs::Rt::new(handle));
        s.fixture = true;
        s
    }

    fn unreachable_main() -> State {
        unreachable!("tests build their own state")
    }

    #[test]
    fn a_saved_name_survives_switching_back_to_this_computer() {
        let mut s = state();
        s.onboarding.computer = gateway::Computer::ThisMac;
        s.remote.descriptor = Some(zlo_client::environment_access::EnvironmentDescriptor {
            environment_id: "env-local".into(),
            label: "fedora".into(),
            server_version: "0.41.0".into(),
            protocol_version: 1,
            pairing: Vec::new(),
            tailnet_url: None,
            build_commit: None,
            self_update: false,
            addresses: Vec::new(),
            peer_links: false,
            device: Default::default(),
        });
        name_saved(&mut s, "Studio PC".into());
        assert_eq!(s.onboarding.connect.name.text, "Studio PC");
        // A switch back adopts this cached descriptor's label.
        assert_eq!(
            s.remote.descriptor.as_ref().map(|d| d.label.as_str()),
            Some("Studio PC")
        );
    }

    #[test]
    fn a_failed_do_not_import_keeps_setup_open_and_the_import_held() {
        let mut s = state();
        s.onboarding.decision = Decision::Wizard;
        s.onboarding.step = Step::Projects;
        // The decline is on its way: setup cannot be closed under it.
        s.onboarding.projects.importing = true;
        view::close(&mut s);
        assert_eq!(s.onboarding.decision, Decision::Wizard);
        assert!(holds_launch_import(&s));
        projects::skip_saved(&mut s, Err(zlo_client::ClientError::Config("down".into())));
        assert!(!s.onboarding.projects.importing, "the controls come back");
        assert_eq!(s.onboarding.decision, Decision::Wizard);
        assert!(holds_launch_import(&s), "nothing may import yet");
        assert!(s.onboarding.projects.error.is_some());
        projects::skip_saved(&mut s, Ok(()));
        assert_eq!(s.onboarding.decision, Decision::App);
        assert!(!holds_launch_import(&s));
    }

    #[test]
    fn switching_computers_forgets_the_old_ones_projects_and_agents() {
        let mut s = state();
        fixtures::projects(&mut s);
        s.onboarding.projects.selection = Some(["/Users/me/src/rune".to_string()].into());
        fixtures::agents(&mut s);
        assert!(s.pages.providers.llm.is_some());
        computer_switched(&mut s);
        assert!(s.onboarding.projects.scan.is_none());
        assert!(s.onboarding.projects.selection.is_none());
        assert!(s.onboarding.agents.catalog.is_none());
        assert!(s.onboarding.agents.terminal.is_none());
        assert!(
            s.pages.providers.llm.is_none(),
            "the old computer's providers"
        );
    }

    #[test]
    fn another_computers_agent_is_never_set_up_on_this_mac() {
        let mut s = state();
        fixtures::agents(&mut s);
        s.onboarding.agents.terminal = None;
        s.onboarding.computer = gateway::Computer::remote("env-1", "studio.local");
        agents::open_terminal(&mut s, agents::Driver::Codex, true);
        let t = s
            .onboarding
            .agents
            .terminal
            .as_ref()
            .map(|t| t.state.clone());
        assert_eq!(
            t,
            Some(agents::TerminalState::Remote("studio.local".into()))
        );
    }

    #[test]
    fn the_gate_shows_setup_only_on_an_empty_workspace_never_done_before() {
        assert_eq!(resolve(false, 0), (Decision::Wizard, false));
        // Threads exist: the app, and setup is recorded as done.
        assert_eq!(resolve(false, 3), (Decision::App, true));
        assert_eq!(resolve(true, 0), (Decision::App, false));
        assert_eq!(resolve(true, 5), (Decision::App, false));
    }

    #[test]
    fn steps_count_up_in_order() {
        let order: Vec<usize> = STEPS.iter().map(|(s, _)| s.index()).collect();
        assert_eq!(order, vec![0, 1, 2, 3]);
    }

    #[test]
    fn installing_a_cli_invalidates_an_earlier_empty_project_scan() {
        let mut s = state();
        s.onboarding.step = Step::Agents;
        s.onboarding.projects.scan = Some(projects::Scan::Ready(
            zlo_client::session_import::SessionImportProjects {
                projects: vec![],
                truncated: false,
            },
        ));
        agents_catalog_changed(&mut s, "Claude Code is installed.".into());
        assert!(
            s.onboarding.projects.scan.is_none(),
            "cached empty scan must clear so Step 3 re-scans after a CLI install"
        );

        // An in-progress import must not be disturbed.
        s.onboarding.projects.scan = Some(projects::Scan::Pending);
        s.onboarding.projects.importing = true;
        agents_catalog_changed(&mut s, "Codex CLI is installed.".into());
        assert!(s.onboarding.projects.scan.is_some());
    }
}
