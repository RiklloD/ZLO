//! Setup's "Connect your agents" (t3code `AgentsStep`): the computer's
//! coding-agent CLIs (Codex, Claude Code, Antigravity; Muse Code once the
//! computer has it), each Ready, Checking, Disabled,
//! or a button to Install or Sign in. t3code types the command into its own
//! terminal for the person to review and run; ZLO opens Terminal with the
//! command shown and run only once Enter is pressed. A CLI installed after
//! the gateway started is found once the gateway restarts, so closing an
//! install restarts this Mac's gateway.
//!
//! Instead of a CLI, IronClaw's own agent can run on a provider: the
//! ChatGPT plan (device sign-in, as Settings → Providers) or an API key.
//! The first provider connected becomes the active one (`agents/providers.rs`).

mod providers;

use rune::{El, col, row, text};
use rune_kit::Kit;
use zlo_client::orchestration::RouteProvider;

use crate::design::brands::provider_logo;
use crate::design::motion;
use crate::jobs::{self, Generation};
use crate::pages::common::controls::{Look, Size, button_sized, muted, spinner_line};
use crate::pages::common::ts::xs;
use crate::pages::common::{Tone, tag};
use crate::pages::providers::catalog::{KnownCli, known_cli};
use crate::state::State;

use super::view::{StepView, command_block, list_row, section, step_shell};

/// The coding-agent CLIs setup offers: t3code's `PRIMARY_AGENT_DRIVERS`
/// (Codex, Claude Code), then the others ZLO's CLI manager runs. Names,
/// commands and binaries come from the one list Settings → Providers reads
/// ([`KNOWN_CLIS`](crate::pages::providers::catalog::KNOWN_CLIS)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Driver {
    Codex,
    ClaudeCode,
    Antigravity,
    /// Shown only once the computer has it: it has no public installer.
    Muse,
}

pub const DRIVERS: [Driver; 4] = [
    Driver::Codex,
    Driver::ClaudeCode,
    Driver::Antigravity,
    Driver::Muse,
];

impl Driver {
    /// The runtime id prefix the gateway registers (`claude-cli-2`).
    pub fn runtime(self) -> &'static str {
        match self {
            Driver::Codex => "codex",
            Driver::ClaudeCode => "claude-cli",
            Driver::Antigravity => "antigravity",
            Driver::Muse => "muse",
        }
    }

    fn known(self) -> Option<&'static KnownCli> {
        known_cli(self.runtime())
    }

    pub fn name(self) -> &'static str {
        match self {
            // t3code's short name; Settings says "Codex CLI".
            Driver::Codex => "Codex",
            _ => self.known().map_or(self.runtime(), |k| k.name),
        }
    }

    /// The installer, when there is a public one.
    pub fn install(self) -> Option<&'static str> {
        self.known().and_then(|k| k.install)
    }

    /// The sign-in command (t3code `resolveOnboardingProviderLoginCommand`).
    pub fn login(self) -> Option<&'static str> {
        self.known().and_then(|k| k.login)
    }

    /// Listed even when the computer does not have it: it can be installed
    /// from here.
    fn offered(self) -> bool {
        self.install().is_some()
    }
}

/// t3code `getOnboardingProviderState` (no "attention": ZLO's catalog
/// reports only installed and signed in).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentState {
    Checking,
    Disabled,
    Install,
    /// Found only through a runtime with no sign-in command of its own
    /// (Antigravity's legacy ACP runtime): installing the CLI is the way
    /// to sign in.
    NeedsCli,
    SignIn,
    /// Signed out, and the gateway did not say which program it found (an
    /// older gateway): it may be the legacy runtime with no sign-in, so
    /// installing the CLI is offered beside the sign-in.
    SignInOrInstall,
    Ready,
}

impl AgentState {
    /// Still waiting for the person to sign in.
    fn signed_out(self) -> bool {
        matches!(
            self,
            AgentState::SignIn | AgentState::SignInOrInstall | AgentState::Checking
        )
    }
}

pub fn agent_state(
    catalog: Option<&[RouteProvider]>,
    hidden: &[String],
    driver: Driver,
) -> AgentState {
    let Some(catalog) = catalog else {
        return AgentState::Checking;
    };
    // t3code `selectOnboardingProvidersByDriver`: the most ready account.
    let found: Vec<&RouteProvider> = catalog
        .iter()
        .filter(|r| r.runtime.starts_with(driver.runtime()))
        .collect();
    if found.is_empty() {
        return AgentState::Install;
    }
    if found.iter().all(|r| hidden.contains(&r.provider)) {
        return AgentState::Disabled;
    }
    let shown: Vec<&&RouteProvider> = found
        .iter()
        .filter(|r| !hidden.contains(&r.provider))
        .collect();
    if shown.iter().any(|r| r.authenticated) {
        AgentState::Ready
    } else if shown.iter().all(|r| r.needs_native_cli()) && driver.install().is_some() {
        AgentState::NeedsCli
    } else if driver.known().is_some_and(|k| k.legacy_runtime)
        && driver.install().is_some()
        && shown
            .iter()
            .all(|r| r.launch_unknown() || r.needs_native_cli())
    {
        AgentState::SignInOrInstall
    } else {
        AgentState::SignIn
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalState {
    Opening,
    Ready,
    Failed(String),
    /// The agent belongs to another computer: its command is to run there,
    /// not in this Mac's Terminal.
    Remote(String),
}

pub struct AgentTerminal {
    pub driver: Driver,
    pub command: &'static str,
    pub install: bool,
    pub state: TerminalState,
}

#[derive(Default)]
pub struct AgentsState {
    /// `GET /providers`: the CLI runtimes and whether they are signed in;
    /// `None` while checking.
    pub catalog: Option<Vec<RouteProvider>>,
    pub hidden: Vec<String>,
    pub catalog_error: Option<String>,
    /// Bumped when the computer changes: a catalog request of the old one
    /// lands nowhere.
    refresh_gen: Generation,
    /// A catalog request is out: at most one is ([`request_catalog`]).
    in_flight: bool,
    /// Asked again while one was out: one more request once it lands
    /// (`true` when the answer is to animate).
    queued: Option<bool>,
    pub terminal: Option<AgentTerminal>,
    /// The agents whose sign-in setup watches for, after their sign-in
    /// panels closed ([`watch_sign_in`]); one watch covers them all.
    pub watching: Vec<Driver>,
    /// When the watch gives up; `None` while no watch runs.
    watch_until: Option<std::time::Instant>,
    /// Bumped per watch, when setup leaves the step, and when the
    /// computer changes: an older watch's timer stops.
    watch_gen: Generation,
    /// What happened to an install, under the agents.
    pub agent_notice: Option<String>,
    /// "Connect a provider instead" is open.
    pub providers_open: bool,
    pub saving_key: bool,
    pub notice: Option<String>,
    pub error: Option<String>,
}

/// The computer changed: its agents and providers are another set.
pub fn reset(s: &mut State) {
    let a = &mut s.onboarding.agents;
    a.refresh_gen.bump();
    a.in_flight = false;
    a.queued = None;
    stop_watch(a);
    a.catalog = None;
    a.hidden.clear();
    a.catalog_error = None;
    a.terminal = None;
    a.agent_notice = None;
    a.saving_key = false;
    a.notice = None;
    a.error = None;
    let p = &mut s.pages.providers;
    p.llm = None;
    p.codex = None;
    p.key_editor = None;
    p.key_input.clear();
}

/// The step opened: the agents' states land as the reply to the
/// person's step, so they settle in with motion.
pub fn entered(s: &mut State) {
    request_catalog(s, true);
    crate::pages::providers::refresh(s);
    // An agent installed while the step is open (another computer's
    // Terminal, the person's own) turns up without a restart.
    crate::cli_install::watch(s, agents_step_open);
}

fn agents_step_open(s: &State) -> bool {
    super::wizard_shown(s) && s.onboarding.step == super::Step::Agents
}

/// Setup left the step: its sign-in watch ends, so coming back starts
/// afresh rather than reviving it.
pub fn left(s: &mut State) {
    stop_watch(&mut s.onboarding.agents);
}

fn stop_watch(a: &mut AgentsState) {
    a.watch_gen.bump();
    a.watching.clear();
    a.watch_until = None;
}

/// Ask the gateway which CLIs it found (t3code `refreshProviders`), in the
/// background (the window came back to the front): the answer lands at
/// once. Back from a sign-in in Terminal, it is looked for until it shows.
pub fn refresh(s: &mut State) {
    let signing_in = s.onboarding.agents.terminal.as_ref();
    if let Some(driver) = signing_in.filter(|t| !t.install).map(|t| t.driver) {
        watch_sign_in(s, driver);
    }
    request_catalog(s, false);
}

/// Ask what could run a turn here: the agents and the providers.
pub(super) fn look(s: &mut State) {
    request_catalog(s, true);
    if !s.fixture {
        crate::pages::providers::refresh(s);
    }
}

/// Ask the gateway which CLIs it found; `shown` when it answers something
/// the person just did (entered the step, closed the Terminal panel), so
/// the answer animates. One request at a time: asked while one is out, it
/// goes once that one lands (several asks fold into one).
pub(super) fn request_catalog(s: &mut State, shown: bool) {
    let a = &mut s.onboarding.agents;
    if s.fixture {
        return;
    }
    if a.in_flight {
        a.queued = Some(a.queued.unwrap_or(false) || shown);
        return;
    }
    a.in_flight = true;
    let generation = a.refresh_gen;
    jobs::run_rerouted(
        s,
        "onboarding",
        |c| async move { c.providers().await },
        move |s, reply, tx| {
            let a = &mut s.onboarding.agents;
            if a.refresh_gen != generation {
                return false;
            }
            a.in_flight = false;
            let mut again = a.queued.take();
            match reply {
                jobs::Reply::Fresh(result) => {
                    let signed_in = land_catalog(a, result);
                    // The answer to the person's step, or the sign-in they
                    // just made landing; the polls land quietly.
                    if shown || signed_in {
                        tx.animated();
                    }
                    settle_watch(a);
                }
                // The same computer, over another of its routes now: ask it
                // again there.
                jobs::Reply::Rerouted => again = Some(again.unwrap_or(false) || shown),
            }
            if let Some(shown) = again {
                request_catalog(s, shown);
            }
            true
        },
    );
}

/// One catalog answer into the step. A failed one keeps the agents last
/// seen (a gateway that blinks must not read as one with no agents), and
/// says it could not check. Returns whether a watched agent is Ready now.
fn land_catalog(
    a: &mut AgentsState,
    result: Result<zlo_client::orchestration::ProviderCatalog, zlo_client::ClientError>,
) -> bool {
    match result {
        Ok(catalog) => {
            let hidden = catalog.picker.hidden_providers;
            let signed_in = a
                .watching
                .iter()
                .any(|d| agent_state(Some(&catalog.providers), &hidden, *d) == AgentState::Ready);
            // Done in Terminal: its panel has nothing left to say.
            let done = a.terminal.as_ref().is_some_and(|t| {
                let state = agent_state(Some(&catalog.providers), &hidden, t.driver);
                !t.install && state == AgentState::Ready
            });
            if done {
                a.terminal = None;
                a.agent_notice = None;
            }
            a.hidden = hidden;
            a.catalog = Some(catalog.providers);
            a.catalog_error = None;
            signed_in || done
        }
        // Not knowing must not block setup: the cards say so.
        Err(e) => {
            if a.catalog.is_none() {
                a.catalog = Some(Vec::new());
            }
            a.catalog_error = Some(e.to_string());
            false
        }
    }
}

/// Every watched agent the catalog no longer shows waiting for a sign-in
/// (Ready, mostly) is settled: the watch stops looking for it.
fn settle_watch(a: &mut AgentsState) {
    let (catalog, hidden) = (a.catalog.as_deref(), &a.hidden);
    a.watching
        .retain(|d| agent_state(catalog, hidden, *d).signed_out());
}

/// Open Terminal with `command` shown; it runs once Enter is pressed.
pub(super) fn open_terminal(s: &mut State, driver: Driver, install: bool) {
    let command = if install {
        driver.install()
    } else {
        driver.login()
    };
    let Some(command) = command else {
        return;
    };
    // An agent of another computer is set up there: show the command for
    // that computer, never run it on this Mac. That includes a backend this
    // Mac reaches at another host (`IRONCLAW_DESKTOP_URL`).
    if !crate::cli_install::backend_on_this_mac(s) {
        let host = crate::cli_install::backend_host(s);
        s.onboarding.agents.terminal = Some(AgentTerminal {
            driver,
            command,
            install,
            state: TerminalState::Remote(host),
        });
        return;
    }
    s.onboarding.agents.terminal = Some(AgentTerminal {
        driver,
        command,
        install,
        state: TerminalState::Opening,
    });
    if s.fixture {
        return;
    }
    jobs::blocking(
        s,
        move || crate::terminal::run(command),
        move |s, result, tx| {
            let Some(t) = s.onboarding.agents.terminal.as_mut() else {
                return;
            };
            if t.command != command {
                return;
            }
            // The reply to the person's Install / Sign in.
            tx.animated();
            t.state = match result {
                Ok(()) => TerminalState::Ready,
                Err(e) => {
                    tracing::warn!(error = %e, "Terminal did not open");
                    TerminalState::Failed(e)
                }
            };
        },
    );
}

/// t3code closes its terminal and refreshes the providers. An install made
/// there is looked for like one made from the row (`cli_install`): the
/// backend rescans, and a restart, when one is needed, is the person's
/// to press.
fn close_terminal(s: &mut State) {
    let Some(t) = s.onboarding.agents.terminal.take() else {
        return;
    };
    if !t.install {
        watch_sign_in(s, t.driver);
        request_catalog(s, true);
        return;
    }
    crate::cli_install::after_terminal_install(s, t.driver.runtime());
    request_catalog(s, true);
}

/// A sign-in run from the app (`agy_login`) finished: look for it as
/// after a sign-in panel closed.
pub(crate) fn sign_in_finished(s: &mut State, driver: Driver) {
    watch_sign_in(s, driver);
    request_catalog(s, true);
}

/// How often setup looks again while it waits for a sign-in, and for how
/// long. However late the gateway learns of a sign-in (some agents keep it
/// where it can only check now and then), a look lands within a poll of
/// it, as long as it learns within the window; the window also covers a
/// sign-in finished a while after the panel closed.
#[cfg(not(test))]
const SIGN_IN_POLL: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(test)]
const SIGN_IN_POLL: std::time::Duration = std::time::Duration::from_millis(40);
#[cfg(not(test))]
const SIGN_IN_WATCH: std::time::Duration = std::time::Duration::from_secs(90);
#[cfg(test)]
const SIGN_IN_WATCH: std::time::Duration = std::time::Duration::from_secs(3);

/// After `driver`'s sign-in panel closed: look at the agents again every
/// [`SIGN_IN_POLL`], quietly (no one pressed anything just then), until
/// every watched agent is settled, setup leaves the step or the computer
/// changes, or [`SIGN_IN_WATCH`] since the last panel closed is over. A
/// second panel closing joins the watch already running.
fn watch_sign_in(s: &mut State, driver: Driver) {
    let a = &mut s.onboarding.agents;
    if !a.watching.contains(&driver) {
        a.watching.push(driver);
    }
    let until = std::time::Instant::now() + SIGN_IN_WATCH;
    let running = a.watch_until.is_some();
    a.watch_until = Some(a.watch_until.map_or(until, |u| u.max(until)));
    if !running {
        let generation = a.watch_gen.bump();
        poll_sign_in(s, generation);
    }
}

/// Whether the watch still has a reason to look.
fn keeps_watching(s: &State) -> bool {
    let a = &s.onboarding.agents;
    a.watch_until
        .is_some_and(|until| std::time::Instant::now() < until)
        && !a.watching.is_empty()
        && super::wizard_shown(s)
        && s.onboarding.step == super::Step::Agents
}

fn poll_sign_in(s: &mut State, generation: Generation) {
    jobs::after_if(s, SIGN_IN_POLL, move |s, _| {
        let a = &mut s.onboarding.agents;
        if a.watch_gen != generation {
            return false;
        }
        if !keeps_watching(s) {
            stop_watch(&mut s.onboarding.agents);
            return false;
        }
        // A restart holds the requests: look again after it.
        request_catalog(s, false);
        poll_sign_in(s, generation);
        false
    });
}

/// The agents listed: those with an installer, and any other the computer
/// already has.
fn listed(catalog: Option<&[RouteProvider]>) -> Vec<Driver> {
    DRIVERS
        .into_iter()
        .filter(|d| {
            d.offered()
                || catalog.is_some_and(|c| c.iter().any(|r| r.runtime.starts_with(d.runtime())))
        })
        .collect()
}

pub fn view(s: &State, k: &Kit) -> StepView {
    let p = &s.palette;
    let a = &s.onboarding.agents;
    let computer = s.onboarding.computer.clone();
    let rows = listed(a.catalog.as_deref())
        .into_iter()
        .map(|driver| agent_row(s, k, driver))
        .collect();
    let mut body = step_shell(
        s,
        "Connect your agents",
        "Sign in to the one you have. You can add more later.",
    )
    .child(section(s, "agents-computer", Some(&computer.label()), rows));
    if let Some(t) = &a.terminal {
        body = body.child(terminal_panel(s, k, t));
    }
    if let Some(panel) = crate::agy_login::panel(s, k) {
        body = body.child(panel);
    }
    if crate::cli_install::restarting(s) {
        body = body.child(
            spinner_line(p, k, "Restarting ZLO's backend so it finds the new agent…")
                .key("agents-restarting")
                .pt(10.)
                .transition(motion::reveal()),
        );
    } else if let Some(e) = &a.catalog_error {
        body = body.child(
            muted(p, format!("Could not check the agents: {e}"))
                .key("agents-catalog-error")
                .pt(10.)
                .transition(motion::reveal()),
        );
    }
    if let Some(n) = &a.agent_notice {
        body = body.child(
            muted(p, n.clone())
                .key("agents-notice")
                .pt(10.)
                .transition(motion::reveal()),
        );
    }
    if nothing_can_answer(s) && a.agent_notice.is_none() {
        body = body.child(
            muted(
                p,
                "Nothing can answer yet. Sign in to one agent, or connect a provider below.",
            )
            .key("agents-none-ready")
            .pt(10.)
            .transition(motion::reveal()),
        );
    }
    StepView::new(body.child(providers::section(s, k))).action(
        button_sized("Continue", Look::Primary, Size::Small)
            .icon(&crate::icons::ARROW_RIGHT)
            .on_press(|s: &mut State| super::go_to(s, super::Step::Memory))
            .build(k)
            .key("agents-continue")
            .press_scale(motion::press()),
    )
}

/// Both lists are in and nothing can run a turn: no agent signed in, no
/// provider active. Setup still lets the person go on (they may set one
/// up later in Settings), but says so here rather than at the first send.
pub(super) fn nothing_can_answer(s: &State) -> bool {
    let a = &s.onboarding.agents;
    // Only a catalog the computer actually sent counts: after a failed
    // check, a signed-in agent may just not have been seen.
    if a.catalog_error.is_some() {
        return false;
    }
    let (Some(catalog), Some(llm)) = (a.catalog.as_deref(), &s.pages.providers.llm) else {
        return false;
    };
    llm.active.is_none()
        && !listed(Some(catalog))
            .into_iter()
            .any(|d| agent_state(Some(catalog), &a.hidden, d) == AgentState::Ready)
}

fn agent_row(s: &State, k: &Kit, driver: Driver) -> El {
    let p = &s.palette;
    let a = &s.onboarding.agents;
    let state = if crate::cli_install::restarting(s) {
        AgentState::Checking
    } else {
        agent_state(a.catalog.as_deref(), &a.hidden, driver)
    };
    let headline = match state {
        AgentState::Ready => "Ready to code.",
        AgentState::Checking => "Checking…",
        AgentState::Disabled => "Removed from ZLO. Add it back in Settings → Providers.",
        AgentState::Install => "Not installed on this computer.",
        AgentState::NeedsCli => {
            "Found an older runtime with no sign-in. Install the CLI to sign in."
        }
        AgentState::SignIn => "Installed. Sign in to use your plan.",
        AgentState::SignInOrInstall => {
            "Installed. Sign in to use your plan; if it has no sign-in, install the CLI."
        }
    };
    let terminal_open = a.terminal.is_some() || s.agy_login.current.is_some();
    // Each state's trailing part is its own keyed element, so a change
    // (Checking… → Ready) fades one out as the next comes in.
    let button = |label: &'static str, install: bool, key: String| {
        button_sized(label, Look::Outline, Size::Small)
            .icon(&crate::icons::SQUARE_TERMINAL)
            .disabled(terminal_open)
            .on_press(move |s: &mut State| press(s, driver, install))
            .build(k)
            .key(key)
            .press_scale(motion::press())
    };
    let action = |install: bool| {
        let command = if install {
            driver.install()
        } else {
            driver.login()
        };
        let label = if install { "Install" } else { "Sign in" };
        match command {
            Some(_) => row().key("action").transition(motion::fade()).child(button(
                label,
                install,
                format!("agent-action-{}", driver.runtime()),
            )),
            // No command to run: Settings → Providers says how.
            None => row().key("action").transition(motion::fade()).child(tag(
                p,
                if install {
                    "Not installed"
                } else {
                    "Not signed in"
                },
                Tone::Warning,
            )),
        }
    };
    let trailing = match state {
        AgentState::Ready => row()
            .key("ready")
            .gap(6.)
            .center_y()
            .transition(motion::fade())
            .child(
                rune::icon(&crate::icons::CHECK, 14.)
                    .key("ready-check")
                    .color(p.success)
                    .transition(motion::glyph_pop()),
            )
            .child(text("Ready").font(xs()).color(p.success)),
        AgentState::Checking => row().key("checking").transition(motion::fade()).child(
            text("Checking…").font(xs()).color(p.text_muted).cycle(
                crate::design::kit::loops::breathe(1.6, 0., &crate::design::kit::loops::BREATH_55),
            ),
        ),
        AgentState::Disabled => row().key("disabled").transition(motion::fade()).child(tag(
            p,
            "Removed",
            Tone::Secondary,
        )),
        AgentState::Install | AgentState::NeedsCli => action(true),
        AgentState::SignIn => action(false),
        // Both ways, each its own button: the sign-in first, the CLI as
        // the way out when there is no sign-in to run.
        AgentState::SignInOrInstall => row()
            .key("sign-in-or-install")
            .gap(6.)
            .center_y()
            .transition(motion::fade())
            .child(button(
                "Install CLI",
                true,
                format!("agent-install-{}", driver.runtime()),
            ))
            .child(button(
                "Sign in",
                false,
                format!("agent-action-{}", driver.runtime()),
            )),
    };
    let (headline, trailing) = match install_shown(s, k, driver) {
        Some((line, trailing)) => (line, trailing),
        None => (headline.to_string(), trailing),
    };
    list_row(
        s,
        format!("agent-{}", driver.runtime()),
        provider_logo(s, &[driver.runtime()], 20.),
        driver.name(),
        Some(text(headline).font(xs()).color(p.text_muted).wrap()),
        trailing,
    )
}

/// Install runs the installer here when this Mac has the backend
/// (`cli_install`), and Antigravity signs in here too (`agy_login`);
/// another computer's install, and every other sign-in, opens the command
/// in Terminal.
fn press(s: &mut State, driver: Driver, install: bool) {
    if !install && driver == Driver::Antigravity && crate::agy_login::available(s) {
        crate::agy_login::start(s);
    } else if install
        && driver
            .known()
            .is_some_and(|k| crate::cli_install::can_install_here(s, k))
    {
        crate::cli_install::start(s, driver.runtime());
    } else {
        open_terminal(s, driver, install);
    }
}

/// An install from the app in progress or failed: the row's line and its
/// trailing part while it lasts.
fn install_shown(s: &State, k: &Kit, driver: Driver) -> Option<(String, El)> {
    use crate::cli_install::Phase;
    let p = &s.palette;
    let runtime = driver.runtime();
    let install = s.cli_installs.get(runtime)?;
    let breathing = |label: &'static str| {
        text(label)
            .font(xs())
            .color(p.text_muted)
            .cycle(crate::design::kit::loops::breathe(
                1.6,
                0.,
                &crate::design::kit::loops::BREATH_55,
            ))
    };
    let small = |label: &'static str, look: Look| button_sized(label, look, Size::Small);
    Some(match &install.phase {
        Phase::Running => (
            install
                .tail
                .back()
                .cloned()
                .unwrap_or_else(|| "Starting the installer…".into()),
            row()
                .key("installing")
                .gap(8.)
                .center_y()
                .transition(motion::fade())
                .child(breathing("Installing…"))
                .child(
                    small("Cancel", Look::Ghost)
                        .on_press(move |s: &mut State| crate::cli_install::cancel(s, runtime))
                        .build(k)
                        .key(format!("agent-install-cancel-{runtime}"))
                        .press_scale(motion::press()),
                ),
        ),
        Phase::Stopping => (
            "Stopping the installer…".into(),
            row()
                .key("stopping")
                .transition(motion::fade())
                .child(breathing("Stopping…")),
        ),
        Phase::Finding => (
            "Installed. Finding it…".into(),
            row()
                .key("finding")
                .transition(motion::fade())
                .child(breathing("Finding it…")),
        ),
        Phase::NeedsRestart(why) => {
            let restarting = crate::cli_install::restarting(s);
            let mut restart = small(
                if restarting {
                    "Restarting…"
                } else {
                    "Restart ZLO's backend"
                },
                Look::Outline,
            )
            .disabled(restarting || !crate::cli_install::backend_on_this_mac(s));
            if !restarting {
                restart = restart.on_press(|s: &mut State| crate::cli_install::restart_now(s));
            }
            (
                why.clone(),
                row()
                    .key("install-restart")
                    .transition(motion::fade())
                    .child(
                        restart
                            .build(k)
                            .key(format!("agent-install-restart-{runtime}"))
                            .press_scale(motion::press()),
                    ),
            )
        }
        Phase::Failed(why) => (
            why.clone(),
            row()
                .key("install-failed")
                .gap(6.)
                .center_y()
                .transition(motion::fade())
                .child(
                    small("Retry", Look::Outline)
                        .on_press(move |s: &mut State| crate::cli_install::start(s, runtime))
                        .build(k)
                        .key(format!("agent-install-retry-{runtime}"))
                        .press_scale(motion::press()),
                )
                .child(
                    small("Open in Terminal", Look::Ghost)
                        .icon(&crate::icons::SQUARE_TERMINAL)
                        .on_press(move |s: &mut State| {
                            crate::cli_install::dismiss(s, runtime);
                            open_terminal(s, driver, true);
                        })
                        .build(k)
                        .key(format!("agent-install-terminal-{runtime}"))
                        .press_scale(motion::press()),
                ),
        ),
    })
}

fn terminal_panel(s: &State, k: &Kit, t: &AgentTerminal) -> El {
    let p = &s.palette;
    let opening = t.state == TerminalState::Opening;
    let caption = match &t.state {
        TerminalState::Opening => "Opening Terminal…".to_string(),
        TerminalState::Ready => {
            "Review the command in Terminal, then press Enter to run it. Close this when it is done."
                .to_string()
        }
        TerminalState::Failed(e) => e.clone(),
        TerminalState::Remote(host) if t.install => format!(
            "Run this in a terminal on {host}, then restart ZLO's backend there so it finds the agent. Close this when it is done."
        ),
        TerminalState::Remote(host) => format!(
            "Run this in a terminal on {host}. Close this when it is done."
        ),
    };
    let mut actions = row().gap(4.).center_y();
    if matches!(t.state, TerminalState::Failed(_)) {
        let (driver, install) = (t.driver, t.install);
        actions = actions.child(
            button_sized("Retry", Look::Ghost, Size::XSmall)
                .on_press(move |s: &mut State| open_terminal(s, driver, install))
                .build(k)
                .key("agent-terminal-retry")
                .press_scale(motion::press()),
        );
    }
    actions = actions.child(
        button_sized(
            if t.install { "Done" } else { "Close" },
            Look::Ghost,
            Size::XSmall,
        )
        .on_press(close_terminal)
        .build(k)
        .key("agent-terminal-close")
        .press_scale(motion::press()),
    );
    let mut caption = text(caption)
        .key("caption")
        .font(xs())
        .color(p.text_muted)
        .wrap()
        .grow(1.)
        .min_w(0.);
    if opening {
        // Waiting on Terminal: the loaders' 15 fps breath, still under
        // Reduce Motion, gone once Terminal answers.
        caption = caption.cycle(crate::design::kit::loops::breathe(
            1.6,
            0.,
            &crate::design::kit::loops::BREATH_55,
        ));
    }
    section(
        s,
        "agent-terminal",
        None,
        vec![
            col()
                .key("agent-terminal-body")
                .w_full()
                .px(16.)
                .py(12.)
                .gap(10.)
                .child(
                    row()
                        .w_full()
                        .gap(8.)
                        .center_y()
                        .child(caption)
                        .child(actions),
                )
                .child(command_block(s, k, t.command, "agent-command")),
        ],
    )
    .pt(8.)
    .transition(motion::reveal())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(provider: &str, runtime: &str, authenticated: bool) -> RouteProvider {
        RouteProvider {
            provider: provider.into(),
            runtime: runtime.into(),
            authenticated,
            ..RouteProvider::default()
        }
    }

    #[test]
    fn agent_states_follow_the_catalog() {
        let none: &[RouteProvider] = &[];
        assert_eq!(agent_state(None, &[], Driver::Codex), AgentState::Checking);
        assert_eq!(
            agent_state(Some(none), &[], Driver::Codex),
            AgentState::Install
        );
        let catalog = vec![
            route("claude-cli", "claude-cli", false),
            route("claude-cli-2", "claude-cli-2", true),
            route("codex", "codex", false),
        ];
        // The most ready account wins (t3code `selectOnboardingProvidersByDriver`).
        assert_eq!(
            agent_state(Some(&catalog), &[], Driver::ClaudeCode),
            AgentState::Ready
        );
        assert_eq!(
            agent_state(Some(&catalog), &[], Driver::Codex),
            AgentState::SignIn
        );
        assert_eq!(
            agent_state(Some(&catalog), &["codex".into()], Driver::Codex),
            AgentState::Disabled
        );
        // A hidden signed-in account does not make the agent ready.
        assert_eq!(
            agent_state(Some(&catalog), &["claude-cli-2".into()], Driver::ClaudeCode),
            AgentState::SignIn
        );

        // Setup says when nothing can answer yet (fresh Mac).
        let mut s = crate::chat::fixtures::test_state();
        // Still loading either list: say nothing.
        assert!(!nothing_can_answer(&s));
        s.onboarding.agents.catalog = Some(vec![route("codex", "codex", false)]);
        assert!(!nothing_can_answer(&s), "providers not read yet");
        s.pages.providers.llm = Some(
            serde_json::from_value(serde_json::json!({ "providers": [] }))
                .expect("empty llm snapshot"),
        );
        // A fresh Mac: no agent signed in, no provider active.
        assert!(nothing_can_answer(&s));
        // …unless the agent check failed: then it doesn't know.
        s.onboarding.agents.catalog_error = Some("timed out".into());
        assert!(!nothing_can_answer(&s));
        s.onboarding.agents.catalog_error = None;
        // One signed-in agent is enough.
        s.onboarding.agents.catalog = Some(vec![route("codex", "codex", true)]);
        assert!(!nothing_can_answer(&s));
    }

    #[test]
    fn antigravity_is_offered_and_muse_only_once_found() {
        let none: &[RouteProvider] = &[];
        assert_eq!(
            listed(Some(none)),
            vec![Driver::Codex, Driver::ClaudeCode, Driver::Antigravity],
            "every agent with an installer, before the gateway answers too"
        );
        assert_eq!(listed(None), listed(Some(none)));
        let found = vec![route("muse", "muse", true)];
        assert_eq!(listed(Some(&found)).last(), Some(&Driver::Muse));
        // Antigravity's states come from the gateway's catalog, as the
        // others' do.
        let catalog = vec![RouteProvider {
            launch: Some(zlo_client::orchestration::CatalogLaunch::Native),
            ..route("antigravity", "antigravity", false)
        }];
        assert_eq!(
            agent_state(Some(&catalog), &[], Driver::Antigravity),
            AgentState::SignIn
        );
        assert_eq!(
            agent_state(Some(none), &[], Driver::Antigravity),
            AgentState::Install
        );
        // Its commands are the ones Settings → Providers shows.
        assert_eq!(
            Driver::Antigravity.install(),
            Some("curl -fsSL https://antigravity.google/cli/install.sh | bash")
        );
        assert_eq!(Driver::Antigravity.login(), Some("agy acp --login"));
        assert_eq!(Driver::Muse.install(), None);
    }

    fn state() -> State {
        let spec = rune::AppSpec::new("test", (100., 100.), unreachable_main, |_: &State, _| {
            rune::el()
        });
        let handle = rune::App::new(spec).handle();
        State::new(crate::jobs::Rt::new(handle))
    }

    fn unreachable_main() -> State {
        unreachable!("tests build their own state")
    }

    // The sign-in watch, driven for real: its timers fire on the app's
    // timer queue and its requests go over HTTP to a scripted loopback
    // gateway; the test runs the completions as the UI thread would.

    use crate::jobs::harness::Pump;
    use crate::test_gateway::{Answer, Gateway};
    use std::time::Duration;

    /// The catalog's path (`Client::providers`).
    const CATALOG: &str = "/api/webchat/v2/providers";

    /// Long enough for any of these to happen, short of a hang.
    const WAIT: Duration = Duration::from_secs(5);

    fn catalog(rows: &[(&str, bool)]) -> String {
        let providers: Vec<serde_json::Value> = rows
            .iter()
            .map(|(runtime, authenticated)| {
                serde_json::json!({
                    "provider": runtime, "runtime": runtime,
                    "authenticated": authenticated, "launch": "native",
                })
            })
            .collect();
        serde_json::json!({ "providers": providers, "picker": {} }).to_string()
    }

    /// Setup open on the Agents step of a live gateway answering `script`.
    fn live(script: Vec<Answer>) -> (State, Pump, Gateway) {
        let gateway = Gateway::start(script);
        let mut s = state();
        s.onboarding.decision = super::super::Decision::Wizard;
        s.onboarding.step = super::super::Step::Agents;
        s.rt.backend = Some(gateway.backend());
        let pump = Pump::install(&mut s);
        assert!(super::super::wizard_shown(&s));
        (s, pump, gateway)
    }

    /// The person closes `driver`'s sign-in panel.
    fn close_sign_in(s: &mut State, driver: Driver) {
        s.onboarding.agents.terminal = Some(AgentTerminal {
            driver,
            command: driver.login().unwrap(),
            install: false,
            state: TerminalState::Ready,
        });
        close_terminal(s);
    }

    fn state_of(s: &State, driver: Driver) -> AgentState {
        let a = &s.onboarding.agents;
        agent_state(a.catalog.as_deref(), &a.hidden, driver)
    }

    /// Re-review 6: an agent installed on another computer while the step
    /// is open turns up there through the rescan watch, with no restart.
    #[test]
    fn the_agents_step_notices_an_install_made_elsewhere() {
        let (mut s, mut pump, gateway) = live(vec![Answer::ok(catalog(&[]))]);
        s.onboarding.computer =
            crate::onboarding::gateway::Computer::remote("env-1", "studio.local");
        entered(&mut s);
        assert!(pump.until(&mut s, WAIT, |s| {
            s.onboarding.agents.catalog.is_some() && s.pages.providers.runtimes.is_some()
        }));
        assert_eq!(state_of(&s, Driver::Codex), AgentState::Install);
        gateway.script(vec![Answer::ok(catalog(&[("codex", false)]))]);
        assert!(pump.until(&mut s, WAIT, |s| state_of(s, Driver::Codex)
            == AgentState::SignIn));
        assert!(gateway.requests_to("/api/webchat/v2/providers/rescan") >= 1);
        assert_eq!(
            s.onboarding.agents.agent_notice.as_deref(),
            Some("Codex CLI is installed. Sign in to use it.")
        );
    }

    /// Signed in in Terminal and back at the window: the panel goes by
    /// itself. It used to stay until the person closed it, with the agent
    /// already Ready above it.
    #[test]
    fn a_sign_in_made_in_terminal_closes_its_own_panel() {
        let claude = Driver::ClaudeCode;
        let (mut s, mut pump, gateway) = live(vec![Answer::ok(catalog(&[("claude-cli", false)]))]);
        s.onboarding.agents.terminal = Some(AgentTerminal {
            driver: claude,
            command: claude.login().unwrap(),
            install: false,
            state: TerminalState::Ready,
        });
        super::super::window_focus(&mut s, true);
        assert!(pump.until(&mut s, WAIT, |s| state_of(s, claude) == AgentState::SignIn));
        assert!(s.onboarding.agents.terminal.is_some(), "still at it");
        gateway.script(vec![Answer::ok(catalog(&[("claude-cli", true)]))]);
        assert!(pump.until(&mut s, WAIT, |s| s.onboarding.agents.terminal.is_none()));
        assert_eq!(state_of(&s, claude), AgentState::Ready);
    }

    /// Review P2: a second sign-in panel closing joins the watch instead
    /// of cancelling the first; each answer settles every agent it shows
    /// Ready, and the watch ends once all are.
    #[test]
    fn one_watch_covers_every_closed_sign_in_until_each_is_ready() {
        let (agy, claude) = (Driver::Antigravity, Driver::ClaudeCode);
        let signed_out = catalog(&[("antigravity", false), ("claude-cli", false)]);
        let (mut s, mut pump, gateway) = live(vec![Answer::ok(signed_out)]);
        close_sign_in(&mut s, agy);
        assert!(pump.until(&mut s, WAIT, |s| state_of(s, agy) == AgentState::SignIn));
        close_sign_in(&mut s, claude);
        assert_eq!(s.onboarding.agents.watching, vec![agy, claude]);

        // Claude Code signs in first: it settles, Antigravity is still
        // watched, and the polls go on.
        gateway.script(vec![Answer::ok(catalog(&[
            ("antigravity", false),
            ("claude-cli", true),
        ]))]);
        assert!(pump.until(&mut s, WAIT, |s| state_of(s, claude) == AgentState::Ready));
        assert_eq!(s.onboarding.agents.watching, vec![agy]);
        let asked = gateway.requests_to(CATALOG);
        assert!(
            pump.until(&mut s, WAIT, |_| gateway.requests_to(CATALOG) >= asked + 2),
            "the first panel's watch still looks"
        );

        // Then Antigravity: everything is settled and the watch ends.
        gateway.script(vec![Answer::ok(catalog(&[
            ("antigravity", true),
            ("claude-cli", true),
        ]))]);
        assert!(pump.until(&mut s, WAIT, |s| {
            s.onboarding.agents.watch_until.is_none()
        }));
        assert_eq!(state_of(&s, agy), AgentState::Ready);
        assert!(s.onboarding.agents.watching.is_empty());
        let asked = gateway.requests_to(CATALOG);
        pump.run_for(&mut s, SIGN_IN_POLL * 5);
        assert_eq!(gateway.requests_to(CATALOG), asked, "no watch, no polls");
    }

    /// Review P2: one failed answer keeps the agents last seen and the
    /// watch going: the next answer brings the sign-in.
    #[test]
    fn a_transient_catalog_error_keeps_the_agents_and_the_watch() {
        let agy = Driver::Antigravity;
        let (mut s, mut pump, gateway) = live(vec![Answer::ok(catalog(&[("antigravity", false)]))]);
        close_sign_in(&mut s, agy);
        assert!(pump.until(&mut s, WAIT, |s| state_of(s, agy) == AgentState::SignIn));
        gateway.script(vec![
            Answer::fail(),
            Answer::ok(catalog(&[("antigravity", true)])),
        ]);
        let mut lost = false;
        let mut failed = false;
        assert!(
            pump.until(&mut s, WAIT, |s| {
                let a = &s.onboarding.agents;
                failed |= a.catalog_error.is_some();
                lost |= a.catalog.as_ref().is_none_or(|c| c.is_empty());
                state_of(s, agy) == AgentState::Ready
            }),
            "the watch outlived the failed answer"
        );
        assert!(failed, "the failed answer landed");
        assert!(!lost, "the known agents were never cleared");
        assert!(s.onboarding.agents.catalog_error.is_none());
    }

    /// Review P2: leaving the step ends the watch; coming straight back
    /// starts afresh (one look on entering), not the old watch's polls.
    #[test]
    fn leaving_the_step_ends_the_watch_and_a_quick_return_starts_fresh() {
        let agy = Driver::Antigravity;
        let (mut s, mut pump, gateway) = live(vec![Answer::ok(catalog(&[("antigravity", false)]))]);
        close_sign_in(&mut s, agy);
        assert!(pump.until(&mut s, WAIT, |s| state_of(s, agy) == AgentState::SignIn));
        super::super::go_to(&mut s, super::super::Step::Projects);
        assert!(s.onboarding.agents.watching.is_empty());
        // Let the watch's last look (and any ask folded behind it) land, so
        // the count below sees only what the return itself asks for.
        assert!(pump.until(&mut s, WAIT, |s| {
            let a = &s.onboarding.agents;
            !a.in_flight && a.queued.is_none()
        }));
        super::super::go_to(&mut s, super::super::Step::Agents);
        // The return's own looks (setup's, and the Settings providers page
        // it refreshes, same endpoint) land; after that nothing polls.
        assert!(pump.until(&mut s, WAIT, |s| {
            let a = &s.onboarding.agents;
            !a.in_flight && a.queued.is_none()
        }));
        pump.run_for(&mut s, SIGN_IN_POLL * 2);
        let asked = gateway.requests_to(CATALOG);
        pump.run_for(&mut s, SIGN_IN_POLL * 8);
        assert!(s.onboarding.agents.watching.is_empty());
        assert_eq!(
            gateway.requests_to(CATALOG),
            asked,
            "the old watch kept polling: {:?}",
            gateway.paths()
        );

        // A new computer ends a watch too.
        close_sign_in(&mut s, agy);
        assert_eq!(s.onboarding.agents.watching, vec![agy]);
        reset(&mut s);
        assert!(s.onboarding.agents.watching.is_empty());
        assert!(s.onboarding.agents.watch_until.is_none());
    }

    /// Review P2: the computer in use moving to another of its routes
    /// while a look is out asks again on the new route, instead of
    /// dropping the answer and the watch with it.
    #[test]
    fn a_route_change_mid_request_resumes_the_watch() {
        let agy = Driver::Antigravity;
        let (mut s, mut pump, _gateway) = live(vec![
            Answer::ok(catalog(&[("antigravity", false)])).after(Duration::from_millis(300)),
            Answer::ok(catalog(&[("antigravity", true)])),
        ]);
        close_sign_in(&mut s, agy);
        // `connect::adopt` on a route refresh: the same computer, a new
        // connection.
        s.remote.tag.generation = Generation::unique();
        assert!(
            pump.until(&mut s, WAIT, |s| state_of(s, agy) == AgentState::Ready),
            "the watch went on over the new route"
        );
        assert!(!s.onboarding.agents.in_flight);
    }

    /// Review P2: closing panels again and again while the gateway is slow
    /// never has more than one look out at a time.
    #[test]
    fn repeated_closes_keep_one_request_in_flight() {
        let slow = Answer::ok(catalog(&[("antigravity", false), ("claude-cli", false)]))
            .after(Duration::from_millis(120));
        let (mut s, mut pump, gateway) = live(vec![slow]);
        for driver in [Driver::Antigravity, Driver::ClaudeCode].repeat(3) {
            close_sign_in(&mut s, driver);
            pump.run_for(&mut s, Duration::from_millis(15));
        }
        s.onboarding.agents.terminal = None;
        super::super::window_focus(&mut s, true);
        pump.run_for(&mut s, Duration::from_millis(700));
        assert!(gateway.requests_to(CATALOG) >= 3, "it kept looking");
        assert_eq!(gateway.max_in_flight(), 1, "one look at a time");
    }

    /// Review P2: Antigravity found only through its legacy ACP runtime
    /// has no `agy` to sign in with: setup offers installing the CLI.
    #[test]
    fn a_legacy_only_antigravity_offers_the_cli_install() {
        use zlo_client::orchestration::CatalogLaunch;
        let legacy = |authenticated| RouteProvider {
            launch: Some(CatalogLaunch::Legacy),
            ..route("antigravity", "antigravity", authenticated)
        };
        assert_eq!(
            agent_state(Some(&[legacy(false)]), &[], Driver::Antigravity),
            AgentState::NeedsCli
        );
        assert_eq!(
            agent_state(Some(&[legacy(true)]), &[], Driver::Antigravity),
            AgentState::Ready,
            "a legacy sign-in still runs"
        );
        let native = RouteProvider {
            launch: Some(CatalogLaunch::Native),
            ..route("antigravity", "antigravity", false)
        };
        assert_eq!(
            agent_state(Some(&[native]), &[], Driver::Antigravity),
            AgentState::SignIn
        );
        // Review P2: an older gateway sends no launch kind. Signed out, it
        // may be the legacy runtime: install is offered beside sign-in.
        let unknown = route("antigravity", "antigravity", false);
        assert_eq!(
            agent_state(
                Some(std::slice::from_ref(&unknown)),
                &[],
                Driver::Antigravity
            ),
            AgentState::SignInOrInstall
        );
        assert!(
            AgentState::SignInOrInstall.signed_out(),
            "a sign-in is watched for"
        );
        assert_eq!(
            agent_state(
                Some(&[RouteProvider {
                    authenticated: true,
                    ..unknown
                }]),
                &[],
                Driver::Antigravity
            ),
            AgentState::Ready
        );
        // Claude Code has one program: its sign-in alone.
        assert_eq!(
            agent_state(
                Some(&[route("claude-cli", "claude-cli", false)]),
                &[],
                Driver::ClaudeCode
            ),
            AgentState::SignIn
        );
    }

    /// Antigravity signs in inside the app (link, then the pasted code),
    /// never in Terminal; the other agents keep their Terminal sign-in.
    #[test]
    fn antigravity_signs_in_here_and_the_others_in_terminal() {
        let mut s = state();
        s.fixture = true;
        press(&mut s, Driver::Antigravity, false);
        assert!(s.onboarding.agents.terminal.is_none());
        assert_eq!(
            s.agy_login.current.as_ref().map(|l| l.phase.clone()),
            Some(crate::agy_login::Phase::Starting)
        );
        crate::agy_login::cancel(&mut s);
        assert!(s.agy_login.current.is_none());
        press(&mut s, Driver::ClaudeCode, false);
        assert!(s.agy_login.current.is_none());
        assert_eq!(
            s.onboarding.agents.terminal.as_ref().map(|t| t.command),
            Some("claude auth login")
        );
    }

    #[test]
    fn terminal_shows_the_command_and_waits_for_enter() {
        assert_eq!(Driver::ClaudeCode.login(), Some("claude auth login"));
    }
}
